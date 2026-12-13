// Ported from SQLx: sqlx-postgres/src/statement.rs

use super::{PgColumn, PgTypeInfo};
use crate::postgres::Postgres;
use crate::postgres::column::ColumnIndex;
use crate::postgres::error::Error;
use crate::ustr::UStr;
use std::rc::Rc;

use crate::Either;
use crate::postgres::HashMap;
use crate::sql_str::SqlStr;
pub(crate) use crate::statement::Statement;

#[derive(Debug, Clone)]
pub struct PgStatement {
    pub(crate) sql: SqlStr,
    pub(crate) metadata: Rc<PgStatementMetadata>,
}

#[derive(Debug, Default)]
pub(crate) struct PgStatementMetadata {
    pub(crate) columns: Vec<PgColumn>,
    pub(crate) column_names: Rc<HashMap<UStr, usize>>,
    pub(crate) parameters: Vec<PgTypeInfo>,
}

impl Statement for PgStatement {
    type Database = Postgres;

    fn into_sql(self) -> SqlStr {
        self.sql
    }

    fn sql(&self) -> &SqlStr {
        &self.sql
    }

    fn parameters(&self) -> Option<Either<&[PgTypeInfo], usize>> {
        Some(Either::Left(&self.metadata.parameters))
    }

    fn columns(&self) -> &[PgColumn] {
        &self.metadata.columns
    }
}

impl ColumnIndex<PgStatement> for usize {
    fn index(&self, statement: &PgStatement) -> Result<usize, Error> {
        let len = Statement::columns(statement).len();

        if *self >= len {
            return Err(Error::ColumnIndexOutOfBounds { len, index: *self });
        }

        Ok(*self)
    }
}

impl ColumnIndex<PgStatement> for &'_ str {
    fn index(&self, statement: &PgStatement) -> Result<usize, Error> {
        statement
            .metadata
            .column_names
            .get(*self)
            .ok_or_else(|| Error::ColumnNotFound((*self).into()))
            .copied()
    }
}
