// Ported from SQLx: sqlx-core/src/statement.rs

//! Explicitly prepared statements.

use either::Either;

use crate::arguments::IntoArguments;
use crate::column::ColumnIndex;
use crate::database::Database;
use crate::error::Error;
use crate::from_row::FromRow;
use crate::query::{self, Query};
use crate::query_as::{self, QueryAs};
use crate::query_scalar::{self, QueryScalar};
use crate::sql_str::SqlStr;

/// An explicitly prepared statement.
///
/// Statements are prepared and cached by default, per connection. This type allows you to
/// look at that cache in-between the statement being prepared and it being executed. This contains
/// the expected columns to be returned and the expected parameter types (if available).
///
/// Statements can be re-used with any connection and on first-use it will be re-prepared and
/// cached within the connection.
pub trait Statement: Clone {
    /// The database this statement was prepared for.
    type Database: Database<Statement = Self>;

    /// Get the original SQL text used to create this statement.
    fn into_sql(self) -> SqlStr;

    /// Get the original SQL text used to create this statement.
    fn sql(&self) -> &SqlStr;

    /// Get the expected parameters for this statement.
    ///
    /// The information returned depends on what is available from the driver. SQLite can
    /// only tell us the number of parameters. PostgreSQL can give us full type information.
    fn parameters(&self) -> Option<Either<&[<Self::Database as Database>::TypeInfo], usize>>;

    /// Get the columns expected to be returned by executing this statement.
    fn columns(&self) -> &[<Self::Database as Database>::Column];

    /// Gets the column information at `index`.
    ///
    /// A string index can be used to access a column by name and a `usize` index
    /// can be used to access a column by position.
    ///
    /// # Panics
    ///
    /// Panics if `index` is out of bounds.
    /// See [`try_column`](Self::try_column) for a non-panicking version.
    fn column<I>(&self, index: I) -> &<Self::Database as Database>::Column
    where
        I: ColumnIndex<Self>,
    {
        self.try_column(index).unwrap()
    }

    /// Gets the column information at `index` or a `ColumnIndexOutOfBounds` error if out of bounds.
    fn try_column<I>(&self, index: I) -> Result<&<Self::Database as Database>::Column, Error>
    where
        I: ColumnIndex<Self>,
    {
        Ok(&self.columns()[index.index(self)?])
    }

    /// Creates a query that executes this statement.
    #[inline]
    fn query(&self) -> Query<'_, Self::Database, <Self::Database as Database>::Arguments> {
        query::query_statement(self)
    }

    /// Creates a query that executes this statement with the given arguments.
    #[inline]
    fn query_with<A>(&self, arguments: A) -> Query<'_, Self::Database, A>
    where
        A: IntoArguments<Self::Database>,
    {
        query::query_statement_with(self, arguments)
    }

    /// Creates a query that executes this statement and maps each row with [`FromRow`].
    #[inline]
    fn query_as<O>(&self) -> QueryAs<'_, Self::Database, O, <Self::Database as Database>::Arguments>
    where
        O: for<'r> FromRow<'r, <Self::Database as Database>::Row>,
    {
        query_as::query_statement_as(self)
    }

    /// Creates a query that executes this statement with the given arguments and maps each row
    /// with [`FromRow`].
    #[inline]
    fn query_as_with<O, A>(&self, arguments: A) -> QueryAs<'_, Self::Database, O, A>
    where
        O: for<'r> FromRow<'r, <Self::Database as Database>::Row>,
        A: IntoArguments<Self::Database>,
    {
        query_as::query_statement_as_with(self, arguments)
    }

    /// Creates a query that executes this statement and decodes the first column of each row.
    #[inline]
    fn query_scalar<O>(&self) -> QueryScalar<'_, Self::Database, O, <Self::Database as Database>::Arguments>
    where
        (O,): for<'r> FromRow<'r, <Self::Database as Database>::Row>,
    {
        query_scalar::query_statement_scalar(self)
    }

    /// Creates a query that executes this statement with the given arguments and decodes the
    /// first column of each row.
    #[inline]
    fn query_scalar_with<O, A>(&self, arguments: A) -> QueryScalar<'_, Self::Database, O, A>
    where
        (O,): for<'r> FromRow<'r, <Self::Database as Database>::Row>,
        A: IntoArguments<Self::Database>,
    {
        query_scalar::query_statement_scalar_with(self, arguments)
    }
}
