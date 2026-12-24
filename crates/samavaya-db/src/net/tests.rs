//! Socket and transport tests over real loopback connections.
//!
//! The cancellation tests drop a `recv` or `flush` future while its I/O is in flight, then call
//! again and check that nothing was lost or written twice. Timing is generous: a test server
//! pauses for [`PAUSE`] where the client gives up after [`STALL`].

use std::{future::Future, io, net::SocketAddr, time::Duration};

use karmaio::{
    buf::BufResult,
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, framed::LengthDelimitedCodec},
    net::tcp::TcpListener,
    runtime::spawn_local,
    time::{sleep, timeout},
};

use super::{socket::Socket, transport::Transport};

/// How long the client waits on an operation it expects to stall.
const STALL: Duration = Duration::from_millis(50);
/// How long a test server pauses mid-exchange. Comfortably longer than [`STALL`].
const PAUSE: Duration = Duration::from_millis(250);
/// Large enough that the kernel cannot buffer the whole write.
const LARGE: usize = 16 * 1024 * 1024;

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

/// Frames `payload` with the 4-byte big-endian length prefix `LengthDelimitedCodec` expects.
fn frame(payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).expect("payload fits a u32 length");
    let mut frame = len.to_be_bytes().to_vec();
    frame.extend_from_slice(payload);
    frame
}

/// A payload whose bytes depend on their position, so lost or repeated bytes are detected.
fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

async fn listen() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local address");
    (listener, addr)
}

fn socket(transport: Transport) -> Socket<LengthDelimitedCodec> {
    Socket::new(transport, LengthDelimitedCodec::new(), 1024 * 1024)
}

async fn send<S: AsyncWrite>(stream: &mut S, bytes: Vec<u8>) {
    stream.write_all(bytes).await.0.expect("server write");
}

async fn recv_exact<S: AsyncRead>(stream: &mut S, len: usize) -> Vec<u8> {
    let BufResult(result, buf) = stream.read_exact(Vec::with_capacity(len)).await;
    result.expect("server read");
    buf
}

async fn assert_eof<S: AsyncRead>(stream: &mut S) {
    let BufResult(result, _) = stream.read(Vec::with_capacity(64)).await;
    assert_eq!(
        result.expect("server read"),
        0,
        "the client sent bytes after its last message"
    );
}

/// Sends a frame in two parts with a pause between them, then a second frame.
async fn send_split_frame<S: AsyncWrite>(stream: &mut S) {
    let first = frame(b"hello world");
    send(stream, first[..6].to_vec()).await;
    sleep(PAUSE).await;
    send(stream, first[6..].to_vec()).await;
    send(stream, frame(b"second")).await;
}

/// Drops a `recv` while half a frame has arrived, then receives both frames intact and in order.
async fn assert_recv_resumes(socket: &mut Socket<LengthDelimitedCodec>) {
    let stalled = timeout(STALL, socket.recv()).await;
    assert!(stalled.is_err(), "recv completed before the rest of the frame was sent");

    assert_eq!(socket.recv().await.expect("first frame"), "hello world");
    assert_eq!(socket.recv().await.expect("second frame"), "second");
}

/// Waits before reading so the client's write stalls, then checks the large frame arrives exactly
/// once and acknowledges it.
async fn recv_large_frame<S: AsyncRead + AsyncWrite>(stream: &mut S) {
    sleep(PAUSE).await;
    let received = recv_exact(stream, 4 + LARGE).await;
    assert!(received == frame(&pattern(LARGE)), "the large frame arrived corrupted");
    send(stream, frame(b"ok")).await;
    assert_eof(stream).await;
}

/// Drops a `flush` while the large frame is partly written, then finishes it.
async fn assert_flush_resumes(mut socket: Socket<LengthDelimitedCodec>) {
    socket.write_buffer_mut().extend_from_slice(&frame(&pattern(LARGE)));

    let stalled = timeout(STALL, socket.flush()).await;
    assert!(
        stalled.is_err(),
        "the large write completed before the server started reading"
    );

    socket.flush().await.expect("resumed flush");
    assert_eq!(socket.recv().await.expect("acknowledgement"), "ok");
    socket.close().await.expect("close");
}

#[test]
fn recv_resumes_after_a_dropped_future() {
    run(async {
        let (listener, addr) = listen().await;
        let server = spawn_local(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            send_split_frame(&mut stream).await;
        });

        let mut socket = socket(Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect"));
        assert_recv_resumes(&mut socket).await;
        server.await.expect("server");
    });
}

