//! Pure-Rust `O(n log n)` prefix-doubling suffix array with fallible allocations,
//! 2-byte prefix bucket seeding/directory, and LCP-accelerated binary search.

use alloc::vec::Vec;
use core::mem;

use crate::error::PatchError;

/// Maximum base-slice length indexable with `u32` suffix offsets and 1-based equivalence classes.
const MAX_INDEXED_LEN: u64 = (u32::MAX - 1) as u64;

/// Number of distinct 2-byte prefix buckets (`256 * 256`).
const BUCKET_COUNT: usize = 1 << 16;

/// Minimum input length to seed sorting with a 2-byte counting sort (`k = 2`) instead of 1-byte.
const BUCKET_SEED_MIN_LEN: usize = 256;

/// Minimum input length to retain the `65,537`-entry (`262,148`-byte) bucket directory for queries.
const BUCKET_DIR_MIN_LEN: usize = 512;

/// Sorted suffix array over a borrowed byte slice.
pub(crate) struct SuffixArray<'a> {
    text: &'a [u8],
    sa: Vec<u32>,
    /// Optional `BUCKET_COUNT + 1` prefix-sum directory where `buckets[k]..buckets[k + 1]` spans
    /// the suffixes in 2-byte bucket `k`, with the trailing 1-byte suffix `n - 1` placed first in
    /// bucket `(text[n - 1] << 8)`.
    buckets: Option<Vec<u32>>,
}

impl<'a> SuffixArray<'a> {
    /// Builds the suffix array of `text` in `O(n log n)` time using `try_reserve_exact`.
    ///
    /// For inputs of at least `256` bytes, attempts to allocate a `65,537`-entry (`262,148`-byte)
    /// 2-byte bucket table to seed prefix doubling at `k = 2` (skipping the `k = 1` pass),
    /// falling back to the 1-byte seed if that optional buffer cannot be allocated. For inputs of
    /// at least `512` bytes, the directory is retained to narrow `longest_match` queries.
    ///
    /// Returns [`PatchError::InputTooLarge`] if `text.len() > u32::MAX - 1`, or
    /// [`PatchError::OutOfMemory`] if any required workspace buffer cannot be allocated.
    pub(crate) fn new(text: &'a [u8]) -> Result<Self, PatchError> {
        if (text.len() as u64) > MAX_INDEXED_LEN {
            return Err(PatchError::InputTooLarge);
        }
        let n = text.len();
        if n == 0 {
            return Ok(Self {
                text,
                sa: Vec::new(),
                buckets: None,
            });
        }
        let mut sa = try_alloc_u32(n)?;
        if n == 1 {
            return Ok(Self {
                text,
                sa,
                buckets: None,
            });
        }

        let mut tmp_sa = try_alloc_u32(n)?;
        let mut rank = try_alloc_u32(n)?;
        let mut tmp_rank = try_alloc_u32(n)?;
        let mut cnt = try_alloc_u32(n.max(256) + 1)?;

        let bucket_buf = if n >= BUCKET_SEED_MIN_LEN {
            try_alloc_u32(BUCKET_COUNT + 1).ok()
        } else {
            None
        };
        let (mut classes, mut k, buckets) = if let Some(mut dir) = bucket_buf {
            let classes = seed_bigrams(text, &mut sa, &mut rank, &mut dir);
            let retained = (n >= BUCKET_DIR_MIN_LEN).then_some(dir);
            (classes, 2usize, retained)
        } else {
            let classes = seed_bytes(text, &mut sa, &mut rank, &mut cnt[..256]);
            (classes, 1usize, None)
        };
        if classes as usize == n {
            return Ok(Self { text, sa, buckets });
        }

        while k < n {
            // Order suffixes by second key `rank_at(i + k)` directly from `sa`.
            let mut out = 0usize;
            for i in (n - k)..n {
                tmp_sa[out] = i as u32;
                out += 1;
            }
            for &idx in &sa {
                let pos = idx as usize;
                if pos >= k {
                    tmp_sa[out] = (pos - k) as u32;
                    out += 1;
                }
            }

            // Stable counting sort by first key `rank[i]`.
            let count_len = (classes as usize) + 1;
            cnt[..count_len].fill(0);
            for &r in &rank {
                cnt[r as usize] += 1;
            }
            prefix_sums(&mut cnt[..count_len]);
            for &idx in &tmp_sa {
                let slot = &mut cnt[rank[idx as usize] as usize];
                sa[*slot as usize] = idx;
                *slot += 1;
            }

            // Recompute 1-based equivalence classes for the doubled prefix length `2 * k`.
            tmp_rank[sa[0] as usize] = 1;
            classes = 1;
            for i in 1..n {
                let prev = sa[i - 1] as usize;
                let cur = sa[i] as usize;
                let prev_second = if k < n - prev { rank[prev + k] } else { 0 };
                let cur_second = if k < n - cur { rank[cur + k] } else { 0 };
                if rank[cur] != rank[prev] || cur_second != prev_second {
                    classes += 1;
                }
                tmp_rank[cur] = classes;
            }
            mem::swap(&mut rank, &mut tmp_rank);
            if classes as usize == n {
                break;
            }
            k = k.saturating_mul(2);
        }

        Ok(Self { text, sa, buckets })
    }

