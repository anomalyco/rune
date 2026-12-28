//! Pixel bounds and culling units of an instance stream.

use super::spatial::{
    SpatialCache, has_active_spatial, rect_shader_finite, rect_within_safe_local,
    spatial_layer_bounds_pair, spatial_layer_marker_bounds, spatial_unit_bounds,
};
use super::{Cull, Instance, Kind, cull_runs, gather_bounds, rect_empty, rect_union};
use crate::{NO_CLIP, SpatialNode};

/// What a frame draws, in units: an instance, or a layer's whole scope (its own bounds and all it
/// holds), which `draw_layer_range` draws as one, each with its pixel bounds.
pub type Units = Vec<(std::ops::Range<u32>, [i32; 4])>;

/// Device-pixel bounds `[x0, y0, x1, y1)` for a non-uber `Kind::Effect` / `Kind::BackdropBlur`
/// record using `damage_quad_bounds()` intersected with `clip` (+1 px pad), clamped to `w × h`.
pub fn effect_pixel_bounds(i: &Instance, w: i32, h: i32) -> [i32; 4] {
    let Some((x0, y0, x1, y1)) = i.damage_quad_bounds() else { return [0; 4] };
    if x1 <= x0 || y1 <= y0 {
        return [0; 4];
    }
    let c = i.clip;
    let px0 = (x0.max(c[0]) - 1.0).floor().max(0.0).min(w as f32);
    let py0 = (y0.max(c[1]) - 1.0).floor().max(0.0).min(h as f32);
    let px1 = (x1.min(c[2]) + 1.0).ceil().max(0.0).min(w as f32);
    let py1 = (y1.min(c[3]) + 1.0).ceil().max(0.0).min(h as f32);
    if !(px1 > px0 && py1 > py0) {
        return [0; 4];
    }
    [px0 as i32, py0 as i32, px1 as i32, py1 as i32]
}

