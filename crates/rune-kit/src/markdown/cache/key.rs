//! Cache key hashing with incremental prefix extension and stack-allocated candidate matching.

#[cfg(test)]
use std::cell::Cell;
use std::collections::hash_map::{DefaultHasher, RandomState};
use std::hash::{BuildHasher, Hash, Hasher};
use std::rc::Rc;

use super::super::Dialect;

/// How many recently parsed streams a next string may extend. Two views streaming side by side
/// (a lab's columns, GrowThenShow) alternate strings, so one remembered source would thrash both
/// back to a whole parse on every chunk; four hold each view's last two prefixes.
pub(super) const RECENT: usize = 4;

#[cfg(test)]
thread_local! {
    /// Total source bytes fed into `DefaultHasher` for cache keys (for stream-cost tests).
    pub(super) static HASHED_SRC_BYTES: Cell<usize> = const { Cell::new(0) };
    /// Total prefix/source bytes compared during cache prefix `starts_with` and key equality checks.
    pub(super) static PREFIX_COMPARED_BYTES: Cell<usize> = const { Cell::new(0) };
    /// Total source bytes copied into cache keys (`Rc<str>`) or streaming `copy_source` backings.
    pub(super) static SOURCE_COPIED_BYTES: Cell<usize> = const { Cell::new(0) };
}

#[derive(Clone, Eq)]
pub(in crate::markdown) struct CacheKey {
    pub(super) src: Rc<str>,
    pub(super) dialect: Dialect,
    pub(super) transform_id: Option<(u64, u64)>,
    hash: u64,
}

impl CacheKey {
    #[inline]
    pub(super) fn new(src: Rc<str>, dialect: Dialect, transform_id: Option<(u64, u64)>, hash: u64) -> Self {
        Self { src, dialect, transform_id, hash }
    }
}

impl PartialEq for CacheKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
            && self.dialect == other.dialect
            && self.transform_id == other.transform_id
            && (Rc::ptr_eq(&self.src, &other.src) || self.src == other.src)
    }
}

impl Hash for CacheKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

pub(super) struct LookupKey<'a> {
    src: &'a str,
    dialect: Dialect,
    transform_id: Option<(u64, u64)>,
    hash: u64,
}

impl<'a> LookupKey<'a> {
    #[inline]
    pub(super) fn build(
        builder: &RandomState,
        src: &'a str,
        dialect: Dialect,
        transform_id: Option<(u64, u64)>,
    ) -> Self {
        let mut h = builder.build_hasher();
        write_src_bytes(&mut h, src.as_bytes());
        Self::from_hasher(src, dialect, transform_id, h)
    }

    #[inline]
    pub(super) fn from_hasher(
        src: &'a str,
        dialect: Dialect,
        transform_id: Option<(u64, u64)>,
        src_hasher: DefaultHasher,
    ) -> Self {
        let hash = finish_key_hash(src_hasher, dialect, transform_id);
        Self { src, dialect, transform_id, hash }
    }
}

pub(super) trait CacheLookup {
    fn as_key(&self) -> (&str, Dialect, Option<(u64, u64)>, u64);
}

impl PartialEq for dyn CacheLookup + '_ {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        let (sa, da, ta, ha) = self.as_key();
        let (sb, db, tb, hb) = other.as_key();
        if !(ha == hb && da == db && ta == tb) {
            return false;
        }
        if std::ptr::eq(sa, sb) {
            return true;
        }
        let eq = sa == sb;
        #[cfg(test)]
        if sa.len() == sb.len() {
            let compared = if eq {
                sa.len()
            } else {
                let first_diff = sa.as_bytes().iter().zip(sb.as_bytes()).take_while(|(a, b)| a == b).count();
                (first_diff + 1).min(sa.len())
            };
            PREFIX_COMPARED_BYTES.with(|n| n.set(n.get() + compared));
        }
        eq
    }
}

impl Eq for dyn CacheLookup + '_ {}

impl Hash for dyn CacheLookup + '_ {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_key().3.hash(state);
    }
}

impl CacheLookup for CacheKey {
    #[inline]
    fn as_key(&self) -> (&str, Dialect, Option<(u64, u64)>, u64) {
        (&self.src, self.dialect, self.transform_id, self.hash)
    }
}

