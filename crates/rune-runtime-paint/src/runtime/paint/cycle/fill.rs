//! In-place `loop_step` and `try_patch_quiet_loops` patching for active `P_FILL` tracks on
//! plain single-rect leaf nodes (both committed `El::fill` color springs/tweens and smoothed
//! `El::live_fill` springs, keeping any matching `PaintKeep::direct_fill_slots` entry in sync).
//!
//! Packing matches `content/live_fill.rs` and `build/primitives.rs` bit-for-bit via
//! `blend::flat_base(color, srgb, !opaque).map(|ch| ch * o)`. Any opacity-class transition
//! (`opaque <-> translucent`), cull-threshold crossing (`<= 0.0005`), or host dot-cycle overlap
//! fails closed to an ordinary `build()`. Active `Rewind` recording stays eligible because
//! `Rewind` records `(x, y, w, h, opacity)` only and never fill color.

use crate::live::Property;
use crate::render::Kind;
use crate::runtime::motion::props::{P_FILL, P_HOVER, P_HOVER_C, P_PRESS, P_PRESS_C};
use crate::runtime::paint::content::shape_patch;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::super::SCAN_DYNAMIC_EXCL;
use super::super::scan::{dynamic_ok, static_ok_ignoring_live};
use super::fast::invalidate_keep_chain;
use super::*;

#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct FillTrackSlot {
    #[doc(hidden)]
    pub node: usize,
    #[doc(hidden)]
    pub node_id: NodeId,
    #[doc(hidden)]
    pub at: usize,
    rect: [f32; 4],
    o: f32,
    srgb: bool,
    was_opaque: bool,
    dirty_since_build: bool,
    pub(super) invalidated_keep: bool,
}

impl FillTrackSlot {
    #[inline]
    pub(super) fn holds(&self, instances: &[Instance]) -> bool {
        instances.get(self.at).is_some_and(|q| {
            q.rect == self.rect
                && q.kind() == Some(Kind::Rect)
                && q.params[0] == 0.0
                && q.params[2] == 0.0
                && q.params[3].to_bits() == self.o.to_bits()
        })
    }

    #[inline]
    pub(super) fn plan_color(&self, color: Color, srgb: bool) -> Option<[f32; 4]> {
        if self.srgb != srgb {
            return None;
        }
        let new_opaque = color.a * self.o >= 1.0;
        if new_opaque != self.was_opaque {
            return None;
        }
        let new_fill = blend::flat_base(color, srgb, !new_opaque).map(|ch| ch * self.o);
        (new_fill[3] > 0.0005 && new_fill.iter().all(|ch| ch.is_finite())).then_some(new_fill)
    }

    #[inline]
    pub(super) fn overlaps_host_dots(&self, rt: &RuntimeCore) -> bool {
        let host_dots = rt.paint.host_dot_cycles();
        let host_carets = rt.paint.host_carets();
        if host_dots.is_empty() && host_carets.is_empty() {
            return false;
        }
        rt.instances.get(self.at).is_none_or(|q| {
            shape_patch::slice_overlaps_host_dot_cycles(std::slice::from_ref(q), host_dots)
                || shape_patch::slice_overlaps_host_carets(std::slice::from_ref(q), host_carets)
        })
    }
}

fn ancestors_plain(rt: &RuntimeCore, parent: Option<usize>) -> bool {
    let store = rt.scene.store();
    let has_dissolve = rt.tree.has_dissolve;
    let mut cur = parent;
    while let Some(p) = cur {
        let Some(an) = rt.tree.get_node(p) else {
            return false;
        };
        if (has_dissolve && rt.paint.dissolve_scratch.get(p).copied().unwrap_or(false))
            || an.looping.is_some()
            || an.vis_flags.cache()
            || an.vis.opacity < 1.0
            || an.vis.layer_opacity < 1.0
            || an.vis.group_opacity.is_some()
            || an.group_fade()
            || an.vis.effect.is_some()
            || an.vis.backdrop_blur > 0.0
            || !an.vis.blend_mode().is_normal()
            || !an.vis.layer_filter().is_linear()
            || an.vis.layer_mips()
            || !an.vis.cutouts.is_empty()
            || an.vis.cold.get().is_some_and(|vc| {
                vc.shader.is_some()
                    || vc.mask.is_some()
                    || vc.motion_blur.is_some()
                    || (vc.brightness - 1.0).abs() > 1e-6
                    || vc.color_matrix.is_some()
            })
            || store.is_node_animating(an.id)
            || an.live.iter().any(|b| {
                matches!(
                    b.property,
                    Property::Opacity
                        | Property::Blur
                        | Property::Offset
                        | Property::Scale
                        | Property::Rotation
                        | Property::RotateX
                        | Property::RotateY
                        | Property::Rect
                        | Property::Width
                        | Property::Height
                        | Property::WidthFrac
                        | Property::HeightFrac
                )
            })
        {
            return false;
        }
        cur = an.parent();
    }
    true
}

