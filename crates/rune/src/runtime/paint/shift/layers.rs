//! Layer-depth instance shifting, rounded-clip mask translation, and overlay-hit verification
//! helpers split from `shift.rs` so `PaintKeep::shift` stays compact and reuses the same rules
//! across `copy_shifted`, `check_shifted`, and `loop_step` rigid scroll patching.

use crate::render::{Instance, KIND_LAYER, KIND_LAYER_END};
use crate::runtime::paint::inh::{Inh, InhCold};
use super::super::reclip::{OPEN_EDGE, near_rect, patch_inh_clips, patch_instance_clip};

use super::{INNER_CLIP, ShiftPlan, shift_hit};

/// True when a `KIND_LAYER` record carries only translation-invariant plain scope metadata
/// (upright, no cache key, no element shader, and no circular cutout hole).
#[inline(always)]
pub(super) fn shift_layer_ok(q: &Instance) -> bool {
    q.params[3] == 0.0 && q.border[1] == 0.0 && q.radii == [0.0; 4]
}

/// Shifts a single instance while tracking nested isolated `KIND_LAYER` / `KIND_LAYER_END` scope
/// depth so sentinel `KIND_LAYER_END` records stay zeroed, `NO_CLIP` edges inside inner layers
/// remain open, and finite inner clips shift alongside geometry.
#[inline(always)]
pub(super) fn shift_instance_at_depth(q: &mut Instance, plan: &ShiftPlan, layer_depth: &mut u32) {
    let kind = q.params[1];
    if kind == KIND_LAYER_END {
        *layer_depth = layer_depth.saturating_sub(1);
        return;
    }
    if plan.shift_x != 0.0 || plan.shift_y != 0.0 {
        q.translate_geometry(plan.shift_x, plan.shift_y);
    }
    if *layer_depth > 0 {
        shift_open_clip(&mut q.clip, plan.shift_x, plan.shift_y);
    } else if plan.clip_changed {
        patch_instance_clip(
            q,
            plan.old_outer_paint_clip,
            plan.outer_paint_clip,
            (plan.flags & INNER_CLIP) != 0,
            plan.shift_x,
            plan.shift_y,
        );
    } else if (plan.flags & INNER_CLIP) != 0 {
        shift_outer_or_inner_clip(&mut q.clip, plan.outer_paint_clip, plan.shift_x, plan.shift_y);
    }
    if kind == KIND_LAYER {
        *layer_depth += 1;
    }
}

/// Translates every finite (`|edge| < OPEN_EDGE`) clip edge by `(shift_x, shift_y)`.
#[inline(always)]
fn shift_open_clip(clip: &mut [f32; 4], shift_x: f32, shift_y: f32) {
    if shift_x != 0.0 {
        if clip[0].abs() < OPEN_EDGE { clip[0] += shift_x; }
        if clip[2].abs() < OPEN_EDGE { clip[2] += shift_x; }
    }
    if shift_y != 0.0 {
        if clip[1].abs() < OPEN_EDGE { clip[1] += shift_y; }
        if clip[3].abs() < OPEN_EDGE { clip[3] += shift_y; }
    }
}

/// Translates every finite clip edge that differs from the stationary `outer` clip.
#[inline(always)]
fn shift_outer_or_inner_clip(clip: &mut [f32; 4], outer: [f32; 4], shift_x: f32, shift_y: f32) {
    if shift_x != 0.0 {
        if clip[0] != outer[0] && clip[0].abs() < OPEN_EDGE { clip[0] += shift_x; }
        if clip[2] != outer[2] && clip[2].abs() < OPEN_EDGE { clip[2] += shift_x; }
    }
    if shift_y != 0.0 {
        if clip[1] != outer[1] && clip[1].abs() < OPEN_EDGE { clip[1] += shift_y; }
        if clip[3] != outer[3] && clip[3].abs() < OPEN_EDGE { clip[3] += shift_y; }
    }
}

/// Shifts a contiguous subtree instance slice in place.
#[inline]
pub(super) fn shift_instances(instances: &mut [Instance], plan: &ShiftPlan) {
    let mut layer_depth = 0u32;
    for q in instances {
        shift_instance_at_depth(q, plan, &mut layer_depth);
    }
    debug_assert_eq!(layer_depth, 0, "PaintKeep::shift copied an unbalanced KIND_LAYER scope");
}

/// Translates a subtree instance slice under a stationary outer `paint_clip` (shared with
/// `CyclePaint`'s rigid `SCROLL` slot patcher).
#[inline]
pub(in crate::runtime::paint::keep) fn translate_subtree_instances(
    instances: &mut [Instance],
    outer_paint_clip: [f32; 4],
    has_inner_clip: bool,
    shift_x: f32,
    shift_y: f32,
) {
    if shift_x == 0.0 && shift_y == 0.0 {
        return;
    }
    let mut layer_depth = 0u32;
    for q in instances {
        let kind = q.params[1];
        if kind == KIND_LAYER_END {
            layer_depth = layer_depth.saturating_sub(1);
            continue;
        }
        q.translate_geometry(shift_x, shift_y);
        if layer_depth > 0 {
            shift_open_clip(&mut q.clip, shift_x, shift_y);
        } else if has_inner_clip {
            shift_outer_or_inner_clip(&mut q.clip, outer_paint_clip, shift_x, shift_y);
        }
        if kind == KIND_LAYER {
            layer_depth += 1;
        }
    }
    debug_assert_eq!(layer_depth, 0, "scroll slot translated an unbalanced KIND_LAYER scope");
}

