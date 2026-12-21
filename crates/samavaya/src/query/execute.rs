//! Running queries: reading rows, aggregates, streams, and writes.

use std::any::Any as AnyType;
use std::pin::pin;
use std::rc::Rc;

use karmaio::stream::Stream;
use samavaya_db::query_result::QueryResult;
use samavaya_db::{Decode, FromRow, Type};

use super::Builder;
use super::expr::{Expr, IntoColumn, IntoExpr, col};
use super::target::{On, Resolved};
use super::typed::{ColumnOf, Reader, SumOf};
use super::values::{IntoRows, Values};

use crate::backend::{Backend, Dialect};
use crate::db::listener;
use crate::db::stream::{TryAsyncStream, Yielder};
use crate::error::{Error, Result};
use crate::sql::ast::{
    self, Aggregate, Assignment, Cast, ColumnRef, Condition, Conflict, ConflictAction, Delete, Distinct, Insert,
    InsertSource, Name, Select, Selection, Source, Statement, Table, Update,
};
use crate::sql::{Compiled, Value, compile, compile_noting};

/// Compiles `statement` for `conn`, noting its bound values' types while a query listener is
/// registered.
pub(crate) fn compile_for<DB: Backend>(
    conn: &DB::Connection,
    statement: &Statement<Value<DB>>,
) -> Result<Compiled<DB>> {
    let mut arguments = DB::arguments(conn);
    let mut bindings = Vec::new();
    let noting = listener::listening().then_some(&mut bindings);
    let sql = compile_noting(statement, DB::dialect(conn), &mut arguments, noting)?;
    Ok(Compiled {
        sql,
        arguments,
        bindings,
    })
}

fn query<DB: Backend>(select: Select<Value<DB>>) -> Statement<Value<DB>> {
    Statement::Query(ast::Query::Select(Box::new(select)))
}

/// The unqualified name of a column given as `"table.column"`.
fn column_name(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(_, column)| column)
}

impl<M, DB: Backend> Builder<M, DB> {
    /// The SQL the query compiles to for `dialect`, with placeholders for its values.
    ///
    /// # Errors
    ///
    /// Returns an error if the query can't be compiled for `dialect`.
    pub fn to_sql(&self, dialect: Dialect) -> Result<String> {
        let mut arguments = DB::arguments_for(dialect);
        Ok(compile(&query(self.select.clone()), dialect, &mut arguments)?)
    }

    pub(crate) async fn fetch_all(&self, select: Select<Value<DB>>) -> Result<Vec<DB::Row>> {
        fetch_all(&self.on, &query(select), self.writer).await
    }

    async fn fetch_optional(&self, select: Select<Value<DB>>) -> Result<Option<DB::Row>> {
        fetch_optional(&self.on, &query(select), self.writer).await
    }

    pub(super) async fn execute(&self, statement: Statement<Value<DB>>) -> Result<u64> {
        execute(&self.on, &statement).await
    }

    // Reading rows.

