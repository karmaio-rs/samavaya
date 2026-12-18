// Ported from SQLx: sqlx-postgres/src/connection/mod.rs

use std::collections::BTreeMap;
use std::fmt::{self, Debug, Formatter};
use std::rc::Rc;
use std::sync::Arc;

use crate::postgres::HashMap;

use crate::postgres::error::Error;
use crate::postgres::io::StatementId;
use crate::postgres::message::{
    BackendMessageFormat, Close, Query, ReadyForQuery, ReceivedMessage, Terminate, TransactionStatus,
};
use crate::postgres::statement::PgStatementMetadata;
use crate::postgres::types::Oid;
use crate::postgres::{PgConnectOptions, PgTypeInfo, Postgres};
use crate::statement_cache::StatementCache;
use crate::ustr::UStr;

pub(crate) use crate::connection::*;

pub use self::stream::PgStream;

mod establish;
mod executor;
mod resolve;
mod sasl;
mod stream;
mod tls;

/// A connection to a PostgreSQL database.
///
/// See [`PgConnectOptions`] for connection URL reference.
pub struct PgConnection {
    pub(crate) inner: Box<PgConnectionInner>,
}

pub struct PgConnectionInner {
    // underlying TCP or UDS stream,
    // wrapped in a potentially TLS stream,
    // wrapped in a buffered stream
    pub(crate) stream: PgStream,

    // process id of this backend
    // used to send cancel requests
    #[allow(dead_code)]
    process_id: u32,

    // secret key of this backend
    // used to send cancel requests
    #[allow(dead_code)]
    secret_key: u32,

    // sequence of statement IDs for use in preparing statements
    // in PostgreSQL, the statement is prepared to a user-supplied identifier
    next_statement_id: StatementId,

    // cache statement by query string to the id and columns
    cache_statement: StatementCache<(StatementId, Rc<PgStatementMetadata>)>,

    // cache user-defined types by id <-> info
    cache_type_info: HashMap<Oid, PgTypeInfo>,
    cache_type_oid: HashMap<UStr, Oid>,
    cache_elem_type_to_array: HashMap<Oid, Oid>,
    cache_table_data: HashMap<Oid, TableData>,

    // number of ReadyForQuery messages that we are currently expecting
    pub(crate) pending_ready_for_query_count: usize,

    // current transaction status
    transaction_status: TransactionStatus,
    pub(crate) transaction_depth: usize,

    log_settings: LogSettings,
}

pub(crate) struct TableData {
    table_name: Arc<str>,
    /// Attribute number -> name.
    columns: BTreeMap<i16, Arc<str>>,
}

impl PgConnection {
    /// the version number of the server in `libpq` format
    pub fn server_version_num(&self) -> Option<u32> {
        self.inner.stream.server_version_num
    }

    // will return when the connection is ready for another query
    /// Sends queued messages and drains the replies owed to earlier commands, such as a dropped
    /// query's rows or a queued rollback.
    ///
    /// Those commands were abandoned, so a database error among their replies is discarded
    /// rather than returned to whoever uses the connection next. Not in SQLx.
    pub(crate) async fn wait_until_ready(&mut self) -> Result<(), Error> {
        self.drain(true).await
    }

    /// Like [`wait_until_ready`](Self::wait_until_ready), but returns database errors: for a
    /// caller waiting on replies to its own commands.
    pub(crate) async fn recv_until_ready(&mut self) -> Result<(), Error> {
        self.drain(false).await
    }

    async fn drain(&mut self, discard_errors: bool) -> Result<(), Error> {
        if self.inner.stream.needs_flush() {
            self.inner.stream.flush().await?;
        }

        while self.inner.pending_ready_for_query_count > 0 {
            let message = match self.inner.stream.recv().await {
                Ok(message) => message,
                // `ReadyForQuery` still follows the error.
                Err(Error::Database(error)) if discard_errors => {
                    tracing::debug!(%error, "discarding the error of an abandoned command");
                    continue;
                }
                Err(error) => return Err(error),
            };

            if let BackendMessageFormat::ReadyForQuery = message.format {
                self.handle_ready_for_query(message)?;
            }
        }

        Ok(())
    }

    pub(crate) async fn recv_ready_for_query(&mut self) -> Result<(), Error> {
        let r: ReadyForQuery = self.inner.stream.recv_expect().await?;

        self.inner.pending_ready_for_query_count -= 1;
        self.inner.transaction_status = r.transaction_status;

        Ok(())
    }

