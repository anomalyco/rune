//! Pixel bounds and culling units of an instance stream.

use super::{Cull, Instance, Kind, cull_runs, gather_bounds, rect_empty, rect_union};
use crate::NO_CLIP;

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
fn clamp_edges_to_i32(edges: [f32; 4], pad: f32, w: i32, h: i32) -> [i32; 4] {
    if !edges.iter().all(|v| v.is_finite()) || edges[2] <= edges[0] || edges[3] <= edges[1] {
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

/// Whether `inst` carries spatial spread or a composite transform (`blur`, `turn`/`affine`/
/// `perspective`, `motion_blur`, `drop_shadow`, or non-finite geometry/blur inputs).
#[inline]
fn layer_has_spatial_spread(inst: &Instance) -> bool {
    !inst.rect.iter().all(|v| v.is_finite())
        || !inst.clip.iter().all(|v| v.is_finite())
        || !inst.params[2].is_finite()
        || crate::layer_blur::sigma(inst.params[2]) > 0.0
        || inst.layer_transform().is_some()
        || inst.params[3] == crate::LAYER_MOTION_BLUR_PARAM
        || inst.params[3] == crate::LAYER_DROP_SHADOW_PARAM
}

/// Expands local-space pixel bounds `scope_b` of a `Kind::Layer` scope `inst` by any spatial
/// blur/shadow/motion-blur pad and composite `layer_transform().forward_bounds(...)`, unioning
/// both local and screen-space bounds so scissored partial redraws never cull a transformed,
/// blurred, or shadowed composite quad whose screen rect intersects the damage rects.
fn expand_layer_screen_bounds(inst: &Instance, scope_b: [i32; 4], w: i32, h: i32) -> [i32; 4] {
    if w <= 0 || h <= 0 {
        return [0; 4];
    }
    let full = [0, 0, w, h];
    if !inst.rect.iter().all(|v| v.is_finite())
        || !inst.clip.iter().all(|v| v.is_finite())
        || !inst.params[2].is_finite()
    {
        return full;
    }
    let sigma = crate::layer_blur::sigma(inst.params[2]);
    let turn = inst.layer_transform();
    let is_motion_blur = inst.params[3] == crate::LAYER_MOTION_BLUR_PARAM;
    let is_drop_shadow = inst.params[3] == crate::LAYER_DROP_SHADOW_PARAM;
    if sigma == 0.0 && turn.is_none() && !is_motion_blur && !is_drop_shadow {
        return scope_b;
    }
    // Drop-shadow offsets live outside `Instance`; fail closed to the layer's clip or full viewport.
    if is_drop_shadow {
        if inst.clip == NO_CLIP {
            return full;
        }
        return rect_union(scope_b, clamp_edges_to_i32(inst.clip, 1.0, w, h));
    }
    if let Some(lt) = turn
        && !lt.is_finite()
    {
        return full;
    }
    let mut edges = if inst.rect[2] > 0.0 && inst.rect[3] > 0.0 {
        Some([
            inst.rect[0],
            inst.rect[1],
            inst.rect[0] + inst.rect[2],
            inst.rect[1] + inst.rect[3],
        ])
    } else {
        None
    };
    if !rect_empty(&scope_b) {
        let sb = [scope_b[0] as f32, scope_b[1] as f32, scope_b[2] as f32, scope_b[3] as f32];
        edges = Some(match edges {
            Some(e) => [e[0].min(sb[0]), e[1].min(sb[1]), e[2].max(sb[2]), e[3].max(sb[3])],
            None => sb,
        });
    }
    let Some(mut raw) = edges else {
        return scope_b;
    };
    let pad = (if sigma > 0.0 { (3.0 * sigma).ceil() } else { 0.0 })
        + if is_motion_blur { crate::MAX_MOTION_BLUR_RADIUS } else { 0.0 };
    if pad > 0.0 {
        raw = [raw[0] - pad, raw[1] - pad, raw[2] + pad, raw[3] + pad];
    }
    let transformed = match turn {
        Some(lt) => {
            let tb = lt.forward_bounds(raw);
            if !tb.iter().all(|v| v.is_finite()) {
                return full;
            }
            tb
        }
        None => raw,
    };
    let mut screen_b = clamp_edges_to_i32(transformed, 1.0, w, h);
    if inst.clip != NO_CLIP && !rect_empty(&screen_b) {
        let clip_b = clamp_edges_to_i32(inst.clip, 1.0, w, h);
        screen_b = [
            screen_b[0].max(clip_b[0]),
            screen_b[1].max(clip_b[1]),
            screen_b[2].min(clip_b[2]),
            screen_b[3].min(clip_b[3]),
        ];
        if rect_empty(&screen_b) {
            screen_b = [0; 4];
        }
    }
    rect_union(scope_b, screen_b)
}

/// Computes `(end_exclusive, bounds)` for the balanced `Kind::Layer .. Kind::LayerEnd` scope
/// starting at `instances[start]`, expanding every nested spatial layer by its blur/shadow pad and
/// `layer_transform().forward_bounds(...)`. Returns `None` if `instances[start]` is not
/// `Kind::Layer` or the scope is unclosed. Zero heap allocations for nesting depth `<= 64`.
pub(super) fn collapsed_layer_scope_bounds(
    instances: &[Instance],
    start: usize,
    w: i32,
    h: i32,
) -> Option<(usize, [i32; 4])> {
    let first = instances.get(start)?;
    if first.kind() != Some(Kind::Layer) {
        return None;
    }
    let mut inline = [(0usize, [0i32; 4]); 64];
    inline[0] = (start, first.pixel_bounds(w, h));
    let mut len = 1usize;
    let mut overflow: Vec<(usize, [i32; 4])> = Vec::new();
    let mut n = start;
    while len > 0 || !overflow.is_empty() {
        n += 1;
        let i = instances.get(n)?;
        match i.kind() {
            Some(Kind::Layer) => {
                let entry = (n, i.pixel_bounds(w, h));
                if overflow.is_empty() && len < inline.len() {
                    inline[len] = entry;
                    len += 1;
                } else {
                    overflow.push(entry);
                }
            }
            Some(Kind::LayerEnd) => {
                let (layer_idx, child_b) = if let Some(entry) = overflow.pop() {
                    entry
                } else {
                    len -= 1;
                    inline[len]
                };
                let expanded = expand_layer_screen_bounds(&instances[layer_idx], child_b, w, h);
                if let Some(parent) = overflow.last_mut() {
                    parent.1 = rect_union(parent.1, expanded);
                } else if len > 0 {
                    inline[len - 1].1 = rect_union(inline[len - 1].1, expanded);
                } else {
                    return Some((n + 1, expanded));
                }
            }
            Some(Kind::Effect | Kind::BackdropBlur) => {
                let eb = effect_pixel_bounds(i, w, h);
                if let Some(top) = overflow.last_mut() {
                    top.1 = rect_union(top.1, eb);
                } else {
                    inline[len - 1].1 = rect_union(inline[len - 1].1, eb);
                }
            }
            _ => {
                let pb = i.pixel_bounds(w, h);
                if let Some(top) = overflow.last_mut() {
                    top.1 = rect_union(top.1, pb);
                } else {
                    inline[len - 1].1 = rect_union(inline[len - 1].1, pb);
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
        let mut fallback = inst.pixel_bounds(w, h);
        let mut depth = 1u32;
        let mut n = at;
        while depth > 0 {
            n += 1;
            let Some(i) = instances.get(n) else { break };
            fallback = rect_union(fallback, unit_bounds(i, w, h));
            match i.kind() {
                Some(Kind::Layer) => depth += 1,
                Some(Kind::LayerEnd) => depth -= 1,
                _ => {}
            }
        }
        expand_layer_screen_bounds(inst, fallback, w, h)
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
        && crate::layer_blur::sigma(inst.params[2]) == 0.0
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
    out.clear();
    let (w, h) = (size.0 as i32, size.1 as i32);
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
            if is_plain_inline_layer(inst) {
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
            let Some((end_exclusive, b)) = collapsed_layer_scope_bounds(instances, collapse_start, w, h) else {
                out.clear();
                return Err("open layer");
            };
            n = end_exclusive;
            out.push((collapse_start as u32..n as u32, b));
            continue;
        }
        if kind == Some(Kind::LayerEnd) {
            let _ = pop_plain(&mut plain_len, &plain_inline, &mut plain_overflow);
            n += 1;
            out.push((start as u32..n as u32, [0; 4]));
            continue;
        }
        let b = match kind {
            Some(Kind::Effect | Kind::BackdropBlur) => effect_pixel_bounds(inst, w, h),
            _ => inst.pixel_bounds(w, h),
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
