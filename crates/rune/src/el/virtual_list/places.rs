//! Hash-indexed row-key lookup and single-pass duplicate key renaming for virtual lists.

use crate::runtime::HashMap;

/// Each row's place in `keys`, found by its key's hash: a table of indices, not a second copy
/// of every key, so a list of 100,000 rows takes new keys without 100,000 allocations. A key whose
/// hash another key took first is kept by name.
#[derive(Debug, Default)]
pub(super) struct Places {
    by_hash: HashMap<u64, usize>,
    collided: HashMap<String, usize>,
    /// Running sum of `key.len()` across all indexed keys, kept in sync on key changes for O(1) gauges.
    keys_bytes: usize,
    /// Running sum of heap bytes in `collided` key strings.
    collided_bytes: usize,
}

impl Places {
    pub(super) fn with_capacity(cap: usize) -> Self {
        Places {
            by_hash: HashMap::with_capacity_and_hasher(cap, Default::default()),
            collided: HashMap::default(),
            keys_bytes: 0,
            collided_bytes: 0,
        }
    }

    pub(super) fn hash(key: &str) -> u64 {
        use std::hash::BuildHasher;
        rustc_hash::FxBuildHasher.hash_one(key)
    }

    /// Builds `Places` for `keys` in one pass, renaming any later duplicate `key#dup1`,
    /// `key#dup2`, ... in place (skipping names already taken). Returns `(places, renamed)`
    /// where each entry in `renamed` is `(index, original_key)`.
    pub(super) fn from_keys_deduping(keys: &mut [String]) -> (Places, Vec<(usize, String)>) {
        Self::from_keys_deduping_with(keys, Self::hash)
    }

    pub(super) fn from_keys_deduping_with(keys: &mut [String], hash_fn: impl Fn(&str) -> u64) -> (Places, Vec<(usize, String)>) {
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
        keys: &mut [String],
        dups: &[usize],
        hash_fn: impl Fn(&str) -> u64,
    ) -> Vec<(usize, String)> {
        use std::fmt::Write as _;
        let mut next_dup: HashMap<String, usize> =
            HashMap::with_capacity_and_hasher(dups.len(), Default::default());
        let mut renamed = Vec::with_capacity(dups.len());
        for &i in dups {
            let mut n = next_dup.get(&keys[i]).copied().unwrap_or(1);
            let mut candidate = String::with_capacity(keys[i].len() + 8);
            candidate.push_str(&keys[i]);
            candidate.push_str("#dup");
            let prefix_len = candidate.len();
            let (name, hash) = loop {
                candidate.truncate(prefix_len);
                write!(&mut candidate, "{n}").ok();
                let hash = hash_fn(&candidate);
                if self.get_hashed(keys, &candidate, hash).is_none() {
                    break (candidate, hash);
                }
                n += 1;
            };
            let old = std::mem::replace(&mut keys[i], name);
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
    pub(super) fn insert_or_dup(&mut self, keys: &[String], key: &str, hash: u64, i: usize) -> bool {
        match self.by_hash.entry(hash) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(i);
                self.keys_bytes = self.keys_bytes.saturating_add(key.len());
                true
            }
            std::collections::hash_map::Entry::Occupied(e) => {
                if keys[*e.get()] == key || self.collided.contains_key(key) {
                    return false;
                }
                let owned = key.to_owned();
                self.collided_bytes = self.collided_bytes.saturating_add(owned.capacity());
                self.collided.insert(owned, i);
                self.keys_bytes = self.keys_bytes.saturating_add(key.len());
                true
            }
        }
    }

    /// Inserts `key` at index `i`, assuming `key` is not already present in `keys[..i]`.
    pub(super) fn insert(&mut self, keys: &[String], key: &str, i: usize) {
        self.insert_hashed(keys, key, Self::hash(key), i);
    }

    pub(super) fn insert_hashed(&mut self, keys: &[String], key: &str, hash: u64, i: usize) {
        match self.by_hash.entry(hash) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(i);
            }
            std::collections::hash_map::Entry::Occupied(e) => {
                debug_assert_ne!(keys[*e.get()], key, "virtual row keys must be unique");
                let owned = key.to_owned();
                self.collided_bytes = self.collided_bytes.saturating_add(owned.capacity());
                let prev = self.collided.insert(owned, i);
                debug_assert!(prev.is_none(), "virtual row keys must be unique");
            }
        }
        self.keys_bytes = self.keys_bytes.saturating_add(key.len());
    }

    /// Cached sum of indexed row-key string bytes (updated only when keys change).
    #[inline]
    pub(super) fn keys_bytes(&self) -> usize {
        self.keys_bytes
    }

    /// Estimated heap bytes retained by `by_hash` and `collided` lookup tables.
    #[inline]
    pub(super) fn estimated_bytes(&self) -> usize {
        self.by_hash
            .capacity()
            .saturating_mul(size_of::<(u64, usize)>() + 1)
            .saturating_add(self.collided.capacity().saturating_mul(size_of::<(String, usize)>() + 1))
            .saturating_add(self.collided_bytes)
    }

    /// Where `key` is in `keys` (those `self` was made of).
    pub(super) fn get(&self, keys: &[String], key: &str) -> Option<usize> {
        self.get_hashed(keys, key, Self::hash(key))
    }

    pub(super) fn get_hashed(&self, keys: &[String], key: &str, hash: u64) -> Option<usize> {
        let &i = self.by_hash.get(&hash)?;
        if keys[i] == key {
            return Some(i);
        }
        if self.collided.is_empty() {
            return None;
        }
        self.collided.get(key).copied()
    }
}
