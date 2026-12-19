// Ported from SQLx: sqlx-postgres/src/connection/tls.rs

use crate::error::Error;
use crate::net::tls::{self, RootCerts};
use crate::net::transport::Transport;

use crate::postgres::message::SslRequest;
use crate::postgres::{PgConnectOptions, PgSslMode};

/// Negotiates TLS over a fresh TCP connection, as the SSL mode in `options` requires.
pub(super) async fn maybe_upgrade(mut transport: Transport, options: &PgConnectOptions) -> Result<Transport, Error> {
    // https://www.postgresql.org/docs/12/libpq-ssl.html#LIBPQ-SSL-SSLMODE-STATEMENTS
    match ssl_mode(options)? {
        // FIXME: Implement ALLOW
        PgSslMode::Allow | PgSslMode::Disable => return Ok(transport),

        PgSslMode::Prefer => {
            if !can_build_connector(options) {
                tracing::debug!("TLS is preferred but no Rustls config or crypto provider is available; not using TLS");
                return Ok(transport);
            }

            // try upgrade, but its okay if we fail
            if !request_upgrade(&mut transport).await? {
                return Ok(transport);
            }
        }

        PgSslMode::Require | PgSslMode::VerifyFull | PgSslMode::VerifyCa => {
            tls::error_if_unavailable()?;

            if !request_upgrade(&mut transport).await? {
                // upgrade failed, die
                return Err(Error::Tls("server does not support TLS".into()));
            }
        }
    }

    upgrade(transport, options).await
}

/// Returns the SSL mode to connect with. The system's root certificates need `verify-full`, as in
/// libpq: the default `prefer` becomes `verify-full`, and weaker modes are refused.
fn ssl_mode(options: &PgConnectOptions) -> Result<PgSslMode, Error> {
    let mode = options.ssl_options.ssl_mode;
    if !matches!(options.ssl_options.ssl_root_cert, Some(RootCerts::System)) {
        return Ok(mode);
    }

    match mode {
        PgSslMode::Prefer | PgSslMode::VerifyFull => Ok(PgSslMode::VerifyFull),
        PgSslMode::Disable | PgSslMode::Allow | PgSslMode::Require | PgSslMode::VerifyCa => Err(Error::Configuration(
            format!("sslrootcert=system needs sslmode=verify-full, not {mode:?}").into(),
        )),
    }
}

/// Returns `true` if a TLS connector exists or can be built, so a server that accepts TLS can be
/// upgraded rather than left waiting for a handshake that never comes.
#[cfg(feature = "tls")]
fn can_build_connector(options: &PgConnectOptions) -> bool {
    options.ssl_options.custom_connector.is_some()
        || options.ssl_options.cached_connector.get().is_some()
        || karmaio::tls::rustls::crypto::CryptoProvider::get_default().is_some()
}

#[cfg(not(feature = "tls"))]
fn can_build_connector(_options: &PgConnectOptions) -> bool {
    false
}

#[cfg(feature = "tls")]
async fn upgrade(transport: Transport, options: &PgConnectOptions) -> Result<Transport, Error> {
    use karmaio::tls::rustls::pki_types::ServerName;

    let connector = if let Some(c) = &options.ssl_options.custom_connector {
        c
    } else if let Some(c) = options.ssl_options.cached_connector.get() {
        c
    } else {
        let ssl_mode = ssl_mode(options)?;
        let accept_invalid_certs = !matches!(ssl_mode, PgSslMode::VerifyCa | PgSslMode::VerifyFull);
        let accept_invalid_hostnames = !matches!(ssl_mode, PgSslMode::VerifyFull);

        let config = tls::TlsConfig {
            accept_invalid_certs,
            accept_invalid_hostnames,
            root_certs: options.ssl_options.ssl_root_cert.as_ref(),
            client_cert_path: options.ssl_options.ssl_client_cert.as_ref(),
            client_key_path: options.ssl_options.ssl_client_key.as_ref(),
        };
        let connector = tls::connector(config).await?;
        options.ssl_options.cached_connector.get_or_init(|| connector)
    };

    let server_name = ServerName::try_from(options.host.stripped().to_owned()).map_err(Error::tls)?;

    transport.upgrade_tls(connector, server_name).await.map_err(Error::tls)
}

#[cfg(not(feature = "tls"))]
async fn upgrade(_transport: Transport, _options: &PgConnectOptions) -> Result<Transport, Error> {
    // `maybe_upgrade` returns before upgrading when TLS is unavailable.
    tls::error_if_unavailable()?;
    unreachable!("TLS is available without the `tls` feature")
}

async fn request_upgrade(transport: &mut Transport) -> Result<bool, Error> {
    // https://www.postgresql.org/docs/current/protocol-flow.html#id-1.10.5.7.11

    // To initiate an SSL-encrypted connection, the frontend initially sends an
    // SSLRequest message rather than a StartupMessage.

    // The server then responds with a single byte containing S or N, indicating that
    // it is willing or unwilling to perform SSL, respectively.
    match transport.negotiate(SslRequest::BYTES).await? {
        b'S' => {
            // The server is ready and willing to accept an SSL connection
            Ok(true)
        }

        b'N' => {
            // The server is _unwilling_ to perform SSL
            Ok(false)
        }

        other => Err(err_protocol!("unexpected response from SSLRequest: 0x{:02x}", other)),
    }
}
