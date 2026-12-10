//! A backend chosen at run time: an enum over the enabled drivers ([decision 0008]).
//!
//! `Any` is not SQLx's `Any` driver. There is no intermediate value enum: a value implements
//! [`Encode<Any>`](crate::Encode), [`Type<Any>`](crate::Type) and [`Decode<Any>`](crate::Decode)
//! by calling the concrete driver's own implementation for the backend the connection uses, so
//! Postgres still receives the real parameter type.
//!
//! Connect with [`AnyConnection`] or pool with [`AnyPool`]; a `Pool<Any>` does not exist,
//! because SQLite is pooled process-wide and the network backends per core.
//!
//! [decision 0008]: https://github.com/karmaio-rs/samavaya/blob/main/docs/decisions/0008-backend-selection.md

/// Expands to a `match` over the enabled backends' variants of `$enum`, binding the inner value
/// to `$inner` and evaluating `$body` in each arm.
macro_rules! dispatch {
    ($value:expr, $enum:ident, $inner:ident => $body:expr) => {
        match $value {
            #[cfg(feature = "postgres")]
            $enum::Postgres($inner) => $body,
            #[cfg(feature = "mysql")]
            $enum::MySql($inner) => $body,
            #[cfg(feature = "_sqlite")]
            $enum::Sqlite($inner) => $body,
        }
    };
}

/// Like [`dispatch!`], but wraps each arm's result in the same variant of `$out`.
macro_rules! dispatch_map {
    ($value:expr, $enum:ident => $out:ident, $inner:ident => $body:expr) => {
        match $value {
            #[cfg(feature = "postgres")]
            $enum::Postgres($inner) => $out::Postgres($body),
            #[cfg(feature = "mysql")]
            $enum::MySql($inner) => $out::MySql($body),
            #[cfg(feature = "_sqlite")]
            $enum::Sqlite($inner) => $out::Sqlite($body),
        }
    };
}

mod arguments;
mod connection;
mod database;
mod pool;
mod query_result;
mod row;
mod statement;
mod transaction;
mod type_info;
mod types;

pub use arguments::AnyArguments;
pub use connection::{AnyConnectOptions, AnyConnection};
pub use database::{Any, AnyKind};
pub use pool::{AnyPool, AnyPoolConnection, AnyPoolOptions};
pub use query_result::AnyQueryResult;
pub use row::{AnyColumn, AnyRow, AnyValue, AnyValueRef};
pub use statement::AnyStatement;
pub use transaction::AnyTransactionManager;
pub use type_info::AnyTypeInfo;
