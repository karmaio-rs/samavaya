//! A core's own pool: idle connections and waiting acquires, with no synchronisation.
//!
//! In a process-wide pool (SQLite), idle connections wait in [`Shared`]'s list instead, so any
//! core can take them; each core still keeps its own waiters, jobs and maintenance task.
//!
//! Each thread keeps a registry of its local pools, indexed by [`Shared::slot`]. A local pool is
//! created on first use and registered together with a maintenance task spawned on the current
//! runtime. The task owns the registration: when the runtime drops its tasks, the local pool is
//! unregistered, so connections bound to one runtime's driver are never handed to another.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::cmp;
use std::collections::VecDeque;
use std::future::poll_fn;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

use karmaio::runtime::spawn_local;
use karmaio::time::{sleep, timeout, timeout_at};

use crate::connection::{ConnectOptions, Connection};
use crate::database::Database;
use crate::error::Error;
use crate::logger::{dynamic_enabled, dynamic_event};
use crate::pool::PoolConnectionMetadata;
use crate::pool::connection::{Idle, Live, SizeGuard};
use crate::pool::shared::{GlobalWait, Shared};
use crate::pool::sharing::Parked;

thread_local! {
    /// This thread's local pools, indexed by [`Shared::slot`].
    static REGISTRY: RefCell<Vec<Option<Rc<dyn Any>>>> = const { RefCell::new(Vec::new()) };
}

/// The longest the maintenance task sleeps, so it notices a closed pool promptly.
const MAX_MAINTENANCE_PERIOD: Duration = Duration::from_secs(5);

/// A core's pool.
pub(super) struct LocalPool<DB: Database> {
    pub(super) shared: Arc<Shared<DB>>,
    state: RefCell<State<DB>>,
    /// Connections waiting for the maintenance task to clean or close them.
    jobs: RefCell<VecDeque<Job<DB>>>,
    /// Wakes the maintenance task when a job is queued.
    jobs_waker: Cell<Option<Waker>>,
}

struct State<DB: Database> {
    /// Idle connections, most recently released last.
    idle: Vec<Idle<DB>>,
    /// Connections this core holds, including ones being opened.
    size: usize,
    /// Waiting acquires, longest-waiting first.
    waiters: VecDeque<Rc<Waiter<DB>>>,
}

/// Work deferred to the maintenance task, which runs inside the runtime.
pub(super) enum Job<DB: Database> {
    /// Drain a released connection, run `after_release`, then pool or close it.
    Return(Live<DB>),
    /// Close a connection gracefully.
    Close(Live<DB>),
}

/// An acquire waiting for a connection.
struct Waiter<DB: Database> {
    /// A connection handed over by a release.
    granted: Cell<Option<Idle<DB>>>,
    waker: Cell<Option<Waker>>,
}

/// What an acquire does next.
enum Step<DB: Database> {
    /// Check and use an idle connection.
    Idle(Idle<DB>),
    /// Open a new connection in the reserved slot.
    Open(SizeGuard<DB>),
}

/// Why an acquire cannot take a step yet.
enum Blocked {
    /// This core is at its connection cap.
    Local,
    /// Every core together is at the global limit.
    Global,
}

impl<DB: Database> LocalPool<DB> {
    /// Returns this thread's local pool for `shared`, if it has one.
    pub(super) fn try_get(shared: &Arc<Shared<DB>>) -> Option<Rc<Self>> {
        let existing = REGISTRY
            .try_with(|registry| registry.borrow().get(shared.slot).cloned().flatten())
            .ok()
            .flatten()?;
        Some(
            existing
                .downcast()
                .unwrap_or_else(|_| unreachable!("pool slots are unique per pool")),
        )
    }

    /// Returns this thread's local pool for `shared`, creating it on first use.
    ///
    /// # Panics
    ///
    /// Panics outside a karmaio runtime, when the local pool does not exist yet.
    pub(super) fn get(shared: &Arc<Shared<DB>>) -> Rc<Self> {
        let slot = shared.slot;

        if let Some(pool) = Self::try_get(shared) {
            return pool;
        }

        let pool = Rc::new(Self {
            shared: shared.clone(),
            state: RefCell::new(State {
                idle: Vec::new(),
                size: 0,
                waiters: VecDeque::new(),
            }),
            jobs: RefCell::new(VecDeque::new()),
            jobs_waker: Cell::new(None),
        });

        REGISTRY.with_borrow_mut(|registry| {
            if registry.len() <= slot {
                registry.resize_with(slot + 1, || None);
            }
            registry[slot] = Some(pool.clone() as Rc<dyn Any>);
        });

        // The registration is created here, not inside the task, so it is dropped with the task
        // even if the runtime ends before the task first runs.
        spawn_local(maintain(Rc::downgrade(&pool), Registration { slot }));
        pool
    }

