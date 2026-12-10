//! One suite of tests, run against every backend.
//!
//! Each file in `suite/` is compiled once per backend, as a module whose parent defines `DB`.
//! The tests pin down behaviour that callers, and the ORM in particular, rely on being the same
//! everywhere: binding and decoding, errors, transactions, cancellation and pooling.
//!
//! Postgres and MySQL run when `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set, and are
//! skipped otherwise. Each test runs in a schema (Postgres) or database (MySQL) of its own, which
//! is dropped afterwards, so tests use plain table names and run in parallel. SQLite tests use a
//! fresh file in the system's temporary directory.
//!
//! The helpers are in `harness.rs` and each backend's setup in `targets/`, so the `any_*.rs`
//! binaries can run the same suite through `Any`.

#![allow(dead_code, reason = "each backend uses a different subset of the helpers")]
#![allow(clippy::duplicate_mod, reason = "each file in `suite/` is compiled once per backend")]

#[cfg(feature = "mysql")]
mod mysql;
#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "_sqlite")]
mod sqlite;

include!("harness.rs");
