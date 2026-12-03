// Ported from SQLx: sqlx-core/src/pool/connection.rs, reworked for per-core pools.

//! Connections checked out of a pool.

use std::fmt::{self, Debug, Formatter};
use std::ops::{Deref, DerefMut};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::connection::Connection;
use crate::database::Database;
use crate::error::Error;
use crate::pool::PoolConnectionMetadata;
use crate::pool::local::{Job, LocalPool};
use crate::pool::shared::Shared;
use crate::pool::sharing::Parked;

/// A connection checked out of a [`Pool`](crate::pool::Pool).
///
/// It dereferences to the driver's connection. Dropping it returns the connection to the pool:
/// straight away if it is clean, or after the pool drains it if a query or transaction was left
/// unfinished.
///
/// It is `!Send`: a checked-out connection stays on the core that acquired it. Postgres and MySQL
/// connections never leave the core that opened them; idle SQLite connections may move to
/// another core.
pub struct PoolConnection<DB: Database> {
    live: Option<Live<DB>>,
    pool: Rc<LocalPool<DB>>,
    close_on_drop: bool,
}

/// An open connection that counts against the pool's size.
pub(super) struct Live<DB: Database> {
    pub(super) raw: DB::Connection,
    pub(super) created_at: Instant,
    guard: SizeGuard<DB>,
}

/// A connection waiting in the pool.
pub(super) struct Idle<DB: Database> {
    pub(super) live: Live<DB>,
    pub(super) idle_since: Instant,
}

/// A slot in the pool's size. Dropping it frees the slot, locally and globally.
pub(super) struct SizeGuard<DB: Database> {
    local: Weak<LocalPool<DB>>,
    shared: Arc<Shared<DB>>,
    /// `false` once the global slot has passed to a parked connection.
    owns_global: bool,
}

impl<DB: Database> SizeGuard<DB> {
    /// Takes ownership of a slot already counted by `local` and its shared budget.
    pub(super) fn new(local: &Rc<LocalPool<DB>>) -> Self {
        Self {
            local: Rc::downgrade(local),
            shared: local.shared.clone(),
            owns_global: true,
        }
    }

    /// Frees the local share of this slot and hands the global share to a parked connection.
    fn release_local(mut self) {
        if let Some(local) = std::mem::take(&mut self.local).upgrade() {
            local.connection_closed();
        }
        self.owns_global = false;
    }
}

impl<DB: Database> Drop for SizeGuard<DB> {
    fn drop(&mut self) {
        if let Some(local) = self.local.upgrade() {
            local.connection_closed();
        }
        if self.owns_global {
            self.shared.release_slot();
        }
    }
}

impl<DB: Database> Live<DB> {
    pub(super) fn new(raw: DB::Connection, guard: SizeGuard<DB>) -> Self {
        Self {
            raw,
            created_at: Instant::now(),
            guard,
        }
    }

    /// Takes a parked connection onto the core that `guard` counts it against.
    pub(super) fn adopt(parked: Parked<DB>, guard: SizeGuard<DB>) -> Idle<DB> {
        Idle {
            live: Self {
                raw: parked.raw,
                created_at: parked.created_at,
                guard,
            },
            idle_since: parked.idle_since,
        }
    }

    /// Turns this connection into a parked one, which no core counts but which keeps its slot in
    /// the global budget.
    pub(super) fn park(self) -> Parked<DB> {
        let Self { raw, created_at, guard } = self;
        guard.release_local();
        Parked {
            raw,
            created_at,
            idle_since: Instant::now(),
        }
    }

    pub(super) fn metadata(&self) -> PoolConnectionMetadata {
        PoolConnectionMetadata {
            age: self.created_at.elapsed(),
            idle_for: Duration::ZERO,
        }
    }

    /// Closes the connection gracefully, then frees its slot.
    pub(super) async fn close(self) -> Result<(), Error> {
        let Self { raw, guard, .. } = self;
        let result = raw.close().await;
        drop(guard);
        result
    }
}

impl<DB: Database> Idle<DB> {
    pub(super) fn new(live: Live<DB>) -> Self {
        Self {
            live,
            idle_since: Instant::now(),
        }
    }

    pub(super) fn metadata(&self) -> PoolConnectionMetadata {
        PoolConnectionMetadata {
            age: self.live.created_at.elapsed(),
            idle_for: self.idle_since.elapsed(),
        }
    }
}

impl<DB: Database> PoolConnection<DB> {
    pub(super) fn new(live: Live<DB>, pool: Rc<LocalPool<DB>>) -> Self {
        Self {
            live: Some(live),
            pool,
            close_on_drop: false,
        }
    }

    fn live(&self) -> &Live<DB> {
        self.live.as_ref().expect("connection used after it was released")
    }

    fn live_mut(&mut self) -> &mut Live<DB> {
        self.live.as_mut().expect("connection used after it was released")
    }

    /// Closes this connection, freeing its place in the pool.
    ///
    /// # Errors
    ///
    /// Returns the error from closing the connection gracefully. Its place is freed regardless.
    pub async fn close(mut self) -> Result<(), Error> {
        let live = self.live.take().expect("connection used after it was released");
        live.close().await
    }

    /// Closes this connection when it is dropped, instead of returning it to the pool.
    pub fn close_on_drop(&mut self) {
        self.close_on_drop = true;
    }

    /// Takes the connection out of the pool. It no longer counts against the pool's size.
    pub fn detach(mut self) -> DB::Connection {
        let live = self.live.take().expect("connection used after it was released");
        live.raw
    }

    /// Returns how long ago this connection was opened.
    pub fn age(&self) -> Duration {
        self.live().created_at.elapsed()
    }
}

impl<DB: Database> Deref for PoolConnection<DB> {
    type Target = DB::Connection;

    fn deref(&self) -> &Self::Target {
        &self.live().raw
    }
}

impl<DB: Database> DerefMut for PoolConnection<DB> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.live_mut().raw
    }
}

impl<DB: Database> AsRef<DB::Connection> for PoolConnection<DB> {
    fn as_ref(&self) -> &DB::Connection {
        self
    }
}

impl<DB: Database> AsMut<DB::Connection> for PoolConnection<DB> {
    fn as_mut(&mut self) -> &mut DB::Connection {
        self
    }
}

impl<DB: Database> Debug for PoolConnection<DB> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("PoolConnection").finish_non_exhaustive()
    }
}

impl<DB: Database> Drop for PoolConnection<DB> {
    /// Returns the connection to its core's pool. A connection that needs draining or a hook
    /// goes to the pool's maintenance task, so dropping never awaits and never spawns.
    fn drop(&mut self) {
        let Some(live) = self.live.take() else { return };

        if self.close_on_drop {
            self.pool.queue_job(Job::Close(live));
        } else if self.pool.needs_cleanup(&live) {
            self.pool.queue_job(Job::Return(live));
        } else {
            self.pool.release(live);
        }
    }
}
