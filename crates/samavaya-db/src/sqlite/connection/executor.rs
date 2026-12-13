// Ported from SQLx: sqlx-sqlite/src/connection/executor.rs

use crate::error::Error;
use crate::executor::{Execute, Executor};
use crate::sql_str::SqlStr;
use crate::sqlite::{Sqlite, SqliteConnection, SqliteQueryResult, SqliteRow, SqliteStatement, SqliteTypeInfo};
use crate::stream::try_stream;
use either::Either;
use karmaio::stream::Stream;

impl<'c> Executor<'c> for &'c mut SqliteConnection {
    type Database = Sqlite;

    fn fetch_many<'q, E>(self, mut query: E) -> impl Stream<Item = Result<Either<SqliteQueryResult, SqliteRow>, Error>>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        let arguments = query.take_arguments().map_err(Error::Encode);
        let persistent = query.persistent() && matches!(arguments, Ok(Some(_)));
        let sql = query.sql();

        try_stream! {
            let arguments = arguments?;
            let mut rows = self
                .worker
                .execute(sql, arguments, self.row_channel_size, persistent, None)
                .await?;

            // Dropping the stream drops the receiver, which stops the worker stepping the
            // statement.
            while let Some(result) = rows.recv().await {
                r#yield!(result?);
            }

            Ok(())
        }
    }

    async fn fetch_optional<'q, E>(self, mut query: E) -> Result<Option<SqliteRow>, Error>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        let arguments = query.take_arguments().map_err(Error::Encode)?;
        let persistent = query.persistent() && arguments.is_some();
        let sql = query.sql();

        let mut rows = self
            .worker
            .execute(sql, arguments, self.row_channel_size, persistent, Some(1))
            .await?;

        while let Some(result) = rows.recv().await {
            if let Either::Right(row) = result? {
                return Ok(Some(row));
            }
        }

        Ok(None)
    }

    async fn prepare_with(self, sql: SqlStr, _parameters: &[SqliteTypeInfo]) -> Result<SqliteStatement, Error> {
        self.worker.prepare(sql).await
    }
}
