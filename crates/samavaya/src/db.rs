//! Connections and transactions.
//!
//! Connections are registered by name in one process-wide registry, and one of them is the
//! default:
//!
//! ```rust,no_run
//! # async fn example() -> samavaya::Result<()> {
//! use samavaya::db;
//! use samavaya::driver::any::AnyPool;
//!
//! db::register("main", AnyPool::connect_lazy("postgres://localhost/app")?);
//! db::register("reporting", AnyPool::connect_lazy("mysql://localhost/reports")?);
//! # Ok(())
//! # }
//! ```
//!
//! Queries run on the default connection unless they name another, and inside
//! [`db::transaction`](transaction) they join the transaction open on their connection:
//!
//! ```rust,no_run
//! # async fn example() -> samavaya::Result<()> {
//! use samavaya::db;
//! use samavaya::driver::{Executor, query};
//!
//! db::transaction(async |tx| {
//!     query("UPDATE accounts SET balance = balance - 10 WHERE id = 1").execute(&mut *tx).await?;
//!
//!     // Ambient: joins the transaction, since it runs on the same connection.
//!     let main = db::default_connection()?;
//!     query("UPDATE accounts SET balance = balance + 10 WHERE id = 2").execute(&main).await?;
//!     Ok(())
//! })
//! .await
//! # }
//! ```
//!
//! # Seeders
//!
//! With the `seeders` feature, `#[seeder]` marks an async function that fills the database, and
//! `Seeders` finds a crate's seeders and runs one by name in a transaction.
//! A seeder can call others; each runs at most once in a run. The framework's `db:seed`
//! command runs them; seeders work outside a run too, as plain functions.
//!
//! # Read replicas
//!
//! A connection registered with [`Pools`] sends its reads to read replicas in turn, and its
//! writes, locking reads and transactions to the writer. Wrap each request, job or command in
//! [`db::sticky`](sticky) so that once it writes to a connection, its later reads there use the
//! writer and see the write; [`db::read_from_writer`](read_from_writer) sends every read in a
//! scope to the writer, and [`Builder::use_write_connection`] one query.
//!
//! # Lost connections
//!
//! When the server closes a connection or fails over ([`Error::is_lost_connection`]), a read
//! outside a transaction runs once more on another connection. A write doesn't, since it may
//! have run before the connection broke; neither does a stream, nor a query inside a
//! transaction, whose transaction is gone with the connection. Acquiring a connection, and
//! beginning a transaction, are tried once more too, as nothing has run yet. Make a write that
//! must not apply twice safe to retry yourself, for example with a unique key.
//!
//! [`Error::is_lost_connection`]: crate::Error::is_lost_connection
//!
//! # Scopes and tasks
//!
//! A transaction's closure (or [`Transaction::scope`]) and [`using_connection`] set a scope for
//! the future they run. The scope is set for each poll of that future, so a task spawned inside
//! it does not inherit it: capture it with [`Scope::current`] and run the task in it, or pass the
//! transaction to the task explicitly.

mod connection;
pub(crate) mod listener;
mod observer;
pub(crate) mod registry;
pub(crate) mod scope;
#[cfg(feature = "seeders")]
mod seeders;
pub(crate) mod stream;
pub(crate) mod transaction;

pub use connection::Connection;
pub use listener::{Binding, QueryInfo, listen};
pub use observer::{TransactionObserver, TransactionOutcome};
pub use registry::{Pools, register, set_default, unregister};
pub use scope::Scope;
pub use transaction::Transaction;

#[cfg(feature = "seeders")]
#[cfg_attr(docsrs, doc(cfg(feature = "seeders")))]
pub use samavaya_macros::seeder;
#[cfg(feature = "seeders")]
#[cfg_attr(docsrs, doc(cfg(feature = "seeders")))]
pub use seeders::{SeedError, SeedRun, Seeded, SeederResult, Seeders};

