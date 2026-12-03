// Ported from SQLx: sqlx-core/src/common/statement_cache.rs

//! A least-recently-used cache of prepared statements.

use hashlink::lru_cache::LruCache;

/// A cache for prepared statements. When full, the least recently used
/// statement gets removed.
#[derive(Debug)]
pub(crate) struct StatementCache<T> {
    inner: LruCache<String, T>,
}

impl<T> StatementCache<T> {
    /// Create a new cache with the given capacity.
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            inner: LruCache::new(capacity),
        }
    }

    /// Returns a mutable reference to the value corresponding to the given key
    /// in the cache, if any.
    pub(crate) fn get_mut(&mut self, k: &str) -> Option<&mut T> {
        self.inner.get_mut(k)
    }

    /// Removes statement by key, returning removed statement if removed
    #[cfg_attr(not(feature = "postgres"), expect(dead_code, reason = "used by the Postgres driver"))]
    pub(crate) fn remove(&mut self, k: &str) -> Option<T> {
        self.inner.remove(k)
    }

    /// Inserts a new statement to the cache, returning the least recently used
    /// statement id if the cache is full, or if inserting with an existing key,
    /// the replaced existing statement.
    pub(crate) fn insert(&mut self, k: &str, v: T) -> Option<T> {
        let mut lru_item = None;

        if self.capacity() == self.len() && !self.contains_key(k) {
            lru_item = self.remove_lru();
        } else if self.contains_key(k) {
            lru_item = self.inner.remove(k);
        }

        self.inner.insert(k.into(), v);

        lru_item
    }

    /// The number of statements in the cache.
    pub(crate) fn len(&self) -> usize {
        self.inner.len()
    }

    /// Removes the least recently used item from the cache.
    pub(crate) fn remove_lru(&mut self) -> Option<T> {
        self.inner.remove_lru().map(|(_, v)| v)
    }

    /// Clears all cached statements.
    #[cfg_attr(not(feature = "_sqlite"), expect(dead_code, reason = "used by the SQLite driver"))]
    pub(crate) fn clear(&mut self) {
        self.inner.clear();
    }

    /// True if cache has a value for the given key.
    pub(crate) fn contains_key(&mut self, k: &str) -> bool {
        self.inner.contains_key(k)
    }

    /// Returns the maximum number of statements the cache can hold.
    pub(crate) fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    /// Returns true if the cache capacity is more than 0.
    pub(crate) fn is_enabled(&self) -> bool {
        self.capacity() > 0
    }
}
