//! Strictly ordered instance matching, LIS monotonic pruning, layer-scope verification, and
//! stationary border carving for [`super::plan_scroll`].

#![forbid(unsafe_code)]

use crate::render::{Instance, Kind};

use super::super::diff::flat_rect::{
    is_flat_opaque_rect, same_flat_rect_style, shared_opaque_interior,
    shared_shifted_opaque_interior,
};
use super::super::diff::{area_u64, bounds, hash, intersect_rect, join};
use super::geom::{
    clamp_blit_dst, hash_flat_style, hash_noclip, moved_by, shift_rect_clamped,
    stationary_invariant, visit_layer_scope_bounds,
};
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

#[allow(clippy::too_many_arguments)]
pub(super) fn match_middle_instances(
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
    s.by_key.clear();
    s.by_exact.clear();
    s.by_flat.clear();
    for (i, inst) in old.iter().enumerate().take(old_end).skip(prefix) {
        if inst.kind() == Some(Kind::LayerEnd) {
            continue;
        }
        s.by_key.push((hash_noclip(inst), i as u32));
        s.by_exact.push((hash(inst), i as u32));
        if is_flat_opaque_rect(inst) {
            s.by_flat.push((hash_flat_style(inst), i as u32));
        }
    }
    s.by_key.sort_unstable();
    s.by_exact.sort_unstable();
    s.by_flat.sort_unstable();

    s.old_claimed.clear();
    s.old_claimed.resize(old.len(), false);
    s.pairs.clear();
    for (j, inst) in new.iter().enumerate().take(new_end).skip(prefix) {
        if inst.kind() == Some(Kind::LayerEnd) {
            continue;
        }
        let mut back = *inst;
        back.translate_geometry(-dx as f32, -dy as f32);
        let shift_i = find_first_unclaimed(&s.by_key, hash_noclip(&back), &s.old_claimed, |i| {
            moved_by(inst, &old[i], dx, dy)
        });
        let stat_i = find_first_unclaimed(&s.by_exact, hash(inst), &s.old_claimed, |i| {
            bytemuck::bytes_of(&old[i]) == bytemuck::bytes_of(inst)
        });
        let chosen = match (shift_i, stat_i) {
            (Some(si), Some(ei)) => {
                let in_dst = bounds(inst, size).is_some_and(|b| intersect_rect(b, init_dst).is_some());
                if in_dst { Some((si, MatchKind::Shifted)) } else { Some((ei, MatchKind::Stationary)) }
            }
            (Some(si), None) => Some((si, MatchKind::Shifted)),
            (None, Some(ei)) => Some((ei, MatchKind::Stationary)),
            (None, None) if is_flat_opaque_rect(inst) => {
                let fk = hash_flat_style(inst);
                let at = s.by_flat.partition_point(|e| e.0 < fk);
                let mut best: Option<(usize, u64)> = None;
                for &(k, idx) in s.by_flat[at..].iter().take(MAX_MATCH_PROBE) {
                    if k != fk {
                        break;
                    }
                    let i = idx as usize;
                    if s.old_claimed[i] || !same_flat_rect_style(&old[i], inst) {
                        continue;
                    }
                    if let Some(inter) = shared_shifted_opaque_interior(&old[i], inst, dx, dy, size)
                        .or_else(|| shared_opaque_interior(&old[i], inst, size))
                    {
                        let a = area_u64(inter);
                        if a >= 1024 && best.is_none_or(|b| a > b.1) {
                            best = Some((i, a));
                        }
                    }
                }
                best.map(|(i, _)| (i, MatchKind::FlatResized))
            }
            (None, None) => None,
        };
        if let Some((oi, kind)) = chosen {
            s.old_claimed[oi] = true;
            s.pairs.push(Pair { old_idx: oi as u32, new_idx: j as u32, kind });
        }
    }
    keep_monotonic_pairs(s);

    s.old_tags.clear();
    s.old_tags.resize(old.len(), Tag::Unmatched);
    s.new_tags.clear();
    s.new_tags.resize(new.len(), Tag::Unmatched);
    for (i, (ot, nt)) in s.old_tags[..prefix]
        .iter_mut()
        .zip(&mut s.new_tags[..prefix])
        .enumerate()
    {
        *ot = Tag::Stationary(i as u32);
        *nt = Tag::Stationary(i as u32);
    }
    for k in 0..suffix {
        let oi = old_end + k;
        let nj = new_end + k;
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

/// Verifies balanced matched `Kind::Layer` scopes and identical enclosing layer stacks on every
/// matched pair. Returns `false` if any matched layer scope changed nesting order (fail closed).
pub(super) fn verify_layer_matches(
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

    map_layer_ends(old, &mut s.layer_open, &mut s.old_layer_end);
    map_layer_ends(new, &mut s.layer_open, &mut s.new_layer_end);

    for (i, inst) in old.iter().enumerate() {
        if inst.kind() != Some(Kind::Layer) {
            continue;
        }
        let o_end = s.old_layer_end[i] as usize;
        match s.old_tags[i] {
            Tag::Stationary(nj_u) => {
                let nj = nj_u as usize;
                let n_end = s.new_layer_end[nj] as usize;
                let mut hits_blit = false;
                if o_end < old.len()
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
                if hits_blit || o_end >= old.len() || n_end >= new.len() {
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

/// Trims border-hugging stationary obstacles (such as sticky headers, floating composers, or edge
/// rails) off `dst_rect` so they remain untouched in the stationary exterior.
pub(super) fn carve_stationary_borders(
    old: &[Instance],
    old_tags: &[Tag],
    mut dst_rect: [u32; 4],
    dx: i32,
    dy: i32,
    size: (u32, u32),
) -> Option<[u32; 4]> {
    let mut src_rect = shift_rect_clamped(dst_rect, -dx, -dy, size)?;
    for (i, inst) in old.iter().enumerate() {
        if !matches!(old_tags[i], Tag::Stationary(_))
            || matches!(inst.kind(), Some(Kind::Layer | Kind::LayerEnd))
        {
            continue;
        }
        let Some(b) = bounds(inst, size) else { continue };
        if intersect_rect(b, dst_rect).is_none() && intersect_rect(b, src_rect).is_none() {
            continue;
        }
        if stationary_invariant(inst, join(dst_rect, src_rect), dx, dy) {
            continue;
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
        let Some(hit) = intersect_rect(obst, dst_rect) else { continue };
        let hw = hit[2] - hit[0];
        let hh = hit[3] - hit[1];
        let mut best_trim: Option<([u32; 4], u64)> = None;
        let mut consider = |next: [u32; 4]| {
            if next[2] <= next[0] || next[3] <= next[1] {
                return;
            }
            let loss = area_u64(dst_rect).saturating_sub(area_u64(next));
            if best_trim.is_none_or(|b| loss < b.1) {
                best_trim = Some((next, loss));
            }
        };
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
        if let Some((next, _)) = best_trim {
            dst_rect = next;
            src_rect = shift_rect_clamped(dst_rect, -dx, -dy, size)?;
        }
    }
    clamp_blit_dst(dst_rect, dx, dy, size)
}
