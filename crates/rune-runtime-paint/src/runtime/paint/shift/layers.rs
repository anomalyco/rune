//! Layer-depth instance shifting, rounded-clip mask translation, layer-aware `Inh` clip patching,
//! and overlay-hit verification helpers split from `shift.rs` so `PaintKeep::shift` stays compact
//! and shares identical rules with `loop_step` rigid scroll patching.

use crate::render::{Instance, Kind};
#[cfg(debug_assertions)]
use crate::runtime::paint::inh::{Inh, InhCold};
#[cfg(debug_assertions)]
use crate::runtime::paint::keep::PaintRec;

use super::super::reclip::{OPEN_EDGE, patch_inh_clips, patch_instance_clip};
#[cfg(debug_assertions)]
use super::super::reclip::near_rect;
use super::{INNER_CLIP, ShiftPlan};
#[cfg(debug_assertions)]
use super::{INNER_HOVER, SELF_LAYER, ShiftMode, ShiftRec, shift_hit};

/// True when a `KIND_LAYER` record carries only translation-invariant unblurred scope metadata
/// (no layer blur, no cache key, no element shader, upright, and no circular cutout hole).
#[inline(always)]
#[doc(hidden)] pub fn shift_layer_ok(q: &Instance) -> bool {
    q.params[2] == 0.0 && q.params[3] == 0.0 && q.border[1] == 0.0 && q.radii == [0.0; 4]
}

/// True for a zero-extent, empty-clip `Kind::Rect` placeholder emitted by
/// `shape::push_hidden_instance` (`Shape::hidden` / `fixed_arity`). Its `rect[0..2]` tracks the
/// shape origin and still translates, while its sentinel `clip: [0.0; 4]` stays zeroed on every
/// fresh paint so `pixel_bounds` remains `[0; 4]` and must never be shifted or reclipped.
#[inline(always)]
#[doc(hidden)] pub fn is_hidden_shape_slot(q: &Instance, kind: Option<Kind>) -> bool {
    q.rect[2] == 0.0
        && q.rect[3] == 0.0
        && kind == Some(Kind::Rect)
        && q.clip.map(f32::to_bits) == [0; 4]
}

/// Shifts a single instance while tracking nested isolated `KIND_LAYER` / `KIND_LAYER_END` scope
/// depth so sentinel `KIND_LAYER_END` records stay zeroed, `NO_CLIP` edges inside inner layers
/// remain open, hidden shape placeholders keep their zero clip, and finite inner clips shift
/// alongside geometry.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn shift_instance_at_depth(q: &mut Instance, plan: &ShiftPlan, layer_depth: &mut u32) {
    let kind = q.kind();
    if kind == Some(Kind::LayerEnd) {
        *layer_depth = layer_depth.saturating_sub(1);
        return;
    }
    if plan.shift_x != 0.0 || plan.shift_y != 0.0 {
        q.translate_geometry(plan.shift_x, plan.shift_y);
    }
    if *layer_depth > 0 {
        if !is_hidden_shape_slot(q, kind) {
            shift_open_clip(&mut q.clip, plan.shift_x, plan.shift_y);
        }
    } else if plan.clip_changed {
        if !is_hidden_shape_slot(q, kind) {
            patch_instance_clip(
                q,
                plan.old_outer_paint_clip,
                plan.outer_paint_clip,
                (plan.flags & INNER_CLIP) != 0,
                plan.shift_x,
                plan.shift_y,
            );
        }
    } else if (plan.flags & INNER_CLIP) != 0 && !is_hidden_shape_slot(q, kind) {
        shift_outer_or_inner_clip(&mut q.clip, plan.outer_paint_clip, plan.shift_x, plan.shift_y);
    }
    if kind == Some(Kind::Layer) {
        *layer_depth += 1;
    }
}

