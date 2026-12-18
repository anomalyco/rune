//! Insertion-order-preserving indexed JSON objects ([`Object`]) and borrowed lookup indices
//! ([`ObjectIndex`]) with zero external dependencies (`#![no_std]` + `alloc`).
//!
//! Objects with `<= 32` entries stay inline with zero extra heap allocation. Above that threshold,
//! a keyed SipHash-1-3 open-addressed hash table provides `O(1)` amortized lookup and insert while
//! preserving insertion order, automatically falling back to an `alloc::collections::BTreeMap` if
//! any probe chain exceeds 64 slots so adversarial inputs cannot degrade lookup/insert to `O(N^2)`.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::ops::{Index, IndexMut};

use crate::value::{NULL, Value};

const INLINE_THRESHOLD: usize = 32;
const MIN_TABLE_CAP: usize = 64;
const MAX_PROBE_LEN: usize = 64;
const EMPTY: usize = usize::MAX;
const MAX_HINT_RESERVE: usize = 65_536;

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn sip_round(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
    *v0 = v0.wrapping_add(*v1);
    *v1 = v1.rotate_left(13) ^ *v0;
    *v0 = v0.rotate_left(32);
    *v2 = v2.wrapping_add(*v3);
    *v3 = v3.rotate_left(16) ^ *v2;
    *v0 = v0.wrapping_add(*v3);
    *v3 = v3.rotate_left(21) ^ *v0;
    *v2 = v2.wrapping_add(*v1);
    *v1 = v1.rotate_left(17) ^ *v2;
    *v2 = v2.rotate_left(32);
}

fn siphash13(k0: u64, k1: u64, bytes: &[u8]) -> u64 {
    let mut v0 = k0 ^ 0x736f_6d65_7073_6575;
    let mut v1 = k1 ^ 0x646f_7261_6e64_6f6d;
    let mut v2 = k0 ^ 0x6c79_6765_6e65_7261;
    let mut v3 = k1 ^ 0x7465_6462_7974_6573;

    let chunks = bytes.chunks_exact(8);
    let rem = chunks.remainder();
    for chunk in chunks {
        let m = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
        v3 ^= m;
        sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }

    let mut last = ((bytes.len() as u64) & 0xff) << 56;
    for (i, &b) in rem.iter().enumerate() {
        last |= u64::from(b) << (i * 8);
    }
    v3 ^= last;
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= last;

    v2 ^= 0xff;
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    sip_round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^ v1 ^ v2 ^ v3
}

struct OpenTable {
    k0: u64,
    k1: u64,
    slots: Vec<(u64, usize)>,
    len: usize,
}

impl OpenTable {
    fn with_capacity(k0: u64, k1: u64, expected: usize) -> Self {
        let cap = expected
            .saturating_mul(2)
            .max(MIN_TABLE_CAP)
            .checked_next_power_of_two()
            .unwrap_or((usize::MAX / 2) + 1);
        Self {
            k0,
            k1,
            slots: vec![(0, EMPTY); cap],
            len: 0,
        }
    }

    #[inline]
    fn hash(&self, key: &str) -> u64 {
        siphash13(self.k0, self.k1, key.as_bytes())
    }

    fn get(&self, entries: &[(String, Value)], key: &str) -> Option<usize> {
        let h = self.hash(key);
        let mask = self.slots.len() - 1;
        let mut pos = (h as usize) & mask;
        loop {
            let (sh, idx) = self.slots[pos];
            if idx == EMPTY {
                return None;
            }
            if sh == h && entries[idx].0 == key {
                return Some(idx);
            }
            pos = (pos + 1) & mask;
        }
    }

    fn insert_hashed(&mut self, entries: &[(String, Value)], key_idx: usize, h: u64) -> usize {
        let key = entries[key_idx].0.as_str();
        let mask = self.slots.len() - 1;
        let mut pos = (h as usize) & mask;
        let mut probes = 1_usize;
        loop {
            let (sh, idx) = self.slots[pos];
            if idx == EMPTY {
                self.slots[pos] = (h, key_idx);
                self.len += 1;
                return probes;
            }
            if sh == h && entries[idx].0 == key {
                self.slots[pos] = (h, key_idx);
                return probes;
            }
            pos = (pos + 1) & mask;
            probes += 1;
        }
    }