    /// Returns every row as the backend's row type, to read columns by name or position.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn rows(&self) -> Result<Vec<DB::Row>> {
        self.fetch_all(self.select.clone()).await
    }

    /// Returns every row, decoded as `T`: a tuple (`get::<(i64, String)>()`), the backend's row
    /// type, or a struct that derives `FromRow`.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a row doesn't decode.
    pub(crate) async fn get_as<T>(&self) -> Result<Vec<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        let rows = self.fetch_all(self.select.clone()).await?;
        rows.iter().map(|row| T::from_row(row).map_err(Error::from)).collect()
    }

    /// Returns the first row, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the row doesn't decode.
    pub(crate) async fn first_as<T>(&self) -> Result<Option<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        let mut select = self.select.clone();
        select.limit = Some(1);
        match self.fetch_optional(select).await? {
            Some(row) => Ok(Some(T::from_row(&row)?)),
            None => Ok(None),
        }
    }

    /// Returns the only row.
    ///
    /// # Errors
    ///
    /// Returns [`RowNotFound`](samavaya_db::Error::RowNotFound) if there is none,
    /// [`Error::MultipleRows`] if there are several, or an error if the query fails or the row
    /// doesn't decode.
    pub(crate) async fn sole_as<T>(&self) -> Result<T>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        let mut select = self.select.clone();
        select.limit = Some(2);
        let rows = self.fetch_all(select).await?;
        match rows.as_slice() {
            [row] => Ok(T::from_row(row)?),
            [] => Err(samavaya_db::Error::RowNotFound.into()),
            _ => Err(Error::MultipleRows),
        }
    }

    /// Returns the row whose `id` column is `id`, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the row doesn't decode.
    pub(crate) async fn find_as<T>(&self, id: impl IntoExpr<DB>) -> Result<Option<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        self.clone().filter(col("id").eq(id)).first_as().await
    }

    fn selecting(&self, column: Expr<DB>) -> Select<Value<DB>> {
        let mut select = self.select.clone();
        select.columns = vec![ast::Selection {
            expr: column.0,
            alias: None,
        }];
        select
    }

    /// Returns one column of the first row: `value::<String>("email")`.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the value doesn't decode.
    pub async fn value<T>(&self, column: impl ColumnOf<DB, T>) -> Result<Option<T>>
    where
        T: for<'r> Decode<'r, DB> + Type<DB>,
    {
        let mut select = self.selecting(column.column_of());
        select.limit = Some(1);
        match self.fetch_optional(select).await? {
            Some(row) => Ok(Some(DB::first(&row)?)),
            None => Ok(None),
        }
    }

    /// Returns one column of every row: `pluck::<String>("email")`.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a value doesn't decode.
    pub async fn pluck<T>(&self, column: impl ColumnOf<DB, T>) -> Result<Vec<T>>
    where
        T: for<'r> Decode<'r, DB> + Type<DB>,
    {
        let rows = self.fetch_all(self.selecting(column.column_of())).await?;
        rows.iter().map(|row| DB::first(row).map_err(Error::from)).collect()
    }

    // Aggregates.

    /// A query selecting only `expr` over the rows this query returns. Grouped, distinct and
    /// limited queries are read as a subquery, so the aggregate covers their rows.
    fn aggregating(&self, expr: ast::Expr<Value<DB>>) -> Select<Value<DB>> {
        let mut select = self.select.clone();
        let selection = ast::Selection { expr, alias: None };

        if select.group_by.is_empty()
            && matches!(select.distinct, Distinct::No)
            && select.limit.is_none()
            && select.offset.is_none()
        {
            select.columns = vec![selection];
            select.order_by.clear();
            return select;
        }

        if select.limit.is_none() && select.offset.is_none() {
            select.order_by.clear();
        }
        let mut outer = Select::from(Source::Subquery(
            Box::new(ast::Query::Select(Box::new(select))),
            "aggregate".into(),
        ));
        outer.columns = vec![selection];
        outer
    }

    /// The number of rows.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn count(&self) -> Result<u64> {
        let select = self.aggregating(ast::Expr::Aggregate(Aggregate::Count, Box::new(ast::Expr::All(None))));
        let row = self.fetch_optional(select).await?;
        let count = row.map(|row| DB::first_i64(&row)).transpose()?.unwrap_or(0);
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Whether any row matches.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn exists(&self) -> Result<bool> {
        let mut inner = self.select.clone();
        inner.order_by.clear();
        let mut select = Select::from(Source::Table(Table::new("")));
        select.from = None;
        select.columns = vec![Selection {
            expr: ast::Expr::Case(
                vec![(
                    Condition::Exists {
                        query: Box::new(ast::Query::Select(Box::new(inner))),
                        negated: false,
                    },
                    ast::Expr::Value(DB::int(1)),
                )],
                Some(Box::new(ast::Expr::Value(DB::int(0)))),
            ),
            alias: None,
        }];
        let row = self.fetch_optional(select).await?;
        Ok(row.map(|row| DB::first_i64(&row)).transpose()? == Some(1))
    }

    /// Whether no row matches.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn doesnt_exist(&self) -> Result<bool> {
        Ok(!self.exists().await?)
    }

    async fn aggregate_value<T>(&self, aggregate: Aggregate, column: Expr<DB>, cast: Option<Cast>) -> Result<Option<T>>
    where
        T: for<'r> Decode<'r, DB> + Type<DB>,
    {
        let mut expr = ast::Expr::Aggregate(aggregate, Box::new(column.0));
        if let Some(cast) = cast {
            expr = ast::Expr::Cast(Box::new(expr), cast);
        }
        let row = self.fetch_optional(self.aggregating(expr)).await?;
        Ok(row.map(|row| DB::first::<Option<T>>(&row)).transpose()?.flatten())
    }

    /// The smallest value of `column`, or `None` when no row matches.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the value doesn't decode.
    pub async fn min<T>(&self, column: impl ColumnOf<DB, T>) -> Result<Option<T>>
    where
        T: for<'r> Decode<'r, DB> + Type<DB>,
    {
        self.aggregate_value(Aggregate::Min, column.column_of(), None).await
    }

    /// The largest value of `column`, or `None` when no row matches.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the value doesn't decode.
    pub async fn max<T>(&self, column: impl ColumnOf<DB, T>) -> Result<Option<T>>
    where
        T: for<'r> Decode<'r, DB> + Type<DB>,
    {
        self.aggregate_value(Aggregate::Max, column.column_of(), None).await
    }

    /// The sum of `column`, or `None` when no row matches. A typed column's sum widens so it
    /// can't overflow: `sum(Post::votes)` is an `i64` for an integer column, an `f64` for a float
    /// column and the decimal type itself for a decimal column. An untyped column's sum is
    /// converted to the type named: `sum::<i64>("votes")`, which can also be narrower.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails, or the sum doesn't fit its type.
    pub async fn sum<S>(&self, column: impl SumOf<DB, S>) -> Result<Option<S>>
    where
        S: for<'r> Decode<'r, DB> + Type<DB>,
    {
        let row = self.fetch_optional(self.aggregating(column.__sum().0)).await?;
        Ok(row.map(|row| DB::first::<Option<S>>(&row)).transpose()?.flatten())
    }

    /// The average of `column` as a float, or `None` when no row matches.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn avg(&self, column: impl IntoColumn<DB>) -> Result<Option<f64>> {
        let expr = ast::Expr::Cast(
            Box::new(ast::Expr::Aggregate(Aggregate::Avg, Box::new(column.into_column().0))),
            Cast::Double,
        );
        let row = self.fetch_optional(self.aggregating(expr)).await?;
        Ok(row.map(|row| DB::first_f64(&row)).transpose()?.flatten())
    }

    // Streams.

    /// Streams the rows, decoded as `T`, holding one connection until the stream ends or is
    /// dropped.
    ///
    /// Inside a transaction, the transaction's connection is busy while the stream is open: other
    /// queries on it fail rather than wait.
    pub(crate) fn cursor_as<T>(&self) -> TryAsyncStream<'static, T, Error>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        stream(self.on.clone(), query(self.select.clone()), self.writer)
    }

    /// Streams the rows in pages of `size`, one query per page, ordered by the query's order,
    /// which it must have. Rows changed meanwhile can be skipped or repeated; prefer
    /// [`chunk_by_id`](Self::chunk_by_id) when updating the rows being read.
    ///
    /// The stream's first item is an error if `size` is 0 or the query has no order.
    pub(crate) fn chunk_as<T>(
        &self,
        size: u64,
        loader: Option<(Reader<T, DB>, Rc<dyn AnyType>)>,
    ) -> TryAsyncStream<'static, Vec<T>, Error>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        let query = self.untyped();

        TryAsyncStream::new(move |yielder: Yielder<Vec<T>>| async move {
            if size == 0 {
                return Err(Error::InvalidQuery("a chunk size must be at least 1"));
            }
            if query.select.order_by.is_empty() {
                return Err(Error::InvalidQuery(
                    "`chunk` needs an order: add `order_by`, or use `chunk_by_id`",
                ));
            }

            let start = query.select.offset.unwrap_or(0);
            let mut remaining = query.select.limit;
            let mut read = 0;

            loop {
                let take = remaining.map_or(size, |r| r.min(size));
                if take == 0 {
                    return Ok(());
                }

                let mut select = query.select.clone();
                select.offset = Some(start + read).filter(|&o| o > 0);
                select.limit = Some(take);
                let rows = query.fetch_all(select).await?;
                let count = rows.len() as u64;
                read += count;
                remaining = remaining.map(|r| r - count.min(r));

                if count > 0 {
                    let mut page = rows.iter().map(|row| T::from_row(row)).collect::<Result<Vec<_>, _>>()?;
                    if let Some((reader, plan)) = &loader {
                        (reader.finish)(&**plan, &mut page, &rows).await?;
                    }
                    yielder.r#yield(page).await;
                }
                if count < take {
                    return Ok(());
                }
            }
        })
    }

    /// Streams the rows in pages of `size`, ordered by the integer column `key` and read after
    /// the last key of the previous page, so rows can be updated or deleted while reading them;
    /// from the highest key down if `descending`. The selection must include `key`.
    ///
    /// The stream's first item is an error if `size` is 0.
    pub(crate) fn chunk_by_id_as<T>(
        &self,
        size: u64,
        key: &str,
        descending: bool,
        loader: Option<(Reader<T, DB>, Rc<dyn AnyType>)>,
    ) -> TryAsyncStream<'static, Vec<T>, Error>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        let query = self.untyped();
        let key = key.to_owned();

        TryAsyncStream::new(move |yielder: Yielder<Vec<T>>| async move {
            if size == 0 {
                return Err(Error::InvalidQuery("a chunk size must be at least 1"));
            }

            let name = column_name(&key).to_owned();
            let mut after: Option<i64> = None;
            let mut remaining = query.select.limit;

            loop {
                let take = remaining.map_or(size, |r| r.min(size));
                if take == 0 {
                    return Ok(());
                }

                let order = if descending { col(&key).desc() } else { col(&key).asc() };
                let mut page = query.clone().reorder().order_by(order).limit(take);
                if let Some(after) = after {
                    let after = super::Expr(ast::Expr::Value(DB::int(after)));
                    page = page.filter(if descending {
                        col(&key).lt(after)
                    } else {
                        col(&key).gt(after)
                    });
                }
                let rows = page.fetch_all(page.select.clone()).await?;
                let count = rows.len() as u64;
                remaining = remaining.map(|r| r - count.min(r));

                if let Some(last) = rows.last() {
                    after = Some(DB::get_i64(last, &name)?);
                    let mut page = rows.iter().map(|row| T::from_row(row)).collect::<Result<Vec<_>, _>>()?;
                    if let Some((reader, plan)) = &loader {
                        (reader.finish)(&**plan, &mut page, &rows).await?;
                    }
                    yielder.r#yield(page).await;
                }
                if count < take {
                    return Ok(());
                }
            }
        })
    }

    /// Streams the rows one by one, reading them in pages as
    /// [`chunk_by_id_as`](Self::chunk_by_id_as) does.
    pub(crate) fn lazy_by_id_as<T>(
        &self,
        size: u64,
        key: &str,
        descending: bool,
        loader: Option<(Reader<T, DB>, Rc<dyn AnyType>)>,
    ) -> TryAsyncStream<'static, T, Error>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        let mut pages = self.chunk_by_id_as(size, key, descending, loader);

        TryAsyncStream::new(move |yielder: Yielder<T>| async move {
            while let Some(page) = pages.next().await.transpose()? {
                for row in page {
                    yielder.r#yield(row).await;
                }
            }
            Ok(())
        })
    }

    // Writes.

    /// The table written to, which must be read alone: no joins, grouping, ordering, limits or
    /// unions. The filters apply to updates and deletes.
    pub(crate) fn write_table(&self, what: &'static str) -> Result<Table> {
        let s = &self.select;
        let plain = s.joins.is_empty()
            && s.group_by.is_empty()
            && s.having.is_empty()
            && s.order_by.is_empty()
            && s.limit.is_none()
            && s.offset.is_none()
            && matches!(s.distinct, Distinct::No);
        match &s.from {
            Some(Source::Table(table)) if plain => Ok(table.clone()),
            _ => Err(Error::InvalidQuery(what)),
        }
    }

    pub(crate) fn insert_statement(
        &self,
        rows: Vec<Values<DB>>,
        conflict: Option<Conflict<Value<DB>>>,
    ) -> Result<Insert<Value<DB>>> {
        let table = self.write_table("an insert needs a query on one table")?;
        let columns: Vec<Name> = rows[0].entries.iter().map(|(name, _, _)| name.clone()).collect();

        let mut values = Vec::with_capacity(rows.len());
        for row in rows {
            if row.entries.len() != columns.len() || row.entries.iter().any(|(_, path, _)| !path.is_empty()) {
                return Err(Error::InvalidQuery(
                    "every inserted row sets the same columns, without JSON paths",
                ));
            }
            let mut row = row.entries;
            let mut ordered = Vec::with_capacity(columns.len());
            for column in &columns {
                let at = row
                    .iter()
                    .position(|(name, _, _)| name == column)
                    .ok_or(Error::InvalidQuery(
                        "every inserted row sets the same columns, without JSON paths",
                    ))?;
                ordered.push(row.swap_remove(at).2);
            }
            values.push(ordered);
        }

        Ok(Insert {
            table,
            columns,
            source: InsertSource::Values(values),
            conflict,
            returning: Vec::new(),
        })
    }

    /// Inserts rows, returning how many were inserted. Inserting no rows runs no query.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows set different columns or the insert fails.
    pub async fn insert(&self, rows: impl IntoRows<DB>) -> Result<u64> {
        let rows = rows.into_rows();
        if rows.is_empty() {
            return Ok(0);
        }
        self.execute(Statement::Insert(self.insert_statement(rows, None)?))
            .await
    }

    /// Inserts rows, skipping those that would violate a unique index, and returns how many were
    /// inserted.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows set different columns or the insert fails.
    pub async fn insert_or_ignore(&self, rows: impl IntoRows<DB>) -> Result<u64> {
        let rows = rows.into_rows();
        if rows.is_empty() {
            return Ok(0);
        }
        let conflict = Conflict {
            target: Vec::new(),
            action: ConflictAction::Ignore,
        };
        self.execute(Statement::Insert(self.insert_statement(rows, Some(conflict))?))
            .await
    }

    /// Inserts the rows `query` returns, its columns in the order of `columns`, and returns how
    /// many were inserted: `INSERT INTO .. (columns) SELECT ..`.
    ///
    /// ```
    /// # use samavaya::db::{self, col};
    /// # async fn example() -> samavaya::Result<()> {
    /// let archived = db::table("archived_posts")
    ///     .insert_using(
    ///         ["id", "title"],
    ///         db::table("posts").select(["id", "title"]).filter(col("published").eq(false)),
    ///     )
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if a column isn't a plain column name, or the insert fails.
    pub async fn insert_using<C: IntoColumn<DB>, N>(
        &self,
        columns: impl IntoIterator<Item = C>,
        query: Builder<N, DB>,
    ) -> Result<u64> {
        self.execute(Statement::Insert(self.insert_using_statement(columns, query, None)?))
            .await
    }

    /// `INSERT INTO .. (columns) SELECT ..`, for `insert_using` and its variants.
    pub(super) fn insert_using_statement<C: IntoColumn<DB>, N>(
        &self,
        columns: impl IntoIterator<Item = C>,
        query: Builder<N, DB>,
        conflict: Option<Conflict<Value<DB>>>,
    ) -> Result<Insert<Value<DB>>> {
        let table = self.write_table("an insert needs a query on one table")?;
        let columns = columns
            .into_iter()
            .map(|column| match column.into_column().0 {
                ast::Expr::Column(column) => Ok(column.name),
                _ => Err(Error::InvalidQuery("`insert_using` inserts into plain columns")),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Insert {
            table,
            columns,
            source: InsertSource::Query(Box::new(ast::Query::Select(Box::new(query.select)))),
            conflict,
            returning: Vec::new(),
        })
    }

    /// Inserts a row and returns the value of its auto-incrementing `key` column.
    ///
    /// # Errors
    ///
    /// Returns an error if the insert fails.
    pub async fn insert_get_id(&self, row: Values<DB>, key: &str) -> Result<i64> {
        let insert = self.insert_statement(vec![row], None)?;
        let key = column_name(key).to_owned();

        self.on
            .run(async |conn| {
                let mut insert = insert;
                if DB::dialect(conn) == Dialect::MySql {
                    let compiled = compile_for::<DB>(conn, &Statement::Insert(insert))?;
                    let result = DB::execute(conn, compiled).await?;
                    return result
                        .last_insert_id()
                        .ok_or(Error::InvalidQuery("the insert returned no id"));
                }

                insert.returning = vec![Selection {
                    expr: ast::Expr::Column(ColumnRef::new(None, key)),
                    alias: None,
                }];
                let compiled = compile_for::<DB>(conn, &Statement::Insert(insert))?;
                let row = DB::fetch_optional(conn, compiled)
                    .await?
                    .ok_or(samavaya_db::Error::RowNotFound)?;
                Ok(DB::first_i64(&row)?)
            })
            .await
    }

    /// Inserts rows, or updates the existing row when one would violate the unique index on
    /// `unique_by`: its `update` columns (every inserted column if empty) take the new values.
    /// Returns the rows affected, as the database counts them: MySQL counts an updated row twice.
    ///
    /// Postgres and SQLite need a unique index on exactly `unique_by`; MySQL uses every unique
    /// index of the table.
    ///
    /// # Errors
    ///
    /// Returns an error if the rows set different columns or the upsert fails.
    pub async fn upsert<'a>(
        &self,
        rows: impl IntoRows<DB>,
        unique_by: impl IntoIterator<Item = &'a str>,
        update: impl IntoIterator<Item = &'a str>,
    ) -> Result<u64> {
        let rows = rows.into_rows();
        if rows.is_empty() {
            return Ok(0);
        }

        let mut update: Vec<Name> = update.into_iter().map(|c| Name::from(c.to_owned())).collect();
        if update.is_empty() {
            update = rows[0].entries.iter().map(|(name, _, _)| name.clone()).collect();
        }
        let conflict = Conflict {
            target: unique_by.into_iter().map(|c| Name::from(c.to_owned())).collect(),
            action: ConflictAction::Update(
                update
                    .into_iter()
                    .map(|column| Assignment {
                        value: ast::Expr::Excluded(column.clone()),
                        column,
                        path: Vec::new(),
                    })
                    .collect(),
            ),
        };
        self.execute(Statement::Insert(self.insert_statement(rows, Some(conflict))?))
            .await
    }

    /// Updates the rows matching `attributes` with `values`, or inserts a row of both when none
    /// matches. Two queries: run it in a transaction to make it atomic.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails.
    pub async fn update_or_insert(&self, attributes: Values<DB>, values: Values<DB>) -> Result<()> {
        let mut matching = self.clone();
        for (column, path, value) in &attributes.entries {
            if !path.is_empty() {
                return Err(Error::InvalidQuery(
                    "`update_or_insert` attributes are columns, without JSON paths",
                ));
            }
            matching = matching.filter(super::Condition(Condition::Compare(
                ast::Expr::Column(ColumnRef::new(None, column.clone())),
                ast::Compare::Eq,
                value.clone(),
            )));
        }

        if matching.exists().await? {
            if !values.is_empty() {
                matching.update(values).await?;
            }
            return Ok(());
        }

        let mut row = attributes;
        row.entries.extend(values.entries);
        self.insert(row).await.map(drop)
    }

    /// Updates the matching rows, returning how many matched.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, or the update fails.
    pub async fn update(&self, values: Values<DB>) -> Result<u64> {
        let table = self.write_table("an update needs a query on one table, with filters only")?;
        self.execute(Statement::Update(Update {
            table,
            index_hints: self.select.index_hints.clone(),
            set: values.assignments(),
            filter: self.select.filter.clone(),
            returning: Vec::new(),
        }))
        .await
    }

    /// Adds `amount` to `column` in the matching rows, returning how many matched.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, or the update fails.
    pub async fn increment(&self, column: &str, amount: impl IntoExpr<DB>) -> Result<u64> {
        self.update(Values::new().set(column, col::<DB>(column) + amount)).await
    }

    /// Subtracts `amount` from `column` in the matching rows, returning how many matched.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, or the update fails.
    pub async fn decrement(&self, column: &str, amount: impl IntoExpr<DB>) -> Result<u64> {
        self.update(Values::new().set(column, col::<DB>(column) - amount)).await
    }

    /// Deletes the matching rows, returning how many were deleted. On a soft-deleting model's
    /// query it sets their `deleted_at` instead; `force_delete` removes them.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, or the delete fails.
    pub async fn delete(&self) -> Result<u64> {
        if let Some(values) = &self.soft_delete {
            return self.update(values()).await;
        }
        let table = self.write_table("a delete needs a query on one table, with filters only")?;
        self.execute(Statement::Delete(Delete {
            table,
            filter: self.select.filter.clone(),
            returning: Vec::new(),
        }))
        .await
    }

    /// Deletes every row of the table: `TRUNCATE` on Postgres and MySQL, which also resets
    /// auto-increment counters, and `DELETE` on SQLite. Ignores the query's filters.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, or the statement fails.
    pub async fn truncate(&self) -> Result<()> {
        let table = self.write_table("a truncate needs a query on one table")?;
        self.execute(Statement::Truncate(table)).await.map(drop)
    }
}

