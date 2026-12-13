// Ported from SQLx: sqlx-sqlite/src/options/connect.rs

use crate::connection::ConnectOptions;
use crate::error::Error;
use crate::executor::Executor;
use crate::sql_str::AssertSqlSafe;
use crate::sqlite::{SqliteConnectOptions, SqliteConnection};
use std::fmt::Write;
use std::time::Duration;
use tracing::level_filters::LevelFilter;

impl ConnectOptions for SqliteConnectOptions {
    type Connection = SqliteConnection;

    fn to_url_lossy(&self) -> String {
        self.build_url()
    }

    async fn connect(&self) -> Result<Self::Connection, Error>
    where
        Self::Connection: Sized,
    {
        let mut conn = SqliteConnection::establish(self).await?;

        // Execute PRAGMAs
        conn.execute(AssertSqlSafe(self.pragma_string())).await?;

        if !self.collations.is_empty() {
            let mut locked = conn.lock_handle().await?;

            for collation in &self.collations {
                collation.create(&mut locked.guard.handle)?;
            }
        }

        Ok(conn)
    }

    fn log_statements(mut self, level: LevelFilter) -> Self {
        self.log_settings.log_statements(level);
        self
    }

    fn log_slow_statements(mut self, level: LevelFilter, duration: Duration) -> Self {
        self.log_settings.log_slow_statements(level, duration);
        self
    }
}

impl SqliteConnectOptions {
    /// Collect all `PRAMGA` commands into a single string
    pub(crate) fn pragma_string(&self) -> String {
        let mut string = String::new();

        for (key, opt_value) in self.pragmas.iter() {
            if let Some(value) = opt_value {
                write!(string, "PRAGMA {key} = {value}; ").ok();
            }
        }

        string
    }
}
