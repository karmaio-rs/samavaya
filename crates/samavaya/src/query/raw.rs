//! Raw SQL with captured values: what `query!` and `raw!` build.

use std::fmt;
use std::sync::Arc;

use karmaio::stream::Stream;
use samavaya_db::any::Any;
use samavaya_db::{Decode, FromRow, Type};

use super::execute;
use super::expr::{Expr, IntoExpr};
use super::target::{On, Target};
use crate::backend::{Backend, Dialect};
use crate::error::{Error, Result};
use crate::sql::ast::{self, Name, RawPart, Statement};
use crate::sql::{Value, compile};

/// A raw SQL statement with bound values, from [`query!`](crate::db::query!).
///
/// It runs like a [`db::table`](crate::db::table) query: on the default connection, joining a
/// transaction the scope has open on it, unless [`connection`](Self::connection) or
/// [`on`](Self::on) says otherwise. Its placeholders are written for the connection's backend
/// when it runs.
pub struct RawQuery<DB: Backend = Any> {
    raw: ast::Raw<Value<DB>>,
    on: On<DB>,
    /// Whether a read uses the connection's writer rather than a replica.
    writer: bool,
}

impl<DB: Backend> RawQuery<DB> {
    fn statement(&self) -> Statement<Value<DB>> {
        Statement::Raw(self.raw.clone())
    }

    /// Reads from the connection's writer rather than a read replica. Only a query that starts
    /// with `SELECT` and doesn't lock rows reads from a replica; the rest always use the writer.
    pub fn use_write_connection(mut self) -> Self {
        self.writer = true;
        self
    }

    /// Runs the query on the connection registered as `name`.
    pub fn connection(mut self, name: &str) -> Self {
        self.on = On::Named(Arc::from(name));
        self
    }

    /// Runs the query on a [`Connection`](crate::db::Connection), a
    /// [`Transaction`](crate::db::Transaction) or a pool.
    pub fn on(mut self, target: impl Into<Target<DB>>) -> Self {
        self.on = target.into().0;
        self
    }

    /// The SQL for `dialect`, with placeholders for the captured values.
    ///
    /// # Errors
    ///
    /// Returns an error if a spread list is empty.
    pub fn to_sql(&self, dialect: Dialect) -> Result<String> {
        let mut arguments = DB::arguments_for(dialect);
        Ok(compile(&self.statement(), dialect, &mut arguments)?)
    }

    /// Returns every row as the backend's row type.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn rows(&self) -> Result<Vec<DB::Row>> {
        execute::fetch_all(&self.on, &self.statement(), self.writer).await
    }

    /// Returns every row, decoded as `T`: a tuple or a struct that derives
    /// [`FromRow`](crate::FromRow).
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a row doesn't decode.
    pub async fn get<T>(&self) -> Result<Vec<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        let rows = self.rows().await?;
        rows.iter().map(|row| T::from_row(row).map_err(Error::from)).collect()
    }

    /// Returns the first row, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the row doesn't decode.
    pub async fn first<T>(&self) -> Result<Option<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        match execute::fetch_optional(&self.on, &self.statement(), self.writer).await? {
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
    pub async fn sole<T>(&self) -> Result<T>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        let rows = self.rows().await?;
        match rows.as_slice() {
            [row] => Ok(T::from_row(row)?),
            [] => Err(samavaya_db::Error::RowNotFound.into()),
            _ => Err(Error::MultipleRows),
        }
    }

    /// Returns the first column of the first row: `query!("SELECT COUNT(*) FROM users").value::<i64>()`.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the value doesn't decode.
    pub async fn value<T>(&self) -> Result<Option<T>>
    where
        T: for<'r> Decode<'r, DB> + Type<DB>,
    {
        match execute::fetch_optional(&self.on, &self.statement(), self.writer).await? {
            Some(row) => Ok(Some(DB::first(&row)?)),
            None => Ok(None),
        }
    }

    /// Returns the first column of every row.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a value doesn't decode.
    pub async fn pluck<T>(&self) -> Result<Vec<T>>
    where
        T: for<'r> Decode<'r, DB> + Type<DB>,
    {
        let rows = self.rows().await?;
        rows.iter().map(|row| DB::first(row).map_err(Error::from)).collect()
    }

    /// Streams the rows, decoded as `T`, holding one connection until the stream ends or is
    /// dropped.
    pub fn cursor<T>(&self) -> impl Stream<Item = Result<T>> + use<DB, T>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        execute::stream(self.on.clone(), self.statement(), self.writer)
    }

    /// Runs a statement, returning the rows it affected.
    ///
    /// # Errors
    ///
    /// Returns an error if the statement fails.
    pub async fn execute(&self) -> Result<u64> {
        execute::execute(&self.on, &self.statement()).await
    }

    /// Runs the SQL without preparing it, so it may hold several statements separated by `;`,
    /// such as a migration. It can't bind values.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] if the SQL captures values, or an error if it fails.
    pub async fn unprepared(&self) -> Result<()> {
        let mut sql = String::new();
        for part in &self.raw.parts {
            match part {
                RawPart::Sql(text) => sql.push_str(text),
                RawPart::Value(_) | RawPart::List(_) | RawPart::Expr(_) => {
                    return Err(Error::InvalidQuery("unprepared SQL can't bind captured values"));
                }
            }
        }
        self.on
            .run(async |conn| Ok(DB::execute_unprepared(conn, sql).await?))
            .await
    }
}

