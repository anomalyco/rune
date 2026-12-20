//! Compact `u32`-indexed collections and flat CSR edge storage for `rune split`.
//!
//! Replaces pointer-heavy `BTreeSet<u32>`, `BTreeMap<u32, u32>`, and per-function edge `Vec<u32>`
//! allocations while preserving strictly ascending iteration order and exact edge ordering.

use std::fmt;
use std::ops::Range;

/// Sentinel marking an absent slot in [`DenseMap`].
const EMPTY_VALUE: u32 = u32::MAX;

/// Compact bitset over `u32` indices with strictly ascending iteration order.
#[derive(Clone, Default)]
pub struct DenseBitSet {
    words: Vec<u64>,
    count: usize,
}

impl DenseBitSet {
    /// Creates an empty bitset without allocating.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty bitset pre-sized to hold bits `0..bits` without reallocating.
    pub fn with_capacity_bits(bits: usize) -> Self {
        Self { words: Vec::with_capacity(bits.div_ceil(64)), count: 0 }
    }

    /// Inserts `id`, auto-growing as needed. Returns `true` if `id` was not previously present.
    pub fn insert(&mut self, id: u32) -> bool {
        let idx = id as usize;
        let word_idx = idx >> 6;
        let mask = 1u64 << (idx & 63);
        if word_idx >= self.words.len() {
            self.words.resize(word_idx + 1, 0);
        }
        let word = &mut self.words[word_idx];
        if (*word & mask) != 0 {
            return false;
        }
        *word |= mask;
        self.count += 1;
        true
    }

    /// Returns `true` if `id` is present in the set.
    pub fn contains(&self, id: u32) -> bool {
        let idx = id as usize;
        self.words.get(idx >> 6).is_some_and(|&w| (w & (1u64 << (idx & 63))) != 0)
    }

    /// Removes `id` from the set. Returns `true` if `id` was present.
    pub fn remove(&mut self, id: u32) -> bool {
        let idx = id as usize;
        let Some(word) = self.words.get_mut(idx >> 6) else {
            return false;
        };
        let mask = 1u64 << (idx & 63);
        if (*word & mask) == 0 {
            return false;
        }
        *word &= !mask;
        self.count -= 1;
        true
    }

    /// Returns the number of bits currently set.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` if no bits are set.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Inserts every bit from `other` into `self` in word-parallel fashion.
    pub fn union_with(&mut self, other: &Self) {
        if other.is_empty() {
            return;
        }
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        for (dst, &src) in self.words.iter_mut().zip(&other.words) {
            let added = src & !*dst;
            *dst |= src;
            self.count += added.count_ones() as usize;
        }
    }

    /// Iterates over all set bits in strictly ascending `u32` order.
    pub fn iter(&self) -> DenseBitSetIter<'_> {
        DenseBitSetIter { words: &self.words, word_idx: 0, current: 0 }
    }

    /// Iterates over bits present in `self` and absent from `other`, in strictly ascending order.
    pub fn difference_iter<'a>(&'a self, other: &'a Self) -> DenseBitSetDiffIter<'a> {
        DenseBitSetDiffIter {
            left: &self.words,
            right: &other.words,
            word_idx: 0,
            current: 0,
        }
    }
}

impl PartialEq for DenseBitSet {
    fn eq(&self, other: &Self) -> bool {
        if self.count != other.count {
            return false;
        }
        let shared = self.words.len().min(other.words.len());
        self.words[..shared] == other.words[..shared]
            && self.words[shared..].iter().all(|&w| w == 0)
            && other.words[shared..].iter().all(|&w| w == 0)
    }
}

impl Eq for DenseBitSet {}

impl fmt::Debug for DenseBitSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl Extend<u32> for DenseBitSet {
    fn extend<T: IntoIterator<Item = u32>>(&mut self, iter: T) {
        for id in iter {
            self.insert(id);
        }
    }
}

impl<'a> Extend<&'a u32> for DenseBitSet {
    fn extend<T: IntoIterator<Item = &'a u32>>(&mut self, iter: T) {
        for &id in iter {
            self.insert(id);
        }
    }
}

impl FromIterator<u32> for DenseBitSet {
    fn from_iter<T: IntoIterator<Item = u32>>(iter: T) -> Self {
        let mut set = Self::new();
        set.extend(iter);
        set
    }
}

/// Borrowing iterator over set bits in a [`DenseBitSet`] in strictly ascending `u32` order.
#[derive(Debug, Clone)]
pub struct DenseBitSetIter<'a> {
    words: &'a [u64],
    word_idx: usize,
    current: u64,
}

