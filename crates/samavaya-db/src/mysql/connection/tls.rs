// Ported from SQLx: sqlx-mysql/src/connection/tls.rs

use crate::error::Error;
use crate::mysql::connection::MySqlStream;
use crate::mysql::protocol::Capabilities;
use crate::mysql::{MySqlConnectOptions, MySqlSslMode};
use crate::net::tls::{self, RootCerts};

/// Upgrades the connection to TLS after the server's handshake, as the SSL mode in `options`
/// requires. Unix sockets are already secure and never use TLS.
pub(super) async fn maybe_upgrade(
    mut stream: MySqlStream,
    options: &MySqlConnectOptions,
) -> Result<MySqlStream, Error> {
    let server_supports_tls = stream.capabilities.contains(Capabilities::SSL);
    let can_upgrade = can_build_connector(options) && !stream.is_secure;

    if matches!(options.ssl_options.ssl_mode, MySqlSslMode::Disabled) || !can_upgrade {
        // remove the SSL capability if SSL is disabled or not possible here
        stream.capabilities.remove(Capabilities::SSL);
    }

    if stream.is_secure {
        tracing::debug!("not performing TLS upgrade: the transport is a Unix socket");
        return Ok(stream);
    }

    match ssl_mode(options)? {
        MySqlSslMode::Disabled => return Ok(stream),

        MySqlSslMode::Preferred => {
            if !can_upgrade {
                // Client doesn't support TLS, or has no config or crypto provider for it
                tracing::debug!("not performing TLS upgrade: no Rustls config or crypto provider is available");
                return Ok(stream);
            }

            if !server_supports_tls {
                // Server doesn't support TLS
                tracing::debug!("not performing TLS upgrade: unsupported by server");
                return Ok(stream);
            }
        }

        MySqlSslMode::Required | MySqlSslMode::VerifyIdentity | MySqlSslMode::VerifyCa => {
            tls::error_if_unavailable()?;

            if !server_supports_tls {
                // upgrade failed, die
                return Err(Error::Tls("server does not support TLS".into()));
            }
        }
    }

    upgrade(stream, options).await
}

/// Returns the SSL mode to connect with over TCP. The system's root certificates need
/// `VERIFY_IDENTITY`: the default `PREFERRED` becomes `VERIFY_IDENTITY`, and weaker modes are
/// refused.
fn ssl_mode(options: &MySqlConnectOptions) -> Result<MySqlSslMode, Error> {
    let mode = options.ssl_options.ssl_mode;
    if !matches!(options.ssl_options.ssl_ca, Some(RootCerts::System)) {
        return Ok(mode);
    }

    match mode {
        MySqlSslMode::Preferred | MySqlSslMode::VerifyIdentity => Ok(MySqlSslMode::VerifyIdentity),
        MySqlSslMode::Disabled | MySqlSslMode::Required | MySqlSslMode::VerifyCa => Err(Error::Configuration(
            format!("ssl-ca=system needs ssl-mode=VERIFY_IDENTITY, not {mode:?}").into(),
        )),
    }
}

/// Returns `true` if a TLS connector exists or can be built.
#[cfg(feature = "tls")]
fn can_build_connector(options: &MySqlConnectOptions) -> bool {
    options.ssl_options.custom_connector.is_some()
        || options.ssl_options.cached_connector.get().is_some()
        || karmaio::tls::rustls::crypto::CryptoProvider::get_default().is_some()
}

#[cfg(not(feature = "tls"))]
fn can_build_connector(_options: &MySqlConnectOptions) -> bool {
    false
}

#[cfg(feature = "tls")]
async fn upgrade(mut stream: MySqlStream, options: &MySqlConnectOptions) -> Result<MySqlStream, Error> {
    use karmaio::tls::rustls::pki_types::ServerName;

    let connector = if let Some(c) = &options.ssl_options.custom_connector {
        c
    } else if let Some(c) = options.ssl_options.cached_connector.get() {
        c
    } else {
        let ssl_mode = ssl_mode(options)?;
        let tls_config = tls::TlsConfig {
            accept_invalid_certs: !matches!(ssl_mode, MySqlSslMode::VerifyCa | MySqlSslMode::VerifyIdentity),
            accept_invalid_hostnames: !matches!(ssl_mode, MySqlSslMode::VerifyIdentity),
            root_certs: options.ssl_options.ssl_ca.as_ref(),
            client_cert_path: options.ssl_options.ssl_client_cert.as_ref(),
            client_key_path: options.ssl_options.ssl_client_key.as_ref(),
        };
        let connector = tls::connector(tls_config).await?;
        options.ssl_options.cached_connector.get_or_init(|| connector)
    };

    // Request TLS upgrade
    stream.write_packet(crate::mysql::protocol::connect::SslRequest {
        max_packet_size: super::MAX_PACKET_SIZE,
        charset: super::INITIAL_CHARSET,
    })?;

    let server_name = options
        .tls_sni_servername
        .as_deref()
        .unwrap_or_else(|| options.host.stripped())
        .to_owned();
    let server_name = ServerName::try_from(server_name).map_err(Error::tls)?;

    // The socket flushes the request, then rejects anything the server sent in plaintext
    // before the handshake.
    stream.socket = stream
        .socket
        .upgrade_tls(connector, server_name)
        .await
        .map_err(Error::tls)?;
    stream.is_secure = true;

    Ok(stream)
}

#[cfg(not(feature = "tls"))]
async fn upgrade(_stream: MySqlStream, _options: &MySqlConnectOptions) -> Result<MySqlStream, Error> {
    // `maybe_upgrade` returns before upgrading when TLS is unavailable.
    tls::error_if_unavailable()?;
    unreachable!("TLS is available without the `tls` feature")
}
