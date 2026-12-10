// Ported from SQLx: sqlx-mysql/src/lib.rs

//! The MySQL and MariaDB driver.
//!
//! ```rust,ignore
//! use samavaya_db::mysql::MySqlPoolOptions;
//!
//! let pool = MySqlPoolOptions::new()
//!     .max_connections(16)
//!     .connect_lazy("mysql://root:root@localhost/app")?;
//! let total: i64 = samavaya_db::query_scalar("SELECT COUNT(*) FROM users")
//!     .fetch_one(&pool)
//!     .await?;
//! ```

#![deny(clippy::cast_possible_truncation)]
#![deny(clippy::cast_possible_wrap)]
#![deny(clippy::cast_sign_loss)]
// Ported code keeps upstream's style so upstream fixes stay diffable; these lints only ask for
// restyling it.
#![allow(
    clippy::chunks_exact_to_as_chunks,
    clippy::collapsible_if,
    clippy::extra_unused_lifetimes,
    clippy::useless_format,
    reason = "kept as in upstream SQLx"
)]

use crate::executor::Executor;

pub(crate) mod arguments;
mod collation;
mod column;
mod connection;
mod database;
mod error;
mod io;
mod options;
mod protocol;
mod query_result;
mod row;
mod statement;
mod transaction;
mod type_info;
pub mod types;
mod value;

pub(crate) use std::collections::HashMap;

pub use arguments::MySqlArguments;
pub use column::MySqlColumn;
pub use connection::MySqlConnection;
pub use database::MySql;
pub use error::MySqlDatabaseError;
#[cfg(feature = "mysql-compression")]
#[cfg_attr(docsrs, doc(cfg(feature = "mysql-compression")))]
pub use options::MySqlCompression;
pub use options::{MySqlConnectOptions, MySqlSslMode};
pub use query_result::MySqlQueryResult;
pub use row::MySqlRow;
pub use statement::MySqlStatement;
pub use transaction::MySqlTransactionManager;
pub use type_info::MySqlTypeInfo;
pub use value::{MySqlValue, MySqlValueFormat, MySqlValueRef};

/// An alias for [`Pool`][crate::pool::Pool], specialized for MySQL.
pub type MySqlPool = crate::pool::Pool<MySql>;

/// An alias for [`PoolOptions`][crate::pool::PoolOptions], specialized for MySQL.
pub type MySqlPoolOptions = crate::pool::PoolOptions<MySql>;

/// An alias for [`Executor<'_, Database = MySql>`][Executor].
pub trait MySqlExecutor<'c>: Executor<'c, Database = MySql> {}
impl<'c, T: Executor<'c, Database = MySql>> MySqlExecutor<'c> for T {}

/// An alias for [`Transaction`][crate::transaction::Transaction], specialized for MySQL.
pub type MySqlTransaction<'c> = crate::transaction::Transaction<'c, MySql>;