/// Translates every finite (`|edge| < OPEN_EDGE`) clip edge by `(shift_x, shift_y)`.
#[inline(always)]
#[doc(hidden)] pub fn shift_open_clip(clip: &mut [f32; 4], shift_x: f32, shift_y: f32) {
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

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static SHIFT_INSTANCES_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_shift_instances_calls() {
    SHIFT_INSTANCES_CALLS.with(|c| c.set(0));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn shift_instances_calls() -> usize {
    SHIFT_INSTANCES_CALLS.with(std::cell::Cell::get)
}

/// Shifts a contiguous subtree instance slice in place.
#[inline]
#[doc(hidden)] pub fn shift_instances(instances: &mut [Instance], plan: &ShiftPlan) {
    #[cfg(any(test, feature = "test-helpers"))]
    SHIFT_INSTANCES_CALLS.with(|c| c.set(c.get().saturating_add(1)));
    let mut layer_depth = 0u32;
    for q in instances {
        shift_instance_at_depth(q, plan, &mut layer_depth);
    }
    debug_assert_eq!(layer_depth, 0, "PaintKeep::shift copied an unbalanced KIND_LAYER scope");
}

/// Translates a subtree instance slice under a stationary outer `paint_clip` (shared with
/// `CyclePaint`'s rigid `SCROLL` slot patcher).
#[inline]
#[doc(hidden)] pub fn translate_subtree_instances(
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
        let kind = q.kind();
        if kind == Some(Kind::LayerEnd) {
            layer_depth = layer_depth.saturating_sub(1);
            continue;
        }
        q.translate_geometry(shift_x, shift_y);
        if layer_depth > 0 {
            if !is_hidden_shape_slot(q, kind) {
                shift_open_clip(&mut q.clip, shift_x, shift_y);
            }
        } else if has_inner_clip && !is_hidden_shape_slot(q, kind) {
            shift_outer_or_inner_clip(&mut q.clip, outer_paint_clip, shift_x, shift_y);
        }
        if kind == Some(Kind::Layer) {
            layer_depth += 1;
        }
    }
    debug_assert_eq!(layer_depth, 0, "scroll slot translated an unbalanced KIND_LAYER scope");
}

/// Translates a subtree-internal rounded clip mask (`InhCold::rounded`) by `(shift_x, shift_y)`.
#[inline(always)]
#[doc(hidden)] pub fn shift_rounded_mask(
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

/// Updates a visible shifted descendant's stored `clip` and `paint_clip`. When `in_layer` is true
/// (at or inside a node that opened an isolated `KIND_LAYER` within this shifted subtree),
/// `paint_clip` was reset to `NO_CLIP` on layer open and never references the outer paint clip
/// (callers reject [`rounded_layer_keeps_outer_mask`]), so every finite edge shifts
/// unconditionally via `shift_open_clip`.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn patch_visible_inh_clips(
    clip: &mut [f32; 4],
    paint_clip: &mut [f32; 4],
    plan: &ShiftPlan,
    has_clip: bool,
    in_layer: bool,
) {
    if in_layer {
        if plan.clip_changed {
            for e in 0..4 {
                if clip[e].to_bits() == plan.old_outer_clip[e].to_bits() {
                    clip[e] = plan.outer_clip[e];
                } else if has_clip && clip[e].abs() < OPEN_EDGE {
                    clip[e] += if e % 2 == 0 { plan.shift_x } else { plan.shift_y };
                }
            }
        } else {
            shift_outer_or_inner_clip(clip, plan.outer_clip, plan.shift_x, plan.shift_y);
        }
        shift_open_clip(paint_clip, plan.shift_x, plan.shift_y);
    } else if plan.clip_changed {
        patch_inh_clips(
            clip,
            paint_clip,
            plan.old_outer_clip,
            plan.outer_clip,
            plan.old_outer_paint_clip,
            plan.outer_paint_clip,
            has_clip,
            plan.shift_x,
            plan.shift_y,
        );
    } else {
        shift_outer_or_inner_clip(clip, plan.outer_clip, plan.shift_x, plan.shift_y);
        shift_outer_or_inner_clip(paint_clip, plan.outer_paint_clip, plan.shift_x, plan.shift_y);
    }
}

