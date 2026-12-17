//! Pure-Rust `O(n log n)` prefix-doubling suffix array with fallible allocations and
//! LCP-accelerated binary search.

use alloc::vec::Vec;
use core::mem;

use crate::error::PatchError;

/// Maximum base-slice length indexable with `u32` suffix offsets and 1-based equivalence classes.
const MAX_INDEXED_LEN: u64 = (u32::MAX - 1) as u64;

/// Sorted suffix array over a borrowed byte slice.
pub(crate) struct SuffixArray<'a> {
    text: &'a [u8],
    sa: Vec<u32>,
}

impl<'a> SuffixArray<'a> {
    /// Builds the suffix array of `text` in `O(n log n)` time using `try_reserve_exact`.
    ///
    /// Returns [`PatchError::InputTooLarge`] if `text.len() > u32::MAX - 1`, or
    /// [`PatchError::OutOfMemory`] if any workspace buffer cannot be allocated.
    pub(crate) fn new(text: &'a [u8]) -> Result<Self, PatchError> {
        if (text.len() as u64) > MAX_INDEXED_LEN {
            return Err(PatchError::InputTooLarge);
        }
        let n = text.len();
        if n == 0 {
            return Ok(Self {
                text,
                sa: Vec::new(),
            });
        }
        let mut sa = try_alloc_u32(n)?;
        if n == 1 {
            return Ok(Self { text, sa });
        }

        let mut tmp_sa = try_alloc_u32(n)?;
        let mut rank = try_alloc_u32(n)?;
        let mut tmp_rank = try_alloc_u32(n)?;
        let mut cnt = try_alloc_u32(n.max(256) + 1)?;

        // Initial stable counting sort by the first byte of each suffix.
        for &b in text {
            cnt[usize::from(b)] += 1;
        }
        prefix_sums(&mut cnt[..256]);
        for (i, &b) in text.iter().enumerate() {
            let slot = &mut cnt[usize::from(b)];
            sa[*slot as usize] = i as u32;
            *slot += 1;
        }

        // Assign 1-based equivalence classes so `0` acts as the past-EOF sentinel.
        rank[sa[0] as usize] = 1;
        let mut classes = 1u32;
        for i in 1..n {
            if text[sa[i] as usize] != text[sa[i - 1] as usize] {
                classes += 1;
            }
            rank[sa[i] as usize] = classes;
        }
        if classes as usize == n {
            return Ok(Self { text, sa });
        }

        let mut k = 1usize;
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
            let buckets = (classes as usize) + 1;
            cnt[..buckets].fill(0);
            for &r in &rank {
                cnt[r as usize] += 1;
            }
            prefix_sums(&mut cnt[..buckets]);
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

        Ok(Self { text, sa })
    }

    /// Finds `(start, len)` of a longest prefix of `needle` occurring in `self.text`.
    pub(crate) fn longest_match(&self, needle: &[u8]) -> (usize, usize) {
        if self.sa.is_empty() || needle.is_empty() {
            return (0, 0);
        }
        let mut lo = 0usize;
        let mut hi = self.sa.len() - 1;
        let mut lo_lcp = common_prefix_len(&self.text[self.sa[lo] as usize..], needle);
        if lo == hi {
            return (self.sa[lo] as usize, lo_lcp);
        }
        let mut hi_lcp = common_prefix_len(&self.text[self.sa[hi] as usize..], needle);

        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            let suf = &self.text[self.sa[mid] as usize..];
            let skip = lo_lcp.min(hi_lcp);
            let lcp = skip + common_prefix_len(&suf[skip..], &needle[skip..]);
            if lcp < needle.len() && (lcp == suf.len() || needle[lcp] > suf[lcp]) {
                lo = mid;
                lo_lcp = lcp;
            } else {
                hi = mid;
                hi_lcp = lcp;
            }
        }

        if lo_lcp >= hi_lcp {
            (self.sa[lo] as usize, lo_lcp)
        } else {
            (self.sa[hi] as usize, hi_lcp)
        }
    }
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
fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    let len = a.len().min(b.len());
    let mut i = 0usize;
    for (ac, bc) in a[..len].chunks_exact(8).zip(b[..len].chunks_exact(8)) {
        if ac != bc {
            break;
        }
        i += 8;
    }
    while i < len && a[i] == b[i] {
        i += 1;
    }
    i
}
