//! Pools for the run-time backend: each backend's own pool behind one type.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::time::Duration;

use crate::Either;
use karmaio::stream::Stream;
use tracing::level_filters::LevelFilter;

use crate::acquire::Acquire;
use crate::any::connection::{AnyConnectionKind, Handle};
use crate::any::{Any, AnyConnectOptions, AnyConnection, AnyKind, AnyQueryResult, AnyRow, AnyStatement, AnyTypeInfo};
use crate::connection::Connection;
use crate::database::Database;
use crate::error::Error;
use crate::executor::{Execute, Executor};
#[cfg(feature = "mysql")]
use crate::mysql::MySql;
use crate::pool::{MaybePoolConnection, Pool, PoolOptions};
#[cfg(feature = "postgres")]
use crate::postgres::Postgres;
use crate::sql_str::{SqlSafeStr, SqlStr};
#[cfg(feature = "_sqlite")]
use crate::sqlite::Sqlite;
use crate::stream::{TryAsyncStream, try_stream};
use crate::transaction::Transaction;

/// A pool of connections to whichever backend its URL selects.
///
/// It wraps that backend's own [`Pool`], so Postgres and MySQL connections are pooled per core
/// and SQLite connections process-wide, as with a concrete pool ([decision 0003]). A `Pool<Any>`
/// does not exist for that reason:
///
/// ```compile_fail
/// let _ = samavaya_db::Pool::<samavaya_db::any::Any>::connect_lazy("sqlite::memory:");
/// ```
///
/// Hooks (`after_connect`, `before_acquire`, `after_release`) take the backend's own connection:
/// configure them on that backend's [`PoolOptions`] and convert the pool with `From`.
///
/// [decision 0003]: https://github.com/karmaio-rs/samavaya/blob/main/docs/decisions/0003-connection-pool.md
#[derive(Clone)]
pub struct AnyPool {
    inner: AnyPoolKind,
}

#[derive(Clone)]
enum AnyPoolKind {
    #[cfg(feature = "postgres")]
    Postgres(Pool<Postgres>),
    #[cfg(feature = "mysql")]
    MySql(Pool<MySql>),
    #[cfg(feature = "_sqlite")]
    Sqlite(Pool<Sqlite>),
}

impl fmt::Debug for AnyPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyPool")
            .field("kind", &self.kind())
            .field("size", &self.size())
            .field("is_closed", &self.is_closed())
            .finish()
    }
}

impl AnyPool {
    /// Creates a pool with default options and opens one connection on this core to check them.
    ///
    /// # Errors
    ///
    /// Returns an error if `url` cannot be parsed, no enabled backend handles its scheme, or the
    /// first connection cannot be opened.
    pub async fn connect(url: &str) -> Result<Self, Error> {
        AnyPoolOptions::new().connect(url).await
    }

    /// Creates a pool with default options and opens one connection on this core to check them.
    ///
    /// # Errors
    ///
    /// Returns an error if the first connection cannot be opened.
    pub async fn connect_with(options: AnyConnectOptions) -> Result<Self, Error> {
        AnyPoolOptions::new().connect_with(options).await
    }

    /// Creates a pool with default options without opening any connection.
    ///
    /// # Errors
    ///
    /// Returns an error if `url` cannot be parsed or no enabled backend handles its scheme.
    pub fn connect_lazy(url: &str) -> Result<Self, Error> {
        AnyPoolOptions::new().connect_lazy(url)
    }

    /// Creates a pool with default options without opening any connection.
    pub fn connect_lazy_with(options: AnyConnectOptions) -> Self {
        AnyPoolOptions::new().connect_lazy_with(options)
    }

    /// The backend this pool connects to.
    pub fn kind(&self) -> AnyKind {
        match self.inner {
            #[cfg(feature = "postgres")]
            AnyPoolKind::Postgres(_) => AnyKind::Postgres,
            #[cfg(feature = "mysql")]
            AnyPoolKind::MySql(_) => AnyKind::MySql,
            #[cfg(feature = "_sqlite")]
            AnyPoolKind::Sqlite(_) => AnyKind::Sqlite,
        }
    }

