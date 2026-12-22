//! Compact open-addressing Robin-Hood hash map with backward-shift deletion.

use alloc::vec::Vec;
use core::borrow::Borrow;
use core::hash::{BuildHasher, Hash, Hasher};
use core::num::NonZeroU64;

use crate::{FxBuildHasher, TryReserveError, capacity_overflow};

mod entry;
mod iter;
mod traits;

pub use entry::{Entry, OccupiedEntry, VacantEntry};
pub use iter::{IntoIter, Iter, IterMut};

const MIN_BUCKETS: usize = 8;

/// Maps a 64-bit hash into `NonZeroU64` so `Option<Bucket<K, V>>` uses the zero
/// niche with no extra discriminant byte or padding.
#[inline]
const fn encode_hash(raw: u64) -> NonZeroU64 {
    match NonZeroU64::new(raw) {
        Some(nz) => nz,
        None => NonZeroU64::MIN,
    }
}

#[inline]
const fn desired_slot(hash: NonZeroU64, mask: usize) -> usize {
    (hash.get() as usize) & mask
}

#[inline]
const fn probe_distance(hash: NonZeroU64, slot: usize, mask: usize) -> usize {
    slot.wrapping_sub(desired_slot(hash, mask)) & mask
}

/// Maximum number of entries allowed at a given power-of-two bucket count using
/// a 3/4 load factor (`cap - cap / 4`). Always leaves at least one empty slot
/// whenever `bucket_count >= 2` so linear probing always terminates.
#[inline]
const fn max_load(bucket_count: usize) -> usize {
    if bucket_count == 0 {
        0
    } else if bucket_count < 4 {
        bucket_count - 1
    } else {
        bucket_count - (bucket_count >> 2)
    }
}

/// Smallest power-of-two bucket count (`0` or `>= MIN_BUCKETS`) satisfying
/// `max_load(cap) >= entries`, or `None` on overflow.
#[inline]
fn buckets_for_entries(entries: usize) -> Option<usize> {
    if entries == 0 {
        return Some(0);
    }
    let extra = entries.div_ceil(3);
    let min_buckets = entries.checked_add(extra)?;
    let cap = min_buckets.checked_next_power_of_two()?;
    Some(cap.max(MIN_BUCKETS))
}

/// Inserts a bucket known not to be present in `buckets`, returning the slot
/// index where the initial `incoming` entry was placed.
fn place_unique<K, V>(
    buckets: &mut [Option<Bucket<K, V>>],
    mut incoming: Bucket<K, V>,
    mut slot: usize,
    mut dist: usize,
) -> usize {
    let mask = buckets.len() - 1;
    let mut first_slot = None;
    loop {
        match &mut buckets[slot] {
            None => {
                buckets[slot] = Some(incoming);
                return first_slot.unwrap_or(slot);
            }
            Some(existing) => {
                let existing_dist = probe_distance(existing.hash, slot, mask);
                if existing_dist < dist {
                    core::mem::swap(existing, &mut incoming);
                    if first_slot.is_none() {
                        first_slot = Some(slot);
                    }
                    dist = existing_dist;
                }
            }
        }
        slot = (slot + 1) & mask;
        dist += 1;
    }
}

#[derive(Clone)]
pub(super) struct Bucket<K, V> {
    hash: NonZeroU64,
    key: K,
    value: V,
}

/// Compact open-addressing Robin-Hood hash map with a 3/4 max load factor and
/// zero-tombstone backward-shift deletion.
///
/// Defaults to [`FxBuildHasher`] (fast, non-cryptographic; intended for trusted
/// internal keys).
#[derive(Clone)]
pub struct FlatMap<K, V, S = FxBuildHasher> {
    buckets: Vec<Option<Bucket<K, V>>>,
    len: usize,
    hasher: S,
}

impl<K, V> FlatMap<K, V, FxBuildHasher> {
    /// Creates an empty [`FlatMap`] without allocating.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self::with_hasher(FxBuildHasher)
    }

    /// Creates an empty [`FlatMap`] with space for at least `capacity` entries
    /// without rehashing.
    #[inline]
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_and_hasher(capacity, FxBuildHasher)
    }
}

