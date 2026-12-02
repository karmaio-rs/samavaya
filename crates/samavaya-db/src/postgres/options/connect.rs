// Ported from SQLx: sqlx-postgres/src/options/connect.rs

use crate::postgres::connection::ConnectOptions;
use crate::postgres::error::Error;
use crate::postgres::{PgConnectOptions, PgConnection};
use std::time::Duration;
use tracing::level_filters::LevelFilter;
use url::Url;

impl ConnectOptions for PgConnectOptions {
    type Connection = PgConnection;

    fn from_url(url: &Url) -> Result<Self, Error> {
        Self::parse_from_url(url)
    }

    fn to_url_lossy(&self) -> Url {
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