impl CacheLookup for LookupKey<'_> {
    #[inline]
    fn as_key(&self) -> (&str, Dialect, Option<(u64, u64)>, u64) {
        (self.src, self.dialect, self.transform_id, self.hash)
    }
}

impl<'a> std::borrow::Borrow<dyn CacheLookup + 'a> for CacheKey {
    #[inline]
    fn borrow(&self) -> &(dyn CacheLookup + 'a) {
        self
    }
}

/// Feeds raw source bytes into `DefaultHasher` without a length prefix; `LookupKey::build` and
/// incremental `RecentEntry` extension rely on `DefaultHasher::write` (SipHash-1-3) being
/// chunk-invariant across arbitrary split boundaries.
#[inline]
pub(super) fn write_src_bytes(hasher: &mut DefaultHasher, bytes: &[u8]) {
    #[cfg(test)]
    HASHED_SRC_BYTES.with(|n| n.set(n.get() + bytes.len()));
    hasher.write(bytes);
}

#[inline]
pub(super) fn finish_key_hash(
    mut src_hasher: DefaultHasher,
    dialect: Dialect,
    transform_id: Option<(u64, u64)>,
) -> u64 {
    // 0xff cannot occur in valid UTF-8, matching std's str::hash delimiter.
    src_hasher.write_u8(0xff);
    dialect.hash(&mut src_hasher);
    transform_id.hash(&mut src_hasher);
    src_hasher.finish()
}

/// `src.starts_with(prefix)` with test-only byte accounting for streaming prefix-compare cost.
#[inline]
pub(super) fn starts_with_counted(src: &str, prefix: &str) -> bool {
    let matched = src.starts_with(prefix);
    #[cfg(test)]
    if matched {
        PREFIX_COMPARED_BYTES.with(|n| n.set(n.get() + prefix.len()));
    } else if src.len() >= prefix.len() {
        let first_diff = src.as_bytes().iter().zip(prefix.as_bytes()).take_while(|(a, b)| a == b).count();
        PREFIX_COMPARED_BYTES.with(|n| n.set(n.get() + (first_diff + 1).min(prefix.len())));
    }
    matched
}

/// Allocates an `Rc<str>` copy of `src` with test-only byte accounting for source-copy cost.
#[inline]
pub(super) fn copy_src_rc(src: &str) -> Rc<str> {
    #[cfg(test)]
    SOURCE_COPIED_BYTES.with(|n| n.set(n.get() + src.len()));
    Rc::from(src)
}

/// Allocates an owned `String` copy of `src` with test-only byte accounting for source-copy cost.
#[inline]
pub(in crate::markdown) fn copy_src_string(src: &str) -> String {
    #[cfg(test)]
    SOURCE_COPIED_BYTES.with(|n| n.set(n.get() + src.len()));
    src.to_owned()
}

/// Cheap `O(1)` three-point byte probe to reject unrelated concurrent streams before `starts_with`.
#[inline]
pub(super) fn prefix_spot_match(src: &[u8], prefix: &[u8]) -> bool {
    let n = prefix.len();
    n == 0 || (src.len() >= n && src[n - 1] == prefix[n - 1] && src[0] == prefix[0] && src[n / 2] == prefix[n / 2])
}

/// Recent cache key paired with its mid-stream `DefaultHasher` over `key.src` bytes so append-only
/// growth hashes only the newly appended suffix in `O(delta)`.
pub(super) struct RecentEntry {
    pub(super) key: CacheKey,
    pub(super) src_hasher: DefaultHasher,
}

/// Explicit slot state so prefixes already removed before extension are skipped post-parse.
pub(super) enum CandidateSlot {
    Empty,
    Pending(CacheKey),
    Removed,
}

/// Fixed-capacity stack list of matching recent prefixes (at most `RECENT = 4`, zero heap allocation).
pub(super) struct Candidates {
    pub(super) slots: [CandidateSlot; RECENT],
    pub(super) len: usize,
}

impl Candidates {
    #[inline]
    pub(super) fn new() -> Self {
        Self { slots: [const { CandidateSlot::Empty }; RECENT], len: 0 }
    }

    #[inline]
    pub(super) fn push(&mut self, key: CacheKey) {
        if self.len < RECENT {
            self.slots[self.len] = CandidateSlot::Pending(key);
            self.len += 1;
        }
    }
}
