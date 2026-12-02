// Ported from SQLx: sqlx-core/src/connection.rs

//! Database connections and connection options.

use std::fmt::Debug;
use std::str::FromStr;
use std::time::Duration;

use tracing::level_filters::LevelFilter;

use url::Url;

use crate::database::{Database, HasStatementCache};
use crate::error::Error;
use crate::sql_str::SqlSafeStr;
use crate::transaction::{Transaction, TransactionManager};

/// Represents a single database connection.
#[allow(async_fn_in_trait)]
pub trait Connection {
    /// The database this connection talks to.
    type Database: Database<Connection = Self>;

    /// The options used to open this kind of connection.
    type Options: ConnectOptions<Connection = Self>;

    /// Explicitly close this database connection.
    ///
    /// This notifies the database server that the connection is closing so that it can
    /// free up any server-side resources in use.
    ///
    /// While connections can simply be dropped to clean up local resources,
    /// the `Drop` handler itself cannot notify the server that the connection is being closed
    /// because that may require I/O to send a termination message. That can result in a delay
    /// before the server learns that the connection is gone, usually from a TCP keepalive timeout.
    ///
    /// Creating and dropping many connections in short order without calling `.close()` may
    /// lead to errors from the database server because those senescent connections will still
    /// count against any connection limit or quota that is configured.
    ///
    /// Therefore it is recommended to call `.close()` on a connection when you are done using it
    /// and to `.await` the result to ensure the termination message is sent.
    async fn close(self) -> Result<(), Error>
    where
        Self: Sized;

    /// Immediately close the connection without sending a graceful shutdown.
    ///
    /// This should still at least send a TCP `FIN` frame to let the server know we're dying.
    async fn close_hard(self) -> Result<(), Error>
    where
        Self: Sized;

    /// Checks if a connection to the database is still valid.
    async fn ping(&mut self) -> Result<(), Error>;

    /// Begin a new transaction or establish a savepoint within the active transaction.
    ///
    /// Returns a [`Transaction`] for controlling and tracking the new transaction.
    async fn begin(&mut self) -> Result<Transaction<'_, Self::Database>, Error>
    where
        Self: Sized,
    {
        Transaction::begin(self, None).await
    }

    /// Begin a new transaction with a custom statement.
    ///
    /// Returns a [`Transaction`] for controlling and tracking the new transaction.
    ///
    /// Returns an error if the connection is already in a transaction or if
    /// `statement` does not put the connection into a transaction.
    async fn begin_with(&mut self, statement: impl SqlSafeStr) -> Result<Transaction<'_, Self::Database>, Error>
    where
        Self: Sized,
    {
        Transaction::begin(self, Some(statement.into_sql_str())).await
    }

    /// Returns `true` if the connection is currently in a transaction.
    ///
    /// # Note: Automatic Rollbacks May Not Be Counted
    /// Certain database errors (such as a serializable isolation failure)
    /// can cause automatic rollbacks of a transaction
    /// which may not be indicated in the return value of this method.
    #[inline]
    fn is_in_transaction(&self) -> bool {
        <Self::Database as Database>::TransactionManager::get_transaction_depth(self) != 0
    }

