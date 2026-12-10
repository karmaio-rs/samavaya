//! The shared suite through `Any`, against MySQL.
//!
//! The same files as in `main.rs`, with `DB = Any` connecting to MySQL. Each target backend
//! is its own binary, because `Backend` can be implemented for `Any` only once per binary.

#![allow(dead_code, reason = "each backend uses a different subset of the helpers")]

include!("harness.rs");

#[path = "targets/mysql.rs"]
mod target;

#[macro_use]
#[path = "targets/any.rs"]
mod any_target;

any_backend!(samavaya_db::mysql::MySql, MySql);

type DB = samavaya_db::any::Any;

#[path = "suite/cancellation.rs"]
mod cancellation;
#[path = "suite/connection.rs"]
mod connection;
#[path = "suite/errors.rs"]
mod errors;
#[path = "suite/generic.rs"]
mod generic;
#[path = "suite/pool.rs"]
mod pool;
#[path = "suite/queries.rs"]
mod queries;
#[path = "suite/transactions.rs"]
mod transactions;
