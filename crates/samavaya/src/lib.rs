#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]

/// The driver layer, [`samavaya_db`]: connections, pools, transactions and raw SQL.
pub use samavaya_db as driver;

mod backend;
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
#[cfg_attr(docsrs, doc(cfg(any(feature = "postgres", feature = "mysql", feature = "sqlite"))))]
pub mod db;
mod error;
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
mod query;
mod sql;

pub use backend::{Backend, Dialect};
pub use error::{Error, Result};