impl Iterator for DenseBitSetIter<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        while self.current == 0 {
            self.current = *self.words.get(self.word_idx)?;
            self.word_idx += 1;
        }
        let tz = self.current.trailing_zeros();
        self.current &= self.current - 1;
        Some(((self.word_idx - 1) as u32) * 64 + tz)
    }
}

/// Owning iterator over set bits in a [`DenseBitSet`] in strictly ascending `u32` order.
#[derive(Debug, Clone)]
pub struct DenseBitSetIntoIter {
    words: Vec<u64>,
    word_idx: usize,
    current: u64,
}

impl Iterator for DenseBitSetIntoIter {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        while self.current == 0 {
            self.current = *self.words.get(self.word_idx)?;
            self.word_idx += 1;
        }
        let tz = self.current.trailing_zeros();
        self.current &= self.current - 1;
        Some(((self.word_idx - 1) as u32) * 64 + tz)
    }
}

impl<'a> IntoIterator for &'a DenseBitSet {
    type Item = u32;
    type IntoIter = DenseBitSetIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for DenseBitSet {
    type Item = u32;
    type IntoIter = DenseBitSetIntoIter;

    fn into_iter(self) -> Self::IntoIter {
        DenseBitSetIntoIter { words: self.words, word_idx: 0, current: 0 }
    }
}

/// Iterator over set-difference bits between two [`DenseBitSet`]s in strictly ascending order.
#[derive(Debug, Clone)]
pub struct DenseBitSetDiffIter<'a> {
    left: &'a [u64],
    right: &'a [u64],
    word_idx: usize,
    current: u64,
}

impl Iterator for DenseBitSetDiffIter<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        while self.current == 0 {
            let lw = *self.left.get(self.word_idx)?;
            let rw = self.right.get(self.word_idx).copied().unwrap_or(0);
            self.current = lw & !rw;
            self.word_idx += 1;
        }
        let tz = self.current.trailing_zeros();
        self.current &= self.current - 1;
        Some(((self.word_idx - 1) as u32) * 64 + tz)
    }
}

/// Compact `u32 -> u32` lookup table backed by a dense `Vec<u32>` using `u32::MAX` as sentinel.
///
/// Keys auto-grow on insert; stored values must be strictly less than `u32::MAX`.
#[derive(Clone, Default)]
pub struct DenseMap {
    entries: Vec<u32>,
    count: usize,
}

impl DenseMap {
    /// Creates an empty map without allocating.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty map pre-sized to hold keys `0..len` without reallocating.
    pub fn with_capacity(len: usize) -> Self {
        Self { entries: Vec::with_capacity(len), count: 0 }
    }

    /// Returns the value mapped to `key`, or `None` if absent.
    pub fn get(&self, key: u32) -> Option<u32> {
        self.entries.get(key as usize).copied().filter(|&v| v != EMPTY_VALUE)
    }

    /// Returns `true` if `key` is mapped in the table.
    pub fn contains_key(&self, key: u32) -> bool {
        self.get(key).is_some()
    }

    /// Maps `key` to `value`, returning the previous value if one existed.
    ///
    /// Panics if `value == u32::MAX` (reserved as the absent-entry sentinel).
    pub fn insert(&mut self, key: u32, value: u32) -> Option<u32> {
        assert!(value != EMPTY_VALUE, "DenseMap cannot store sentinel value u32::MAX");
        let idx = key as usize;
        if idx >= self.entries.len() {
            let new_len = idx.checked_add(1).expect("DenseMap key overflow");
            self.entries.resize(new_len, EMPTY_VALUE);
        }
        let prev = std::mem::replace(&mut self.entries[idx], value);
        if prev == EMPTY_VALUE {
            self.count += 1;
            None
        } else {
            Some(prev)
        }
    }

