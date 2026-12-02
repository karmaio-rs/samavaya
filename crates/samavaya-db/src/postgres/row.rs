// Ported from SQLx: sqlx-postgres/src/row.rs

use crate::postgres::column::ColumnIndex;
use crate::postgres::error::Error;
use crate::postgres::message::DataRow;
use crate::postgres::statement::PgStatementMetadata;
use crate::postgres::value::PgValueFormat;
use crate::postgres::{PgColumn, PgValueRef, Postgres};
pub(crate) use crate::row::Row;
use std::sync::Arc;

/// Implementation of [`Row`] for PostgreSQL.
pub struct PgRow {
    pub(crate) data: DataRow,
    pub(crate) format: PgValueFormat,
    pub(crate) metadata: Arc<PgStatementMetadata>,
}

impl Row for PgRow {
    type Database = Postgres;

    fn columns(&self) -> &[PgColumn] {
        &self.metadata.columns
    }

    fn try_get_raw<I>(&self, index: I) -> Result<PgValueRef<'_>, Error>
    where
        I: ColumnIndex<Self>,
    {
        let index = index.index(self)?;
        let column = &self.metadata.columns[index];
        let value = self.data.get(index);

        Ok(PgValueRef {
            format: self.format,
            row: Some(&self.data.storage),
            type_info: column.type_info.clone(),
            value,
        })
    }
}

impl ColumnIndex<PgRow> for usize {
    fn index(&self, row: &PgRow) -> Result<usize, Error> {
        let len = Row::len(row);

        if *self >= len {
            return Err(Error::ColumnIndexOutOfBounds { len, index: *self });
        }

        Ok(*self)
    }
}

impl ColumnIndex<PgRow> for &'_ str {
    fn index(&self, row: &PgRow) -> Result<usize, Error> {
        row.metadata
            .column_names
            .get(*self)
            .ok_or_else(|| Error::ColumnNotFound((*self).into()))
            .copied()
    }
}

impl std::fmt::Debug for PgRow {
    // Lists each column with its SQL type. Values are not decoded: that needs a Rust type.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::column::Column;
        use crate::type_info::TypeInfo;

        write!(f, "PgRow ")?;
        let mut map = f.debug_map();
        for (index, column) in self.columns().iter().enumerate() {
            let ty = if self.data.get(index).is_none() {
                "NULL"
            } else {
                column.type_info().name()
            };
            map.entry(&column.name(), &format_args!("{ty}"));
        }
        map.finish()
    }
}
