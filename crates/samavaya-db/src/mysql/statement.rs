// Ported from SQLx: sqlx-mysql/src/statement.rs

use super::MySqlColumn;
use crate::mysql::HashMap;
use crate::mysql::column::ColumnIndex;
use crate::mysql::error::Error;
use crate::mysql::{MySql, MySqlTypeInfo};
use crate::sql_str::SqlStr;
use crate::ustr::UStr;
use either::Either;
use std::sync::Arc;

pub(crate) use crate::statement::*;

#[derive(Debug, Clone)]
pub struct MySqlStatement {
    pub(crate) sql: SqlStr,
    pub(crate) metadata: MySqlStatementMetadata,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct MySqlStatementMetadata {
    pub(crate) columns: Arc<Vec<MySqlColumn>>,
    pub(crate) column_names: Arc<HashMap<UStr, usize>>,
    pub(crate) parameters: usize,
}

impl Statement for MySqlStatement {
    type Database = MySql;

    fn into_sql(self) -> SqlStr {
        self.sql
    }

    fn sql(&self) -> &SqlStr {
        &self.sql
    }

    fn parameters(&self) -> Option<Either<&[MySqlTypeInfo], usize>> {
        Some(Either::Right(self.metadata.parameters))
    }

    fn columns(&self) -> &[MySqlColumn] {
        &self.metadata.columns
    }
}

impl ColumnIndex<MySqlStatement> for usize {
    fn index(&self, statement: &MySqlStatement) -> Result<usize, Error> {
        let len = Statement::columns(statement).len();

        if *self >= len {
            return Err(Error::ColumnIndexOutOfBounds { len, index: *self });
        }

        Ok(*self)
    }
}

impl ColumnIndex<MySqlStatement> for &'_ str {
    fn index(&self, statement: &MySqlStatement) -> Result<usize, Error> {
        statement
            .metadata
            .column_names
            .get(*self)
            .ok_or_else(|| Error::ColumnNotFound((*self).into()))
            .copied()
    }
}