    /// Returns the number of populated entries.
    pub fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` if the map contains no entries.
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Iterates over populated `(key, value)` pairs in strictly ascending key order.
    pub fn iter(&self) -> DenseMapIter<'_> {
        DenseMapIter { entries: &self.entries, idx: 0 }
    }
}

impl PartialEq for DenseMap {
    fn eq(&self, other: &Self) -> bool {
        if self.count != other.count {
            return false;
        }
        let shared = self.entries.len().min(other.entries.len());
        self.entries[..shared] == other.entries[..shared]
            && self.entries[shared..].iter().all(|&v| v == EMPTY_VALUE)
            && other.entries[shared..].iter().all(|&v| v == EMPTY_VALUE)
    }
}

impl Eq for DenseMap {}

impl fmt::Debug for DenseMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// Iterator over populated `(key, value)` pairs in a [`DenseMap`] in strictly ascending key order.
#[derive(Debug, Clone)]
pub struct DenseMapIter<'a> {
    entries: &'a [u32],
    idx: usize,
}

impl Iterator for DenseMapIter<'_> {
    type Item = (u32, u32);

    fn next(&mut self) -> Option<(u32, u32)> {
        while let Some(&v) = self.entries.get(self.idx) {
            let k = self.idx as u32;
            self.idx += 1;
            if v != EMPTY_VALUE {
                return Some((k, v));
            }
        }
        None
    }
}

/// Flat CSR edge storage shared across all parsed function bodies in a module.
#[derive(Debug, Default, Clone)]
pub struct FuncEdgeArena {
    pub direct_funcs: Vec<u32>,
    pub direct_calls: Vec<u32>,
    pub ref_funcs: Vec<u32>,
    pub used_globals: Vec<u32>,
    pub used_data: Vec<u32>,
    pub used_tables: Vec<u32>,
    pub used_types: Vec<u32>,
    pub indirect_call_types: Vec<u32>,
}

impl FuncEdgeArena {
    /// Captures the current element counts of all 8 pools as `u32` CSR span starts.
    pub fn lens(&self) -> [u32; 8] {
        [
            Self::len_u32(&self.direct_funcs),
            Self::len_u32(&self.direct_calls),
            Self::len_u32(&self.ref_funcs),
            Self::len_u32(&self.used_globals),
            Self::len_u32(&self.used_data),
            Self::len_u32(&self.used_tables),
            Self::len_u32(&self.used_types),
            Self::len_u32(&self.indirect_call_types),
        ]
    }

    /// Returns the `start[i]..end[i]` CSR spans pushed since `start` was captured.
    pub fn spans_since(&self, start: [u32; 8]) -> [Range<u32>; 8] {
        let end = self.lens();
        std::array::from_fn(|i| start[i]..end[i])
    }

    /// Slices `pool` by a `Range<u32>` CSR span.
    pub fn slice<'a>(pool: &'a [u32], span: &Range<u32>) -> &'a [u32] {
        &pool[span.start as usize..span.end as usize]
    }

    /// Returns the direct function references for `span`.
    pub fn direct_funcs(&self, span: &Range<u32>) -> &[u32] {
        Self::slice(&self.direct_funcs, span)
    }

    /// Returns the direct call targets for `span`.
    pub fn direct_calls(&self, span: &Range<u32>) -> &[u32] {
        Self::slice(&self.direct_calls, span)
    }

    /// Returns the `ref.func` targets for `span`.
    pub fn ref_funcs(&self, span: &Range<u32>) -> &[u32] {
        Self::slice(&self.ref_funcs, span)
    }

    /// Returns the referenced global indices for `span`.
    pub fn used_globals(&self, span: &Range<u32>) -> &[u32] {
        Self::slice(&self.used_globals, span)
    }

    /// Returns the referenced data-segment indices for `span`.
    pub fn used_data(&self, span: &Range<u32>) -> &[u32] {
        Self::slice(&self.used_data, span)
    }

    /// Returns the referenced table indices for `span`.
    pub fn used_tables(&self, span: &Range<u32>) -> &[u32] {
        Self::slice(&self.used_tables, span)
    }

    /// Returns the referenced type indices for `span`.
    pub fn used_types(&self, span: &Range<u32>) -> &[u32] {
        Self::slice(&self.used_types, span)
    }

    /// Returns the `call_indirect` type indices for `span`.
    pub fn indirect_call_types(&self, span: &Range<u32>) -> &[u32] {
        Self::slice(&self.indirect_call_types, span)
    }

    fn len_u32(pool: &[u32]) -> u32 {
        u32::try_from(pool.len()).expect("FuncEdgeArena length exceeds u32::MAX")
    }
}

#[cfg(test)]
mod tests {
    use super::{DenseBitSet, DenseMap, FuncEdgeArena};

    #[test]
    fn bitset_insert_remove_len_and_word_boundaries() {
        let mut set = DenseBitSet::with_capacity_bits(1);
        assert!(set.is_empty());
        assert_eq!(set.len(), 0);
        assert!(!set.contains(0));
        assert!(!set.remove(128));

        let bits = [128u32, 63, 0, 64, 127, 65, 191, 192];
        for &b in &bits {
            assert!(set.insert(b), "first insert of {b} must return true");
            assert!(!set.insert(b), "duplicate insert of {b} must return false");
        }
        assert_eq!(set.len(), bits.len());
        assert!(!set.is_empty());
        assert_eq!(set.iter().collect::<Vec<_>>(), vec![0, 63, 64, 65, 127, 128, 191, 192]);

        assert!(!set.contains(1));
        assert!(!set.contains(62));
        assert!(!set.contains(126));
        assert!(!set.contains(129));
        assert!(!set.contains(999));

        assert!(set.remove(64));
        assert!(!set.remove(64));
        assert!(set.remove(192));
        assert_eq!(set.len(), 6);
        assert_eq!(set.iter().collect::<Vec<_>>(), vec![0, 63, 65, 127, 128, 191]);

        let mut cleared = DenseBitSet::new();
        cleared.insert(256);
        assert!(cleared.remove(256));
        assert_eq!(cleared, DenseBitSet::default());
        assert!(cleared.is_empty());
    }

    #[test]
    fn bitset_union_difference_extend_and_into_iter() {
        let mut a: DenseBitSet = [0u32, 63, 64, 127].into_iter().collect();
        let b: DenseBitSet = [63u32, 64, 128, 200].into_iter().collect();
        assert_eq!(a.difference_iter(&b).collect::<Vec<_>>(), vec![0, 127]);
        assert_eq!(b.difference_iter(&a).collect::<Vec<_>>(), vec![128, 200]);

        a.union_with(&DenseBitSet::new());
        assert_eq!(a.len(), 4);
        a.union_with(&b);
        assert_eq!(a.len(), 6);
        assert_eq!(a.iter().collect::<Vec<_>>(), vec![0, 63, 64, 127, 128, 200]);

        let slice = [5u32, 128, 201];
        a.extend(&slice);
        assert_eq!(a.len(), 8);
        assert_eq!(a.into_iter().collect::<Vec<_>>(), vec![0, 5, 63, 64, 127, 128, 200, 201]);
    }

    #[test]
    fn dense_map_get_insert_len_and_ascending_iter() {
        let mut map = DenseMap::with_capacity(2);
        assert!(map.is_empty());
        assert_eq!(map.len(), 0);
        assert_eq!(map.get(0), None);
        assert_eq!(map.get(u32::MAX), None);
        assert!(!map.contains_key(0));

        assert_eq!(map.insert(10, 0), None);
        assert_eq!(map.insert(2, 42), None);
        assert_eq!(map.insert(0, 7), None);
        assert_eq!(map.insert(2, 99), Some(42));
        assert_eq!(map.len(), 3);
        assert!(!map.is_empty());
        assert_eq!(map.get(0), Some(7));
        assert_eq!(map.get(2), Some(99));
        assert_eq!(map.get(5), None);
        assert_eq!(map.get(10), Some(0));
        assert!(map.contains_key(10));
        assert!(!map.contains_key(11));
        assert_eq!(map.iter().collect::<Vec<_>>(), vec![(0, 7), (2, 99), (10, 0)]);
        assert_eq!(map.clone(), map);
    }

    #[test]
    #[should_panic(expected = "u32::MAX")]
    fn dense_map_rejects_sentinel_value() {
        let mut map = DenseMap::new();
        map.insert(1, u32::MAX);
    }

    #[test]
    fn func_edge_arena_preserves_spans_and_order() {
        let mut arena = FuncEdgeArena::default();
        let s0 = arena.lens();
        arena.direct_funcs.extend([3, 1, 3]);
        arena.direct_calls.push(11);
        arena.ref_funcs.push(12);
        arena.used_globals.push(13);
        arena.used_data.push(14);
        arena.used_tables.push(15);
        arena.used_types.push(16);
        arena.indirect_call_types.push(17);
        let f0 = arena.spans_since(s0);

        let s1 = arena.lens();
        arena.direct_funcs.push(9);
        let f1 = arena.spans_since(s1);

        assert_eq!(arena.direct_funcs(&f0[0]), &[3, 1, 3]);
        assert_eq!(arena.direct_calls(&f0[1]), &[11]);
        assert_eq!(arena.ref_funcs(&f0[2]), &[12]);
        assert_eq!(arena.used_globals(&f0[3]), &[13]);
        assert_eq!(arena.used_data(&f0[4]), &[14]);
        assert_eq!(arena.used_tables(&f0[5]), &[15]);
        assert_eq!(arena.used_types(&f0[6]), &[16]);
        assert_eq!(arena.indirect_call_types(&f0[7]), &[17]);

        assert_eq!(arena.direct_funcs(&f1[0]), &[9]);
        assert!(f1[1].is_empty());
        assert!(arena.direct_calls(&f1[1]).is_empty());
    }
}
