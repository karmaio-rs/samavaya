//! The schema builder: creating, altering, renaming and dropping tables, and reading their
//! definitions.
//!
//! ```rust,no_run
//! # async fn example() -> samavaya::Result<()> {
//! use samavaya::schema;
//!
//! schema::create("flights", |t| {
//!     t.id();
//!     t.string("name");
//!     t.string("airline").nullable();
//!     t.timestamps();
//! })
//! .await?;
//!
//! schema::table("flights", |t| {
//!     t.integer("seats").default(180);
//!     t.string("airline").length(100).change();
//!     t.rename_column("name", "code");
//! })
//! .await?;
//!
//! assert!(schema::has_column("flights", "seats").await?);
//! schema::drop_if_exists("flights").await?;
//! # Ok(())
//! # }
//! ```
//!
//! Each operation runs when awaited. Like [`db::table`](crate::db::table), it runs on the
//! default connection and joins a transaction the scope has open on it;
//! [`Connection::schema`](crate::db::Connection::schema),
//! [`Transaction::schema`](crate::db::Transaction::schema) and [`on`] pick another target.
//! MySQL and MariaDB commit each schema statement at once, even inside a transaction.
//!
//! [`Operation::to_sql`] shows the statements an operation runs. A table name may be qualified
//! by its schema: `"audit.logs"`.

mod blueprint;
pub(crate) mod inspect;
mod sqlite;
#[cfg(test)]
mod tests;

use std::fmt;
use std::future::{Future, IntoFuture};
use std::pin::Pin;

use samavaya_db::any::Any;

pub use blueprint::{
    Blueprint, ColumnDefinition, ForeignKeyDefinition, IndexDefinition, IntoColumns, IntoDefault, IntoKeyName,
    Timestamps,
};
pub use inspect::{ColumnInfo, ForeignKeyInfo, IndexInfo};

pub use crate::sql::ast::ddl::{Algorithm, AlterLock, ForeignAction, Generated};

use crate::backend::Dialect;
use crate::backend::sealed::Sealed;
use crate::db::{Connection, Transaction};
use crate::error::{Error, Result};
use crate::query::{On, Target, parse_table};
use crate::sql::ast::ddl::SchemaStatement;
use crate::sql::ddl::{Step, compile_schema};

/// Where schema operations run: the default connection unless made with [`on`],
/// [`Connection::schema`] or [`Transaction::schema`].
#[derive(Clone)]
pub struct Schema {
    on: On<Any>,
}

impl fmt::Debug for Schema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Schema").field("on", &self.on).finish()
    }
}

impl Default for Schema {
    /// Runs on the default connection.
    fn default() -> Self {
        Self { on: On::Default }
    }
}

/// Schema operations that run on `target`: a [`Connection`], a [`Transaction`] or a pool.
pub fn on(target: impl Into<Target>) -> Schema {
    Schema { on: target.into().0 }
}

impl Connection {
    /// Schema operations that run on this connection.
    #[cfg_attr(docsrs, doc(cfg(feature = "schema")))]
    pub fn schema(&self) -> Schema {
        on(self)
    }
}

impl Transaction<'_> {
    /// Schema operations that run in this transaction.
    #[cfg_attr(docsrs, doc(cfg(feature = "schema")))]
    pub fn schema(&self) -> Schema {
        on(self)
    }
}

impl Schema {
    /// Runs on the connection `shared` holds, which may have no transaction open.
    #[cfg(feature = "migrate")]
    pub(crate) fn pinned(shared: std::rc::Rc<crate::db::transaction::Shared>) -> Self {
        Self {
            on: On::Transaction { shared, depth: 0 },
        }
    }

