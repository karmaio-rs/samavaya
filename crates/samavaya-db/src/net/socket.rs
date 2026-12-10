//! A framed protocol connection whose operations survive dropped futures.

use std::io;

use bytes::BytesMut;
#[cfg(feature = "tls")]
use karmaio::tls::{TlsConnector, rustls::pki_types::ServerName};
use karmaio::{
    io::framed::{Decoder, Encoder, Framed, FramedRead, FramedWrite},
    stream::{Sink, Stream},
};

use super::transport::{ReadHalf, Transport, WriteHalf};

/// Bytes read from the transport at a time.
const READ_CAPACITY: usize = 8 * 1024;

/// A protocol connection: decoded messages in, encoded bytes out.
///
/// Each direction keeps its in-flight operation inside the socket. Dropping a
/// [`recv`](Self::recv), [`flush`](Self::flush) or [`close`](Self::close) future pauses that
/// operation; the next call resumes it. No received bytes are lost and no queued bytes are
/// written twice, including over TLS, so a protocol layer can always drain a reply it stopped
/// waiting for.
///
/// Outbound messages are encoded straight into [`write_buffer_mut`](Self::write_buffer_mut) and
/// sent by [`flush`](Self::flush).
pub(crate) struct Socket<D> {
    framed: Framed<ReadHalf, WriteHalf, D, Raw>,
    #[cfg(feature = "tls")]
    #[cfg_attr(
        not(any(test, feature = "mysql")),
        expect(dead_code, reason = "read by `upgrade_tls`, which MySQL uses")
    )]
    max_buffer: usize,
}

impl<D> Socket<D> {
    /// Frames `transport` with `decoder`, retaining at most `max_buffer` undecoded bytes.
    ///
    /// `max_buffer` must exceed the largest message the protocol can send, or receiving that
    /// message fails with `InvalidData`.
    pub(crate) fn new(transport: Transport, decoder: D, max_buffer: usize) -> Self {
        let (read, write) = karmaio::io::IntoOwnedSplit::into_split(transport);
        let mut reader = FramedRead::with_capacity(read, decoder, READ_CAPACITY);
        reader.set_max_buffer_size(max_buffer);

        Self {
            framed: Framed::from_halves(reader, FramedWrite::new(write, Raw)),
            #[cfg(feature = "tls")]
            max_buffer,
        }
    }

    /// Returns the bytes queued for the next [`flush`](Self::flush).
    #[inline]
    pub(crate) fn write_buffer(&self) -> &BytesMut {
        self.framed.write_half().write_buffer()
    }

    /// Returns the bytes queued for the next [`flush`](Self::flush), to encode messages into.
    #[inline]
    pub(crate) fn write_buffer_mut(&mut self) -> &mut BytesMut {
        self.framed.write_half_mut().write_buffer_mut()
    }

    /// Returns the decoder, to change how it decodes the bytes still to come.
    #[cfg(feature = "mysql-compression")]
    #[inline]
    pub(crate) fn decoder_mut(&mut self) -> &mut D {
        self.framed.read_half_mut().decoder_mut()
    }

    /// Returns `true` if queued output has not been fully written, including output whose
    /// [`flush`](Self::flush) was dropped part way.
    #[inline]
    pub(crate) fn needs_flush(&self) -> bool {
        !self.write_buffer().is_empty() || self.framed.write_half().is_writing()
    }

    /// Writes all queued output and flushes the transport.
    ///
    /// Dropping the returned future pauses the write; the next call resumes it.
    ///
    /// # Errors
    ///
    /// Returns the transport's write error.
    pub(crate) async fn flush(&mut self) -> io::Result<()> {
        Sink::<&[u8]>::flush(self.framed.write_half_mut()).await
    }

    /// Flushes queued output, then shuts down the write direction. Over TLS this sends
    /// `close_notify` first.
    ///
    /// # Errors
    ///
    /// Returns the transport's write or shutdown error.
    pub(crate) async fn close(&mut self) -> io::Result<()> {
        Sink::<&[u8]>::close(self.framed.write_half_mut()).await
    }

    /// Flushes queued output, then performs a TLS handshake over the connection.
    ///
    /// The server must not send anything between the plaintext negotiation and the handshake.
    /// Bytes received early could have been injected by an attacker, so they are rejected
    /// rather than decoded as if they had arrived over TLS.
    ///
    /// # Errors
    ///
    /// Returns an error if the flush fails, a read is in flight, plaintext bytes were received
    /// but not decoded, the transport is not plain TCP, or the handshake fails.
    #[cfg(feature = "tls")]
    #[cfg_attr(
        not(any(test, feature = "mysql")),
        expect(
            dead_code,
            reason = "used by MySQL, which upgrades to TLS part way through its handshake"
        )
    )]
    pub(crate) async fn upgrade_tls(
        mut self,
        connector: &TlsConnector,
        server_name: ServerName<'static>,
    ) -> io::Result<Self> {
        self.flush().await?;

        let max_buffer = self.max_buffer;
        let (reader, writer) = self.framed.split();
        let reader = reader
            .try_into_parts()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the socket has a read in flight"))?;
        let writer = writer
            .try_into_parts()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the socket has a write in flight"))?;

        if !reader.read_buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the server sent unencrypted data before the TLS handshake",
            ));
        }

        let transport = Transport::reunite(reader.io, writer.io)?;
        let transport = transport.upgrade_tls(connector, server_name).await?;
        Ok(Self::new(transport, reader.decoder, max_buffer))
    }
}

impl<D: Decoder> Socket<D> {
    /// Receives the next decoded message.
    ///
    /// Dropping the returned future pauses the read; the next call resumes it and yields the
    /// same message.
    ///
    /// # Errors
    ///
    /// Returns the decoder's error, or `UnexpectedEof` if the server closed the connection.
    pub(crate) async fn recv(&mut self) -> Result<D::Item, D::Error> {
        match self.framed.read_half_mut().next().await {
            Some(item) => item,
            None => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection").into()),
        }
    }
}

/// The socket's encoder. Messages are encoded into the write buffer directly, so it only
/// gives the writer an item type to flush with.
struct Raw;

impl<'a> Encoder<&'a [u8]> for Raw {
    type Error = io::Error;

    #[inline]
    fn encode(&mut self, bytes: &'a [u8], dst: &mut BytesMut) -> io::Result<()> {
        dst.extend_from_slice(bytes);
        Ok(())
    }
}
