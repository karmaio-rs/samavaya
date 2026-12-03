// Ported from SQLx: sqlx-sqlite/src/row.rs

#![allow(clippy::rc_buffer)]

use std::sync::Arc;

use crate::column::ColumnIndex;
use crate::error::Error;
use crate::row::Row;
use crate::sqlite::HashMap;
use crate::ustr::UStr;

use crate::sqlite::statement::StatementHandle;
use crate::sqlite::{Sqlite, SqliteColumn, SqliteValue, SqliteValueRef};

/// Implementation of [`Row`] for SQLite.
pub struct SqliteRow {
    pub(crate) values: Box<[SqliteValue]>,
    pub(crate) columns: Arc<Vec<SqliteColumn>>,
    pub(crate) column_names: Arc<HashMap<UStr, usize>>,
}

// `SqliteRow` is `Send`, so rows can come back from the worker thread, but not `Sync`: its values
// own `sqlite3_value` copies whose accessors are not thread-safe. SQLx also declared it `Sync`.

impl SqliteRow {
    pub(crate) fn current(
        statement: &StatementHandle,
        columns: &Arc<Vec<SqliteColumn>>,
        column_names: &Arc<HashMap<UStr, usize>>,
    ) -> Self {
        let size = statement.column_count();
        let mut values = Vec::with_capacity(size);

        for i in 0..size {
            let raw = statement.column_value(i);

            // SAFETY: the statement has just returned a row, so `raw` is a valid, non-null value
            // owned by SQLite until the next step; `dup` copies it.
            values.push(unsafe { SqliteValue::dup(raw, Some(columns[i].type_info.clone())) });
        }

        Self {
            values: values.into_boxed_slice(),
            columns: Arc::clone(columns),
            column_names: Arc::clone(column_names),
        }
    }
}

impl Row for SqliteRow {
    type Database = Sqlite;

    fn columns(&self) -> &[SqliteColumn] {
        &self.columns
    }

    fn try_get_raw<I>(&self, index: I) -> Result<SqliteValueRef<'_>, Error>
    where
        I: ColumnIndex<Self>,
    {
        let index = index.index(self)?;
        Ok(SqliteValueRef::value(&self.values[index]))
    }
}

impl ColumnIndex<SqliteRow> for &'_ str {
    fn index(&self, row: &SqliteRow) -> Result<usize, Error> {
        row.column_names
            .get(*self)
            .ok_or_else(|| Error::ColumnNotFound((*self).into()))
            .copied()
    }
}

impl ColumnIndex<SqliteRow> for usize {
    fn index(&self, row: &SqliteRow) -> Result<usize, Error> {
        let len = Row::len(row);

        if *self >= len {
            return Err(Error::ColumnIndexOutOfBounds { len, index: *self });
        }

        Ok(*self)
    }
}

impl std::fmt::Debug for SqliteRow {
    // Lists each column with its SQL type. Values are not decoded: that needs a Rust type.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::column::Column;
        use crate::type_info::TypeInfo;

        write!(f, "SqliteRow ")?;
        let mut map = f.debug_map();
        for column in self.columns() {
            map.entry(&column.name(), &format_args!("{}", column.type_info().name()));
        }
        map.finish()
    }
}