    /// Returns the connections idle on this core.
    pub(super) fn num_idle(&self) -> usize {
        self.state.borrow().idle.len()
    }

    /// Returns the connections this core holds.
    pub(super) fn size(&self) -> usize {
        self.state.borrow().size
    }

    /// Acquires a connection: an idle one, a new one, or the next one released.
    pub(super) async fn acquire(self: &Rc<Self>) -> Result<Live<DB>, Error> {
        if self.shared.is_closed() {
            return Err(Error::PoolClosed);
        }

        let started = Instant::now();
        let deadline = started + self.shared.options.acquire_timeout;

        let live = timeout_at(deadline, async {
            loop {
                match self.next_step().await? {
                    Step::Idle(idle) => {
                        if let Some(live) = self.check_idle(idle).await {
                            return Ok(live);
                        }
                    }
                    Step::Open(guard) => return self.connect(deadline, guard).await,
                }
            }
        })
        .await
        .map_err(|_| Error::PoolTimedOut)??;

        self.log_acquire(started.elapsed());
        Ok(live)
    }

    /// Waits until an idle connection, a released one, or room for a new one is available.
    async fn next_step(self: &Rc<Self>) -> Result<Step<DB>, Error> {
        let mut global = GlobalWait::new(&self.shared);
        let mut waiting: Option<WaiterGuard<'_, DB>> = None;

        poll_fn(|cx| {
            if self.shared.is_closed() {
                return Poll::Ready(Err(Error::PoolClosed));
            }

            if let Some(idle) = waiting.as_ref().and_then(|guard| guard.waiter.granted.take()) {
                return Poll::Ready(Ok(Step::Idle(idle)));
            }

            // Acquires are served in order: only the longest-waiting one, or a new one when
            // nobody is waiting, may take an idle connection or open a new one.
            let first = match &waiting {
                Some(guard) => self.is_first(&guard.waiter),
                None => self.state.borrow().waiters.is_empty(),
            };

            if first {
                match self.try_step() {
                    Ok(step) => {
                        if matches!(step, Step::Open(_)) {
                            global.reserved();
                        }
                        return Poll::Ready(Ok(step));
                    }
                    Err(Blocked::Global) => global.register(cx.waker()),
                    Err(Blocked::Local) => {}
                }
            }

            waiting
                .get_or_insert_with(|| WaiterGuard::enqueue(self))
                .waiter
                .waker
                .set(Some(cx.waker().clone()));
            Poll::Pending
        })
        .await
    }

    fn is_first(&self, waiter: &Rc<Waiter<DB>>) -> bool {
        self.state
            .borrow()
            .waiters
            .front()
            .is_some_and(|first| Rc::ptr_eq(first, waiter))
    }

    /// Takes an idle connection, or reserves room for a new one.
    fn try_step(self: &Rc<Self>) -> Result<Step<DB>, Blocked> {
        loop {
            let Some(idle) = self.pop_idle()? else {
                break;
            };

            if self.is_expired(&idle.live) || self.is_idle_too_long(&idle) {
                self.queue_job(Job::Close(idle.live));
                continue;
            }

            return Ok(Step::Idle(idle));
        }

        self.reserve().map(Step::Open)
    }

    /// Takes the most recently released idle connection: this core's own, or one from the shared
    /// list of a process-wide pool.
    fn pop_idle(self: &Rc<Self>) -> Result<Option<Idle<DB>>, Blocked> {
        if !Shared::<DB>::is_process_wide() {
            return Ok(self.state.borrow_mut().idle.pop());
        }

        if self.at_local_cap() {
            return Err(Blocked::Local);
        }
        Ok(self.shared.unpark().map(|parked| self.adopt(parked)))
    }

    /// Counts a parked connection against this core.
    fn adopt(self: &Rc<Self>, parked: Parked<DB>) -> Idle<DB> {
        self.state.borrow_mut().size += 1;
        Live::adopt(parked, SizeGuard::new(self))
    }

    /// Returns `true` if this core holds as many connections as `max_connections_per_core`
    /// allows.
    fn at_local_cap(&self) -> bool {
        self.shared
            .options
            .max_connections_per_core
            .is_some_and(|cap| self.state.borrow().size >= cap as usize)
    }