impl<K, V, S> FlatMap<K, V, S> {
    /// Creates an empty [`FlatMap`] using `hasher` without allocating.
    #[inline]
    #[must_use]
    pub const fn with_hasher(hasher: S) -> Self {
        Self {
            buckets: Vec::new(),
            len: 0,
            hasher,
        }
    }

    /// Creates an empty [`FlatMap`] using `hasher` with space for at least
    /// `capacity` entries without rehashing.
    #[must_use]
    pub fn with_capacity_and_hasher(capacity: usize, hasher: S) -> Self {
        let mut map = Self::with_hasher(hasher);
        if capacity > 0 {
            map.reserve(capacity);
        }
        map
    }

    /// Returns a reference to the map's [`BuildHasher`].
    #[inline]
    #[must_use]
    pub fn hasher(&self) -> &S {
        &self.hasher
    }

    /// Returns the number of entries in the map.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the map contains no entries.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the number of entries the map can hold without reallocating.
    #[inline]
    #[must_use]
    pub fn capacity(&self) -> usize {
        max_load(self.buckets.len())
    }

    /// Returns the underlying power-of-two bucket slot count (`0` when
    /// unallocated).
    #[inline]
    #[must_use]
    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    /// Reserves capacity for at least `additional` more entries.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn reserve(&mut self, additional: usize) {
        if let Err(err) = self.try_reserve(additional) {
            panic!("FlatMap allocation failed: {err}");
        }
    }

    /// Fallibly reserves capacity for at least `additional` more entries,
    /// leaving the map unchanged if allocation fails or overflows.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        let required = self
            .len
            .checked_add(additional)
            .ok_or_else(capacity_overflow)?;
        let target = buckets_for_entries(required).ok_or_else(capacity_overflow)?;
        if target > self.buckets.len() {
            self.try_rehash(target)?;
        }
        Ok(())
    }

    /// Shrinks the underlying bucket table to fit the current number of
    /// entries, freeing the allocation entirely when empty.
    pub fn shrink_to_fit(&mut self) {
        if let Some(target) = buckets_for_entries(self.len) {
            if target < self.buckets.len() {
                self.try_rehash(target).ok();
            }
        }
    }

    /// Removes all entries while retaining the allocated bucket table.
    ///
    /// If a key or value's `Drop` implementation panics, an unwind guard
    /// empties all remaining slots and leaves `len == 0` so no broken
    /// Robin-Hood probe chain can be observed.
    pub fn clear(&mut self) {
        struct ClearGuard<'a, K, V> {
            buckets: &'a mut [Option<Bucket<K, V>>],
            next: usize,
        }
        impl<K, V> Drop for ClearGuard<'_, K, V> {
            fn drop(&mut self) {
                while self.next < self.buckets.len() {
                    let idx = self.next;
                    self.next += 1;
                    let bucket = self.buckets[idx].take();
                    drop(bucket);
                }
            }
        }
        if self.len == 0 {
            return;
        }
        self.len = 0;
        let mut guard = ClearGuard {
            buckets: &mut self.buckets,
            next: 0,
        };
        while guard.next < guard.buckets.len() {
            let idx = guard.next;
            guard.next += 1;
            let bucket = guard.buckets[idx].take();
            drop(bucket);
        }
    }

    /// Retains only the entries for which `f` returns `true`, visiting each
    /// entry exactly once.
    pub fn retain<F: FnMut(&K, &mut V) -> bool>(&mut self, mut f: F) {
        if self.len == 0 {
            return;
        }
        let bucket_count = self.buckets.len();
        let mask = bucket_count - 1;
        // Start right after an empty slot so backward-shift deletion never pulls
        // an already-visited entry across the wrap-around boundary.
        let Some(start) = self.buckets.iter().position(Option::is_none) else {
            return;
        };
        let mut offset = 1;
        while offset < bucket_count {
            let slot = (start + offset) & mask;
            let keep = match &mut self.buckets[slot] {
                Some(bucket) => f(&bucket.key, &mut bucket.value),
                None => {
                    offset += 1;
                    continue;
                }
            };
            if keep {
                offset += 1;
            } else {
                self.remove_at(slot);
            }
        }
    }

    /// Visits all `(&K, &V)` pairs in arbitrary bucket order.
    #[inline]
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter::new(self.buckets.iter(), self.len)
    }

    /// Visits all `(&K, &mut V)` pairs in arbitrary bucket order.
    #[inline]
    pub fn iter_mut(&mut self) -> IterMut<'_, K, V> {
        IterMut::new(self.buckets.iter_mut(), self.len)
    }

    /// Visits all keys in arbitrary bucket order.
    #[inline]
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &K> + Clone {
        self.iter().map(|(k, _)| k)
    }

    /// Visits all values in arbitrary bucket order.
    #[inline]
    pub fn values(&self) -> impl ExactSizeIterator<Item = &V> + Clone {
        self.iter().map(|(_, v)| v)
    }

    /// Visits all mutable values in arbitrary bucket order.
    #[inline]
    pub fn values_mut(&mut self) -> impl ExactSizeIterator<Item = &mut V> {
        self.iter_mut().map(|(_, v)| v)
    }

    #[cold]
    #[inline(never)]
    fn grow_one(&mut self) {
        let next = self
            .buckets
            .len()
            .checked_mul(2)
            .unwrap_or(0)
            .max(MIN_BUCKETS);
        if self.buckets.len() >= next {
            panic!("FlatMap capacity overflow");
        }
        if let Err(err) = self.try_rehash(next) {
            panic!("FlatMap allocation failed: {err}");
        }
    }

    fn try_rehash(&mut self, new_bucket_count: usize) -> Result<(), TryReserveError> {
        if new_bucket_count == 0 {
            debug_assert_eq!(self.len, 0);
            self.buckets = Vec::new();
            return Ok(());
        }
        debug_assert!(new_bucket_count.is_power_of_two());
        debug_assert!(self.len <= max_load(new_bucket_count));
        let mut new_buckets = Vec::new();
        new_buckets.try_reserve_exact(new_bucket_count)?;
        new_buckets.resize_with(new_bucket_count, || None);
        let mask = new_bucket_count - 1;
        let old_buckets = core::mem::replace(&mut self.buckets, new_buckets);
        for bucket in old_buckets.into_iter().flatten() {
            let start = desired_slot(bucket.hash, mask);
            place_unique(&mut self.buckets, bucket, start, 0);
        }
        Ok(())
    }

    fn remove_at(&mut self, mut slot: usize) -> Bucket<K, V> {
        let removed = self.buckets[slot]
            .take()
            .expect("FlatMap::remove_at called on empty slot");
        self.len -= 1;
        let mask = self.buckets.len() - 1;
        loop {
            let next = (slot + 1) & mask;
            match &self.buckets[next] {
                None => break,
                Some(bucket) if probe_distance(bucket.hash, next, mask) == 0 => break,
                Some(_) => {}
            }
            self.buckets.swap(slot, next);
            slot = next;
        }
        removed
    }
}

