// Ported from SQLx: sqlx-core/src/pool/options.rs, reworked for per-core pools (decision 0003).

//! Configuration for a [`Pool`].

use std::fmt::{self, Debug, Formatter};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tracing::level_filters::LevelFilter;

use crate::connection::Connection;
use crate::database::Database;
use crate::error::Error;
use crate::pool::Pool;

/// A future returned by a stored hook. Hooks run on the core that owns the connection, so the
/// future need not be `Send`.
pub(crate) type HookFuture<'c, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + 'c>>;

/// A stored hook: a shareable function returning a boxed future.
pub(crate) type Hook<C, T> = Arc<dyn for<'c> Fn(&'c mut C, PoolConnectionMetadata) -> HookFuture<'c, T> + Send + Sync>;

/// Configuration for a [`Pool`].
///
/// One `PoolOptions` configures the pools of every core. `max_connections` is the global limit
/// shared by all of them; the per-core settings, such as
/// [`min_connections`](Self::min_connections), apply to each core separately, except in a SQLite
/// pool, whose idle connections every core shares.
pub struct PoolOptions<DB: Database> {
    pub(crate) test_before_acquire: bool,
    pub(crate) test_before_acquire_after: Duration,
    pub(crate) after_connect: Option<Hook<DB::Connection, ()>>,
    pub(crate) before_acquire: Option<Hook<DB::Connection, bool>>,
    pub(crate) after_release: Option<Hook<DB::Connection, bool>>,
    pub(crate) max_connections: u32,
    pub(crate) max_connections_per_core: Option<u32>,
    pub(crate) acquire_time_level: LevelFilter,
    pub(crate) acquire_slow_level: LevelFilter,
    pub(crate) acquire_slow_threshold: Duration,
    pub(crate) acquire_timeout: Duration,
    pub(crate) min_connections: u32,
    pub(crate) max_lifetime: Option<Duration>,
    pub(crate) idle_timeout: Option<Duration>,
}

// Implemented by hand so `DB` need not be `Clone`.
impl<DB: Database> Clone for PoolOptions<DB> {
    fn clone(&self) -> Self {
        PoolOptions {
            test_before_acquire: self.test_before_acquire,
            test_before_acquire_after: self.test_before_acquire_after,
            after_connect: self.after_connect.clone(),
            before_acquire: self.before_acquire.clone(),
            after_release: self.after_release.clone(),
            max_connections: self.max_connections,
            max_connections_per_core: self.max_connections_per_core,
            acquire_time_level: self.acquire_time_level,
            acquire_slow_level: self.acquire_slow_level,
            acquire_slow_threshold: self.acquire_slow_threshold,
            acquire_timeout: self.acquire_timeout,
            min_connections: self.min_connections,
            max_lifetime: self.max_lifetime,
            idle_timeout: self.idle_timeout,
        }
    }
}

/// Metadata for the connection being processed by a [`PoolOptions`] callback.
#[derive(Debug)]
#[non_exhaustive]
pub struct PoolConnectionMetadata {
    /// The duration since the connection was first opened.
    ///
    /// For [`after_connect`][PoolOptions::after_connect], this is [`Duration::ZERO`].
    pub age: Duration,

    /// The duration that the connection spent idle in the pool.
    ///
    /// Only relevant for [`before_acquire`][PoolOptions::before_acquire].
    /// For other callbacks, this is [`Duration::ZERO`].
    pub idle_for: Duration,
}

impl<DB: Database> Default for PoolOptions<DB> {
    fn default() -> Self {
        Self::new()
    }
}

impl<DB: Database> PoolOptions<DB> {
    /// Returns a default configuration, suitable for testing or light-duty applications.
    ///
    /// Production applications will likely want to at least change
    /// [`max_connections`][Self::max_connections].
    pub fn new() -> Self {
        Self {
            after_connect: None,
            before_acquire: None,
            after_release: None,
            test_before_acquire: true,
            // A connection released this recently is almost certainly still alive, and pinging
            // it would cost a round trip on nearly every acquire.
            test_before_acquire_after: Duration::from_secs(1),
            // A production application will want to set a higher limit than this.
            max_connections: 10,
            max_connections_per_core: None,
            min_connections: 0,
            // Logging all acquires is opt-in.
            acquire_time_level: LevelFilter::OFF,
            // Default to warning, because an acquire timeout will be an error.
            acquire_slow_level: LevelFilter::WARN,
            // Fast enough to catch problems (e.g. a full pool); slow enough
            // to not flag typical time to add a new connection to a pool.
            acquire_slow_threshold: Duration::from_secs(2),
            acquire_timeout: Duration::from_secs(30),
            idle_timeout: Some(Duration::from_secs(10 * 60)),
            max_lifetime: Some(Duration::from_secs(30 * 60)),
        }
    }

