use crate::render::{Instance, Kind};

use super::super::occlude;
use super::{
    Area, Counts, MOST, Scratch, area_u64, bounds, checked_bounds, clip_bounds, intersect_rect,
    join, primitive_clusters,
};

#[derive(Clone, Copy)]
struct UnionCtx { size: (u32, u32), prefix_clip: Option<[u32; 4]>, max_area: f32, check_max: bool }

enum MiddleStep { Done(usize), Most, Unsafe }

/// Pointwise `Kind::Layer` check (no blur, rotation, or custom element shader; `params[3]` is
/// `0.0` plain or `1.0` `El::cache`).
pub(in crate::window::surface::damage) fn layer_is_in_place(inst: &Instance) -> bool {
    inst.params[2].is_finite() && inst.params[2] <= 0.0 && inst.border[1] == 0.0 && (inst.params[3] == 0.0 || inst.params[3] == 1.0)
}

/// Validates open `Kind::Layer` scopes in `prefix` and returns their intersected clip, or `None`
/// if an unclosed prefix layer is non-pointwise, has a `NaN` clip, or pops past depth zero.
fn prefix_layer_clip(prefix: &[Instance], size: (u32, u32), clip_stack: &mut Vec<[u32; 4]>) -> Option<Option<[u32; 4]>> {
    clip_stack.clear();
    let mut unsafe_depth: Option<usize> = None;
    for inst in prefix {
        match inst.kind() {
            Some(Kind::Layer) => {
                if unsafe_depth.is_none() && (!layer_is_in_place(inst) || inst.clip.iter().any(|v| v.is_nan())) {
                    unsafe_depth = Some(clip_stack.len());
                }
                let clip = clip_bounds(inst.clip, size);
                clip_stack.push(clip_stack.last().map_or(clip, |&p| intersect_rect(p, clip).unwrap_or([0; 4])));
            }
            Some(Kind::LayerEnd) => {
                clip_stack.pop()?;
                if unsafe_depth == Some(clip_stack.len()) { unsafe_depth = None; }
            }
            _ => {}
        }
    }
    unsafe_depth.is_none().then(|| clip_stack.last().copied())
}

/// Walks `full[start..slice_end]` and any suffix tail needed to close layers opened in that slice.
fn accumulate_slice_union(
    full: &[Instance], start: usize, slice_end: usize, ctx: UnionCtx,
    clip_stack: &mut Vec<[u32; 4]>, acc: &mut Option<[u32; 4]>,
) -> MiddleStep {
    clip_stack.clear();
    let mut k = start;
    while k < slice_end || !clip_stack.is_empty() {
        let Some(inst) = full.get(k) else { return MiddleStep::Unsafe; };
        let active_clip = clip_stack.last().copied().or(ctx.prefix_clip);
        let clip_for_inst = match inst.kind() {
            Some(Kind::Layer) => {
                if !layer_is_in_place(inst) || inst.clip.iter().any(|v| v.is_nan()) { return MiddleStep::Unsafe; }
                let layer_clip = clip_bounds(inst.clip, ctx.size);
                let next = active_clip.map_or(layer_clip, |p| intersect_rect(p, layer_clip).unwrap_or([0; 4]));
                clip_stack.push(next);
                Some(next)
            }
            Some(Kind::LayerEnd) => {
                if clip_stack.pop().is_none() { return MiddleStep::Unsafe; }
                k += 1;
                continue;
            }
            Some(Kind::Effect | Kind::BackdropBlur) | None => return MiddleStep::Unsafe,
            Some(_) => active_clip,
        };
        let Some(maybe_r) = checked_bounds(inst, ctx.size) else { return MiddleStep::Unsafe; };
        if let Some(r) = maybe_r.and_then(|r| clip_for_inst.map_or(Some(r), |c| intersect_rect(r, c))) {
            let u = acc.map_or(r, |a| join(a, r));
            if ctx.check_max && area_u64(u) as f32 > ctx.max_area { return MiddleStep::Most; }
            *acc = Some(u);
        }
        k += 1;
    }
    MiddleStep::Done(k - slice_end)
}

