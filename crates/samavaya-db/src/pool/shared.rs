//! State shared by every core's pool: the options, the global connection budget and, for
//! process-wide pools, the idle connections.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::task::Waker;

use crate::connection::Connection;
use crate::database::Database;
use crate::pool::PoolOptions;
use crate::pool::sharing::Parked;
use crate::pool::sharing::sealed::Sealed;

/// The shared idle list of `DB`'s pools; `()` for per-core pools.
pub(super) type Store<DB> = <<DB as Database>::PoolSharing as Sealed<DB>>::Store;

/// Hands out a registry slot to each pool, so a core finds its local pool by index.
static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);

/// State shared across cores. Only opening or closing a connection touches it.
pub(super) struct Shared<DB: Database> {
    /// This pool's index in each core's registry of local pools.
    pub(super) slot: usize,
    pub(super) options: PoolOptions<DB>,
    connect_options: RwLock<Arc<<DB::Connection as Connection>::Options>>,
    /// Connections open on every core, including ones being opened.
    size: AtomicUsize,
    closed: AtomicBool,
    /// Cores waiting for room under the global limit, longest-waiting first.
    waiters: Mutex<Waiters>,
    /// Idle connections any core may take, for process-wide pools.
    store: Store<DB>,
}

#[derive(Default)]
struct Waiters {
    next_id: u64,
    queue: VecDeque<(u64, Waker)>,
}

impl<DB: Database> Shared<DB> {
    pub(super) fn new(options: PoolOptions<DB>, connect_options: <DB::Connection as Connection>::Options) -> Self {
        Self {
            slot: NEXT_SLOT.fetch_add(1, Ordering::Relaxed),
            options,
            connect_options: RwLock::new(Arc::new(connect_options)),
            size: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
            waiters: Mutex::new(Waiters::default()),
            store: Store::<DB>::default(),
        }
    }

    /// Returns `true` if idle connections are shared by every core.
    pub(super) const fn is_process_wide() -> bool {
        <DB::PoolSharing as Sealed<DB>>::PROCESS_WIDE
    }

    /// Adds an idle connection to the shared list and wakes the longest-waiting core.
    pub(super) fn park(&self, parked: Parked<DB>) {
        <DB::PoolSharing as Sealed<DB>>::push(&self.store, parked);
        self.wake_next();
    }

    /// Takes the most recently parked connection.
    pub(super) fn unpark(&self) -> Option<Parked<DB>> {
        <DB::PoolSharing as Sealed<DB>>::pop(&self.store)
    }

    /// Takes the parked connections for which `expired` returns `true`.
    pub(super) fn unpark_where(&self, expired: impl FnMut(&Parked<DB>) -> bool) -> Vec<Parked<DB>> {
        <DB::PoolSharing as Sealed<DB>>::take_where(&self.store, expired)
    }

    /// Returns the number of parked connections.
    pub(super) fn num_parked(&self) -> usize {
        <DB::PoolSharing as Sealed<DB>>::len(&self.store)
    }

    /// Drops every parked connection, after the last handle to the pool is gone. Closing them
    /// gracefully needs a runtime, which the dropping thread may not have.
    pub(super) fn drop_parked(&self) {
        for parked in self.unpark_where(|_| true) {
            drop(parked);
            self.release_slot();
        }
    }

    pub(super) fn connect_options(&self) -> Arc<<DB::Connection as Connection>::Options> {
        self.connect_options
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    pub(super) fn set_connect_options(&self, options: <DB::Connection as Connection>::Options) {
        *self
            .connect_options
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = Arc::new(options);
    }

    /// Returns the connections open across every core.
    pub(super) fn size(&self) -> usize {
        self.size.load(Ordering::Acquire)
    }

    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Marks the pool closed and wakes every waiting core, so their acquires fail promptly.
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);

        let waiters = std::mem::take(&mut self.lock_waiters().queue);
        for (_, waker) in waiters {
            waker.wake();
        }
    }

    /// Reserves room for one more connection under the global limit.
    pub(super) fn try_reserve(&self) -> bool {
        let max = self.options.max_connections as usize;
        let mut size = self.size.load(Ordering::Acquire);

        // A plain CAS loop: `fetch_update` is deprecated on newer toolchains and its
        // replacement postdates the minimum Rust version.
        while size < max {
            match self
                .size
                .compare_exchange_weak(size, size + 1, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return true,
                Err(current) => size = current,
            }
        }

        false
    }

    /// Returns a reserved slot after its connection closes, waking the longest-waiting core.
    pub(super) fn release_slot(&self) {
        self.size.fetch_sub(1, Ordering::AcqRel);
        self.wake_next();
    }

    /// Wakes the longest-waiting core, if any.
    pub(super) fn wake_next(&self) {
        let next = self.lock_waiters().queue.pop_front();
        if let Some((_, waker)) = next {
            waker.wake();
        }
    }

    fn lock_waiters(&self) -> std::sync::MutexGuard<'_, Waiters> {
        // The queue holds only wakers, so it stays consistent if a holder panicked.
        self.waiters.lock().unwrap_or_else(|poison| poison.into_inner())
    }
}

/// A place in the global wait queue for one acquire that is blocked on the global limit.
///
/// When a slot frees, the longest-waiting entry is removed from the queue and woken. If the
/// acquire it belongs to then finishes without taking a slot, dropping this passes the wake-up
/// to the next waiter, so a freed slot is never left unclaimed while others wait.
pub(super) struct GlobalWait<'a, DB: Database> {
    shared: &'a Shared<DB>,
    id: Option<u64>,
    reserved: bool,
}

impl<'a, DB: Database> GlobalWait<'a, DB> {
    pub(super) fn new(shared: &'a Shared<DB>) -> Self {
        Self {
            shared,
            id: None,
            reserved: false,
        }
    }

    /// Joins the queue, or refreshes the waker if still queued.
    ///
    /// An entry that was already woken joins again at the back: the slot it was woken for
    /// went to someone else.
    pub(super) fn register(&mut self, waker: &Waker) {
        let mut waiters = self.shared.lock_waiters();

        if let Some(id) = self.id
            && let Some(entry) = waiters.queue.iter_mut().find(|(queued, _)| *queued == id)
        {
            entry.1.clone_from(waker);
            return;
        }

        let id = waiters.next_id;
        waiters.next_id += 1;
        waiters.queue.push_back((id, waker.clone()));
        self.id = Some(id);
    }

    /// Records that the acquire took a slot, so dropping this does not pass the wake-up on.
    pub(super) fn reserved(&mut self) {
        self.reserved = true;
    }
}

impl<DB: Database> Drop for GlobalWait<'_, DB> {
    fn drop(&mut self) {
        let Some(id) = self.id else { return };

        let mut waiters = self.shared.lock_waiters();
        let position = waiters.queue.iter().position(|(queued, _)| *queued == id);
        match position {
            Some(position) => {
                waiters.queue.remove(position);
            }
            // Woken for a slot it did not take: pass the wake-up on.
            None if !self.reserved => {
                drop(waiters);
                self.shared.wake_next();
            }
            None => {}
        }
    }
}