    /// Reserves room for a new connection on this core and in the global budget.
    fn reserve(self: &Rc<Self>) -> Result<SizeGuard<DB>, Blocked> {
        if self.at_local_cap() {
            return Err(Blocked::Local);
        }

        let mut state = self.state.borrow_mut();

        if !self.shared.try_reserve() {
            return Err(Blocked::Global);
        }

        state.size += 1;
        drop(state);
        Ok(SizeGuard::new(self))
    }

    fn try_reserve(self: &Rc<Self>) -> Option<SizeGuard<DB>> {
        self.reserve().ok()
    }

    /// Runs the pre-acquire checks on an idle connection. A connection that fails is closed.
    async fn check_idle(&self, idle: Idle<DB>) -> Option<Live<DB>> {
        let options = &self.shared.options;
        let meta = idle.metadata();
        let mut live = idle.live;

        if options.test_before_acquire
            && meta.idle_for >= options.test_before_acquire_after
            && let Err(error) = live.raw.ping().await
        {
            // The other end hung up or the network failed; neither is unusual.
            tracing::info!(%error, "ping on idle connection returned error");
            return None;
        }

        if let Some(test) = &options.before_acquire {
            match test(&mut live.raw, meta).await {
                Ok(true) => {}
                Ok(false) => {
                    // Rejected by the hook; close it nicely.
                    self.queue_job(Job::Close(live));
                    return None;
                }
                Err(error) => {
                    tracing::warn!(%error, "error from `before_acquire`");
                    return None;
                }
            }
        }

        Some(live)
    }

    /// Opens a connection in the slot `guard` reserves, retrying while the server is starting up
    /// or refusing connections transiently.
    async fn connect(&self, deadline: Instant, guard: SizeGuard<DB>) -> Result<Live<DB>, Error> {
        let mut backoff = Duration::from_millis(10);
        let max_backoff = deadline.saturating_duration_since(Instant::now()) / 5;

        loop {
            if self.shared.is_closed() {
                return Err(Error::PoolClosed);
            }

            let connect_options = self.shared.connect_options();

            // Boxed: connecting and authenticating is the largest future a driver has, and inline it
            // would make every acquire, and every future that awaits one, kilobytes larger.
            match Box::pin(connect_options.connect()).await {
                Ok(mut raw) => {
                    let meta = PoolConnectionMetadata {
                        age: Duration::ZERO,
                        idle_for: Duration::ZERO,
                    };

                    let result = match &self.shared.options.after_connect {
                        Some(callback) => callback(&mut raw, meta).await,
                        None => Ok(()),
                    };

                    match result {
                        Ok(()) => return Ok(Live::new(raw, guard)),
                        Err(error) => {
                            tracing::error!(%error, "error returned from after_connect");
                            // The connection is broken, don't try to close nicely.
                            let _ = raw.close_hard().await;
                        }
                    }
                }

                // A refused connection is assumed to be the server starting up.
                Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::ConnectionRefused => {}

                // A transient database error, such as too many connections; retry.
                Err(Error::Database(error)) if error.is_transient_in_connect_phase() => {}

                Err(error) => return Err(error),
            }

            // Back off exponentially, capped by a fraction of the time left.
            sleep(backoff).await;
            backoff = cmp::min(backoff * 2, cmp::max(max_backoff, Duration::from_millis(10)));
        }
    }

    /// Returns a clean connection to the pool: to the longest-waiting acquire, or to the idle
    /// list.
    ///
    /// In a process-wide pool it always goes to the shared list, and the longest-waiting core is
    /// woken, so one busy core cannot keep its connections from cores that waited longer.
    pub(super) fn release(&self, live: Live<DB>) {
        if self.shared.is_closed() {
            self.queue_job(Job::Close(live));
            return;
        }

        if Shared::<DB>::is_process_wide() {
            // Leaving this core frees room under its cap, so its own first waiter is woken too.
            self.shared.park(live.park());
            return;
        }

        let idle = Idle::new(live);
        let waiter = self.state.borrow_mut().waiters.pop_front();

        match waiter {
            Some(waiter) => {
                waiter.granted.set(Some(idle));
                if let Some(waker) = waiter.waker.take() {
                    waker.wake();
                }
            }
            None => self.state.borrow_mut().idle.push(idle),
        }
    }

    /// Returns `true` if a released connection must be cleaned before it can be reused.
    pub(super) fn needs_cleanup(&self, live: &Live<DB>) -> bool {
        live.raw.should_flush()
            || self.shared.options.after_release.is_some()
            || self.is_expired(live)
            || self.shared.is_closed()
    }

    /// Hands a connection to the maintenance task.
    pub(super) fn queue_job(&self, job: Job<DB>) {
        self.jobs.borrow_mut().push_back(job);
        if let Some(waker) = self.jobs_waker.take() {
            waker.wake();
        }
    }

