//! Byte transports: TCP, Unix domain sockets, and TLS over TCP.

use std::{
    io,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
};

#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use karmaio::net::unix::UnixStream;
#[cfg(feature = "tls")]
use karmaio::tls::{
    ClientTlsReadHalf, ClientTlsStream, ClientTlsWriteHalf, TlsConnector, rustls::pki_types::ServerName,
};
use karmaio::{
    buf::{BufResult, IoBuf, IoBufMut, IoVectoredBuf, IoVectoredBufMut},
    io::{AsyncRead, AsyncWrite, IntoOwnedSplit},
    net::{
        split::{OwnedReadHalf, OwnedWriteHalf},
        tcp::TcpStream,
    },
};

/// An established connection to a database server.
pub(crate) enum Transport {
    /// Plain TCP.
    Tcp(TcpStream),
    /// A Unix domain socket.
    #[cfg(unix)]
    Unix(UnixStream),
    /// TLS over TCP.
    #[cfg(feature = "tls")]
    Tls(Box<ClientTlsStream<TcpStream>>),
}

impl Transport {
    /// Connects over TCP, resolving `host` if it is not an IP address.
    ///
    /// Each resolved address is tried in order until one connects. `TCP_NODELAY` is enabled,
    /// because database protocols exchange small request and response messages.
    ///
    /// # Errors
    ///
    /// Returns the resolver's error, or the error from the last address tried.
    pub(crate) async fn connect_tcp(host: &str, port: u16) -> io::Result<Self> {
        let mut last_error = None;

        for addr in resolve(host, port).await? {
            match TcpStream::connect(addr).await {
                Ok(stream) => {
                    stream.set_nodelay(true)?;
                    return Ok(Self::Tcp(stream));
                }
                Err(error) => last_error = Some(error),
            }
        }

        Err(last_error.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("no addresses found for host `{host}`"))
        }))
    }

    /// Connects to a Unix domain socket at `path`.
    ///
    /// # Errors
    ///
    /// Returns the error from connecting to the socket.
    #[cfg(unix)]
    pub(crate) async fn connect_unix(path: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self::Unix(UnixStream::connect(path).await?))
    }

    /// Writes `request`, then reads the server's one-byte reply.
    ///
    /// This is for plaintext negotiation before a protocol is framed, such as Postgres's
    /// `SSLRequest`. Exactly one byte is read, so nothing the server sends after it is consumed.
    ///
    /// # Errors
    ///
    /// Returns the transport's error, or `UnexpectedEof` if the server closed the connection.
    #[cfg(feature = "postgres")]
    pub(crate) async fn negotiate(&mut self, request: &[u8]) -> io::Result<u8> {
        use karmaio::io::AsyncWriteExt;

        let reply = match self {
            Self::Tcp(stream) => {
                stream.write_all(request.to_vec()).await.0?;
                stream.read(Vec::with_capacity(1)).await
            }
            #[cfg(unix)]
            Self::Unix(stream) => {
                stream.write_all(request.to_vec()).await.0?;
                stream.read(Vec::with_capacity(1)).await
            }
            #[cfg(feature = "tls")]
            Self::Tls(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "plaintext negotiation over an established TLS connection",
                ));
            }
        };

        let BufResult(result, buf) = reply;
        match (result?, buf.first()) {
            (1, Some(&byte)) => Ok(byte),
            _ => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the server closed the connection during negotiation",
            )),
        }
    }

    /// Performs a TLS handshake over this transport.
    ///
    /// # Errors
    ///
    /// Returns an error if the transport is not plain TCP, or if the handshake fails.
    #[cfg(feature = "tls")]
    pub(crate) async fn upgrade_tls(
        self,
        connector: &TlsConnector,
        server_name: ServerName<'static>,
    ) -> io::Result<Self> {
        match self {
            Self::Tcp(stream) => Ok(Self::Tls(Box::new(connector.connect(server_name, stream).await?))),
            #[cfg(unix)]
            Self::Unix(_) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "TLS over Unix domain sockets is not supported",
            )),
            Self::Tls(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the transport already uses TLS",
            )),
        }
    }

    /// Joins the halves produced by [`IntoOwnedSplit::into_split`] back into a transport.
    ///
    /// # Errors
    ///
    /// Returns an error if the halves come from different transports, or if an operation still
    /// owns one of them.
    #[cfg(feature = "tls")]
    #[cfg_attr(
        not(any(test, feature = "mysql")),
        expect(
            dead_code,
            reason = "used by MySQL, which upgrades to TLS part way through its handshake"
        )
    )]
    pub(crate) fn reunite(read: ReadHalf, write: WriteHalf) -> io::Result<Self> {
        use karmaio::io::ReuniteOwned;

        let joined = match (read, write) {
            (ReadHalf::Tcp(read), WriteHalf::Tcp(write)) => TcpStream::reunite(read, write).map(Self::Tcp).ok(),
            #[cfg(unix)]
            (ReadHalf::Unix(read), WriteHalf::Unix(write)) => UnixStream::reunite(read, write).map(Self::Unix).ok(),
            (ReadHalf::Tls(read), WriteHalf::Tls(write)) => ClientTlsStream::reunite(read, write)
                .map(|stream| Self::Tls(Box::new(stream)))
                .ok(),
            _ => None,
        };

        joined.ok_or_else(|| io::Error::other("the transport halves could not be rejoined"))
    }
}