/// Pixel bounds `[x0, y0, x1, y1)` for culling units: uber instances use `pixel_bounds`, while
/// `Kind::Effect` / `Kind::BackdropBlur` (which have no uber quad and return `[0; 4]` from
/// `pixel_bounds`) use `effect_pixel_bounds`.
pub fn unit_bounds(i: &Instance, w: i32, h: i32) -> [i32; 4] {
    if matches!(i.kind(), Some(Kind::Effect | Kind::BackdropBlur)) {
        effect_pixel_bounds(i, w, h)
    } else {
        i.pixel_bounds(w, h)
    }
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
fn intersect_f32_edges(a: [f32; 4], b: [f32; 4]) -> Option<[f32; 4]> {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

#[inline]
fn clamp_edges_to_i32(edges: [f32; 4], pad: f32, w: i32, h: i32) -> [i32; 4] {
    if w <= 0 || h <= 0 || !edges.iter().all(|v| v.is_finite()) || edges[2] <= edges[0] || edges[3] <= edges[1] {
        return [0; 4];
    }
    let (wf, hf) = (w as f32, h as f32);
    let x0 = (edges[0] - pad).floor().clamp(0.0, wf);
    let y0 = (edges[1] - pad).floor().clamp(0.0, hf);
    let x1 = (edges[2] + pad).ceil().clamp(0.0, wf);
    let y1 = (edges[3] + pad).ceil().clamp(0.0, hf);
    if !(x1 > x0 && y1 > y0) {
        return [0; 4];
    }
    [x0 as i32, y0 as i32, x1 as i32, y1 as i32]
}

/// Unclamped device-pixel floating-point bounds of a non-layer instance (intersected with its own
/// `clip` in float space when `clip != NO_CLIP`, never clamped to the window viewport so ancestors
/// that transform off-viewport children into the viewport never lose them). Returns `Err(())` on
/// non-finite geometry or clip inputs so callers fail closed to the full viewport.
#[inline]
fn inst_unclamped_edges(inst: &Instance) -> Result<Option<[f32; 4]>, ()> {
    if !inst.clip.iter().all(|v| v.is_finite()) {
        return Err(());
    }
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return Ok(None);
    };
    let raw = [x0, y0, x1, y1];
    if !raw.iter().all(|v| v.is_finite()) {
        return Err(());
    }
    if x1 <= x0 || y1 <= y0 {
        return Ok(None);
    }
    if inst.clip != NO_CLIP {
        Ok(intersect_f32_edges(raw, inst.clip))
    } else {
        Ok(Some(raw))
    }
}

/// Whether `inst` carries spatial spread or a composite transform (`blur`, `turn`/`affine`/
/// `perspective`, `motion_blur`, `drop_shadow`, or non-finite geometry/blur inputs).
#[inline]
fn layer_has_spatial_spread(inst: &Instance) -> bool {
    !inst.rect.iter().all(|v| v.is_finite())
        || !inst.clip.iter().all(|v| v.is_finite())
        || !inst.params[2].is_finite()
        || rune_paint::layer_blur_sigma(inst.params[2]) > 0.0
        || inst.layer_transform().is_some()
        || inst.params[3] == crate::LAYER_MOTION_BLUR_PARAM
        || inst.params[3] == crate::LAYER_DROP_SHADOW_PARAM
        || inst.params[3] == crate::LAYER_RENDER_EFFECT_PARAM
}

#[derive(Clone, Copy)]
struct LayerUnitFrame {
    idx: usize,
    local_b: [i32; 4],
    float_edges: Option<[f32; 4]>,
    has_spatial: bool,
    full_viewport: bool,
    spatial_id: u16,
}

impl LayerUnitFrame {
    #[inline]
    fn open(
        idx: usize,
        inst: &Instance,
        parent_sid: u16,
        w: i32,
        h: i32,
        spatial_nodes: &[SpatialNode],
        clip_ancestors: bool,
        spatial_cache: &mut SpatialCache,
    ) -> Self {
        let has_spatial = has_active_spatial(spatial_nodes);
        let raw_sid = inst.spatial_id();
        let spatial_id = if has_spatial {
            if raw_sid != 0 { raw_sid } else { parent_sid }
        } else {
            0
        };
        let finite = inst.rect.iter().all(|v| v.is_finite())
            && inst.clip.iter().all(|v| v.is_finite())
            && inst.params[2].is_finite()
            && (!has_spatial || (rect_within_safe_local(inst.rect) && rect_shader_finite(inst.clip)));
        let mut local_b = inst.pixel_bounds(w, h);
        let mut float_edges = (finite && inst.rect[2] > 0.0 && inst.rect[3] > 0.0).then_some([
            inst.rect[0],
            inst.rect[1],
            inst.rect[0] + inst.rect[2],
            inst.rect[1] + inst.rect[3],
        ]);
        let mut full_viewport = !finite;
        if has_spatial && finite && spatial_id != 0 {
            let (sp_b, sp_edges) =
                spatial_layer_marker_bounds(inst, spatial_id, w, h, spatial_nodes, clip_ancestors, spatial_cache);
            local_b = rect_union(local_b, sp_b);
            match sp_edges {
                Ok(Some(e)) => float_edges = union_f32_edges(float_edges, e),
                Ok(None) => {}
                Err(()) => full_viewport = true,
            }
        }
        Self {
            idx,
            local_b,
            float_edges,
            has_spatial: false,
            full_viewport,
            spatial_id,
        }
    }
}

/// Transforms `frame`'s accumulated unclamped float bounds through `layer`'s blur/motion-blur/
/// drop-shadow spread, `layer_transform().forward_bounds(...)`, and `layer.clip` in unclamped
/// float space (without viewport clamping, so an enclosing parent can still transform off-viewport
/// geometry back into the viewport). Returns `(out_edges, any_spatial, full_viewport)`.
fn project_layer_frame(layer: &Instance, frame: LayerUnitFrame, has_spatial_nodes: bool) -> (Option<[f32; 4]>, bool, bool) {
    let mut full_vp = frame.full_viewport;
    let sigma = if layer.params[2].is_finite() {
        rune_paint::layer_blur_sigma(layer.params[2])
    } else {
        full_vp = true;
        0.0
    };
    let turn = layer.layer_transform();
    let is_motion_blur = layer.params[3] == crate::LAYER_MOTION_BLUR_PARAM;
    let is_drop_shadow = layer.params[3] == crate::LAYER_DROP_SHADOW_PARAM
        || layer.params[3] == crate::LAYER_RENDER_EFFECT_PARAM;
    let any_spatial = frame.has_spatial || sigma > 0.0 || turn.is_some() || is_motion_blur || is_drop_shadow;
    if full_vp {
        return (None, any_spatial, true);
    }
    if !any_spatial {
        let mut edges = frame.float_edges;
        if layer.clip != NO_CLIP
            && let Some(e) = edges
        {
            edges = intersect_f32_edges(e, layer.clip);
        }
        return (edges, false, false);
    }
    // Drop-shadow offsets live outside `Instance`; fail closed to the layer's clip or full viewport.
    if is_drop_shadow {
        if layer.clip == NO_CLIP || has_spatial_nodes {
            return (None, true, true);
        }
        let clip_padded = [
            layer.clip[0] - 1.0,
            layer.clip[1] - 1.0,
            layer.clip[2] + 1.0,
            layer.clip[3] + 1.0,
        ];
        return (union_f32_edges(frame.float_edges, clip_padded), true, false);
    }
    if let Some(lt) = turn
        && !lt.is_finite()
    {
        return (None, true, true);
    }
    let Some(mut raw) = frame.float_edges else {
        return (None, true, false);
    };
    if !raw.iter().all(|v| v.is_finite()) {
        return (None, true, true);
    }
    let pad = (if sigma > 0.0 { (3.0 * sigma).ceil() } else { 0.0 })
        + if is_motion_blur { crate::MAX_MOTION_BLUR_RADIUS } else { 0.0 };
    if pad > 0.0 {
        raw = [raw[0] - pad, raw[1] - pad, raw[2] + pad, raw[3] + pad];
    }
    let transformed = match turn {
        Some(lt) => {
            let tb = lt.forward_bounds(raw);
            if !tb.iter().all(|v| v.is_finite()) {
                return (None, true, true);
            }
            tb
        }
        None => raw,
    };
    let out_edges = if layer.clip != NO_CLIP {
        intersect_f32_edges(
            transformed,
            [
                layer.clip[0] - 1.0,
                layer.clip[1] - 1.0,
                layer.clip[2] + 1.0,
                layer.clip[3] + 1.0,
            ],
        )
    } else {
        Some(transformed)
    };
    (out_edges, true, false)
}

/// Computes `(end_exclusive, bounds)` for the balanced `Kind::Layer .. Kind::LayerEnd` scope
/// starting at `instances[start]`, propagating unclamped floating-point bounds through every
/// nested spatial layer's blur/shadow pad and `layer_transform().forward_bounds(...)` and applying
/// window viewport clamping only at the outermost collapsed unit. Returns `None` if
/// `instances[start]` is not `Kind::Layer` or the scope is unclosed. Zero heap allocations for
/// nesting depth `<= 64`.
pub(super) fn collapsed_layer_scope_bounds(
    instances: &[Instance],
    start: usize,
    w: i32,
    h: i32,
) -> Option<(usize, [i32; 4])> {
    collapsed_layer_scope_bounds_with_spatial(instances, start, w, h, &[], true)
}

pub(super) fn collapsed_layer_scope_bounds_with_spatial(
    instances: &[Instance],
    start: usize,
    w: i32,
    h: i32,
    spatial_nodes: &[SpatialNode],
    clip_ancestors: bool,
) -> Option<(usize, [i32; 4])> {
    let first = instances.get(start)?;
    if first.kind() != Some(Kind::Layer) {
        return None;
    }
    let has_spatial = has_active_spatial(spatial_nodes);
    let mut spatial_cache = None;
    let empty_frame = LayerUnitFrame {
        idx: 0,
        local_b: [0; 4],
        float_edges: None,
        has_spatial: false,
        full_viewport: false,
        spatial_id: 0,
    };
    let mut inline = [empty_frame; 64];
    inline[0] = LayerUnitFrame::open(start, first, 0, w, h, spatial_nodes, clip_ancestors, &mut spatial_cache);
    let mut len = 1usize;
    let mut overflow: Vec<LayerUnitFrame> = Vec::new();
    let mut n = start;
    while len > 0 || !overflow.is_empty() {
        n += 1;
        let i = instances.get(n)?;
        match i.kind() {
            Some(Kind::Layer) => {
                let parent_sid = overflow
                    .last()
                    .map_or_else(|| inline[len - 1].spatial_id, |f| f.spatial_id);
                let entry = LayerUnitFrame::open(n, i, parent_sid, w, h, spatial_nodes, clip_ancestors, &mut spatial_cache);
                if overflow.is_empty() && len < inline.len() {
                    inline[len] = entry;
                    len += 1;
                } else {
                    overflow.push(entry);
                }
            }
            Some(Kind::LayerEnd) => {
                let frame = if let Some(entry) = overflow.pop() {
                    entry
                } else {
                    len -= 1;
                    inline[len]
                };
                let (out_edges, any_spatial, full_vp) =
                    project_layer_frame(&instances[frame.idx], frame, has_spatial);
                if let Some(parent) = overflow.last_mut() {
                    parent.local_b = rect_union(parent.local_b, frame.local_b);
                    parent.has_spatial |= any_spatial;
                    parent.full_viewport |= full_vp;
                    if let Some(e) = out_edges {
                        parent.float_edges = union_f32_edges(parent.float_edges, e);
                    }
                } else if len > 0 {
                    let parent = &mut inline[len - 1];
                    parent.local_b = rect_union(parent.local_b, frame.local_b);
                    parent.has_spatial |= any_spatial;
                    parent.full_viewport |= full_vp;
                    if let Some(e) = out_edges {
                        parent.float_edges = union_f32_edges(parent.float_edges, e);
                    }
                } else {
                    if w <= 0 || h <= 0 {
                        return Some((n + 1, [0; 4]));
                    }
                    if full_vp {
                        return Some((n + 1, [0, 0, w, h]));
                    }
                    if !any_spatial {
                        return Some((n + 1, frame.local_b));
                    }
                    let screen_b = out_edges.map_or([0; 4], |e| clamp_edges_to_i32(e, 1.0, w, h));
                    return Some((n + 1, rect_union(frame.local_b, screen_b)));
                }
            }
            _ => {
                let top = if let Some(parent) = overflow.last_mut() {
                    parent
                } else {
                    &mut inline[len - 1]
                };
                let (ub, edges) = if has_spatial {
                    spatial_layer_bounds_pair(i, top.spatial_id, w, h, spatial_nodes, clip_ancestors, &mut spatial_cache)
                } else {
                    (unit_bounds(i, w, h), inst_unclamped_edges(i))
                };
                top.local_b = rect_union(top.local_b, ub);
                match edges {
                    Ok(Some(e)) => top.float_edges = union_f32_edges(top.float_edges, e),
                    Ok(None) => {}
                    Err(()) => top.full_viewport = true,
                }
            }
        }
    }
    None
}

/// The rectangles a loop-only frame redraws (each slot's quad 2 px wider, merged with those it
/// comes within 8 px of, `MAX_RECTS` at most) and, for each, runs of what reaches it, a pixel
/// wider still: an instance, or a layer's whole scope (its own bounds and all it holds), which
/// `draw_layer_range` draws as one.
/// Device-pixel bounds `[x0, y0, x1, y1)` for a patched instance at `at`. For `Kind::Layer`,
/// unions the marker's bounds with every instance inside its balanced scope (expanding any spatial
/// blur/shadow/transform and clamping plain scopes to the layer's clip) so overflowing or
/// transformed children inside a patched layer are covered by damage rects.
pub fn patched_bounds(instances: &[Instance], at: usize, w: i32, h: i32) -> [i32; 4] {
    let inst = &instances[at];
    if inst.kind() != Some(Kind::Layer) {
        return inst.pixel_bounds(w, h);
    }
    let mut b = if let Some((_, scoped)) = collapsed_layer_scope_bounds(instances, at, w, h) {
        scoped
    } else {
        let mut spatial_cache = None;
        let mut frame = LayerUnitFrame::open(at, inst, 0, w, h, &[], true, &mut spatial_cache);
        let mut depth = 1u32;
        let mut n = at;
        while depth > 0 {
            n += 1;
            let Some(i) = instances.get(n) else { break };
            frame.local_b = rect_union(frame.local_b, unit_bounds(i, w, h));
            match inst_unclamped_edges(i) {
                Ok(Some(e)) => frame.float_edges = union_f32_edges(frame.float_edges, e),
                Ok(None) => {}
                Err(()) => frame.full_viewport = true,
            }
            match i.kind() {
                Some(Kind::Layer) => depth += 1,
                Some(Kind::LayerEnd) => depth -= 1,
                _ => {}
            }
        }
        let (out_edges, any_spatial, full_vp) = project_layer_frame(inst, frame, false);
        if w <= 0 || h <= 0 {
            [0; 4]
        } else if full_vp {
            [0, 0, w, h]
        } else if !any_spatial {
            frame.local_b
        } else {
            rect_union(frame.local_b, out_edges.map_or([0; 4], |e| clamp_edges_to_i32(e, 1.0, w, h)))
        }
    };
    if !layer_has_spatial_spread(inst) && inst.clip != NO_CLIP && !rect_empty(&b) {
        let c = inst.clip;
        let cx0 = c[0].floor().max(0.0).min(w as f32) as i32;
        let cy0 = c[1].floor().max(0.0).min(h as f32) as i32;
        let cx1 = c[2].ceil().max(0.0).min(w as f32) as i32;
        let cy1 = c[3].ceil().max(0.0).min(h as f32) as i32;
        b = [b[0].max(cx0), b[1].max(cy0), b[2].min(cx1), b[3].min(cy1)];
        if rect_empty(&b) {
            return [0; 4];
        }
    }
    b
}

pub fn cycle_cull(instances: &[Instance], slots: &[u32], size: (u32, u32)) -> Result<Cull, &'static str> {
    if slots.iter().any(|&s| (s as usize) >= instances.len()) {
        return Err("slot");
    }
    let (w, h) = (size.0 as i32, size.1 as i32);
    let rects = gather_bounds(slots.iter().map(|&s| patched_bounds(instances, s as usize, w, h)), size);
    if rects.is_empty() {
        return Err("nothing drawn");
    }
    let units = units(instances, size)?;
    Ok(cull_runs(instances, &units, &rects, &[]))
}

