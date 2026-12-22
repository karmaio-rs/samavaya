//! The query builder behind `db::table`, and the expressions it is built from.
//!
//! Exported from [`samavaya::db`](crate::db).

mod builder;
mod computed;
mod execute;
mod expr;
mod hints;
mod newtype;
#[cfg(feature = "postgres")]
mod postgres;
mod raw;
mod replace;
mod returning;
mod search;
mod target;
mod typed;
mod values;

#[cfg(test)]
mod tests;

pub use builder::{Builder, union, union_all};
pub use computed::{DateLike, DateTimeLike, Numeric, TimeLike, Typed};
pub(crate) use computed::{Nullable, sum_cast};
pub(crate) use execute::{compile_for, execute};
#[cfg(feature = "schema")]
pub(crate) use expr::parse_table;
pub use expr::{
    Condition, Expr, IntoColumn, IntoCondition, IntoExpr, IntoList, IntoOrder, IntoSelection, IntoSelections,
    IntoSource, Order, Selection, Source, all, any, coalesce, col, exists, not_exists, now, raw, sub, val,
};
pub use newtype::Newtype;
pub use raw::{RawBuilder, RawQuery};
pub use search::{MySqlSearch, PostgresSearch, Search, search};
pub(crate) use target::On;
pub(crate) use target::acquire;
pub use target::{Target, TargetRef};
pub(crate) use typed::Boxed;
pub use typed::{
    Column, ColumnOf, Embed, InOrderOfColumn, JoinStamps, JoinWrite, JsonColumn, Operand, OperandList, Prefixed,
    Reader, Record, SumOf, Table, TextColumn, TypedField,
};
pub use values::{IntoRows, Values};

use samavaya_db::any::Any;

/// Starts a query on a table, `db::table("users")` or `db::table("users as u")`, or on a
/// subquery: `db::table(db::sub(query, "alias"))`.
///
/// It runs on the default connection, joining a transaction the scope has open on it, unless
/// [`connection`](Builder::connection) or [`on`](Builder::on) says otherwise.
///
/// ```rust,no_run
/// # async fn example() -> samavaya::Result<()> {
/// use samavaya::db::{self, col};
/// use samavaya::values;
///
/// let popular: Vec<(i64, String)> = db::table("users")
///     .select(["id", "name"])
///     .filter(col("votes").gt(100) & col("email").ends_with("@example.com"))
///     .order_by(col("votes").desc())
///     .limit(10)
///     .get()
///     .await?;
///
/// db::table("users")
///     .filter(col("id").eq(1))
///     .update(values! { votes: col("votes") + 1, "options->theme": "dark" })
///     .await?;
/// # Ok(())
/// # }
/// ```
pub fn table(source: impl IntoSource<Any>) -> Builder<(), Any> {
    Builder::from_source(source.into_source().0, target::On::Default)
}

impl crate::db::Connection {
    /// Starts a query on the table `source` that runs on this connection.
    pub fn table(&self, source: impl IntoSource<Any>) -> Builder<(), Any> {
        table(source).on(self)
    }
}

impl crate::db::Transaction<'_> {
    /// Starts a query on the table `source` that runs in this transaction.
    pub fn table(&self, source: impl IntoSource<Any>) -> Builder<(), Any> {
        table(source).on(self)
    }
}
