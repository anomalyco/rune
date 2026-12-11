use crate::render::{Instance, Kind};

use super::super::trim::{FAST_BLOCK, same_block};
use super::super::RectList;
use super::{InlineArea, MANY, Scratch, bounds, finalize_each_inline, hash};

/// Maximum mismatched indices handled on the zero-HashMap same-length fast path before delegating
/// to the general streaming multiset diff (`< MANY` so the exact `MANY` boundary and `> MANY`
/// shifted/disjoint slices keep using the streaming multiset path).
const FAST_DIFF_MAX: usize = MANY - 1;
/// Stack-only mismatch limit for the same-length fast path (covers typical steady-state frames
/// with a few animated elements without touching heap hash buffers).
const FAST_STACK_MAX: usize = 16;

/// Zero-HashMap fast path for equal-length trimmed slices `old` and `new`.
///
/// When `old.len() == new.len()`, byte-identical indices contribute `+1 - 1 = 0` to multiset counts
/// and appear at the same relative position in both lists. Skipping identical `FAST_BLOCK`-sized
/// chunks avoids hashing and probing `~2N` instances when two distant elements animate (e.g. a
/// sidebar spinner and a composer caret).
///
/// Returns `None` (delegating cleanly to the general multiset diff) whenever:
/// - mismatched indices reach `FAST_DIFF_MAX`,
/// - any mismatched entry is `Kind::Layer` or `Kind::LayerEnd` (which can alter enclosing layer
///   stacks or require full-scope expansion), or
/// - any hash in the mismatched subset cancels to net count `0` (e.g. swaps `[A, B] -> [B, A]` or
///   moves across unchanged middle items that require the full order check).
pub(super) fn try_same_len_fast_diff(
    old: &[Instance],
    new: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
) -> Option<(InlineArea, usize)> {
    debug_assert_eq!(old.len(), new.len());
    s.diffs.clear();
    let mut offset = 0usize;
    while offset < old.len() {
        let chunk_end = (offset + FAST_BLOCK).min(old.len());
        if same_block(&old[offset..chunk_end], &new[offset..chunk_end]) {
            offset = chunk_end;
            continue;
        }
        for i in offset..chunk_end {
            if bytemuck::bytes_of(&old[i]) != bytemuck::bytes_of(&new[i]) {
                if s.diffs.len() >= FAST_DIFF_MAX {
                    return None;
                }
                if matches!(old[i].kind(), Some(Kind::Layer | Kind::LayerEnd))
                    || matches!(new[i].kind(), Some(Kind::Layer | Kind::LayerEnd))
                {
                    return None;
                }
                s.diffs.push(i);
            }
        }
        offset = chunk_end;
    }
    let m = s.diffs.len();
    if m == 0 {
        return Some((InlineArea::Rects(RectList::new()), 0));
    }
    s.each.clear();
    if m <= FAST_STACK_MAX {
        let mut old_h = [0u64; FAST_STACK_MAX];
        let mut new_h = [0u64; FAST_STACK_MAX];
        for (k, &i) in s.diffs.iter().enumerate() {
            old_h[k] = hash(&old[i]);
            new_h[k] = hash(&new[i]);
        }
        for a in 0..m {
            let h = old_h[a];
            if new_h[..m].contains(&h) {
                let old_c = old_h[..m].iter().filter(|&&x| x == h).count();
                let new_c = new_h[..m].iter().filter(|&&x| x == h).count();
                if old_c == new_c {
                    return None;
                }
            }
        }
        for a in 0..m {
            let h = old_h[a];
            if !old_h[..a].contains(&h)
                && let Some(r) = bounds(&old[s.diffs[a]], size)
            {
                s.each.push(r);
            }
        }
        for b in 0..m {
            let h = new_h[b];
            if !new_h[..b].contains(&h)
                && !old_h[..m].contains(&h)
                && let Some(r) = bounds(&new[s.diffs[b]], size)
            {
                s.each.push(r);
            }
        }
    } else {
        s.fast_old.clear();
        s.fast_new.clear();
        for &i in &s.diffs {
            s.fast_old.push((hash(&old[i]), i));
            s.fast_new.push((hash(&new[i]), i));
        }
        s.fast_old.sort_unstable_by_key(|&(h, _)| h);
        s.fast_new.sort_unstable_by_key(|&(h, _)| h);
        let (mut oi, mut ni) = (0usize, 0usize);
        while oi < m || ni < m {
            let next_h = match (oi < m, ni < m) {
                (true, true) => s.fast_old[oi].0.min(s.fast_new[ni].0),
                (true, false) => s.fast_old[oi].0,
                (false, true) => s.fast_new[ni].0,
                (false, false) => unreachable!(),
            };
            let o_start = oi;
            while oi < m && s.fast_old[oi].0 == next_h { oi += 1; }
            let n_start = ni;
            while ni < m && s.fast_new[ni].0 == next_h { ni += 1; }
            let o_cnt = oi - o_start;
            let n_cnt = ni - n_start;
            if o_cnt == n_cnt {
                return None;
            }
            let inst = if o_cnt > 0 { &old[s.fast_old[o_start].1] } else { &new[s.fast_new[n_start].1] };
            if let Some(r) = bounds(inst, size) {
                s.each.push(r);
            }
        }
    }
    let used = m.max(s.each.len());
    Some((finalize_each_inline(&mut s.each, size), used))
}