    /// Checks a connection out of the backend's pool, waiting up to its acquire timeout.
    ///
    /// # Errors
    ///
    /// As [`Pool::acquire`].
    pub async fn acquire(&self) -> Result<AnyPoolConnection, Error> {
        let inner = match &self.inner {
            #[cfg(feature = "postgres")]
            AnyPoolKind::Postgres(p) => AnyConnectionKind::Postgres(Handle::Pooled(p.acquire().await?)),
            #[cfg(feature = "mysql")]
            AnyPoolKind::MySql(p) => AnyConnectionKind::MySql(Handle::Pooled(p.acquire().await?)),
            #[cfg(feature = "_sqlite")]
            AnyPoolKind::Sqlite(p) => AnyConnectionKind::Sqlite(Handle::Pooled(p.acquire().await?)),
        };
        Ok(AnyPoolConnection(AnyConnection { inner }))
    }

    /// Begins a transaction on a pooled connection, which goes back to the pool when the
    /// transaction ends.
    ///
    /// # Errors
    ///
    /// As [`Pool::begin`].
    pub async fn begin(&self) -> Result<Transaction<'static, Any>, Error> {
        Transaction::begin(MaybePoolConnection::Owned(self.acquire().await?.0), None).await
    }

    /// Begins a transaction with a custom `BEGIN` statement.
    ///
    /// # Errors
    ///
    /// As [`Pool::begin_with`].
    pub async fn begin_with(&self, statement: impl SqlSafeStr) -> Result<Transaction<'static, Any>, Error> {
        Transaction::begin(
            MaybePoolConnection::Owned(self.acquire().await?.0),
            Some(statement.into_sql_str()),
        )
        .await
    }

    /// Closes the pool: see [`Pool::close`].
    pub fn close(&self) {
        dispatch!(&self.inner, AnyPoolKind, p => p.close())
    }

    /// Whether [`close`](Self::close) was called.
    pub fn is_closed(&self) -> bool {
        dispatch!(&self.inner, AnyPoolKind, p => p.is_closed())
    }

    /// The connections open across every core.
    pub fn size(&self) -> usize {
        dispatch!(&self.inner, AnyPoolKind, p => p.size())
    }

    /// The connections open on this core.
    pub fn local_size(&self) -> usize {
        dispatch!(&self.inner, AnyPoolKind, p => p.local_size())
    }

    /// The idle connections this core can hand out.
    pub fn num_idle(&self) -> usize {
        dispatch!(&self.inner, AnyPoolKind, p => p.num_idle())
    }

    /// The Postgres pool inside, if this is one.
    #[cfg(feature = "postgres")]
    pub fn as_postgres(&self) -> Option<&Pool<Postgres>> {
        #[allow(irrefutable_let_patterns, reason = "irrefutable when only Postgres is enabled")]
        if let AnyPoolKind::Postgres(p) = &self.inner {
            Some(p)
        } else {
            None
        }
    }

    /// The MySQL pool inside, if this is one.
    #[cfg(feature = "mysql")]
    pub fn as_mysql(&self) -> Option<&Pool<MySql>> {
        #[allow(irrefutable_let_patterns, reason = "irrefutable when only MySQL is enabled")]
        if let AnyPoolKind::MySql(p) = &self.inner {
            Some(p)
        } else {
            None
        }
    }

    /// The SQLite pool inside, if this is one.
    #[cfg(feature = "_sqlite")]
    pub fn as_sqlite(&self) -> Option<&Pool<Sqlite>> {
        #[allow(irrefutable_let_patterns, reason = "irrefutable when only SQLite is enabled")]
        if let AnyPoolKind::Sqlite(p) = &self.inner {
            Some(p)
        } else {
            None
        }
    }
}

#[cfg(feature = "postgres")]
impl From<Pool<Postgres>> for AnyPool {
    fn from(pool: Pool<Postgres>) -> Self {
        Self {
            inner: AnyPoolKind::Postgres(pool),
        }
    }
}

#[cfg(feature = "mysql")]
impl From<Pool<MySql>> for AnyPool {
    fn from(pool: Pool<MySql>) -> Self {
        Self {
            inner: AnyPoolKind::MySql(pool),
        }
    }
}

#[cfg(feature = "_sqlite")]
impl From<Pool<Sqlite>> for AnyPool {
    fn from(pool: Pool<Sqlite>) -> Self {
        Self {
            inner: AnyPoolKind::Sqlite(pool),
        }
    }
}

