//! Rows to insert and columns to update.

use std::fmt;

use samavaya_db::any::Any;

use super::expr::{IntoExpr, parse_json_path};
use crate::backend::Backend;
use crate::sql::Value;
use crate::sql::ast::{self, Assignment, JsonKey, Name};

/// Columns and their values: a row to insert, or the columns an update sets.
///
/// Usually written with [`values!`](crate::values): `values! { name: "Taylor", votes: 10 }`.
/// In an update, a column name with a JSON path (`"options->theme"`) sets a value inside a JSON
/// column.
pub struct Values<DB: Backend = Any> {
    pub(crate) entries: Vec<(Name, Vec<JsonKey>, ast::Expr<Value<DB>>)>,
}

impl<DB: Backend> Values<DB> {
    /// No columns.
    pub fn new() -> Self {
        Self { entries: Vec::new() }
    }

    /// Adds `column` with `value`, replacing an earlier value for it.
    pub fn set(mut self, column: &str, value: impl IntoExpr<DB>) -> Self {
        let (name, path) = match column.split_once("->") {
            Some((name, path)) => (name.trim(), parse_json_path(path)),
            None => (column.trim(), Vec::new()),
        };
        let value = value.into_expr().0;

        match self.entries.iter_mut().find(|(n, p, _)| n == name && *p == path) {
            Some(entry) => entry.2 = value,
            None => self.entries.push((name.to_owned().into(), path, value)),
        }
        self
    }

    /// Whether no columns are set.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The column names, in order.
    pub fn columns(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(name, _, _)| &**name)
    }

    pub(crate) fn assignments(self) -> Vec<Assignment<Value<DB>>> {
        self.entries
            .into_iter()
            .map(|(column, path, value)| Assignment { column, path, value })
            .collect()
    }
}

impl Values<Any> {
    /// Converts the values for a query narrowed to `DB`.
    pub fn narrow<DB: Backend>(self) -> Values<DB> {
        Values {
            entries: self
                .entries
                .into_iter()
                .map(|(name, path, value)| (name, path, value.map(&mut DB::narrow)))
                .collect(),
        }
    }
}

impl<DB: Backend> Default for Values<DB> {
    fn default() -> Self {
        Self::new()
    }
}

impl<DB: Backend> Clone for Values<DB> {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
        }
    }
}

impl<DB: Backend> fmt::Debug for Values<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.entries.iter().map(|(n, p, v)| ((n, p), v)))
            .finish()
    }
}

/// Rows for [`insert`](super::Builder::insert): one [`Values`], or an array or `Vec` of them.
/// Every row sets the same columns.
pub trait IntoRows<DB: Backend> {
    /// Converts `self` into rows.
    fn into_rows(self) -> Vec<Values<DB>>;
}

impl<DB: Backend> IntoRows<DB> for Values<DB> {
    fn into_rows(self) -> Vec<Values<DB>> {
        vec![self]
    }
}

impl<DB: Backend, const N: usize> IntoRows<DB> for [Values<DB>; N] {
    fn into_rows(self) -> Vec<Values<DB>> {
        self.into()
    }
}

impl<DB: Backend> IntoRows<DB> for Vec<Values<DB>> {
    fn into_rows(self) -> Vec<Values<DB>> {
        self
    }
}

/// Builds [`Values`]: `values! { name: "Taylor", votes: 10 }`.
///
/// Keys are column names, as identifiers or string literals (`"first-name": name`, or a JSON
/// path such as `"options->theme": "dark"` in an update). Values are anything that converts into
/// an expression, including other columns: `values! { votes: db::col("votes") + 1 }`.
// Exported under a hidden name, and re-exported as `db::values!` and `samavaya::values!`.
#[doc(hidden)]
#[macro_export]
macro_rules! __samavaya_values {
    () => {
        $crate::db::Values::new()
    };
    ($($key:tt : $value:expr),+ $(,)?) => {
        $crate::db::Values::new()$(.set($crate::__values_key!($key), $value))+
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __values_key {
    ($key:ident) => {
        stringify!($key)
    };
    ($key:literal) => {
        $key
    };
}