/// Whether a `Kind::Layer` marker is guaranteed to flatten as an in-place rectangular hardware
/// scissor (`Disposition::Inline`) with no offscreen target, blur, transform, shader, mask, cache,
/// drop shadow, scroll-fade blur, fade stops, edge fade, rounded clip, or circular cutout hole.
///
/// Ancestor-additive soundness invariant: any `Blend::PlusLighter` ancestor fails this predicate,
/// so `units_into` collapses that ancestor and all of its descendants into one indivisible unit
/// without ever descending into children (whose `Planner::decide` disposition becomes isolated
/// under `additive_parent`).
#[inline]
pub fn is_plain_inline_layer(inst: &Instance) -> bool {
    if inst.kind() != Some(Kind::Layer) {
        return false;
    }
    let clip = inst.clip;
    let valid_scissor = clip == NO_CLIP
        || (clip.iter().all(|v| v.is_finite() && (v - v.round()).abs() < 1e-3)
            && clip[2] > clip[0]
            && clip[3] > clip[1]);
    inst.params[3] == 0.0
        && inst.fill[3] == 1.0
        && inst.layer_blend() == crate::Blend::SourceOver
        && inst.layer_blend_mode().is_normal()
        && !inst.layer_isolated()
        && rune_paint::layer_blur_sigma(inst.params[2]) == 0.0
        && inst.layer_transform().is_none()
        && inst.fade == [0; 4]
        && valid_scissor
        && inst.radii[3] == 0.0
}

