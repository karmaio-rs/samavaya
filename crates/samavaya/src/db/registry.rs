//! The process-wide registry of named connections, cached per thread.
//!
//! The registry maps names to pool handles, which are cheap to clone and keep each core's
//! connections behind them. It is a [`Global`]: a lookup reads this thread's copy.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use samavaya_db::any::AnyPool;

use super::scope;
use crate::error::{Error, Result};
use crate::global::{Cached, Global};

/// A connection's pools: the writer, and the read replicas its reads may use.
///
/// ```rust,no_run
/// # async fn example() -> samavaya::Result<()> {
/// use samavaya::db::{self, Pools};
/// use samavaya::driver::any::AnyPool;
///
/// db::register(
///     "main",
///     Pools::new(AnyPool::connect_lazy("postgres://primary/app")?)
///         .read(AnyPool::connect_lazy("postgres://replica-1/app")?)?
///         .read(AnyPool::connect_lazy("postgres://replica-2/app")?)?,
/// );
/// # Ok(())
/// # }
/// ```
///
/// samavaya's own reads (selects from queries, models and their relations, and raw queries that
/// start with `SELECT`) use the replicas in turn. Writes, locking reads (`lock_for_update`,
/// `shared_lock`, or a raw `FOR UPDATE`), transactions and queries run through the driver's
/// [`Executor`](samavaya_db::Executor) use the writer, and so does a query marked
/// [`use_write_connection`](crate::db::Builder::use_write_connection). Inside
/// [`db::sticky`](super::sticky), reads on a connection that has written use the writer for the
/// rest of the scope, so they see their own writes. A pool passed where pools are expected is a
/// connection without replicas.
#[derive(Clone, Debug)]
pub struct Pools {
    writer: AnyPool,
    readers: Vec<AnyPool>,
    sticky: bool,
    time_precision: u8,
}

impl Pools {
    /// A connection writing and reading with `writer`, until replicas are added.
    pub fn new(writer: impl Into<AnyPool>) -> Self {
        Self {
            writer: writer.into(),
            readers: Vec::new(),
            sticky: true,
            time_precision: 6,
        }
    }

    /// Adds a read replica.
    ///
    /// # Errors
    ///
    /// Returns a [configuration error](samavaya_db::Error::Configuration) if the replica's
    /// backend isn't the writer's.
    pub fn read(mut self, reader: impl Into<AnyPool>) -> Result<Self> {
        let reader = reader.into();
        if reader.kind() != self.writer.kind() {
            return Err(samavaya_db::Error::Configuration(
                format!(
                    "a read replica must use the writer's backend ({:?}), not {:?}",
                    self.writer.kind(),
                    reader.kind()
                )
                .into(),
            )
            .into());
        }
        self.readers.push(reader);
        Ok(self)
    }

    /// Whether a [`db::sticky`](super::sticky) scope's reads use the writer once it has written
    /// to this connection; `true` by default.
    #[must_use]
    pub fn sticky(mut self, sticky: bool) -> Self {
        self.sticky = sticky;
        self
    }

    /// Sets how many fractional digits of seconds the connection's times keep, from 0 to 6;
    /// 6 (microseconds) by default.
    ///
    /// Time columns the schema builder creates on this connection keep that many digits, unless
    /// a column sets its own [`precision`](crate::schema::ColumnDefinition::precision), and
    /// models cut their managed timestamps (`created_at`, `updated_at`, `deleted_at`) to it
    /// before writing them, so a model holds what its row does.
    ///
    /// # Errors
    ///
    /// Returns a [configuration error](samavaya_db::Error::Configuration) for more than 6 digits:
    /// the databases keep at most microseconds.
    pub fn time_precision(mut self, digits: u8) -> Result<Self> {
        if digits > 6 {
            return Err(samavaya_db::Error::Configuration(
                format!("a time precision is at most 6 digits (microseconds), not {digits}").into(),
            )
            .into());
        }
        self.time_precision = digits;
        Ok(self)
    }

