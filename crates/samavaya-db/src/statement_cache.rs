// Ported from SQLx: sqlx-core/src/common/statement_cache.rs

//! A least-recently-used cache of prepared statements.

use std::collections::HashMap;

/// A cache for prepared statements. When full, the least recently used
/// statement gets removed.
///
/// Each entry records when it was last used. Finding the least recently used entry scans the
/// cache, which happens only when a full cache misses, right after preparing a statement on the
/// server.
#[derive(Debug)]
pub(crate) struct StatementCache<T> {
    entries: HashMap<String, Entry<T>>,
    capacity: usize,
    clock: u64,
}

#[derive(Debug)]
struct Entry<T> {
    value: T,
    last_used: u64,
}

impl<T> StatementCache<T> {
    /// Create a new cache with the given capacity.
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            clock: 0,
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    /// Returns a mutable reference to the value corresponding to the given key
    /// in the cache, if any, and marks it as the most recently used.
    pub(crate) fn get_mut(&mut self, k: &str) -> Option<&mut T> {
        let now = self.tick();
        let entry = self.entries.get_mut(k)?;
        entry.last_used = now;
        Some(&mut entry.value)
    }

    /// Removes statement by key, returning removed statement if removed
    pub(crate) fn remove(&mut self, k: &str) -> Option<T> {
        self.entries.remove(k).map(|entry| entry.value)
    }

    /// Inserts a new statement to the cache, returning the least recently used
    /// statement if the cache is full, or if inserting with an existing key,
    /// the replaced existing statement.
    pub(crate) fn insert(&mut self, k: &str, v: T) -> Option<T> {
        let replaced = self.remove(k);
        let evicted = match replaced {
            None if self.len() >= self.capacity => self.remove_lru(),
            _ => None,
        };

        let last_used = self.tick();
        self.entries.insert(k.to_owned(), Entry { value: v, last_used });

        replaced.or(evicted)
    }

    /// The number of statements in the cache.
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Removes the least recently used item from the cache.
    pub(crate) fn remove_lru(&mut self) -> Option<T> {
        let oldest = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| key.clone())?;
        self.remove(&oldest)
    }

    /// Clears all cached statements.
    #[cfg_attr(not(feature = "_sqlite"), expect(dead_code, reason = "used by the SQLite driver"))]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    /// True if cache has a value for the given key.
    #[cfg_attr(
        not(any(feature = "_sqlite", test)),
        expect(dead_code, reason = "used by the SQLite driver")
    )]
    pub(crate) fn contains_key(&mut self, k: &str) -> bool {
        self.entries.contains_key(k)
    }

    /// Returns true if the cache capacity is more than 0.
    pub(crate) fn is_enabled(&self) -> bool {
        self.capacity > 0
    }
}

#[cfg(test)]
mod tests {
    use super::StatementCache;

    #[test]
    fn test_insert_evicts_the_least_recently_used_statement() {
        let mut cache = StatementCache::new(2);
        assert_eq!(cache.insert("a", 1), None);
        assert_eq!(cache.insert("b", 2), None);

        // Using `a` makes `b` the least recently used.
        assert_eq!(cache.get_mut("a"), Some(&mut 1));
        assert_eq!(cache.insert("c", 3), Some(2));

        assert!(cache.contains_key("a"));
        assert!(!cache.contains_key("b"));
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn test_insert_returns_the_replaced_statement_without_evicting() {
        let mut cache = StatementCache::new(2);
        cache.insert("a", 1);
        cache.insert("b", 2);
        assert_eq!(cache.insert("a", 10), Some(1));
        assert_eq!(cache.len(), 2);
        assert!(cache.contains_key("b"));
    }

    #[test]
    fn test_remove_lru_drains_in_order_of_use() {
        let mut cache = StatementCache::new(3);
        cache.insert("a", 1);
        cache.insert("b", 2);
        cache.insert("c", 3);
        cache.get_mut("a");

        let drained: Vec<_> = std::iter::from_fn(|| cache.remove_lru()).collect();
        assert_eq!(drained, [2, 3, 1]);
    }
}
