//! A bounded cache shared by the threads of a reader: what a lookup found,
//! kept for the next one that asks, as the reference keeps what its
//! dictionaries find (its Caffeine caches).
//!
//! Each entry has a weight, and the cache holds at most its capacity in
//! weight; past that it drops entries by the CLOCK rule (an entry used since
//! the hand last passed it is passed over once), which keeps what is used
//! again and costs one bit an entry. A new entry takes the slot the hand
//! freed for it, just behind the hand: it has a whole turn to be used before
//! the hand comes back to it. The entries are spread over shards by their
//! hash, each behind its own lock, so that threads seldom wait. What an entry
//! holds is the cache's while it is there, not the query's that made it
//! ([`memory`]).

use std::collections::HashMap;
use std::hash::{BuildHasher, Hash};
use std::sync::Mutex;

use crate::memory;
use crate::par::FastBuild;

const SHARDS: usize = 16;

struct Entry<V> {
    value: V,
    /// Its weight, and [`USED`]: a cache may hold a million entries.
    weight: u32,
    /// The bytes it holds, as far as they are counted.
    bytes: u32,
}

/// Set in an entry's weight if it was used since the hand last passed it.
const USED: u32 = 1 << 31;

struct Shard<K, V> {
    map: HashMap<K, Entry<V>, FastBuild>,
    /// The keys, in the order the hand passes them; `None` a slot freed and not yet taken.
    ring: Vec<Option<K>>,
    /// The freed slots, the last freed last.
    free: Vec<usize>,
    hand: usize,
    weight: u64,
    capacity: u64,
}

impl<K: Hash + Eq + Clone, V: Clone> Shard<K, V> {
    fn get(&mut self, k: &K) -> Option<V> {
        let entry = self.map.get_mut(k)?;
        entry.weight |= USED;
        Some(entry.value.clone())
    }

    fn insert(&mut self, k: K, value: V, weight: u32, bytes: u32) {
        let weight = weight.min(USED - 1);
        if self.map.contains_key(&k) || u64::from(weight) > self.capacity {
            return;
        }
        while self.weight + u64::from(weight) > self.capacity && !self.map.is_empty() {
            if self.hand >= self.ring.len() {
                self.hand = 0;
            }
            if let Some(key) = &self.ring[self.hand] {
                let entry = self.map.get_mut(key).expect("every key of the ring is in the map");
                if entry.weight & USED != 0 {
                    entry.weight &= !USED;
                } else {
                    self.weight -= u64::from(entry.weight);
                    memory::dropped(entry.bytes as usize);
                    self.map.remove(key);
                    self.ring[self.hand] = None;
                    if self.free.len() == self.free.capacity() {
                        memory::uncounted(|| self.free.reserve(1));
                    }
                    self.free.push(self.hand);
                }
            }
            self.hand += 1;
        }
        // The tables grow for the store's life, at no query's cost.
        if self.map.len() == self.map.capacity() || self.ring.len() == self.ring.capacity() {
            memory::uncounted(|| {
                self.map.reserve(1);
                self.ring.reserve(1);
            });
        }
        // The slot freed last, just behind the hand, or a new one.
        match self.free.pop() {
            Some(slot) => self.ring[slot] = Some(k.clone()),
            None => self.ring.push(Some(k.clone())),
        }
        self.weight += u64::from(weight);
        memory::kept(bytes as usize);
        self.map.insert(k, Entry { value, weight, bytes });
    }

    fn clear(&mut self) {
        memory::dropped(self.map.values().map(|e| e.bytes as usize).sum());
        self.map.clear();
        self.ring.clear();
        self.free.clear();
        self.hand = 0;
        self.weight = 0;
    }
}

/// A cache of at most `capacity` in weight, spread over shards.
pub(crate) struct Cache<K, V> {
    shards: Vec<Mutex<Shard<K, V>>>,
    hasher: FastBuild,
}

impl<K, V> std::fmt::Debug for Cache<K, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cache")
    }
}

impl<K: Hash + Eq + Clone, V: Clone> Cache<K, V> {
    pub(crate) fn new(capacity: u64) -> Self {
        let per = Self::a_shard(capacity);
        Cache {
            shards: (0..SHARDS)
                .map(|_| {
                    Mutex::new(Shard { map: HashMap::default(), ring: Vec::new(), free: Vec::new(), hand: 0, weight: 0, capacity: per })
                })
                .collect(),
            hasher: FastBuild::default(),
        }
    }