/// A connection checked out of an [`AnyPool`]. It goes back to the pool when dropped.
#[derive(Debug)]
pub struct AnyPoolConnection(AnyConnection);

impl AnyPoolConnection {
    /// Closes the connection instead of returning it to the pool.
    ///
    /// # Errors
    ///
    /// Returns an error if closing gracefully fails.
    pub async fn close(self) -> Result<(), Error> {
        self.0.close().await
    }
}

impl Deref for AnyPoolConnection {
    type Target = AnyConnection;

    fn deref(&self) -> &AnyConnection {
        &self.0
    }
}

impl DerefMut for AnyPoolConnection {
    fn deref_mut(&mut self) -> &mut AnyConnection {
        &mut self.0
    }
}

impl AsMut<AnyConnection> for AnyPoolConnection {
    fn as_mut(&mut self) -> &mut AnyConnection {
        &mut self.0
    }
}

impl<'p> Executor<'p> for &'_ AnyPool {
    type Database = Any;

    fn fetch_many<'q, E>(self, query: E) -> impl Stream<Item = Result<Either<AnyQueryResult, AnyRow>, Error>>
    where
        E: 'q + Execute<'q, Any>,
    {
        let pool = self.clone();

        // The stream borrows nothing but `query`.
        let stream: TryAsyncStream<'q, _> = try_stream! {
            let mut conn = pool.acquire().await?;
            let mut s = conn.fetch_many(query);

            while let Some(v) = s.next().await.transpose()? {
                r#yield!(v);
            }

            Ok(())
        };
        stream
    }

    async fn fetch_optional<'q, E>(self, query: E) -> Result<Option<AnyRow>, Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        self.acquire().await?.fetch_optional(query).await
    }

    async fn prepare_with(self, sql: SqlStr, parameters: &[AnyTypeInfo]) -> Result<AnyStatement, Error> {
        self.acquire().await?.prepare_with(sql, parameters).await
    }
}

impl<'a> Acquire<'a> for &'_ AnyPool {
    type Database = Any;

    type Connection = AnyPoolConnection;

    async fn acquire(self) -> Result<AnyPoolConnection, Error> {
        AnyPool::acquire(self).await
    }

    async fn begin(self) -> Result<Transaction<'a, Any>, Error> {
        Transaction::begin(MaybePoolConnection::Owned(AnyPool::acquire(self).await?.0), None).await
    }
}

/// Options for an [`AnyPool`]: [`PoolOptions`] without the hooks, applied to the backend's pool.
///
/// Settings left alone keep [`PoolOptions`]' defaults.
#[derive(Debug, Clone, Default)]
pub struct AnyPoolOptions {
    test_before_acquire: Option<bool>,
    test_before_acquire_after: Option<Duration>,
    max_connections: Option<u32>,
    max_connections_per_core: Option<Option<u32>>,
    min_connections: Option<u32>,
    acquire_time_level: Option<LevelFilter>,
    acquire_slow_level: Option<LevelFilter>,
    acquire_slow_threshold: Option<Duration>,
    acquire_timeout: Option<Duration>,
    max_lifetime: Option<Option<Duration>>,
    idle_timeout: Option<Option<Duration>>,
}

impl AnyPoolOptions {
    /// Options with [`PoolOptions`]' defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// See [`PoolOptions::max_connections`].
    pub fn max_connections(mut self, max: u32) -> Self {
        self.max_connections = Some(max);
        self
    }

    /// See [`PoolOptions::max_connections_per_core`].
    pub fn max_connections_per_core(mut self, max: impl Into<Option<u32>>) -> Self {
        self.max_connections_per_core = Some(max.into());
        self
    }

    /// See [`PoolOptions::min_connections`].
    pub fn min_connections(mut self, min: u32) -> Self {
        self.min_connections = Some(min);
        self
    }

    /// See [`PoolOptions::acquire_time_level`].
    pub fn acquire_time_level(mut self, level: LevelFilter) -> Self {
        self.acquire_time_level = Some(level);
        self
    }

    /// See [`PoolOptions::acquire_slow_level`].
    pub fn acquire_slow_level(mut self, level: LevelFilter) -> Self {
        self.acquire_slow_level = Some(level);
        self
    }

    /// See [`PoolOptions::acquire_slow_threshold`].
    pub fn acquire_slow_threshold(mut self, threshold: Duration) -> Self {
        self.acquire_slow_threshold = Some(threshold);
        self
    }