/// Debug check: verifies every visible shifted descendant's `clip` and `paint_clip` match
/// `patch_visible_inh_clips` with isolated-layer nesting tracked via `SELF_LAYER`.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn visible_inh_clips_differ(
    now: (&[Inh], &[([f32; 4], [f32; 4])], &[InhCold]),
    prev: (&[Inh], &[([f32; 4], [f32; 4])], &[InhCold]),
    prev_recs: &[PaintRec],
    prev_shift: &[ShiftRec],
    _o: usize,
    plan: &ShiftPlan,
) -> bool {
    let has_clip = (plan.flags & INNER_CLIP) != 0;
    let mut layer_end = 0usize;
    for (d, (cur, was)) in now.0.iter().zip(prev.0).enumerate() {
        if (prev_shift[d].flags & SELF_LAYER) != 0 {
            layer_end = layer_end.max(d + prev_recs[d].subtree_len as usize);
        }
        let (mut exp_c, mut exp_pc) = crate::runtime::paint::inh::resolve_inh_clips(was, prev.1, prev.2);
        patch_visible_inh_clips(&mut exp_c, &mut exp_pc, plan, has_clip, d < layer_end);
        let (cur_c, cur_pc) = crate::runtime::paint::inh::resolve_inh_clips(cur, now.1, now.2);
        if exp_c.map(f32::to_bits) != cur_c.map(f32::to_bits)
            || exp_pc.map(f32::to_bits) != cur_pc.map(f32::to_bits)
        {
            return true;
        }
    }
    false
}

/// Debug check: compares freshly painted instances byte-for-byte against shifted kept instances
/// without allocating a temporary `Vec`.
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn instances_match_shifted(painted: &[Instance], kept: &[Instance], plan: &ShiftPlan) -> bool {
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
#[cfg(debug_assertions)]
#[doc(hidden)] pub fn overlay_hits_differ(now: &[[f32; 4]], was: &[[f32; 4]], plan: &ShiftPlan, pow2: bool) -> bool {
    now.len() != was.len()
        || now.iter().zip(was).any(|(&r1, &r2)| !near_rect(r1, shift_hit(r2, plan), r2, pow2))
}

/// Debug check: verifies subtree-internal `InhCold::rounded` masks shifted bit-for-bit while
/// stationary ancestor rounded masks outside inner `clip_radius` / `clip_corners` scopes stayed put.
#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn visible_rounded_differ(
    tree: &crate::runtime::types::TreeState,
    r: usize,
    now_inh: &[Inh],
    now_cold: &[InhCold],
    prev_inh: &[Inh],
    prev_cold: &[InhCold],
    prev_recs: &[PaintRec],
    _o: usize,
    plan: &ShiftPlan,
) -> bool {
    let get = |h: &Inh, table: &[InhCold]| {
        h.cold.checked_sub(1).and_then(|c| table.get(c as usize)).and_then(|c| c.rounded)
    };
    let mut round_end = 0usize;
    for (d, (cur, was)) in now_inh.iter().zip(prev_inh).enumerate() {
        let nv = &tree.node(r + d).vis;
        if nv.clip_radius.is_some() || nv.clip_corners.is_some() {
            round_end = round_end.max(d + prev_recs[d].subtree_len as usize);
        }
        let mut expected = get(was, prev_cold);
        if plan.moving.rounded_changed {
            super::moving_inh::move_rounded_mask(&mut expected, plan.moving.old_rounded, plan.moving.outer_rounded, plan.shift_x, plan.shift_y);
        } else if d < round_end {
            shift_rounded_mask(&mut expected, plan.shift_x, plan.shift_y);
        }
        let differs = match (get(cur, now_cold), expected) {
            (None, None) => false,
            (Some((cm, cr)), Some((em, er))) => {
                cm.map(f32::to_bits) != em.map(f32::to_bits)
                    || cr.map(f32::to_bits) != er.map(f32::to_bits)
            }
            _ => true,
        };
        if differs {
            return true;
        }
    }
    false
}

