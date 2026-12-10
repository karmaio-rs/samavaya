// Ported from SQLx: sqlx-sqlite/src/lib.rs

//! The SQLite driver.
//!
//! SQLite is a C library with a blocking API, so each connection runs on a dedicated worker
//! thread and talks to it over channels. Queries never block a karmaio core: the worker steps
//! statements and sends rows back as they are produced.
//!
//! ```rust,ignore
//! use samavaya_db::sqlite::SqlitePoolOptions;
//!
//! let pool = SqlitePoolOptions::new()
//!     .max_connections(4)
//!     .connect_lazy("sqlite://app.db?mode=rwc")?;
//! let total: i64 = samavaya_db::query_scalar("SELECT COUNT(*) FROM users")
//!     .fetch_one(&pool)
//!     .await?;
//! ```
//!
//! # Pooling
//!
//! A SQLite pool is shared by every core rather than split per core: each connection costs an
//! OS thread and its own page cache. Idle connections wait in one process-wide list, and any
//! core can take them.
//!
//! # Defaults
//!
//! Connections use WAL journaling, a busy timeout of 5 seconds and foreign key enforcement.
//! Transactions begin with `BEGIN IMMEDIATE`, which takes the write lock up front, so a
//! transaction that reads and then writes waits on the busy timeout instead of failing with
//! `SQLITE_BUSY`. See [`SqliteConnectOptions::transaction_mode`].
//!
//! # Linking
//!
//! The `sqlite` feature builds SQLite from the source bundled with `libsqlite3-sys` and links it
//! statically, which needs a C compiler. The `sqlite-unbundled` feature links the system's
//! SQLite instead, which then must be installed; version 3.20.0 or newer is recommended.
//!
//! `libsqlite3-sys` is required as a version range, so it can be shared with other crates that
//! link SQLite, such as `rusqlite`. Only one version may appear in a dependency tree.
//!
//! # Optional features
//!
//! - `sqlite-deserialize`: `SqliteConnection::serialize` and `SqliteConnection::deserialize`.
//! - `sqlite-load-extension`: `SqliteConnectOptions::extension`.
//! - `sqlite-preupdate-hook`: `LockedSqliteHandle::set_preupdate_hook`.
//! - `sqlite-regexp`: a `REGEXP` function, through `SqliteConnectOptions::with_regexp`.
//! - `sqlite-unlock-notify`: waits for shared-cache locks instead of failing with
//!   `SQLITE_LOCKED`.

// SQLite is a C library, so every call into it is FFI. Each `unsafe` block states the invariants
// it relies on.
#![allow(unsafe_code)]
#![deny(clippy::undocumented_unsafe_blocks)]
// Ported code keeps upstream's style so upstream fixes stay diffable; these lints only ask for
// restyling it.
#![allow(clippy::collapsible_if, reason = "kept as in upstream SQLx")]

use crate::executor::Executor;

pub(crate) mod arguments;
mod column;
mod connection;
mod database;
mod error;
mod options;
mod query_result;
#[cfg(feature = "sqlite-regexp")]
mod regexp;
mod row;
mod statement;
mod transaction;
mod type_info;
pub mod types;
mod value;

pub(crate) use std::collections::HashMap;

pub use arguments::{SqliteArgumentValue, SqliteArguments, SqliteArgumentsBuffer};
pub use column::SqliteColumn;
#[cfg(feature = "sqlite-preupdate-hook")]
#[cfg_attr(docsrs, doc(cfg(feature = "sqlite-preupdate-hook")))]
pub use connection::PreupdateHookResult;
#[cfg(feature = "sqlite-deserialize")]
#[cfg_attr(docsrs, doc(cfg(feature = "sqlite-deserialize")))]
pub use connection::deserialize::SqliteOwnedBuf;
pub use connection::{LockedSqliteHandle, SqliteConnection, SqliteOperation, UpdateHookResult};
pub use database::Sqlite;
pub use error::SqliteError;
pub use options::{
    SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqliteLockingMode, SqliteSynchronous,
    SqliteTransactionMode,
};
pub use query_result::SqliteQueryResult;
pub use row::SqliteRow;
pub use statement::SqliteStatement;
pub use transaction::SqliteTransactionManager;
pub use type_info::SqliteTypeInfo;
pub use value::{SqliteValue, SqliteValueRef};

/// An alias for [`Pool`][crate::pool::Pool], specialized for SQLite.
pub type SqlitePool = crate::pool::Pool<Sqlite>;

/// An alias for [`PoolOptions`][crate::pool::PoolOptions], specialized for SQLite.
pub type SqlitePoolOptions = crate::pool::PoolOptions<Sqlite>;

/// An alias for [`Executor<'_, Database = Sqlite>`][Executor].
pub trait SqliteExecutor<'c>: Executor<'c, Database = Sqlite> {}
impl<'c, T: Executor<'c, Database = Sqlite>> SqliteExecutor<'c> for T {}

/// An alias for [`Transaction`][crate::transaction::Transaction], specialized for SQLite.
pub type SqliteTransaction<'c> = crate::transaction::Transaction<'c, Sqlite>;
