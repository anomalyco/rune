//! Strictly ordered instance matching, LIS monotonic pruning, layer-scope verification, and
//! stationary border carving for [`super::plan_scroll`].

#![forbid(unsafe_code)]

use crate::render::{Instance, Kind};

use super::super::diff::{area_u64, bounds, hash, intersect_rect, join};
use super::flat::{
    MIN_FLAT_PAIR_AREA, can_match_resized, hash_scroll_flat_style, same_scroll_opaque_rect_style,
    scroll_shared_opaque_interior, scroll_shared_shifted_opaque_interior,
};
use super::geom::{
    backdrop_blur_expanded_bounds, clamp_blit_dst, edge_disjoint_layer_pad, expand_rect_clamped,
    hash_noclip, hazard_expanded_bounds, is_scroll_safe_layer,
    is_stationary_enclosing_scroll_layer, moved_by, shift_rect_clamped, stationary_invariant,
    trim_dst_to_enclosing_stationary, visit_layer_scope_bounds,
};
use super::occlude::{ScrollOccluder, subtract_later_occluders};
use super::{MatchKind, Pair, ScrollScratch, Tag};

/// Maximum equal-key candidates probed per lookup in `match_middle_instances` so stacked
/// identical primitives never degrade matching beyond `O(N log N)`.
const MAX_MATCH_PROBE: usize = 64;

#[inline]
fn find_first_unclaimed(
    sorted: &[(u64, u32)],
    key: u64,
    claimed: &[bool],
    mut pred: impl FnMut(usize) -> bool,
) -> Option<usize> {
    let at = sorted.partition_point(|e| e.0 < key);
    for &(k, idx) in sorted[at..].iter().take(MAX_MATCH_PROBE) {
        if k != key {
            break;
        }
        let i = idx as usize;
        if !claimed[i] && pred(i) {
            return Some(i);
        }
    }
    None
}

/// Computes the longest strictly increasing subsequence of `pairs` by `old_idx`, pruning out-of-
/// order matches in `O(M)` when already monotonic or `O(M log M)` otherwise.
fn keep_monotonic_pairs(s: &mut ScrollScratch) {
    let m = s.pairs.len();
    if m <= 1 || s.pairs.windows(2).all(|w| w[0].old_idx < w[1].old_idx) {
        return;
    }
    s.lis_tails.clear();
    s.lis_prev.clear();
    s.lis_prev.resize(m, usize::MAX);
    for (idx, p) in s.pairs.iter().enumerate() {
        let key = p.old_idx;
        let pos = s.lis_tails.partition_point(|&ti| s.pairs[ti].old_idx < key);
        if pos > 0 {
            s.lis_prev[idx] = s.lis_tails[pos - 1];
        }
        if pos == s.lis_tails.len() {
            s.lis_tails.push(idx);
        } else {
            s.lis_tails[pos] = idx;
        }
    }
    s.lis_keep.clear();
    s.lis_keep.resize(m, false);
    let mut cur = *s.lis_tails.last().unwrap();
    while cur != usize::MAX {
        s.lis_keep[cur] = true;
        cur = s.lis_prev[cur];
    }
    let mut write = 0usize;
    for read in 0..m {
        if s.lis_keep[read] {
            s.pairs[write] = s.pairs[read];
            write += 1;
        }
    }
    s.pairs.truncate(write);
}

/// Bounded lookahead windows for the O(N) monotonic two-pointer matcher before falling back to
/// sorted indexing on non-monotonic gaps.
const RESYNC_INITIAL: usize = 512;
const RESYNC_MID: usize = 64;
const RESYNC_DIAG: usize = 64;
/// Cumulative lookahead probe cap across `match_middle_instances` (mirroring `hint::MAX_HINT_RESYNC_PROBES`)
/// so degenerate interleaved mismatches stop probing instead of scanning `192` pairs per mismatch.
const MAX_MATCH_RESYNC_PROBES: usize = 1024;