#[test]
fn flush_resumes_after_a_dropped_future() {
    run(async {
        let (listener, addr) = listen().await;
        let server = spawn_local(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            recv_large_frame(&mut stream).await;
        });

        let transport = Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect");
        assert_flush_resumes(socket(transport)).await;
        server.await.expect("server");
    });
}

#[test]
fn flush_sends_every_queued_message_in_order() {
    run(async {
        let (listener, addr) = listen().await;
        let server = spawn_local(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut expected = frame(b"one");
            expected.extend_from_slice(&frame(b"two"));
            expected.extend_from_slice(&frame(b"three"));
            assert_eq!(recv_exact(&mut stream, expected.len()).await, expected);
            assert_eof(&mut stream).await;
        });

        let transport = Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect");
        let mut socket = socket(transport);
        socket.write_buffer_mut().extend_from_slice(&frame(b"one"));
        socket.write_buffer_mut().extend_from_slice(&frame(b"two"));
        socket.write_buffer_mut().extend_from_slice(&frame(b"three"));
        socket.close().await.expect("close");
        server.await.expect("server");
    });
}

#[test]
fn recv_reports_unexpected_eof_when_the_server_closes() {
    run(async {
        let (listener, addr) = listen().await;
        let server = spawn_local(async move {
            drop(listener.accept().await.expect("accept"));
        });

        let mut socket = socket(Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect"));
        let error = socket.recv().await.expect_err("the server closed the connection");
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        server.await.expect("server");
    });
}

#[test]
fn connect_tcp_resolves_host_names() {
    run(async {
        let (listener, addr) = listen().await;
        let server = spawn_local(async move {
            listener.accept().await.expect("accept");
        });

        // `localhost` may resolve to `::1` first; the IPv4 listener is reached by trying the
        // next address.
        let transport = Transport::connect_tcp("localhost", addr.port()).await.expect("connect");
        assert!(matches!(transport, Transport::Tcp(_)));
        server.await.expect("server");
    });
}

#[test]
fn connect_tcp_reports_refused_connections() {
    run(async {
        let (listener, addr) = listen().await;
        drop(listener);

        let Err(error) = Transport::connect_tcp("127.0.0.1", addr.port()).await else {
            panic!("connected to a closed port");
        };
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
    });
}

/// Runs `future` on a runtime whose receives share a single pooled buffer.
#[cfg(target_os = "linux")]
fn run_with_one_pooled_buffer<F: Future>(future: F) -> F::Output {
    karmaio::RuntimeBuilder::new()
        .buffer_pool_size(1)
        .build()
        .expect("runtime")
        .block_on(future)
}

#[cfg(target_os = "linux")]
#[test]
fn recv_continues_when_the_buffer_pool_is_empty() {
    run_with_one_pooled_buffer(async {
        let (listener, addr) = listen().await;
        let mut peers = Vec::new();
        let mut sockets = Vec::new();
        for _ in 0..16 {
            sockets.push(socket(
                Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect"),
            ));
            peers.push(listener.accept().await.expect("accept").0);
        }

        // The second round checks that a socket keeps working after it found the pool empty.
        for _ in 0..2 {
            for peer in &mut peers {
                send(peer, frame(&pattern(5000))).await;
                send(peer, frame(b"second")).await;
            }

            // Submitted together, so they complete before the one buffer comes back.
            let receives: Vec<_> = sockets
                .drain(..)
                .map(|mut socket| {
                    spawn_local(async move {
                        assert_eq!(socket.recv().await.expect("first frame"), pattern(5000));
                        assert_eq!(socket.recv().await.expect("second frame"), &b"second"[..]);
                        socket
                    })
                })
                .collect();
            for receive in receives {
                sockets.push(receive.await.expect("receive"));
            }
        }
    });
}

#[cfg(target_os = "linux")]
#[test]
fn recv_resumes_after_a_dropped_future_when_the_buffer_pool_is_empty() {
    run_with_one_pooled_buffer(async {
        let (listener, addr) = listen().await;
        let server = spawn_local(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let (mut other, _) = listener.accept().await.expect("accept");
            send(&mut other, b"x".to_vec()).await;
            sleep(STALL).await;
            send_split_frame(&mut stream).await;
        });

        let mut socket = socket(Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect"));
        // Holds the pool's only buffer, so every receive on `socket` finds the pool empty.
        let other = karmaio::net::tcp::TcpStream::connect(addr).await.expect("connect");
        let lease = other.recv_managed(0).await.expect("managed receive").expect("a buffer");

        assert_recv_resumes(&mut socket).await;
        server.await.expect("server");
        drop(lease);
    });
}

/// A Unix socket path unique to this process and test, removed when dropped.
#[cfg(unix)]
struct SocketPath(std::path::PathBuf);

#[cfg(unix)]
impl SocketPath {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!("samavaya-{}-{id}.sock", std::process::id())))
    }
}

