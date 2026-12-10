//! The shared suite against SQLite.

#[path = "targets/sqlite.rs"]
mod target;

type DB = samavaya_db::sqlite::Sqlite;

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
