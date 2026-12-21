//! Writes that return rows (`RETURNING`), on Postgres, SQLite and `Any`.

use samavaya_db::FromRow;

use super::Builder;
use super::execute::fetch_all;
use super::values::{IntoRows, Values};
use crate::backend::Returning;
use crate::db::Record;
use crate::error::{Error, Result};
use crate::sql::Value;
use crate::sql::ast::{self, Conflict, Delete, Statement, Update};

impl<M, DB: Returning> Builder<M, DB> {
    /// What the write returns: the query's selection, or every column, read from the written
    /// table without qualifying them, as SQLite requires.
    fn returning(&self, table: &str) -> Vec<ast::Selection<Value<DB>>> {
        if self.select.columns.is_empty() {
            return vec![ast::Selection {
                expr: ast::Expr::All(None),
                alias: None,
            }];
        }
        let mut columns = self.select.columns.clone();
        for column in &mut columns {
            match &mut column.expr {
                ast::Expr::All(qualifier) if qualifier.as_deref() == Some(table) => *qualifier = None,
                ast::Expr::Column(column) if column.table.as_deref() == Some(table) => column.table = None,
                _ => {}
            }
        }
        columns
    }

    pub(super) async fn insert_returning_rows(
        &self,
        rows: impl IntoRows<DB>,
        conflict: Option<Conflict<Value<DB>>>,
    ) -> Result<Vec<DB::Row>> {
        let rows = rows.into_rows();
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let mut insert = self.insert_statement(rows, conflict)?;
        insert.returning = self.returning(&insert.table.name);
        fetch_all(&self.on, &Statement::Insert(insert), true).await
    }

    async fn update_returning_rows(&self, values: Values<DB>) -> Result<Vec<DB::Row>> {
        let table = self.write_table("an update needs a query on one table, with filters only")?;
        let returning = self.returning(&table.name);
        let update = Update {
            table,
            index_hints: self.select.index_hints.clone(),
            set: values.assignments(),
            filter: self.select.filter.clone(),
            returning,
        };
        fetch_all(&self.on, &Statement::Update(update), true).await
    }

    async fn delete_returning_rows(&self) -> Result<Vec<DB::Row>> {
        if let Some(values) = &self.soft_delete {
            return self.update_returning_rows(values()).await;
        }
        let table = self.write_table("a delete needs a query on one table, with filters only")?;
        let returning = self.returning(&table.name);
        let delete = Delete {
            table,
            filter: self.select.filter.clone(),
            returning,
        };
        fetch_all(&self.on, &Statement::Delete(delete), true).await
    }
}

impl<DB: Returning> Builder<(), DB> {
    /// Inserts rows and returns them as stored, decoded as `T`: the query's selection (`select`)
    /// or every column. MySQL fails at run time.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows set different columns, the insert fails or a row doesn't
    /// decode.
    pub async fn insert_returning<T>(&self, rows: impl IntoRows<DB>) -> Result<Vec<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        decode(&self.insert_returning_rows(rows, None).await?)
    }

    /// Updates the matching rows and returns them as updated, decoded as `T`. MySQL and MariaDB
    /// fail at run time.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, the update fails or a row doesn't
    /// decode.
    pub async fn update_returning<T>(&self, values: Values<DB>) -> Result<Vec<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        decode(&self.update_returning_rows(values).await?)
    }

    /// Deletes the matching rows and returns them, decoded as `T`. MySQL fails at run time.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, the delete fails or a row doesn't
    /// decode.
    pub async fn delete_returning<T>(&self) -> Result<Vec<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        decode(&self.delete_returning_rows().await?)
    }
}

pub(super) fn decode<T, R: samavaya_db::Row>(rows: &[R]) -> Result<Vec<T>>
where
    T: for<'r> FromRow<'r, R>,
{
    rows.iter().map(|row| T::from_row(row).map_err(Error::from)).collect()
}

impl<M: Record, DB: Returning> Builder<M, DB> {
    /// Decodes returned rows, loading the query's relations for a model query.
    pub(super) async fn returned(&self, rows: Vec<DB::Row>) -> Result<Vec<M>>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        let mut records = decode(&rows)?;
        if let Some((reader, plan)) = self.page_loader(M::__reader::<DB>()) {
            (reader.finish)(&*plan, &mut records, &rows).await?;
        }
        Ok(records)
    }

    /// Inserts rows and returns them as stored. Bulk writes run no model hooks or events.
    /// MySQL fails at run time.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows set different columns, the insert fails or a row doesn't
    /// decode.
    pub async fn insert_returning(&self, rows: impl IntoRows<DB>) -> Result<Vec<M>>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        let rows = self.insert_returning_rows(rows, None).await?;
        self.returned(rows).await
    }

    /// Updates the matching rows and returns them as updated, with the relations the query
    /// loads; no model hooks or events run. MySQL and MariaDB fail at run time.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, the update fails or a row doesn't
    /// decode.
    pub async fn update_returning(&self, values: Values<DB>) -> Result<Vec<M>>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        let rows = self.update_returning_rows(values).await?;
        self.returned(rows).await
    }

    /// Deletes the matching rows and returns them; no model hooks or events run. A
    /// soft-deleting model's rows are soft-deleted and returned as updated. MySQL fails at run
    /// time.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, the delete fails or a row doesn't
    /// decode.
    pub async fn delete_returning(&self) -> Result<Vec<M>>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        let rows = self.delete_returning_rows().await?;
        self.returned(rows).await
    }
}
