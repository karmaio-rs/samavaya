// Ported from SQLx: sqlx-mysql/src/column.rs

pub(crate) use crate::column::*;
use crate::mysql::protocol::text::ColumnFlags;
use crate::mysql::{MySql, MySqlTypeInfo};
use crate::ustr::UStr;

#[derive(Debug, Clone)]
pub struct MySqlColumn {
    pub(crate) ordinal: usize,
    pub(crate) name: UStr,
    pub(crate) type_info: MySqlTypeInfo,

    pub(crate) origin: ColumnOrigin,

    #[allow(unused)]
    pub(crate) flags: Option<ColumnFlags>,
}

impl Column for MySqlColumn {
    type Database = MySql;

    fn ordinal(&self) -> usize {
        self.ordinal
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn type_info(&self) -> &MySqlTypeInfo {
        &self.type_info
    }

    fn origin(&self) -> ColumnOrigin {
        self.origin.clone()
    }
}
