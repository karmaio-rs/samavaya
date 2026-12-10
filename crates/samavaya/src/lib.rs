#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]

/// The driver layer, [`samavaya_db`]: connections, pools, transactions and raw SQL.
pub use samavaya_db as db;

mod backend;
mod sql;

pub use backend::{Backend, Dialect};