/// Runs `statement` on `on` and returns its rows: on a read replica if it's a read and `writer`
/// isn't set.
pub(crate) async fn fetch_all<DB: Backend>(
    on: &On<DB>,
    statement: &Statement<Value<DB>>,
    writer: bool,
) -> Result<Vec<DB::Row>> {
    let fetch = async |conn: &mut DB::Connection| {
        let compiled = compile_for::<DB>(conn, statement)?;
        Ok(DB::fetch_all(conn, compiled).await?)
    };
    if !writer && statement.is_read() {
        on.read(fetch).await
    } else {
        on.run(fetch).await
    }
}

/// Runs `statement` on `on` and returns its first row: on a read replica if it's a read and
/// `writer` isn't set.
pub(crate) async fn fetch_optional<DB: Backend>(
    on: &On<DB>,
    statement: &Statement<Value<DB>>,
    writer: bool,
) -> Result<Option<DB::Row>> {
    let fetch = async |conn: &mut DB::Connection| {
        let compiled = compile_for::<DB>(conn, statement)?;
        Ok(DB::fetch_optional(conn, compiled).await?)
    };
    if !writer && statement.is_read() {
        on.read(fetch).await
    } else {
        on.run(fetch).await
    }
}

/// Runs `statement` on `on` and returns the rows it affected.
pub(crate) async fn execute<DB: Backend>(on: &On<DB>, statement: &Statement<Value<DB>>) -> Result<u64> {
    on.run(async |conn| {
        let compiled = compile_for::<DB>(conn, statement)?;
        Ok(DB::execute(conn, compiled).await?.rows_affected())
    })
    .await
}

