//! Vectorized `FAST_BLOCK` prefix/suffix edge trimming for [`super::Damage`].
//!
//! Advances both the leading unchanged prefix (`start`, seeded from a certified `skip_prefix`
//! when available) and the trailing unchanged suffix (`end`) in `FAST_BLOCK` (64-instance)
//! word-folded chunks before refining the `< FAST_BLOCK` boundary elements.

use crate::render::upload::prefix::UploadCleanSpans;
use crate::render::{INSTANCE_WORDS, Instance};

/// Block size for vectorized equal-chunk skipping (`64 * 128 B = 8 KiB`).
#[doc(hidden)] pub const FAST_BLOCK: usize = 64;

/// Whether two equally long instance slices hold the same bytes. Folds XORs per word so the loop
/// auto-vectorizes across instances instead of branching per element.
#[inline]
#[doc(hidden)] pub fn same_block(a: &[Instance], b: &[Instance]) -> bool {
    let words = |l| bytemuck::cast_slice::<Instance, [u32; INSTANCE_WORDS]>(l);
    let mut acc = [0u32; INSTANCE_WORDS];
    for (x, y) in words(a).iter().zip(words(b)) {
        for j in 0..INSTANCE_WORDS {
            acc[j] |= x[j] ^ y[j];
        }
    }
    acc == [0; INSTANCE_WORDS]
}

/// Extracts leading `skip_prefix` and trailing `skip_suffix` counts from normalized `clean_spans`,
/// clamped to `skip_prefix + skip_suffix <= old_len.min(new_len)` with `skip_suffix = 0` whenever
/// `old_len != new_len`.
#[inline]
pub(super) fn edge_skips(
    clean_spans: &UploadCleanSpans,
    old_len: usize,
    new_len: usize,
) -> (usize, usize) {
    let shared = old_len.min(new_len);
    let spans = clean_spans.as_slice();
    let skip_prefix = spans
        .first()
        .filter(|s| s.start == 0)
        .map_or(0, |s| (s.end as usize).min(shared));
    let skip_suffix = if old_len == new_len {
        spans
            .last()
            .filter(|s| !s.is_empty() && s.end as usize == new_len)
            .map_or(0, |s| new_len.saturating_sub(s.start as usize).min(new_len - skip_prefix))
    } else {
        0
    };
    (skip_prefix, skip_suffix)
}

/// Returns `(start, end)`: the exact longest byte-identical common prefix length (`start`) and
/// common suffix length (`end`) of `old_full` and `new_full` (with `start + end <= min(old, new)`).
///
/// When the caller supplies a certified `skip_prefix`, `[0..skip_prefix.min(shared))` is trusted
/// unchanged (checked with `debug_assert!`) before advancing `start` and `end` in `FAST_BLOCK`
/// chunks and refining the `< FAST_BLOCK` edges element-by-element.
#[inline]
#[doc(hidden)] pub fn trim_common_edges(
    old_full: &[Instance],
    new_full: &[Instance],
    skip_prefix: usize,
) -> (usize, usize) {
    trim_common_edges_with_suffix(old_full, new_full, skip_prefix, 0)
}

/// Like [`trim_common_edges`], also seeding the trailing suffix from a certified `skip_suffix`
/// whenever `old_full.len() == new_full.len()` (ignored when lengths differ, and clamped so
/// `skip_prefix + skip_suffix <= old_full.len().min(new_full.len())`).
#[inline]
#[doc(hidden)] pub fn trim_common_edges_with_suffix(
    old_full: &[Instance],
    new_full: &[Instance],
    skip_prefix: usize,
    skip_suffix: usize,
) -> (usize, usize) {
    let (old_len, new_len) = (old_full.len(), new_full.len());
    let shared = old_len.min(new_len);
    let mut start = skip_prefix.min(shared);
    debug_assert!(
        same_block(&old_full[..start], &new_full[..start]),
        "Damage skip_prefix [0..{start}) differed from previous instances"
    );
    let seed_end = if old_len == new_len {
        skip_suffix.min(shared - start)
    } else {
        0
    };
    debug_assert!(
        same_block(&old_full[old_len - seed_end..], &new_full[new_len - seed_end..]),
        "Damage skip_suffix [{}..{old_len}) differed from previous instances",
        old_len - seed_end,
    );
    let same =
        |o: usize, n: usize, len: usize| same_block(&old_full[o..o + len], &new_full[n..n + len]);

    let start_limit = shared - seed_end;
    for step in [FAST_BLOCK, 1] {
        while start + step <= start_limit && same(start, start, step) {
            start += step;
        }
    }
    if start == start_limit {
        return (shared, 0);
    }

    let max_end = shared - start;
    let mut end = seed_end;
    for step in [FAST_BLOCK, 1] {
        while end + step <= max_end && same(old_len - end - step, new_len - end - step, step) {
            end += step;
        }
    }

    (start, end)
}
