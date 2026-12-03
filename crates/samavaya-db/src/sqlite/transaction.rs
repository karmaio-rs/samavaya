// Ported from SQLx: sqlx-sqlite/src/transaction.rs

use crate::error::Error;
use crate::sql_str::SqlStr;
use crate::transaction::TransactionManager;

use crate::sqlite::{Sqlite, SqliteConnection};

/// Implementation of [`TransactionManager`] for SQLite.
///
/// The worker thread tracks the transaction depth and runs `BEGIN`, `COMMIT` and `ROLLBACK`
/// itself. A `BEGIN` it ran but could not acknowledge, because the caller's future was dropped,
/// is rolled back by the worker, so the dropped transaction does not queue a rollback of its own.
pub struct SqliteTransactionManager;

impl TransactionManager for SqliteTransactionManager {
    type Database = Sqlite;

    async fn begin(conn: &mut SqliteConnection, statement: Option<SqlStr>) -> Result<(), Error> {
        conn.worker.begin(statement).await
    }

    async fn commit(conn: &mut SqliteConnection) -> Result<(), Error> {
        conn.worker.commit().await
    }

    async fn rollback(conn: &mut SqliteConnection) -> Result<(), Error> {
        conn.worker.rollback().await
    }

    fn start_rollback(conn: &mut SqliteConnection) {
        conn.worker.start_rollback().ok();
    }

    fn get_transaction_depth(conn: &SqliteConnection) -> usize {
        conn.worker.shared.get_transaction_depth()
    }
}
