//! Handles to named connections.

use std::fmt;
use std::rc::Rc;

use karmaio::stream::Stream;
use samavaya_db::any::{Any, AnyKind, AnyPool, AnyQueryResult, AnyRow, AnyStatement, AnyTypeInfo};
use samavaya_db::sql_str::SqlStr;
use samavaya_db::{Either, Execute, Executor};

use super::registry::Entry;
use super::scope;
use super::transaction::{self, Target, Transaction};
use crate::error::{Error, Result};

/// A handle to a registered connection, from [`db::connection`](super::connection) or
/// [`db::default_connection`](super::default_connection).
///
/// Queries run on it as their executor use the transaction the current scope has open on this
/// connection, if any, and otherwise a connection from its pool. A handle keeps the pool it was
/// looked up with, even if the connection is registered again.
#[derive(Clone)]
pub struct Connection {
    entry: Rc<Entry>,
}

impl Connection {
    pub(crate) fn new(entry: Rc<Entry>) -> Self {
        Self { entry }
    }

    pub(crate) fn entry(&self) -> &Rc<Entry> {
        &self.entry
    }

    /// The name the connection is registered as.
    pub fn name(&self) -> &str {
        &self.entry.name
    }

    /// The connection's pool: its writer, when it has read replicas.
    pub fn pool(&self) -> &AnyPool {
        &self.entry.pool
    }

    /// The connection's read replicas' pools; empty without replicas.
    pub fn read_pools(&self) -> &[AnyPool] {
        self.entry.readers()
    }

    /// The connection's backend.
    pub fn kind(&self) -> AnyKind {
        self.entry.pool.kind()
    }

    /// Begins a transaction to commit or roll back by hand.
    ///
    /// Inside a scope with a transaction open on this connection, this begins a savepoint
    /// inside it instead. Ambient queries join the returned transaction only inside its
    /// [`scope`](Transaction::scope).
    ///
    /// # Errors
    ///
    /// Returns an error if no connection can be acquired, or the transaction can't begin.
    pub async fn begin(&self) -> Result<Transaction<'static>> {
        match scope::transaction_for(&self.entry.name) {
            Some(shared) => shared.begin_level().await,
            None => Transaction::begin_root(&self.entry).await,
        }
    }

    /// Runs `f` in a transaction on this connection, which commits when `f` returns `Ok` and
    /// rolls back otherwise.
    ///
    /// Ambient queries on this connection inside `f` join the transaction. Inside a scope with
    /// a transaction already open on this connection, `f` runs in a savepoint.
    ///
    /// # Errors
    ///
    /// Returns `f`'s error after rolling back. Also returns an error if the transaction can't
    /// begin or commit, and [`Error::AfterCommit`](crate::Error::AfterCommit) if it committed but
    /// after-commit work failed.
    pub async fn transaction<T>(&self, f: impl AsyncFnOnce(&mut Transaction<'_>) -> Result<T>) -> Result<T> {
        transaction::run(self.begin().await?, f).await
    }

    /// Runs `f` in a transaction as [`transaction`](Self::transaction) does, and runs it again
    /// from the start, in a new transaction, when the database cancels the transaction in a way
    /// [`Error::is_retryable`] reports, such as a deadlock or serialization failure.
    ///
    /// `attempts` counts the first one. A failed attempt rolls back and discards its
    /// [`after_commit`](super::after_commit) work; attempts follow each other at once. Inside a
    /// scope with a transaction already open on this connection, `f` runs once, in a savepoint:
    /// only the outermost transaction can be retried.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] if `attempts` is 0. Otherwise returns the last attempt's
    /// error, or the first one that isn't retryable.
    pub async fn transaction_with_attempts<T>(
        &self,
        attempts: u32,
        mut f: impl AsyncFnMut(&mut Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        if attempts == 0 {
            return Err(Error::InvalidQuery("a transaction needs at least one attempt"));
        }
        let attempts = if scope::transaction_for(&self.entry.name).is_some() {
            1
        } else {
            attempts
        };
        let mut attempt = 1;
        loop {
            let result = match self.begin().await {
                Ok(tx) => transaction::run(tx, async |tx| f(tx).await).await,
                Err(error) => Err(error),
            };
            match result {
                Err(error) if attempt < attempts && error.is_retryable() => attempt += 1,
                result => return result,
            }
        }
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("name", &self.entry.name)
            .field("pool", &self.entry.pool)
            .finish()
    }
}

impl<'c> Executor<'c> for &'c Connection {
    type Database = Any;

    fn fetch_many<'q, E>(
        self,
        query: E,
    ) -> impl Stream<Item = Result<Either<AnyQueryResult, AnyRow>, samavaya_db::Error>>
    where
        E: 'q + Execute<'q, Any>,
    {
        Target::resolve(&self.entry).fetch_many(query)
    }

    async fn execute<'q, E>(self, query: E) -> Result<AnyQueryResult, samavaya_db::Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        Target::resolve(&self.entry).execute(query).await
    }

    async fn fetch_all<'q, E>(self, query: E) -> Result<Vec<AnyRow>, samavaya_db::Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        Target::resolve(&self.entry).fetch_all(query).await
    }

    async fn fetch_optional<'q, E>(self, query: E) -> Result<Option<AnyRow>, samavaya_db::Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        Target::resolve(&self.entry).fetch_optional(query).await
    }

    async fn prepare_with(self, sql: SqlStr, parameters: &[AnyTypeInfo]) -> Result<AnyStatement, samavaya_db::Error> {
        Target::resolve(&self.entry).prepare_with(sql, parameters).await
    }
}