#[inline]
fn try_monotonic_pair(
    old_inst: &Instance,
    new_inst: &Instance,
    dx: i32,
    dy: i32,
    init_dst: [u32; 4],
    size: (u32, u32),
) -> Option<MatchKind> {
    if old_inst.kind() == Some(Kind::LayerEnd) || new_inst.kind() == Some(Kind::LayerEnd) {
        return None;
    }
    if moved_by(new_inst, old_inst, dx, dy) {
        let in_dst = bounds(new_inst, size).is_some_and(|b| intersect_rect(b, init_dst).is_some());
        return in_dst.then_some(MatchKind::Shifted);
    }
    if bytemuck::bytes_of(old_inst) == bytemuck::bytes_of(new_inst) {
        let in_dst = bounds(new_inst, size).is_some_and(|b| intersect_rect(b, init_dst).is_some());
        return (!in_dst).then_some(MatchKind::Stationary);
    }
    None
}

/// Sorted `by_key` / `by_exact` / `by_flat` matcher over a sub-range `(old_range, new_range)`.
/// Evaluates `in_dst` first so `by_exact` (or `by_key`) is skipped whenever the preferred match
/// already hits cleanly.
#[allow(clippy::too_many_arguments)]
fn match_gap_sorted(
    old: &[Instance],
    new: &[Instance],
    old_range: std::ops::Range<usize>,
    new_range: std::ops::Range<usize>,
    dx: i32,
    dy: i32,
    init_dst: [u32; 4],
    size: (u32, u32),
    s: &mut ScrollScratch,
) {
    if old_range.is_empty() || new_range.is_empty() {
        return;
    }
    s.by_key.clear();
    s.by_exact.clear();
    s.by_flat.clear();
    for (i, inst) in old.iter().enumerate().take(old_range.end).skip(old_range.start) {
        if inst.kind() == Some(Kind::LayerEnd) {
            continue;
        }
        s.by_key.push((hash_noclip(inst), i as u32));
        s.by_exact.push((hash(inst), i as u32));
        if can_match_resized(inst, size) {
            s.by_flat.push((hash_scroll_flat_style(inst), i as u32));
        }
    }
    if s.by_key.is_empty() {
        return;
    }
    if s.by_key.len() > 1 {
        rune_core::sort::sort_u64_u32_pairs(&mut s.by_key);
        rune_core::sort::sort_u64_u32_pairs(&mut s.by_exact);
    }
    if s.by_flat.len() > 1 {
        rune_core::sort::sort_u64_u32_pairs(&mut s.by_flat);
    }
    for (j, inst) in new.iter().enumerate().take(new_range.end).skip(new_range.start) {
        if inst.kind() == Some(Kind::LayerEnd) {
            continue;
        }
        let in_dst = bounds(inst, size).is_some_and(|b| intersect_rect(b, init_dst).is_some());
        let find_shift = || {
            let mut back = *inst;
            back.translate_geometry(-dx as f32, -dy as f32);
            find_first_unclaimed(&s.by_key, hash_noclip(&back), &s.old_claimed, |i| {
                moved_by(inst, &old[i], dx, dy)
            })
            .map(|si| (si, MatchKind::Shifted))
        };
        let find_stat = || {
            find_first_unclaimed(&s.by_exact, hash(inst), &s.old_claimed, |i| {
                bytemuck::bytes_of(&old[i]) == bytemuck::bytes_of(inst)
            })
            .map(|ei| (ei, MatchKind::Stationary))
        };
        let chosen = if in_dst {
            find_shift().or_else(find_stat)
        } else {
            find_stat().or_else(find_shift)
        }
        .or_else(|| {
            if s.by_flat.is_empty() || !can_match_resized(inst, size) {
                return None;
            }
            let fk = hash_scroll_flat_style(inst);
            let at = s.by_flat.partition_point(|e| e.0 < fk);
            let mut best: Option<(usize, u64)> = None;
            for &(k, idx) in s.by_flat[at..].iter().take(MAX_MATCH_PROBE) {
                if k != fk {
                    break;
                }
                let i = idx as usize;
                if s.old_claimed[i] || !same_scroll_opaque_rect_style(&old[i], inst) {
                    continue;
                }
                if let Some(inter) =
                    scroll_shared_shifted_opaque_interior(&old[i], inst, dx, dy, size)
                        .or_else(|| scroll_shared_opaque_interior(&old[i], inst, size))
                {
                    let a = area_u64(inter);
                    if a >= MIN_FLAT_PAIR_AREA && best.is_none_or(|b| a > b.1) {
                        best = Some((i, a));
                    }
                }
            }
            best.map(|(i, _)| (i, MatchKind::FlatResized))
        });
        if let Some((oi, kind)) = chosen {
            s.old_claimed[oi] = true;
            s.pairs.push(Pair { old_idx: oi as u32, new_idx: j as u32, kind });
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn match_middle_instances(
    old: &[Instance],
    new: &[Instance],
    prefix: usize,
    suffix: usize,
    dx: i32,
    dy: i32,
    init_dst: [u32; 4],
    size: (u32, u32),
    s: &mut ScrollScratch,
) {
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    s.pairs.clear();
    let (mut oi, mut nj) = (prefix, prefix);
    let mut claimed_ready = false;
    let ensure_claimed = |ready: &mut bool, claimed: &mut Vec<bool>| {
        if !*ready {
            claimed.clear();
            claimed.resize(old.len(), false);
            *ready = true;
        }
    };
    let mut full_fallback = false;
    let mut remaining_probes = MAX_MATCH_RESYNC_PROBES;
    while oi < old_end && nj < new_end {
        if old[oi].kind() == Some(Kind::LayerEnd) {
            oi += 1;
            continue;
        }
        if new[nj].kind() == Some(Kind::LayerEnd) {
            nj += 1;
            continue;
        }
        if let Some(kind) = try_monotonic_pair(&old[oi], &new[nj], dx, dy, init_dst, size) {
            s.pairs.push(Pair { old_idx: oi as u32, new_idx: nj as u32, kind });
            oi += 1;
            nj += 1;
            continue;
        }
        let win = if s.pairs.is_empty() { RESYNC_INITIAL } else { RESYNC_MID };
        let mut resync = None;
        for d in 1..=win {
            if remaining_probes == 0 {
                break;
            }
            if d <= RESYNC_DIAG && oi + d < old_end && nj + d < new_end {
                remaining_probes -= 1;
                if try_monotonic_pair(&old[oi + d], &new[nj + d], dx, dy, init_dst, size).is_some()
                {
                    resync = Some((oi + d, nj + d));
                    break;
                }
                if remaining_probes == 0 {
                    break;
                }
            }
            if oi + d < old_end {
                remaining_probes -= 1;
                if try_monotonic_pair(&old[oi + d], &new[nj], dx, dy, init_dst, size).is_some() {
                    resync = Some((oi + d, nj));
                    break;
                }
                if remaining_probes == 0 {
                    break;
                }
            }
            if nj + d < new_end {
                remaining_probes -= 1;
                if try_monotonic_pair(&old[oi], &new[nj + d], dx, dy, init_dst, size).is_some() {
                    resync = Some((oi, nj + d));
                    break;
                }
            }
        }
        if let Some((next_oi, next_nj)) = resync {
            if next_oi > oi && next_nj > nj {
                ensure_claimed(&mut claimed_ready, &mut s.old_claimed);
                match_gap_sorted(old, new, oi..next_oi, nj..next_nj, dx, dy, init_dst, size, s);
            }
            (oi, nj) = (next_oi, next_nj);
        } else {
            let min_mid = (old_end - prefix).min(new_end - prefix);
            if s.pairs.len().saturating_mul(2) < min_mid {
                full_fallback = true;
            } else if oi < old_end && nj < new_end {
                ensure_claimed(&mut claimed_ready, &mut s.old_claimed);
                match_gap_sorted(old, new, oi..old_end, nj..new_end, dx, dy, init_dst, size, s);
            }
            break;
        }
    }
    if full_fallback {
        s.old_claimed.clear();
        s.old_claimed.resize(old.len(), false);
        s.pairs.clear();
        match_gap_sorted(old, new, prefix..old_end, prefix..new_end, dx, dy, init_dst, size, s);
    }
    keep_monotonic_pairs(s);
    write_tags(old, new, prefix, suffix, s);
}

/// Test-only reference matcher forcing full sorted `by_key` / `by_exact` / `by_flat` indexing
/// across `[prefix..end)` so unit tests can assert bit-for-bit parity with the two-pointer path.
#[cfg(any(test, feature = "test-hooks"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn match_middle_instances_sorted(
    old: &[Instance],
    new: &[Instance],
    prefix: usize,
    suffix: usize,
    dx: i32,
    dy: i32,
    init_dst: [u32; 4],
    size: (u32, u32),
    s: &mut ScrollScratch,
) {
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    s.old_claimed.clear();
    s.old_claimed.resize(old.len(), false);
    s.pairs.clear();
    match_gap_sorted(old, new, prefix..old_end, prefix..new_end, dx, dy, init_dst, size, s);
    keep_monotonic_pairs(s);
    write_tags(old, new, prefix, suffix, s);
}

fn write_tags(old: &[Instance], new: &[Instance], prefix: usize, suffix: usize, s: &mut ScrollScratch) {
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    s.old_tags.clear();
    s.old_tags.resize(old.len(), Tag::Unmatched);
    s.new_tags.clear();
    s.new_tags.resize(new.len(), Tag::Unmatched);
    for (i, (ot, nt)) in s.old_tags[..prefix].iter_mut().zip(&mut s.new_tags[..prefix]).enumerate() {
        *ot = Tag::Stationary(i as u32);
        *nt = Tag::Stationary(i as u32);
    }
    for k in 0..suffix {
        let (oi, nj) = (old_end + k, new_end + k);
        s.old_tags[oi] = Tag::Stationary(nj as u32);
        s.new_tags[nj] = Tag::Stationary(oi as u32);
    }
    for &p in &s.pairs {
        let (oi, nj) = (p.old_idx as usize, p.new_idx as usize);
        match p.kind {
            MatchKind::Stationary => {
                s.old_tags[oi] = Tag::Stationary(p.new_idx);
                s.new_tags[nj] = Tag::Stationary(p.old_idx);
            }
            MatchKind::Shifted => {
                s.old_tags[oi] = Tag::Shifted(p.new_idx);
                s.new_tags[nj] = Tag::Shifted(p.old_idx);
            }
            MatchKind::FlatResized => {
                s.old_tags[oi] = Tag::FlatResized(p.new_idx);
                s.new_tags[nj] = Tag::FlatResized(p.old_idx);
            }
        }
    }
}

fn map_layer_ends(instances: &[Instance], open: &mut Vec<u32>, out: &mut Vec<u32>) {
    open.clear();
    out.clear();
    out.resize(instances.len(), u32::MAX);
    for (i, inst) in instances.iter().enumerate() {
        match inst.kind() {
            Some(Kind::Layer) => open.push(i as u32),
            Some(Kind::LayerEnd) => {
                if let Some(begin) = open.pop() {
                    out[begin as usize] = i as u32;
                    out[i] = begin;
                }
            }
            _ => {}
        }
    }
}

/// Precomputes matching `Kind::Layer` <-> `Kind::LayerEnd` index tables for `old` and `new`.
#[doc(hidden)] pub fn map_all_layer_ends(old: &[Instance], new: &[Instance], s: &mut ScrollScratch) {
    map_layer_ends(old, &mut s.layer_open, &mut s.old_layer_end);
    map_layer_ends(new, &mut s.layer_open, &mut s.new_layer_end);
}

/// Verifies balanced matched `Kind::Layer` scopes and identical enclosing layer stacks on every
/// matched pair. Caller must have populated `s.old_layer_end` / `s.new_layer_end` via
/// [`map_all_layer_ends`]. Returns `false` if any matched layer scope changed nesting order.
#[doc(hidden)] pub fn verify_layer_matches(
    old: &[Instance],
    new: &[Instance],
    dst_rect: [u32; 4],
    src_rect: [u32; 4],
    size: (u32, u32),
    layer_budget: &mut usize,
    s: &mut ScrollScratch,
) -> bool {
    const OLD_UNMATCHED_LAYER: u32 = u32::MAX;
    const NEW_UNMATCHED_LAYER: u32 = u32::MAX - 1;

    for (i, inst) in old.iter().enumerate() {
        if inst.kind() != Some(Kind::Layer) {
            continue;
        }
        let o_end = s.old_layer_end[i] as usize;
        match s.old_tags[i] {
            Tag::Stationary(nj_u) => {
                let nj = nj_u as usize;
                let n_end = s.new_layer_end[nj] as usize;
                let keep_enclosing = o_end < old.len()
                    && n_end < new.len()
                    && is_stationary_enclosing_scroll_layer(inst)
                    && is_stationary_enclosing_scroll_layer(&new[nj]);
                let mut hits_blit = false;
                if !keep_enclosing
                    && o_end < old.len()
                    && !visit_layer_scope_bounds(old, i, o_end, size, &mut s.clip_stack, layer_budget, |r| {
                        if intersect_rect(r, dst_rect).is_some()
                            || intersect_rect(r, src_rect).is_some()
                        {
                            hits_blit = true;
                        }
                    })
                {
                    return false;
                }
                if (!keep_enclosing && hits_blit) || o_end >= old.len() || n_end >= new.len() {
                    s.old_tags[i] = Tag::Unmatched;
                    s.new_tags[nj] = Tag::Unmatched;
                    if o_end < old.len() {
                        s.old_tags[o_end] = Tag::Unmatched;
                    }
                    if n_end < new.len() {
                        s.new_tags[n_end] = Tag::Unmatched;
                    }
                } else {
                    s.old_tags[o_end] = Tag::Stationary(n_end as u32);
                    s.new_tags[n_end] = Tag::Stationary(o_end as u32);
                }
            }
            Tag::Shifted(nj_u) => {
                let nj = nj_u as usize;
                let n_end = s.new_layer_end[nj] as usize;
                if o_end >= old.len() || n_end >= new.len() {
                    s.old_tags[i] = Tag::Unmatched;
                    s.new_tags[nj] = Tag::Unmatched;
                } else {
                    s.old_tags[o_end] = Tag::Shifted(n_end as u32);
                    s.new_tags[n_end] = Tag::Shifted(o_end as u32);
                }
            }
            Tag::Unmatched | Tag::FlatResized(_) => {
                s.old_tags[i] = Tag::Unmatched;
            }
        }
    }

    s.old_lstack.clear();
    s.new_lstack.clear();
    let mut j = 0usize;
    for (i, inst) in old.iter().enumerate() {
        let partner = match s.old_tags[i] {
            Tag::Unmatched => {
                match inst.kind() {
                    Some(Kind::Layer) => s.old_lstack.push(OLD_UNMATCHED_LAYER),
                    Some(Kind::LayerEnd) => { s.old_lstack.pop(); }
                    _ => {}
                }
                continue;
            }
            Tag::Stationary(p) | Tag::Shifted(p) | Tag::FlatResized(p) => p as usize,
        };
        while j < partner {
            match new[j].kind() {
                Some(Kind::Layer) => s.new_lstack.push(NEW_UNMATCHED_LAYER),
                Some(Kind::LayerEnd) => { s.new_lstack.pop(); }
                _ => {}
            }
            j += 1;
        }
        if j != partner || s.old_lstack != s.new_lstack {
            if matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd)) {
                return false;
            }
            s.old_tags[i] = Tag::Unmatched;
            if partner < new.len() {
                s.new_tags[partner] = Tag::Unmatched;
            }
            continue;
        }
        match inst.kind() {
            Some(Kind::Layer) => {
                s.old_lstack.push(i as u32);
                s.new_lstack.push(i as u32);
            }
            Some(Kind::LayerEnd) => {
                s.old_lstack.pop();
                s.new_lstack.pop();
            }
            _ => {}
        }
        j += 1;
    }
    true
}

