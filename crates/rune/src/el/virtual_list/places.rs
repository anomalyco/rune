//! Hash-indexed row-key lookup and single-pass duplicate key renaming for virtual lists.

#![forbid(unsafe_code)]

use super::RowKey;
use crate::runtime::HashMap;

#[inline]
pub(super) fn assert_row_count_fits_u32(len: usize) {
    assert!(u32::try_from(len).is_ok(), "VirtualList row count exceeds u32::MAX");
}

#[inline]
fn row_index_u32(i: usize) -> u32 {
    u32::try_from(i).expect("VirtualList row index exceeds u32::MAX")
}

/// Each row's place in `keys`, found by its key's 32-bit hash: a compact `(u32, u32)` table of
/// indices (`9 B/bucket`), not a second copy of every key, so a list of 100,000 rows takes new
/// keys without 100,000 allocations. Any key whose 32-bit hash another key took first routes
/// losslessly into `collided`.
#[derive(Clone, Debug, Default)]
pub(super) struct Places {
    by_hash: HashMap<u32, u32>,
    collided: HashMap<RowKey, u32>,
    /// Running sum of spilled heap bytes across all indexed [`RowKey`] values (`0` for inline
    /// keys), kept in sync on key changes for `O(1)` gauges.
    keys_heap_bytes: usize,
    /// Running sum of spilled heap bytes in `collided` [`RowKey`] keys.
    collided_heap_bytes: usize,
}

impl Places {
    pub(super) fn with_capacity(cap: usize) -> Self {
        assert_row_count_fits_u32(cap);
        Places {
            by_hash: HashMap::with_capacity_and_hasher(cap, Default::default()),
            collided: HashMap::default(),
            keys_heap_bytes: 0,
            collided_heap_bytes: 0,
        }
    }

    pub(super) fn hash(key: &str) -> u32 {
        use std::hash::BuildHasher;
        let h = rustc_hash::FxBuildHasher.hash_one(key);
        (h ^ (h >> 32)) as u32
    }

    /// Builds `Places` for `keys` in one pass, renaming any later duplicate `key#dup1`,
    /// `key#dup2`, ... in place (skipping names already taken). Returns `(places, renamed)`
    /// where each entry in `renamed` is `(index, original_key)`.
    pub(super) fn from_keys_deduping(keys: &mut [RowKey]) -> (Places, Vec<(usize, String)>) {
        Self::from_keys_deduping_with(keys, Self::hash)
    }