/// Streams the rows of `statement` as `T`, holding one connection of `on` while the stream is
/// open. Inside a transaction, its connection is busy meanwhile: other queries on it fail.
pub(crate) fn stream<DB: Backend, T>(
    on: On<DB>,
    statement: Statement<Value<DB>>,
    writer: bool,
) -> TryAsyncStream<'static, T, Error>
where
    T: for<'r> FromRow<'r, DB::Row> + 'static,
{
    TryAsyncStream::new(move |yielder: Yielder<T>| async move {
        match on.resolve(!writer && statement.is_read())? {
            Resolved::Shared(shared, depth) => {
                let (mut conn, _streaming) = shared.lock_for_stream().await?;
                if depth.is_some_and(|depth| !shared.is_open(depth)) {
                    return Err(Error::TransactionFinished);
                }
                let conn = DB::connection(&mut conn).ok_or_else(|| Error::WrongBackend {
                    connection: shared.name().to_owned(),
                    expected: <DB as samavaya_db::Database>::NAME,
                })?;
                let name = Some(shared.shared_name());
                listener::on_connection(name, pin!(stream_rows::<DB, T>(conn, &statement, &yielder))).await
            }
            Resolved::Pool(pool, name) => {
                let mut conn = super::target::acquire::<DB>(&pool).await?;
                listener::on_connection(name, pin!(stream_rows::<DB, T>(&mut conn, &statement, &yielder))).await
            }
        }
    })
}

/// Runs `statement` on `conn` and yields its rows as `T`.
async fn stream_rows<DB: Backend, T>(
    conn: &mut DB::Connection,
    statement: &Statement<Value<DB>>,
    yielder: &Yielder<T>,
) -> Result<()>
where
    T: for<'r> FromRow<'r, DB::Row>,
{
    let compiled = compile_for::<DB>(conn, statement)?;
    let mut rows = DB::fetch(conn, compiled);
    while let Some(row) = rows.next().await.transpose()? {
        yielder.r#yield(T::from_row(&row)?).await;
    }
    Ok(())
}
