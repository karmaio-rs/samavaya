#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_cfg))]

/// The driver layer, [`samavaya_db`]: connections, pools, transactions and raw SQL.
pub use samavaya_db as driver;

mod backend;
#[cfg(feature = "crypt")]
#[cfg_attr(docsrs, doc(cfg(feature = "crypt")))]
pub mod crypt;
#[cfg(feature = "_backend")]
#[cfg_attr(docsrs, doc(cfg(any(feature = "postgres", feature = "mysql", feature = "sqlite"))))]
pub mod db;
mod error;
#[cfg(any(feature = "_backend", feature = "crypt"))]
mod global;
#[cfg(feature = "hash")]
#[cfg_attr(docsrs, doc(cfg(feature = "hash")))]
pub mod hash;
mod macros;
#[cfg(all(feature = "migrate", feature = "_backend"))]
#[cfg_attr(docsrs, doc(cfg(feature = "migrate")))]
pub mod migrate;
#[cfg(feature = "_backend")]
#[cfg_attr(docsrs, doc(cfg(any(feature = "postgres", feature = "mysql", feature = "sqlite"))))]
pub mod model;
#[cfg(feature = "_backend")]
#[cfg_attr(docsrs, doc(cfg(any(feature = "postgres", feature = "mysql", feature = "sqlite"))))]
pub mod pagination;
#[cfg(feature = "_backend")]
#[cfg_attr(docsrs, doc(cfg(any(feature = "postgres", feature = "mysql", feature = "sqlite"))))]
pub mod prelude;
#[cfg(feature = "_backend")]
mod query;
#[cfg(all(feature = "schema", feature = "_backend"))]
#[cfg_attr(docsrs, doc(cfg(feature = "schema")))]
pub mod schema;
#[cfg(feature = "_backend")]
mod sql;

pub use backend::{Backend, Dialect, FullText, Returning};
pub use error::{Error, Result};

#[doc(inline)]
pub use crate::{__samavaya_query as query, __samavaya_raw as raw};
/// Decoding a row into a type, and its derive: `#[derive(FromRow)]` reads each field from the
/// column of the same name, on any backend.
///
/// ```rust,ignore
/// #[derive(samavaya::FromRow)]
/// #[samavaya(rename_all = "camelCase")]
/// struct Subscriber {
///     id: i64,
///     #[samavaya(rename = "email_address")]
///     email: String,
///     nickname: Option<String>,
///     #[samavaya(json)]
///     preferences: Preferences,
///     #[samavaya(default)]
///     score: i64,
/// }
/// ```
///
/// Field attributes, under `#[samavaya(...)]`:
///
/// - `rename = "column"`: read another column.
/// - `default`: use `Default::default()` when the column is missing.
/// - `flatten`: decode the field from the same row with its own `FromRow`.
/// - `skip`: don't read it; use `Default::default()`.
/// - `json`: decode JSON into any `Deserialize` type (`json` feature). On an `Option` field,
///   SQL `NULL` and JSON `null` both read as `None`.
/// - `try_from = "i64"`: decode that type, then convert with `TryFrom`.
///
/// Struct attributes: `rename_all = "snake_case"` (or `"camelCase"`, `"PascalCase"`,
/// `"lowercase"`, `"UPPERCASE"`, `"SCREAMING_SNAKE_CASE"`, `"kebab-case"`), `default` (every
/// missing column uses the field's default), and `crate = "path"` when samavaya is re-exported
/// under another name. Tuple structs read columns by position.
pub use samavaya_db::FromRow;
pub use samavaya_macros::FromRow;
pub use samavaya_macros::Table;

/// serde, which the `Serialize` derive `#[model]` adds names. Not public API.
#[cfg(feature = "serde")]
#[doc(hidden)]
pub use serde as __serde;

// Models, whose aggregates `erased-serde` serializes, need a backend.
#[cfg(all(feature = "serde", not(feature = "_backend")))]
use erased_serde as _;
// Factories, which `fake` generates data for, need a backend.
#[cfg(all(feature = "factory", not(feature = "_backend")))]
use fake as _;
// Seeders, which `inventory` registers, need a backend.
#[cfg(all(feature = "seeders", not(feature = "_backend")))]
use inventory as _;

/// The procedural macros the public `macro_rules!` wrappers expand to. Not public API.
#[doc(hidden)]
pub mod __macros {
    pub use samavaya_macros::{create, migrations, query, raw, update};
}

// `#[macro_export]` places these at the root; their documented homes are `db::values!` and
// `model::joined!`.
#[cfg(feature = "_backend")]
#[doc(hidden)]
pub use crate::{__samavaya_joined as joined, __samavaya_values as values};
