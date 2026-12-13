// Ported from SQLx: sqlx-mysql/src/connection/mod.rs

use std::fmt::{self, Debug, Formatter};

pub(crate) use crate::connection::*;
pub(crate) use stream::{MySqlStream, Waiting};

use crate::mysql::collation::Collation;
use crate::mysql::error::Error;
use crate::mysql::protocol::response::Status;
use crate::mysql::protocol::statement::StmtClose;
use crate::mysql::protocol::text::{Ping, Quit};
use crate::mysql::statement::MySqlStatementMetadata;
use crate::mysql::{MySql, MySqlConnectOptions};
use crate::statement_cache::StatementCache;

mod auth;
#[cfg(feature = "mysql-compression")]
mod compression;
mod establish;
mod executor;
#[cfg(feature = "mysql-ed25519")]
mod mariadb_auth;
#[cfg(not(feature = "mysql-ed25519"))]
mod mariadb_auth {
    //! Stands in for MariaDB's Ed25519 logins without the `mysql-ed25519` feature.

    use crate::error::Error;

    pub(super) const NONCE_LEN: usize = 32;

    fn disabled() -> Error {
        Error::Configuration("MariaDB's `client_ed25519` and `parsec` logins need the `mysql-ed25519` feature".into())
    }

    pub(super) fn ed25519_response(_password: &str, _nonce: &[u8]) -> Result<Vec<u8>, Error> {
        Err(disabled())
    }

    pub(super) fn parsec_response(_password: &str, _server_nonce: &[u8], _ext_salt: &[u8]) -> Result<Vec<u8>, Error> {
        Err(disabled())
    }
}
mod stream;
mod tls;

const MAX_PACKET_SIZE: u32 = 1024;

/// The charset parameter sent in the `Protocol::HandshakeResponse41` packet.
///
/// This becomes the default if `set_names = false`,
/// and also ensures that any error messages returned before `SET NAMES` are encoded correctly.
#[allow(clippy::cast_possible_truncation)]
const INITIAL_CHARSET: u8 = Collation::UTF8MB4_GENERAL_CI.0 as u8;

/// A connection to a MySQL database.
pub struct MySqlConnection {
    pub(crate) inner: Box<MySqlConnectionInner>,
}

pub(crate) struct MySqlConnectionInner {
    // underlying TCP stream,
    // wrapped in a potentially TLS stream,
    // wrapped in a buffered stream
    pub(crate) stream: MySqlStream,

    // transaction status
    pub(crate) transaction_depth: usize,
    status_flags: Status,

    // cache by query string to the statement id and metadata
    cache_statement: StatementCache<(u32, MySqlStatementMetadata)>,

    log_settings: LogSettings,
}

impl MySqlConnection {
    /// The server's version, as `(major, minor, patch)`. For MariaDB, its own version.
    pub fn server_version(&self) -> (u16, u16, u16) {
        self.inner.stream.server_version
    }

    /// Whether the server is MariaDB rather than MySQL.
    pub fn is_mariadb(&self) -> bool {
        self.inner.stream.is_mariadb
    }

    pub(crate) fn in_transaction(&self) -> bool {
        self.inner.status_flags.intersects(Status::SERVER_STATUS_IN_TRANS)
    }
}

impl Debug for MySqlConnection {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("MySqlConnection").finish()
    }
}

impl Connection for MySqlConnection {
    type Database = MySql;

    type Options = MySqlConnectOptions;

    async fn close(mut self) -> Result<(), Error> {
        self.inner.stream.send_packet(Quit).await?;
        self.inner.stream.shutdown().await?;

        Ok(())
    }

    async fn close_hard(mut self) -> Result<(), Error> {
        self.inner.stream.shutdown().await?;
        Ok(())
    }

    async fn ping(&mut self) -> Result<(), Error> {
        self.inner.stream.wait_until_ready().await?;
        self.inner.stream.send_packet(Ping).await?;
        self.inner.stream.recv_ok().await?;

        Ok(())
    }

    async fn flush(&mut self) -> Result<(), Error> {
        self.inner.stream.wait_until_ready().await
    }

    fn cached_statements_size(&self) -> usize {
        self.inner.cache_statement.len()
    }

    async fn clear_cached_statements(&mut self) -> Result<(), Error> {
        while let Some((statement_id, _)) = self.inner.cache_statement.remove_lru() {
            self.inner
                .stream
                .send_packet(StmtClose {
                    statement: statement_id,
                })
                .await?;
        }

        Ok(())
    }

    // Also counts results still owed to a dropped query, so a pool drains them before the
    // connection is reused rather than on the next user's first query.
    fn should_flush(&self) -> bool {
        self.inner.stream.needs_flush() || !self.inner.stream.waiting.is_empty()
    }
}
