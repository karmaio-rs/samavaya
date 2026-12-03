// Ported from SQLx: sqlx-core/src/acquire.rs

//! Getting a connection from a connection, a pool, or a pool connection alike.

use std::ops::DerefMut;

use crate::connection::Connection;
use crate::database::Database;
use crate::error::Error;
use crate::pool::{Pool, PoolConnection};
use crate::transaction::Transaction;

/// Acquire connections or transactions from a database in a generic way.
///
/// Write functions that need a connection, or that start a transaction, against `Acquire` to
/// accept a [`Pool`], a `&mut` connection, a `&mut` [`PoolConnection`] or a `&mut` [`Transaction`]:
///
/// ```rust,ignore
/// async fn insert_user<'a, A>(conn: A, name: &str) -> samavaya_db::Result<()>
/// where
///     A: Acquire<'a, Database = Postgres>,
/// {
///     let mut tx = conn.begin().await?;
///     samavaya_db::query("INSERT INTO users (name) VALUES ($1)")
///         .bind(name)
///         .execute(&mut *tx)
///         .await?;
///     tx.commit().await
/// }
/// ```
#[allow(async_fn_in_trait)]
pub trait Acquire<'c> {
    /// The database the connections belong to.
    type Database: Database;

    /// The connection handed out: a pool connection, or a reborrowed connection.
    type Connection: DerefMut<Target = <Self::Database as Database>::Connection>;

    /// Returns a connection.
    async fn acquire(self) -> Result<Self::Connection, Error>;

    /// Begins a transaction on a connection.
    async fn begin(self) -> Result<Transaction<'c, Self::Database>, Error>;
}

impl<'a, DB: Database> Acquire<'a> for &'_ Pool<DB> {
    type Database = DB;

    type Connection = PoolConnection<DB>;

    async fn acquire(self) -> Result<Self::Connection, Error> {
        Pool::acquire(self).await
    }

    async fn begin(self) -> Result<Transaction<'a, DB>, Error> {
        Transaction::begin(Pool::acquire(self).await?, None).await
    }
}

impl<'c, C: Connection> Acquire<'c> for &'c mut C {
    type Database = C::Database;

    type Connection = &'c mut <C::Database as Database>::Connection;

    async fn acquire(self) -> Result<Self::Connection, Error> {
        Ok(self)
    }

    async fn begin(self) -> Result<Transaction<'c, C::Database>, Error> {
        Transaction::begin(self, None).await
    }
}

// Upstream keeps this impl in `transaction.rs`.
impl<'t, DB: Database> Acquire<'t> for &'t mut Transaction<'_, DB> {
    type Database = DB;

    type Connection = &'t mut DB::Connection;

    #[inline]
    async fn acquire(self) -> Result<Self::Connection, Error> {
        Ok(&mut **self)
    }

    /// Begins a nested transaction: a savepoint.
    #[inline]
    async fn begin(self) -> Result<Transaction<'t, DB>, Error> {
        Transaction::begin(&mut **self, None).await
    }
}

impl<'c, DB: Database> Acquire<'c> for &'c mut PoolConnection<DB> {
    type Database = DB;

    type Connection = &'c mut DB::Connection;

    async fn acquire(self) -> Result<Self::Connection, Error> {
        Ok(&mut **self)
    }

    async fn begin(self) -> Result<Transaction<'c, DB>, Error> {
        Transaction::begin(&mut **self, None).await
    }
}
