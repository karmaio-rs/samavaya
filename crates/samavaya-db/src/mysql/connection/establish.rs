// Ported from SQLx: sqlx-mysql/src/connection/establish.rs

use crate::mysql::connection::{MAX_PACKET_SIZE, MySqlConnectionInner, MySqlStream, tls};
use crate::mysql::error::Error;
use crate::mysql::protocol::Capabilities;
use crate::mysql::protocol::connect::{AuthSwitchRequest, AuthSwitchResponse, Handshake, HandshakeResponse};
use crate::mysql::{MySqlConnectOptions, MySqlConnection, MySqlSslMode};
use crate::net::transport::Transport;
use crate::statement_cache::StatementCache;
use bytes::Bytes;
use bytes::buf::Buf;

impl MySqlConnection {
    pub(crate) async fn establish(options: &MySqlConnectOptions) -> Result<Self, Error> {
        let do_handshake = DoHandshake::new(options)?;

        let transport = match &options.socket {
            #[cfg(unix)]
            Some(path) => Transport::connect_unix(path).await?,
            #[cfg(not(unix))]
            Some(_) => {
                return Err(Error::Configuration(
                    "Unix domain sockets are not supported on this platform".into(),
                ));
            }
            None => Transport::connect_tcp(options.host.stripped(), options.port).await?,
        };

        let stream = do_handshake.do_handshake(transport).await?;

        Ok(Self {
            inner: Box::new(MySqlConnectionInner {
                stream,
                transaction_depth: 0,
                status_flags: Default::default(),
                cache_statement: StatementCache::new(options.statement_cache_capacity),
                log_settings: options.log_settings.clone(),
            }),
        })
    }
}

struct DoHandshake<'a> {
    options: &'a MySqlConnectOptions,
}

impl<'a> DoHandshake<'a> {
    fn new(options: &'a MySqlConnectOptions) -> Result<Self, Error> {
        if options.enable_cleartext_plugin
            && matches!(
                options.ssl_options.ssl_mode,
                MySqlSslMode::Disabled | MySqlSslMode::Preferred
            )
        {
            tracing::warn!("Security warning: sending cleartext passwords without requiring SSL");
        }

        Ok(Self { options })
    }

    async fn do_handshake(self, transport: Transport) -> Result<MySqlStream, Error> {
        let DoHandshake { options } = self;

        let mut stream = MySqlStream::with_transport(options, transport);
        // https://dev.mysql.com/doc/internals/en/connection-phase.html
        // https://mariadb.com/kb/en/connection/

        let handshake: Handshake = stream.recv_packet().await?.decode()?;

        let mut plugin = handshake.auth_plugin;
        // `mut`: an AuthSwitchRequest carries a fresh nonce, and the plugin's follow-up
        // exchange (e.g. caching_sha2_password full authentication) must use it.
        let mut nonce = handshake.auth_plugin_data;

        // FIXME: server version parse is a bit ugly
        // expecting MAJOR.MINOR.PATCH

        // MariaDB reports itself in the version string, before 11.0 behind a `5.5.5-` prefix
        // that kept old clients working: `5.5.5-10.11.6-MariaDB`.
        stream.is_mariadb = handshake.server_version.contains("MariaDB");
        let version = handshake
            .server_version
            .strip_prefix("5.5.5-")
            .unwrap_or(&handshake.server_version);

        let mut server_version = version.split(['.', '-']);

        let server_version_major: u16 = server_version.next().unwrap_or_default().parse().unwrap_or(0);

        let server_version_minor: u16 = server_version.next().unwrap_or_default().parse().unwrap_or(0);

        let server_version_patch: u16 = server_version.next().unwrap_or_default().parse().unwrap_or(0);

        stream.server_version = (server_version_major, server_version_minor, server_version_patch);

        stream.capabilities &= handshake.server_capabilities;
        stream.capabilities |= Capabilities::PROTOCOL_41;

        let mut stream = tls::maybe_upgrade(stream, self.options).await?;

        let auth_response = if let (Some(plugin), Some(password)) = (plugin, &options.password) {
            Some(plugin.scramble(&mut stream, password, &nonce).await?)
        } else {
            None
        };

        stream.write_packet(HandshakeResponse {
            charset: super::INITIAL_CHARSET,
            max_packet_size: MAX_PACKET_SIZE,
            username: &options.username,
            database: options.database.as_deref(),
            auth_plugin: plugin,
            auth_response: auth_response.as_deref(),
        })?;

        stream.flush().await?;

        loop {
            let packet = stream.recv_packet().await?;
            match packet[0] {
                0x00 => {
                    let _ok = packet.ok()?;

                    break;
                }

                0xfe => {
                    let switch: AuthSwitchRequest = packet.decode_with(self.options.enable_cleartext_plugin)?;

                    plugin = Some(switch.plugin);
                    nonce = switch.data.chain(Bytes::new());

                    let response = switch
                        .plugin
                        .scramble(&mut stream, options.password.as_deref().unwrap_or_default(), &nonce)
                        .await?;

                    stream.write_packet(AuthSwitchResponse(response))?;
                    stream.flush().await?;
                }

                id => {
                    if let (Some(plugin), Some(password)) = (plugin, &options.password) {
                        if plugin.handle(&mut stream, packet, password, &nonce).await? {
                            // plugin signaled authentication is ok
                            break;
                        }

                        // plugin signaled to continue authentication
                    } else {
                        return Err(err_protocol!("unexpected packet 0x{:02x} during authentication", id));
                    }
                }
            }
        }

        #[cfg(feature = "mysql-compression")]
        stream.start_compression()?;

        Ok(stream)
    }
}
