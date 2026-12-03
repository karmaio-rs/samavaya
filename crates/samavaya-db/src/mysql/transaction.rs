// Ported from SQLx: sqlx-mysql/src/transaction.rs

use crate::sql_str::SqlStr;

use crate::executor::Executor;
use crate::mysql::connection::Waiting;
use crate::mysql::error::Error;
use crate::mysql::protocol::text::Query;
use crate::mysql::{MySql, MySqlConnection};

pub(crate) use crate::transaction::*;

/// Implementation of [`TransactionManager`] for MySQL.
pub struct MySqlTransactionManager;

impl TransactionManager for MySqlTransactionManager {
    type Database = MySql;

    async fn begin(conn: &mut MySqlConnection, statement: Option<SqlStr>) -> Result<(), Error> {
        let depth = conn.inner.transaction_depth;

        let statement = match statement {
            // custom `BEGIN` statements are not allowed if we're already in a transaction
            // (we need to issue a `SAVEPOINT` instead)
            Some(_) if depth > 0 => return Err(Error::InvalidSavePointStatement),
            Some(statement) => statement,
            None => begin_ansi_transaction_sql(depth),
        };
        // Claim the depth before the round trip, as the Postgres driver does: `start_rollback`
        // is a no-op at depth zero, so a `begin` cancelled while the statement is in flight
        // would otherwise leave the server in a transaction that nothing ends. Not in SQLx.
        conn.inner.transaction_depth += 1;
        let guard = Rollback::new(conn);
        let result = guard.conn.execute(statement).await;
        if result.is_err() || !guard.conn.in_transaction() {
            // The statement ran and failed, so there is nothing to roll back.
            guard.conn.inner.transaction_depth -= 1;
            guard.defuse();
            return Err(result.err().unwrap_or(Error::BeginFailed));
        }
        guard.defuse();

        Ok(())
    }

    async fn commit(conn: &mut MySqlConnection) -> Result<(), Error> {
        let depth = conn.inner.transaction_depth;

        if depth > 0 {
            conn.execute(commit_ansi_transaction_sql(depth)).await?;
            conn.inner.transaction_depth = depth - 1;
        }

        Ok(())
    }

    async fn rollback(conn: &mut MySqlConnection) -> Result<(), Error> {
        let depth = conn.inner.transaction_depth;

        if depth > 0 {
            conn.execute(rollback_ansi_transaction_sql(depth)).await?;
            conn.inner.transaction_depth = depth - 1;
        }

        Ok(())
    }

    fn start_rollback(conn: &mut MySqlConnection) {
        let depth = conn.inner.transaction_depth;

        if depth > 0 {
            conn.inner.stream.waiting.push_back(Waiting::Result);
            conn.inner.stream.start_command();
            conn.inner
                .stream
                .write_packet(Query(rollback_ansi_transaction_sql(depth).as_str()))
                .expect("BUG: unexpected error queueing ROLLBACK");

            conn.inner.transaction_depth = depth - 1;
        }
    }

    fn get_transaction_depth(conn: &MySqlConnection) -> usize {
        conn.inner.transaction_depth
    }
}

/// Queues a rollback when dropped before [`defuse`](Rollback::defuse): a cancelled `begin`.
struct Rollback<'c> {
    conn: &'c mut MySqlConnection,
    defused: bool,
}

impl<'c> Rollback<'c> {
    fn new(conn: &'c mut MySqlConnection) -> Self {
        Self { conn, defused: false }
    }

    fn defuse(mut self) {
        self.defused = true;
    }
}

impl Drop for Rollback<'_> {
    fn drop(&mut self) {
        if !self.defused {
            MySqlTransactionManager::start_rollback(self.conn);
        }
    }
}