    /// Records that a connection on this core closed, and lets the next acquire open another.
    pub(super) fn connection_closed(&self) {
        self.state.borrow_mut().size -= 1;
        self.wake_first();
    }

    fn wake_first(&self) {
        let waker = self
            .state
            .borrow()
            .waiters
            .front()
            .and_then(|waiter| waiter.waker.take());
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn is_expired(&self, live: &Live<DB>) -> bool {
        self.shared
            .options
            .max_lifetime
            .is_some_and(|max| live.created_at.elapsed() > max)
    }

    fn is_idle_too_long(&self, idle: &Idle<DB>) -> bool {
        self.is_past_idle_timeout(idle.idle_since)
    }

    fn is_past_idle_timeout(&self, idle_since: Instant) -> bool {
        self.shared
            .options
            .idle_timeout
            .is_some_and(|timeout| idle_since.elapsed() > timeout)
    }

    fn is_past_lifetime(&self, created_at: Instant) -> bool {
        self.shared
            .options
            .max_lifetime
            .is_some_and(|max| created_at.elapsed() > max)
    }

    /// Takes parked connections out of the shared list onto this core, to close them: the ones
    /// past their idle timeout or lifetime, or all of them.
    fn adopt_parked(self: &Rc<Self>, all: bool) -> Vec<Idle<DB>> {
        self.shared
            .unpark_where(|parked| {
                all || self.is_past_lifetime(parked.created_at) || self.is_past_idle_timeout(parked.idle_since)
            })
            .into_iter()
            .map(|parked| self.adopt(parked))
            .collect()
    }

    /// Drains, checks and returns a released connection, or closes it.
    async fn return_to_pool(self: Rc<Self>, mut live: Live<DB>) {
        if self.shared.is_closed() || self.is_expired(&live) {
            let _ = live.close().await;
            return;
        }

        // Send a queued rollback and drain replies left by a dropped query.
        if let Err(error) = live.raw.flush().await {
            tracing::debug!(%error, "error while flushing a released connection; closing it");
            return;
        }

        if let Some(test) = &self.shared.options.after_release {
            let meta = live.metadata();
            match test(&mut live.raw, meta).await {
                Ok(true) => {}
                Ok(false) => {
                    let _ = live.close().await;
                    return;
                }
                Err(error) => {
                    tracing::warn!(%error, "error from `after_release`");
                    return;
                }
            }
        }

        // Closed while cleaning: close instead.
        self.release(live);
    }

    /// Closes idle connections past their idle timeout or lifetime, and opens connections up to
    /// `min_connections`: on this core, or across the whole pool if it is process-wide.
    async fn maintain(self: &Rc<Self>) {
        let mut expired: Vec<Idle<DB>> = {
            let mut state = self.state.borrow_mut();
            let (expired, kept) = std::mem::take(&mut state.idle)
                .into_iter()
                .partition(|idle| self.is_expired(&idle.live) || self.is_idle_too_long(idle));
            state.idle = kept;
            expired
        };
        expired.extend(self.adopt_parked(false));
        for idle in expired {
            self.queue_job(Job::Close(idle.live));
        }

        let min = self.shared.options.min_connections as usize;
        let size = || {
            if Shared::<DB>::is_process_wide() {
                self.shared.size()
            } else {
                self.size()
            }
        };
        while size() < min && !self.shared.is_closed() {
            let Some(guard) = self.try_reserve() else {
                return;
            };

            let deadline = Instant::now() + self.shared.options.acquire_timeout;
            match timeout_at(deadline, self.connect(deadline, guard)).await {
                Ok(Ok(live)) => self.release(live),
                Ok(Err(error)) => {
                    tracing::debug!(%error, "error while maintaining min_connections");
                    return;
                }
                Err(_) => return,
            }
        }
    }

    /// Closes this core's idle connections, and the shared ones of a process-wide pool, and
    /// wakes its waiting acquires, after the pool closes.
    pub(super) fn close_idle(self: &Rc<Self>) {
        let parked = self.adopt_parked(true);
        let (mut idle, waiters) = {
            let mut state = self.state.borrow_mut();
            (std::mem::take(&mut state.idle), std::mem::take(&mut state.waiters))
        };
        idle.extend(parked);

        for idle in idle {
            self.queue_job(Job::Close(idle.live));
        }
        for waiter in waiters {
            if let Some(waker) = waiter.waker.take() {
                waker.wake();
            }
        }
    }

    fn maintenance_period(&self) -> Duration {
        let options = &self.shared.options;
        [options.idle_timeout, options.max_lifetime]
            .into_iter()
            .flatten()
            .fold(MAX_MAINTENANCE_PERIOD, cmp::min)
    }

    fn log_acquire(&self, elapsed: Duration) {
        let options = &self.shared.options;

        let slow = elapsed > options.acquire_slow_threshold;
        let level = if slow {
            options.acquire_slow_level
        } else {
            options.acquire_time_level
        };

        let Some(level) = level.into_level() else { return };
        if !dynamic_enabled!(target: "samavaya::pool::acquire", level) {
            return;
        }

        if slow {
            dynamic_event!(
                target: "samavaya::pool::acquire",
                level,
                acquired_after_secs = elapsed.as_secs_f64(),
                slow_acquire_threshold_secs = options.acquire_slow_threshold.as_secs_f64(),
                "acquired connection, but time to acquire exceeded slow threshold"
            );
        } else {
            dynamic_event!(
                target: "samavaya::pool::acquire",
                level,
                acquired_after_secs = elapsed.as_secs_f64(),
                "acquired connection"
            );
        }
    }
}

/// A waiting acquire's place in the local queue.
///
/// Dropping it leaves the queue. A connection granted to an acquire that was dropped before it
/// took it goes to the next waiter.
struct WaiterGuard<'a, DB: Database> {
    pool: &'a Rc<LocalPool<DB>>,
    waiter: Rc<Waiter<DB>>,
}

