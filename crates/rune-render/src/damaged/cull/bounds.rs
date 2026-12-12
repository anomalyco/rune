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

/// The rectangles a loop-only frame redraws (each slot's quad 2 px wider, merged with those it
/// comes within 8 px of, `MAX_RECTS` at most) and, for each, runs of what reaches it, a pixel
/// wider still: an instance, or a layer's whole scope (its own bounds and all it holds), which
/// `draw_layer_range` draws as one.
/// Device-pixel bounds `[x0, y0, x1, y1)` for a patched instance at `at`. For `Kind::Layer`,
/// unions the marker's bounds with every instance inside its balanced scope (clamped to the
/// layer's clip) so overflowing children inside a fading layer are covered by damage rects.
pub fn patched_bounds(instances: &[Instance], at: usize, w: i32, h: i32) -> [i32; 4] {
    let inst = &instances[at];
    let mut b = inst.pixel_bounds(w, h);
    if inst.kind() != Some(Kind::Layer) {
        return b;
    }
    let mut depth = 1u32;
    let mut n = at;
    while depth > 0 {
        n += 1;
        let Some(i) = instances.get(n) else { break };
        b = rect_union(b, unit_bounds(i, w, h));
        match i.kind() {
            Some(Kind::Layer) => depth += 1,
            Some(Kind::LayerEnd) => depth -= 1,
            _ => {}
        }
    }
    if inst.clip != NO_CLIP && !rect_empty(&b) {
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
/// unit. Clears `out` on `Err("open layer")` while retaining its allocation.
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
                n = parent_start;
                parent_start
            } else {
                start
            };
            let mut b = instances[collapse_start].pixel_bounds(w, h);
            let mut depth = 1u32;
            while depth > 0 {
                n += 1;
                let Some(i) = instances.get(n) else {
                    out.clear();
                    return Err("open layer");
                };
                match i.kind() {
                    Some(Kind::Layer) => {
                        depth += 1;
                        b = rect_union(b, i.pixel_bounds(w, h));
                    }
                    Some(Kind::LayerEnd) => depth -= 1,
                    Some(Kind::Effect | Kind::BackdropBlur) => b = rect_union(b, effect_pixel_bounds(i, w, h)),
                    _ => b = rect_union(b, i.pixel_bounds(w, h)),
                }
            }
            n += 1;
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
