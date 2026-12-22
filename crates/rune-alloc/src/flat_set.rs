//! Compact open-addressing Robin-Hood hash set backed by [`crate::FlatMap`].

use core::borrow::Borrow;
use core::fmt;
use core::hash::{BuildHasher, Hash};
use core::iter::FusedIterator;

use crate::{FlatMap, FxBuildHasher, IntoIter, Iter, TryReserveError};

/// Compact hash set implemented as a thin wrapper over `FlatMap<K, (), S>`.
///
/// Defaults to [`FxBuildHasher`] (fast, non-cryptographic; intended for trusted
/// internal keys).
#[derive(Clone)]
pub struct FlatSet<K, S = FxBuildHasher> {
    map: FlatMap<K, (), S>,
}

impl<K> FlatSet<K, FxBuildHasher> {
    /// Creates an empty [`FlatSet`] without allocating.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self::with_hasher(FxBuildHasher)
    }

    /// Creates an empty [`FlatSet`] with space for at least `capacity` elements
    /// without rehashing.
    #[inline]
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_and_hasher(capacity, FxBuildHasher)
    }
}

impl<K, S> FlatSet<K, S> {
    /// Creates an empty [`FlatSet`] using `hasher` without allocating.
    #[inline]
    #[must_use]
    pub const fn with_hasher(hasher: S) -> Self {
        Self {
            map: FlatMap::with_hasher(hasher),
        }
    }

    /// Creates an empty [`FlatSet`] using `hasher` with space for at least
    /// `capacity` elements without rehashing.
    #[must_use]
    pub fn with_capacity_and_hasher(capacity: usize, hasher: S) -> Self {
        Self {
            map: FlatMap::with_capacity_and_hasher(capacity, hasher),
        }
    }

    /// Returns a reference to the set's [`BuildHasher`].
    #[inline]
    #[must_use]
    pub fn hasher(&self) -> &S {
        self.map.hasher()
    }

    /// Returns the number of elements in the set.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Returns `true` if the set contains no elements.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Returns the number of elements the set can hold without reallocating.
    #[inline]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.map.capacity()
    }

    /// Reserves capacity for at least `additional` more elements.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn reserve(&mut self, additional: usize) {
        self.map.reserve(additional);
    }

    /// Fallibly reserves capacity for at least `additional` more elements.
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        self.map.try_reserve(additional)
    }

    /// Shrinks the underlying bucket table to fit the current number of
    /// elements.
    pub fn shrink_to_fit(&mut self) {
        self.map.shrink_to_fit();
    }

    /// Removes all elements while retaining allocated capacity.
    pub fn clear(&mut self) {
        self.map.clear();
    }

    /// Retains only the elements for which `f` returns `true`.
    pub fn retain<F: FnMut(&K) -> bool>(&mut self, mut f: F) {
        self.map.retain(|k, _| f(k));
    }

    /// Visits all elements in arbitrary bucket order.
    #[inline]
    pub fn iter(&self) -> SetIter<'_, K> {
        SetIter {
            inner: self.map.iter(),
        }
    }
}

impl<K, S> FlatSet<K, S>
where
    K: Hash + Eq,
    S: BuildHasher,
{
    /// Returns `true` if the set contains `value`.
    #[inline]
    #[must_use]
    pub fn contains<Q>(&self, value: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.map.contains_key(value)
    }

    /// Returns a reference to the stored value equal to `value`, if any.
    #[inline]
    #[must_use]
    pub fn get<Q>(&self, value: &Q) -> Option<&K>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.map.get_key_value(value).map(|(k, _)| k)
    }

    /// Inserts `value`, returning `true` if it was not already present.
    #[inline]
    pub fn insert(&mut self, value: K) -> bool {
        self.map.insert(value, ()).is_none()
    }

    /// Inserts `value`, replacing and returning any equal existing value.
    #[inline]
    pub fn replace(&mut self, value: K) -> Option<K> {
        self.map.replace_key(value, ())
    }

    /// Removes `value` from the set, returning `true` if it was present.
    #[inline]
    pub fn remove<Q>(&mut self, value: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.map.remove(value).is_some()
    }

    /// Removes and returns the stored value equal to `value`, if any.
    #[inline]
    pub fn take<Q>(&mut self, value: &Q) -> Option<K>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.map.remove_entry(value).map(|(k, _)| k)
    }
}

/// Immutable iterator over the elements of a [`FlatSet`].
pub struct SetIter<'a, K> {
    inner: Iter<'a, K, ()>,
}

impl<K> Clone for SetIter<'_, K> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<'a, K> Iterator for SetIter<'a, K> {
    type Item = &'a K;

    #[inline]
    fn next(&mut self) -> Option<&'a K> {
        self.inner.next().map(|(k, _)| k)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K> ExactSizeIterator for SetIter<'_, K> {}
impl<K> FusedIterator for SetIter<'_, K> {}

/// Owning iterator over the elements of a [`FlatSet`].
pub struct SetIntoIter<K> {
    inner: IntoIter<K, ()>,
}

impl<K> Iterator for SetIntoIter<K> {
    type Item = K;

    #[inline]
    fn next(&mut self) -> Option<K> {
        self.inner.next().map(|(k, _)| k)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<K> ExactSizeIterator for SetIntoIter<K> {}
impl<K> FusedIterator for SetIntoIter<K> {}

impl<K, S: Default> Default for FlatSet<K, S> {
    #[inline]
    fn default() -> Self {
        Self::with_hasher(S::default())
    }
}

impl<K: fmt::Debug, S> fmt::Debug for FlatSet<K, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl<K: Hash + Eq, S: BuildHasher> PartialEq for FlatSet<K, S> {
    fn eq(&self, other: &Self) -> bool {
        self.map == other.map
    }
}

impl<K: Hash + Eq, S: BuildHasher> Eq for FlatSet<K, S> {}

impl<K: Hash + Eq, S: BuildHasher> Extend<K> for FlatSet<K, S> {
    fn extend<I: IntoIterator<Item = K>>(&mut self, iter: I) {
        self.map.extend(iter.into_iter().map(|k| (k, ())));
    }
}

impl<K: Hash + Eq, S: BuildHasher + Default> FromIterator<K> for FlatSet<K, S> {
    fn from_iter<I: IntoIterator<Item = K>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut set = Self::with_capacity_and_hasher(lower, S::default());
        set.extend(iter);
        set
    }
}

impl<K: Hash + Eq, S: BuildHasher + Default, const N: usize> From<[K; N]> for FlatSet<K, S> {
    fn from(arr: [K; N]) -> Self {
        arr.into_iter().collect()
    }
}

impl<K, S> IntoIterator for FlatSet<K, S> {
    type Item = K;
    type IntoIter = SetIntoIter<K>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        SetIntoIter {
            inner: self.map.into_iter(),
        }
    }
}

impl<'a, K, S> IntoIterator for &'a FlatSet<K, S> {
    type Item = &'a K;
    type IntoIter = SetIter<'a, K>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
