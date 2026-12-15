//! Bounded cache tracking memoized `render_fn` hashes whose JS callback returned `null`/`undefined`.
//!
//! `rune::memo::memo_with_hash` always caches a `rune::El`, so `Script::render_fn` stores an empty
//! element placeholder when a callback returns `null` or `undefined` and records `(id, hash)` here.
//! On subsequent memo hits the VM is never entered and the recorded hash distinguishes `Ok(None)`
//! from an explicitly rendered empty fragment (`Ok(Some(rune::el()))`).
//!
//! To keep memory bounded without ever misclassifying a live cached `None` placeholder as `Some`:
//! - Exceeding [`MAX_ABSENT_PER_SURFACE`] distinct absent hashes on one surface bumps only that
//!   surface's private `generation` (leaving sibling surfaces cached).
//! - Flipping the exact same `(id, hash)` from `None` to `Some` on a miss (for example after an
//!   environment change) also bumps only that surface's `generation`.
//! - Exceeding [`MAX_ABSENT_TOTAL`] total keys or hashes across a script signals the caller to bump
//!   the script's memo `salt` and clear the cache, invalidating every old placeholder atomically.

use rune_core::fx::FxHashMap;

const MAX_ABSENT_PER_SURFACE: usize = 64;
const MAX_ABSENT_TOTAL: usize = 256;
const MIN_MAP_CAPACITY: usize = 16;
const MIN_VEC_CAPACITY: usize = 8;

#[derive(Default)]
enum AbsentHashes {
    #[default]
    Empty,
    One(u64),
    Many(Vec<u64>),
}

impl AbsentHashes {
    fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::One(_) => 1,
            Self::Many(v) => v.len(),
        }
    }

    fn contains(&self, hash: u64) -> bool {
        match self {
            Self::Empty => false,
            Self::One(h) => *h == hash,
            Self::Many(v) => v.contains(&hash),
        }
    }

    fn push(&mut self, hash: u64) {
        match self {
            Self::Empty => *self = Self::One(hash),
            Self::One(first) => *self = Self::Many(vec![*first, hash]),
            Self::Many(v) => v.push(hash),
        }
    }

    fn trim(&mut self) {
        if let Self::Many(v) = self {
            let cap = v.len().saturating_mul(2).max(MIN_VEC_CAPACITY);
            if v.capacity() > cap {
                v.shrink_to(cap);
            }
        }
    }
}

#[derive(Default)]
struct AbsentEntry {
    generation: u64,
    hashes: AbsentHashes,
}

#[derive(Default)]
pub(crate) struct AbsentCache {
    entries: FxHashMap<Box<str>, AbsentEntry>,
    total: usize,
}

impl AbsentCache {
    #[inline]
    pub(crate) fn generation(&self, id: &str) -> u64 {
        if self.entries.is_empty() {
            return 0;
        }
        self.entries.get(id).map_or(0, |e| e.generation)
    }

    #[inline]
    pub(crate) fn contains(&self, id: &str, hash: u64) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        self.entries
            .get(id)
            .is_some_and(|e| e.hashes.contains(hash))
    }

    /// Records an absent (`Ok(None)`) render result. Returns `true` when the script-wide cap was
    /// reached and the caller must bump `salt` (which clears this cache).
    pub(crate) fn record_absent(&mut self, id: &str, hash: u64) -> bool {
        if let Some(entry) = self.entries.get_mut(id) {
            if entry.hashes.contains(hash) {
                return false;
            }
            let count = entry.hashes.len();
            if count >= MAX_ABSENT_PER_SURFACE {
                self.total -= count;
                entry.hashes = AbsentHashes::Empty;
                entry.generation = entry.generation.wrapping_add(1);
                return false;
            }
            if self.total >= MAX_ABSENT_TOTAL {
                return true;
            }
            entry.hashes.push(hash);
            self.total += 1;
            return false;
        }
        if self.entries.len() >= MAX_ABSENT_TOTAL || self.total >= MAX_ABSENT_TOTAL {
            return true;
        }
        self.entries.insert(
            Box::from(id),
            AbsentEntry {
                generation: 0,
                hashes: AbsentHashes::One(hash),
            },
        );
        self.total += 1;
        false
    }

    /// Ensures a prior absent record at the exact same `(id, hash)` cannot survive a miss that now
    /// produced a present element (`Ok(Some(_))`).
    pub(crate) fn record_present(&mut self, id: &str, hash: u64) {
        if self.entries.is_empty() {
            return;
        }
        if let Some(entry) = self.entries.get_mut(id)
            && entry.hashes.contains(hash)
        {
            self.total -= entry.hashes.len();
            entry.hashes = AbsentHashes::Empty;
            entry.generation = entry.generation.wrapping_add(1);
        }
    }

    /// Clears all recorded hashes (caller must have bumped the enclosing script `salt`).
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.total = 0;
        if self.entries.capacity() > MIN_MAP_CAPACITY {
            self.entries.shrink_to(MIN_MAP_CAPACITY);
        }
    }

    /// Shrinks backing capacities with 2× hysteresis (and to 0 when empty) without dropping live
    /// absent hashes.
    pub(crate) fn trim(&mut self) {
        for entry in self.entries.values_mut() {
            entry.hashes.trim();
        }
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
            return;
        }
        let cap = self.entries.len().saturating_mul(2).max(MIN_MAP_CAPACITY);
        if self.entries.capacity() > cap {
            self.entries.shrink_to(cap);
        }
    }

    /// Approximate Rust-heap bytes owned by this cache's map, keys, and hash vectors.
    pub(crate) fn retained_bytes(&self) -> usize {
        let mut bytes = self
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<(Box<str>, AbsentEntry)>() + 1);
        for (k, entry) in &self.entries {
            bytes = bytes.saturating_add(k.len());
            if let AbsentHashes::Many(v) = &entry.hashes {
                bytes = bytes
                    .saturating_add(v.capacity().saturating_mul(std::mem::size_of::<u64>()));
            }
        }
        bytes
    }
}

#[cfg(test)]
#[cfg(feature = "compiler")]
#[path = "absent_tests.rs"]
mod tests;
