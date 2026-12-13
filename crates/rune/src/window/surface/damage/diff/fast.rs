use crate::render::{
    Instance, Kind, LAYER_DROP_SHADOW_PARAM, LAYER_MOTION_BLUR_PARAM, layer_blur,
};

use super::super::RectList;
use super::super::trim::{FAST_BLOCK, same_block};
use super::flat_rect::{
    MAX_SYM_HOLES, SymPair, finalize_with_holes_inline, is_flat_opaque_rect, middle_layers_safe,
    push_sym_diff_strips, shared_opaque_interior,
};
use super::{InlineArea, MANY, Scratch, bounds, hash};

/// Maximum mismatched indices handled on the zero-HashMap same-length fast path before delegating
/// to the general streaming multiset diff (`< MANY` so the exact `MANY` boundary and `> MANY`
/// shifted/disjoint slices keep using the streaming multiset path).
const FAST_DIFF_MAX: usize = MANY - 1;
/// Stack-only mismatch limit for the same-length fast path (covers typical steady-state frames
/// with a few animated elements without touching heap hash buffers).
const FAST_STACK_MAX: usize = 16;
/// Maximum qualifying opaque `Kind::Rect` candidates scanned per contiguous diff run.
const MAX_RUN_CANDIDATES: usize = 16;
/// Early mismatch sample size at which `try_same_len_fast_diff` checks for a uniform rigid shift
/// on `> MANY` slices so scroll frames bail after 64 probes instead of scanning 1,023 instances.
const SCROLL_EARLY_BAIL: usize = 64;

/// Returns `true` when at least three-quarters of the sampled mismatched indices share one
/// non-zero axis-aligned integer translation `(dx, dy)` on a `> MANY` slice.
fn looks_like_uniform_scroll(old: &[Instance], new: &[Instance], diffs: &[usize]) -> bool {
    let mut tally = [(0i32, 0i32, 0usize); 4];
    let threshold = (diffs.len() * 3) / 4;
    for &i in diffs {
        let (dx, dy) = (new[i].rect[0] - old[i].rect[0], new[i].rect[1] - old[i].rect[1]);
        if (dx == 0.0) == (dy == 0.0)
            || dx.fract() != 0.0
            || dy.fract() != 0.0
            || !dx.is_finite()
            || !dy.is_finite()
        {
            continue;
        }
        let (idx, idy) = (dx as i32, dy as i32);
        for slot in &mut tally {
            if slot.2 == 0 || (slot.0 == idx && slot.1 == idy) {
                slot.0 = idx;
                slot.1 = idy;
                slot.2 += 1;
                if slot.2 >= threshold {
                    return true;
                }
                break;
            }
        }
    }
    false
}

/// Counts occurrences of `h` in a sorted `(hash, index)` slice.
#[inline]
fn sorted_count(sorted: &[(u64, usize)], h: u64) -> usize {
    let lo = sorted.partition_point(|&(x, _)| x < h);
    sorted[lo..].iter().take_while(|&&(x, _)| x == h).count()
}

/// Returns `true` when `needle` does not appear byte-identically at any unchanged index outside
/// `diffs` (matching `diff.rs`'s middle-slice uniqueness guard `!new_hashes.contains(&h)` /
/// `!old_hashes.contains(&h)` so duplicate unchanged instances stay in exact parity).
fn absent_outside_diffs(slice: &[Instance], diffs: &[usize], needle: &Instance) -> bool {
    let needle_bytes = bytemuck::bytes_of(needle);
    let mut cursor = 0usize;
    for &d in diffs {
        for inst in &slice[cursor..d] {
            if inst.params[1] == needle.params[1]
                && inst.rect == needle.rect
                && bytemuck::bytes_of(inst) == needle_bytes
            {
                return false;
            }
        }
        cursor = d + 1;
    }
    for inst in &slice[cursor..] {
        if inst.params[1] == needle.params[1]
            && inst.rect == needle.rect
            && bytemuck::bytes_of(inst) == needle_bytes
        {
            return false;
        }
    }
    true
}