    /// Finds `(start, len)` of a longest prefix of `needle` occurring in `self.text`.
    pub(crate) fn longest_match(&self, needle: &[u8]) -> (usize, usize) {
        if self.sa.is_empty() || needle.is_empty() {
            return (0, 0);
        }
        if needle.len() >= 2 {
            if let Some(buckets) = self.buckets.as_deref() {
                return self.longest_match_bucketed(needle, buckets);
            }
        }
        let lo = 0usize;
        let hi = self.sa.len() - 1;
        let lo_lcp = common_prefix_len(&self.text[self.sa[lo] as usize..], needle);
        if lo == hi {
            return (self.sa[lo] as usize, lo_lcp);
        }
        let hi_lcp = common_prefix_len(&self.text[self.sa[hi] as usize..], needle);
        self.binary_search(needle, lo, hi, lo_lcp, hi_lcp)
    }

    fn longest_match_bucketed(&self, needle: &[u8], buckets: &[u32]) -> (usize, usize) {
        let n = self.sa.len();
        let key = bigram(needle[0], needle[1]);
        let b_lo = buckets[key] as usize;
        let b_hi = buckets[key + 1] as usize;
        // Skip the trailing 1-byte suffix `n - 1` when it occupies slot `b_lo` (only possible
        // when `needle[1] == 0`); its length is `1 < 2`, so it sorts strictly before `needle`.
        let eff_lo = if b_lo < b_hi && self.sa[b_lo] as usize == n - 1 {
            b_lo + 1
        } else {
            b_lo
        };
        if eff_lo == b_hi {
            if b_hi == 0 {
                let pos = self.sa[0] as usize;
                return (pos, common_prefix_len(&self.text[pos..], needle));
            }
            // Match the unbucketed binary search's terminal `(lo, hi)` pair, including `b_hi == n`
            // where `sa[n - 2]` wins equal-LCP ties over `sa[n - 1]`.
            let hi = b_hi.min(n - 1);
            let lo = hi - 1;
            let lo_lcp = common_prefix_len(&self.text[self.sa[lo] as usize..], needle);
            let hi_lcp = common_prefix_len(&self.text[self.sa[hi] as usize..], needle);
            return self.pick_better(lo, lo_lcp, hi, hi_lcp);
        }

        let lo = eff_lo;
        let hi = b_hi - 1;
        let lo_suf = &self.text[self.sa[lo] as usize..];
        let lo_lcp = 2 + common_prefix_len(&lo_suf[2..], &needle[2..]);
        if lo == hi || !suffix_lt_needle(lo_suf, needle, lo_lcp) {
            return (self.sa[lo] as usize, lo_lcp);
        }
        let hi_suf = &self.text[self.sa[hi] as usize..];
        let hi_lcp = 2 + common_prefix_len(&hi_suf[2..], &needle[2..]);
        if suffix_lt_needle(hi_suf, needle, hi_lcp) {
            if b_hi < n {
                // Full-array search stops at `(b_hi - 1, b_hi)` where `lcp(b_hi) <= 1 < 2`.
                return (self.sa[hi] as usize, hi_lcp);
            }
            // Full-array search stops at `(n - 2, n - 1)`; both lie in `eff_lo..b_hi`.
            let prev = hi - 1;
            let prev_lcp = if prev == lo {
                lo_lcp
            } else {
                2 + common_prefix_len(&self.text[self.sa[prev] as usize + 2..], &needle[2..])
            };
            return self.pick_better(prev, prev_lcp, hi, hi_lcp);
        }
        self.binary_search(needle, lo, hi, lo_lcp, hi_lcp)
    }