/// Verifies every `BackdropBlur` and non-scroll-safe `Kind::Layer` across both `old` and `new`
/// stayed strictly stationary in ascending painter order, under stationary enclosing layers, with
/// byte-identical contents inside every non-scroll-safe `Kind::Layer` scope (matching `rune-render`'s
/// `BlurHazard` and `LayerPartialMode::DisjointOnly` requirements).
#[doc(hidden)] pub fn verify_stationary_hazards(
    old: &[Instance],
    new: &[Instance],
    s: &mut ScrollScratch,
) -> bool {
    s.old_lstack.clear();
    let mut non_safe_depth: Option<usize> = None;
    for (i, inst) in old.iter().enumerate() {
        match inst.kind() {
            Some(Kind::Layer) => {
                if non_safe_depth.is_some() || !is_scroll_safe_layer(inst) {
                    let Tag::Stationary(nj_u) = s.old_tags[i] else {
                        return false;
                    };
                    if s.old_lstack
                        .iter()
                        .any(|&anc| !matches!(s.old_tags[anc as usize], Tag::Stationary(_)))
                    {
                        return false;
                    }
                    if non_safe_depth.is_none() {
                        let o_end = s.old_layer_end[i] as usize;
                        let nj = nj_u as usize;
                        let n_end = s.new_layer_end[nj] as usize;
                        if o_end >= old.len() || n_end >= new.len() || (o_end - i) != (n_end - nj) {
                            return false;
                        }
                        for rel in 0..=(o_end - i) {
                            if bytemuck::bytes_of(&old[i + rel]) != bytemuck::bytes_of(&new[nj + rel])
                                || s.old_tags[i + rel] != Tag::Stationary((nj + rel) as u32)
                            {
                                return false;
                            }
                        }
                        non_safe_depth = Some(s.old_lstack.len());
                    }
                }
                s.old_lstack.push(i as u32);
            }
            Some(Kind::LayerEnd) => {
                if s.old_lstack.pop().is_none() {
                    return false;
                }
                if non_safe_depth == Some(s.old_lstack.len()) {
                    non_safe_depth = None;
                }
            }
            Some(Kind::BackdropBlur) => {
                if !matches!(s.old_tags[i], Tag::Stationary(_))
                    || s.old_lstack
                        .iter()
                        .any(|&anc| !matches!(s.old_tags[anc as usize], Tag::Stationary(_)))
                {
                    return false;
                }
            }
            _ => {}
        }
    }
    if !s.old_lstack.is_empty() || non_safe_depth.is_some() {
        return false;
    }
    for (j, inst) in new.iter().enumerate() {
        let is_hazard = inst.kind() == Some(Kind::BackdropBlur)
            || (inst.kind() == Some(Kind::Layer) && !is_scroll_safe_layer(inst));
        if is_hazard && !matches!(s.new_tags[j], Tag::Stationary(_)) {
            return false;
        }
    }
    true
}

