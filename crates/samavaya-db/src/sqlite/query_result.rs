// Ported from SQLx: sqlx-sqlite/src/query_result.rs

use std::iter::{Extend, IntoIterator};

#[derive(Debug, Default)]
pub struct SqliteQueryResult {
    pub(super) changes: u64,
    pub(super) last_insert_rowid: i64,
}

impl SqliteQueryResult {
    pub fn rows_affected(&self) -> u64 {
        self.changes
    }

    pub fn last_insert_rowid(&self) -> i64 {
        self.last_insert_rowid
    }
}

impl Extend<SqliteQueryResult> for SqliteQueryResult {
    fn extend<T: IntoIterator<Item = SqliteQueryResult>>(&mut self, iter: T) {
        for elem in iter {
            self.changes += elem.changes;
            self.last_insert_rowid = elem.last_insert_rowid;
        }
    }
}

impl crate::query_result::QueryResult for SqliteQueryResult {
    fn rows_affected(&self) -> u64 {
        self.changes
    }

    fn last_insert_id(&self) -> Option<i64> {
        Some(self.last_insert_rowid)
    }
}
