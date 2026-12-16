//! Hash-indexed row-key lookup and single-pass duplicate key renaming for virtual lists.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::ops::Range;

use super::RowKey;
use rune_core::HashMap;

/// Random-access view over a row-key sequence (`[RowKey]`, `Vec<RowKey>`, or `VecDeque<RowKey>`).
#[doc(hidden)] pub trait KeyLookup {
    fn key_len(&self) -> usize;
    fn key_at(&self, index: usize) -> &RowKey;
}

impl KeyLookup for [RowKey] {
    #[inline(always)]
    fn key_len(&self) -> usize {
        self.len()
    }

    #[inline(always)]
    fn key_at(&self, index: usize) -> &RowKey {
        &self[index]
    }
}

impl KeyLookup for Vec<RowKey> {
    #[inline(always)]
    fn key_len(&self) -> usize {
        self.len()
    }

    #[inline(always)]
    fn key_at(&self, index: usize) -> &RowKey {
        &self[index]
    }
}

impl KeyLookup for VecDeque<RowKey> {
    #[inline(always)]
    fn key_len(&self) -> usize {
        self.len()
    }

    #[inline(always)]
    fn key_at(&self, index: usize) -> &RowKey {
        &self[index]
    }
}

#[inline]
#[doc(hidden)] pub fn assert_row_count_fits_u32(len: usize) {
    assert!(u32::try_from(len).is_ok(), "VirtualList row count exceeds u32::MAX");
}

#[inline]
fn row_index_u32(i: usize) -> u32 {
    u32::try_from(i).expect("VirtualList row index exceeds u32::MAX")
}

#[inline]
fn wrapping_delta_u32(delta: isize) -> u32 {
    if delta >= 0 {
        u32::try_from(delta).expect("VirtualList splice delta exceeds u32::MAX")
    } else {
        u32::try_from(-delta)
            .expect("VirtualList splice delta exceeds u32::MAX")
            .wrapping_neg()
    }
}

/// Each row's place in `keys`, found by its key's 32-bit hash: a compact `(u32, u32)` table of
/// indices (`9 B/bucket`), not a second copy of every key, so a list of 100,000 rows takes new
/// keys without 100,000 allocations. Any key whose 32-bit hash another key took first routes
/// losslessly into `collided`.
///
/// Stored indices live in a wrapping `u32` coordinate space shifted by `head_offset`
/// (`live = raw.wrapping_add(head_offset)`), so prepends and pop-fronts shift every existing row
/// index in `O(1)` without touching any buckets.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct Places {
    by_hash: HashMap<u32, u32>,
    collided: HashMap<RowKey, u32>,
    head_offset: u32,
    /// Running sum of spilled heap bytes across all indexed [`RowKey`] values (`0` for inline
    /// keys), kept in sync on key changes for `O(1)` gauges.
    keys_heap_bytes: usize,
    /// Running sum of spilled heap bytes in `collided` [`RowKey`] keys.
    collided_heap_bytes: usize,
}

