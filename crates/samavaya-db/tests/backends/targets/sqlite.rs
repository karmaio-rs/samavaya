//! What the shared suite needs from SQLite.

use std::path::PathBuf;

use samavaya_db::sqlite::{Sqlite, SqliteConnectOptions, SqliteQueryResult};

use samavaya_db::pool::{Pool, PoolOptions};

use crate::Backend;

fn path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("{name}.db"))
}

impl Backend for Sqlite {
    type Pool = Pool<Self>;
    type PoolOptions = PoolOptions<Self>;

    fn pool_options() -> PoolOptions<Self> {
        PoolOptions::new()
    }

    fn create(name: &str) -> Option<SqliteConnectOptions> {
        Some(SqliteConnectOptions::new().filename(path(name)).create_if_missing(true))
    }

    fn destroy(name: &str) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut path = path(name).into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }

    fn rows_affected(result: &SqliteQueryResult) -> u64 {
        result.rows_affected()
    }

    const ID: &'static str = "INTEGER PRIMARY KEY";
    const BLOB: &'static str = "BLOB";
    const TEXT: &'static str = "TEXT";
    const SLOW_QUERY: &'static str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000000) \
                                      SELECT COUNT(*) FROM c";
    const SLOW_FAILING_QUERY: &'static str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000000) \
                                              SELECT json(COUNT(*) || '{') FROM c";
}
