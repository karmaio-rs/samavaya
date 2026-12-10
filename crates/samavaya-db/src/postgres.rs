// Ported from SQLx: sqlx-postgres/src/lib.rs

//! The PostgreSQL driver.
//!
//! Connect with a URL or with [`PgConnectOptions`]:
//!
//! ```rust,ignore
//! use samavaya_db::{Connection, postgres::PgConnection};
//!
//! let mut conn = PgConnection::connect("postgres://postgres:postgres@localhost/app").await?;
//! let total: i64 = samavaya_db::query_scalar("SELECT count(*) FROM users")
//!     .fetch_one(&mut conn)
//!     .await?;
//! ```

// Ported code keeps upstream's style so upstream fixes stay diffable; these lints only ask for
// restyling it.
#![allow(
    clippy::chunks_exact_to_as_chunks,
    clippy::collapsible_if,
    clippy::extra_unused_lifetimes,
    clippy::needless_nonzero_get,
    clippy::useless_borrows_in_formatting,
    clippy::useless_format,
    reason = "kept as in upstream SQLx"
)]

use crate::executor::Executor;

mod advisory_lock;
pub(crate) mod arguments;
mod bind_iter;
mod column;
mod connection;
mod copy;
mod database;
mod error;
mod io;
mod listener;
mod message;
mod options;
mod query_result;
mod row;
mod statement;
mod transaction;
mod type_info;
pub mod types;
mod value;

pub(crate) use std::collections::HashMap;

// Upstream reaches the core `decode` and `encode` modules through the driver crate root.
use crate::{decode, encode};

pub use advisory_lock::{PgAdvisoryLock, PgAdvisoryLockGuard, PgAdvisoryLockKey};
pub use arguments::{PgArgumentBuffer, PgArguments};
pub use bind_iter::PgBindIterExt;
pub use column::PgColumn;
pub use connection::PgConnection;
pub use copy::{PG_COPY_MAX_DATA_LEN, PgCopyIn};
pub use database::Postgres;
pub use error::{PgDatabaseError, PgErrorPosition};
pub use listener::{PgListener, PgNotification};
pub use message::PgSeverity;
pub use options::{PgConnectOptions, PgSslMode};
pub use query_result::PgQueryResult;
pub use row::PgRow;
pub use statement::PgStatement;
pub use transaction::PgTransactionManager;
pub use type_info::{PgTypeInfo, PgTypeKind};
pub use types::PgHasArrayType;
pub use value::{PgValue, PgValueFormat, PgValueRef};

/// An alias for [`Pool`][crate::pool::Pool], specialized for Postgres.
pub type PgPool = crate::pool::Pool<Postgres>;

/// An alias for [`PoolOptions`][crate::pool::PoolOptions], specialized for Postgres.
pub type PgPoolOptions = crate::pool::PoolOptions<Postgres>;

/// An alias for [`Executor<'_, Database = Postgres>`][Executor].
pub trait PgExecutor<'c>: Executor<'c, Database = Postgres> {}
impl<'c, T: Executor<'c, Database = Postgres>> PgExecutor<'c> for T {}

/// An alias for [`Transaction`][crate::transaction::Transaction], specialized for Postgres.
pub type PgTransaction<'c> = crate::transaction::Transaction<'c, Postgres>;
