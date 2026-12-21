//! Inserts that replace conflicting rows: `REPLACE` on MySQL and MariaDB, `INSERT OR REPLACE` on
//! SQLite.

use samavaya_db::FromRow;

use super::Builder;
use super::expr::IntoColumn;
use super::returning::decode;
use super::values::IntoRows;
use crate::backend::{Replace, Returning};
use crate::db::Record;
use crate::error::Result;
use crate::sql::Value;
use crate::sql::ast::{Conflict, ConflictAction, Statement};

fn replace<DB: Replace>() -> Option<Conflict<Value<DB>>> {
    Some(Conflict {
        target: Vec::new(),
        action: ConflictAction::Replace,
    })
}

impl<M, DB: Replace> Builder<M, DB> {
    /// Inserts rows, first deleting every row that one would conflict with on any unique index:
    /// `REPLACE` on MySQL and MariaDB, `INSERT OR REPLACE` on SQLite. Postgres has none and fails
    /// at run time; [`upsert`](Self::upsert) updates the conflicting row instead.
    ///
    /// A replaced row is deleted, not updated: columns the new row doesn't set take their
    /// defaults, an auto-incrementing key changes unless set, and MySQL runs the foreign key
    /// actions and delete triggers of a delete (SQLite runs its delete triggers only with
    /// `recursive_triggers` on). One row can replace several, one per unique index it conflicts
    /// on. Like the other bulk writes, it runs no model hooks or events.
    ///
    /// Returns the rows affected, as the database counts them: MySQL counts the deleted rows and
    /// the inserted ones, SQLite only the inserted ones. Inserting no rows runs no query.
    ///
    /// ```
    /// # use samavaya::db::{self, values};
    /// # async fn example() -> samavaya::Result<()> {
    /// db::table("settings")
    ///     .insert_or_replace(values! { key: "theme", value: "dark" })
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the rows set different columns, the database is Postgres, or the
    /// insert fails.
    pub async fn insert_or_replace(&self, rows: impl IntoRows<DB>) -> Result<u64> {
        let rows = rows.into_rows();
        if rows.is_empty() {
            return Ok(0);
        }
        self.execute(Statement::Insert(self.insert_statement(rows, replace())?))
            .await
    }

    /// Inserts the rows `query` returns, its columns in the order of `columns`, replacing
    /// conflicting rows as [`insert_or_replace`](Self::insert_or_replace) does:
    /// `REPLACE INTO .. (columns) SELECT ..`.
    ///
    /// # Errors
    ///
    /// Returns an error if a column isn't a plain column name, the database is Postgres, or the
    /// insert fails.
    pub async fn insert_or_replace_using<C: IntoColumn<DB>, N>(
        &self,
        columns: impl IntoIterator<Item = C>,
        query: Builder<N, DB>,
    ) -> Result<u64> {
        self.execute(Statement::Insert(self.insert_using_statement(
            columns,
            query,
            replace(),
        )?))
        .await
    }
}

impl<DB: Replace + Returning> Builder<(), DB> {
    /// Inserts rows, replacing conflicting rows as
    /// [`insert_or_replace`](Self::insert_or_replace) does, and returns them as stored, decoded
    /// as `T`: the query's selection (`select`) or every column. SQLite and MariaDB have it;
    /// MySQL and Postgres fail at run time.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows set different columns, the database has no returning
    /// replace, the insert fails or a row doesn't decode.
    pub async fn insert_or_replace_returning<T>(&self, rows: impl IntoRows<DB>) -> Result<Vec<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        decode(&self.insert_returning_rows(rows, replace()).await?)
    }
}

impl<M: Record, DB: Replace + Returning> Builder<M, DB> {
    /// Inserts rows, replacing conflicting rows as
    /// [`insert_or_replace`](Self::insert_or_replace) does, and returns them as stored, with the
    /// relations the query loads; no model hooks or events run. SQLite and MariaDB have it;
    /// MySQL and Postgres fail at run time.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows set different columns, the database has no returning
    /// replace, the insert fails or a row doesn't decode.
    pub async fn insert_or_replace_returning(&self, rows: impl IntoRows<DB>) -> Result<Vec<M>>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        let rows = self.insert_returning_rows(rows, replace()).await?;
        self.returned(rows).await
    }
}
