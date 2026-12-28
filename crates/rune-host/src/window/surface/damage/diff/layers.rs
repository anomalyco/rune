use crate::render::{
    Instance, Kind, LAYER_DROP_SHADOW_PARAM, LAYER_FADE_STOPS_PARAM, LAYER_MASK_PARAM,
    LAYER_RENDER_EFFECT_PARAM,
    LAYER_MOTION_BLUR_PARAM, layer_blur,
};

use super::super::occlude;
use super::{
    Area, Counts, Scratch, area_u64, bounds, bounds_from_quad, clip_bounds, intersect_rect, join,
    max_area_px, primitive_clusters,
};

#[derive(Clone, Copy)]
struct UnionCtx { #[doc(hidden)] pub size: (u32, u32), prefix_clip: Option<[u32; 4]>, max_area: u64, check_max: bool }

enum MiddleStep { Done(usize), Most, Unsafe }

/// Pointwise `Kind::Layer` check (no blur, rotation, affine/perspective transform, or
/// non-pointwise shader/effect; `params[3]` is `0.0` plain, `1.0` `El::cache`,
/// `LAYER_MASK_PARAM` (`4.0`), or `LAYER_FADE_STOPS_PARAM` (`9.0`), matching `rune-render`'s
/// `LayerPartialMode::Pointwise`).
#[doc(hidden)] pub fn layer_is_in_place(inst: &Instance) -> bool {
    inst.params[2].is_finite()
        && inst.params[2] <= 0.0
        && inst.border[1] == 0.0
        && !inst.is_affine_layer()
        && !inst.is_perspective_layer()
        && (inst.params[3] == 0.0
            || inst.params[3] == 1.0
            || inst.params[3] == LAYER_MASK_PARAM
            || inst.params[3] == LAYER_FADE_STOPS_PARAM)
}

