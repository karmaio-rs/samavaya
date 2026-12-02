// Ported from SQLx: sqlx-mysql/src/row.rs

use std::sync::Arc;

pub(crate) use crate::row::*;

use crate::mysql::HashMap;
use crate::mysql::column::ColumnIndex;
use crate::mysql::error::Error;
use crate::mysql::{MySql, MySqlColumn, MySqlValueFormat, MySqlValueRef, protocol};
use crate::ustr::UStr;

/// Implementation of [`Row`] for MySQL.
pub struct MySqlRow {
    pub(crate) row: protocol::Row,
    pub(crate) format: MySqlValueFormat,
    pub(crate) columns: Arc<Vec<MySqlColumn>>,
    pub(crate) column_names: Arc<HashMap<UStr, usize>>,
}

impl Row for MySqlRow {
    type Database = MySql;

    fn columns(&self) -> &[MySqlColumn] {
        &self.columns
    }

    fn try_get_raw<I>(&self, index: I) -> Result<MySqlValueRef<'_>, Error>
    where
        I: ColumnIndex<Self>,
    {
        let index = index.index(self)?;
        let column = &self.columns[index];
        let value = self.row.get(index);

        Ok(MySqlValueRef {
            format: self.format,
            row: Some(&self.row.storage),
            type_info: column.type_info.clone(),
            value,
        })
    }
}

impl ColumnIndex<MySqlRow> for &'_ str {
    fn index(&self, row: &MySqlRow) -> Result<usize, Error> {
        row.column_names
            .get(*self)
            .ok_or_else(|| Error::ColumnNotFound((*self).into()))
            .copied()
    }
}

impl ColumnIndex<MySqlRow> for usize {
    fn index(&self, row: &MySqlRow) -> Result<usize, Error> {
        let len = Row::len(row);

        if *self >= len {
            return Err(Error::ColumnIndexOutOfBounds { len, index: *self });
        }

        Ok(*self)
    }
}

impl std::fmt::Debug for MySqlRow {
    // Lists each column with its SQL type. Values are not decoded: that needs a Rust type.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::column::Column;
        use crate::type_info::TypeInfo;

        write!(f, "MySqlRow ")?;
        let mut map = f.debug_map();
        for column in self.columns() {
            map.entry(&column.name(), &format_args!("{}", column.type_info().name()));
        }
        map.finish()
    }
}