impl<K, V, S> FlatMap<K, V, S>
where
    K: Hash + Eq,
    S: BuildHasher,
{
    #[inline]
    fn hash_key<Q: Hash + ?Sized>(&self, key: &Q) -> NonZeroU64 {
        let mut state = self.hasher.build_hasher();
        key.hash(&mut state);
        encode_hash(state.finish())
    }

    fn find_slot<Q>(&self, hash: NonZeroU64, key: &Q) -> Option<usize>
    where
        K: Borrow<Q>,
        Q: Eq + ?Sized,
    {
        let bucket_count = self.buckets.len();
        if bucket_count == 0 {
            return None;
        }
        let mask = bucket_count - 1;
        let mut slot = desired_slot(hash, mask);
        let mut dist = 0;
        loop {
            match &self.buckets[slot] {
                None => return None,
                Some(bucket) => {
                    if bucket.hash == hash && bucket.key.borrow() == key {
                        return Some(slot);
                    }
                    if probe_distance(bucket.hash, slot, mask) < dist {
                        return None;
                    }
                }
            }
            slot = (slot + 1) & mask;
            dist += 1;
        }
    }

    /// Returns `true` if the map contains a value for `key`.
    #[inline]
    #[must_use]
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.get(key).is_some()
    }

    /// Returns a reference to the value corresponding to `key`.
    #[inline]
    #[must_use]
    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if self.len == 0 {
            return None;
        }
        let hash = self.hash_key(key);
        let slot = self.find_slot(hash, key)?;
        self.buckets[slot].as_ref().map(|bucket| &bucket.value)
    }

    /// Returns the stored key-value pair corresponding to `key`.
    #[inline]
    #[must_use]
    pub fn get_key_value<Q>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if self.len == 0 {
            return None;
        }
        let hash = self.hash_key(key);
        let slot = self.find_slot(hash, key)?;
        self.buckets[slot]
            .as_ref()
            .map(|bucket| (&bucket.key, &bucket.value))
    }

    /// Returns a mutable reference to the value corresponding to `key`.
    #[inline]
    #[must_use]
    pub fn get_mut<Q>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if self.len == 0 {
            return None;
        }
        let hash = self.hash_key(key);
        let slot = self.find_slot(hash, key)?;
        self.buckets[slot].as_mut().map(|bucket| &mut bucket.value)
    }

    /// Inserts a key-value pair, returning the previous value if `key` was
    /// already present (without updating the stored key or growing when full).
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        let hash = self.hash_key(&key);
        if self.len >= max_load(self.buckets.len()) {
            if let Some(slot) = self.find_slot(hash, &key) {
                let existing = self.buckets[slot]
                    .as_mut()
                    .expect("FlatMap::find_slot returned empty slot");
                return Some(core::mem::replace(&mut existing.value, value));
            }
            self.grow_one();
        }
        let mask = self.buckets.len() - 1;
        let mut slot = desired_slot(hash, mask);
        let mut incoming = Bucket { hash, key, value };
        let mut dist = 0;
        loop {
            match &mut self.buckets[slot] {
                None => {
                    self.buckets[slot] = Some(incoming);
                    self.len += 1;
                    return None;
                }
                Some(existing) => {
                    if existing.hash == incoming.hash && existing.key == incoming.key {
                        return Some(core::mem::replace(&mut existing.value, incoming.value));
                    }
                    let existing_dist = probe_distance(existing.hash, slot, mask);
                    if existing_dist < dist {
                        core::mem::swap(existing, &mut incoming);
                        let next_slot = (slot + 1) & mask;
                        place_unique(&mut self.buckets, incoming, next_slot, existing_dist + 1);
                        self.len += 1;
                        return None;
                    }
                }
            }
            slot = (slot + 1) & mask;
            dist += 1;
        }
    }

    pub(crate) fn replace_key(&mut self, key: K, value: V) -> Option<K> {
        let hash = self.hash_key(&key);
        if let Some(slot) = self.find_slot(hash, &key) {
            let bucket = self.buckets[slot]
                .as_mut()
                .expect("FlatMap::find_slot returned empty slot");
            bucket.value = value;
            return Some(core::mem::replace(&mut bucket.key, key));
        }
        if self.len >= max_load(self.buckets.len()) {
            self.grow_one();
        }
        let mask = self.buckets.len() - 1;
        let start = desired_slot(hash, mask);
        place_unique(&mut self.buckets, Bucket { hash, key, value }, start, 0);
        self.len += 1;
        None
    }

    /// Removes `key` from the map, returning its stored value if present.
    #[inline]
    pub fn remove<Q>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.remove_entry(key).map(|(_, value)| value)
    }

    /// Removes `key` from the map, returning the stored key and value if
    /// present.
    pub fn remove_entry<Q>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        if self.len == 0 {
            return None;
        }
        let hash = self.hash_key(key);
        let slot = self.find_slot(hash, key)?;
        let bucket = self.remove_at(slot);
        Some((bucket.key, bucket.value))
    }

    /// Returns the entry for `key` for in-place inspection or manipulation.
    /// Does not allocate if `key` is absent until [`VacantEntry::insert`] is
    /// called.
    pub fn entry(&mut self, key: K) -> Entry<'_, K, V, S> {
        let hash = self.hash_key(&key);
        if let Some(slot) = self.find_slot(hash, &key) {
            Entry::Occupied(OccupiedEntry::new(self, slot))
        } else {
            Entry::Vacant(VacantEntry::new(self, key, hash))
        }
    }
}