/// Union of conservative expanded bounds for a non-scroll-safe `Kind::Layer` scope `begin..=end`.
fn hazard_layer_scope_union(
    instances: &[Instance],
    begin: usize,
    end: usize,
    size: (u32, u32),
) -> Option<Option<[u32; 4]>> {
    let mut acc: Option<[u32; 4]> = None;
    let mut total_pad = 0.0f32;
    let mut pad_stack = [0.0f32; 16];
    let mut depth = 0usize;
    for inst in &instances[begin..=end] {
        match inst.kind() {
            Some(Kind::Layer) => {
                let pad = edge_disjoint_layer_pad(inst)?;
                if depth >= pad_stack.len() {
                    return None;
                }
                pad_stack[depth] = pad;
                depth += 1;
                total_pad += pad;
                if let Some(b) = hazard_expanded_bounds(inst, total_pad, size)? {
                    acc = Some(acc.map_or(b, |a| join(a, b)));
                }
            }
            Some(Kind::LayerEnd) => {
                depth = depth.checked_sub(1)?;
                total_pad = (total_pad - pad_stack[depth]).max(0.0);
            }
            _ => {
                if let Some(b) = bounds(inst, size) {
                    let exp = expand_rect_clamped(b, total_pad, size);
                    acc = Some(acc.map_or(exp, |a| join(a, exp)));
                }
            }
        }
    }
    (depth == 0).then_some(acc)
}

