// Ported from SQLx: sqlx-core/src/pool/mod.rs, reworked for per-core pools (decision 0003).

//! Connection pools.
//!
//! A [`Pool`] is a cheap, cloneable, `Send + Sync` handle that can live in shared application
//! state. Behind it, each karmaio worker thread has its own pool, created the first time that
//! thread uses the handle:
//!
//! - Acquiring takes this core's most recently used idle connection, opens a new one if the
//!   limits allow, or waits for one to be released, in order, up to the acquire timeout.
//! - Connections never leave the core that opened them, and the acquire and release paths use
//!   no atomics or locks.
//! - [`max_connections`](PoolOptions::max_connections) is a single budget shared by every core.
//!   A core blocked on it is woken when any core closes a connection.
//! - A released connection that still has work queued, such as a rollback or the replies of a
//!   dropped query, is drained by the pool before it is reused.
//!
//! A SQLite pool differs: its connections run on their own worker threads and cost a thread
//! each, so idle connections wait in one list that every core shares (see
//! [`Database::PoolSharing`]). A released connection goes to that
//! list and wakes whichever core has waited longest.
//!
//! ```rust,ignore
//! use samavaya_db::postgres::PgPoolOptions;
//!
//! // Create once, share across worker threads.
//! let pool = PgPoolOptions::new()
//!     .max_connections(32)
//!     .connect_lazy("postgres://postgres:postgres@localhost/app")?;
//!
//! // On any worker:
//! let count: i64 = samavaya_db::query_scalar("SELECT count(*) FROM users")
//!     .fetch_one(&pool)
//!     .await?;
//! ```

use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;

use crate::connection::Connection;
use crate::database::Database;
use crate::error::Error;
use crate::transaction::Transaction;

mod connection;
mod executor;
mod local;
mod maybe;
mod options;
mod shared;
mod sharing;

pub use connection::PoolConnection;
pub(crate) use maybe::MaybePoolConnection;
pub use options::{PoolConnectionMetadata, PoolOptions};
pub use sharing::{PerCore, ProcessWide, Sharing, Unpooled};

use local::LocalPool;
use shared::Shared;

/// A pool of database connections, one per karmaio worker thread.
///
/// See the [module documentation](self).
pub struct Pool<DB: Database>(Arc<Handle<DB>>);

/// The shared state behind every clone of a [`Pool`]. Dropping the last clone closes the pool.
struct Handle<DB: Database> {
    shared: Arc<Shared<DB>>,
}

impl<DB: Database> Drop for Handle<DB> {
    fn drop(&mut self) {
        self.shared.close();
        self.shared.drop_parked();
    }
}

impl<DB: Database> Pool<DB> {
    pub(crate) fn new(options: PoolOptions<DB>, connect_options: <DB::Connection as Connection>::Options) -> Self {
        const {
            assert!(
                <DB::PoolSharing as sharing::sealed::Sealed<DB>>::POOLABLE,
                "this database has no `Pool`: for `Any`, use `AnyPool`, which keeps each backend's own pool"
            );
        }
        Self(Arc::new(Handle {
            shared: Arc::new(Shared::new(options, connect_options)),
        }))
    }

    /// Creates a pool with default options and opens one connection to check the URL.
    ///
    /// # Errors
    ///
    /// Returns an error if `url` cannot be parsed or the connection cannot be opened.
    pub async fn connect(url: &str) -> Result<Self, Error> {
        PoolOptions::new().connect(url).await
    }

    /// Creates a pool with default options and opens one connection to check them.
    ///
    /// # Errors
    ///
    /// Returns an error if the connection cannot be opened.
    pub async fn connect_with(options: <DB::Connection as Connection>::Options) -> Result<Self, Error> {
        PoolOptions::new().connect_with(options).await
    }

    /// Creates a pool with default options without opening any connection.
    ///
    /// # Errors
    ///
    /// Returns an error if `url` cannot be parsed.
    pub fn connect_lazy(url: &str) -> Result<Self, Error> {
        PoolOptions::new().connect_lazy(url)
    }

    /// Creates a pool with default options without opening any connection.
    pub fn connect_lazy_with(options: <DB::Connection as Connection>::Options) -> Self {
        PoolOptions::new().connect_lazy_with(options)
    }

