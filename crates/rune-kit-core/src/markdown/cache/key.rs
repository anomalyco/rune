//! Cache key hashing with incremental prefix extension and stack-allocated candidate matching.

#[cfg(test)]
use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use super::super::Dialect;

/// How many recently parsed streams a next string may extend. Two views streaming side by side
/// (a lab's columns, GrowThenShow) alternate strings, so one remembered source would thrash both
/// back to a whole parse on every chunk; four hold each view's last two prefixes.
pub(super) const RECENT: usize = 4;

#[cfg(test)]
thread_local! {
    /// Total source bytes fed into `FxStreamHasher` for cache keys (for stream-cost tests).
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
        src: &'a str,
        dialect: Dialect,
        transform_id: Option<(u64, u64)>,
    ) -> Self {
        let mut h = FxStreamHasher::new();
        write_src_bytes(&mut h, src.as_bytes());
        let hash = finish_key_hash(&h, dialect, transform_id);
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

/// Multiplicative mixing constant matching `rune_motion::Fx`.
const FX_K: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
const fn fx_mix_word(state: u64, word: u64) -> u64 {
    (state.rotate_left(5) ^ word).wrapping_mul(FX_K)
}

#[inline]
const fn fx_finalize(mut state: u64) -> u64 {
    state ^= state >> 30;
    state = state.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    state ^= state >> 27;
    state = state.wrapping_mul(0x94d0_49bb_1331_11eb);
    state ^ (state >> 31)
}

/// Deterministic, chunk-invariant 64-bit streaming Fx hasher (16 bytes on native and `wasm32`).
///
/// Buffers fewer than 8 trailing bytes between calls and folds every complete 8-byte little-endian
/// word with `rune_motion::Fx`'s multiply-xor step, so `write_bytes(a); write_bytes(b)` yields the
/// exact same state as `write_bytes(a + b)` across arbitrary byte splits.
#[derive(Clone, Copy)]
pub(super) struct FxStreamHasher {
    state: u64,
    tail: [u8; 7],
    tail_len: u8,
}

impl Default for FxStreamHasher {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl FxStreamHasher {
    #[inline]
    pub(super) const fn new() -> Self {
        Self { state: FX_K, tail: [0; 7], tail_len: 0 }
    }

    #[inline]
    pub(super) fn write_bytes(&mut self, mut bytes: &[u8]) {
        let len = self.tail_len as usize;
        if len > 0 {
            let need = 8 - len;
            if bytes.len() < need {
                self.tail[len..len + bytes.len()].copy_from_slice(bytes);
                self.tail_len = (len + bytes.len()) as u8;
                return;
            }
            let mut block = [0u8; 8];
            block[..len].copy_from_slice(&self.tail[..len]);
            block[len..].copy_from_slice(&bytes[..need]);
            self.state = fx_mix_word(self.state, u64::from_le_bytes(block));
            self.tail_len = 0;
            bytes = &bytes[need..];
        }
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let word = u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            self.state = fx_mix_word(self.state, word);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.tail[..rem.len()].copy_from_slice(rem);
            self.tail_len = rem.len() as u8;
        }
    }

    /// Finalizes the key hash without mutating `self` so a remembered `RecentEntry::src_hasher`
    /// stays valid for subsequent suffix appends.
    #[inline]
    pub(super) fn finish_key_hash(&self, dialect: Dialect, transform_id: Option<(u64, u64)>) -> u64 {
        let mut state = self.state;
        // 0xff cannot occur in valid UTF-8, matching std's str::hash delimiter.
        let tail_len = self.tail_len as usize;
        let mut tail_block = [0u8; 8];
        tail_block[..tail_len].copy_from_slice(&self.tail[..tail_len]);
        tail_block[tail_len] = 0xff;
        state = fx_mix_word(state, u64::from_le_bytes(tail_block));
        let Dialect {
            autolink, autolink_code, hard_breaks, html_as_text, html_breaks,
            math_allow_suffix, alerts, details, footnotes,
        } = dialect;
        let dialect_bits = u64::from(autolink)
            | (u64::from(autolink_code) << 1)
            | (u64::from(hard_breaks) << 2)
            | (u64::from(html_as_text) << 3)
            | (u64::from(math_allow_suffix) << 4)
            | (u64::from(alerts) << 5)
            | (u64::from(details) << 6)
            | (u64::from(html_breaks) << 7)
            | (u64::from(footnotes) << 8);
        let meta = u64::from(self.tail_len) | (dialect_bits << 8) | (u64::from(transform_id.is_some()) << 24);
        state = fx_mix_word(state, meta);
        if let Some((lo, hi)) = transform_id {
            state = fx_mix_word(state, lo);
            state = fx_mix_word(state, hi);
        }
        fx_finalize(state)
    }
}

/// Hashes `bytes` directly with `FxStreamHasher` without bumping test-only `HASHED_SRC_BYTES`.
#[inline]
pub(super) fn hash_bytes_fx(bytes: &[u8]) -> u64 {
    let mut h = FxStreamHasher::new();
    h.write_bytes(bytes);
    let tail_len = h.tail_len as usize;
    let mut tail_block = [0u8; 8];
    tail_block[..tail_len].copy_from_slice(&h.tail[..tail_len]);
    tail_block[tail_len] = 0xff;
    let state = fx_mix_word(fx_mix_word(h.state, u64::from_le_bytes(tail_block)), bytes.len() as u64);
    fx_finalize(state)
}

/// Feeds raw source bytes into `FxStreamHasher` without a length prefix; `LookupKey::build` and
/// incremental `RecentEntry` extension rely on `FxStreamHasher::write_bytes` being
/// chunk-invariant across arbitrary split boundaries.
#[inline]
pub(super) fn write_src_bytes(hasher: &mut FxStreamHasher, bytes: &[u8]) {
    #[cfg(test)]
    HASHED_SRC_BYTES.with(|n| n.set(n.get() + bytes.len()));
    hasher.write_bytes(bytes);
}

#[inline]
pub(super) fn finish_key_hash(
    src_hasher: &FxStreamHasher,
    dialect: Dialect,
    transform_id: Option<(u64, u64)>,
) -> u64 {
    src_hasher.finish_key_hash(dialect, transform_id)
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

/// Recent cache key paired with its mid-stream `FxStreamHasher` over `key.src` bytes so append-only
/// growth hashes only the newly appended suffix in `O(delta)`.
pub(super) struct RecentEntry {
    pub(super) key: CacheKey,
    pub(super) src_hasher: FxStreamHasher,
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

#[cfg(test)]
mod tests {
    use super::{Dialect, FxStreamHasher, HASHED_SRC_BYTES, finish_key_hash, write_src_bytes};
    use std::cell::Cell;

    #[test]
    fn fx_stream_hasher_is_chunk_invariant_and_non_mutating() {
        assert_eq!(std::mem::size_of::<FxStreamHasher>(), 16);
        let data: Vec<u8> = (0usize..257).map(|i| ((i.wrapping_mul(73).wrapping_add(19)) & 0xff) as u8).collect();
        let dialect = Dialect::default();
        let alt_dialect = Dialect::new().hard_breaks(true).html_as_text(true);
        let transform_id = Some((0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210));
        let pattern = [0usize, 1, 2, 0, 3, 7, 8, 9, 1, 13, 16, 4];

        for len in 0..=257 {
            let slice = &data[..len];
            let mut whole = FxStreamHasher::new();
            whole.write_bytes(slice);
            let want = whole.finish_key_hash(dialect, transform_id);
            assert_eq!(finish_key_hash(&whole, dialect, transform_id), want);

            for step in [1usize, 2, 3, 7, 8, 9] {
                let mut h = FxStreamHasher::new();
                for chunk in slice.chunks(step) {
                    h.write_bytes(chunk);
                }
                assert_eq!(h.finish_key_hash(dialect, transform_id), want, "len={len} step={step}");
            }

            let mut mixed = FxStreamHasher::new();
            let mut pos = 0usize;
            let mut pi = 0usize;
            while pos < slice.len() {
                let take = pattern[pi % pattern.len()].min(slice.len() - pos);
                mixed.write_bytes(&slice[pos..pos + take]);
                if pi == 3 {
                    // Finishing mid-stream must not perturb state for the remaining suffix.
                    let _ = mixed.finish_key_hash(alt_dialect, None);
                    let _ = mixed.finish_key_hash(dialect, Some((1, 2)));
                }
                pos += take;
                pi += 1;
            }
            assert_eq!(mixed.finish_key_hash(dialect, transform_id), want, "len={len} mixed");
        }

        let empty = FxStreamHasher::default().finish_key_hash(dialect, None);
        let mut zeros = FxStreamHasher::new();
        zeros.write_bytes(&[0u8; 8]);
        assert_ne!(empty, zeros.finish_key_hash(dialect, None));
        assert_ne!(empty, FxStreamHasher::new().finish_key_hash(alt_dialect, None));
        assert_ne!(empty, FxStreamHasher::new().finish_key_hash(dialect, Some((0, 0))));
        assert_ne!(
            FxStreamHasher::new().finish_key_hash(dialect, Some((0, 0))),
            FxStreamHasher::new().finish_key_hash(dialect, Some((1, 0))),
        );

        let before = HASHED_SRC_BYTES.with(Cell::get);
        let mut counted = FxStreamHasher::new();
        write_src_bytes(&mut counted, b"hello ");
        write_src_bytes(&mut counted, b"world!");
        assert_eq!(HASHED_SRC_BYTES.with(Cell::get) - before, 12);
    }
}
