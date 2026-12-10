// Ported from SQLx: sqlx-core/src/pool/executor.rs

//! Running queries directly on a pool.

use either::Either;
use karmaio::stream::Stream;

use crate::database::Database;
use crate::error::Error;
use crate::executor::{Execute, Executor};
use crate::pool::Pool;
use crate::sql_str::SqlStr;
use crate::stream::{TryAsyncStream, try_stream};

/// Each query acquires a connection from the current core's pool and returns it when done.
/// Successive queries may run on different connections; use a transaction or
/// [`Pool::acquire`] to keep one.
impl<'p, DB: Database> Executor<'p> for &'_ Pool<DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
{
    type Database = DB;

    fn fetch_many<'q, E>(self, query: E) -> impl Stream<Item = Result<Either<DB::QueryResult, DB::Row>, Error>>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        let pool = self.clone();

        // The stream borrows nothing but `query`.
        let stream: TryAsyncStream<'q, _> = try_stream! {
            let mut conn = pool.acquire().await?;
            let mut s = conn.fetch_many(query);

            while let Some(v) = s.next().await.transpose()? {
                r#yield!(v);
            }

            Ok(())
        };
        stream
    }

    async fn fetch_optional<'q, E>(self, query: E) -> Result<Option<DB::Row>, Error>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        self.acquire().await?.fetch_optional(query).await
    }

    async fn prepare_with(
        self,
        sql: SqlStr,
        parameters: &[<Self::Database as Database>::TypeInfo],
    ) -> Result<<Self::Database as Database>::Statement, Error> {
        self.acquire().await?.prepare_with(sql, parameters).await
    }
}