/// Translates a subtree-internal rounded clip mask (`InhCold::rounded`) by `(shift_x, shift_y)`.
#[inline(always)]
pub(in crate::runtime::paint::keep) fn shift_rounded_mask(
    rounded: &mut Option<([f32; 4], [f32; 4])>,
    shift_x: f32,
    shift_y: f32,
) {
    if let Some((mask, _)) = rounded.as_mut() {
        if shift_x != 0.0 {
            mask[0] += shift_x;
            mask[2] += shift_x;
        }
        if shift_y != 0.0 {
            mask[1] += shift_y;
            mask[3] += shift_y;
        }
    }
}

/// Updates a visible shifted descendant's stored `clip` and `paint_clip`, preserving open
/// (`NO_CLIP`) edges inside isolated layers.
#[inline(always)]
pub(super) fn patch_visible_inh_clips(h: &mut Inh, plan: &ShiftPlan, has_clip: bool) {
    if plan.clip_changed {
        patch_inh_clips(
            &mut h.clip,
            &mut h.paint_clip,
            plan.old_outer_clip,
            plan.outer_clip,
            plan.old_outer_paint_clip,
            plan.outer_paint_clip,
            has_clip,
            plan.shift_x,
            plan.shift_y,
        );
    } else {
        shift_outer_or_inner_clip(&mut h.clip, plan.outer_clip, plan.shift_x, plan.shift_y);
        shift_outer_or_inner_clip(&mut h.paint_clip, plan.outer_paint_clip, plan.shift_x, plan.shift_y);
    }
}

/// Debug check: compares freshly painted instances byte-for-byte against shifted kept instances
/// without allocating a temporary `Vec`.
pub(super) fn instances_match_shifted(painted: &[Instance], kept: &[Instance], plan: &ShiftPlan) -> bool {
    if painted.len() != kept.len() {
        return false;
    }
    let bytes = bytemuck::cast_slice::<Instance, u8>;
    let mut layer_depth = 0u32;
    let ok = painted.iter().zip(kept).all(|(p, q)| {
        let mut expected = *q;
        shift_instance_at_depth(&mut expected, plan, &mut layer_depth);
        bytes(std::slice::from_ref(p)) == bytes(std::slice::from_ref(&expected))
    });
    ok && layer_depth == 0
}

/// Debug check: verifies translated `El::hit()` overlay hit rectangles match fresh paint.
pub(super) fn overlay_hits_differ(now: &[[f32; 4]], was: &[[f32; 4]], plan: &ShiftPlan, pow2: bool) -> bool {
    now.len() != was.len()
        || now.iter().zip(was).any(|(&r1, &r2)| !near_rect(r1, shift_hit(r2, plan), r2, pow2))
}

/// Debug check: verifies subtree-internal `InhCold::rounded` masks shifted bit-for-bit.
pub(super) fn visible_rounded_differ(
    now_inh: &[Inh],
    now_cold: &[InhCold],
    prev_inh: &[Inh],
    prev_cold: &[InhCold],
    shift_x: f32,
    shift_y: f32,
) -> bool {
    let get = |h: &Inh, table: &[InhCold]| {
        h.cold.checked_sub(1).and_then(|c| table.get(c as usize)).and_then(|c| c.rounded)
    };
    now_inh.iter().zip(prev_inh).any(|(cur, was)| {
        let mut expected = get(was, prev_cold);
        shift_rounded_mask(&mut expected, shift_x, shift_y);
        match (get(cur, now_cold), expected) {
            (None, None) => false,
            (Some((cm, cr)), Some((em, er))) => {
                cm.map(f32::to_bits) != em.map(f32::to_bits)
                    || cr.map(f32::to_bits) != er.map(f32::to_bits)
            }
            _ => true,
        }
    })
}

/// True when any edge in `clip` is an open `NO_CLIP` sentinel (`|edge| >= OPEN_EDGE`).
#[inline(always)]
pub(super) fn has_open_edge(clip: [f32; 4]) -> bool {
    clip.iter().any(|e| e.abs() >= OPEN_EDGE)
}

/// Also exposes `shift_outer_or_inner_clip` to `cycle/scroll.rs` for `inh_scratch` patching.
#[inline(always)]
pub(in crate::runtime::paint::keep) fn shift_clip_against_outer(
    clip: &mut [f32; 4],
    outer: [f32; 4],
    shift_x: f32,
    shift_y: f32,
) {
    shift_outer_or_inner_clip(clip, outer, shift_x, shift_y);
}