#[doc(inline)]
pub use crate::__samavaya_values as values;
pub use crate::query::{
    Builder, Condition, Expr, IntoColumn, IntoCondition, IntoExpr, IntoList, IntoOrder, IntoRows, IntoSelection,
    IntoSelections, IntoSource, Order, RawQuery, Selection, Source, Target, Values, all, any, coalesce, col, exists,
    not_exists, now, raw, sub, table, union, union_all, val,
};
pub use crate::query::{
    Column, ColumnOf, DateLike, DateTimeLike, Embed, InOrderOfColumn, JsonColumn, Newtype, Numeric, Operand,
    OperandList, Record, SumOf, Table, TextColumn, TimeLike, Typed,
};
pub use crate::query::{MySqlSearch, PostgresSearch, Search, search};
#[doc(inline)]
pub use crate::{FromRow, query, raw};
/// The JSON wrapper type, and the derive that makes a struct a JSON field.
#[cfg(feature = "json")]
#[cfg_attr(docsrs, doc(cfg(feature = "json")))]
#[doc(inline)]
pub use samavaya_db::types::Json;
/// The text wrapper type, for a column of a type that isn't supported itself but prints and
/// parses, such as an `IpAddr`, a URL or a version. It dereferences to the value:
///
/// ```
/// use std::net::IpAddr;
///
/// use samavaya::db::{self, Builder};
/// use samavaya::model::model;
///
/// #[model]
/// pub struct Host {
///     pub id: i64,
///     pub ip: db::Text<IpAddr>,
///     pub fallback: Option<db::Text<IpAddr>>,
/// }
///
/// fn at(ip: IpAddr) -> Builder<Host> {
///     Host::query().filter(Host::ip.eq(db::Text(ip)))
/// }
/// ```
///
/// Wrap it in a [`Newtype`](trait@Newtype) to give the value a name of its own, so it can't be
/// mixed up with another of its type:
///
/// ```
/// # use std::net::IpAddr;
/// # use samavaya::db;
/// #[derive(Clone, Debug, PartialEq, db::Newtype)]
/// pub struct HostIp(db::Text<IpAddr>);
///
/// impl From<IpAddr> for HostIp {
///     fn from(ip: IpAddr) -> Self {
///         Self(db::Text(ip))
///     }
/// }
/// ```
///
/// The column must be a text one (`text`, `string`), and compares as text. Use a type with
/// support of its own, such as `Uuid`, without the wrapper, so its column keeps its native type.
#[doc(inline)]
pub use samavaya_db::types::Text;
#[doc(inline)]
pub use samavaya_macros::Embed;
#[cfg(feature = "json")]
#[cfg_attr(docsrs, doc(cfg(feature = "json")))]
#[doc(inline)]
pub use samavaya_macros::Json;
#[doc(inline)]
pub use samavaya_macros::Newtype;
#[doc(inline)]
pub use samavaya_macros::Table;

/// What the macros expand to. Not public API.
#[doc(hidden)]
pub mod __private {
    #[cfg(feature = "seeders")]
    pub use super::seeders::{__Info, __Seeder, __seed, __submit};
    pub use crate::query::{JoinStamps, JoinWrite, Prefixed, RawBuilder, Reader, TargetRef, TypedField};

    /// A value bound to a query, as `IntoExpr`'s hidden key-array method returns it.
    pub type BoundValue<DB> = crate::sql::Value<DB>;
}

use crate::error::Result;

/// Returns a handle to the connection registered as `name`.
///
/// # Errors
///
/// Returns [`Error::UnknownConnection`](crate::Error::UnknownConnection) if no connection named
/// `name` is registered.
pub fn connection(name: &str) -> Result<Connection> {
    registry::lookup(name).map(Connection::new)
}

/// Returns a handle to the default connection: the one set by the enclosing
/// [`using_connection`], or else the registry's default.
///
/// # Errors
///
/// Returns [`Error::NoDefaultConnection`](crate::Error::NoDefaultConnection) if no default is
/// registered, or [`Error::UnknownConnection`](crate::Error::UnknownConnection) if
/// [`using_connection`] named a connection that isn't registered.
pub fn default_connection() -> Result<Connection> {
    default_entry().map(Connection::new)
}

/// The default connection's registry entry.
pub(crate) fn default_entry() -> Result<std::rc::Rc<registry::Entry>> {
    match scope::default_name() {
        Some(name) => registry::lookup(&name),
        None => registry::default_entry(),
    }
}

/// Runs `future` so that once it writes to a connection with read replicas, its later reads on
/// that connection use the writer, and see its writes: wrap a request, job or command in it.
///
/// A write is any statement that isn't a read, a transaction, or a query through the driver's
/// [`Executor`](samavaya_db::Executor). A connection registered with
/// [`Pools::sticky(false)`](Pools::sticky) keeps reading from its replicas. Like
/// [`using_connection`], the scope is set for each poll of `future`, so a task spawned inside it
/// starts outside it.
pub fn sticky<F: Future>(future: F) -> impl Future<Output = F::Output> {
    scope::run(Some(scope::push(scope::Kind::Sticky(Default::default()))), future)
}