fn node_is_plain_fill_leaf(rt: &RuntimeCore, n: &Node, node_id: NodeId) -> bool {
    let store = rt.scene.store();
    n.vis.border_width() == 0.0
        && n.vis.border_dash.is_none()
        && n.vis.outline.is_none()
        && n.vis.effect.is_none()
        && n.vis.backdrop_blur == 0.0
        && n.vis.blend_mode().is_normal()
        && n.vis.layer_filter().is_linear()
        && !n.vis.layer_mips()
        && n.vis.cutouts.is_empty()
        && n.vis.gradient.is_none()
        && n.vis.radial.is_none()
        && !n.vis.has_surface()
        && n.vis.pixels.is_none()
        && n.vis.icon.is_none()
        && n.vis.grid.is_none()
        && !n.vis.has_shape()
        && n.text().is_none()
        && n.input.is_none()
        && n.vis.slant == 0.0
        && n.vis.shadows.is_empty()
        && n.vis.layer_opacity >= 1.0
        && n.vis.paint_alpha == 1.0
        && n.vis.hover_fill.is_none()
        && n.vis.press_fill.is_none()
        && n.vis.hover().a == 0.0
        && n.vis.press().a == 0.0
        && n.vis.group_opacity.is_none()
        && !n.group_fade()
        && n.vis.cold.get().is_none_or(|vc| {
            vc.shader.is_none()
                && vc.mask.is_none()
                && vc.motion_blur.is_none()
                && vc.dot_cycle.is_none()
                && vc.group_fill.is_none()
                && vc.web_image.is_none()
                && (vc.brightness - 1.0).abs() <= 1e-6
                && vc.color_matrix.is_none()
                && vc.ignores_invert_colors.is_none()
                && !vc.hairline
                && vc.growth_card.is_none()
                && vc.affine.is_none()
                && vc.transform_3d.is_none()
                && vc.rotate_x == 0.0
                && vc.rotate_y == 0.0
        })
        && n.focus.get().is_none_or(|f| {
            f.fill.is_none()
                && f.highlight.is_none()
                && f.border.is_none()
                && f.ring.is_none()
                && f.ring_for.is_none()
        })
        && n.material.is_none()
        && n.native_view.is_none()
        && n.looping.is_none()
        && !n.vis_flags.raise()
        && n.above.is_none()
        && n.matched.is_none()
        && !store.is_animating(node_id, P_HOVER)
        && !store.is_animating(node_id, P_PRESS)
        && !store.is_animating(node_id, P_HOVER_C)
        && !store.is_animating(node_id, P_PRESS_C)
        && n.live
            .iter()
            .all(|b| b.property == Property::Fill && !b.is_tween())
}