    /// See [`PoolOptions::acquire_timeout`].
    pub fn acquire_timeout(mut self, timeout: Duration) -> Self {
        self.acquire_timeout = Some(timeout);
        self
    }

    /// See [`PoolOptions::max_lifetime`].
    pub fn max_lifetime(mut self, lifetime: impl Into<Option<Duration>>) -> Self {
        self.max_lifetime = Some(lifetime.into());
        self
    }

    /// See [`PoolOptions::idle_timeout`].
    pub fn idle_timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.idle_timeout = Some(timeout.into());
        self
    }

    /// See [`PoolOptions::test_before_acquire`].
    pub fn test_before_acquire(mut self, test: bool) -> Self {
        self.test_before_acquire = Some(test);
        self
    }

    /// See [`PoolOptions::test_before_acquire_after`].
    pub fn test_before_acquire_after(mut self, idle: Duration) -> Self {
        self.test_before_acquire_after = Some(idle);
        self
    }

    /// Creates a pool and opens one connection on this core to check the options.
    ///
    /// # Errors
    ///
    /// Returns an error if `url` cannot be parsed, no enabled backend handles its scheme, or the
    /// first connection cannot be opened.
    pub async fn connect(self, url: &str) -> Result<AnyPool, Error> {
        self.connect_with(url.parse()?).await
    }

    /// Creates a pool and opens one connection on this core to check the options.
    ///
    /// # Errors
    ///
    /// Returns an error if the first connection cannot be opened.
    pub async fn connect_with(self, options: AnyConnectOptions) -> Result<AnyPool, Error> {
        let pool = self.connect_lazy_with(options);
        // Opening (or reusing) a connection proves the options; it is then kept idle.
        pool.acquire().await?;
        Ok(pool)
    }

    /// Creates a pool without opening any connection. Connections open on first use.
    ///
    /// # Errors
    ///
    /// Returns an error if `url` cannot be parsed or no enabled backend handles its scheme.
    pub fn connect_lazy(self, url: &str) -> Result<AnyPool, Error> {
        Ok(self.connect_lazy_with(url.parse()?))
    }

    /// Creates a pool without opening any connection. Connections open on first use.
    pub fn connect_lazy_with(self, options: AnyConnectOptions) -> AnyPool {
        let inner = match options {
            #[cfg(feature = "postgres")]
            AnyConnectOptions::Postgres(o) => {
                AnyPoolKind::Postgres(self.apply(PoolOptions::new()).connect_lazy_with(o))
            }
            #[cfg(feature = "mysql")]
            AnyConnectOptions::MySql(o) => AnyPoolKind::MySql(self.apply(PoolOptions::new()).connect_lazy_with(o)),
            #[cfg(feature = "_sqlite")]
            AnyConnectOptions::Sqlite(o) => AnyPoolKind::Sqlite(self.apply(PoolOptions::new()).connect_lazy_with(o)),
        };
        AnyPool { inner }
    }

    /// Applies the settings that were changed to a backend's options.
    fn apply<DB: Database>(&self, mut options: PoolOptions<DB>) -> PoolOptions<DB> {
        if let Some(v) = self.test_before_acquire {
            options = options.test_before_acquire(v);
        }
        if let Some(v) = self.test_before_acquire_after {
            options = options.test_before_acquire_after(v);
        }
        if let Some(v) = self.max_connections {
            options = options.max_connections(v);
        }
        if let Some(v) = self.max_connections_per_core {
            options = options.max_connections_per_core(v);
        }
        if let Some(v) = self.min_connections {
            options = options.min_connections(v);
        }
        if let Some(v) = self.acquire_time_level {
            options = options.acquire_time_level(v);
        }
        if let Some(v) = self.acquire_slow_level {
            options = options.acquire_slow_level(v);
        }
        if let Some(v) = self.acquire_slow_threshold {
            options = options.acquire_slow_threshold(v);
        }
        if let Some(v) = self.acquire_timeout {
            options = options.acquire_timeout(v);
        }
        if let Some(v) = self.max_lifetime {
            options = options.max_lifetime(v);
        }
        if let Some(v) = self.idle_timeout {
            options = options.idle_timeout(v);
        }
        options
    }
}
