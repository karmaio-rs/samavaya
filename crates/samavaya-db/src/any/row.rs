use std::borrow::Cow;
use std::rc::Rc;

use crate::any::{Any, AnyTypeInfo};
use crate::column::{Column, ColumnIndex, ColumnOrigin};
use crate::error::Error;
#[cfg(feature = "mysql")]
use crate::mysql::{MySqlColumn, MySqlRow, MySqlValue, MySqlValueRef};
#[cfg(feature = "postgres")]
use crate::postgres::{PgColumn, PgRow, PgValue, PgValueRef};
use crate::row::Row;
#[cfg(feature = "_sqlite")]
use crate::sqlite::{SqliteColumn, SqliteRow, SqliteValue, SqliteValueRef};
use crate::value::{Value, ValueRef};

/// A row from the run-time backend.
pub struct AnyRow {
    pub(crate) inner: AnyRowKind,
    /// The result set's columns, converted once and shared by its rows.
    pub(crate) columns: Rc<[AnyColumn]>,
}

pub(crate) enum AnyRowKind {
    #[cfg(feature = "postgres")]
    Postgres(PgRow),
    #[cfg(feature = "mysql")]
    MySql(MySqlRow),
    #[cfg(feature = "_sqlite")]
    Sqlite(SqliteRow),
}

impl AnyRow {
    /// Converts the concrete row's columns, for the first row of a result set.
    pub(crate) fn convert_columns(inner: &AnyRowKind) -> Rc<[AnyColumn]> {
        dispatch!(inner, AnyRowKind, row => row.columns().iter().map(|c| AnyColumn::from(c.clone())).collect())
    }
}

impl std::fmt::Debug for AnyRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        dispatch!(&self.inner, AnyRowKind, row => std::fmt::Debug::fmt(row, f))
    }
}

impl Row for AnyRow {
    type Database = Any;

    fn columns(&self) -> &[AnyColumn] {
        &self.columns
    }

    fn try_get_raw<I>(&self, index: I) -> Result<AnyValueRef<'_>, Error>
    where
        I: ColumnIndex<Self>,
    {
        let index = index.index(self)?;
        Ok(dispatch_map!(&self.inner, AnyRowKind => AnyValueRef, row => row.try_get_raw(index)?))
    }
}

impl ColumnIndex<AnyRow> for usize {
    fn index(&self, row: &AnyRow) -> Result<usize, Error> {
        dispatch!(&row.inner, AnyRowKind, inner => self.index(inner))
    }
}

impl ColumnIndex<AnyRow> for &'_ str {
    fn index(&self, row: &AnyRow) -> Result<usize, Error> {
        dispatch!(&row.inner, AnyRowKind, inner => self.index(inner))
    }
}

/// A result column from the run-time backend.
#[derive(Debug, Clone)]
pub struct AnyColumn {
    inner: AnyColumnKind,
    type_info: AnyTypeInfo,
}

#[derive(Debug, Clone)]
enum AnyColumnKind {
    #[cfg(feature = "postgres")]
    Postgres(PgColumn),
    #[cfg(feature = "mysql")]
    MySql(MySqlColumn),
    #[cfg(feature = "_sqlite")]
    Sqlite(SqliteColumn),
}

#[cfg(feature = "postgres")]
impl From<PgColumn> for AnyColumn {
    fn from(column: PgColumn) -> Self {
        let type_info = AnyTypeInfo::from_postgres(column.type_info().clone());
        Self {
            inner: AnyColumnKind::Postgres(column),
            type_info,
        }
    }
}

#[cfg(feature = "mysql")]
impl From<MySqlColumn> for AnyColumn {
    fn from(column: MySqlColumn) -> Self {
        let type_info = AnyTypeInfo::from_mysql(column.type_info().clone());
        Self {
            inner: AnyColumnKind::MySql(column),
            type_info,
        }
    }
}

#[cfg(feature = "_sqlite")]
impl From<SqliteColumn> for AnyColumn {
    fn from(column: SqliteColumn) -> Self {
        let type_info = AnyTypeInfo::from_sqlite(column.type_info().clone());
        Self {
            inner: AnyColumnKind::Sqlite(column),
            type_info,
        }
    }
}

impl Column for AnyColumn {
    type Database = Any;

    fn ordinal(&self) -> usize {
        dispatch!(&self.inner, AnyColumnKind, c => c.ordinal())
    }

    fn name(&self) -> &str {
        dispatch!(&self.inner, AnyColumnKind, c => c.name())
    }

    fn type_info(&self) -> &AnyTypeInfo {
        &self.type_info
    }

    fn origin(&self) -> ColumnOrigin {
        dispatch!(&self.inner, AnyColumnKind, c => c.origin())
    }
}

/// An owned, not yet decoded value from the run-time backend.
#[non_exhaustive]
pub enum AnyValue {
    #[cfg(feature = "postgres")]
    Postgres(PgValue),
    #[cfg(feature = "mysql")]
    MySql(MySqlValue),
    #[cfg(feature = "_sqlite")]
    Sqlite(SqliteValue),
}

/// A borrowed, not yet decoded value from the run-time backend.
#[non_exhaustive]
pub enum AnyValueRef<'r> {
    #[cfg(feature = "postgres")]
    Postgres(PgValueRef<'r>),
    #[cfg(feature = "mysql")]
    MySql(MySqlValueRef<'r>),
    #[cfg(feature = "_sqlite")]
    Sqlite(SqliteValueRef<'r>),
}

#[cfg(feature = "postgres")]
fn any_type_info_of_pg(info: Cow<'_, crate::postgres::PgTypeInfo>) -> AnyTypeInfo {
    AnyTypeInfo::from_postgres(info.into_owned())
}

impl Value for AnyValue {
    type Database = Any;

    fn as_ref(&self) -> AnyValueRef<'_> {
        dispatch_map!(self, AnyValue => AnyValueRef, v => v.as_ref())
    }

    // The concrete type info has to be converted (and cloned) on each call,
    // because `AnyTypeInfo` is not stored in the concrete value. Decoding through `Row::try_get`
    // calls this once per column.
    fn type_info(&self) -> Cow<'_, AnyTypeInfo> {
        Cow::Owned(match self {
            #[cfg(feature = "postgres")]
            Self::Postgres(v) => any_type_info_of_pg(v.type_info()),
            #[cfg(feature = "mysql")]
            Self::MySql(v) => AnyTypeInfo::from_mysql(v.type_info().into_owned()),
            #[cfg(feature = "_sqlite")]
            Self::Sqlite(v) => AnyTypeInfo::from_sqlite(v.type_info().into_owned()),
        })
    }

    fn is_null(&self) -> bool {
        dispatch!(self, AnyValue, v => v.is_null())
    }
}

impl<'r> ValueRef<'r> for AnyValueRef<'r> {
    type Database = Any;

    fn to_owned(&self) -> AnyValue {
        dispatch_map!(self, AnyValueRef => AnyValue, v => ValueRef::to_owned(v))
    }

    fn type_info(&self) -> Cow<'_, AnyTypeInfo> {
        Cow::Owned(match self {
            #[cfg(feature = "postgres")]
            Self::Postgres(v) => any_type_info_of_pg(v.type_info()),
            #[cfg(feature = "mysql")]
            Self::MySql(v) => AnyTypeInfo::from_mysql(v.type_info().into_owned()),
            #[cfg(feature = "_sqlite")]
            Self::Sqlite(v) => AnyTypeInfo::from_sqlite(v.type_info().into_owned()),
        })
    }

    fn is_null(&self) -> bool {
        dispatch!(self, AnyValueRef, v => v.is_null())
    }
}
