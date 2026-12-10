// Ported from SQLx: sqlx-mysql/src/connection/stream.rs

use std::collections::VecDeque;

use bytes::{Buf, Bytes, BytesMut};
use karmaio::io::framed::Decoder;

use crate::error::Error;
use crate::io::{ProtocolDecode, ProtocolEncode};
use crate::mysql::MySqlConnectOptions;
use crate::mysql::MySqlDatabaseError;
use crate::mysql::io::MySqlBufExt;
use crate::mysql::protocol::response::{EofPacket, ErrPacket, OkPacket, Status};
use crate::mysql::protocol::statement::{PrepareOk, StmtClose};
use crate::mysql::protocol::{Capabilities, Packet};
use crate::net::socket::Socket;
use crate::net::transport::Transport;

#[cfg(feature = "mysql-compression")]
use super::compression::{Deflater, Inflater};

/// The maximum total payload that we accept for a single (possibly reassembled)
/// packet: 1 GiB, MySQL's own hard maximum for `max_allowed_packet`.
///
/// Without this cap, a hostile server could stream an unbounded number of
/// 16 MiB packet parts and exhaust the client's memory.
const MAX_PACKET_PAYLOAD_LEN: usize = 1024 * 1024 * 1024;

/// The largest single packet part: a 3-byte length of `0xFF_FF_FF`.
const MAX_PART_LEN: usize = 0xFF_FF_FF;

/// The most undecoded bytes a connection retains: one whole packet part and its header, plus
/// whatever was read ahead of it. Larger payloads are reassembled by the codec part by part.
const MAX_BUFFER: usize = MAX_PART_LEN + 4 + (64 << 10);

pub struct MySqlStream {
    // TCP, Unix socket or TLS transport, framed into packets. Receives and flushes resume after
    // a dropped future, so a cancelled query's replies are drained on next use.
    pub(crate) socket: Socket<MySqlCodec>,
    pub(crate) server_version: (u16, u16, u16),
    pub(crate) is_mariadb: bool,
    pub(super) capabilities: Capabilities,
    pub(crate) sequence_id: u8,
    pub(crate) waiting: VecDeque<Waiting>,
    /// `true` over TLS or a Unix socket, where a password may be sent in cleartext.
    pub(crate) is_secure: bool,
    /// Compresses outgoing packets, once compression is on.
    #[cfg(feature = "mysql-compression")]
    deflater: Option<Deflater>,
}

/// A reply owed by the server, in the order the commands were sent.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Waiting {
    // waiting for a result set
    Result,

    // waiting for a row within a result set
    Row,

    /// The reply to `COM_STMT_PREPARE`, not yet received. Not in SQLx.
    Prepare,

    /// The column definitions that follow `PREPARE_OK`: `packets` more of them. A prepare
    /// abandoned here created a statement nothing refers to, so draining it closes `statement`.
    PrepareMetadata {
        statement: u32,
        packets: usize,
    },
}

impl Waiting {
    /// The packets that follow a `PREPARE_OK`: a definition for each parameter and column, each
    /// group ending with an EOF packet unless `DEPRECATE_EOF` was negotiated.
    pub(crate) fn prepare_metadata(ok: &PrepareOk, capabilities: Capabilities) -> Self {
        let eof = usize::from(!capabilities.contains(Capabilities::DEPRECATE_EOF));
        let group = |n: u16| if n > 0 { usize::from(n) + eof } else { 0 };
        Self::PrepareMetadata {
            statement: ok.statement_id,
            packets: group(ok.params) + group(ok.columns),
        }
    }
}

impl MySqlStream {
    pub(crate) fn with_transport(options: &MySqlConnectOptions, transport: Transport) -> Self {
        let mut capabilities = Capabilities::PROTOCOL_41
            | Capabilities::IGNORE_SPACE
            | Capabilities::DEPRECATE_EOF
            | Capabilities::TRANSACTIONS
            | Capabilities::SECURE_CONNECTION
            | Capabilities::PLUGIN_AUTH_LENENC_DATA
            | Capabilities::MULTI_STATEMENTS
            | Capabilities::MULTI_RESULTS
            | Capabilities::PLUGIN_AUTH
            | Capabilities::PS_MULTI_RESULTS
            | Capabilities::SSL;

        if options.database.is_some() {
            capabilities |= Capabilities::CONNECT_WITH_DB;
        }

        if options.found_rows {
            capabilities |= Capabilities::FOUND_ROWS;
        }

        // Dropped when intersected with the server's capabilities if it does not offer zlib.
        #[cfg(feature = "mysql-compression")]
        if options.compression == crate::mysql::MySqlCompression::Zlib {
            capabilities |= Capabilities::COMPRESS;
        }

        #[cfg(unix)]
        let is_secure = matches!(transport, Transport::Unix(_));
        #[cfg(not(unix))]
        let is_secure = false;

        Self {
            waiting: VecDeque::new(),
            capabilities,
            server_version: (0, 0, 0),
            is_mariadb: false,
            sequence_id: 0,
            socket: Socket::new(transport, MySqlCodec::default(), MAX_BUFFER),
            is_secure,
            #[cfg(feature = "mysql-compression")]
            deflater: None,
        }
    }