    /// Sets the most connections open at once across every core.
    ///
    /// Be mindful of the connection limits for your database as well as other applications
    /// which may want to connect to the same database (or even multiple instances of the same
    /// application in high-availability deployments).
    pub fn max_connections(mut self, max: u32) -> Self {
        self.max_connections = max;
        self
    }

    /// Returns the most connections open at once across every core.
    pub fn get_max_connections(&self) -> u32 {
        self.max_connections
    }

    /// Caps the connections one core may hold, so a busy core cannot take the whole global
    /// budget.
    ///
    /// Unset by default: only [`max_connections`](Self::max_connections) applies, and idle cores
    /// give their connections back through [`idle_timeout`](Self::idle_timeout).
    pub fn max_connections_per_core(mut self, max: impl Into<Option<u32>>) -> Self {
        self.max_connections_per_core = max.into();
        self
    }

    /// Returns the per-core connection cap, if any.
    pub fn get_max_connections_per_core(&self) -> Option<u32> {
        self.max_connections_per_core
    }

    /// Sets how many connections each core keeps open once it has used the pool.
    ///
    /// Each core's maintenance task opens connections up to this number, so the total is this
    /// times the number of cores that use the pool, within
    /// [`max_connections`](Self::max_connections). Defaults to 0, so idle cores hold no
    /// connections.
    ///
    /// In a SQLite pool, whose idle connections every core shares, this is the minimum for the
    /// whole pool instead.
    pub fn min_connections(mut self, min: u32) -> Self {
        self.min_connections = min;
        self
    }

    /// Returns the connections each core keeps open.
    pub fn get_min_connections(&self) -> u32 {
        self.min_connections
    }

    /// Enables logging of time taken to acquire a connection from the pool via
    /// [`Pool::acquire()`], under the `samavaya::pool::acquire` target.
    ///
    /// If slow acquire logging is also enabled, this level is used for acquires that are not
    /// considered slow.
    pub fn acquire_time_level(mut self, level: LevelFilter) -> Self {
        self.acquire_time_level = level;
        self
    }

    /// Sets the log level for [`Pool::acquire()`] calls that take longer than
    /// [`acquire_slow_threshold`](Self::acquire_slow_threshold).
    pub fn acquire_slow_level(mut self, level: LevelFilter) -> Self {
        self.acquire_slow_level = level;
        self
    }

    /// Sets the threshold for [`Pool::acquire()`] calls to be logged as slow.
    ///
    /// Defaults to 2 seconds.
    pub fn acquire_slow_threshold(mut self, threshold: Duration) -> Self {
        self.acquire_slow_threshold = threshold;
        self
    }

    /// Returns the threshold for slow acquire logging.
    pub fn get_acquire_slow_threshold(&self) -> Duration {
        self.acquire_slow_threshold
    }

    /// Sets the longest [`Pool::acquire()`] waits before returning [`Error::PoolTimedOut`].
    ///
    /// This covers waiting for a connection to be released, opening a new one, and running
    /// [`test_before_acquire`](Self::test_before_acquire) and
    /// [`before_acquire`](Self::before_acquire). Defaults to 30 seconds.
    pub fn acquire_timeout(mut self, timeout: Duration) -> Self {
        self.acquire_timeout = timeout;
        self
    }

    /// Returns the acquire timeout.
    pub fn get_acquire_timeout(&self) -> Duration {
        self.acquire_timeout
    }

    /// Sets how long a connection may live before it is closed, on its next release or when
    /// it has been idle at a maintenance check.
    ///
    /// This bounds the memory a long-lived connection can accumulate on the server. Defaults to
    /// 30 minutes; `None` disables it.
    pub fn max_lifetime(mut self, lifetime: impl Into<Option<Duration>>) -> Self {
        self.max_lifetime = lifetime.into();
        self
    }

    /// Returns the maximum connection lifetime.
    pub fn get_max_lifetime(&self) -> Option<Duration> {
        self.max_lifetime
    }