/// Pairs unique (`+1` / `-1`) same-style opaque `Kind::Rect` instances within one contiguous run
/// of mismatched indices (`diffs[run_start..run_end]`), enforcing strictly increasing
/// `(old_idx, new_idx)` painter order to mirror `flat_rect::collect_gap_pairs`.
#[allow(clippy::too_many_arguments)]
fn collect_run_pairs(
    old: &[Instance],
    new: &[Instance],
    diffs: &[usize],
    run: std::ops::Range<usize>,
    size: (u32, u32),
    hash_of_old: impl Fn(usize) -> u64,
    hash_of_new: impl Fn(usize) -> u64,
    is_unique_old: impl Fn(u64) -> bool,
    is_unique_new: impl Fn(u64) -> bool,
    out: &mut Vec<SymPair>,
) {
    if out.len() >= MAX_SYM_HOLES {
        return;
    }
    let mut old_cands = [(0usize, 0u64); MAX_RUN_CANDIDATES];
    let mut old_n = 0usize;
    let mut new_cands = [(0usize, 0u64); MAX_RUN_CANDIDATES];
    let mut new_n = 0usize;
    for k in run {
        let idx = diffs[k];
        if old_n < MAX_RUN_CANDIDATES && is_flat_opaque_rect(&old[idx]) {
            let h = hash_of_old(k);
            if is_unique_old(h)
                && !out.iter().any(|p| p.old_hash == h)
                && !old_cands[..old_n].iter().any(|&(_, ch)| ch == h)
                && absent_outside_diffs(old, diffs, &old[idx])
            {
                old_cands[old_n] = (idx, h);
                old_n += 1;
            }
        }
        if new_n < MAX_RUN_CANDIDATES && is_flat_opaque_rect(&new[idx]) {
            let h = hash_of_new(k);
            if is_unique_new(h)
                && !out.iter().any(|p| p.new_hash == h)
                && !new_cands[..new_n].iter().any(|&(_, ch)| ch == h)
                && absent_outside_diffs(new, diffs, &new[idx])
            {
                new_cands[new_n] = (idx, h);
                new_n += 1;
            }
        }
    }
    if old_n == 0 || new_n == 0 {
        return;
    }
    let mut min_new_slot = 0usize;
    for &(oi, oh) in &old_cands[..old_n] {
        if out.len() >= MAX_SYM_HOLES || min_new_slot >= new_n {
            break;
        }
        let mut best: Option<(usize, u64, [u32; 4])> = None;
        for (rel, &(nj, _)) in new_cands[min_new_slot..new_n].iter().enumerate() {
            let slot = min_new_slot + rel;
            if out.last().is_some_and(|prev| oi <= prev.old_idx || nj <= prev.new_idx) {
                continue;
            }
            if let Some(inter) = shared_opaque_interior(&old[oi], &new[nj], size) {
                let a = super::area_u64(inter);
                if best.is_none_or(|b| a > b.1) {
                    best = Some((slot, a, inter));
                }
            }
        }
        if let Some((slot, _, inter)) = best {
            min_new_slot = slot + 1;
            let (nj, nh) = new_cands[slot];
            out.push(SymPair {
                old_hash: oh,
                new_hash: nh,
                old_idx: oi,
                new_idx: nj,
                inter,
            });
        }
    }
}

/// Matches `layers::layer_is_spatial`: any `Kind::Layer` with non-finite bounds/clip/blur,
/// blur sigma `> 0`, a layer transform, motion blur, or drop shadow requires full scope expansion
/// in `expand_changed_layers` whenever a descendant changes.
#[inline]
fn layer_is_spatial(inst: &Instance) -> bool {
    !inst.rect.iter().all(|v| v.is_finite())
        || !inst.clip.iter().all(|v| v.is_finite())
        || !inst.params[2].is_finite()
        || layer_blur::sigma(inst.params[2]) > 0.0
        || inst.layer_transform().is_some()
        || inst.params[3] == LAYER_MOTION_BLUR_PARAM
        || inst.params[3] == LAYER_DROP_SHADOW_PARAM
}