    /// The writer's pool.
    pub fn writer(&self) -> &AnyPool {
        &self.writer
    }

    /// The read replicas' pools.
    pub fn readers(&self) -> &[AnyPool] {
        &self.readers
    }

    /// Closes the writer's and the replicas' pools, for every thread that uses them: see
    /// [`AnyPool::close`].
    pub fn close(&self) {
        self.writer.close();
        for reader in &self.readers {
            reader.close();
        }
    }
}

impl From<AnyPool> for Pools {
    fn from(pool: AnyPool) -> Self {
        Self::new(pool)
    }
}

impl<DB: samavaya_db::Database> From<samavaya_db::Pool<DB>> for Pools
where
    samavaya_db::Pool<DB>: Into<AnyPool>,
{
    fn from(pool: samavaya_db::Pool<DB>) -> Self {
        Self::new(pool)
    }
}

/// The registered connections.
struct Registry {
    default: Option<Arc<str>>,
    pools: BTreeMap<Arc<str>, Pools>,
}

/// A registered connection, as one thread sees it.
pub(crate) struct Entry {
    pub(crate) name: Arc<str>,
    /// The writer.
    pub(crate) pool: AnyPool,
    readers: Vec<AnyPool>,
    sticky: bool,
    /// The fractional digits of seconds its times keep.
    pub(crate) time_precision: u8,
    /// The replica the next read uses.
    next_reader: Cell<usize>,
}

impl Entry {
    /// The pool a query uses: a replica for a read, unless the scope reads from the writer, and
    /// the writer otherwise. A write marks the connection as written in a sticky scope.
    pub(crate) fn pool_for(&self, read: bool) -> &AnyPool {
        if !read {
            if self.sticky && !self.readers.is_empty() {
                scope::note_write(&self.name);
            }
            return &self.pool;
        }
        if self.readers.is_empty() || scope::reads_from_writer(&self.name) {
            return &self.pool;
        }
        let next = self.next_reader.get();
        self.next_reader.set((next + 1) % self.readers.len());
        &self.readers[next]
    }

    /// The writer, for a query whose access isn't known, which counts as a write.
    pub(crate) fn writer(&self) -> &AnyPool {
        self.pool_for(false)
    }

    pub(crate) fn readers(&self) -> &[AnyPool] {
        &self.readers
    }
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
            .map(|(name, pools)| {
                let entry = Entry {
                    name: name.clone(),
                    pool: pools.writer.clone(),
                    readers: pools.readers.clone(),
                    sticky: pools.sticky,
                    time_precision: pools.time_precision,
                    // Each thread starts at another replica.
                    next_reader: Cell::new(thread_offset(pools.readers.len())),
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

/// Where a thread starts going through `count` replicas, so threads spread their first reads.
fn thread_offset(count: usize) -> usize {
    use std::hash::BuildHasher;

    if count == 0 {
        return 0;
    }
    let hash = std::collections::hash_map::RandomState::new().hash_one(std::thread::current().id());
    usize::try_from(hash % count as u64).unwrap_or(0)
}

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

/// Registers `pools` as the connection `name`, returning the pools it replaces: a pool, or a
/// writer with read replicas ([`Pools`]).
///
/// The first connection registered becomes the default, until [`set_default`] picks another.
///
/// A replaced or [unregistered](unregister) pool stays open while anything holds it: queries in
/// flight, open transactions, and threads that have not looked up a connection since the change.
/// Call [`Pools::close`] on the returned pools to close them now, on every thread.
pub fn register(name: impl Into<String>, pools: impl Into<Pools>) -> Option<Pools> {
    let name: Arc<str> = name.into().into();
    let pools = pools.into();

    REGISTRY.update(|registry| {
        if registry.default.is_none() {
            registry.default = Some(name.clone());
        }
        registry.pools.insert(name, pools)
    })
}

/// Removes the connection `name`, returning its pools.
///
/// If it was the default, no connection is the default afterwards. See [`register`] for when
/// the pools close.
pub fn unregister(name: &str) -> Option<Pools> {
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
