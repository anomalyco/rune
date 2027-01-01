//! Lazy hash-to-position index for append-only lists of unique string keys.
//!
//! Lists up to [`LINEAR_LIMIT`] entries stay unindexed (zero heap allocation and zero hashing) so
//! the common element with a handful of actions or key context entries pays only a single `None`
//! branch. Larger lists allocate a boxed `FxHashMap<u64, usize>` storing the lowest index for each
//! 64-bit hash, preserving insertion order and falling back to a tail scan on hash collision.

use std::fmt;
use std::hash::{Hash, Hasher};

use rune_core::fx::{FxHashMap, FxHasher};

/// Maximum entry count served by a plain linear scan without allocating an index.
pub(crate) const LINEAR_LIMIT: usize = 32;

/// Derived lookup index over a sibling `Vec` of uniquely named entries.
///
/// Equality and hashing intentionally ignore the index because it is completely determined by the
/// owning list.
#[derive(Clone, Default)]
pub(crate) struct NameIndex(Option<Box<FxHashMap<u64, usize>>>);

impl NameIndex {
    /// Creates an empty, unallocated index.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self(None)
    }

    /// Returns the index of `name` in the `len`-entry list accessed through `at`, if present.
    #[inline]
    pub(crate) fn find<'a>(
        &self,
        name: &str,
        len: usize,
        at: impl Fn(usize) -> &'a str,
    ) -> Option<usize> {
        if let Some(map) = self.0.as_deref() {
            return find_indexed(map, name, len, &at);
        }
        (0..len).find(|&i| at(i) == name)
    }

    /// Records that a new unique entry was appended at `len - 1` (so the list now has `len` items).
    #[inline]
    pub(crate) fn pushed<'a>(&mut self, len: usize, at: impl Fn(usize) -> &'a str) {
        if len > LINEAR_LIMIT {
            self.pushed_indexed(len, &at);
        }
    }

    /// Rebuilds (or drops, when `len <= LINEAR_LIMIT`) the index after entries were removed or
    /// compacted in place.
    #[inline]
    pub(crate) fn rebuild<'a>(&mut self, len: usize, at: impl Fn(usize) -> &'a str) {
        if len <= LINEAR_LIMIT {
            self.0 = None;
            return;
        }
        self.rebuild_indexed(len, &at);
    }

    #[inline(never)]
    fn pushed_indexed<'a>(&mut self, len: usize, at: &dyn Fn(usize) -> &'a str) {
        let start = if self.0.is_some() { len - 1 } else { 0 };
        let map = self.0.get_or_insert_with(|| {
            let mut m = FxHashMap::default();
            m.reserve(len);
            Box::new(m)
        });
        for i in start..len {
            map.entry(hash_name(at(i))).or_insert(i);
        }
    }

    #[inline(never)]
    fn rebuild_indexed<'a>(&mut self, len: usize, at: &dyn Fn(usize) -> &'a str) {
        let map = self.0.get_or_insert_with(|| Box::new(FxHashMap::default()));
        map.clear();
        map.reserve(len);
        for i in 0..len {
            map.entry(hash_name(at(i))).or_insert(i);
        }
    }
}

#[inline(never)]
fn find_indexed<'a>(
    map: &FxHashMap<u64, usize>,
    name: &str,
    len: usize,
    at: &dyn Fn(usize) -> &'a str,
) -> Option<usize> {
    let &first = map.get(&hash_name(name))?;
    if at(first) == name {
        return Some(first);
    }
    // `map` records the lowest index for each hash, so any colliding entry lies strictly after it.
    ((first + 1)..len).find(|&i| at(i) == name)
}

#[inline]
fn hash_name(name: &str) -> u64 {
    let mut hasher = FxHasher::default();
    hasher.write(name.as_bytes());
    hasher.finish()
}

impl PartialEq for NameIndex {
    #[inline]
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for NameIndex {}

impl Hash for NameIndex {
    #[inline]
    fn hash<H: Hasher>(&self, _state: &mut H) {}
}

impl fmt::Debug for NameIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.as_deref() {
            Some(map) => f.debug_tuple("NameIndex").field(&map.len()).finish(),
            None => f.write_str("NameIndex(None)"),
        }
    }
}

#[cfg(test)]
#[path = "index_tests.rs"]
mod tests;
