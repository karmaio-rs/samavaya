//! How SQLite transactions begin. Not in SQLx.

use std::str::FromStr;

use crate::error::Error;

/// The `BEGIN` statement a SQLite transaction starts with.
///
/// See [SQLite's documentation](https://www.sqlite.org/lang_transaction.html).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SqliteTransactionMode {
    /// `BEGIN DEFERRED`: no lock is taken until the transaction first reads or writes.
    Deferred,
    /// `BEGIN IMMEDIATE`: the write lock is taken at once, waiting up to the busy timeout.
    #[default]
    Immediate,
    /// `BEGIN EXCLUSIVE`: like `Immediate`, and outside WAL mode also blocks readers.
    Exclusive,
}

impl SqliteTransactionMode {
    /// The statement that begins a transaction in this mode.
    pub fn begin_sql(self) -> &'static str {
        match self {
            SqliteTransactionMode::Deferred => "BEGIN DEFERRED",
            SqliteTransactionMode::Immediate => "BEGIN IMMEDIATE",
            SqliteTransactionMode::Exclusive => "BEGIN EXCLUSIVE",
        }
    }
}

impl FromStr for SqliteTransactionMode {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Ok(match &*s.to_ascii_lowercase() {
            "deferred" => SqliteTransactionMode::Deferred,
            "immediate" => SqliteTransactionMode::Immediate,
            "exclusive" => SqliteTransactionMode::Exclusive,

            _ => {
                return Err(Error::Configuration(
                    format!("unknown value {s:?} for `transaction_mode`").into(),
                ));
            }
        })
    }
}
