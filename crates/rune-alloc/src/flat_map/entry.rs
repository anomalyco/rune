//! Entry API for [`super::FlatMap`].

use core::fmt;
use core::num::NonZeroU64;

use super::{Bucket, FlatMap, desired_slot, max_load, place_unique};
use crate::FxBuildHasher;

/// View into a single entry in a [`FlatMap`], which may be occupied or vacant.
pub enum Entry<'a, K, V, S = FxBuildHasher> {
    /// An occupied entry.
    Occupied(OccupiedEntry<'a, K, V, S>),
    /// A vacant entry.
    Vacant(VacantEntry<'a, K, V, S>),
}

impl<'a, K, V, S> Entry<'a, K, V, S> {
    /// Returns a reference to this entry's key.
    #[inline]
    #[must_use]
    pub fn key(&self) -> &K {
        match self {
            Self::Occupied(entry) => entry.key(),
            Self::Vacant(entry) => entry.key(),
        }
    }

    /// Inserts `default` if empty and returns a mutable reference to the value.
    #[inline]
    pub fn or_insert(self, default: V) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(default),
        }
    }

    /// Inserts the value returned by `default` if empty and returns a mutable
    /// reference to it.
    #[inline]
    pub fn or_insert_with<F: FnOnce() -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(default()),
        }
    }

    /// Inserts the value returned by `default(key)` if empty and returns a
    /// mutable reference to it.
    #[inline]
    pub fn or_insert_with_key<F: FnOnce(&K) -> V>(self, default: F) -> &'a mut V {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => {
                let value = default(entry.key());
                entry.insert(value)
            }
        }
    }

    /// Provides in-place mutable access to an occupied entry before inserting.
    #[inline]
    #[must_use]
    pub fn and_modify<F: FnOnce(&mut V)>(mut self, f: F) -> Self {
        if let Self::Occupied(entry) = &mut self {
            f(entry.get_mut());
        }
        self
    }

    /// Inserts `V::default()` if empty and returns a mutable reference to it.
    #[inline]
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(V::default()),
        }
    }
}

impl<K: fmt::Debug, V: fmt::Debug, S> fmt::Debug for Entry<'_, K, V, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Occupied(entry) => f.debug_tuple("Occupied").field(entry).finish(),
            Self::Vacant(entry) => f.debug_tuple("Vacant").field(entry).finish(),
        }
    }
}

/// View into an occupied entry in a [`FlatMap`].
pub struct OccupiedEntry<'a, K, V, S = FxBuildHasher> {
    map: &'a mut FlatMap<K, V, S>,
    slot: usize,
}

impl<'a, K, V, S> OccupiedEntry<'a, K, V, S> {
    #[inline]
    pub(super) fn new(map: &'a mut FlatMap<K, V, S>, slot: usize) -> Self {
        Self { map, slot }
    }

    #[inline]
    fn bucket(&self) -> &Bucket<K, V> {
        self.map.buckets[self.slot]
            .as_ref()
            .expect("OccupiedEntry slot must be occupied")
    }

    /// Returns a reference to the key in the entry.
    #[inline]
    #[must_use]
    pub fn key(&self) -> &K {
        &self.bucket().key
    }

    /// Returns a reference to the value in the entry.
    #[inline]
    #[must_use]
    pub fn get(&self) -> &V {
        &self.bucket().value
    }

    /// Returns a mutable reference to the value in the entry.
    #[inline]
    #[must_use]
    pub fn get_mut(&mut self) -> &mut V {
        &mut self.map.buckets[self.slot]
            .as_mut()
            .expect("OccupiedEntry slot must be occupied")
            .value
    }

    /// Converts the entry into a mutable reference to its value.
    #[inline]
    #[must_use]
    pub fn into_mut(self) -> &'a mut V {
        &mut self.map.buckets[self.slot]
            .as_mut()
            .expect("OccupiedEntry slot must be occupied")
            .value
    }

    /// Replaces the entry's value and returns the old value.
    #[inline]
    pub fn insert(&mut self, value: V) -> V {
        core::mem::replace(self.get_mut(), value)
    }

    /// Removes the entry and returns its value.
    #[inline]
    pub fn remove(self) -> V {
        self.remove_entry().1
    }

    /// Removes the entry and returns its key and value.
    #[inline]
    pub fn remove_entry(self) -> (K, V) {
        let bucket = self.map.remove_at(self.slot);
        (bucket.key, bucket.value)
    }
}

impl<K: fmt::Debug, V: fmt::Debug, S> fmt::Debug for OccupiedEntry<'_, K, V, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OccupiedEntry")
            .field("key", self.key())
            .field("value", self.get())
            .finish()
    }
}

/// View into a vacant entry in a [`FlatMap`].
pub struct VacantEntry<'a, K, V, S = FxBuildHasher> {
    map: &'a mut FlatMap<K, V, S>,
    key: K,
    hash: NonZeroU64,
}

impl<'a, K, V, S> VacantEntry<'a, K, V, S> {
    #[inline]
    pub(super) fn new(map: &'a mut FlatMap<K, V, S>, key: K, hash: NonZeroU64) -> Self {
        Self { map, key, hash }
    }

    /// Returns a reference to the key that would be inserted.
    #[inline]
    #[must_use]
    pub fn key(&self) -> &K {
        &self.key
    }

    /// Takes ownership of the key without inserting.
    #[inline]
    #[must_use]
    pub fn into_key(self) -> K {
        self.key
    }

    /// Inserts `value` for this key and returns a mutable reference to it.
    pub fn insert(self, value: V) -> &'a mut V {
        if self.map.len >= max_load(self.map.buckets.len()) {
            self.map.grow_one();
        }
        let mask = self.map.buckets.len() - 1;
        let start = desired_slot(self.hash, mask);
        let bucket = Bucket {
            hash: self.hash,
            key: self.key,
            value,
        };
        let placed = place_unique(&mut self.map.buckets, bucket, start, 0);
        self.map.len += 1;
        &mut self.map.buckets[placed]
            .as_mut()
            .expect("just-inserted bucket must be occupied")
            .value
    }
}

impl<K: fmt::Debug, V, S> fmt::Debug for VacantEntry<'_, K, V, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VacantEntry")
            .field("key", &self.key)
            .finish()
    }
}