    /// Sets how long a connection may sit idle before a maintenance check closes it.
    ///
    /// This is how an idle core returns its share of the global budget. Defaults to 10 minutes;
    /// `None` disables it.
    pub fn idle_timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.idle_timeout = timeout.into();
        self
    }

    /// Returns the idle timeout.
    pub fn get_idle_timeout(&self) -> Option<Duration> {
        self.idle_timeout
    }

    /// If `true`, an idle connection is pinged before it is handed out, and replaced if the
    /// ping fails, once it has been idle for
    /// [`test_before_acquire_after`](Self::test_before_acquire_after).
    ///
    /// Each ping costs a round trip. Defaults to `true`.
    pub fn test_before_acquire(mut self, test: bool) -> Self {
        self.test_before_acquire = test;
        self
    }

    /// Returns whether idle connections are pinged before they are handed out.
    pub fn get_test_before_acquire(&self) -> bool {
        self.test_before_acquire
    }

    /// Sets how long a connection must have been idle before
    /// [`test_before_acquire`](Self::test_before_acquire) pings it. Connections released more
    /// recently are handed out without a ping.
    ///
    /// Defaults to 1 second. [`Duration::ZERO`] pings on every acquire of an idle connection.
    pub fn test_before_acquire_after(mut self, idle: Duration) -> Self {
        self.test_before_acquire_after = idle;
        self
    }

    /// Returns how long a connection must have been idle before it is pinged.
    pub fn get_test_before_acquire_after(&self) -> Duration {
        self.test_before_acquire_after
    }

    /// Runs `callback` on every new connection before it is first handed out.
    ///
    /// If it returns an error, the connection is closed and another is opened, until
    /// the acquire timeout.
    ///
    /// ```rust,ignore
    /// let pool = PgPoolOptions::new()
    ///     .after_connect(async |conn, _meta| {
    ///         samavaya_db::raw_sql("SET application_name = 'worker'").execute(conn).await?;
    ///         Ok(())
    ///     })
    ///     .connect_lazy("postgres://localhost/app")?;
    /// ```
    pub fn after_connect<F>(mut self, callback: F) -> Self
    where
        F: AsyncFn(&mut DB::Connection, PoolConnectionMetadata) -> Result<(), Error> + Send + Sync + 'static,
    {
        self.after_connect = Some(hook(callback));
        self
    }

    /// Runs `callback` on an idle connection before it is handed out.
    ///
    /// Return `Ok(true)` to use the connection, or `Ok(false)` to close it and try another.
    /// An error closes the connection without a graceful shutdown. Runs after
    /// [`test_before_acquire`](Self::test_before_acquire), and not on newly opened connections.
    pub fn before_acquire<F>(mut self, callback: F) -> Self
    where
        F: AsyncFn(&mut DB::Connection, PoolConnectionMetadata) -> Result<bool, Error> + Send + Sync + 'static,
    {
        self.before_acquire = Some(hook(callback));
        self
    }

    /// Runs `callback` when a connection is released, before it can be reused.
    ///
    /// Return `Ok(true)` to keep the connection, or `Ok(false)` to close it. An error closes it
    /// without a graceful shutdown. This is the place to reset session state, for example with
    /// MySQL's `COM_RESET_CONNECTION`; no reset happens otherwise.
    pub fn after_release<F>(mut self, callback: F) -> Self
    where
        F: AsyncFn(&mut DB::Connection, PoolConnectionMetadata) -> Result<bool, Error> + Send + Sync + 'static,
    {
        self.after_release = Some(hook(callback));
        self
    }

    /// Creates a pool and opens one connection on this core to check the options.
    ///
    /// # Errors
    ///
    /// Returns an error if `url` cannot be parsed or the first connection cannot be opened.
    pub async fn connect(self, url: &str) -> Result<Pool<DB>, Error> {
        let options = url.parse::<<DB::Connection as Connection>::Options>()?;
        self.connect_with(options).await
    }

    /// Creates a pool and opens one connection on this core to check the options.
    ///
    /// # Errors
    ///
    /// Returns an error if the first connection cannot be opened.
    pub async fn connect_with(self, options: <DB::Connection as Connection>::Options) -> Result<Pool<DB>, Error> {
        let pool = self.connect_lazy_with(options);
        // Opening (or reusing) a connection proves the options; it is then kept idle.
        pool.acquire().await?;
        Ok(pool)
    }

    /// Creates a pool without opening any connection. Connections open on first use.
    ///
    /// # Errors
    ///
    /// Returns an error if `url` cannot be parsed.
    pub fn connect_lazy(self, url: &str) -> Result<Pool<DB>, Error> {
        let options = url.parse::<<DB::Connection as Connection>::Options>()?;
        Ok(self.connect_lazy_with(options))
    }

    /// Creates a pool without opening any connection. Connections open on first use.
    pub fn connect_lazy_with(self, options: <DB::Connection as Connection>::Options) -> Pool<DB> {
        Pool::new(self, options)
    }
}

/// Boxes an async closure into a stored hook.
fn hook<C: 'static, T: 'static, F>(callback: F) -> Hook<C, T>
where
    F: AsyncFn(&mut C, PoolConnectionMetadata) -> Result<T, Error> + Send + Sync + 'static,
{
    let callback = Arc::new(callback);
    Arc::new(move |conn: &mut C, meta| -> HookFuture<'_, T> {
        let callback = callback.clone();
        Box::pin(async move { callback(conn, meta).await })
    })
}

impl<DB: Database> Debug for PoolOptions<DB> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("PoolOptions")
            .field("max_connections", &self.max_connections)
            .field("max_connections_per_core", &self.max_connections_per_core)
            .field("min_connections", &self.min_connections)
            .field("acquire_timeout", &self.acquire_timeout)
            .field("max_lifetime", &self.max_lifetime)
            .field("idle_timeout", &self.idle_timeout)
            .field("test_before_acquire", &self.test_before_acquire)
            .field("test_before_acquire_after", &self.test_before_acquire_after)
            .finish_non_exhaustive()
    }
}