/// Returns `true` when `old_prefix` underflows or leaves a spatial `Kind::Layer` open across
/// `old`, or when `old` contains any unchanged spatial `Kind::Layer` that could surround a
/// changed child and require `expand_changed_layers`.
fn has_enclosing_or_middle_spatial_layer(old_prefix: &[Instance], old: &[Instance]) -> bool {
    let mut depth = 0usize;
    let mut spatial_depth: Option<usize> = None;
    for inst in old_prefix {
        match inst.kind() {
            Some(Kind::Layer) => {
                if spatial_depth.is_none() && layer_is_spatial(inst) {
                    spatial_depth = Some(depth);
                }
                depth += 1;
            }
            Some(Kind::LayerEnd) => {
                let Some(next) = depth.checked_sub(1) else {
                    return true;
                };
                depth = next;
                if spatial_depth == Some(depth) {
                    spatial_depth = None;
                }
            }
            _ => {}
        }
    }
    if spatial_depth.is_some() {
        return true;
    }
    old.iter()
        .any(|inst| inst.kind() == Some(Kind::Layer) && layer_is_spatial(inst))
}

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
///   stacks or require full-scope expansion),
/// - `old_prefix` leaves an open spatial layer (or underflows) or `old` contains an unchanged
///   spatial `Kind::Layer` (which requires `expand_changed_layers` for changed children), or
/// - any hash in the mismatched subset cancels to net count `0` (e.g. swaps `[A, B] -> [B, A]` or
///   moves across unchanged middle items that require the full order check).
pub(super) fn try_same_len_fast_diff(
    old_prefix: &[Instance],
    old: &[Instance],
    new: &[Instance],
    size: (u32, u32),
    s: &mut Scratch,
    most_pct: u32,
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
                if s.diffs.len() == SCROLL_EARLY_BAIL
                    && old.len() > MANY
                    && looks_like_uniform_scroll(old, new, &s.diffs)
                {
                    return None;
                }
            }
        }
        offset = chunk_end;
    }
    let m = s.diffs.len();
    if m == 0 {
        return Some((InlineArea::Rects(RectList::new()), 0));
    }
    if has_enclosing_or_middle_spatial_layer(old_prefix, old) {
        return None;
    }
    s.each.clear();
    s.sym_holes.clear();
    s.sym_pairs.clear();
    let has_flat_cand = s.diffs.iter().any(|&i| is_flat_opaque_rect(&old[i]))
        && s.diffs.iter().any(|&i| is_flat_opaque_rect(&new[i]));
    // Lines 143-147 already rejected any mismatched `Kind::Layer | Kind::LayerEnd` index, so
    // every layer marker in `old` and `new` is unchanged (`layer_markers_unchanged == true`).
    // Mirror `diff.rs`'s `middle_layers_safe` guard for exact fast/general parity.
    let allow_sym = has_flat_cand && middle_layers_safe(old_prefix, old, new, true);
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
        if allow_sym {
            let mut run_start = 0usize;
            while run_start < m {
                let mut run_end = run_start + 1;
                while run_end < m && s.diffs[run_end] == s.diffs[run_end - 1] + 1 {
                    run_end += 1;
                }
                collect_run_pairs(
                    old,
                    new,
                    &s.diffs,
                    run_start..run_end,
                    size,
                    |k| old_h[k],
                    |k| new_h[k],
                    |h| {
                        old_h[..m].iter().filter(|&&x| x == h).count() == 1
                            && !new_h[..m].contains(&h)
                    },
                    |h| {
                        new_h[..m].iter().filter(|&&x| x == h).count() == 1
                            && !old_h[..m].contains(&h)
                    },
                    &mut s.sym_pairs,
                );
                run_start = run_end;
            }
            for &pair in &s.sym_pairs {
                push_sym_diff_strips(
                    &old[pair.old_idx],
                    &new[pair.new_idx],
                    pair.inter,
                    size,
                    &mut s.each,
                    &mut s.sym_holes,
                );
            }
        }
        if s.sym_pairs.is_empty() {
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
            // Occurrence-indexed suppression: never suppress an unpaired occurrence by hash.
            for &idx in &s.diffs {
                if !s.sym_pairs.iter().any(|p| p.old_idx == idx)
                    && let Some(r) = bounds(&old[idx], size)
                {
                    s.each.push(r);
                }
                if !s.sym_pairs.iter().any(|p| p.new_idx == idx)
                    && let Some(r) = bounds(&new[idx], size)
                {
                    s.each.push(r);
                }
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
        // First pass: detect cancelling multiset counts before any pairing or emission.
        {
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
                if oi - o_start == ni - n_start {
                    return None;
                }
            }
        }
        if allow_sym {
            let mut run_start = 0usize;
            while run_start < m {
                let mut run_end = run_start + 1;
                while run_end < m && s.diffs[run_end] == s.diffs[run_end - 1] + 1 {
                    run_end += 1;
                }
                collect_run_pairs(
                    old,
                    new,
                    &s.diffs,
                    run_start..run_end,
                    size,
                    |k| hash(&old[s.diffs[k]]),
                    |k| hash(&new[s.diffs[k]]),
                    |h| sorted_count(&s.fast_old, h) == 1 && sorted_count(&s.fast_new, h) == 0,
                    |h| sorted_count(&s.fast_new, h) == 1 && sorted_count(&s.fast_old, h) == 0,
                    &mut s.sym_pairs,
                );
                run_start = run_end;
            }
            for &pair in &s.sym_pairs {
                push_sym_diff_strips(
                    &old[pair.old_idx],
                    &new[pair.new_idx],
                    pair.inter,
                    size,
                    &mut s.each,
                    &mut s.sym_holes,
                );
            }
        }
        if s.sym_pairs.is_empty() {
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
                let inst = if oi > o_start {
                    &old[s.fast_old[o_start].1]
                } else {
                    &new[s.fast_new[n_start].1]
                };
                if let Some(r) = bounds(inst, size) {
                    s.each.push(r);
                }
            }
        } else {
            for &idx in &s.diffs {
                if !s.sym_pairs.iter().any(|p| p.old_idx == idx)
                    && let Some(r) = bounds(&old[idx], size)
                {
                    s.each.push(r);
                }
                if !s.sym_pairs.iter().any(|p| p.new_idx == idx)
                    && let Some(r) = bounds(&new[idx], size)
                {
                    s.each.push(r);
                }
            }
        }
    }
    let used = m.max(s.each.len());
    let area = if s.sym_holes.is_empty() {
        super::finalize_each_inline_with_most(&mut s.each, size, most_pct)
    } else {
        finalize_with_holes_inline(&mut s.each, &s.sym_holes, size)
    };
    Some((area, used))
}