    /// Switches to the compressed protocol, if it was negotiated. Called once authentication
    /// succeeds: the server compresses everything after its final OK packet.
    #[cfg(feature = "mysql-compression")]
    pub(crate) fn start_compression(&mut self) -> Result<(), Error> {
        if !self.capabilities.contains(Capabilities::COMPRESS) {
            return Ok(());
        }

        let codec = self.socket.decoder_mut();
        if codec.partial.is_some() {
            return Err(err_protocol!("a packet was cut short when compression began"));
        }
        codec.inflater = Some(Inflater::default());
        self.deflater = Some(Deflater::default());
        Ok(())
    }

    /// Starts writing a new command: resets the sequence ids, and wraps the packets of earlier
    /// commands, such as a queued rollback, into frames of their own. MySQL 8.4 also accepts
    /// two commands in one frame, but libmysqlclient never sends that, so proxies may not.
    pub(crate) fn start_command(&mut self) {
        self.sequence_id = 0;

        #[cfg(feature = "mysql-compression")]
        if let Some(deflater) = &mut self.deflater {
            deflater.seal(self.socket.write_buffer_mut());
            deflater.sequence_id = 0;
        }
    }

    /// Sends queued packets and drains the replies owed to earlier commands, such as a dropped
    /// query's rows or a queued rollback.
    ///
    /// Those commands were abandoned, so a database error among their replies is discarded
    /// rather than returned to whoever uses the connection next. Not in SQLx.
    pub(crate) async fn wait_until_ready(&mut self) -> Result<(), Error> {
        if self.needs_flush() {
            self.flush().await?;
        }

        while !self.waiting.is_empty() {
            match self.drain_one().await {
                // `recv_packet` has popped the command the error answered.
                Err(Error::Database(error)) => {
                    tracing::debug!(%error, "discarding the error of an abandoned command");
                }
                result => result?,
            }
        }

        Ok(())
    }

    /// Receives one packet, or a few, owed to the oldest abandoned command.
    async fn drain_one(&mut self) -> Result<(), Error> {
        if let Some(waiting) = self.waiting.front() {
            match *waiting {
                Waiting::Row => {
                    let packet = self.recv_packet().await?;

                    if !packet.is_empty() && packet[0] == 0xfe && packet.len() < 9 {
                        let eof = packet.eof(self.capabilities)?;

                        if eof.status.contains(Status::SERVER_MORE_RESULTS_EXISTS) {
                            *self.waiting.front_mut().unwrap() = Waiting::Result;
                        } else {
                            self.waiting.pop_front();
                        };
                    }
                }

                Waiting::Result => {
                    let packet = self.recv_packet().await?;

                    if !packet.is_empty() && (packet[0] == 0x00 || packet[0] == 0xff) {
                        let ok = packet.ok()?;

                        if !ok.status.contains(Status::SERVER_MORE_RESULTS_EXISTS) {
                            self.waiting.pop_front();
                        }
                    } else {
                        *self.waiting.front_mut().unwrap() = Waiting::Row;
                        self.skip_result_metadata(packet).await?;
                    }
                }

                // A failed prepare's ERR packet is consumed, and the entry popped, by
                // `recv_packet`.
                Waiting::Prepare => {
                    let ok: PrepareOk = self.recv().await?;
                    *self.waiting.front_mut().unwrap() = Waiting::prepare_metadata(&ok, self.capabilities);
                }

                Waiting::PrepareMetadata { statement, packets: 0 } => {
                    self.waiting.pop_front();
                    // No reply; sent with the next command.
                    self.start_command();
                    self.write_packet(StmtClose { statement })?;
                }

                Waiting::PrepareMetadata { .. } => {
                    self.recv_packet().await?;
                    if let Some(Waiting::PrepareMetadata { packets, .. }) = self.waiting.front_mut() {
                        *packets -= 1;
                    }
                }
            }
        }

        Ok(())
    }