    fn grow(&mut self, entries: &[(String, Value)]) -> bool {
        let Some(new_cap) = self.slots.len().checked_mul(2) else {
            return false;
        };
        let old = core::mem::replace(&mut self.slots, vec![(0, EMPTY); new_cap]);
        self.len = 0;
        let mut max_probes = 0_usize;
        for (h, idx) in old {
            if idx != EMPTY {
                let probes = self.insert_hashed(entries, idx, h);
                if probes > max_probes {
                    max_probes = probes;
                }
            }
        }
        max_probes <= MAX_PROBE_LEN
    }
}

enum HashIndex {
    Open(OpenTable),
    Tree(BTreeMap<String, usize>),
}

impl HashIndex {
    fn build(entries: &[(String, Value)]) -> Self {
        let addr = entries.as_ptr().addr() as u64;
        let k0 = splitmix64(addr ^ 0x517c_c1b7_2722_0a95);
        let k1 = splitmix64(k0 ^ (entries.len() as u64));
        let mut table = OpenTable::with_capacity(k0, k1, entries.len());
        for i in 0..entries.len() {
            let h = table.hash(&entries[i].0);
            if table.insert_hashed(entries, i, h) > MAX_PROBE_LEN {
                return Self::build_tree(entries);
            }
        }
        Self::Open(table)
    }

    fn build_tree(entries: &[(String, Value)]) -> Self {
        let mut map = BTreeMap::new();
        for (i, (k, _)) in entries.iter().enumerate() {
            map.insert(k.clone(), i);
        }
        Self::Tree(map)
    }

    #[inline]
    fn get(&self, entries: &[(String, Value)], key: &str) -> Option<usize> {
        match self {
            Self::Open(t) => t.get(entries, key),
            Self::Tree(m) => m.get(key).copied(),
        }
    }

    fn set(&mut self, entries: &[(String, Value)], key_idx: usize) {
        match self {
            Self::Open(t) => {
                if t.len >= t.slots.len() / 2 && !t.grow(entries) {
                    *self = Self::build_tree(entries);
                    return;
                }
                let h = t.hash(&entries[key_idx].0);
                if t.insert_hashed(entries, key_idx, h) > MAX_PROBE_LEN {
                    *self = Self::build_tree(entries);
                }
            }
            Self::Tree(m) => {
                m.insert(entries[key_idx].0.clone(), key_idx);
            }
        }
    }
}

/// Borrowed `O(1)` amortized lookup index over a [`Value::Object`] member slice.
///
/// Slices with `<= 32` entries allocate nothing and fall back to a reverse linear scan. When
/// duplicate keys exist, lookups return the last matching entry (matching [`Value::get`]).
pub struct ObjectIndex<'a> {
    entries: &'a [(String, Value)],
    index: Option<HashIndex>,
}

impl fmt::Debug for ObjectIndex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObjectIndex")
            .field("len", &self.entries.len())
            .field("indexed", &self.index.is_some())
            .finish()
    }
}

impl<'a> ObjectIndex<'a> {
    /// Builds a lookup index for `entries` in `O(N)` amortized time (or `O(1)` with no allocation
    /// when `entries.len() <= 32`).
    #[must_use]
    pub fn new(entries: &'a [(String, Value)]) -> Self {
        let index = if entries.len() > INLINE_THRESHOLD {
            Some(HashIndex::build(entries))
        } else {
            None
        };
        Self { entries, index }
    }

    /// Returns the index of the last entry matching `key`, or `None` if absent.
    #[inline]
    #[must_use]
    pub fn get_index(&self, key: &str) -> Option<usize> {
        match &self.index {
            Some(idx) => idx.get(self.entries, key),
            None => self.entries.iter().rposition(|(k, _)| k == key),
        }
    }

    /// Returns the value of the last entry matching `key`, or `None` if absent.
    #[inline]
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&'a Value> {
        self.get_index(key).map(|i| &self.entries[i].1)
    }

    /// Returns `true` if `key` is present.
    #[inline]
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.get_index(key).is_some()
    }

    /// Returns the number of entries in the underlying slice.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the underlying slice is empty.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the underlying member slice.
    #[inline]
    #[must_use]
    pub const fn as_slice(&self) -> &'a [(String, Value)] {
        self.entries
    }
}

