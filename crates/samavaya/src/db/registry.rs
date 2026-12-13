//! The process-wide registry of named connections, cached per thread.
//!
//! The registry maps names to pool handles, which are cheap to clone and keep each core's
//! connections behind them. It is a [`Global`]: a lookup reads this thread's copy.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use samavaya_db::any::AnyPool;

use crate::error::{Error, Result};
use crate::global::{Cached, Global};

/// The registered connections.
struct Registry {
    default: Option<Arc<str>>,
    pools: BTreeMap<Arc<str>, AnyPool>,
}

/// A registered connection, as one thread sees it.
pub(crate) struct Entry {
    pub(crate) name: Arc<str>,
    pub(crate) pool: AnyPool,
}

/// One thread's copy of the registry.
struct Cache {
    default: Option<Rc<Entry>>,
    entries: HashMap<Arc<str>, Rc<Entry>>,
}

impl Cache {
    fn new(registry: &Registry) -> Self {
        let entries: HashMap<_, _> = registry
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
        Self {
            default: registry.default.as_ref().and_then(|name| entries.get(name).cloned()),
            entries,
        }
    }
}

thread_local! {
    static CACHE: RefCell<Cached<Cache>> = const { RefCell::new(Cached::new()) };
}

static REGISTRY: Global<Registry, Cache> = Global::new(
    Registry {
        default: None,
        pools: BTreeMap::new(),
    },
    &CACHE,
    Cache::new,
);

/// Returns the connection registered as `name`.
pub(crate) fn lookup(name: &str) -> Result<Rc<Entry>> {
    REGISTRY
        .get()
        .entries
        .get(name)
        .cloned()
        .ok_or_else(|| Error::UnknownConnection(name.to_owned()))
}

/// Returns the registry's default connection.
pub(crate) fn default_entry() -> Result<Rc<Entry>> {
    REGISTRY.get().default.clone().ok_or(Error::NoDefaultConnection)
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

    REGISTRY.update(|registry| {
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
    REGISTRY.update(|registry| {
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
    REGISTRY.update(|registry| match registry.pools.get_key_value(name) {
        Some((name, _)) => {
            registry.default = Some(name.clone());
            Ok(())
        }
        None => Err(Error::UnknownConnection(name.to_owned())),
    })
}