#[allow(clippy::too_many_arguments)]
fn try_trim_obstacle(
    dst_rect: [u32; 4],
    src_rect: [u32; 4],
    b: [u32; 4],
    is_hazard: bool,
    dx: i32,
    dy: i32,
    size: (u32, u32),
) -> Option<[u32; 4]> {
    if intersect_rect(b, dst_rect).is_none() && intersect_rect(b, src_rect).is_none() {
        return Some(dst_rect);
    }
    let mut obst = b;
    if let Some(bs) = shift_rect_clamped(b, dx, dy, size) {
        obst = join(obst, bs);
    }
    let dw = dst_rect[2] - dst_rect[0];
    let dh = dst_rect[3] - dst_rect[1];
    if dw == 0 || dh == 0 {
        return None;
    }
    let Some(hit) = intersect_rect(obst, dst_rect) else {
        return Some(dst_rect);
    };
    let dst_area = area_u64(dst_rect);
    let mut best_trim: Option<([u32; 4], u64)> = None;
    let mut consider = |next: [u32; 4]| {
        if next[2] <= next[0] || next[3] <= next[1] {
            return;
        }
        let loss = dst_area.saturating_sub(area_u64(next));
        if is_hazard && loss.saturating_mul(2) >= dst_area {
            return;
        }
        if best_trim.is_none_or(|best| loss < best.1) {
            best_trim = Some((next, loss));
        }
    };
    if is_hazard {
        if hit[3] < dst_rect[3] {
            consider([dst_rect[0], hit[3], dst_rect[2], dst_rect[3]]);
        }
        if hit[1] > dst_rect[1] {
            consider([dst_rect[0], dst_rect[1], dst_rect[2], hit[1]]);
        }
        if hit[2] < dst_rect[2] {
            consider([hit[2], dst_rect[1], dst_rect[2], dst_rect[3]]);
        }
        if hit[0] > dst_rect[0] {
            consider([dst_rect[0], dst_rect[1], hit[0], dst_rect[3]]);
        }
    } else {
        let hw = hit[2] - hit[0];
        let hh = hit[3] - hit[1];
        if hw.saturating_mul(5) >= dw.saturating_mul(2) {
            if hit[1] == dst_rect[1] && hit[3] < dst_rect[3] {
                consider([dst_rect[0], hit[3], dst_rect[2], dst_rect[3]]);
            }
            if hit[3] == dst_rect[3] && hit[1] > dst_rect[1] {
                consider([dst_rect[0], dst_rect[1], dst_rect[2], hit[1]]);
            }
        }
        if hh.saturating_mul(5) >= dh.saturating_mul(2) {
            if hit[0] == dst_rect[0] && hit[2] < dst_rect[2] {
                consider([hit[2], dst_rect[1], dst_rect[2], dst_rect[3]]);
            }
            if hit[2] == dst_rect[2] && hit[0] > dst_rect[0] {
                consider([dst_rect[0], dst_rect[1], hit[0], dst_rect[3]]);
            }
        }
    }
    Some(best_trim.map_or(dst_rect, |(next, _)| next))
}

