// Ported from SQLx: sqlx-core/src/transaction.rs

//! Transactions and savepoints.

use std::fmt::{self, Debug, Formatter};
use std::ops::{Deref, DerefMut};

use crate::database::Database;
use crate::error::Error;
use crate::pool::MaybePoolConnection;
use crate::sql_str::SqlStr;

/// Generic management of database transactions.
///
/// This trait should not be used, except when implementing [`Connection`](crate::connection::Connection).
#[allow(async_fn_in_trait)]
pub trait TransactionManager {
    /// The database whose transactions this manages.
    type Database: Database;

    /// Begin a new transaction or establish a savepoint within the active transaction.
    ///
    /// If this is a new transaction, `statement` may be used instead of the
    /// default "BEGIN" statement.
    ///
    /// If we are already inside a transaction and `statement.is_some()`, then
    /// `Error::InvalidSavePointStatement` is returned without running any statements.
    ///
    /// # Contract
    ///
    /// Increment the transaction depth before sending any statement, and restore it before
    /// returning an error. If the returned future is dropped mid-flight, the new level may or may
    /// not exist on the server, so the depth must already count it: the dropped [`Transaction`]
    /// then queues a rollback of that level through [`start_rollback`](Self::start_rollback).
    async fn begin(conn: &mut <Self::Database as Database>::Connection, statement: Option<SqlStr>)
    -> Result<(), Error>;

    /// Commit the active transaction or release the most recent savepoint.
    async fn commit(conn: &mut <Self::Database as Database>::Connection) -> Result<(), Error>;

    /// Abort the active transaction or restore from the most recent savepoint.
    async fn rollback(conn: &mut <Self::Database as Database>::Connection) -> Result<(), Error>;

    /// Starts to abort the active transaction or restore from the most recent savepoint.
    ///
    /// This must not perform I/O: it queues the rollback so the connection sends it on its next
    /// use. It is called when a [`Transaction`] is dropped while still open.
    fn start_rollback(conn: &mut <Self::Database as Database>::Connection);

    /// Returns the current transaction depth.
    ///
    /// Transaction depth indicates the level of nested transactions:
    /// - Level 0: No active transaction.
    /// - Level 1: A transaction is active.
    /// - Level 2 or higher: A transaction is active and one or more SAVEPOINTs have been created within it.
    fn get_transaction_depth(conn: &<Self::Database as Database>::Connection) -> usize;
}

/// An in-progress database transaction or savepoint.
///
/// A transaction starts with a call to [`Connection::begin`].
///
/// A transaction should end with a call to [`commit`] or [`rollback`]. If neither are called
/// before the transaction goes out-of-scope, [`rollback`] is called. In other
/// words, [`rollback`] is called on `drop` if the transaction is still in-progress.
///
/// A savepoint is a special mark inside a transaction that allows all commands that are
/// executed after it was established to be rolled back, restoring the transaction state to
/// what it was at the time of the savepoint.
///
/// A transaction can be used as an [`Executor`] when performing queries:
///
/// ```rust,ignore
/// let mut tx = conn.begin().await?;
///
/// let result = samavaya_db::query("DELETE FROM \"testcases\" WHERE id = $1")
///     .bind(id)
///     .execute(&mut *tx)
///     .await?
///     .rows_affected();
///
/// tx.commit().await
/// ```
///
/// [`Executor`]: crate::executor::Executor
/// [`Connection::begin`]: crate::connection::Connection::begin()
/// [`commit`]: Self::commit()
/// [`rollback`]: Self::rollback()
pub struct Transaction<'c, DB>
where
    DB: Database,
{
    connection: MaybePoolConnection<'c, DB>,
    open: bool,
}

impl<'c, DB> Transaction<'c, DB>
where
    DB: Database,
{
    /// Begins a transaction, or a savepoint inside the active one, on `conn`.
    pub(crate) async fn begin(
        conn: impl Into<MaybePoolConnection<'c, DB>>,
        statement: Option<SqlStr>,
    ) -> Result<Self, Error> {
        let mut tx = Self {
            connection: conn.into(),

            // If this future is dropped while `begin` is in flight, the transaction may have
            // started, so the dropped `Transaction` queues a rollback of it.
            open: true,
        };

        match DB::TransactionManager::begin(&mut *tx.connection, statement).await {
            Ok(()) => Ok(tx),
            Err(error) => {
                // `begin` restores the depth before failing, so there is nothing to roll back.
                // Rolling back here would undo the enclosing transaction instead.
                tx.open = false;
                Err(error)
            }
        }
    }

    /// Commits this transaction or savepoint.
    pub async fn commit(mut self) -> Result<(), Error> {
        DB::TransactionManager::commit(&mut *self.connection).await?;
        self.open = false;

        Ok(())
    }

    /// Aborts this transaction or savepoint.
    pub async fn rollback(mut self) -> Result<(), Error> {
        DB::TransactionManager::rollback(&mut *self.connection).await?;
        self.open = false;

        Ok(())
    }
}

impl<DB> Debug for Transaction<'_, DB>
where
    DB: Database,
{
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transaction")
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl<DB> Deref for Transaction<'_, DB>
where
    DB: Database,
{
    type Target = DB::Connection;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.connection
    }
}

impl<DB> DerefMut for Transaction<'_, DB>
where
    DB: Database,
{
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.connection
    }
}

impl<DB: Database> AsMut<DB::Connection> for Transaction<'_, DB> {
    fn as_mut(&mut self) -> &mut DB::Connection {
        &mut self.connection
    }
}

impl<DB> Drop for Transaction<'_, DB>
where
    DB: Database,
{
    fn drop(&mut self) {
        if self.open {
            // Queue a rollback that the connection sends on its next use, including when it is
            // returned to a pool.
            DB::TransactionManager::start_rollback(&mut *self.connection);
        }
    }
}

/// Returns the statement that begins a transaction at `depth`: `BEGIN` at depth 0, otherwise a
/// savepoint. Every backend sends these, except that a SQLite transaction begins with its
/// connection's [`SqliteTransactionMode`](crate::sqlite::SqliteTransactionMode), unless given a
/// statement of its own.
#[cfg(feature = "_backend")]
pub fn begin_ansi_transaction_sql(depth: usize) -> SqlStr {
    if depth == 0 {
        SqlStr::from_static("BEGIN")
    } else {
        crate::sql_str::SqlSafeStr::into_sql_str(crate::sql_str::AssertSqlSafe(format!(
            "SAVEPOINT _samavaya_savepoint_{depth}"
        )))
    }
}

/// Returns the statement that commits the transaction at `depth`, or releases its savepoint.
#[cfg(feature = "_backend")]
pub fn commit_ansi_transaction_sql(depth: usize) -> SqlStr {
    if depth == 1 {
        SqlStr::from_static("COMMIT")
    } else {
        crate::sql_str::SqlSafeStr::into_sql_str(crate::sql_str::AssertSqlSafe(format!(
            "RELEASE SAVEPOINT _samavaya_savepoint_{}",
            depth - 1
        )))
    }
}

/// Returns the statement that rolls back the transaction at `depth`, or to its savepoint.
#[cfg(feature = "_backend")]
pub fn rollback_ansi_transaction_sql(depth: usize) -> SqlStr {
    if depth == 1 {
        SqlStr::from_static("ROLLBACK")
    } else {
        crate::sql_str::SqlSafeStr::into_sql_str(crate::sql_str::AssertSqlSafe(format!(
            "ROLLBACK TO SAVEPOINT _samavaya_savepoint_{}",
            depth - 1
        )))
    }
}