/// Owned, insertion-order-preserving JSON object with `O(1)` amortized lookup and insert.
///
/// Small objects (`<= 32` entries) avoid allocating a hash table. Convert freely to and from
/// [`Value::Object`] via [`Self::from_value`], [`Self::from_entries`], [`Self::into_value`], and
/// [`Self::into_entries`] while keeping `Value`'s layout unchanged.
#[derive(Default)]
pub struct Object {
    entries: Vec<(String, Value)>,
    index: Option<Box<HashIndex>>,
}

impl Object {
    /// Creates an empty object without allocating.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: None,
        }
    }

    /// Creates an empty object with space pre-allocated for at least `capacity` entries.
    #[inline]
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
            index: None,
        }
    }

    /// Wraps an existing `Vec<(String, Value)>`, preserving insertion order. If duplicate keys are
    /// present, lookups resolve to the last matching key.
    #[must_use]
    pub fn from_entries(entries: Vec<(String, Value)>) -> Self {
        let index = if entries.len() > INLINE_THRESHOLD {
            Some(Box::new(HashIndex::build(&entries)))
        } else {
            None
        };
        Self { entries, index }
    }

    /// Converts a [`Value::Object`] into an [`Object`], returning `None` for other variants.
    #[inline]
    #[must_use]
    pub fn from_value(value: Value) -> Option<Self> {
        value.into_object().map(Self::from_entries)
    }

    /// Consumes this object and returns its underlying insertion-ordered member vector.
    #[inline]
    #[must_use]
    pub fn into_entries(self) -> Vec<(String, Value)> {
        self.entries
    }

    /// Consumes this object and wraps its members in [`Value::Object`].
    #[inline]
    #[must_use]
    pub fn into_value(self) -> Value {
        Value::Object(self.entries)
    }

    /// Returns the underlying member slice in insertion order.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[(String, Value)] {
        &self.entries
    }

    /// Returns the number of stored entries.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if this object has no entries.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    fn find_index(&self, key: &str) -> Option<usize> {
        match self.index.as_deref() {
            Some(idx) => idx.get(&self.entries, key),
            None => self.entries.iter().rposition(|(k, _)| k == key),
        }
    }

    fn index_pushed(&mut self, pos: usize) {
        if let Some(idx) = self.index.as_deref_mut() {
            idx.set(&self.entries, pos);
        } else if self.entries.len() > INLINE_THRESHOLD {
            self.index = Some(Box::new(HashIndex::build(&self.entries)));
        }
    }

    /// Returns `true` if `key` is present.
    #[inline]
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.find_index(key).is_some()
    }

    /// Returns a reference to the value stored for `key` (last matching key wins on duplicates).
    #[inline]
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.find_index(key).map(|i| &self.entries[i].1)
    }

    /// Returns a mutable reference to the value stored for `key` (last matching key wins).
    #[inline]
    #[must_use]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        let pos = self.find_index(key)?;
        Some(&mut self.entries[pos].1)
    }

    /// Inserts `(key, value)` in `O(1)` amortized time, preserving insertion order.
    ///
    /// If `key` is already present, replaces the last matching entry's value in place and returns
    /// the previous value; otherwise appends to the end and returns `None`.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<Value>) -> Option<Value> {
        let key = key.into();
        let value = value.into();
        if let Some(pos) = self.find_index(&key) {
            return Some(core::mem::replace(&mut self.entries[pos].1, value));
        }
        let pos = self.entries.len();
        self.entries.push((key, value));
        self.index_pushed(pos);
        None
    }

    /// Removes all entries matching `key` (preserving the relative order of remaining entries) and
    /// returns the last matching value, or `None` if absent.
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.find_index(key)?;
        let mut removed = None;
        self.entries.retain_mut(|entry| {
            if entry.0 == key {
                removed = Some(entry.1.take());
                false
            } else {
                true
            }
        });
        self.index = if self.entries.len() > INLINE_THRESHOLD {
            Some(Box::new(HashIndex::build(&self.entries)))
        } else {
            None
        };
        removed
    }

    /// Deduplicates duplicate keys in `O(N)` amortized time using last-wins semantics while
    /// preserving each key's first-seen insertion position.
    pub fn dedup(&mut self) {
        if self.entries.len() <= 1 {
            return;
        }
        let mut out = Self::with_capacity(self.entries.len());
        for (k, v) in self.entries.drain(..) {
            out.insert(k, v);
        }
        *self = out;
    }

    /// Iterates over `(key, value)` pairs in insertion order.
    #[inline]
    pub fn iter(&self) -> core::slice::Iter<'_, (String, Value)> {
        self.entries.iter()
    }

    /// Iterates over `(key, &mut value)` pairs in insertion order without allowing key mutation.
    #[inline]
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&str, &mut Value)> {
        self.entries.iter_mut().map(|(k, v)| (k.as_str(), v))
    }

    /// Removes all entries and releases the lookup index while keeping entry capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.entries.clear();
        self.index = None;
    }

    #[cfg(test)]
    pub(crate) fn force_tree_for_test(&mut self) {
        self.index = Some(Box::new(HashIndex::build_tree(&self.entries)));
    }
}

