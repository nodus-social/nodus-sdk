//! Bounded LRU cache limits and eviction index (inspired by `matrix-rust-sdk`'s `EventCache`).
//!
//! Keeps WASM and desktop memory strictly bounded during long browsing sessions by
//! evicting unpinned least-recently-used pages, statuses, and accounts first.

use std::collections::HashMap;
use std::hash::Hash;

/// Hard caps on in-memory entities held by [`crate::AppState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheLimits {
    /// Maximum cached non-timeline pages.
    pub max_pages: usize,
    /// Maximum cached statuses in the entity store.
    pub max_statuses: usize,
    /// Maximum cached accounts in the entity store.
    pub max_accounts: usize,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            max_pages: 64,
            max_statuses: 1_500,
            max_accounts: 1_500,
        }
    }
}

/// Current occupancy of the in-memory SDK caches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    /// Number of cached non-timeline pages.
    pub pages: usize,
    /// Number of cached timelines.
    pub timelines: usize,
    /// Number of cached statuses.
    pub statuses: usize,
    /// Number of cached accounts.
    pub accounts: usize,
}

/// Lightweight monotonic-sequence LRU tracker.
#[derive(Debug)]
pub struct LruIndex<K> {
    seq: u64,
    touched: HashMap<K, u64>,
}

impl<K> Default for LruIndex<K> {
    fn default() -> Self {
        Self {
            seq: 0,
            touched: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Clone> LruIndex<K> {
    /// Marks `key` as most-recently-used.
    pub fn touch(&mut self, key: K) {
        self.seq = self.seq.wrapping_add(1);
        self.touched.insert(key, self.seq);
    }

    /// Removes `key` from the tracker.
    pub fn remove(&mut self, key: &K) {
        self.touched.remove(key);
    }

    /// Clears all recency entries.
    pub fn clear(&mut self) {
        self.seq = 0;
        self.touched.clear();
    }

    /// Chooses keys to evict so at most `keep` remain.
    ///
    /// Unpinned keys are evicted oldest-first; pinned keys are never evicted unless
    /// the pinned set itself exceeds `keep`, in which case it stays untouched (callers
    /// prefer safety over dropping actively displayed items).
    #[must_use]
    pub fn evict_candidates<F>(
        &self,
        keys: impl IntoIterator<Item = K>,
        keep: usize,
        mut is_pinned: F,
    ) -> Vec<K>
    where
        F: FnMut(&K) -> bool,
    {
        let all: Vec<K> = keys.into_iter().collect();
        if all.len() <= keep {
            return Vec::new();
        }
        let excess = all.len() - keep;
        let mut unpinned: Vec<(u64, K)> = all
            .into_iter()
            .filter(|k| !is_pinned(k))
            .map(|k| (self.touched.get(&k).copied().unwrap_or(0), k))
            .collect();
        unpinned.sort_by_key(|(seq, _)| *seq);
        unpinned
            .into_iter()
            .take(excess)
            .map(|(_, key)| key)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_least_recently_used_unpinned_keys_first() {
        let mut lru = LruIndex::default();
        lru.touch("a");
        lru.touch("b");
        lru.touch("c");
        lru.touch("a"); // order oldest->newest: b, c, a

        let evicted = lru.evict_candidates(["a", "b", "c"], 2, |k| *k == "b");
        assert_eq!(evicted, vec!["c"]);

        let evicted_unpinned = lru.evict_candidates(["a", "b", "c"], 1, |_| false);
        assert_eq!(evicted_unpinned, vec!["b", "c"]);
    }
}
