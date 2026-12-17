//! Vectorized `FAST_BLOCK` prefix/suffix edge trimming for [`super::Damage`].
//!
//! Advances both the leading unchanged prefix (`start`, seeded from a certified `skip_prefix`
//! when available) and the trailing unchanged suffix (`end`) in `FAST_BLOCK` (64-instance)
//! word-folded chunks before refining the `< FAST_BLOCK` boundary elements.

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
    let (old_len, new_len) = (old_full.len(), new_full.len());
    let shared = old_len.min(new_len);
    let mut start = skip_prefix.min(shared);
    debug_assert!(
        same_block(&old_full[..start], &new_full[..start]),
        "Damage skip_prefix [0..{start}) differed from previous instances"
    );
    let same =
        |o: usize, n: usize, len: usize| same_block(&old_full[o..o + len], &new_full[n..n + len]);

    for step in [FAST_BLOCK, 1] {
        while start + step <= shared && same(start, start, step) {
            start += step;
        }
    }

    let max_end = shared - start;
    let mut end = 0usize;
    for step in [FAST_BLOCK, 1] {
        while end + step <= max_end && same(old_len - end - step, new_len - end - step, step) {
            end += step;
        }
    }

    (start, end)
}
