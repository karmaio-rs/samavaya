// Ported from SQLx: sqlx-core/src/executor.rs

//! Executing queries against a connection.

use std::fmt::Debug;

use either::Either;
use karmaio::stream::Stream;

use crate::database::Database;
use crate::error::{BoxDynError, Error};
use crate::sql_str::{SqlSafeStr, SqlStr};
use crate::stream;

/// A type that contains or can provide a database
/// connection to use for executing queries against the database.
///
/// No guarantees are provided that successive queries run on the same
/// physical database connection.
///
/// A [`Connection`](crate::connection::Connection) is an `Executor` that guarantees that
/// successive queries are ran on the same physical database connection.
///
/// Implemented for `&mut` references to each driver's connection type. A
/// [`Transaction`](crate::transaction::Transaction) dereferences to its connection, so pass
/// `&mut *transaction` where an `Executor` is expected.
///
/// # Note: Methods Not for General Use
/// This is a building-block trait that is exposed mainly for use as a trait bound.
///
/// Instead of calling the methods of this trait, use the free functions in the crate root:
/// * [`query()`]: use for DML queries (`SELECT`, `INSERT`, `UPDATE`, `DELETE`, etc.)
///     * uses and caches prepared statements internally per-connection
///     * may use argument placeholders (MySQL/MariaDB: `?`, Postgres/SQLite: `$1`, `$2`, etc.)
///     * one query per string
/// * [`query_as()`], [`query_scalar()`]: preferred for DML queries with type mapping
/// * [`raw_sql()`]: for DDL (`CREATE`, `ALTER`, etc.), batch queries and administration functions
///     * accepts multiple queries separated by semicolons (`;`) in the same string
///     * never uses prepared statements
///
/// [`query()`]: crate::query::query
/// [`query_as()`]: crate::query_as::query_as
/// [`query_scalar()`]: crate::query_scalar::query_scalar
/// [`raw_sql()`]: crate::raw_sql::raw_sql
#[allow(async_fn_in_trait)]
pub trait Executor<'c>: Debug + Sized {
    /// The database this executor runs queries against.
    type Database: Database;

    /// Execute the query and return the total number of rows affected.
    async fn execute<'q, E>(self, query: E) -> Result<<Self::Database as Database>::QueryResult, Error>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        stream::try_collect(self.execute_many(query)).await
    }

    /// Execute multiple queries and return the rows affected from each query, in a stream.
    fn execute_many<'q, E>(
        self,
        query: E,
    ) -> impl Stream<Item = Result<<Self::Database as Database>::QueryResult, Error>>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        stream::filter_map_ok(self.fetch_many(query), |step| match step {
            Either::Left(rows) => Some(rows),
            Either::Right(_) => None,
        })
    }

    /// Execute the query and return the generated results as a stream.
    fn fetch<'q, E>(self, query: E) -> impl Stream<Item = Result<<Self::Database as Database>::Row, Error>>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        stream::filter_map_ok(self.fetch_many(query), |step| match step {
            Either::Left(_) => None,
            Either::Right(row) => Some(row),
        })
    }

    /// Execute multiple queries and return the generated results as a stream
    /// from each query, in a stream.
    #[allow(clippy::type_complexity, reason = "the item type is clearest spelled out in full")]
    fn fetch_many<'q, E>(
        self,
        query: E,
    ) -> impl Stream<
        Item = Result<Either<<Self::Database as Database>::QueryResult, <Self::Database as Database>::Row>, Error>,
    >
    where
        E: 'q + Execute<'q, Self::Database>;

    /// Execute the query and return all the generated results, collected into a [`Vec`].
    async fn fetch_all<'q, E>(self, query: E) -> Result<Vec<<Self::Database as Database>::Row>, Error>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        stream::try_collect(self.fetch(query)).await
    }

    /// Execute the query and returns exactly one row.
    async fn fetch_one<'q, E>(self, query: E) -> Result<<Self::Database as Database>::Row, Error>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        self.fetch_optional(query).await?.ok_or(Error::RowNotFound)
    }

    /// Execute the query and returns at most one row.
    async fn fetch_optional<'q, E>(self, query: E) -> Result<Option<<Self::Database as Database>::Row>, Error>
    where
        E: 'q + Execute<'q, Self::Database>;

    /// Prepare the SQL query to inspect the type information of its parameters
    /// and results.
    ///
    /// Be advised that when using the `query`, `query_as`, or `query_scalar` functions, the query
    /// is transparently prepared and executed.
    ///
    /// This explicit API is provided to allow access to the statement metadata available after
    /// it prepared but before the first row is returned.
    #[inline]
    async fn prepare(self, query: SqlStr) -> Result<<Self::Database as Database>::Statement, Error> {
        self.prepare_with(query, &[]).await
    }

    /// Prepare the SQL query, with parameter type information, to inspect the
    /// type information about its parameters and results.
    ///
    /// Only some database drivers (PostgreSQL) can take advantage of
    /// this extra information to influence parameter type inference.
    async fn prepare_with(
        self,
        sql: SqlStr,
        parameters: &[<Self::Database as Database>::TypeInfo],
    ) -> Result<<Self::Database as Database>::Statement, Error>;
}

/// A type that may be executed against a database connection.
///
/// Implemented for the following:
///
///  * [`SqlSafeStr`] types, such as `&'static str`
///  * [`Query`](crate::query::Query) and the other query types
pub trait Execute<'q, DB: Database>: Sized {
    /// Gets the SQL that will be executed.
    fn sql(self) -> SqlStr;

    /// Gets the previously cached statement, if available.
    fn statement(&self) -> Option<&DB::Statement>;

    /// Returns the arguments to be bound against the query string.
    ///
    /// Returning `Ok(None)` for `Arguments` indicates to use a "simple" query protocol and to not
    /// prepare the query. Returning `Ok(Some(Default::default()))` is an empty arguments object that
    /// will be prepared (and cached) before execution.
    ///
    /// Returns `Err` if encoding any of the arguments failed.
    fn take_arguments(&mut self) -> Result<Option<<DB as Database>::Arguments>, BoxDynError>;

    /// Returns `true` if the statement should be cached.
    fn persistent(&self) -> bool;
}

impl<DB: Database, T> Execute<'_, DB> for T
where
    T: SqlSafeStr,
{
    #[inline]
    fn sql(self) -> SqlStr {
        self.into_sql_str()
    }

    #[inline]
    fn statement(&self) -> Option<&DB::Statement> {
        None
    }

    #[inline]
    fn take_arguments(&mut self) -> Result<Option<<DB as Database>::Arguments>, BoxDynError> {
        Ok(None)
    }

    #[inline]
    fn persistent(&self) -> bool {
        true
    }
}

impl<DB: Database, T> Execute<'_, DB> for (T, Option<<DB as Database>::Arguments>)
where
    T: SqlSafeStr,
{
    #[inline]
    fn sql(self) -> SqlStr {
        self.0.into_sql_str()
    }

    #[inline]
    fn statement(&self) -> Option<&DB::Statement> {
        None
    }

    #[inline]
    fn take_arguments(&mut self) -> Result<Option<<DB as Database>::Arguments>, BoxDynError> {
        Ok(self.1.take())
    }

    #[inline]
    fn persistent(&self) -> bool {
        true
    }
}