impl Clone for Object {
    fn clone(&self) -> Self {
        Self::from_entries(self.entries.clone())
    }
}

impl PartialEq for Object {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl fmt::Debug for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.entries, f)
    }
}

impl From<Vec<(String, Value)>> for Object {
    #[inline]
    fn from(entries: Vec<(String, Value)>) -> Self {
        Self::from_entries(entries)
    }
}

impl From<Object> for Value {
    #[inline]
    fn from(object: Object) -> Self {
        object.into_value()
    }
}

impl Extend<(String, Value)> for Object {
    fn extend<T: IntoIterator<Item = (String, Value)>>(&mut self, iter: T) {
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

impl FromIterator<(String, Value)> for Object {
    fn from_iter<T: IntoIterator<Item = (String, Value)>>(iter: T) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut obj = Self::with_capacity(lower.min(MAX_HINT_RESERVE));
        obj.extend(iter);
        obj
    }
}

impl IntoIterator for Object {
    type Item = (String, Value);
    type IntoIter = alloc::vec::IntoIter<(String, Value)>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl Index<&str> for Object {
    type Output = Value;

    #[inline]
    fn index(&self, key: &str) -> &Self::Output {
        self.get(key).unwrap_or(&NULL)
    }
}

impl IndexMut<&str> for Object {
    #[inline]
    fn index_mut(&mut self, key: &str) -> &mut Self::Output {
        if let Some(pos) = self.find_index(key) {
            return &mut self.entries[pos].1;
        }
        let pos = self.entries.len();
        self.entries.push((String::from(key), Value::Null));
        self.index_pushed(pos);
        &mut self.entries[pos].1
    }
}

impl Value {
    /// Builds a borrowed [`ObjectIndex`] for `O(1)` amortized lookups when `self` is `Object`.
    #[inline]
    #[must_use]
    pub fn object_index(&self) -> Option<ObjectIndex<'_>> {
        self.as_object().map(ObjectIndex::new)
    }

    /// Merges `entries` into a `Value::Object` (or promotes `Value::Null` to `Value::Object`) in
    /// `O(N + M)` amortized time, updating existing keys in place and appending new keys in
    /// insertion order.
    ///
    /// Returns `true` when `self` was `Object` or `Null`, and `false` (leaving `self` unchanged)
    /// for any other variant.
    pub fn extend_object(&mut self, entries: impl IntoIterator<Item = (String, Value)>) -> bool {
        if matches!(self, Self::Null) {
            *self = Self::Object(Vec::new());
        }
        let Some(existing) = self.as_object_mut() else {
            return false;
        };
        let mut iter = entries.into_iter();
        let Some(first) = iter.next() else {
            return true;
        };
        struct Restore<'a> {
            dst: &'a mut Vec<(String, Value)>,
            obj: Object,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                *self.dst = core::mem::take(&mut self.obj.entries);
            }
        }
        let taken = core::mem::take(existing);
        let mut guard = Restore {
            dst: existing,
            obj: Object::from_entries(taken),
        };
        guard.obj.insert(first.0, first.1);
        for (k, v) in iter {
            guard.obj.insert(k, v);
        }
        drop(guard);
        true
    }
}