impl IntoOwnedSplit for Transport {
    type ReadHalf = ReadHalf;
    type WriteHalf = WriteHalf;

    fn into_split(self) -> (ReadHalf, WriteHalf) {
        match self {
            Self::Tcp(stream) => {
                let (read, write) = stream.into_split();
                (ReadHalf::Tcp(read), WriteHalf::Tcp(write))
            }
            #[cfg(unix)]
            Self::Unix(stream) => {
                let (read, write) = stream.into_split();
                (ReadHalf::Unix(read), WriteHalf::Unix(write))
            }
            #[cfg(feature = "tls")]
            Self::Tls(stream) => {
                let (read, write) = stream.into_split();
                (ReadHalf::Tls(read), WriteHalf::Tls(write))
            }
        }
    }
}

/// The owned read half of a [`Transport`].
pub(crate) enum ReadHalf {
    Tcp(OwnedReadHalf<TcpStream>),
    #[cfg(unix)]
    Unix(OwnedReadHalf<UnixStream>),
    #[cfg(feature = "tls")]
    Tls(ClientTlsReadHalf<TcpStream>),
}

/// The owned write half of a [`Transport`].
pub(crate) enum WriteHalf {
    Tcp(OwnedWriteHalf<TcpStream>),
    #[cfg(unix)]
    Unix(OwnedWriteHalf<UnixStream>),
    #[cfg(feature = "tls")]
    Tls(ClientTlsWriteHalf<TcpStream>),
}

impl AsyncRead for ReadHalf {
    async fn read<B: IoBufMut>(&mut self, buf: B) -> BufResult<usize, B> {
        match self {
            Self::Tcp(half) => half.read(buf).await,
            #[cfg(unix)]
            Self::Unix(half) => half.read(buf).await,
            #[cfg(feature = "tls")]
            Self::Tls(half) => half.read(buf).await,
        }
    }

    async fn read_vectored<V: IoVectoredBufMut>(&mut self, bufs: V) -> BufResult<usize, V> {
        match self {
            Self::Tcp(half) => half.read_vectored(bufs).await,
            #[cfg(unix)]
            Self::Unix(half) => half.read_vectored(bufs).await,
            #[cfg(feature = "tls")]
            Self::Tls(half) => half.read_vectored(bufs).await,
        }
    }

    // Plain sockets wait through managed receives, so an idle connection holds no receive
    // buffer. TLS decrypts into its own buffers and has no managed path.
    #[cfg(target_os = "linux")]
    fn managed_reader(&mut self) -> Option<karmaio::io::ManagedReader<'_>> {
        match self {
            Self::Tcp(half) => half.managed_reader(),
            #[cfg(unix)]
            Self::Unix(half) => half.managed_reader(),
            #[cfg(feature = "tls")]
            Self::Tls(_) => None,
        }
    }
}

impl AsyncWrite for WriteHalf {
    async fn write<B: IoBuf>(&mut self, buf: B) -> BufResult<usize, B> {
        match self {
            Self::Tcp(half) => half.write(buf).await,
            #[cfg(unix)]
            Self::Unix(half) => half.write(buf).await,
            #[cfg(feature = "tls")]
            Self::Tls(half) => half.write(buf).await,
        }
    }

    async fn write_vectored<V: IoVectoredBuf>(&mut self, bufs: V) -> BufResult<usize, V> {
        match self {
            Self::Tcp(half) => half.write_vectored(bufs).await,
            #[cfg(unix)]
            Self::Unix(half) => half.write_vectored(bufs).await,
            #[cfg(feature = "tls")]
            Self::Tls(half) => half.write_vectored(bufs).await,
        }
    }

    async fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(half) => half.flush().await,
            #[cfg(unix)]
            Self::Unix(half) => half.flush().await,
            #[cfg(feature = "tls")]
            Self::Tls(half) => half.flush().await,
        }
    }

    async fn shutdown(&mut self) -> io::Result<()> {
        match self {
            Self::Tcp(half) => half.shutdown().await,
            #[cfg(unix)]
            Self::Unix(half) => half.shutdown().await,
            #[cfg(feature = "tls")]
            Self::Tls(half) => half.shutdown().await,
        }
    }
}

/// Resolves `host` to socket addresses.
///
/// IP addresses are used directly. Host names are resolved with the system resolver on
/// karmaio's blocking pool, because resolution blocks.
async fn resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }

    let host = host.to_owned();
    karmaio::runtime::spawn_blocking(move || (host.as_str(), port).to_socket_addrs().map(Iterator::collect))
        .await
        .map_err(|error| io::Error::other(format!("host name resolution failed: {error}")))?
}
