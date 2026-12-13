//! Process-wide values that change rarely and are read on every core.
//!
//! A [`Global`] keeps its value behind a lock that only writers take. Each thread keeps its own
//! copy and refreshes it when a generation counter moves, so a read is a thread-local access and
//! one atomic load: cores never contend over a shared lock or reference count to read it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};
use std::thread::LocalKey;

/// A process-wide `T`, read as each thread's copy, an `L` made from it.
pub(crate) struct Global<T: 'static, L: 'static> {
    value: RwLock<T>,
    /// Bumped on every change to `value`, while its write lock is held.
    generation: AtomicU64,
    cache: &'static LocalKey<RefCell<Cached<L>>>,
    local: fn(&T) -> L,
}

/// A thread's copy of a [`Global`], declared in a `thread_local!` for it.
pub(crate) struct Cached<L> {
    generation: u64,
    value: Option<Rc<L>>,
}

impl<L> Cached<L> {
    pub(crate) const fn new() -> Self {
        Self {
            generation: 0,
            value: None,
        }
    }
}

impl<T, L> Global<T, L> {
    /// A global holding `value`, whose threads keep `local(&value)` in `cache`.
    pub(crate) const fn new(value: T, cache: &'static LocalKey<RefCell<Cached<L>>>, local: fn(&T) -> L) -> Self {
        Self {
            value: RwLock::new(value),
            generation: AtomicU64::new(1),
            cache,
            local,
        }
    }

    /// This thread's copy, refreshed first if the value changed.
    pub(crate) fn get(&self) -> Rc<L> {
        let (current, replaced) = self.cache.with_borrow_mut(|cached| {
            let mut replaced = None;
            if cached.generation != self.generation.load(Ordering::Acquire) {
                let value = self.value.read().unwrap_or_else(PoisonError::into_inner);
                // Read under the lock, which writers bump the counter under.
                cached.generation = self.generation.load(Ordering::Acquire);
                replaced = cached.value.replace(Rc::new((self.local)(&value)));
            }
            (cached.value.clone().expect("refreshed above"), replaced)
        });
        // The old copy drops outside the borrow, in case its drop reads this global.
        drop(replaced);
        current
    }

    /// Changes the value; each thread sees the change on its next read.
    pub(crate) fn update<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let mut value = self.value.write().unwrap_or_else(PoisonError::into_inner);
        let result = f(&mut value);
        self.generation.fetch_add(1, Ordering::Release);
        result
    }
}