/// Debug check: verifies shifted descendants' `InhCold::group_rect`, `fade_origin`,
/// `paint_fade_origin`, `snap_steady`, `snap_contain`, and offscreen `rounded` match
/// what `copy_shifted` produces.
#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn shifted_inh_cold_differ(
    tree: &crate::runtime::types::TreeState,
    r: usize,
    (now_inh, now_cold): (&[Inh], &[InhCold]),
    (prev_inh, prev_cold): (&[Inh], &[InhCold]),
    prev_recs: &[PaintRec],
    _o: usize,
    s: f32,
    plan: &ShiftPlan,
    pow2: bool,
) -> bool {
    fn cold_of<'a>(h: &Inh, table: &'a [InhCold]) -> &'a InhCold {
        h.cold.checked_sub(1).and_then(|c| table.get(c as usize)).unwrap_or(&InhCold::DEFAULT)
    }
    let check_group = (plan.flags & INNER_HOVER) != 0 || plan.group_rect_moved;
    let check_off_round = plan.mode == ShiftMode::Offscreen;
    let has_self_contain = (plan.contain & super::contain::CONTAIN_SELF) != 0;
    let scale_pow2 = super::is_pow2_scale(s);
    let mut self_contain_end = 0usize;
    for (d, (cur, was)) in now_inh.iter().zip(prev_inh).enumerate() {
        if has_self_contain
            && tree.node(r + d).vis.cold.get().and_then(|vc| vc.paint_contain)
                == Some(crate::el::PaintContain::SelfOrigin)
        {
            self_contain_end = self_contain_end.max(d + prev_recs[d].subtree_len as usize);
        }
        let cc = cold_of(cur, now_cold);
        let wc = cold_of(was, prev_cold);
        let shift_contain_x = plan.ddx != 0.0 && (plan.contain_x_shifted || d < self_contain_end);
        let exp_steady_x = if shift_contain_x { super::shift_offset(wc.snap_steady[0], plan.ddx, s, scale_pow2) } else { wc.snap_steady[0] };
        let exp_contain_x = if shift_contain_x { super::shift_offset(wc.snap_contain[0], plan.ddx, s, scale_pow2) } else { wc.snap_contain[0] };
        if cc.snap_steady[0].to_bits() != exp_steady_x.to_bits()
            || cc.snap_steady[1].to_bits() != wc.snap_steady[1].to_bits()
            || cc.snap_contain[0].to_bits() != exp_contain_x.to_bits()
            || cc.snap_contain[1].to_bits() != wc.snap_contain[1].to_bits()
            || cc.snap_shift_int != wc.snap_shift_int.saturating_sub(plan.snap_shift_int_delta)
        {
            return true;
        }
        let exp_gb = if plan.growth_bottom_changed { plan.outer_growth_bottom } else { wc.growth_bottom };
        if !super::contain::opt_f32_bits_eq(cc.growth_bottom, exp_gb) {
            return true;
        }
        let (exp_fo, exp_pfo) = if plan.fade_origin_changed {
            (
                std::array::from_fn(|e| if wc.fade[e] != 0.0 { plan.outer_fade_origin[e] } else { wc.fade_origin[e] }),
                std::array::from_fn(|e| if wc.paint_fade[e] != 0.0 { plan.outer_paint_fade_origin[e] } else { wc.paint_fade_origin[e] }),
            )
        } else {
            (wc.fade_origin, wc.paint_fade_origin)
        };
        if cc.fade_origin.map(f32::to_bits) != exp_fo.map(f32::to_bits)
            || cc.paint_fade_origin.map(f32::to_bits) != exp_pfo.map(f32::to_bits)
        {
            return true;
        }
        if check_group {
            let n = tree.node(r + d);
            let hover_owner = n.vis.tracks_hover_paint() || n.vis_flags.hover_group();
            let exp_gr = if hover_owner {
                shift_hit(wc.group_rect, plan)
            } else if d == 0 {
                plan.outer_group_rect
            } else {
                let p = n.parent().unwrap() - r;
                cold_of(&now_inh[p], now_cold).group_rect
            };
            let gr_ok = cc.group_rect.map(f32::to_bits) == exp_gr.map(f32::to_bits)
                || (hover_owner && near_rect(cc.group_rect, exp_gr, wc.group_rect, pow2));
            if !gr_ok {
                return true;
            }
        } else if cc.group_rect.map(f32::to_bits) != wc.group_rect.map(f32::to_bits) {
            return true;
        }
        if check_off_round {
            let mut exp_r = wc.rounded;
            if plan.moving.rounded_changed {
                super::moving_inh::move_rounded_mask(&mut exp_r, plan.moving.old_rounded, plan.moving.outer_rounded, plan.shift_x, plan.shift_y);
            }
            if !super::moving_inh::rounded_bits_eq(cc.rounded, exp_r) {
                return true;
            }
        }
    }
    false
}

