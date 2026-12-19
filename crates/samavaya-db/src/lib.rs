#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]

// Declared first so `err_protocol!` is in scope for every module below.
#[macro_use]
pub mod error;

pub mod acquire;
pub mod arguments;
pub mod column;
pub mod connection;
pub mod database;
pub mod decode;
pub mod encode;
pub mod executor;
pub mod from_row;
pub mod pool;
pub mod query;
pub mod query_as;
pub mod query_result;
pub mod query_scalar;
pub mod raw_sql;
pub mod row;
pub mod sql_str;
pub mod statement;
pub mod transaction;
pub mod type_info;
pub mod types;
pub mod value;

mod stream;

// These features only take effect with a backend that uses them: TLS with a network backend,
// `REGEXP` with SQLite. Without one, the dependency they enable is unused.
#[cfg(all(feature = "sqlite-regexp", not(feature = "_sqlite")))]
use regex as _;
#[cfg(all(feature = "tls", not(feature = "_net")))]
use rustls_platform_verifier as _;

#[cfg(feature = "_net")]
mod io;
mod logger;
#[cfg(feature = "_net")]
mod net;
#[cfg(feature = "_backend")]
mod statement_cache;
#[cfg(feature = "_backend")]
mod url;
#[cfg(feature = "_backend")]
mod ustr;

#[cfg(feature = "_backend")]
#[cfg_attr(
    docsrs,
    doc(cfg(any(
        feature = "postgres",
        feature = "mysql",
        feature = "sqlite",
        feature = "sqlite-unbundled"
    )))
)]
pub mod any;

#[cfg(feature = "postgres")]
#[cfg_attr(docsrs, doc(cfg(feature = "postgres")))]
pub mod postgres;

#[cfg(feature = "mysql")]
#[cfg_attr(docsrs, doc(cfg(feature = "mysql")))]
pub mod mysql;

#[cfg(feature = "_sqlite")]
#[cfg_attr(docsrs, doc(cfg(any(feature = "sqlite", feature = "sqlite-unbundled"))))]
pub mod sqlite;

pub use acquire::Acquire;
pub use arguments::{Arguments, IntoArguments};
pub use column::{Column, ColumnIndex, ColumnOrigin, TableColumn};
pub use connection::{ConnectOptions, Connection, LogSettings};
pub use database::Database;
pub use decode::Decode;
pub use encode::Encode;
pub use error::{Error, Result};
pub use executor::{Execute, Executor};
pub use from_row::FromRow;
pub use pool::{Pool, PoolConnection, PoolOptions};
pub use query::{query, query_with};
pub use query_as::{query_as, query_as_with};
pub use query_result::QueryResult;
pub use query_scalar::{query_scalar, query_scalar_with};
pub use raw_sql::raw_sql;
pub use row::Row;
pub use sql_str::{AssertSqlSafe, SqlSafeStr, SqlStr};
pub use statement::Statement;
pub use transaction::{Transaction, TransactionManager};
pub use type_info::TypeInfo;
pub use types::Type;
pub use value::{Value, ValueRef};

/// One of two values. A stream of results ([`Executor::fetch_many`]) yields `Left` with each
/// statement's [`Database::QueryResult`] and `Right` with each row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Either<L, R> {
    /// The first kind of value.
    Left(L),
    /// The second kind of value.
    Right(R),
}

impl<L, R> Either<L, R> {
    /// Returns true for a `Left` value.
    #[inline]
    pub fn is_left(&self) -> bool {
        matches!(self, Self::Left(_))
    }

    /// Returns true for a `Right` value.
    #[inline]
    pub fn is_right(&self) -> bool {
        matches!(self, Self::Right(_))
    }
}