    pub(super) fn from_keys_deduping_with(
        keys: &mut [RowKey],
        hash_fn: impl Fn(&str) -> u32,
    ) -> (Places, Vec<(usize, String)>) {
        assert_row_count_fits_u32(keys.len());
        let mut places = Places::with_capacity(keys.len());
        let mut dups = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            if !places.insert_or_dup(keys, key, hash_fn(key), i) {
                dups.push(i);
            }
        }
        let renamed = if dups.is_empty() {
            Vec::new()
        } else {
            places.finish_deduping(keys, &dups, hash_fn)
        };
        (places, renamed)
    }

    /// Renames each duplicate index in `dups` (ascending order) to the first free `key#dupN`
    /// name and indexes it in `self`. `self` must already hold every unique original key in
    /// `keys` (at its first occurrence, so no index in `dups` is referenced by `self`).
    pub(super) fn finish_deduping(
        &mut self,
        keys: &mut [RowKey],
        dups: &[usize],
        hash_fn: impl Fn(&str) -> u32,
    ) -> Vec<(usize, String)> {
        use std::fmt::Write as _;
        assert_row_count_fits_u32(keys.len());
        let mut next_dup: HashMap<String, usize> =
            HashMap::with_capacity_and_hasher(dups.len(), Default::default());
        let mut renamed = Vec::with_capacity(dups.len());
        let mut candidate = String::new();
        for &i in dups {
            let mut n = next_dup.get(keys[i].as_str()).copied().unwrap_or(1);
            candidate.clear();
            candidate.reserve(keys[i].len() + 8);
            candidate.push_str(&keys[i]);
            candidate.push_str("#dup");
            let prefix_len = candidate.len();
            let hash = loop {
                candidate.truncate(prefix_len);
                write!(&mut candidate, "{n}").ok();
                let hash = hash_fn(&candidate);
                if self.get_hashed(keys, &candidate, hash).is_none() {
                    break hash;
                }
                n += 1;
            };
            let old = std::mem::replace(&mut keys[i], RowKey::new(&candidate)).into_string();
            self.insert_hashed(keys, &keys[i], hash, i);
            if let Some(slot) = next_dup.get_mut(&old) {
                *slot = n + 1;
            } else {
                next_dup.insert(old.clone(), n + 1);
            }
            renamed.push((i, old));
        }
        renamed
    }

    pub(super) fn reserve(&mut self, additional: usize) {
        self.by_hash.reserve(additional);
    }

    /// Inserts `key` at `i` if absent from `keys[..i]`; returns `false` when `key` duplicates
    /// an earlier key.
    pub(super) fn insert_or_dup(
        &mut self,
        keys: &[RowKey],
        key: &RowKey,
        hash: u32,
        i: usize,
    ) -> bool {
        let idx = row_index_u32(i);
        match self.by_hash.entry(hash) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(idx);
                self.keys_heap_bytes = self.keys_heap_bytes.saturating_add(key.heap_bytes());
                true
            }
            std::collections::hash_map::Entry::Occupied(e) => {
                if keys[*e.get() as usize].as_str() == key.as_str()
                    || self.collided.contains_key(key.as_str())
                {
                    return false;
                }
                let owned = key.clone();
                self.collided_heap_bytes =
                    self.collided_heap_bytes.saturating_add(owned.heap_bytes());
                self.collided.insert(owned, idx);
                self.keys_heap_bytes = self.keys_heap_bytes.saturating_add(key.heap_bytes());
                true
            }
        }
    }

    /// Inserts `key` at index `i`, assuming `key` is not already present in `keys[..i]`.
    pub(super) fn insert(&mut self, keys: &[RowKey], key: &RowKey, i: usize) {
        self.insert_hashed(keys, key, Self::hash(key), i);
    }

    pub(super) fn insert_hashed(&mut self, keys: &[RowKey], key: &RowKey, hash: u32, i: usize) {
        let idx = row_index_u32(i);
        match self.by_hash.entry(hash) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(idx);
            }
            std::collections::hash_map::Entry::Occupied(e) => {
                debug_assert_ne!(
                    keys[*e.get() as usize].as_str(),
                    key.as_str(),
                    "virtual row keys must be unique"
                );
                let owned = key.clone();
                self.collided_heap_bytes =
                    self.collided_heap_bytes.saturating_add(owned.heap_bytes());
                let prev = self.collided.insert(owned, idx);
                debug_assert!(prev.is_none(), "virtual row keys must be unique");
            }
        }
        self.keys_heap_bytes = self.keys_heap_bytes.saturating_add(key.heap_bytes());
    }

    /// Removes all keys appended at `prev_len..keys.len()` in `O(added)` during delta rollback.
    pub(super) fn remove_tail(&mut self, keys: &[RowKey], prev_len: usize) {
        for key in keys[prev_len..].iter().rev() {
            let heap = key.heap_bytes();
            self.keys_heap_bytes = self.keys_heap_bytes.saturating_sub(heap);
            if self.collided.remove(key.as_str()).is_some() {
                self.collided_heap_bytes = self.collided_heap_bytes.saturating_sub(heap);
            } else {
                let hash = Self::hash(key);
                if self
                    .by_hash
                    .get(&hash)
                    .copied()
                    .is_some_and(|idx| idx as usize >= prev_len)
                {
                    self.by_hash.remove(&hash);
                }
            }
        }
    }

    /// Cached sum of spilled heap bytes owned by indexed [`RowKey`] values (`0` for inline keys).
    #[inline]
    pub(super) fn keys_heap_bytes(&self) -> usize {
        self.keys_heap_bytes
    }

    /// Estimated heap bytes retained by `by_hash` and `collided` lookup tables.
    #[inline]
    pub(super) fn estimated_bytes(&self) -> usize {
        self.by_hash
            .capacity()
            .saturating_mul(size_of::<(u32, u32)>() + 1)
            .saturating_add(
                self.collided
                    .capacity()
                    .saturating_mul(size_of::<(RowKey, u32)>() + 1),
            )
            .saturating_add(self.collided_heap_bytes)
    }

    /// Where `key` is in `keys` (those `self` was made of).
    pub(super) fn get(&self, keys: &[RowKey], key: &str) -> Option<usize> {
        self.get_hashed(keys, key, Self::hash(key))
    }

    pub(super) fn get_hashed(&self, keys: &[RowKey], key: &str, hash: u32) -> Option<usize> {
        let &idx = self.by_hash.get(&hash)?;
        let i = idx as usize;
        if keys[i].as_str() == key {
            return Some(i);
        }
        if self.collided.is_empty() {
            return None;
        }
        self.collided.get(key).map(|&idx| idx as usize)
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn by_hash_capacity(&self) -> usize {
        self.by_hash.capacity()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn collided_len(&self) -> usize {
        self.collided.len()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn collided_capacity(&self) -> usize {
        self.collided.capacity()
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn collided_heap_bytes(&self) -> usize {
        self.collided_heap_bytes
    }
}
