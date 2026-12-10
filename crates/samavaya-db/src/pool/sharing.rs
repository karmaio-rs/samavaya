//! How a pool shares idle connections between cores (decision 0003).

use std::sync::Mutex;
use std::time::Instant;

use crate::database::Database;

/// How a [`Pool`](super::Pool) shares idle connections between threads, chosen by each driver
/// through [`Database::PoolSharing`].
///
/// This trait is sealed: it is implemented only by [`PerCore`] and [`ProcessWide`].
pub trait Sharing<DB: Database>: sealed::Sealed<DB> {}

/// Each core keeps its own idle connections, which never leave it. Used by Postgres and MySQL,
/// whose connections are bound to the core's I/O driver.
#[derive(Debug)]
pub enum PerCore {}

/// Idle connections wait in one list shared by every core, and any core can take them. Used by
/// SQLite, whose connections talk to their own worker threads and cost a thread each, so
/// splitting them per core would multiply threads.
#[derive(Debug)]
pub enum ProcessWide {}

/// For a database that is not pooled through [`Pool`](crate::pool::Pool): the run-time
/// [`Any`](crate::any::Any) backend, whose [`AnyPool`](crate::any::AnyPool) wraps each backend's
/// own pool instead. Building a `Pool` of such a database fails to compile.
#[derive(Debug)]
pub enum Unpooled {}

impl<DB: Database> Sharing<DB> for PerCore {}

impl<DB: Database> Sharing<DB> for ProcessWide where DB::Connection: Send {}

impl<DB: Database> Sharing<DB> for Unpooled {}

/// An idle connection in the shared list. It owns one slot of the global budget, but no core's.
pub struct Parked<DB: Database> {
    pub(super) raw: DB::Connection,
    pub(super) created_at: Instant,
    pub(super) idle_since: Instant,
}

pub(super) mod sealed {
    use super::{Database, Mutex, Parked, PerCore, ProcessWide, Unpooled};

    /// The shared idle list, if the pool has one.
    pub trait Sealed<DB: Database> {
        /// `true` if idle connections go to the shared list instead of the core's own.
        const PROCESS_WIDE: bool;

        /// Whether a `Pool` of the database may be built.
        const POOLABLE: bool = true;

        /// The shared idle list, part of the pool's cross-core state.
        type Store: Send + Sync + Default;

        /// Adds an idle connection to the shared list.
        fn push(store: &Self::Store, parked: Parked<DB>);

        /// Takes the most recently parked connection.
        fn pop(store: &Self::Store) -> Option<Parked<DB>>;

        /// Takes every connection for which `expired` returns `true`.
        fn take_where(store: &Self::Store, expired: impl FnMut(&Parked<DB>) -> bool) -> Vec<Parked<DB>>;

        /// Returns the number of connections in the shared list.
        fn len(store: &Self::Store) -> usize;
    }

    impl<DB: Database> Sealed<DB> for PerCore {
        const PROCESS_WIDE: bool = false;

        type Store = ();

        fn push(_: &(), _: Parked<DB>) {
            unreachable!("per-core pools keep idle connections on their core")
        }

        fn pop(_: &()) -> Option<Parked<DB>> {
            None
        }

        fn take_where(_: &(), _: impl FnMut(&Parked<DB>) -> bool) -> Vec<Parked<DB>> {
            Vec::new()
        }

        fn len(_: &()) -> usize {
            0
        }
    }

    impl<DB: Database> Sealed<DB> for ProcessWide
    where
        DB::Connection: Send,
    {
        const PROCESS_WIDE: bool = true;

        // Connections are `Send`, so the list may be shared between threads.
        type Store = Mutex<Vec<Parked<DB>>>;

        fn push(store: &Self::Store, parked: Parked<DB>) {
            lock(store).push(parked);
        }

        fn pop(store: &Self::Store) -> Option<Parked<DB>> {
            lock(store).pop()
        }

        fn take_where(store: &Self::Store, mut expired: impl FnMut(&Parked<DB>) -> bool) -> Vec<Parked<DB>> {
            let mut list = lock(store);
            let (taken, kept) = std::mem::take(&mut *list)
                .into_iter()
                .partition(|parked| expired(parked));
            *list = kept;
            taken
        }

        fn len(store: &Self::Store) -> usize {
            lock(store).len()
        }
    }

    impl<DB: Database> Sealed<DB> for Unpooled {
        const PROCESS_WIDE: bool = false;

        const POOLABLE: bool = false;

        type Store = ();

        fn push(_: &(), _: Parked<DB>) {
            unreachable!("a pool of an unpooled database cannot be built")
        }

        fn pop(_: &()) -> Option<Parked<DB>> {
            None
        }

        fn take_where(_: &(), _: impl FnMut(&Parked<DB>) -> bool) -> Vec<Parked<DB>> {
            Vec::new()
        }

        fn len(_: &()) -> usize {
            0
        }
    }

    fn lock<T>(store: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        // The list holds whole connections only, so it stays consistent if a holder panicked.
        store.lock().unwrap_or_else(|poison| poison.into_inner())
    }
}
