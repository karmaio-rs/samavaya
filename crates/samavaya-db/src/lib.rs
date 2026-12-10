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

#[cfg(any(feature = "postgres", feature = "mysql"))]
mod io;
mod logger;
#[cfg(any(feature = "postgres", feature = "mysql"))]
mod net;
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
mod statement_cache;
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
mod ustr;

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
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
pub use either::Either;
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