    pub(crate) async fn send_packet<T>(&mut self, payload: T) -> Result<(), Error>
    where
        T: ProtocolEncode<Capabilities>,
    {
        self.start_command();
        self.write_packet(payload)?;
        self.flush().await?;
        Ok(())
    }

    pub(crate) fn write_packet<T>(&mut self, payload: T) -> Result<(), Error>
    where
        T: ProtocolEncode<Capabilities>,
    {
        #[cfg(feature = "mysql-compression")]
        let buf = match &mut self.deflater {
            Some(deflater) => &mut deflater.staging,
            None => self.socket.write_buffer_mut(),
        };
        #[cfg(not(feature = "mysql-compression"))]
        let buf = self.socket.write_buffer_mut();

        Packet(payload).encode_with(buf, (self.capabilities, &mut self.sequence_id))
    }

    /// Returns `true` if queued packets have not been fully written.
    pub(crate) fn needs_flush(&self) -> bool {
        #[cfg(feature = "mysql-compression")]
        if self
            .deflater
            .as_ref()
            .is_some_and(|deflater| !deflater.staging.is_empty())
        {
            return true;
        }

        self.socket.needs_flush()
    }

    /// Wraps packets written since the last flush into compressed frames, if compression is on.
    fn seal(&mut self) {
        #[cfg(feature = "mysql-compression")]
        if let Some(deflater) = &mut self.deflater {
            deflater.seal(self.socket.write_buffer_mut());
        }
    }

    /// Writes all queued packets. Dropping the future pauses the write; the next call resumes it.
    pub(crate) async fn flush(&mut self) -> Result<(), Error> {
        self.seal();
        Ok(self.socket.flush().await?)
    }

    /// Flushes queued packets, then shuts down the write direction.
    pub(crate) async fn shutdown(&mut self) -> Result<(), Error> {
        self.seal();
        Ok(self.socket.close().await?)
    }

    // receive the next packet from the database server
    // may block (async) on more data from the server
    pub(crate) async fn recv_packet(&mut self) -> Result<Packet<Bytes>, Error> {
        // https://dev.mysql.com/doc/dev/mysql-server/8.0.12/page_protocol_basic_packets.html
        // https://mariadb.com/kb/en/library/0-packet/#standard-packet

        // The codec reassembles a payload split across parts, so a dropped receive loses
        // nothing.
        // With compression, packets after the first of a frame wait in the codec; the reader
        // asks it again after each packet, so they come out before the next read.
        let (payload, sequence_id) = self.socket.recv().await?;
        self.sequence_id = sequence_id.wrapping_add(1);

        // A reply within the same command continues the frame sequence too.
        #[cfg(feature = "mysql-compression")]
        if let Some(deflater) = &mut self.deflater
            && let Some(inflater) = &self.socket.decoder_mut().inflater
        {
            deflater.sequence_id = inflater.sequence_id.wrapping_add(1);
        }

        if payload.first().ok_or(err_protocol!("Packet empty"))?.eq(&0xff) {
            self.waiting.pop_front();

            // instead of letting this packet be looked at everywhere, we check here
            // and emit a proper Error
            return Err(MySqlDatabaseError(ErrPacket::decode_with(payload, self.capabilities)?).into());
        }

        Ok(Packet(payload))
    }

    pub(crate) async fn recv<'de, T>(&mut self) -> Result<T, Error>
    where
        T: ProtocolDecode<'de, Capabilities>,
    {
        self.recv_packet().await?.decode_with(self.capabilities)
    }

    pub(crate) async fn recv_ok(&mut self) -> Result<OkPacket, Error> {
        self.recv_packet().await?.ok()
    }

    pub(crate) async fn maybe_recv_eof(&mut self) -> Result<Option<EofPacket>, Error> {
        if self.capabilities.contains(Capabilities::DEPRECATE_EOF) {
            Ok(None)
        } else {
            self.recv().await.map(Some)
        }
    }

    async fn skip_result_metadata(&mut self, mut packet: Packet<Bytes>) -> Result<(), Error> {
        let num_columns: u64 = packet.get_uint_lenenc()?; // column count

        for _ in 0..num_columns {
            let _ = self.recv_packet().await?;
        }

        self.maybe_recv_eof().await?;

        Ok(())
    }
}