    #[inline]
    fn binary_search(
        &self,
        needle: &[u8],
        mut lo: usize,
        mut hi: usize,
        mut lo_lcp: usize,
        mut hi_lcp: usize,
    ) -> (usize, usize) {
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            let suf = &self.text[self.sa[mid] as usize..];
            let skip = lo_lcp.min(hi_lcp);
            let lcp = skip + common_prefix_len(&suf[skip..], &needle[skip..]);
            if suffix_lt_needle(suf, needle, lcp) {
                lo = mid;
                lo_lcp = lcp;
            } else {
                hi = mid;
                hi_lcp = lcp;
            }
        }
        self.pick_better(lo, lo_lcp, hi, hi_lcp)
    }

    #[inline]
    fn pick_better(&self, lo: usize, lo_lcp: usize, hi: usize, hi_lcp: usize) -> (usize, usize) {
        if lo_lcp >= hi_lcp {
            (self.sa[lo] as usize, lo_lcp)
        } else {
            (self.sa[hi] as usize, hi_lcp)
        }
    }
}

fn seed_bytes(text: &[u8], sa: &mut [u32], rank: &mut [u32], cnt: &mut [u32]) -> u32 {
    for &b in text {
        cnt[usize::from(b)] += 1;
    }
    prefix_sums(cnt);
    for (i, &b) in text.iter().enumerate() {
        let slot = &mut cnt[usize::from(b)];
        sa[*slot as usize] = i as u32;
        *slot += 1;
    }

    // Assign 1-based equivalence classes so `0` acts as the past-EOF sentinel.
    rank[sa[0] as usize] = 1;
    let mut classes = 1u32;
    for i in 1..text.len() {
        if text[sa[i] as usize] != text[sa[i - 1] as usize] {
            classes += 1;
        }
        rank[sa[i] as usize] = classes;
    }
    classes
}

fn seed_bigrams(text: &[u8], sa: &mut [u32], rank: &mut [u32], dir: &mut [u32]) -> u32 {
    let last = text.len() - 1;
    let last_key = bigram(text[last], 0);
    dir[last_key] += 1;
    for pair in text.windows(2) {
        dir[bigram(pair[0], pair[1])] += 1;
    }
    prefix_sums(&mut dir[..BUCKET_COUNT]);

    // Place the trailing 1-byte suffix `last` at the front of its bucket so `[b] < [b, 0x00, ...]`.
    let last_slot = &mut dir[last_key];
    sa[*last_slot as usize] = last as u32;
    *last_slot += 1;
    for (i, pair) in text.windows(2).enumerate() {
        let slot = &mut dir[bigram(pair[0], pair[1])];
        sa[*slot as usize] = i as u32;
        *slot += 1;
    }

    // Recover bucket start offsets in place (`dir[k]` holds the exclusive end of bucket `k`).
    dir.copy_within(..BUCKET_COUNT, 1);
    dir[0] = 0;

    // Assign 1-based 2-byte classes; keep `last` in its own singleton class because EOF precedes
    // `0x00` even though `last` shares bucket `(text[last] << 8)` with `[b, 0x00]`.
    let first = sa[0] as usize;
    rank[first] = 1;
    let mut classes = 1u32;
    let mut prev_pos = first;
    let mut prev_key = bigram_at(text, first);
    for &idx in &sa[1..] {
        let cur_pos = idx as usize;
        let cur_key = bigram_at(text, cur_pos);
        if cur_key != prev_key || cur_pos == last || prev_pos == last {
            classes += 1;
        }
        rank[cur_pos] = classes;
        prev_pos = cur_pos;
        prev_key = cur_key;
    }
    classes
}

#[inline]
fn bigram(b0: u8, b1: u8) -> usize {
    (usize::from(b0) << 8) | usize::from(b1)
}

#[inline]
fn bigram_at(text: &[u8], pos: usize) -> usize {
    let b1 = if pos + 1 < text.len() {
        text[pos + 1]
    } else {
        0
    };
    bigram(text[pos], b1)
}

#[inline]
fn suffix_lt_needle(suf: &[u8], needle: &[u8], lcp: usize) -> bool {
    lcp < needle.len() && (lcp == suf.len() || needle[lcp] > suf[lcp])
}

#[inline]
fn prefix_sums(counts: &mut [u32]) {
    let mut sum = 0u32;
    for c in counts {
        let v = *c;
        *c = sum;
        sum += v;
    }
}

#[inline]
fn try_alloc_u32(len: usize) -> Result<Vec<u32>, PatchError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| PatchError::OutOfMemory)?;
    v.resize(len, 0);
    Ok(v)
}

#[inline]
pub(crate) fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<8>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<8>();
    let mut i = 0usize;
    for (ac, bc) in a_chunks.iter().zip(b_chunks.iter()) {
        let diff = u64::from_le_bytes(*ac) ^ u64::from_le_bytes(*bc);
        if diff != 0 {
            return i + (diff.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    for (&ab, &bb) in a_tail.iter().zip(b_tail.iter()) {
        if ab != bb {
            break;
        }
        i += 1;
    }
    i
}

#[cfg(test)]
#[path = "suffix_fast_tests.rs"]
mod suffix_fast_tests;
