// Ported from SQLx: sqlx-core/src/arguments.rs

//! Types and traits for passing arguments to SQL queries.

use std::fmt::{self, Write};

use crate::database::Database;
use crate::encode::Encode;
use crate::error::BoxDynError;
use crate::types::Type;

/// A tuple of arguments to be sent to the database.
// This lint is designed for general collections, but `Arguments` is not meant to be as such.
#[allow(clippy::len_without_is_empty)]
pub trait Arguments: Sized + Default {
    /// The database these arguments are encoded for.
    type Database: Database;

    /// Reserves the capacity for at least `additional` more values (of `size` total bytes) to
    /// be added to the arguments without a reallocation.
    fn reserve(&mut self, additional: usize, size: usize);

    /// Add the value to the end of the arguments.
    fn add<T>(&mut self, value: T) -> Result<(), BoxDynError>
    where
        T: Encode<Self::Database> + Type<Self::Database>;

    /// The number of arguments that were already added.
    fn len(&self) -> usize;

    /// Writes the placeholder for the next argument into `writer`.
    fn format_placeholder<W: Write>(&self, writer: &mut W) -> fmt::Result {
        writer.write_str("?")
    }
}

/// A value that can be turned into the arguments of a query.
pub trait IntoArguments<DB: Database>: Sized {
    /// Converts `self` into arguments.
    fn into_arguments(self) -> <DB as Database>::Arguments;
}

impl<A> IntoArguments<A::Database> for A
where
    A: Arguments,
    A::Database: Database<Arguments = A>,
{
    #[inline]
    fn into_arguments(self) -> A {
        self
    }
}