impl<'a, DB: Database> WaiterGuard<'a, DB> {
    fn enqueue(pool: &'a Rc<LocalPool<DB>>) -> Self {
        let waiter = Rc::new(Waiter {
            granted: Cell::new(None),
            waker: Cell::new(None),
        });
        pool.state.borrow_mut().waiters.push_back(waiter.clone());
        Self { pool, waiter }
    }
}

impl<DB: Database> Drop for WaiterGuard<'_, DB> {
    fn drop(&mut self) {
        let was_first = {
            let mut state = self.pool.state.borrow_mut();
            let position = state.waiters.iter().position(|waiter| Rc::ptr_eq(waiter, &self.waiter));
            if let Some(position) = position {
                state.waiters.remove(position);
            }
            position == Some(0)
        };

        if let Some(idle) = self.waiter.granted.take() {
            self.pool.release(idle.live);
        } else if was_first {
            // The next waiter may now take an idle connection or open a new one.
            self.pool.wake_first();
        }
    }
}

/// The per-core maintenance task: runs queued jobs, and periodically closes expired idle
/// connections and keeps `min_connections` open.
///
/// It owns the local pool's registration. When it ends, because the pool closed or the runtime
/// dropped it, the local pool leaves this thread's registry.
async fn maintain<DB: Database>(pool: Weak<LocalPool<DB>>, registration: Registration) {
    let _registration = registration;

    let mut next_run = Instant::now();

    loop {
        let Some(local) = pool.upgrade() else { return };

        if local.shared.is_closed() {
            local.close_idle();
            run_jobs(&local);
            return;
        }

        if Instant::now() >= next_run {
            local.maintain().await;
            next_run = Instant::now() + local.maintenance_period();
        }

        run_jobs(&local);

        // Sleep until the next run or the next job, without holding the pool.
        let wait = next_run.saturating_duration_since(Instant::now());
        let jobs = Rc::downgrade(&local);
        drop(local);
        let _ = timeout(
            wait,
            poll_fn(|cx| {
                let Some(local) = jobs.upgrade() else {
                    return Poll::Ready(());
                };
                if local.jobs.borrow().is_empty() {
                    local.jobs_waker.set(Some(cx.waker().clone()));
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            }),
        )
        .await;
    }
}

/// Starts each queued job as its own task, so one slow drain does not hold up the others.
fn run_jobs<DB: Database>(local: &Rc<LocalPool<DB>>) {
    let jobs = std::mem::take(&mut *local.jobs.borrow_mut());
    for job in jobs {
        match job {
            Job::Return(live) => {
                spawn_local(local.clone().return_to_pool(live));
            }
            Job::Close(live) => {
                spawn_local(async move {
                    let _ = live.close().await;
                });
            }
        }
    }
}

/// Removes a local pool from this thread's registry when dropped.
struct Registration {
    slot: usize,
}

impl Drop for Registration {
    fn drop(&mut self) {
        // The registry may already be gone if the thread is exiting.
        let removed = REGISTRY
            .try_with(|registry| {
                registry
                    .try_borrow_mut()
                    .ok()
                    .and_then(|mut registry| registry.get_mut(self.slot).and_then(Option::take))
            })
            .ok()
            .flatten();
        // Drop the local pool, and with it the idle connections, outside the registry borrow.
        drop(removed);
    }
}