#[cfg(unix)]
impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(unix)]
mod unix {
    use karmaio::net::unix::UnixListener;

    use super::*;

    #[test]
    fn recv_resumes_after_a_dropped_future_over_unix_sockets() {
        run(async {
            let path = SocketPath::new();
            let listener = UnixListener::bind(&path.0).expect("bind");
            let server = spawn_local(async move {
                let mut stream = listener.accept().await.expect("accept");
                send_split_frame(&mut stream).await;
            });

            let mut socket = socket(Transport::connect_unix(&path.0).await.expect("connect"));
            assert_recv_resumes(&mut socket).await;
            server.await.expect("server");
        });
    }
}

#[cfg(feature = "tls")]
mod tls {
    use std::sync::Arc;

    use karmaio::net::tcp::TcpStream;
    use karmaio::tls::{
        ServerTlsStream, TlsAcceptor, TlsConnector,
        rustls::{
            ClientConfig, RootCertStore, ServerConfig,
            crypto::CryptoProvider,
            pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName},
        },
    };

    use super::*;
    use crate::error::Error;
    use crate::net::tls as net_tls;

    const CA_DER: &[u8] = include_bytes!("../../tests/fixtures/tls/ca.der");
    const LOCALHOST_DER: &[u8] = include_bytes!("../../tests/fixtures/tls/localhost.der");
    const LOCALHOST_KEY_DER: &[u8] = include_bytes!("../../tests/fixtures/tls/localhost-key.der");

    fn provider() -> Arc<CryptoProvider> {
        Arc::new(rustls_graviola::default_provider())
    }

    fn connector() -> TlsConnector {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(CA_DER.to_vec())).expect("test CA");
        let config = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        TlsConnector::from(Arc::new(config))
    }

    fn acceptor() -> TlsAcceptor {
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(LOCALHOST_KEY_DER.to_vec()));
        let config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .expect("protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![CertificateDer::from(LOCALHOST_DER.to_vec())], key)
            .expect("test certificate");
        TlsAcceptor::from(Arc::new(config))
    }

    fn localhost() -> ServerName<'static> {
        ServerName::try_from("localhost").expect("server name")
    }

    async fn accept_tls(listener: TcpListener) -> ServerTlsStream<TcpStream> {
        let (stream, _) = listener.accept().await.expect("accept");
        acceptor().accept(stream).await.expect("server handshake")
    }

    async fn connect_tls(addr: SocketAddr) -> Socket<LengthDelimitedCodec> {
        let transport = Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect");
        let transport = transport
            .upgrade_tls(&connector(), localhost())
            .await
            .expect("client handshake");
        socket(transport)
    }

    #[test]
    fn recv_resumes_after_a_dropped_future_over_tls() {
        run(async {
            let (listener, addr) = listen().await;
            let server = spawn_local(async move {
                let mut stream = accept_tls(listener).await;
                send_split_frame(&mut stream).await;
            });

            let mut socket = connect_tls(addr).await;
            assert_recv_resumes(&mut socket).await;
            server.await.expect("server");
        });
    }

    #[test]
    fn flush_resumes_after_a_dropped_future_over_tls() {
        run(async {
            let (listener, addr) = listen().await;
            let server = spawn_local(async move {
                let mut stream = accept_tls(listener).await;
                recv_large_frame(&mut stream).await;
            });

            assert_flush_resumes(connect_tls(addr).await).await;
            server.await.expect("server");
        });
    }

    #[test]
    fn upgrade_tls_continues_the_protocol_after_plaintext_negotiation() {
        run(async {
            let (listener, addr) = listen().await;
            let server = spawn_local(async move {
                let (mut stream, _) = listener.accept().await.expect("accept");
                send(&mut stream, frame(b"tls?")).await;
                assert_eq!(recv_exact(&mut stream, 4 + 3).await, frame(b"yes"));

                let mut stream = acceptor().accept(stream).await.expect("server handshake");
                send(&mut stream, frame(b"secure")).await;
                assert_eq!(recv_exact(&mut stream, 4 + 3).await, frame(b"ack"));
            });

            let transport = Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect");
            let mut socket = socket(transport);
            assert_eq!(socket.recv().await.expect("negotiation"), "tls?");
            socket.write_buffer_mut().extend_from_slice(&frame(b"yes"));

            let mut socket = socket.upgrade_tls(&connector(), localhost()).await.expect("upgrade");
            assert_eq!(socket.recv().await.expect("secure frame"), "secure");
            socket.write_buffer_mut().extend_from_slice(&frame(b"ack"));
            socket.flush().await.expect("flush");
            server.await.expect("server");
        });
    }

    #[test]
    fn upgrade_tls_rejects_unencrypted_bytes_received_early() {
        run(async {
            let (listener, addr) = listen().await;
            let server = spawn_local(async move {
                let (mut stream, _) = listener.accept().await.expect("accept");
                // One write, so the client receives the injected frame with the negotiation.
                let mut bytes = frame(b"tls?");
                bytes.extend_from_slice(&frame(b"injected"));
                send(&mut stream, bytes).await;
                sleep(PAUSE).await;
            });

            let transport = Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect");
            let mut socket = socket(transport);
            assert_eq!(socket.recv().await.expect("negotiation"), "tls?");

            let Err(error) = socket.upgrade_tls(&connector(), localhost()).await else {
                panic!("upgraded despite unencrypted bytes received before the handshake");
            };
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            server.await.expect("server");
        });
    }

    /// Builds a connector the way the drivers do, with the process-wide default provider.
    async fn driver_connector(
        root_certs: Option<&net_tls::RootCerts>,
        verify_hostname: bool,
    ) -> Result<TlsConnector, Error> {
        let _ = rustls_graviola::default_provider().install_default();
        net_tls::connector(net_tls::TlsConfig {
            accept_invalid_certs: false,
            accept_invalid_hostnames: !verify_hostname,
            root_certs,
            client_cert_path: None,
            client_key_path: None,
        })
        .await
    }

    fn ca_pem() -> net_tls::RootCerts {
        use base64::Engine as _;

        let encoded = base64::engine::general_purpose::STANDARD.encode(CA_DER);
        let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
        for line in encoded.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(line).expect("base64"));
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
        net_tls::RootCerts::Certificates(net_tls::CertificateInput::Inline(pem.into_bytes()))
    }

    /// Runs a handshake with the test server, which presents a certificate from the test CA.
    async fn handshake(connector: TlsConnector) -> io::Result<()> {
        let (listener, addr) = listen().await;
        let server = spawn_local(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let _ = acceptor().accept(stream).await;
        });

        let transport = Transport::connect_tcp("127.0.0.1", addr.port()).await.expect("connect");
        let result = transport.upgrade_tls(&connector, localhost()).await.map(drop);
        server.await.expect("server");
        result
    }

    #[test]
    fn verifying_without_root_certificates_is_refused() {
        run(async {
            for verify_hostname in [false, true] {
                let result = driver_connector(None, verify_hostname).await;
                assert!(matches!(result, Err(Error::Configuration(_))), "{:?}", result.err());
            }
        });
    }

    #[test]
    fn a_root_certificate_input_without_certificates_is_refused() {
        run(async {
            let empty = net_tls::RootCerts::Certificates(net_tls::CertificateInput::Inline(Vec::new()));
            let result = driver_connector(Some(&empty), true).await;
            assert!(matches!(result, Err(Error::Configuration(_))), "{:?}", result.err());
        });
    }

    #[test]
    fn the_given_root_certificates_verify_the_server() {
        run(async {
            for verify_hostname in [false, true] {
                let connector = driver_connector(Some(&ca_pem()), verify_hostname)
                    .await
                    .expect("connector");
                handshake(connector).await.expect("handshake");
            }
        });
    }

    #[test]
    fn system_root_certificates_need_host_name_verification() {
        run(async {
            let result = driver_connector(Some(&net_tls::RootCerts::System), false).await;
            assert!(matches!(result, Err(Error::Configuration(_))), "{:?}", result.err());
        });
    }

    #[test]
    fn system_root_certificates_reject_a_private_ca() {
        run(async {
            // Without a system store at all, building the connector fails instead.
            if let Ok(connector) = driver_connector(Some(&net_tls::RootCerts::System), true).await {
                assert!(handshake(connector).await.is_err(), "trusted the test CA");
            }
        });
    }

    #[cfg(unix)]
    #[test]
    fn upgrade_tls_is_unsupported_over_unix_sockets() {
        run(async {
            let path = SocketPath::new();
            let _listener = karmaio::net::unix::UnixListener::bind(&path.0).expect("bind");
            let transport = Transport::connect_unix(&path.0).await.expect("connect");

            let Err(error) = transport.upgrade_tls(&connector(), localhost()).await else {
                panic!("upgraded a Unix socket to TLS");
            };
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        });
    }
}