/// Bounds a reordered or `> MANY` middle slice (plus any matching suffix layer tail) as one union
/// rect, narrowing around static opaque suffix occluders when `allow_suffix_occlude` is true, and
/// returning `Area::All` if unsafe or `fallback` if the remaining area exceeds `MOST` of `size`.
#[allow(clippy::too_many_arguments)]
pub(super) fn middle_union_with_occlude(
    old_full: &[Instance], new_full: &[Instance], start: usize, end: usize,
    size: (u32, u32), s: &mut Scratch, fallback: Area, allow_suffix_occlude: bool,
) -> Area {
    let Some(prefix_clip) = prefix_layer_clip(&old_full[..start], size, &mut s.clip_stack) else { return Area::All; };
    let prefix_depth = s.clip_stack.len();
    if allow_suffix_occlude && end > 0 {
        occlude::collect_suffix_occluders(old_full, new_full, start, end, size, &mut s.suffix_occluders);
    } else {
        s.suffix_occluders.clear();
    }
    let ctx = UnionCtx {
        size,
        prefix_clip,
        max_area: MOST * (u64::from(size.0) * u64::from(size.1)) as f32,
        check_max: s.suffix_occluders.is_empty(),
    };
    if fallback == Area::Many {
        let (old_end, new_end) = (old_full.len() - end, new_full.len() - end);
        let (old_mid, new_mid, suffix) = (&old_full[start..old_end], &new_full[start..new_end], &old_full[old_end..]);
        let cluster_ctx = primitive_clusters::ClusterCtx { size, prefix_clip, prefix_depth, max_area: ctx.max_area };
        match primitive_clusters::try_cluster_middle(old_mid, new_mid, suffix, cluster_ctx, &s.suffix_occluders, &mut s.sub_scratch) {
            primitive_clusters::ClusterOutcome::Clustered(rects) => return Area::Rects(rects),
            primitive_clusters::ClusterOutcome::Many => return fallback,
            primitive_clusters::ClusterOutcome::Unsafe => return Area::All,
            primitive_clusters::ClusterOutcome::Fallback => {}
        }
    }
    let mut acc = None;
    let old_tail = match accumulate_slice_union(old_full, start, old_full.len() - end, ctx, &mut s.clip_stack, &mut acc) {
        MiddleStep::Done(t) => t, MiddleStep::Most => return fallback, MiddleStep::Unsafe => return Area::All,
    };
    let new_tail = match accumulate_slice_union(new_full, start, new_full.len() - end, ctx, &mut s.clip_stack, &mut acc) {
        MiddleStep::Done(t) => t, MiddleStep::Most => return fallback, MiddleStep::Unsafe => return Area::All,
    };
    if old_tail != new_tail { return Area::All; }
    let Some(u) = acc else { return Area::Rects(Vec::new()); };
    if !s.suffix_occluders.is_empty() {
        let rects = occlude::subtract_occluders(vec![u], &s.suffix_occluders, &mut s.sub_scratch);
        let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
        if total as f32 > ctx.max_area { return fallback; }
        return Area::Rects(rects);
    }
    Area::Rects(vec![u])
}

/// Bounds a reordered or `> MANY` middle slice (plus any matching suffix layer tail) as one union
/// rect, returning `Area::All` if unsafe or `fallback` if the union exceeds `MOST` of `size`.
#[cfg(test)]
pub(in crate::window::surface::damage) fn middle_union(
    old_full: &[Instance], new_full: &[Instance], start: usize, end: usize,
    size: (u32, u32), clip_stack: &mut Vec<[u32; 4]>, fallback: Area,
) -> Area {
    let mut s = Scratch { clip_stack: std::mem::take(clip_stack), ..Scratch::default() };
    let area = middle_union_with_occlude(old_full, new_full, start, end, size, &mut s, fallback, true);
    *clip_stack = s.clip_stack;
    area
}

pub(super) fn step_layer_stack(inst: &Instance, h: u64, base_depth: &mut i32, stack: &mut Vec<u64>) {
    match inst.kind() {
        Some(Kind::Layer) => stack.push(h),
        Some(Kind::LayerEnd) => *base_depth -= i32::from(stack.pop().is_none()),
        _ => {}
    }
}

/// Adds the clipped bounds of every instance inside each changed `Kind::Layer` scope in
/// `full[start..start + hashes.len()]`. Returns `false` if a changed layer is unclosed.
pub(super) fn expand_changed_layers(
    full: &[Instance],
    start: usize,
    hashes: &[u64],
    counts: &Counts,
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
    each: &mut Vec<[u32; 4]>,
) -> bool {
    let mut i = 0;
    while i < hashes.len() {
        let idx = start + i;
        if full[idx].kind() == Some(Kind::Layer) && counts[&hashes[i]].0 != 0 {
            let Some(end_idx) = push_layer_scope_bounds(full, idx, size, clip_stack, each) else {
                return false;
            };
            // Everything inside `idx..=end_idx` (including any nested changed layers) is
            // already covered; jump past it so each instance is scanned at most once.
            i = (end_idx + 1).saturating_sub(start);
        } else {
            i += 1;
        }
    }
    true
}

/// Walks from `Kind::Layer` at `full[begin]` to its matching `Kind::LayerEnd`, pushing the
/// bounds of every instance in the scope intersected with the active layer clip stack.
/// Returns the index of the matching `Kind::LayerEnd`, or `None` if unclosed.
fn push_layer_scope_bounds(
    full: &[Instance],
    begin: usize,
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
    each: &mut Vec<[u32; 4]>,
) -> Option<usize> {
    clip_stack.clear();
    let outer_clip = clip_bounds(full[begin].clip, size);
    clip_stack.push(outer_clip);
    if let Some(r) = bounds(&full[begin], size).and_then(|r| intersect_rect(r, outer_clip)) {
        each.push(r);
    }
    for (k, inst) in full.iter().enumerate().skip(begin + 1) {
        match inst.kind() {
            Some(Kind::Layer) => {
                let parent_clip = *clip_stack.last().unwrap();
                let next_clip = intersect_rect(parent_clip, clip_bounds(inst.clip, size)).unwrap_or([0; 4]);
                clip_stack.push(next_clip);
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, next_clip)) {
                    each.push(r);
                }
            }
            Some(Kind::LayerEnd) => {
                clip_stack.pop();
                if clip_stack.is_empty() {
                    return Some(k);
                }
            }
            _ => {
                let active_clip = *clip_stack.last().unwrap();
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, active_clip)) {
                    each.push(r);
                }
            }
        }
    }
    None
}
