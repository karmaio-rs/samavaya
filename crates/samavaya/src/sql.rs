//! SQL: the expression tree and its compilers.
//!
//! Every query front end builds the same tree; one compiler per dialect turns it into SQL text,
//! binding values into the connection's arguments as it writes their placeholders, so the two
//! always line up.

#![allow(
    dead_code,
    reason = "the query front ends that use the tree are built in later steps"
)]

use std::fmt;
use std::rc::Rc;

use samavaya_db::error::BoxDynError;
use samavaya_db::{Arguments, Database, Encode, Type};

use crate::backend::Dialect;

pub(crate) mod ast;
mod compile;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;

#[allow(unused_imports, reason = "the query front ends that use it are built in later steps")]
pub(crate) use compile::compile;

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
pub(crate) struct Value<DB: Database>(Rc<dyn Bind<DB>>);

impl<DB: Database> Value<DB> {
    pub(crate) fn new<T: Bind<DB> + 'static>(value: T) -> Self {
        Self(Rc::new(value))
    }

    pub(crate) fn bind(&self, arguments: &mut DB::Arguments) -> Result<(), BoxDynError> {
        self.0.bind(arguments)
    }
}

impl<DB: Database> Clone for Value<DB> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

impl<DB: Database> fmt::Debug for Value<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Value(..)")
    }
}

/// Why a statement could not be compiled.
#[derive(Debug)]
pub(crate) enum CompileError {
    /// The dialect has no equivalent of a clause or function.
    Unsupported { what: &'static str, dialect: Dialect },
    /// The statement is malformed, such as an upsert without conflict columns.
    Invalid(&'static str),
    /// A bound value failed to encode.
    Encode(BoxDynError),
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { what, dialect } => write!(f, "{dialect} does not support {what}"),
            Self::Invalid(why) => f.write_str(why),
            Self::Encode(error) => write!(f, "failed to encode a bound value: {error}"),
        }
    }
}

impl std::error::Error for CompileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Encode(error) => Some(&**error),
            _ => None,
        }
    }
}
