//! A framed protocol connection whose operations survive dropped futures.

use std::{error::Error, io};

use bytes::BytesMut;
#[cfg(feature = "tls")]
use karmaio::tls::{TlsConnector, rustls::pki_types::ServerName};
use karmaio::{
    buf::{BufResult, IoBufMut, IoVectoredBufMut},
    io::{
        AsyncRead,
        framed::{Decoder, Encoder, FramedRead, FramedReadParts, FramedWrite},
    },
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
    /// Always present, except while [`restart_reader`](Self::restart_reader) rebuilds it.
    reader: Option<FramedRead<Reader, D>>,
    writer: FramedWrite<WriteHalf, Raw>,
}

impl<D> Socket<D> {
    /// Frames `transport` with `decoder`, retaining at most `max_buffer` undecoded bytes.
    ///
    /// `max_buffer` must exceed the largest message the protocol can send, or receiving that
    /// message fails with `InvalidData`.
    pub(crate) fn new(transport: Transport, decoder: D, max_buffer: usize) -> Self {
        let (read, write) = karmaio::io::IntoOwnedSplit::into_split(transport);
        Self {
            reader: Some(framed_reader(Reader::new(read), decoder, max_buffer)),
            writer: FramedWrite::new(write, Raw),
        }
    }

    /// Returns the bytes queued for the next [`flush`](Self::flush).
    #[inline]
    pub(crate) fn write_buffer(&self) -> &BytesMut {
        self.writer.write_buffer()
    }

    /// Returns the bytes queued for the next [`flush`](Self::flush), to encode messages into.
    #[inline]
    pub(crate) fn write_buffer_mut(&mut self) -> &mut BytesMut {
        self.writer.write_buffer_mut()
    }

    #[inline]
    fn reader_mut(&mut self) -> &mut FramedRead<Reader, D> {
        self.reader.as_mut().expect("the socket has a reader")
    }

    /// Returns the decoder, to change how it decodes the bytes still to come.
    #[cfg(feature = "mysql-compression")]
    #[inline]
    pub(crate) fn decoder_mut(&mut self) -> &mut D {
        self.reader_mut().decoder_mut()
    }

    /// Returns `true` if queued output has not been fully written, including output whose
    /// [`flush`](Self::flush) was dropped part way.
    #[inline]
    pub(crate) fn needs_flush(&self) -> bool {
        !self.write_buffer().is_empty() || self.writer.is_writing()
    }

    /// Writes all queued output and flushes the transport.
    ///
    /// Dropping the returned future pauses the write; the next call resumes it.
    ///
    /// # Errors
    ///
    /// Returns the transport's write error.
    pub(crate) async fn flush(&mut self) -> io::Result<()> {
        Sink::<&[u8]>::flush(&mut self.writer).await
    }

    /// Flushes queued output, then shuts down the write direction. Over TLS this sends
    /// `close_notify` first.
    ///
    /// # Errors
    ///
    /// Returns the transport's write or shutdown error.
    pub(crate) async fn close(&mut self) -> io::Result<()> {
        Sink::<&[u8]>::close(&mut self.writer).await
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

        let reader = self.reader.take().expect("the socket has a reader");
        let max_buffer = reader.max_buffer_size();
        let reader = reader
            .try_into_parts()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the socket has a read in flight"))?;
        let writer = self
            .writer
            .try_into_parts()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the socket has a write in flight"))?;

        if !reader.read_buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the server sent unencrypted data before the TLS handshake",
            ));
        }

        let transport = Transport::reunite(reader.io.half, writer.io)?;
        let transport = transport.upgrade_tls(connector, server_name).await?;
        Ok(Self::new(transport, reader.decoder, max_buffer))
    }
}

impl<D: Decoder<Error: Error + 'static>> Socket<D> {
    /// Receives the next decoded message.
    ///
    /// Dropping the returned future pauses the read; the next call resumes it and yields the
    /// same message.
    ///
    /// # Errors
    ///
    /// Returns the decoder's error, or `UnexpectedEof` if the server closed the connection.
    pub(crate) async fn recv(&mut self) -> Result<D::Item, D::Error> {
        loop {
            match self.reader_mut().next().await {
                Some(Err(error)) if is_buffer_pool_empty(&error) => self.restart_reader(),
                Some(item) => return item,
                None => {
                    return Err(
                        io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection").into(),
                    );
                }
            }
        }
    }

    /// Replaces a reader that ended because the runtime's buffer pool was empty, and makes the
    /// next receive read into a buffer of the connection's own.
    ///
    /// Nothing is lost: the input is still in the kernel's socket buffer.
    fn restart_reader(&mut self) {
        let reader = self.reader.take().expect("the socket has a reader");
        let max_buffer = reader.max_buffer_size();
        // A reader that returned an error has no read in flight.
        let Ok(FramedReadParts {
            mut io,
            decoder,
            read_buf,
        }) = reader.try_into_parts()
        else {
            unreachable!("a failed reader has settled");
        };
        // Managed receives are used only while nothing is buffered.
        debug_assert!(read_buf.is_empty());
        io.skip_managed = true;
        self.reader = Some(framed_reader(io, decoder, max_buffer));
    }
}

fn framed_reader<D>(io: Reader, decoder: D, max_buffer: usize) -> FramedRead<Reader, D> {
    let mut reader = FramedRead::with_capacity(io, decoder, READ_CAPACITY);
    reader.set_max_buffer_size(max_buffer);
    reader
}

/// Returns `true` if `error` is, or was caused by, a receive that found the runtime's buffer
/// pool empty. Only Linux has the pool.
#[cfg(target_os = "linux")]
fn is_buffer_pool_empty(error: &(dyn Error + 'static)) -> bool {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if error
            .downcast_ref::<io::Error>()
            .is_some_and(karmaio::buf::is_buffer_pool_empty)
        {
            return true;
        }
        cause = error.source();
    }
    false
}

#[cfg(not(target_os = "linux"))]
fn is_buffer_pool_empty(_: &(dyn Error + 'static)) -> bool {
    false
}

/// The transport's read half, which can skip the runtime's buffer pool for one receive.
///
/// On Linux, a plain socket with nothing buffered receives into a buffer from a pool that every
/// socket of the runtime shares. The receive fails if more of them have input at once than the
/// pool has buffers.
struct Reader {
    half: ReadHalf,
    skip_managed: bool,
}

impl Reader {
    fn new(half: ReadHalf) -> Self {
        Self {
            half,
            skip_managed: false,
        }
    }
}

impl AsyncRead for Reader {
    async fn read<B: IoBufMut>(&mut self, buf: B) -> BufResult<usize, B> {
        self.half.read(buf).await
    }

    async fn read_vectored<V: IoVectoredBufMut>(&mut self, bufs: V) -> BufResult<usize, V> {
        self.half.read_vectored(bufs).await
    }

    #[cfg(target_os = "linux")]
    fn managed_reader(&mut self) -> Option<karmaio::io::ManagedReader<'_>> {
        if std::mem::take(&mut self.skip_managed) {
            return None;
        }
        self.half.managed_reader()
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