    /// What a shard of a cache of `capacity` holds.
    fn a_shard(capacity: u64) -> u64 {
        capacity.div_ceil(SHARDS as u64).max(1)
    }

    fn shard(&self, k: &K) -> &Mutex<Shard<K, V>> {
        &self.shards[(self.hasher.hash_one(k) >> 59) as usize % SHARDS]
    }

    /// The value kept for `k`.
    pub(crate) fn get(&self, k: &K) -> Option<V> {
        self.shard(k).lock().unwrap_or_else(|e| e.into_inner()).get(k)
    }

    /// Keeps `v` for `k`, of `weight`; the two hold `bytes`.
    pub(crate) fn insert(&self, k: K, v: V, weight: u32, bytes: u32) {
        self.shard(&k).lock().unwrap_or_else(|e| e.into_inner()).insert(k, v, weight, bytes);
    }

    /// Forgets everything kept.
    pub(crate) fn clear(&self) {
        self.shards.iter().for_each(|s| s.lock().unwrap_or_else(|e| e.into_inner()).clear());
    }

    /// Holds at most `capacity` from now on, and forgets everything kept.
    pub(crate) fn set_capacity(&self, capacity: u64) {
        for shard in &self.shards {
            let mut s = shard.lock().unwrap_or_else(|e| e.into_inner());
            s.clear();
            s.capacity = Self::a_shard(capacity);
        }
    }

    /// The value for `k`: the kept one, or `make`'s, kept.
    pub(crate) fn get_or_try<E>(&self, k: &K, weight: impl FnOnce(&V) -> u32, make: impl FnOnce() -> Result<V, E>) -> Result<V, E> {
        if let Some(v) = self.get(k) {
            return Ok(v);
        }
        let (made, bytes) = memory::measured(|| make().map(|v| (k.clone(), v.clone(), v)));
        let (k, kept, v) = made?;
        self.insert(k, kept, weight(&v), bytes);
        Ok(v)
    }
}

/// The weight the reference gives a string it keeps: 1, and 1 more for each 256 characters.
pub(crate) fn weight_of_text(len: usize) -> u32 {
    1 + (len >> 8) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_used_again_is_kept() {
        let c: Cache<u64, u64> = Cache::new(16 * 8);
        for i in 0..1000u64 {
            c.insert(i, i * 2, 1, 0);
            // A few keys used over and over stay.
            for hot in 0..4u64 {
                assert_eq!(c.get(&hot).map(|v| v / 2), if hot <= i { Some(hot) } else { None });
            }
        }
        let kept = (0..1000u64).filter(|i| c.get(i).is_some()).count();
        assert!(kept <= 16 * 8, "bounded: {kept}");
        assert_eq!(c.get_or_try(&5000, |_| 1, || Ok::<_, ()>(7)), Ok(7));
        assert_eq!(c.get(&5000), Some(7));
    }

    /// A cache full of what others used keeps what is used now, from its
    /// second use on. A new entry used to take the place of the last one in
    /// the hand's turn and be the next to go: a full cache kept its old
    /// entries and dropped each new one at the next insert (OKN's
    /// alzheimers_associated_genes took 0.085 s on a fresh endpoint and 0.42 s
    /// after the registry's other examples, its dictionary blocks decoded
    /// again each time).
    #[test]
    fn a_full_cache_keeps_what_is_used_now() {
        let mut shard: Shard<u64, u64> =
            Shard { map: HashMap::default(), ring: Vec::new(), free: Vec::new(), hand: 0, weight: 0, capacity: 8 };
        for old in 0..8 {
            shard.insert(old, old, 1, 0);
        }
        let mut misses = Vec::new();
        for _ in 0..4 {
            let mut missed = 0;
            for k in 100..104 {
                if shard.get(&k).is_none() {
                    missed += 1;
                    shard.insert(k, k, 1, 0);
                }
            }
            misses.push(missed);
        }
        assert_eq!(misses, [4, 0, 0, 0]);
        assert!(shard.weight <= shard.capacity);
    }
}
