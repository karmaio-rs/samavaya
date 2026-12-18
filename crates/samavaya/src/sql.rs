//! SQL: the expression tree and its compilers.
//!
//! Every query front end builds the same tree; one compiler per dialect turns it into SQL text,
//! binding values into the connection's arguments as it writes their placeholders, so the two
//! always line up.

use std::fmt;
use std::rc::Rc;

use samavaya_db::error::BoxDynError;
use samavaya_db::{Arguments, AssertSqlSafe, Database, Encode, Type};

use crate::backend::Dialect;
use crate::db::listener::{Binding, Observation};

pub(crate) mod ast;
mod compile;
#[cfg(feature = "schema")]
pub(crate) mod ddl;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;

#[cfg(all(feature = "schema", feature = "_backend"))]
pub(crate) use compile::push_ident;
pub(crate) use compile::{compile, compile_noting};

/// A value bound to a query, encoded by the driver when the query runs.
pub(crate) trait Bind<DB: Database> {
    fn bind(&self, arguments: &mut DB::Arguments) -> Result<(), BoxDynError>;
}

impl<DB: Database, T> Bind<DB> for T
where
    T: Encode<DB> + Type<DB>,
{
    #[inline]
    fn bind(&self, arguments: &mut DB::Arguments) -> Result<(), BoxDynError> {
        arguments.add(self)
    }
}

/// A bound value in the tree: shared, so cloning a query clones no values.
pub struct Value<DB: Database> {
    value: Rc<dyn Bind<DB>>,
    /// Text bound without a type ([`Untyped`](samavaya_db::types::Untyped)), which a
    /// polymorphic function on Postgres can't type.
    untyped: bool,
    /// The value's Rust type, for query listeners.
    type_name: &'static str,
}

impl<DB: Database> Value<DB> {
    pub(crate) fn new<T: Bind<DB> + 'static>(value: T) -> Self {
        Self {
            value: Rc::new(value),
            untyped: false,
            type_name: std::any::type_name::<T>(),
        }
    }

    /// Text bound without a type.
    pub(crate) fn untyped<T: Bind<DB> + 'static>(value: T) -> Self {
        Self {
            value: Rc::new(value),
            untyped: true,
            // Untyped values are text.
            type_name: std::any::type_name::<String>(),
        }
    }

    /// The same value, bound by `bind` for another backend.
    pub(crate) fn rebind<D: Database>(&self, bind: impl Bind<D> + 'static) -> Value<D> {
        Value {
            value: Rc::new(bind),
            untyped: self.untyped,
            type_name: self.type_name,
        }
    }

    /// The value's Rust type.
    pub(crate) fn type_name(&self) -> &'static str {
        self.type_name
    }

    pub(crate) fn is_untyped(&self) -> bool {
        self.untyped
    }

    pub(crate) fn bind(&self, arguments: &mut DB::Arguments) -> Result<(), BoxDynError> {
        self.value.bind(arguments)
    }
}

impl<DB: Database> Clone for Value<DB> {
    fn clone(&self) -> Self {
        Self {
            value: Rc::clone(&self.value),
            untyped: self.untyped,
            type_name: self.type_name,
        }
    }
}

impl<DB: Database> fmt::Debug for Value<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Value(..)")
    }
}

/// A statement compiled for one connection, ready to run.
pub struct Compiled<DB: Database> {
    pub(crate) sql: String,
    pub(crate) arguments: DB::Arguments,
    /// The bound values' Rust types, collected only while a query listener is registered.
    pub(crate) bindings: Vec<Binding>,
}

impl<DB: Database> Compiled<DB> {
    /// Starts timing the statement for query listeners, and returns it in the form the driver
    /// runs.
    #[allow(clippy::type_complexity)]
    pub(crate) fn start(self) -> (Option<Observation>, (AssertSqlSafe<String>, Option<DB::Arguments>)) {
        let bindings = self.bindings;
        let observation = Observation::start(&self.sql, move || bindings);
        (observation, (AssertSqlSafe(self.sql), Some(self.arguments)))
    }
}

/// Why a statement could not be compiled.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CompileError {
    /// The dialect has no equivalent of a clause or function.
    #[error("{dialect} does not support {what}")]
    Unsupported { what: &'static str, dialect: Dialect },
    /// The statement is malformed, such as an upsert without conflict columns.
    #[error("{0}")]
    Invalid(&'static str),
    /// A bound value failed to encode.
    #[error("failed to encode a bound value: {0}")]
    Encode(#[source] BoxDynError),
}