    fn shared(&self) -> &Arc<Shared<DB>> {
        &self.0.shared
    }

    fn local(&self) -> std::rc::Rc<LocalPool<DB>> {
        LocalPool::get(self.shared())
    }

    /// Acquires a connection on the current core.
    ///
    /// Takes the most recently used idle connection, opens a new one if the limits allow, or
    /// waits for one to be released.
    ///
    /// # Errors
    ///
    /// Returns [`Error::PoolTimedOut`] after [`acquire_timeout`](PoolOptions::acquire_timeout),
    /// [`Error::PoolClosed`] if the pool is closed, or the error from opening a connection.
    ///
    /// # Panics
    ///
    /// Panics outside a karmaio runtime.
    pub async fn acquire(&self) -> Result<PoolConnection<DB>, Error> {
        let local = self.local();
        let live = local.acquire().await?;
        Ok(PoolConnection::new(live, local))
    }

    /// Acquires a connection and begins a transaction on it.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`acquire`](Self::acquire), or the error from beginning the
    /// transaction.
    pub async fn begin(&self) -> Result<Transaction<'static, DB>, Error> {
        Transaction::begin(self.acquire().await?, None).await
    }

    /// Acquires a connection and begins a transaction on it with a custom statement, such as
    /// `BEGIN IMMEDIATE`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`acquire`](Self::acquire), or the error from beginning the
    /// transaction.
    pub async fn begin_with(
        &self,
        statement: impl crate::sql_str::SqlSafeStr,
    ) -> Result<Transaction<'static, DB>, Error> {
        Transaction::begin(self.acquire().await?, Some(statement.into_sql_str())).await
    }

    /// Closes the pool, for every thread that uses it, not only the calling one.
    ///
    /// Acquires on every core fail with [`Error::PoolClosed`] from now on, so close a pool once
    /// nothing needs it, such as at process shutdown: closing it as one worker thread stops fails
    /// the queries of the others. This core's idle
    /// connections, and the shared ones of a SQLite pool, are closed now; other cores close
    /// theirs within a few seconds, and checked-out connections close when they are released.
    ///
    /// Dropping the last clone of the pool closes it too.
    pub fn close(&self) {
        self.shared().close();
        match LocalPool::try_get(self.shared()) {
            Some(local) => local.close_idle(),
            // Outside a runtime, or on a thread that never used the pool: shared idle
            // connections cannot be closed gracefully here, so they are dropped.
            None => self.shared().drop_parked(),
        }
    }

    /// Returns `true` if the pool is closed.
    pub fn is_closed(&self) -> bool {
        self.shared().is_closed()
    }

    /// Returns the connections open across every core, including ones being opened.
    pub fn size(&self) -> usize {
        self.shared().size()
    }

    /// Returns the connections this core holds, including ones being opened.
    pub fn local_size(&self) -> usize {
        LocalPool::try_get(self.shared()).map_or(0, |local| local.size())
    }

    /// Returns the idle connections this core can take: its own, or for a SQLite pool, the ones
    /// every core shares.
    pub fn num_idle(&self) -> usize {
        if Shared::<DB>::is_process_wide() {
            return self.shared().num_parked();
        }
        LocalPool::try_get(self.shared()).map_or(0, |local| local.num_idle())
    }

    /// Returns the options connections are opened with.
    pub fn connect_options(&self) -> Arc<<DB::Connection as Connection>::Options> {
        self.shared().connect_options()
    }

    /// Changes the options new connections are opened with, for example to rotate a password.
    /// Open connections are unaffected.
    pub fn set_connect_options(&self, options: <DB::Connection as Connection>::Options) {
        self.shared().set_connect_options(options);
    }

    /// Returns the pool's options.
    pub fn options(&self) -> &PoolOptions<DB> {
        &self.shared().options
    }
}

impl<DB: Database> Clone for Pool<DB> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<DB: Database> Debug for Pool<DB> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pool")
            .field("size", &self.size())
            .field("is_closed", &self.is_closed())
            .field("options", self.options())
            .finish_non_exhaustive()
    }
}