    /// Drops every table in the current schema (Postgres), database (MySQL) or main database
    /// (SQLite), ignoring foreign keys between them.
    ///
    /// # Errors
    ///
    /// Returns an error if a table can't be dropped.
    pub async fn drop_all_tables(&self) -> Result<()> {
        let tables = self.tables().await?;
        if tables.is_empty() {
            return Ok(());
        }
        let quoted = |dialect| {
            let names: Vec<_> = tables
                .iter()
                .map(|table| {
                    let mut sql = String::new();
                    crate::sql::push_ident(&mut sql, table, dialect);
                    sql
                })
                .collect();
            names
        };
        self.on
            .run_in(async |conn, in_transaction| {
                let dialect = Any::dialect(conn);
                let names = quoted(dialect);
                match dialect {
                    Dialect::Postgres => {
                        Any::execute_unprepared(conn, format!("DROP TABLE {} CASCADE", names.join(", "))).await?;
                    }
                    Dialect::MySql | Dialect::MariaDb => {
                        let checks =
                            inspect::query(conn, dialect, "SELECT @@foreign_key_checks AS checks", &[]).await?;
                        let checks = inspect::get_i64(&checks[0], "checks")?;
                        Any::execute_unprepared(conn, "SET foreign_key_checks = 0".into()).await?;
                        let dropped = Any::execute_unprepared(conn, format!("DROP TABLE {}", names.join(", "))).await;
                        Any::execute_unprepared(conn, format!("SET foreign_key_checks = {checks}")).await?;
                        dropped?;
                    }
                    Dialect::Sqlite => {
                        let keys =
                            inspect::query(conn, dialect, "SELECT foreign_keys FROM pragma_foreign_keys", &[]).await?;
                        let keys = inspect::get_i64(&keys[0], "foreign_keys")? != 0;
                        // Foreign keys can't be turned off inside a transaction, only deferred.
                        let toggle = keys && !in_transaction;
                        if toggle {
                            Any::execute_unprepared(conn, "PRAGMA foreign_keys = OFF".into()).await?;
                        } else if keys {
                            Any::execute_unprepared(conn, "PRAGMA defer_foreign_keys = ON".into()).await?;
                        }
                        let mut dropped = Ok(());
                        for name in names {
                            dropped = Any::execute_unprepared(conn, format!("DROP TABLE {name}")).await;
                            if dropped.is_err() {
                                break;
                            }
                        }
                        if toggle {
                            Any::execute_unprepared(conn, "PRAGMA foreign_keys = ON".into()).await?;
                        }
                        dropped?;
                    }
                }
                Ok(())
            })
            .await
    }

    fn operation(&self, statement: Result<SchemaStatement, &'static str>) -> Operation {
        Operation {
            on: self.on.clone(),
            statement,
        }
    }

    /// Creates the table `table` with the columns, keys and indexes `define` declares.
    pub fn create(&self, table: &str, define: impl FnOnce(&mut Blueprint)) -> Operation {
        let mut blueprint = Blueprint::new(parse_table(table));
        define(&mut blueprint);
        self.operation(blueprint.create())
    }

    /// Alters the table `table` with the changes `define` declares.
    pub fn table(&self, table: &str, define: impl FnOnce(&mut Blueprint)) -> Operation {
        let mut blueprint = Blueprint::new(parse_table(table));
        define(&mut blueprint);
        self.operation(blueprint.alter_table())
    }

    /// Renames the table `from` to `to`.
    pub fn rename(&self, from: &str, to: &str) -> Operation {
        self.operation(Ok(SchemaStatement::Rename {
            from: parse_table(from),
            to: to.to_owned().into(),
        }))
    }

    /// Drops the table `table`.
    pub fn drop(&self, table: &str) -> Operation {
        self.operation(Ok(SchemaStatement::Drop {
            table: parse_table(table),
            if_exists: false,
        }))
    }

    /// Drops the table `table` if it exists.
    pub fn drop_if_exists(&self, table: &str) -> Operation {
        self.operation(Ok(SchemaStatement::Drop {
            table: parse_table(table),
            if_exists: true,
        }))
    }
}

/// A schema operation, which runs when awaited.
#[must_use = "a schema operation does nothing until awaited"]
pub struct Operation {
    on: On<Any>,
    /// The statement, or why the blueprint is invalid.
    statement: Result<SchemaStatement, &'static str>,
}

impl fmt::Debug for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Operation")
            .field("on", &self.on)
            .field("statement", &self.statement)
            .finish()
    }
}

