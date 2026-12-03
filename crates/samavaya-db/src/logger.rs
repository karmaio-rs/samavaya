// Ported from SQLx: sqlx-core/src/logger.rs

//! Logging of executed statements through `tracing`, under the `samavaya::query` target.

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
use std::time::Instant;

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
use crate::{connection::LogSettings, sql_str::SqlStr};

// `tracing` does not support dynamic levels: https://github.com/tokio-rs/tracing/issues/372
macro_rules! dynamic_enabled {
    (target: $target:expr, $level:expr) => {{
        use ::tracing::Level;

        match $level {
            Level::ERROR => ::tracing::enabled!(target: $target, Level::ERROR),
            Level::WARN => ::tracing::enabled!(target: $target, Level::WARN),
            Level::INFO => ::tracing::enabled!(target: $target, Level::INFO),
            Level::DEBUG => ::tracing::enabled!(target: $target, Level::DEBUG),
            Level::TRACE => ::tracing::enabled!(target: $target, Level::TRACE),
        }
    }};
}

macro_rules! dynamic_event {
    (target: $target:expr, $level:expr, $($args:tt)*) => {{
        use ::tracing::Level;

        match $level {
            Level::ERROR => ::tracing::event!(target: $target, Level::ERROR, $($args)*),
            Level::WARN => ::tracing::event!(target: $target, Level::WARN, $($args)*),
            Level::INFO => ::tracing::event!(target: $target, Level::INFO, $($args)*),
            Level::DEBUG => ::tracing::event!(target: $target, Level::DEBUG, $($args)*),
            Level::TRACE => ::tracing::event!(target: $target, Level::TRACE, $($args)*),
        }
    }};
}

pub(crate) use {dynamic_enabled, dynamic_event};

/// Logs a statement's summary, row counts and duration when it is dropped.
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
pub(crate) struct QueryLogger {
    sql: SqlStr,
    rows_returned: u64,
    rows_affected: u64,
    start: Instant,
    settings: LogSettings,
}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl QueryLogger {
    pub(crate) fn new(sql: SqlStr, settings: LogSettings) -> Self {
        Self {
            sql,
            rows_returned: 0,
            rows_affected: 0,
            start: Instant::now(),
            settings,
        }
    }

    pub(crate) fn increment_rows_returned(&mut self) {
        self.rows_returned += 1;
    }

    pub(crate) fn increase_rows_affected(&mut self, n: u64) {
        self.rows_affected += n;
    }

    #[cfg_attr(
        not(any(feature = "postgres", feature = "mysql")),
        expect(dead_code, reason = "used by the network drivers")
    )]
    pub(crate) fn sql(&self) -> &SqlStr {
        &self.sql
    }

    fn finish(&self) {
        let elapsed = self.start.elapsed();

        let was_slow = elapsed >= self.settings.slow_statements_duration;

        let filter = if was_slow {
            self.settings.slow_statements_level
        } else {
            self.settings.statements_level
        };

        let Some(level) = filter.into_level() else {
            return;
        };

        if !dynamic_enabled!(target: "samavaya::query", level) {
            return;
        }

        let mut summary = parse_query_summary(self.sql.as_str());

        let sql = if summary != self.sql.as_str() {
            summary.push_str(" …");
            format!("\n\n{}\n", self.sql.as_str())
        } else {
            String::new()
        };

        if was_slow {
            dynamic_event!(
                target: "samavaya::query",
                level,
                summary,
                db.statement = sql,
                rows_affected = self.rows_affected,
                rows_returned = self.rows_returned,
                // Human-friendly, with units.
                ?elapsed,
                // Search-friendly.
                elapsed_secs = elapsed.as_secs_f64(),
                slow_threshold = ?self.settings.slow_statements_duration,
                "slow statement: execution time exceeded alert threshold"
            );
        } else {
            dynamic_event!(
                target: "samavaya::query",
                level,
                summary,
                db.statement = sql,
                rows_affected = self.rows_affected,
                rows_returned = self.rows_returned,
                ?elapsed,
                elapsed_secs = elapsed.as_secs_f64(),
            );
        }
    }
}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl Drop for QueryLogger {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Returns the first four words of `sql`.
#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
pub(crate) fn parse_query_summary(sql: &str) -> String {
    sql.split_whitespace().take(4).collect::<Vec<&str>>().join(" ")
}
