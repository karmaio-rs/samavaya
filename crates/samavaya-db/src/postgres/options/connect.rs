// Ported from SQLx: sqlx-postgres/src/options/connect.rs

use crate::postgres::connection::ConnectOptions;
use crate::postgres::error::Error;
use crate::postgres::{PgConnectOptions, PgConnection};
use std::time::Duration;
use tracing::level_filters::LevelFilter;

impl ConnectOptions for PgConnectOptions {
    type Connection = PgConnection;

    fn to_url_lossy(&self) -> String {
        self.build_url()
    }

    async fn connect(&self) -> Result<Self::Connection, Error>
    where
        Self::Connection: Sized,
    {
        PgConnection::establish(self).await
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