/// Trims border-hugging stationary obstacles (such as sticky headers, floating composers, edge
/// rails, or stationary border-hugging `BackdropBlur` / disjoint layer scopes) off `dst_rect` so
/// they remain untouched in the stationary exterior.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn carve_stationary_borders(
    old: &[Instance],
    old_tags: &[Tag],
    old_layer_end: &[u32],
    occluders: &[ScrollOccluder],
    mut dst_rect: [u32; 4],
    dx: i32,
    dy: i32,
    size: (u32, u32),
    has_hazards: bool,
) -> Option<[u32; 4]> {
    let mut src_rect = shift_rect_clamped(dst_rect, -dx, -dy, size)?;
    let mut i = 0usize;
    while i < old.len() {
        let inst = &old[i];
        if !matches!(old_tags[i], Tag::Stationary(_)) {
            i += 1;
            continue;
        }
        match inst.kind() {
            Some(Kind::BackdropBlur) => {
                if let Some(b) = backdrop_blur_expanded_bounds(inst, size)? {
                    let next = try_trim_obstacle(dst_rect, src_rect, b, true, dx, dy, size)?;
                    if next != dst_rect {
                        dst_rect = next;
                        src_rect = shift_rect_clamped(dst_rect, -dx, -dy, size)?;
                    }
                }
                i += 1;
            }
            Some(Kind::Layer) => {
                if has_hazards
                    && !is_scroll_safe_layer(inst)
                    && let Some(&end_u) = old_layer_end.get(i)
                    && (end_u as usize) < old.len()
                {
                    let end = end_u as usize;
                    if let Some(b) = hazard_layer_scope_union(old, i, end, size)? {
                        let next = try_trim_obstacle(dst_rect, src_rect, b, true, dx, dy, size)?;
                        if next != dst_rect {
                            dst_rect = next;
                            src_rect = shift_rect_clamped(dst_rect, -dx, -dy, size)?;
                        }
                    }
                    i = end + 1;
                } else {
                    i += 1;
                }
            }
            Some(Kind::LayerEnd) => {
                i += 1;
            }
            _ => {
                let both = join(dst_rect, src_rect);
                if let Some(b) = bounds(inst, size)
                    && (intersect_rect(b, dst_rect).is_some()
                        || intersect_rect(b, src_rect).is_some())
                    && !stationary_invariant(inst, both, dx, dy)
                {
                    let mut untrimmed = false;
                    if occluders.is_empty() {
                        let next = try_trim_obstacle(dst_rect, src_rect, b, false, dx, dy, size)?;
                        if next != dst_rect {
                            dst_rect = next;
                            src_rect = shift_rect_clamped(dst_rect, -dx, -dy, size)?;
                        } else {
                            untrimmed = true;
                        }
                    } else if let Some(b_near) = intersect_rect(b, both) {
                        let rem = subtract_later_occluders(b_near, i, occluders);
                        for &piece in rem.as_slice() {
                            let next =
                                try_trim_obstacle(dst_rect, src_rect, piece, false, dx, dy, size)?;
                            if next != dst_rect {
                                dst_rect = next;
                                src_rect = shift_rect_clamped(dst_rect, -dx, -dy, size)?;
                            } else {
                                untrimmed |= intersect_rect(piece, dst_rect).is_some()
                                    || intersect_rect(piece, src_rect).is_some();
                            }
                        }
                    }
                    if untrimmed
                        && let Some(next) =
                            trim_dst_to_enclosing_stationary(inst, b, dst_rect, dx, dy, size)
                    {
                        dst_rect = next;
                        src_rect = shift_rect_clamped(dst_rect, -dx, -dy, size)?;
                    }
                }
                i += 1;
            }
        }
    }
    clamp_blit_dst(dst_rect, dx, dy, size)
}