/// Splits received bytes into packets, reassembling payloads split across parts.
///
/// A payload of 16 MiB or more arrives as parts of exactly `0xFF_FF_FF` bytes followed by a
/// shorter one. The parts received so far live in the codec, so a dropped receive keeps them.
///
/// Once compression is on, received bytes are first unwrapped from compressed frames into a
/// buffer the codec also keeps.
#[derive(Default)]
pub(crate) struct MySqlCodec {
    partial: Option<BytesMut>,
    #[cfg(feature = "mysql-compression")]
    inflater: Option<Inflater>,
}

impl Decoder for MySqlCodec {
    /// The payload and the sequence id of its last part.
    type Item = (Bytes, u8);
    type Error = Error;

    fn decode(&mut self, buf: &mut BytesMut) -> Result<Option<(Bytes, u8)>, Error> {
        #[cfg(feature = "mysql-compression")]
        if let Some(inflater) = &mut self.inflater {
            loop {
                if let Some(packet) = decode_packet(&mut self.partial, &mut inflater.plain)? {
                    return Ok(Some(packet));
                }
                if !inflater.read_frame(buf)? {
                    return Ok(None);
                }
            }
        }

        decode_packet(&mut self.partial, buf)
    }
}

/// Takes the next packet out of `buf`, keeping the parts of a split payload in `partial`.
fn decode_packet(partial: &mut Option<BytesMut>, buf: &mut BytesMut) -> Result<Option<(Bytes, u8)>, Error> {
    loop {
        // every packet part starts with a 3-byte length and a 1-byte sequence id
        let Some(header) = buf.get(..4) else {
            buf.reserve(4 - buf.len());
            return Ok(None);
        };

        let len = usize::from(header[0]) | (usize::from(header[1]) << 8) | (usize::from(header[2]) << 16);
        let sequence_id = header[3];

        if buf.len() < 4 + len {
            // tell the reader how much more to read
            buf.reserve(4 + len - buf.len());
            return Ok(None);
        }

        buf.advance(4);
        let part = buf.split_to(len);

        let assembled = partial.as_ref().map_or(0, BytesMut::len);
        if assembled + len > MAX_PACKET_PAYLOAD_LEN {
            return Err(err_protocol!(
                "reassembled packet payload of {} bytes exceeds maximum packet payload of {MAX_PACKET_PAYLOAD_LEN} bytes",
                assembled + len
            ));
        }

        if len < MAX_PART_LEN {
            let payload = match partial.take() {
                None => part.freeze(),
                Some(mut payload) => {
                    payload.extend_from_slice(&part);
                    payload.freeze()
                }
            };
            return Ok(Some((payload, sequence_id)));
        }

        // a full part: more follow
        partial
            .get_or_insert_with(|| BytesMut::with_capacity(MAX_PART_LEN * 2))
            .extend_from_slice(&part);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(len: usize, sequence_id: u8, fill: u8) -> Vec<u8> {
        let mut part = u32::try_from(len).expect("length").to_le_bytes().to_vec();
        part[3] = sequence_id;
        part.extend(std::iter::repeat_n(fill, len));
        part
    }

    #[test]
    fn decodes_a_packet_once_it_has_fully_arrived() {
        let mut codec = MySqlCodec::default();
        let bytes = part(3, 7, b'x');

        let mut buf = BytesMut::from(&bytes[..5]);
        assert!(codec.decode(&mut buf).expect("decode").is_none());
        buf.extend_from_slice(&bytes[5..]);

        let (payload, sequence_id) = codec.decode(&mut buf).expect("decode").expect("packet");
        assert_eq!((&payload[..], sequence_id), (&b"xxx"[..], 7));
        assert!(buf.is_empty());
    }

    #[test]
    fn reassembles_a_payload_split_across_parts() {
        let mut codec = MySqlCodec::default();
        let mut bytes = part(MAX_PART_LEN, 0, b'a');
        bytes.extend(part(2, 1, b'b'));

        // Delivered in two reads, as if a receive was dropped between them.
        let split = MAX_PART_LEN + 4;
        let mut buf = BytesMut::from(&bytes[..split]);
        assert!(codec.decode(&mut buf).expect("decode").is_none());
        buf.extend_from_slice(&bytes[split..]);

        let (payload, sequence_id) = codec.decode(&mut buf).expect("decode").expect("packet");
        assert_eq!(payload.len(), MAX_PART_LEN + 2);
        assert_eq!(&payload[MAX_PART_LEN..], b"bb");
        assert_eq!(sequence_id, 1);
    }
}