/// Populates `out` with the culling units of `instances` at target `size`, reusing `out`'s
/// capacity across partial-damage frames. Plain in-place rectangular scissor `Kind::Layer` scopes
/// emit fine-grained interior units while non-inline scopes stay collapsed into one indivisible
/// unit (expanded to cover any spatial blur, shadow, or composite transform). Clears `out` on
/// `Err("open layer")` while retaining its allocation.
pub fn units_into(instances: &[Instance], size: (u32, u32), out: &mut Units) -> Result<(), &'static str> {
    units_into_with_spatial(instances, size, &[], true, out)
}

pub(super) fn units_into_with_spatial(
    instances: &[Instance],
    size: (u32, u32),
    spatial_nodes: &[SpatialNode],
    clip_ancestors: bool,
    out: &mut Units,
) -> Result<(), &'static str> {
    out.clear();
    let (w, h) = (size.0 as i32, size.1 as i32);
    let has_spatial = has_active_spatial(spatial_nodes);
    let mut spatial_cache = None;
    let mut n = 0;
    // Stack of open plain-inline layers: `(out_index_of_open, open_inst_index)`.
    // Up to 64 nested plain layers stay strictly on the stack (zero heap allocation, preserving
    // `LoopUnitsState::sync_for_loop`'s zero-alloc rebuild contract); deeper nesting spills lazily.
    let mut plain_inline = [(0usize, 0usize); 64];
    let mut plain_len = 0usize;
    let mut plain_overflow: Vec<(usize, usize)> = Vec::new();
    let pop_plain = |len: &mut usize,
                     inline: &[(usize, usize); 64],
                     overflow: &mut Vec<(usize, usize)>| {
        if let Some(entry) = overflow.pop() {
            Some(entry)
        } else if *len > 0 {
            *len -= 1;
            Some(inline[*len])
        } else {
            None
        }
    };
    while n < instances.len() {
        let start = n;
        let inst = &instances[n];
        let kind = inst.kind();
        if kind == Some(Kind::Layer) {
            if is_plain_inline_layer(inst) && (!has_spatial || inst.spatial_id() == 0) {
                let entry = (out.len(), start);
                if plain_len < plain_inline.len() {
                    plain_inline[plain_len] = entry;
                    plain_len += 1;
                } else {
                    plain_overflow.push(entry);
                }
                n += 1;
                out.push((start as u32..n as u32, [0; 4]));
                continue;
            }
            // A non-normal `BlendMode` child prevents its enclosing plain parent from inlining
            // (`Planner::decide_with_target_cap`), so collapse that parent into one indivisible unit.
            let collapse_start = if !inst.layer_blend_mode().is_normal()
                && let Some((parent_out, parent_start)) =
                    pop_plain(&mut plain_len, &plain_inline, &mut plain_overflow)
            {
                out.truncate(parent_out);
                parent_start
            } else {
                start
            };
            let Some((end_exclusive, b)) = collapsed_layer_scope_bounds_with_spatial(instances, collapse_start, w, h, spatial_nodes, clip_ancestors) else {
                out.clear();
                return Err("open layer");
            };
            n = end_exclusive;
            out.push((collapse_start as u32..n as u32, b));
            continue;
        }
        if kind == Some(Kind::LayerEnd) {
            if pop_plain(&mut plain_len, &plain_inline, &mut plain_overflow).is_none() && has_spatial {
                out.clear();
                return Err("open layer");
            }
            n += 1;
            out.push((start as u32..n as u32, [0; 4]));
            continue;
        }
        let b = if has_spatial {
            spatial_unit_bounds(inst, w, h, spatial_nodes, clip_ancestors, &mut spatial_cache)
        } else {
            match kind {
                Some(Kind::Effect | Kind::BackdropBlur) => effect_pixel_bounds(inst, w, h),
                _ => inst.pixel_bounds(w, h),
            }
        };
        n += 1;
        out.push((start as u32..n as u32, b));
    }
    if plain_len != 0 || !plain_overflow.is_empty() {
        out.clear();
        return Err("open layer");
    }
    Ok(())
}

pub fn units(instances: &[Instance], size: (u32, u32)) -> Result<Units, &'static str> {
    let mut out = Units::new();
    units_into(instances, size, &mut out)?;
    Ok(out)
}

#[cfg(test)]
#[path = "bounds_tests.rs"]
mod tests;