impl Operation {
    /// The SQL statements the operation runs on `dialect`, in order.
    ///
    /// # Errors
    ///
    /// Returns an error if the operation is invalid or `dialect` can't run it, and on SQLite if
    /// the operation rebuilds a table, whose statements depend on the table's current definition.
    pub fn to_sql(&self, dialect: Dialect) -> Result<Vec<String>> {
        let statement = self.statement.as_ref().map_err(|why| Error::InvalidQuery(why))?;
        compile_schema(statement, dialect, self.on.time_precision())?
            .into_iter()
            .map(|step| match step {
                Step::Sql(sql) => Ok(sql),
                Step::Rebuild(_) | Step::RenameIndex { .. } => Err(Error::Unsupported {
                    what: "showing the SQL of a change that recreates the table or index",
                    dialect,
                }),
            })
            .collect()
    }

    async fn run(self) -> Result<()> {
        let statement = self.statement.map_err(Error::InvalidQuery)?;
        let time_precision = self.on.time_precision();
        self.on
            .run_in(async |conn, in_transaction| {
                for step in compile_schema(&statement, Any::dialect(conn), time_precision)? {
                    match step {
                        Step::Sql(sql) => Any::execute_unprepared(conn, sql).await?,
                        Step::Rebuild(rebuild) => sqlite::rebuild(conn, &rebuild, in_transaction).await?,
                        Step::RenameIndex { table, from, to } => sqlite::rename_index(conn, &table, &from, &to).await?,
                    }
                }
                Ok(())
            })
            .await
    }
}

impl IntoFuture for Operation {
    type Output = Result<()>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<()>>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

// Ambient entry points.

/// Creates the table `table` on the default connection. See [`Blueprint`].
pub fn create(table: &str, define: impl FnOnce(&mut Blueprint)) -> Operation {
    Schema::default().create(table, define)
}

/// Alters the table `table` on the default connection. See [`Blueprint`].
pub fn table(table: &str, define: impl FnOnce(&mut Blueprint)) -> Operation {
    Schema::default().table(table, define)
}

/// Renames the table `from` to `to` on the default connection.
pub fn rename(from: &str, to: &str) -> Operation {
    Schema::default().rename(from, to)
}

/// Drops the table `table` on the default connection.
pub fn drop(table: &str) -> Operation {
    Schema::default().drop(table)
}

/// Drops the table `table` on the default connection, if it exists.
pub fn drop_if_exists(table: &str) -> Operation {
    Schema::default().drop_if_exists(table)
}

/// Drops every table on the default connection. See [`Schema::drop_all_tables`].
///
/// # Errors
///
/// Returns an error if a table can't be dropped.
pub async fn drop_all_tables() -> Result<()> {
    Schema::default().drop_all_tables().await
}

/// The names of the tables in the default connection's current schema (Postgres), database
/// (MySQL) or main database (SQLite).
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn tables() -> Result<Vec<String>> {
    Schema::default().tables().await
}

/// Whether the table `table` exists on the default connection.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn has_table(table: &str) -> Result<bool> {
    Schema::default().has_table(table).await
}

/// Whether the table `table` has the column `column`.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn has_column(table: &str, column: &str) -> Result<bool> {
    Schema::default().has_column(table, column).await
}

/// Whether the table `table` has every column of `columns`.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn has_columns(table: &str, columns: impl IntoColumns) -> Result<bool> {
    Schema::default().has_columns(table, columns).await
}

/// Whether the table `table` has the index `index`, given its name or its columns.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn has_index(table: &str, index: impl IntoKeyName) -> Result<bool> {
    Schema::default().has_index(table, index).await
}

/// The columns of the table `table`, in order; empty if there is no such table.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn columns(table: &str) -> Result<Vec<ColumnInfo>> {
    Schema::default().columns(table).await
}

/// The names of the columns of the table `table`, in order.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn column_names(table: &str) -> Result<Vec<String>> {
    Schema::default().column_names(table).await
}

/// The indexes of the table `table`, including its primary key.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn indexes(table: &str) -> Result<Vec<IndexInfo>> {
    Schema::default().indexes(table).await
}

/// The foreign keys of the table `table`.
///
/// # Errors
///
/// Returns an error if the query fails.
pub async fn foreign_keys(table: &str) -> Result<Vec<ForeignKeyInfo>> {
    Schema::default().foreign_keys(table).await
}