/// True when a `HAS_LAYER` subtree enters under an inherited rounded mask that can stay active
/// inside a `Kind::Layer` opened by `open_rounded_clip_layers_cold` — either because an inner clip
/// can split it, or because the entering `paint_clip` already cuts `mask`
/// (`intersect(paint_clip, mask) != mask`). That wrapper layer resets `clip` to `NO_CLIP` and then
/// re-applies the stationary ancestor `mask` inside the layer, so `shift_open_clip` would wrongly
/// translate the ancestor's finite clip edges.
#[inline]
#[doc(hidden)] pub fn rounded_layer_keeps_outer_mask(
    flags: u16,
    rounded: Option<([f32; 4], [f32; 4])>,
    paint_clip: [f32; 4],
) -> bool {
    (flags & super::HAS_LAYER) != 0
        && rounded.is_some_and(|(mask, _)| {
            (flags & INNER_CLIP) != 0 || crate::runtime::rect::intersect(paint_clip, mask) != mask
        })
}

/// True when an offscreen `INNER_CLIP` subtree enters under a rounded ancestor mask whose
/// intersection with the subtree's clip can flip between empty and non-empty (or open a wrapper
/// layer in `open_rounded_clip_layers_cold`), changing `InhCold::rounded` even while the subtree
/// stays outside the viewport.
#[inline]
#[doc(hidden)] pub fn offscreen_inner_clip_hits_rounded(
    sr: super::ShiftRec,
    rounded: Option<([f32; 4], [f32; 4])>,
    old_vis_clip: [f32; 4],
    new_vis_clip: [f32; 4],
    ddx_px: f32,
    ddy_px: f32,
) -> bool {
    if (sr.flags & INNER_CLIP) == 0 {
        return false;
    }
    let Some((mask, _)) = rounded else { return false };
    let pad = 3.0;
    let b = sr.bounds;
    let outside = |vc: [f32; 4], dx: f32, dy: f32| {
        let m = crate::runtime::rect::intersect(vc, mask);
        !(m[2] > m[0] && m[3] > m[1])
            || b[2] + dx < m[0] - pad
            || b[0] + dx > m[2] + pad
            || b[3] + dy < m[1] - pad
            || b[1] + dy > m[3] + pad
    };
    !(outside(old_vis_clip, 0.0, 0.0) && outside(new_vis_clip, ddx_px, ddy_px))
}
/// True when any edge in `clip` is an open `NO_CLIP` sentinel (`|edge| >= OPEN_EDGE`).
#[inline(always)]
#[doc(hidden)] pub fn has_open_edge(clip: [f32; 4]) -> bool {
    clip.iter().any(|e| e.abs() >= OPEN_EDGE)
}

/// Exposes `shift_outer_or_inner_clip` to `cycle/scroll.rs` for `inh_scratch` patching.
#[inline(always)]
#[doc(hidden)] pub fn shift_clip_against_outer(
    clip: &mut [f32; 4],
    outer: [f32; 4],
    shift_x: f32,
    shift_y: f32,
) {
    shift_outer_or_inner_clip(clip, outer, shift_x, shift_y);
}