impl RawQuery<Any> {
    /// Narrows the query to the backend `DB`, so it can capture that backend's types.
    pub fn narrow<DB: Backend>(self) -> RawQuery<DB> {
        RawQuery {
            raw: self.raw.map(&mut DB::narrow),
            on: self.on.narrow(),
            writer: self.writer,
        }
    }
}

impl<DB: Backend> Clone for RawQuery<DB> {
    fn clone(&self) -> Self {
        Self {
            raw: self.raw.clone(),
            on: self.on.clone(),
            writer: self.writer,
        }
    }
}

impl<DB: Backend> fmt::Debug for RawQuery<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawQuery")
            .field("raw", &self.raw)
            .field("on", &self.on)
            .finish()
    }
}

/// Builds raw SQL for the macros. Not public API.
#[doc(hidden)]
pub struct RawBuilder<DB: Backend> {
    parts: Vec<RawPart<Value<DB>>>,
}

#[doc(hidden)]
impl<DB: Backend> RawBuilder<DB> {
    #[allow(clippy::new_without_default, reason = "only the macros use it")]
    pub fn new() -> Self {
        Self { parts: Vec::new() }
    }

    fn push_expr(&mut self, expr: Expr<DB>) {
        match expr.0 {
            ast::Expr::Value(value) => self.parts.push(RawPart::Value(value)),
            ast::Expr::Raw(raw) => self.parts.extend(raw.parts),
            // `None`, and any other expression, compile through a raw fragment of their own.
            other => self.parts.push(RawPart::Expr(Box::new(other))),
        }
    }

    pub fn sql(&mut self, text: &'static str) {
        self.parts.push(RawPart::Sql(Name::Borrowed(text)));
    }

    pub fn value(&mut self, value: impl IntoExpr<DB>) {
        self.push_expr(value.into_expr());
    }

    pub fn list<T: IntoExpr<DB>>(&mut self, items: impl IntoIterator<Item = T>) {
        let exprs: Vec<ast::Expr<Value<DB>>> = items.into_iter().map(|item| item.into_expr().0).collect();
        if exprs.iter().all(|e| matches!(e, ast::Expr::Value(_))) {
            let values = exprs
                .into_iter()
                .filter_map(|e| match e {
                    ast::Expr::Value(value) => Some(value),
                    _ => None,
                })
                .collect();
            self.parts.push(RawPart::List(values));
            return;
        }

        // Items that aren't plain values, such as `None`s, are written one by one.
        for (i, expr) in exprs.into_iter().enumerate() {
            if i > 0 {
                self.sql(", ");
            }
            self.push_expr(Expr(expr));
        }
    }

    /// A spread of no rows: an error when the query compiles.
    pub fn empty_list(&mut self) {
        self.parts.push(RawPart::List(Vec::new()));
    }

    pub fn into_query(self) -> RawQuery<DB> {
        RawQuery {
            raw: ast::Raw { parts: self.parts },
            on: On::Default,
            writer: false,
        }
    }

    pub fn into_expr(self) -> Expr<DB> {
        Expr(ast::Expr::Raw(ast::Raw { parts: self.parts }))
    }
}
