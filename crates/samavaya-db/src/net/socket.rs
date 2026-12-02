//! A framed protocol connection whose operations survive dropped futures.

use std::{future::poll_fn, io, pin::Pin};

use bytes::Bytes;
use karmaio::io::{
    Sink, StreamExt,
    framed::{Decoder, Encoder, Framed, FramedReader, FramedWriter, RecvBuf, RecvLimits, SendLimits, SendQueue},
};
#[cfg(feature = "tls")]
use karmaio::tls::{TlsConnector, rustls::pki_types::ServerName};

use super::transport::{ReadHalf, Transport, WriteHalf};

/// A protocol connection: decoded messages in, encoded bytes out.
///
/// Each direction keeps its in-flight operation inside the socket. Dropping a
/// [`recv`](Self::recv), [`flush`](Self::flush) or [`close`](Self::close) future pauses that
/// operation; the next call resumes it. No received bytes are lost and no queued bytes are
/// written twice, including over TLS, so a protocol layer can always drain a reply it stopped
/// waiting for.
///
/// Outbound messages are queued with [`write`](Self::write) and
/// [`write_owned`](Self::write_owned), then sent by [`flush`](Self::flush).
pub(crate) struct Socket<D> {
    framed: Framed<ReadHalf, WriteHalf, D, Outbound>,
}

/// The components of a settled [`Socket`].
#[cfg(feature = "tls")]
pub(crate) struct SocketParts<D> {
    /// The connection.
    pub(crate) transport: Transport,
    /// Received bytes not yet decoded.
    pub(crate) buf: RecvBuf,
    /// The decoder.
    pub(crate) decoder: D,
    /// The send queue, which holds no unsent output.
    pub(crate) queue: SendQueue<Bytes>,
}

impl<D> Socket<D> {
    /// Frames `transport` with `decoder`, retaining at most `limits.max_retained` undecoded bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if `limits` are invalid.
    pub(crate) fn new(transport: Transport, decoder: D, limits: RecvLimits) -> io::Result<Self> {
        let queue = SendQueue::new(SendLimits::default())?;
        Ok(Self::from_parts(transport, decoder, RecvBuf::new(limits)?, queue))
    }

    /// Rebuilds a socket from a transport and previously settled buffers.
    pub(crate) fn from_parts(transport: Transport, decoder: D, buf: RecvBuf, queue: SendQueue<Bytes>) -> Self {
        let (read, write) = karmaio::io::IntoOwnedSplit::into_split(transport);
        let reader = FramedReader::with_buf(read, decoder, buf);
        let writer = FramedWriter::with_queue(write, Outbound, queue);
        Self {
            framed: Framed::from_halves(reader, writer),
        }
    }

    /// Queues a copy of `bytes`. Small messages are coalesced into one write.
    #[inline]
    pub(crate) fn write(&mut self, bytes: &[u8]) {
        self.queue(Out::Copy(bytes));
    }

    /// Queues `bytes` without copying, for large payloads.
    #[inline]
    pub(crate) fn write_owned(&mut self, bytes: Bytes) {
        self.queue(Out::Owned(bytes));
    }

    fn queue(&mut self, out: Out<'_>) {
        // `Outbound::encode` never fails; it only appends to the queue.
        let _ = self.framed.enqueue(out);
    }

    /// Writes all queued output and flushes the transport.
    ///
    /// Dropping the returned future pauses the write; the next call resumes it.
    ///
    /// # Errors
    ///
    /// Returns the transport's write error.
    pub(crate) async fn flush(&mut self) -> io::Result<()> {
        poll_fn(|cx| Sink::<Out<'static>>::poll_flush(Pin::new(&mut self.framed), cx)).await
    }

    /// Flushes queued output, then shuts down the write direction. Over TLS this sends
    /// `close_notify` first.
    ///
    /// # Errors
    ///
    /// Returns the transport's write or shutdown error.
    pub(crate) async fn close(mut self) -> io::Result<()> {
        poll_fn(|cx| Sink::<Out<'static>>::poll_close(Pin::new(&mut self.framed), cx)).await
    }

    /// Decomposes the socket while neither direction has an operation in flight.
    ///
    /// # Errors
    ///
    /// Returns an error if a read is in flight, if output is still queued, or if the transport
    /// halves cannot be rejoined. The socket is dropped in that case.
    #[cfg(feature = "tls")]
    pub(crate) fn try_into_parts(self) -> io::Result<SocketParts<D>> {
        if self.framed.writer().has_pending_output() || self.framed.writer().is_writing() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the socket has unsent output",
            ));
        }

        let (reader, writer) = self.framed.split();
        let reader = reader
            .try_into_parts()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the socket has a read in flight"))?;
        let writer = writer
            .try_into_parts()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the socket has a write in flight"))?;

        Ok(SocketParts {
            transport: Transport::reunite(reader.io, writer.io)?,
            buf: reader.buf,
            decoder: reader.decoder,
            queue: writer.queue,
        })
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
    pub(crate) async fn upgrade_tls(
        mut self,
        connector: &TlsConnector,
        server_name: ServerName<'static>,
    ) -> io::Result<Self> {
        self.flush().await?;
        let parts = self.try_into_parts()?;

        if !parts.buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the server sent unencrypted data before the TLS handshake",
            ));
        }

        let transport = parts.transport.upgrade_tls(connector, server_name).await?;
        Ok(Self::from_parts(transport, parts.decoder, parts.buf, parts.queue))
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
        match self.framed.next().await {
            Some(item) => item,
            None => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection").into()),
        }
    }
}

/// The socket's encoder: copies borrowed bytes and queues owned buffers.
struct Outbound;

/// One piece of outbound data.
enum Out<'a> {
    Copy(&'a [u8]),
    Owned(Bytes),
}

impl<'a> Encoder<Out<'a>, Bytes> for Outbound {
    // Encoding cannot fail. karmaio requires the error type to absorb transport errors.
    type Error = io::Error;

    #[inline]
    fn encode(&mut self, out: Out<'a>, dst: &mut SendQueue<Bytes>) -> io::Result<()> {
        match out {
            Out::Copy(bytes) => dst.extend_from_slice(bytes),
            Out::Owned(bytes) => dst.push(bytes),
        }
        Ok(())
    }
}