/// Runs `future` with every read on the writer, as when a recent write elsewhere must be seen
/// before the replicas catch up.
pub fn read_from_writer<F: Future>(future: F) -> impl Future<Output = F::Output> {
    scope::run(Some(scope::push(scope::Kind::Writer)), future)
}

/// Runs `f` in a transaction on the default connection, which commits when `f` returns `Ok` and
/// rolls back otherwise.
///
/// Ambient queries on the default connection inside `f` join the transaction, and a nested
/// `db::transaction` runs in a savepoint. See [`Connection::transaction`].
///
/// # Errors
///
/// Returns `f`'s error after rolling back. Also returns an error if there is no default
/// connection, the transaction can't begin or commit, and
/// [`Error::AfterCommit`](crate::Error::AfterCommit) if it committed but after-commit work failed.
pub async fn transaction<T>(f: impl AsyncFnOnce(&mut Transaction<'_>) -> Result<T>) -> Result<T> {
    default_connection()?.transaction(f).await
}

/// Runs `f` in a transaction on the default connection, and runs it again from the start when
/// the database cancels the transaction for a deadlock, a serialization failure or a lock it
/// couldn't get. `attempts` counts the first one.
///
/// See [`Connection::transaction_with_attempts`].
///
/// ```
/// # use samavaya::db::{self, col};
/// # async fn example() -> samavaya::Result<()> {
/// db::transaction_with_attempts(3, async |_| {
///     db::table("accounts").filter(col("id").eq(1)).decrement("balance", 10).await?;
///     db::table("accounts").filter(col("id").eq(2)).increment("balance", 10).await?;
///     Ok(())
/// })
/// .await?;
/// # Ok(()) }
/// ```
///
/// # Errors
///
/// Returns an error if there is no default connection or `attempts` is 0, and otherwise the
/// last attempt's error, or the first one that isn't retryable.
pub async fn transaction_with_attempts<T>(
    attempts: u32,
    f: impl AsyncFnMut(&mut Transaction<'_>) -> Result<T>,
) -> Result<T> {
    default_connection()?.transaction_with_attempts(attempts, f).await
}

/// Begins a transaction on the default connection, to commit or roll back by hand.
///
/// See [`Connection::begin`].
///
/// # Errors
///
/// Returns an error if there is no default connection, or the transaction can't begin.
pub async fn begin() -> Result<Transaction<'static>> {
    default_connection()?.begin().await
}

/// Runs `future` with the connection `name` as its default connection.
///
/// The name is looked up when a query needs it, so an unknown name fails the queries rather
/// than this call.
pub fn using_connection<F: Future>(name: &str, future: F) -> impl Future<Output = F::Output> {
    let name = name.into();

    async move {
        let frame = scope::push(scope::Kind::Default(name));
        scope::run(Some(frame), future).await
    }
}

/// Observes how the current transaction ends: the innermost one whose closure or
/// [`scope`](Transaction::scope) is running, on any connection. Returns `None` outside a
/// transaction.
///
/// Inside a savepoint, the observer follows the savepoint: see [`TransactionObserver`].
///
/// ```
/// # use samavaya::db::{self, TransactionOutcome};
/// # async fn example() -> samavaya::Result<()> {
/// db::transaction(async |_| {
///     let observer = db::observe_transaction().expect("in a transaction");
///     karmaio::runtime::spawn_local(async move {
///         if observer.wait().await == TransactionOutcome::Committed {
///             // Notify others of the change.
///         }
///     });
///     Ok(())
/// })
/// .await
/// # }
/// ```
pub fn observe_transaction() -> Option<TransactionObserver> {
    scope::innermost_transaction().map(|(shared, depth)| shared.observe(depth))
}

/// Runs `work` once the current transaction commits, or now if no transaction is open.
///
/// The current transaction is the innermost one whose closure or [`scope`](Transaction::scope)
/// is running, on any connection. Inside a savepoint, the work waits for the outermost
/// transaction to commit, and a rollback of the savepoint or the transaction discards it. The
/// work runs in the scope that registered it, without its transactions
/// ([`Scope::without_transactions`]): on the same default connection, with the same sticky reads
/// and muted events, and outside any transaction.
///
/// The work lives in memory: it is lost if the process exits before the commit.
///
/// # Errors
///
/// Returns `work`'s error when it runs now. Errors from deferred work are returned by the commit,
/// as [`Error::AfterCommit`](crate::Error::AfterCommit).
pub async fn after_commit(work: impl Future<Output = Result<()>> + 'static) -> Result<()> {
    match scope::innermost_transaction() {
        Some((shared, depth)) => {
            shared.defer(depth, work);
            Ok(())
        }
        None => work.await,
    }
}