pub(super) fn record_slots(rt: &mut RuntimeCore) {
    if rt.paint.is_snapshot()
        || rt.reduced_motion
        || !rt.motion.flying.is_empty()
        || !rt.scene.exiting().is_empty()
        || rt
            .paint
            .fast
            .get()
            .is_some_and(|fast| fast.isolated_scale_ratio.is_some())
        || rt.scene.store().active_len() == 0
    {
        return;
    }
    let Some(k) = rt.paint.keep.get() else {
        return;
    };
    if !k.recording || k.in_lifted || k.cycles.has_open_cycle() {
        return;
    }
    if !rt.scene.store().active().any(|(_, pid)| pid == P_FILL.id) {
        return;
    }
    let srgb = rt.paint.srgb_blend;
    let app_root = rt.app_root();
    let inst_len = rt.instances.len();
    let mut recorded = std::mem::take(&mut rt.paint.keep.or_insert().cycles.fill_slots);
    recorded.clear();
    let k = rt.paint.keep.or_init();
    for (node_id, pid) in rt.scene.store().active() {
        if pid != P_FILL.id {
            continue;
        }
        let Some(&i) = rt.tree.node_index.get(&node_id) else {
            continue;
        };
        if recorded.iter().any(|fs: &FillTrackSlot| fs.node_id == node_id) {
            continue;
        }
        if i == app_root
            || !rt.paint.seen.get(i).copied().unwrap_or(false)
            || !rt.is_unlifted_shape_leaf(i)
            || (rt.tree.has_dissolve && rt.paint.dissolve_scratch.get(i).copied().unwrap_or(false))
        {
            continue;
        }
        let Some(n) = rt.tree.get_node(i).filter(|n| n.id == node_id) else {
            continue;
        };
        let store = rt.scene.store();
        if !store.is_animating(node_id, P_FILL)
            || store.active().filter(|&(id, _)| id == node_id).count() != 1
        {
            continue;
        }
        let scan_flags = k.scan_flags.get(i).copied().unwrap_or(0);
        if (scan_flags & SCAN_DYNAMIC_EXCL) != 0
            || rt.subtree_exiting(i)
            || !static_ok_ignoring_live(n)
            || !dynamic_ok(rt, i, scan_flags)
            || !node_is_plain_fill_leaf(rt, n, node_id)
            || !ancestors_plain(rt, n.parent())
        {
            continue;
        }
        if rt.scene.exact_rest(node_id).is_some()
            || !rt.scene.presented(node_id).is_some_and(|p| {
                p.phase == rune_motion::Phase::Present
                    && p.blur == 0.0
                    && p.mask.is_none()
                    && p.transform.rotate == 0.0
                    && p.transform.scale.x == 1.0
                    && p.transform.scale.y == 1.0
            })
        {
            continue;
        }
        let Some(rec) = k.recs.get(i) else {
            continue;
        };
        let rec_inst = rec.inst(&k.rec_extras);
        if rec.id != node_id
            || rec.end as usize != i + 1
            || rec.capture_slot() != 0
            || rec.has_marker()
            || rec.epoch != n.epoch
            || rec_inst[1].saturating_sub(rec_inst[0]) != 1
        {
            continue;
        }
        let Some(inh) = rt.paint.inh_scratch.get(i).copied() else {
            continue;
        };
        let im = rt.paint.inh_mod_of(&inh);
        let ic = rt.paint.inh_cold_of(&inh);
        let in_cached_subtree = rt.tree.has_cache
            && rt
                .paint
                .cache_inside_scratch
                .get(i)
                .copied()
                .unwrap_or(true);
        if inh.in_cache()
            || inh.skip_paint()
            || inh.anchor_hidden()
            || in_cached_subtree
            || im.turn != 0
            || ic.blur != 0.0
            || (ic.brightness - 1.0).abs() > 1e-6
            || ic.color_matrix.is_some()
            || ic.smart_invert_exempt
            || ic.snap_layer != 0
            || ic.cover != [0.0; 2]
            || ic.fade != [0.0; 4]
            || ic.paint_fade != [0.0; 4]
        {
            continue;
        }
        let abs_idx = rec_inst[0] as usize;
        if abs_idx >= inst_len || recorded.iter().any(|fs: &FillTrackSlot| fs.at == abs_idx) {
            continue;
        }
        let wrapped_in_layer = abs_idx
            .checked_sub(1)
            .and_then(|p| rt.instances.get(p))
            .is_some_and(|q| q.kind() == Some(Kind::Layer))
            && rt
                .instances
                .get(abs_idx + 1)
                .is_some_and(|q| q.kind() == Some(Kind::LayerEnd));
        if wrapped_in_layer {
            continue;
        }
        let q = &rt.instances[abs_idx];
        let o = q.params[3];
        if q.kind() != Some(Kind::Rect)
            || q.params[0] != 0.0
            || q.params[2] != 0.0
            || !(o > 0.001 && o <= 1.0 && o.is_finite())
            || o.to_bits() != im.paint_opacity.to_bits()
            || q.fill[3] <= 0.0005
            || !q.fill.iter().all(|ch| ch.is_finite())
        {
            continue;
        }
        let resolved_fill = rt.color(node_id, P_FILL, n.vis.fill);
        let was_opaque = resolved_fill.a * o >= 1.0;
        let expected_fill = blend::flat_base(resolved_fill, srgb, !was_opaque).map(|ch| ch * o);
        if q.fill.map(f32::to_bits) != expected_fill.map(f32::to_bits) {
            continue;
        }
        recorded.push(FillTrackSlot {
            node: i,
            node_id,
            at: abs_idx,
            rect: q.rect,
            o,
            srgb,
            was_opaque,
            dirty_since_build: false,
            invalidated_keep: false,
        });
    }
    rt.paint.keep.or_insert().cycles.fill_slots = recorded;
}

pub(super) fn apply_single(
    rt: &mut RuntimeCore,
    idx: usize,
    fill: [f32; 4],
    patched: &mut Vec<u32>,
    include_prior_dirty: bool,
) {
    let (node, node_id, changed, need_inval) = {
        let s = &mut rt.paint.keep.or_insert().cycles.fill_slots[idx];
        let q = &mut rt.instances[s.at];
        let bits = fill.map(f32::to_bits);
        let changed = q.fill.map(f32::to_bits) != bits;
        if changed {
            q.fill = fill;
            s.dirty_since_build = true;
        }
        if changed || (include_prior_dirty && s.dirty_since_build) {
            patched.push(s.at as u32);
        }
        let need_inval = !s.invalidated_keep;
        s.invalidated_keep = true;
        (s.node, s.node_id, changed, need_inval)
    };
    if changed
        && let Some(df) = rt
            .paint
            .keep
            .or_insert()
            .direct_fill_slots
            .get_mut(&node_id)
    {
        df.painted_fill_bits = fill.map(f32::to_bits);
    }
    if need_inval {
        invalidate_keep_chain(
            &rt.tree.nodes,
            &mut rt.paint.keep.or_insert().recs,
            node,
            node + 1,
        );
    }
}