/// Validates open `Kind::Layer` scopes in `prefix` and returns their intersected clip, or `None`
/// if an unclosed prefix layer is non-pointwise, has non-finite geometry/clip, or pops past zero.
fn prefix_layer_clip(prefix: &[Instance], size: (u32, u32), clip_stack: &mut Vec<[u32; 4]>) -> Option<Option<[u32; 4]>> {
    clip_stack.clear();
    let mut unsafe_depth: Option<usize> = None;
    for inst in prefix {
        match inst.kind() {
            Some(Kind::Layer) => {
                let finite_quad = inst.damage_quad_bounds().is_some_and(|(x0, y0, x1, y1)| [x0, y0, x1, y1].iter().all(|v| v.is_finite()));
                if unsafe_depth.is_none() && (!layer_is_in_place(inst) || !inst.rect.iter().all(|v| v.is_finite()) || !inst.clip.iter().all(|v| v.is_finite()) || !finite_quad) {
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

#[inline]
fn step_union_inst(
    inst: &Instance,
    ctx: UnionCtx,
    clip_stack: &mut Vec<[u32; 4]>,
    acc: &mut Option<[u32; 4]>,
    accumulate: bool,
) -> Option<MiddleStep> {
    let Some(kind) = inst.kind() else {
        return Some(MiddleStep::Unsafe);
    };
    let active_clip = clip_stack.last().copied().or(ctx.prefix_clip);
    let clip_for_inst = match kind {
        Kind::Layer => {
            if !layer_is_in_place(inst)
                || !inst.rect.iter().all(|v| v.is_finite())
                || !inst.clip.iter().all(|v| v.is_finite())
            {
                return Some(MiddleStep::Unsafe);
            }
            let layer_clip = clip_bounds(inst.clip, ctx.size);
            let next = active_clip.map_or(layer_clip, |p| intersect_rect(p, layer_clip).unwrap_or([0; 4]));
            clip_stack.push(next);
            Some(next)
        }
        Kind::LayerEnd => {
            if clip_stack.pop().is_none() {
                return Some(MiddleStep::Unsafe);
            }
            return None;
        }
        Kind::Effect | Kind::BackdropBlur => return Some(MiddleStep::Unsafe),
        _ => {
            if !inst.rect.iter().all(|v| v.is_finite())
                || !inst.clip.iter().all(|v| v.is_finite())
                || (matches!(kind, Kind::Rect | Kind::Shadow)
                    && inst.uv[2] < 0.0
                    && !inst.uv.iter().all(|v| v.is_finite()))
            {
                return Some(MiddleStep::Unsafe);
            }
            active_clip
        }
    };
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return Some(MiddleStep::Unsafe);
    };
    if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
        return Some(MiddleStep::Unsafe);
    }
    if accumulate
        && let Some(r) = bounds_from_quad(x0, y0, x1, y1, inst.clip, ctx.size)
            .and_then(|r| clip_for_inst.map_or(Some(r), |c| intersect_rect(r, c)))
    {
        let u = acc.map_or(r, |a| join(a, r));
        if ctx.check_max && area_u64(u) > ctx.max_area {
            return Some(MiddleStep::Most);
        }
        *acc = Some(u);
    }
    None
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
        if let Some(stop) = step_union_inst(inst, ctx, clip_stack, acc, true) {
            return stop;
        }
        k += 1;
    }
    MiddleStep::Done(k - slice_end)
}

#[inline]
fn step_unequal(
    inst: &Instance,
    ctx: UnionCtx,
    stack: &mut Vec<[u32; 4]>,
    acc: &mut Option<[u32; 4]>,
    synced_depth: &mut usize,
    prefix_floor: &mut usize,
) -> Option<MiddleStep> {
    if let Some(stop) = step_union_inst(inst, ctx, stack, acc, true) {
        return Some(stop);
    }
    *synced_depth = (*synced_depth).min(stack.len());
    *prefix_floor = (*prefix_floor).min(*synced_depth);
    None
}

/// Monotonic two-pointer union over unequal-length middle slices (`old_mid.len() != new_mid.len()`)
/// seeded with `old_stack` from `prefix_layer_clip`. Skips byte-identical interior runs under
/// synced layer stacks and drains deeper unbalanced layer subtrees back to `synced_depth` while
/// still validating every visited instance for non-pointwise layers, effects, and non-finite geometry.
fn accumulate_unequal_union(
    old_mid: &[Instance],
    new_mid: &[Instance],
    suffix: &[Instance],
    ctx: UnionCtx,
    old_stack: &mut Vec<[u32; 4]>,
    acc: &mut Option<[u32; 4]>,
) -> MiddleStep {
    // Clear `prefix_clip` because open prefix clips live in `old_stack`/`new_stack` and must stop
    // applying once popped by a matching `Kind::LayerEnd` inside the middle slice.
    let ctx = UnionCtx { prefix_clip: None, ..ctx };
    let mut new_stack = old_stack.clone();
    let prefix_len = old_stack.len();
    let mut synced_depth = prefix_len;
    let mut prefix_floor = prefix_len;
    let mut probe_budget = primitive_clusters::SYNC_PROBE_BUDGET;
    let (mut oi, mut ni) = (0usize, 0usize);

    while oi < old_mid.len() && ni < new_mid.len() {
        let synced = old_stack.len() == synced_depth && new_stack.len() == synced_depth;
        if synced && primitive_clusters::fast_same_inst(&old_mid[oi], &new_mid[ni]) {
            let prev_len = old_stack.len();
            if let Some(stop) = step_union_inst(&old_mid[oi], ctx, old_stack, acc, false) {
                return stop;
            }
            if old_stack.len() > prev_len {
                new_stack.push(*old_stack.last().unwrap());
                synced_depth += 1;
            } else if old_stack.len() < prev_len {
                new_stack.pop();
                synced_depth -= 1;
                prefix_floor = prefix_floor.min(synced_depth);
            }
            oi += 1;
            ni += 1;
            continue;
        }
        if synced
            && let Some(shift) =
                primitive_clusters::find_sync_shift(old_mid, oi, new_mid, ni, &mut probe_budget)
        {
            match shift {
                primitive_clusters::SyncShift::AdvanceNew(d) => {
                    for inst in &new_mid[ni..ni + d] {
                        if let Some(stop) = step_unequal(inst, ctx, &mut new_stack, acc, &mut synced_depth, &mut prefix_floor) {
                            return stop;
                        }
                    }
                    ni += d;
                    continue;
                }
                primitive_clusters::SyncShift::AdvanceOld(d) => {
                    for inst in &old_mid[oi..oi + d] {
                        if let Some(stop) = step_unequal(inst, ctx, old_stack, acc, &mut synced_depth, &mut prefix_floor) {
                            return stop;
                        }
                    }
                    oi += d;
                    continue;
                }
            }
        }
        if let Some(stop) = step_unequal(&old_mid[oi], ctx, old_stack, acc, &mut synced_depth, &mut prefix_floor) {
            return stop;
        }
        if let Some(stop) = step_unequal(&new_mid[ni], ctx, &mut new_stack, acc, &mut synced_depth, &mut prefix_floor) {
            return stop;
        }
        oi += 1;
        ni += 1;
        while oi < old_mid.len() && old_stack.len() > synced_depth {
            if let Some(stop) = step_unequal(&old_mid[oi], ctx, old_stack, acc, &mut synced_depth, &mut prefix_floor) {
                return stop;
            }
            oi += 1;
        }
        while ni < new_mid.len() && new_stack.len() > synced_depth {
            if let Some(stop) = step_unequal(&new_mid[ni], ctx, &mut new_stack, acc, &mut synced_depth, &mut prefix_floor) {
                return stop;
            }
            ni += 1;
        }
    }

    for inst in &old_mid[oi..] {
        if let Some(stop) = step_unequal(inst, ctx, old_stack, acc, &mut synced_depth, &mut prefix_floor) {
            return stop;
        }
    }
    for inst in &new_mid[ni..] {
        if let Some(stop) = step_unequal(inst, ctx, &mut new_stack, acc, &mut synced_depth, &mut prefix_floor) {
            return stop;
        }
    }
    if old_stack.len() != new_stack.len() {
        return MiddleStep::Unsafe;
    }
    let mut tail = 0usize;
    while old_stack.len() > prefix_floor {
        let Some(inst) = suffix.get(tail) else { return MiddleStep::Unsafe; };
        if old_stack.len() == synced_depth && new_stack.len() == synced_depth {
            let prev_len = old_stack.len();
            if let Some(stop) = step_union_inst(inst, ctx, old_stack, acc, false) {
                return stop;
            }
            if old_stack.len() > prev_len {
                new_stack.push(*old_stack.last().unwrap());
                synced_depth += 1;
            } else if old_stack.len() < prev_len {
                new_stack.pop();
                synced_depth -= 1;
                prefix_floor = prefix_floor.min(synced_depth);
            }
        } else {
            if let Some(stop) = step_unequal(inst, ctx, old_stack, acc, &mut synced_depth, &mut prefix_floor) {
                return stop;
            }
            if let Some(stop) = step_unequal(inst, ctx, &mut new_stack, acc, &mut synced_depth, &mut prefix_floor) {
                return stop;
            }
        }
        tail += 1;
    }
    if prefix_len > 0 {
        let mut open = prefix_floor;
        for inst in &suffix[tail..] {
            match inst.kind() {
                Some(Kind::Layer) => {
                    let Some(next) = open.checked_add(1) else { return MiddleStep::Unsafe; };
                    open = next;
                }
                Some(Kind::LayerEnd) => {
                    let Some(next) = open.checked_sub(1) else { return MiddleStep::Unsafe; };
                    open = next;
                }
                None => return MiddleStep::Unsafe,
                Some(_) => {}
            }
        }
        if open != 0 {
            return MiddleStep::Unsafe;
        }
    }
    MiddleStep::Done(tail)
}

/// Bounds a reordered or `> MANY` middle slice (plus any matching suffix layer tail) into tight
/// disjoint clusters or one union rect, narrowing around static opaque suffix occluders when
/// `allow_suffix_occlude` is true, and returning `Area::All` if unsafe or `fallback` if the
/// remaining area exceeds `most_pct` percent of `size`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn middle_union_with_occlude(
    old_full: &[Instance], new_full: &[Instance], start: usize, end: usize,
    size: (u32, u32), s: &mut Scratch, fallback: Area, allow_suffix_occlude: bool, most_pct: u32,
) -> Area {
    s.diff_escalated = true;
    let Some(prefix_clip) = prefix_layer_clip(&old_full[..start], size, &mut s.clip_stack) else { return Area::All; };
    if allow_suffix_occlude && end > 0 {
        occlude::collect_suffix_occluders(old_full, new_full, start, end, size, &mut s.suffix_occluders);
    } else {
        s.suffix_occluders.clear();
    }
    let ctx = UnionCtx {
        size,
        prefix_clip,
        max_area: max_area_px(size, most_pct),
        check_max: s.suffix_occluders.is_empty(),
    };
    let (old_end, new_end) = (old_full.len() - end, new_full.len() - end);
    let (old_mid, new_mid, suffix) = (&old_full[start..old_end], &new_full[start..new_end], &old_full[old_end..]);
    if matches!(fallback, Area::Many | Area::All) {
        let cluster_ctx = primitive_clusters::ClusterCtx {
            size,
            prefix_clips: &s.clip_stack,
            max_area: ctx.max_area,
            is_reordered: fallback == Area::All,
        };
        match primitive_clusters::try_cluster_middle(&old_full[..start], old_mid, new_mid, suffix, cluster_ctx, &s.suffix_occluders, &mut s.sub_scratch) {
            primitive_clusters::ClusterOutcome::Clustered(rects) => return Area::Rects(rects),
            primitive_clusters::ClusterOutcome::Many => return fallback,
            primitive_clusters::ClusterOutcome::Unsafe => return Area::All,
            primitive_clusters::ClusterOutcome::Fallback => {}
        }
    }
    let mut acc = None;
    if old_mid.len() != new_mid.len() {
        match accumulate_unequal_union(old_mid, new_mid, suffix, ctx, &mut s.clip_stack, &mut acc) {
            MiddleStep::Done(_) => {}
            MiddleStep::Most => return fallback,
            MiddleStep::Unsafe => return Area::All,
        }
    } else {
        let old_tail = match accumulate_slice_union(old_full, start, old_end, ctx, &mut s.clip_stack, &mut acc) {
            MiddleStep::Done(t) => t, MiddleStep::Most => return fallback, MiddleStep::Unsafe => return Area::All,
        };
        let new_tail = match accumulate_slice_union(new_full, start, new_end, ctx, &mut s.clip_stack, &mut acc) {
            MiddleStep::Done(t) => t, MiddleStep::Most => return fallback, MiddleStep::Unsafe => return Area::All,
        };
        if old_tail != new_tail { return Area::All; }
    }
    let Some(u) = acc else { return Area::Rects(Vec::new()); };
    if !s.suffix_occluders.is_empty() {
        let rects = occlude::subtract_occluders(vec![u], &s.suffix_occluders, &mut s.sub_scratch);
        let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
        if total > ctx.max_area { return fallback; }
        return Area::Rects(rects);
    }
    Area::Rects(vec![u])
}

/// Bounds a reordered or `> MANY` middle slice (plus any matching suffix layer tail) as one union
/// rect, returning `Area::All` if unsafe or `fallback` if the union exceeds `MOST` of `size`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn middle_union(
    old_full: &[Instance], new_full: &[Instance], start: usize, end: usize,
    size: (u32, u32), clip_stack: &mut Vec<[u32; 4]>, fallback: Area,
) -> Area {
    let mut s = Scratch { clip_stack: std::mem::take(clip_stack), ..Scratch::default() };
    let area = middle_union_with_occlude(old_full, new_full, start, end, size, &mut s, fallback, true, super::MOST_PCT);
    *clip_stack = s.clip_stack;
    area
}