    /// Execute the function inside a transaction.
    ///
    /// If the function returns an error, the transaction will be rolled back. If it does not
    /// return an error, the transaction will be committed.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let rows = conn
    ///     .transaction(async |tx| samavaya_db::query("SELECT * FROM users").fetch_all(&mut **tx).await)
    ///     .await?;
    /// ```
    async fn transaction<R, E, F>(&mut self, callback: F) -> Result<R, E>
    where
        F: AsyncFnOnce(&mut Transaction<'_, Self::Database>) -> Result<R, E>,
        E: From<Error>,
        Self: Sized,
    {
        let mut transaction = self.begin().await?;
        let ret = callback(&mut transaction).await;

        match ret {
            Ok(ret) => {
                transaction.commit().await?;

                Ok(ret)
            }
            Err(err) => {
                transaction.rollback().await?;

                Err(err)
            }
        }
    }

    /// The number of statements currently cached in the connection.
    fn cached_statements_size(&self) -> usize
    where
        Self::Database: HasStatementCache,
    {
        0
    }

    /// Removes all statements from the cache, closing them on the server if
    /// needed.
    async fn clear_cached_statements(&mut self) -> Result<(), Error>
    where
        Self::Database: HasStatementCache,
    {
        Ok(())
    }

    /// Sends any commands the connection has queued but not yet sent, such as the rollback of a
    /// dropped [`Transaction`], and waits for their replies.
    async fn flush(&mut self) -> Result<(), Error>;

    /// Returns `true` if the connection has work [`flush`](Self::flush) would do: queued commands
    /// to send, or replies still owed to a dropped query.
    fn should_flush(&self) -> bool;

    /// Establish a new database connection.
    ///
    /// A value of [`Options`][Self::Options] is parsed from the provided connection string. This parsing
    /// is database-specific.
    #[inline]
    async fn connect(url: &str) -> Result<Self, Error>
    where
        Self: Sized,
    {
        let options = url.parse()?;
        Self::connect_with(&options).await
    }

    /// Establish a new database connection with the provided options.
    async fn connect_with(options: &Self::Options) -> Result<Self, Error>
    where
        Self: Sized,
    {
        options.connect().await
    }
}

/// Options for opening a database connection.
///
/// Options are plain configuration, so they are `Send + Sync` and can be shared by the
/// connection pools of every karmaio worker.
#[allow(async_fn_in_trait)]
pub trait ConnectOptions: 'static + Send + Sync + FromStr<Err = Error> + Debug + Clone {
    /// The connection these options open.
    type Connection: Connection<Options = Self> + ?Sized;

    /// Parse the `ConnectOptions` from a URL.
    fn from_url(url: &Url) -> Result<Self, Error>;

    /// Get a connection URL that may be used to connect to the same database as this `ConnectOptions`.
    ///
    /// ### Note: Lossy
    /// Any flags or settings which do not have a representation in the URL format will be lost.
    /// They will fall back to their default settings when the URL is parsed.
    ///
    /// The only settings guaranteed to be preserved are:
    /// * Username
    /// * Password
    /// * Hostname
    /// * Port
    /// * Database name
    /// * Unix socket or SQLite database file path
    /// * SSL mode (if applicable)
    /// * SSL CA certificate path
    /// * SSL client certificate path
    /// * SSL client key path
    ///
    /// Additional settings are driver-specific. Refer to the source of a given implementation
    /// to see which options are preserved in the URL.
    fn to_url_lossy(&self) -> Url;

    /// Establish a new database connection with the options specified by `self`.
    async fn connect(&self) -> Result<Self::Connection, Error>
    where
        Self::Connection: Sized;

    /// Log executed statements at `level`, under the `samavaya::query` `tracing` target.
    fn log_statements(self, level: LevelFilter) -> Self;

    /// Log executed statements that take longer than `duration` at `level`.
    fn log_slow_statements(self, level: LevelFilter, duration: Duration) -> Self;

    /// Entirely disables statement logging (both slow and regular).
    fn disable_statement_logging(self) -> Self {
        self.log_statements(LevelFilter::OFF)
            .log_slow_statements(LevelFilter::OFF, Duration::default())
    }
}

/// How a connection logs the statements it executes.
///
/// By default every statement is logged at `DEBUG`, and statements slower than one second at
/// `WARN`.
#[derive(Clone, Debug)]
pub struct LogSettings {
    /// The level for every statement.
    pub statements_level: LevelFilter,
    /// The level for statements slower than `slow_statements_duration`.
    pub slow_statements_level: LevelFilter,
    /// How long a statement may run before it is logged as slow.
    pub slow_statements_duration: Duration,
}

impl Default for LogSettings {
    fn default() -> Self {
        LogSettings {
            statements_level: LevelFilter::DEBUG,
            slow_statements_level: LevelFilter::WARN,
            slow_statements_duration: Duration::from_secs(1),
        }
    }
}

impl LogSettings {
    /// Sets the level for every statement.
    pub fn log_statements(&mut self, level: LevelFilter) {
        self.statements_level = level;
    }

    /// Sets the level and threshold for slow statements.
    pub fn log_slow_statements(&mut self, level: LevelFilter, duration: Duration) {
        self.slow_statements_level = level;
        self.slow_statements_duration = duration;
    }
}
