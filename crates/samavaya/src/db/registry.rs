//! The process-wide registry of named connections, cached per thread.
//!
//! The registry maps names to pool handles, which are cheap to clone and keep each core's
//! connections behind them. Writers replace the registry and bump a generation counter;
//! each thread keeps a copy and refreshes it when the counter moves, so a lookup is a
//! thread-local read and one atomic load.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use samavaya_db::any::AnyPool;

use crate::error::{Error, Result};

/// The registered connections.
struct Registry {
    default: Option<Arc<str>>,
    pools: BTreeMap<Arc<str>, AnyPool>,
}

static REGISTRY: RwLock<Registry> = RwLock::new(Registry {
    default: None,
    pools: BTreeMap::new(),
});

/// Bumped on every change to [`REGISTRY`], while its write lock is held.
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// A registered connection, as one thread sees it.
pub(crate) struct Entry {
    pub(crate) name: Arc<str>,
    pub(crate) pool: AnyPool,
}

/// One thread's copy of the registry.
struct Cache {
    generation: u64,
    default: Option<Rc<Entry>>,
    entries: HashMap<Arc<str>, Rc<Entry>>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache {
        generation: 0,
        default: None,
        entries: HashMap::new(),
    });
}

/// Runs `f` on this thread's copy of the registry, refreshing it first if the registry changed.
fn with_cache<R>(f: impl FnOnce(&Cache) -> R) -> R {
    CACHE.with_borrow_mut(|cache| {
        if cache.generation != GENERATION.load(Ordering::Acquire) {
            let registry = REGISTRY.read().unwrap_or_else(PoisonError::into_inner);

            // Read under the lock, which writers bump the counter under.
            cache.generation = GENERATION.load(Ordering::Acquire);
            cache.entries = registry
                .pools
                .iter()
                .map(|(name, pool)| {
                    let entry = Entry {
                        name: name.clone(),
                        pool: pool.clone(),
                    };
                    (name.clone(), Rc::new(entry))
                })
                .collect();
            cache.default = registry
                .default
                .as_ref()
                .and_then(|name| cache.entries.get(name).cloned());
        }

        f(cache)
    })
}

/// Changes the registry.
fn update<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    let mut registry = REGISTRY.write().unwrap_or_else(PoisonError::into_inner);
    let result = f(&mut registry);
    GENERATION.fetch_add(1, Ordering::Release);
    result
}

/// Returns the connection registered as `name`.
pub(crate) fn lookup(name: &str) -> Result<Rc<Entry>> {
    with_cache(|cache| cache.entries.get(name).cloned()).ok_or_else(|| Error::UnknownConnection(name.to_owned()))
}

/// Returns the registry's default connection.
pub(crate) fn default_entry() -> Result<Rc<Entry>> {
    with_cache(|cache| cache.default.clone()).ok_or(Error::NoDefaultConnection)
}

/// Registers `pool` as the connection `name`, returning the pool it replaces.
///
/// The first connection registered becomes the default, until [`set_default`] picks another.
///
/// A replaced or [unregistered](unregister) pool stays open while anything holds it: queries in
/// flight, open transactions, and threads that have not looked up a connection since the change.
/// Call [`AnyPool::close`] on the returned pool to close it now.
pub fn register(name: impl Into<String>, pool: impl Into<AnyPool>) -> Option<AnyPool> {
    let name: Arc<str> = name.into().into();
    let pool = pool.into();

    update(|registry| {
        if registry.default.is_none() {
            registry.default = Some(name.clone());
        }
        registry.pools.insert(name, pool)
    })
}

/// Removes the connection `name`, returning its pool.
///
/// If it was the default, no connection is the default afterwards. See [`register`] for when
/// the pool closes.
pub fn unregister(name: &str) -> Option<AnyPool> {
    update(|registry| {
        if registry.default.as_deref() == Some(name) {
            registry.default = None;
        }
        registry.pools.remove(name)
    })
}

/// Makes the registered connection `name` the default.
///
/// # Errors
///
/// Returns [`Error::UnknownConnection`] if no connection named `name` is registered.
pub fn set_default(name: &str) -> Result<()> {
    update(|registry| match registry.pools.get_key_value(name) {
        Some((name, _)) => {
            registry.default = Some(name.clone());
            Ok(())
        }
        None => Err(Error::UnknownConnection(name.to_owned())),
    })
}