#[doc(hidden)] pub fn step_layer_stack(inst: &Instance, h: u64, base_depth: &mut i32, stack: &mut Vec<u64>) {
    match inst.kind() {
        Some(Kind::Layer) => stack.push(h),
        Some(Kind::LayerEnd) => *base_depth -= i32::from(stack.pop().is_none()),
        _ => {}
    }
}

#[inline]
#[doc(hidden)] pub fn layer_is_spatial(inst: &Instance) -> bool {
    !inst.rect.iter().all(|v| v.is_finite())
        || !inst.clip.iter().all(|v| v.is_finite())
        || !inst.params[2].is_finite()
        || layer_blur::sigma(inst.params[2]) > 0.0
        || inst.layer_transform().is_some()
        || inst.params[3] == LAYER_MOTION_BLUR_PARAM
        || inst.params[3] == LAYER_DROP_SHADOW_PARAM
        || inst.params[3] == LAYER_RENDER_EFFECT_PARAM
}

/// Returns `true` when `prefix` underflows a `Kind::LayerEnd` or leaves any spatial
/// `Kind::Layer` open across the start of the differing middle slice.
#[doc(hidden)] pub fn prefix_has_open_spatial_layer(prefix: &[Instance]) -> bool {
    let mut depth = 0usize;
    let mut spatial_depth: Option<usize> = None;
    for inst in prefix {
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
    spatial_depth.is_some()
}