impl Places {
    #[doc(hidden)] pub fn with_capacity(cap: usize) -> Self {
        assert_row_count_fits_u32(cap);
        Places {
            by_hash: HashMap::with_capacity_and_hasher(cap, Default::default()),
            collided: HashMap::default(),
            head_offset: 0,
            keys_heap_bytes: 0,
            collided_heap_bytes: 0,
        }
    }

    #[inline]
    fn decode(&self, raw: u32) -> usize {
        raw.wrapping_add(self.head_offset) as usize
    }

    #[doc(hidden)] pub fn hash(key: &str) -> u32 {
        use std::hash::BuildHasher;
        let h = rune_core::fx::FxBuildHasher.hash_one(key);
        (h ^ (h >> 32)) as u32
    }

    /// Builds `Places` for `keys` in one pass, renaming any later duplicate `key#dup1`,
    /// `key#dup2`, ... in place (skipping names already taken). Returns `(places, renamed)`
    /// where each entry in `renamed` is `(index, original_key)`.
    #[doc(hidden)] pub fn from_keys_deduping(keys: &mut [RowKey]) -> (Places, Vec<(usize, String)>) {
        Self::from_keys_deduping_with(keys, Self::hash)
    }

    #[doc(hidden)] pub fn from_keys_deduping_with(
        keys: &mut [RowKey],
        hash_fn: impl Fn(&str) -> u32,
    ) -> (Places, Vec<(usize, String)>) {
        assert_row_count_fits_u32(keys.len());
        let mut places = Places::with_capacity(keys.len());
        let mut dups = Vec::new();
        for i in 0..keys.len() {
            let hash = hash_fn(&keys[i]);
            if !places.insert_or_dup(&*keys, &keys[i], hash, i) {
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
    #[doc(hidden)] pub fn finish_deduping(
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
                if self.get_hashed(&*keys, &candidate, hash).is_none() {
                    break hash;
                }
                n += 1;
            };
            let old = std::mem::replace(&mut keys[i], RowKey::new(&candidate)).into_string();
            self.insert_hashed(&*keys, &keys[i], hash, i);
            if let Some(slot) = next_dup.get_mut(&old) {
                *slot = n + 1;
            } else {
                next_dup.insert(old.clone(), n + 1);
            }
            renamed.push((i, old));
        }
        renamed
    }

    #[doc(hidden)] pub fn reserve(&mut self, additional: usize) {
        self.by_hash.reserve(additional);
    }

    /// Inserts `key` at `i` if absent from `keys[..i]`; returns `false` when `key` duplicates
    /// an earlier key.
    #[doc(hidden)] pub fn insert_or_dup<K: KeyLookup + ?Sized>(
        &mut self,
        keys: &K,
        key: &RowKey,
        hash: u32,
        i: usize,
    ) -> bool {
        let head = self.head_offset;
        let raw = row_index_u32(i).wrapping_sub(head);
        match self.by_hash.entry(hash) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(raw);
                self.keys_heap_bytes = self.keys_heap_bytes.saturating_add(key.heap_bytes());
                true
            }
            std::collections::hash_map::Entry::Occupied(e) => {
                if keys.key_at(e.get().wrapping_add(head) as usize).as_bytes() == key.as_bytes()
                    || self.collided.contains_key(key.as_str())
                {
                    return false;
                }
                let owned = key.clone();
                self.collided_heap_bytes =
                    self.collided_heap_bytes.saturating_add(owned.heap_bytes());
                self.collided.insert(owned, raw);
                self.keys_heap_bytes = self.keys_heap_bytes.saturating_add(key.heap_bytes());
                true
            }
        }
    }

    /// Inserts `key` at index `i`, assuming `key` is not already present in `keys`.
    #[doc(hidden)] pub fn insert<K: KeyLookup + ?Sized>(&mut self, keys: &K, key: &RowKey, i: usize) {
        self.insert_hashed(keys, key, Self::hash(key), i);
    }

    #[doc(hidden)] pub fn insert_hashed<K: KeyLookup + ?Sized>(
        &mut self,
        keys: &K,
        key: &RowKey,
        hash: u32,
        i: usize,
    ) {
        let head = self.head_offset;
        let raw = row_index_u32(i).wrapping_sub(head);
        match self.by_hash.entry(hash) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(raw);
            }
            std::collections::hash_map::Entry::Occupied(e) => {
                debug_assert_ne!(
                    keys.key_at(e.get().wrapping_add(head) as usize).as_bytes(),
                    key.as_bytes(),
                    "virtual row keys must be unique"
                );
                let owned = key.clone();
                self.collided_heap_bytes =
                    self.collided_heap_bytes.saturating_add(owned.heap_bytes());
                let prev = self.collided.insert(owned, raw);
                debug_assert!(prev.is_none(), "virtual row keys must be unique");
            }
        }
        self.keys_heap_bytes = self.keys_heap_bytes.saturating_add(key.heap_bytes());
    }

    /// Removes `key` from `self` while `keys` still holds pre-splice indices, promoting any
    /// surviving collided key with the same 32-bit hash back into `by_hash`.
    fn remove_key_with<K: KeyLookup + ?Sized>(
        &mut self,
        keys: &K,
        key: &RowKey,
        hash_fn: &impl Fn(&str) -> u32,
    ) {
        let heap = key.heap_bytes();
        self.keys_heap_bytes = self.keys_heap_bytes.saturating_sub(heap);
        if self.collided.remove(key.as_str()).is_some() {
            self.collided_heap_bytes = self.collided_heap_bytes.saturating_sub(heap);
            return;
        }
        let hash = hash_fn(key);
        let Some(&raw) = self.by_hash.get(&hash) else { return };
        let i = self.decode(raw);
        if keys.key_at(i).as_bytes() != key.as_bytes() {
            return;
        }
        if self.collided.is_empty() {
            self.by_hash.remove(&hash);
            return;
        }
        let promote = self.collided.keys().find(|ck| hash_fn(ck) == hash).cloned();
        if let Some(ck) = promote
            && let Some(c_raw) = self.collided.remove(&ck)
        {
            self.collided_heap_bytes =
                self.collided_heap_bytes.saturating_sub(ck.heap_bytes());
            self.by_hash.insert(hash, c_raw);
        } else {
            self.by_hash.remove(&hash);
        }
    }

    /// Updates a single surviving key's stored index by `add_raw`. Checks `collided` BEFORE
    /// `by_hash` because `by_hash` and `collided` are strictly disjoint: checking `collided`
    /// first guarantees a colliding secondary key never matches an already-shifted primary bucket.
    #[inline]
    fn adjust_live_index_with(
        &mut self,
        key: &RowKey,
        live_i: usize,
        add_raw: u32,
        hash_fn: &impl Fn(&str) -> u32,
    ) {
        if !self.collided.is_empty()
            && let Some(raw) = self.collided.get_mut(key.as_str())
        {
            *raw = raw.wrapping_add(add_raw);
            return;
        }
        let head = self.head_offset;
        let hash = hash_fn(key);
        if let Some(raw) = self.by_hash.get_mut(&hash)
            && (raw.wrapping_add(head) as usize) == live_i
        {
            *raw = raw.wrapping_add(add_raw);
        }
    }

    /// Shifts surviving indices after `keys[prefix..old_hi]` have been removed and before
    /// `splice_deque` runs: `O(1)` for prepend/pop-front/append/truncate, `O(min(prefix, suffix))`
    /// near either end (iterating in the collision-free direction), and a zero-alloc linear
    /// `values_mut` sweep for deep mid-list edits.
    fn shift_after_remove_with<K: KeyLookup + ?Sized>(
        &mut self,
        keys: &K,
        prefix: usize,
        old_hi: usize,
        delta: isize,
        hash_fn: &impl Fn(&str) -> u32,
    ) {
        if delta == 0 {
            return;
        }
        let delta_u32 = wrapping_delta_u32(delta);
        let len = keys.key_len();
        let suffix = len - old_hi;
        if prefix == 0 {
            self.head_offset = self.head_offset.wrapping_add(delta_u32);
            return;
        }
        if suffix == 0 {
            return;
        }
        let small_side_limit = self.by_hash.len() / 8;
        if prefix < suffix && prefix <= small_side_limit {
            let neg_delta = delta_u32.wrapping_neg();
            if delta < 0 {
                for i in (0..prefix).rev() {
                    self.adjust_live_index_with(keys.key_at(i), i, neg_delta, hash_fn);
                }
            } else {
                for i in 0..prefix {
                    self.adjust_live_index_with(keys.key_at(i), i, neg_delta, hash_fn);
                }
            }
            self.head_offset = self.head_offset.wrapping_add(delta_u32);
            return;
        }
        if suffix <= small_side_limit {
            if delta > 0 {
                for i in (old_hi..len).rev() {
                    self.adjust_live_index_with(keys.key_at(i), i, delta_u32, hash_fn);
                }
            } else {
                for i in old_hi..len {
                    self.adjust_live_index_with(keys.key_at(i), i, delta_u32, hash_fn);
                }
            }
            return;
        }
        let head = self.head_offset;
        for raw in self.by_hash.values_mut() {
            if (raw.wrapping_add(head) as usize) >= old_hi {
                *raw = raw.wrapping_add(delta_u32);
            }
        }
        for raw in self.collided.values_mut() {
            if (raw.wrapping_add(head) as usize) >= old_hi {
                *raw = raw.wrapping_add(delta_u32);
            }
        }
    }

    /// Splices `new_keys` into `keys[range]` and updates `self` in place without rebuilding the
    /// hash table. Caller guarantees `new_keys` contains no duplicates within itself or against
    /// surviving keys outside `range`.
    #[doc(hidden)] pub fn splice_range(
        &mut self,
        keys: &mut VecDeque<RowKey>,
        range: Range<usize>,
        new_keys: impl ExactSizeIterator<Item = RowKey> + DoubleEndedIterator,
    ) {
        self.splice_range_with(keys, range, new_keys, Self::hash);
    }

    #[doc(hidden)] pub fn splice_range_with(
        &mut self,
        keys: &mut VecDeque<RowKey>,
        range: Range<usize>,
        new_keys: impl ExactSizeIterator<Item = RowKey> + DoubleEndedIterator,
        hash_fn: impl Fn(&str) -> u32,
    ) {
        let old_len = keys.len();
        let added = new_keys.len();
        let new_len = old_len - range.len() + added;
        assert_row_count_fits_u32(new_len);
        let delta = added as isize - range.len() as isize;
        for idx in range.clone() {
            self.remove_key_with(&*keys, &keys[idx], &hash_fn);
        }
        self.shift_after_remove_with(&*keys, range.start, range.end, delta, &hash_fn);
        super::splice::splice_deque(keys, range.clone(), new_keys);
        if added > 0 {
            self.reserve(added);
            for idx in range.start..range.start + added {
                let hash = hash_fn(&keys[idx]);
                self.insert_hashed(&*keys, &keys[idx], hash, idx);
            }
        }
        if delta < 0 {
            let len = self.by_hash.len();
            if self.by_hash.capacity() > 256 && self.by_hash.capacity() > len.saturating_mul(4) {
                self.by_hash.shrink_to(len.saturating_mul(2).max(256));
            }
            if self.collided.is_empty() && self.collided.capacity() > 0 {
                self.collided.shrink_to_fit();
            }
        }
    }

    /// Removes all keys appended at `prev_len..keys.len()` in `O(added)` during delta rollback.
    #[doc(hidden)] pub fn remove_tail<K: KeyLookup + ?Sized>(&mut self, keys: &K, prev_len: usize) {
        for idx in (prev_len..keys.key_len()).rev() {
            let key = keys.key_at(idx);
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
                    .is_some_and(|raw| self.decode(raw) >= prev_len)
                {
                    self.by_hash.remove(&hash);
                }
            }
        }
    }

    /// Cached sum of spilled heap bytes owned by indexed [`RowKey`] values (`0` for inline keys).
    #[inline]
    #[doc(hidden)] pub fn keys_heap_bytes(&self) -> usize {
        self.keys_heap_bytes
    }

    /// Estimated heap bytes retained by `by_hash` and `collided` lookup tables.
    #[inline]
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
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
    #[doc(hidden)] pub fn get<K: KeyLookup + ?Sized>(&self, keys: &K, key: &str) -> Option<usize> {
        self.get_hashed(keys, key, Self::hash(key))
    }

    #[doc(hidden)] pub fn get_hashed<K: KeyLookup + ?Sized>(
        &self,
        keys: &K,
        key: &str,
        hash: u32,
    ) -> Option<usize> {
        let &raw = self.by_hash.get(&hash)?;
        let i = self.decode(raw);
        if keys.key_at(i).as_bytes() == key.as_bytes() {
            return Some(i);
        }
        if self.collided.is_empty() {
            return None;
        }
        self.collided.get(key).map(|&raw| self.decode(raw))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn by_hash_capacity(&self) -> usize {
        self.by_hash.capacity()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn collided_len(&self) -> usize {
        self.collided.len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn collided_capacity(&self) -> usize {
        self.collided.capacity()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn collided_heap_bytes(&self) -> usize {
        self.collided_heap_bytes
    }
}