    #[inline(always)]
    fn handle_ready_for_query(&mut self, message: ReceivedMessage) -> Result<(), Error> {
        self.inner.pending_ready_for_query_count = self
            .inner
            .pending_ready_for_query_count
            .checked_sub(1)
            .ok_or_else(|| err_protocol!("received more ReadyForQuery messages than expected"))?;

        self.inner.transaction_status = message.decode::<ReadyForQuery>()?.transaction_status;

        Ok(())
    }

    /// Queue a simple query (not prepared) to execute the next time this connection is used.
    ///
    /// Used for rolling back transactions and releasing advisory locks.
    #[inline(always)]
    pub(crate) fn queue_simple_query(&mut self, query: &str) -> Result<(), Error> {
        self.inner.stream.write_msg(Query(query))?;
        self.inner.pending_ready_for_query_count += 1;

        Ok(())
    }

    pub(crate) fn in_transaction(&self) -> bool {
        match self.inner.transaction_status {
            TransactionStatus::Transaction => true,
            TransactionStatus::Error | TransactionStatus::Idle => false,
        }
    }

    /// Whether a statement failed in the open transaction, outside a savepoint since rolled
    /// back: the server then refuses every statement until the transaction ends, and its
    /// `COMMIT` rolls back. Waits for the replies to statements already sent. Not in SQLx.
    ///
    /// # Errors
    ///
    /// Returns an error if the connection fails while reading those replies.
    pub async fn is_transaction_failed(&mut self) -> Result<bool, Error> {
        self.wait_until_ready().await?;
        Ok(matches!(self.inner.transaction_status, TransactionStatus::Error))
    }

    pub(crate) async fn invalidate_cached_statement(&mut self, sql: &str, backend: bool) -> Result<(), Error> {
        self.wait_until_ready().await?;

        let Some((statement_id, _)) = self.inner.cache_statement.remove(sql) else {
            return Ok(());
        };

        if backend {
            self.inner.stream.write_msg(Close::Statement(statement_id))?;
            self.write_sync();
            self.inner.stream.flush().await?;

            self.wait_for_close_complete(1).await?;
            self.recv_ready_for_query().await?;
        }

        Ok(())
    }
}

impl Debug for PgConnection {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgConnection").finish()
    }
}

impl Connection for PgConnection {
    type Database = Postgres;

    type Options = PgConnectOptions;

    async fn close(mut self) -> Result<(), Error> {
        // The normal, graceful termination procedure is that the frontend sends a Terminate
        // message and immediately closes the connection.

        // On receipt of this message, the backend closes the
        // connection and terminates.
        self.inner.stream.send(Terminate).await?;
        self.inner.stream.shutdown().await?;

        Ok(())
    }

    async fn close_hard(mut self) -> Result<(), Error> {
        self.inner.stream.shutdown().await?;

        Ok(())
    }

    async fn ping(&mut self) -> Result<(), Error> {
        // The simplest call-and-response that's possible.
        self.write_sync();
        self.wait_until_ready().await
    }

    fn cached_statements_size(&self) -> usize {
        self.inner.cache_statement.len()
    }

    async fn clear_cached_statements(&mut self) -> Result<(), Error> {
        self.inner.cache_type_oid.clear();

        let mut cleared = 0_usize;

        self.wait_until_ready().await?;

        while let Some((id, _)) = self.inner.cache_statement.remove_lru() {
            self.inner.stream.write_msg(Close::Statement(id))?;
            cleared += 1;
        }

        if cleared > 0 {
            self.write_sync();
            self.inner.stream.flush().await?;

            self.wait_for_close_complete(cleared).await?;
            self.recv_ready_for_query().await?;
        }

        Ok(())
    }

    async fn flush(&mut self) -> Result<(), Error> {
        self.wait_until_ready().await
    }

    // Also counts replies still owed to a dropped query, so a pool drains them before the
    // connection is reused rather than on the next user's first query.
    fn should_flush(&self) -> bool {
        self.inner.stream.needs_flush() || self.inner.pending_ready_for_query_count > 0
    }
}

// Implement `AsMut<Self>` so that `PgConnection` can be wrapped in
// a `PgAdvisoryLockGuard`.
//
// See: https://github.com/launchbadge/sqlx/issues/2520
impl AsMut<PgConnection> for PgConnection {
    fn as_mut(&mut self) -> &mut PgConnection {
        self
    }
}