/// Adds the clipped bounds of every instance inside each changed `Kind::Layer` scope in
/// `full[start..start + hashes.len()]`, and expands any changed child (layer or leaf) enclosed
/// inside an unchanged spatial ancestor layer through that ancestor's full transformed and padded
/// scope. Returns `false` if a changed/enclosing layer is unclosed or non-finite.
#[doc(hidden)] pub fn expand_changed_layers(
    full: &[Instance],
    start: usize,
    hashes: &[u64],
    counts: &Counts,
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
    each: &mut Vec<[u32; 4]>,
) -> bool {
    // Track open `(layer_idx, is_spatial)` ancestors starting from any unclosed layers in
    // `full[..start]` so changed children inside an unchanged spatial parent expand through it.
    let mut open_layers: Vec<(usize, bool)> = Vec::new();
    for (k, inst) in full[..start].iter().enumerate() {
        match inst.kind() {
            Some(Kind::Layer) => open_layers.push((k, layer_is_spatial(inst))),
            Some(Kind::LayerEnd) => {
                if open_layers.pop().is_none() {
                    return false;
                }
            }
            _ => {}
        }
    }
    let mut i = 0;
    while i < hashes.len() {
        let idx = start + i;
        let inst = &full[idx];
        let changed = counts[&hashes[i]].net != 0;
        let spatial_anc = open_layers.iter().position(|&(_, sp)| sp);
        if changed && let Some(anc_pos) = spatial_anc {
            let anc_idx = open_layers[anc_pos].0;
            let Some(end_idx) = push_layer_scope_bounds(full, anc_idx, size, clip_stack, each) else {
                return false;
            };
            open_layers.truncate(anc_pos);
            i = (end_idx + 1).saturating_sub(start);
            continue;
        }
        match inst.kind() {
            Some(Kind::Layer) if changed => {
                let Some(end_idx) = push_layer_scope_bounds(full, idx, size, clip_stack, each) else {
                    return false;
                };
                // Everything inside `idx..=end_idx` (including any nested changed layers) is
                // already covered; jump past it so each instance is scanned at most once.
                i = (end_idx + 1).saturating_sub(start);
            }
            Some(Kind::Layer) => {
                open_layers.push((idx, layer_is_spatial(inst)));
                i += 1;
            }
            Some(Kind::LayerEnd) => {
                open_layers.pop();
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    true
}

#[inline]
fn union_f32_edges(a: Option<[f32; 4]>, b: [f32; 4]) -> Option<[f32; 4]> {
    if b[2] <= b[0] || b[3] <= b[1] {
        return a;
    }
    Some(match a {
        Some(prev) => [prev[0].min(b[0]), prev[1].min(b[1]), prev[2].max(b[2]), prev[3].max(b[3])],
        None => b,
    })
}

#[inline]
fn padded_edges_to_u32(edges: [f32; 4], pad: f32, size: (u32, u32)) -> Option<[u32; 4]> {
    if !edges.iter().all(|v| v.is_finite()) || edges[2] <= edges[0] || edges[3] <= edges[1] {
        return None;
    }
    let x0 = (edges[0] - pad).floor().clamp(0.0, size.0 as f32);
    let y0 = (edges[1] - pad).floor().clamp(0.0, size.1 as f32);
    let x1 = (edges[2] + pad).ceil().clamp(0.0, size.0 as f32);
    let y1 = (edges[3] + pad).ceil().clamp(0.0, size.1 as f32);
    (x1 > x0 && y1 > y0).then_some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

#[derive(Clone, Copy)]
struct ScopeFrame {
    #[doc(hidden)] pub idx: usize,
    edges: Option<[f32; 4]>,
    has_spatial: bool,
}

impl ScopeFrame {
    #[inline]
    fn from_layer(idx: usize, inst: &Instance) -> Self {
        let edges = (inst.rect[2] > 0.0 && inst.rect[3] > 0.0).then_some([
            inst.rect[0],
            inst.rect[1],
            inst.rect[0] + inst.rect[2],
            inst.rect[1] + inst.rect[3],
        ]);
        Self { idx, edges, has_spatial: false }
    }
}

/// Walks from `Kind::Layer` at `full[begin]` to its matching `Kind::LayerEnd`, pushing the
/// clipped bounds of every instance in the scope and, for any spatial layer (`turn`/`affine`/
/// `perspective`, `blur`, `motion_blur`, or `drop_shadow`), expanding its scope rects to both
/// padded `local_bounds` and transformed/padded `screen_bounds` so `Damage::plan` covers old and
/// new screen footprints when a spatial layer mutates. Returns the index of the matching
/// `Kind::LayerEnd`, or `None` if unclosed or non-finite.
fn push_layer_scope_bounds(
    full: &[Instance],
    begin: usize,
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
    each: &mut Vec<[u32; 4]>,
) -> Option<usize> {
    clip_stack.clear();
    let first = &full[begin];
    let outer_clip = clip_bounds(first.clip, size);
    clip_stack.push(outer_clip);
    if let Some(r) = bounds(first, size).and_then(|r| intersect_rect(r, outer_clip)) {
        each.push(r);
    }
    let mut frames = [ScopeFrame { idx: 0, edges: None, has_spatial: false }; 32];
    frames[0] = ScopeFrame::from_layer(begin, first);
    let mut frame_len = 1usize;
    let mut frame_overflow: Vec<ScopeFrame> = Vec::new();
    for (k, inst) in full.iter().enumerate().skip(begin + 1) {
        match inst.kind() {
            Some(Kind::Layer) => {
                let parent_clip = *clip_stack.last().unwrap();
                let next_clip = intersect_rect(parent_clip, clip_bounds(inst.clip, size)).unwrap_or([0; 4]);
                clip_stack.push(next_clip);
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, next_clip)) {
                    each.push(r);
                }
                let entry = ScopeFrame::from_layer(k, inst);
                if frame_overflow.is_empty() && frame_len < frames.len() {
                    frames[frame_len] = entry;
                    frame_len += 1;
                } else {
                    frame_overflow.push(entry);
                }
            }
            Some(Kind::LayerEnd) => {
                clip_stack.pop();
                let frame = if let Some(entry) = frame_overflow.pop() {
                    entry
                } else {
                    frame_len -= 1;
                    frames[frame_len]
                };
                let layer = &full[frame.idx];
                if !layer.rect.iter().all(|v| v.is_finite())
                    || !layer.clip.iter().all(|v| v.is_finite())
                    || !layer.params[2].is_finite()
                {
                    return None;
                }
                let sigma = layer_blur::sigma(layer.params[2]);
                let turn = layer.layer_transform();
                let is_mb = layer.params[3] == LAYER_MOTION_BLUR_PARAM;
                let is_ds = layer.params[3] == LAYER_DROP_SHADOW_PARAM
                    || layer.params[3] == LAYER_RENDER_EFFECT_PARAM;
                let spatial = sigma > 0.0 || turn.is_some() || is_mb || is_ds || frame.has_spatial;
                let mut propagated = frame.edges;
                if spatial {
                    if is_ds {
                        if size.0 > 0 && size.1 > 0 {
                            each.push([0, 0, size.0, size.1]);
                            propagated = Some([0.0, 0.0, size.0 as f32, size.1 as f32]);
                        }
                    } else {
                        if let Some(lt) = turn
                            && !lt.is_finite()
                        {
                            return None;
                        }
                        if let Some(mut raw) = frame.edges {
                            if !raw.iter().all(|v| v.is_finite()) {
                                return None;
                            }
                            let pad = (if sigma > 0.0 { (3.0 * sigma).ceil() } else { 0.0 })
                                + if is_mb { rune_render_core::MAX_MOTION_BLUR_RADIUS } else { 0.0 };
                            if pad > 0.0 {
                                raw = [raw[0] - pad, raw[1] - pad, raw[2] + pad, raw[3] + pad];
                            }
                            if let Some(local_r) = padded_edges_to_u32(raw, 1.0, size) {
                                each.push(local_r);
                            }
                            let screen = match turn {
                                Some(lt) => {
                                    let tb = lt.forward_bounds(raw);
                                    if !tb.iter().all(|v| v.is_finite()) {
                                        return None;
                                    }
                                    tb
                                }
                                None => raw,
                            };
                            if let Some(screen_r) = padded_edges_to_u32(screen, 1.0, size) {
                                each.push(screen_r);
                            }
                            propagated = union_f32_edges(Some(raw), screen);
                        }
                    }
                }
                if let Some(parent) = frame_overflow.last_mut() {
                    if let Some(e) = propagated {
                        parent.edges = union_f32_edges(parent.edges, e);
                    }
                    parent.has_spatial |= spatial;
                } else if frame_len > 0 {
                    let parent = &mut frames[frame_len - 1];
                    if let Some(e) = propagated {
                        parent.edges = union_f32_edges(parent.edges, e);
                    }
                    parent.has_spatial |= spatial;
                }
                if clip_stack.is_empty() {
                    return Some(k);
                }
            }
            _ => {
                let active_clip = *clip_stack.last().unwrap();
                if let Some(r) = bounds(inst, size).and_then(|r| intersect_rect(r, active_clip)) {
                    each.push(r);
                }
                if let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() {
                    let top = if let Some(parent) = frame_overflow.last_mut() {
                        parent
                    } else {
                        &mut frames[frame_len - 1]
                    };
                    top.edges = union_f32_edges(top.edges, [x0, y0, x1, y1]);
                }
            }
        }
    }
    None
}
