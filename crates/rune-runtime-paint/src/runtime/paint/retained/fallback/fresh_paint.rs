//! Fresh-paint fallback preparation for [`crate::El::retained_layer`] when retained slice replay
//! is rejected (fractional fallback pose with integer-baked atlas glyph masks / unboxed shapes or
//! active `pixel_snap.easing()`), baking the live pose directly through `RigidGlide` during
//! `RuntimeCore::build` instead of rounding and replaying a stale integer-snapped slice.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::{NodeId, Vec2};
use rune_paint::{Instance, Kind, pack_clip_radii, pack_fade, unpack_clip_radii, unpack_fade};

use crate::present::FallbackReason;
use crate::runtime::RuntimeCore;
use crate::runtime::paint::inh::{Inh, InhCold, add_f32_err};
use crate::runtime::paint::pixel_snap;

/// Live fallback pose baked directly into `RuntimeCore::build` when retained slice replay is
/// rejected, forcing a fresh paint with true `RigidGlide`-eased coordinates.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct BakedRetainedFallback {
    #[doc(hidden)] pub reason_override: Option<FallbackReason>,
    #[doc(hidden)] pub gliding: bool,
    #[doc(hidden)] pub scroll_delta: Vec2,
    #[doc(hidden)] pub moving: bool,
}

impl PaintRetainedFallbackFreshPaintCoreExt for RuntimeCore {
    #[inline]
    fn retained_subtree_end_exclusive(&self, root_idx: usize) -> usize {
        let n_nodes = self.tree.nodes.len();
        if root_idx >= n_nodes {
            return n_nodes;
        }
        self.paint
            .keep.or_init()
            .subtree_end_for_gen(root_idx, n_nodes, self.tree.nodes_gen())
            .filter(|&e| e > root_idx && e <= n_nodes)
            .unwrap_or_else(|| (self.tree.subtree_end(root_idx) + 1).min(n_nodes))
    }

    /// Fast pre-paint check for static subtree traits that force a retained layer onto fallback.
    fn subtree_has_static_fallback_trait(&self, root_idx: usize) -> bool {
        let root_scroll_axes = self.tree.nodes[root_idx]
            .scroll
            .map(|_| self.tree.nodes[root_idx].scroll_axes);
        let app_ime = self.edit.app_ime_composing();
        let sub_end = self.retained_subtree_end_exclusive(root_idx);
        for j in root_idx..sub_end {
            let node = &self.tree.nodes[j];
            let root_non_rect_clip = j == root_idx
                && (node.vis.clip_radius.is_some()
                    || node.vis.clip_corners.is_some()
                    || node.vis.clip.is_some_and(|f| f != [0.0; 4])
                    || self
                        .scene
                        .presented(node.id)
                        .is_some_and(|p| !p.mask.is_none() && p.mask.feather.0 != [0.0; 4]));
            let same_scroll_axis = node.scroll.is_some()
                && match root_scroll_axes {
                    Some(axes) => {
                        (axes.x() && node.scroll_axes.x()) || (axes.y() && node.scroll_axes.y())
                    }
                    None => true,
                };
            let root_certifiable_fade = j == root_idx
                && crate::runtime::paint::retained::scroll_fade::is_certifiable_root_scroll_fade(
                    node,
                );
            let blocking_scroll_fade = node.scroll_edges.fade != 0.0
                && !root_certifiable_fade
                && (j == root_idx
                    || node.scroll.is_none()
                    || same_scroll_axis
                    || node.scroll_edges.fade_style.has_blur());
            if node.vis.has_surface()
                || node.vis.slant != 0.0
                || root_non_rect_clip
                || !node.vis.cutouts.is_empty()
                || blocking_scroll_fade
                || (j > root_idx && node.vis_flags.raise())
                || (j == root_idx && node.vis_flags.cache())
                || (node.ime_cursor() && app_ime)
                || node.is_portal_surface()
                || crate::runtime::has_presented_3d(&self.scene, node)
            {
                return true;
            }
            if let Some(vc) = node.vis.cold.get()
                && (vc.backdrop_blur > 0.0
                    || vc.effect.is_some()
                    || vc.web_image.is_some()
                    || vc.affine.is_some()
                    || vc.mask.is_some()
                    || vc.shader.is_some()
                    || vc.motion_blur.is_some())
            {
                return true;
            }
            if let Some(c) = node.cold.get()
                && (c.native_view.is_some()
                    || c.material.is_some()
                    || (c.sticky.is_some() && !self.is_phase_a_sticky_top_candidate(root_idx, j))
                    || (j > root_idx && (c.above.is_some() || c.retained_layer.is_some()))
                    || c.input
                        .as_deref()
                        .is_some_and(|inp| inp.edit.preedit().is_some())
                    || c.live.iter().any(|b| {
                        matches!(
                            b.property,
                            crate::live::Property::MotionBlur
                                | crate::live::Property::MotionBlurAffine
                        )
                    }))
            {
                return true;
            }
        }
        false
    }

    /// Returns `true` when `root_idx`'s subtree contains a shape leaf whose resolved `Shape` has
    /// unshiftable operations (unboxed `Op::Rect` / `Op::RectGradient`, expanded strokes, diagram
    /// paths, or gradient meshes) that must paint fresh across fractional poses.
    fn subtree_has_unshiftable_shape(&self, root_idx: usize) -> bool {
        let sub_end = self.retained_subtree_end_exclusive(root_idx);
        for j in root_idx..sub_end {
            let Some(vc) = self.tree.nodes[j].vis.cold.get() else {
                continue;
            };
            let unshiftable = vc
                .shape
                .as_deref()
                .is_some_and(crate::el::shape_has_unshiftable_ops)
                || vc
                    .shape_builder
                    .as_deref()
                    .is_some_and(|sb| sb.cached_has_unshiftable_ops() == Some(true));
            if unshiftable {
                return true;
            }
        }
        false
    }

    /// Returns `true` when `root_idx`'s subtree contains text, grid, or unshiftable shape leaves
    /// that emit integer-baked atlas glyph masks, `origin_pt`-snapped rects, or expanded strokes.
    fn subtree_has_integer_baked_leaves(&self, root_idx: usize) -> bool {
        let sub_end = self.retained_subtree_end_exclusive(root_idx);
        for j in root_idx..sub_end {
            let node = &self.tree.nodes[j];
            if node.text().is_some()
                || node.text_spec().is_some()
                || node.vis.cold.get().is_some_and(|vc| vc.grid.is_some())
            {
                return true;
            }
        }
        self.subtree_has_unshiftable_shape(root_idx)
    }

    /// Returns `true` when `root_idx`'s subtree contains shape or grid ops that can emit
    /// non-quantized / expanded-stroke or gradient triangles whose `f32` vertices are not
    /// associative under `Instance::translate`.
    fn subtree_has_unquantized_shape_ops(&self, root_idx: usize) -> bool {
        let sub_end = self.retained_subtree_end_exclusive(root_idx);
        for j in root_idx..sub_end {
            if let Some(vc) = self.tree.nodes[j].vis.cold.get()
                && (vc.grid.is_some()
                    || vc
                        .shape
                        .as_deref()
                        .is_some_and(crate::el::shape_has_unquantized_op)
                    || vc
                        .shape_builder
                        .as_deref()
                        .is_some_and(|sb| sb.cached_has_unquantized_ops() == Some(true)))
            {
                return true;
            }
        }
        false
    }

    /// Bakes a falling-back retained layer's live pose directly into `pinh`/`pcold_buf` via
    /// `RigidGlide` before painting node `i` when retained slice replay cannot safely round or
    /// translate an integer-snapped slice (atlas masks, shapes, or active `pixel_snap.easing()`).
    #[cold]
    #[inline(never)]
    fn maybe_prepare_retained_fallback_paint_impl(
        &mut self,
        i: usize,
        s: f32,
        pinh: &mut Inh,
        pcold_buf: &mut Option<InhCold>,
    ) -> Option<BakedRetainedFallback> {
        if self.paint.is_snapshot()
            || self.subtree_exiting(i)
            || self.paint.has_open_retained_capture()
        {
            return None;
        }
        let spec = self.tree.nodes[i]
            .cold
            .get()
            .and_then(|c| c.retained_layer.as_deref())?
            .clone();
        let node_id = self.tree.nodes[i].id;
        let scroll_key = NodeId(node_id.0 | (1u64 << 63));
        let forced_reason = self.paint.present.as_deref().and_then(|b| {
            b.fallback_fresh_ids
                .iter()
                .find_map(|&(id, reason)| (id == spec.id).then_some(reason))
        });
        let static_trait = spec.traits.first_unsupported().is_some()
            || self.subtree_has_static_fallback_trait(i);
        if forced_reason.is_some()
            && !static_trait
            && self.is_stationary_idle_scrollport(i, &spec)
        {
            // Late pass-through retry (e.g. uncertified scroll_chrome or straddling inner fade on
            // a stationary real scrollport): `ScrollState` already bakes the authoritative offset,
            // so leave `pinh` untouched and let `maybe_open_retained_layer` pass through directly.
            return None;
        }
        let early_fallback = forced_reason.is_some() || static_trait;
        if !early_fallback {
            return None;
        }
        let pose = self
            .paint
            .present
            .as_deref()
            .map(|b| b.fallback_pose_for(&spec))
            .unwrap_or(crate::present::FallbackPose {
                translation: spec.translation,
                opacity: spec.opacity,
                scroll_delta: Vec2::ZERO,
                force_isolated: spec.force_isolated || spec.opacity < 1.0 - 1e-4,
                has_active_motion: false,
            });
        let dx_pt = pose.translation.x - pose.scroll_delta.x;
        let dy_pt = pose.translation.y - pose.scroll_delta.y;
        let raw_dx_px = dx_pt * s;
        let raw_dy_px = dy_pt * s;
        let is_frac = (raw_dx_px - raw_dx_px.round()).abs() >= pixel_snap::RIGID_EPS
            || (raw_dy_px - raw_dy_px.round()).abs() >= pixel_snap::RIGID_EPS;
        let has_shift = is_frac || raw_dx_px.round() != 0.0 || raw_dy_px.round() != 0.0;
        let has_active_rigid = self.paint.pixel_snap.or_init().has_active_rigid(node_id)
            || self.paint.pixel_snap.or_init().has_active_rigid(scroll_key);
        let needs_bake = forced_reason.is_some()
            || has_active_rigid
            || (is_frac
                && (self.paint.pixel_snap.or_init().easing() || self.subtree_has_integer_baked_leaves(i)))
            || (has_shift && self.subtree_has_unquantized_shape_ops(i));
        if !needs_bake {
            return None;
        }
        let mut gliding_any = false;
        let n = &self.tree.nodes[i];
        let has_own_rigid_owner = n.scroll.is_some() || n.scroll_axes.x() || n.growth.is_some();
        let was_eligible_moving = self
            .paint
            .present
            .as_deref()
            .and_then(|b| b.latest_frame())
            .is_some_and(|f| f.layer(spec.id).is_some_and(|l| l.has_active_motion));
        if pose.translation != Vec2::ZERO
            || (!has_own_rigid_owner && self.paint.pixel_snap.or_init().has_active_rigid(node_id))
        {
            pinh.dx += pose.translation.x;
            pinh.dy += pose.translation.y;
            pinh.rigid[0] += pose.translation.x;
            pinh.rigid[1] += pose.translation.y;
            if !has_own_rigid_owner {
                let raw = [
                    pixel_snap::quantize_px(pinh.rigid[0] * s),
                    pixel_snap::quantize_px(pinh.rigid[1] * s),
                ];
                if was_eligible_moving && !self.paint.pixel_snap.or_init().has_rigid_track(node_id) {
                    self.paint.pixel_snap.or_insert().seed_moving_rigid(node_id, raw);
                }
                let moving = [
                    pose.has_active_motion && pose.translation.x != 0.0,
                    pose.has_active_motion && pose.translation.y != 0.0,
                ];
                let (corr, gliding) =
                    self.paint
                        .pixel_snap.or_insert()
                        .rigid_glide(node_id, raw, moving, [false, false], true);
                let mut pc = pcold_buf.unwrap_or_else(|| *self.paint.inh_cold_of(pinh));
                for a in 0..2 {
                    if gliding[a] {
                        pc.rigid_corr[a] = corr[a];
                        pc.rigid_gliding[a] = true;
                        gliding_any = true;
                    }
                }
                *pcold_buf = Some(pc);
            }
        }
        Some(BakedRetainedFallback {
            reason_override: forced_reason,
            gliding: gliding_any,
            scroll_delta: pose.scroll_delta,
            moving: pose.has_active_motion,
        })
    }

    /// Applies a baked retained-fallback `scroll_delta` onto child `dx`/`dy`/`next_rigid` and
    /// `RigidGlide` so scrolled fallback descendants paint fresh at true eased coordinates.
    /// Returns `true` when it stepped `RigidGlide` for node `i` (skipping a duplicate step).
    #[cold]
    #[inline(never)]
    fn apply_baked_retained_fallback_scroll_impl(
        &mut self,
        i: usize,
        s: f32,
        dx: &mut f32,
        dy: &mut f32,
        next_rigid: &mut [f32; 2],
        next_cold: &mut InhCold,
    ) -> bool {
        let Some((node_idx, _, scroll_delta, scroll_moving)) = self
            .paint
            .present
            .as_deref()
            .and_then(|b| b.open_fallback_baked)
        else {
            return false;
        };
        let n = &self.tree.nodes[i];
        let has_own_rigid_owner = n.scroll.is_some() || n.scroll_axes.x() || n.growth.is_some();
        let key = if has_own_rigid_owner {
            n.id
        } else {
            NodeId(n.id.0 | (1u64 << 63))
        };
        if node_idx != i
            || (scroll_delta == Vec2::ZERO
                && (has_own_rigid_owner || !self.paint.pixel_snap.or_init().has_active_rigid(key)))
        {
            return false;
        }
        *dx -= scroll_delta.x;
        if next_cold.scroll_dy_err != 0.0 {
            add_f32_err(dy, &mut next_cold.scroll_dy_err, -scroll_delta.y);
        } else {
            *dy -= scroll_delta.y;
        }
        next_rigid[0] -= scroll_delta.x;
        if next_cold.scroll_rigid_err != 0.0 {
            add_f32_err(
                &mut next_rigid[1],
                &mut next_cold.scroll_rigid_err,
                -scroll_delta.y,
            );
        } else {
            next_rigid[1] -= scroll_delta.y;
        }
        let raw = [
            pixel_snap::quantize_px(next_rigid[0] * s),
            pixel_snap::quantize_px(next_rigid[1] * s),
        ];
        let moving = [
            scroll_moving && scroll_delta.x != 0.0,
            scroll_moving && scroll_delta.y != 0.0,
        ];
        let (corr, gliding) =
            self.paint
                .pixel_snap.or_insert()
                .rigid_glide(key, raw, moving, [false, false], true);
        for a in 0..2 {
            if gliding[a] {
                next_cold.rigid_corr[a] = corr[a];
                next_cold.rigid_gliding[a] = true;
            }
        }
        if let Some(b) = self.paint.present.as_deref_mut()
            && let Some((_, ref mut g, _, _)) = b.open_fallback_baked
        {
            *g |= gliding[0] || gliding[1];
        }
        true
    }

    /// Consumes a late retained-fallback rejection retry request (including stationary scrollports
    /// that failed post-paint scroll-chrome certification) and prepares `PresentBridge` + `layers`
    /// scratch for one fresh same-frame ordinary paint pass.
    #[cold]
    #[inline(never)]
    fn take_retained_fallback_retry_impl(
        &mut self,
        layers: &mut Vec<(usize, usize, usize)>,
    ) -> bool {
        self.request_retry_for_uncertified_scroll_chrome();
        let needs_retry = self
            .paint
            .present
            .as_deref()
            .is_some_and(|b| b.retry_fallback_build);
        if !needs_retry {
            return false;
        }
        self.clear_lazy_chrome_arm_slot();
        if let Some(b) = self.paint.present.as_deref_mut() {
            b.reset_retry_pass();
        }
        layers.clear();
        self.paint.layer_scratch = std::mem::take(layers);
        true
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedFallbackFreshPaintCoreExt {
    fn retained_subtree_end_exclusive(&self, root_idx: usize) -> usize;
    fn subtree_has_static_fallback_trait(&self, root_idx: usize) -> bool;
    fn subtree_has_unshiftable_shape(&self, root_idx: usize) -> bool;
    fn subtree_has_integer_baked_leaves(&self, root_idx: usize) -> bool;
    fn subtree_has_unquantized_shape_ops(&self, root_idx: usize) -> bool;
    fn maybe_prepare_retained_fallback_paint_impl(&mut self, i: usize, s: f32, pinh: &mut Inh, pcold_buf: &mut Option<InhCold>) -> Option<BakedRetainedFallback>;
    fn apply_baked_retained_fallback_scroll_impl(&mut self, i: usize, s: f32, dx: &mut f32, dy: &mut f32, next_rigid: &mut [f32; 2], next_cold: &mut InhCold) -> bool;
    fn take_retained_fallback_retry_impl(&mut self, layers: &mut Vec<(usize, usize, usize)>) -> bool;
}

/// Repacks `inst.fade` when `intersect_instance_clip` tightens any clip edge from `prev_clip`
/// to `next_clip`, keeping soft-edge fade offsets (`fade[2]`) and clamped rounded clip radii
/// (`fade[3]`) bit-exact with `rune_paint::pack_fade` and `pack_clip_radii`.
///
/// Returns `false` (leaving `inst` unmodified so the caller fails closed to fresh paint) whenever
/// a tightened active fade edge lacks an exact unquantized fade origin — never approximating a
/// 7-bit offset byte from an already-quantized byte.
#[must_use]
#[doc(hidden)] pub fn repack_fade_for_clip(
    inst: &mut Instance,
    prev_clip: [f32; 4],
    next_clip: [f32; 4],
    outer_fade: [f32; 4],
    outer_fade_origin: [f32; 4],
) -> bool {
    const OPEN_EDGE_PX: f32 = 1e6;
    if inst.fade == [0; 4] {
        return true;
    }
    if inst.fade[3] != 0 {
        for e in 0..4 {
            if next_clip[e].to_bits() != prev_clip[e].to_bits() && prev_clip[e].abs() < OPEN_EDGE_PX
            {
                return false;
            }
        }
    }
    let mut next_fade_2 = inst.fade[2];
    if inst.fade[0] != 0 || inst.fade[1] != 0 {
        let (widths, _) = unpack_fade(inst.fade);
        let mut bytes = inst.fade[2].to_le_bytes();
        let exact_outer = pack_fade(outer_fade, outer_fade_origin, next_clip);
        let exact_outer_bytes = exact_outer[2].to_le_bytes();
        for e in 0..4 {
            if next_clip[e].to_bits() == prev_clip[e].to_bits() {
                continue;
            }
            if widths[e].abs() <= 0.0 {
                continue;
            }
            let inst_half = (inst.fade[e / 2] >> ((e % 2) * 16)) & 0xffff;
            let outer_half = (exact_outer[e / 2] >> ((e % 2) * 16)) & 0xffff;
            let same_stops = (bytes[e] & 0x80) == (exact_outer_bytes[e] & 0x80);
            if prev_clip[e].abs() >= OPEN_EDGE_PX
                && outer_fade[e] != 0.0
                && outer_fade_origin[e].abs() < OPEN_EDGE_PX
                && inst_half == outer_half
                && same_stops
            {
                bytes[e] = exact_outer_bytes[e];
            } else {
                return false;
            }
        }
        next_fade_2 = u32::from_le_bytes(bytes);
    }
    inst.fade[2] = next_fade_2;
    if inst.fade[3] != 0 {
        let radii = unpack_clip_radii(inst.fade[3]);
        inst.fade[3] = pack_clip_radii(next_clip, radii);
    }
    true
}

/// Returns `true` when any instance in `slice` has an active soft-edge fade whose clip edge would
/// be tightened by `eff_clip_px` (after translating by `(dx_px, dy_px)` with optional `margin_px`
/// for undecided `RigidGlide` shifts) without an exact unquantized fade origin.
#[doc(hidden)] pub fn slice_fade_needs_fresh_paint(
    slice: &[Instance],
    dx_px: f32,
    dy_px: f32,
    margin_px: f32,
    eff_clip_px: [f32; 4],
    outer_fade: [f32; 4],
    outer_fade_origin: [f32; 4],
) -> bool {
    const OPEN_EDGE_PX: f32 = 1e6;
    let probe_clip = [
        eff_clip_px[0] + margin_px,
        eff_clip_px[1] + margin_px,
        eff_clip_px[2] - margin_px,
        eff_clip_px[3] - margin_px,
    ];
    for inst in slice {
        if matches!(inst.kind(), Some(Kind::LayerEnd)) || inst.fade == [0; 4] {
            continue;
        }
        let prev_clip = [
            if inst.clip[0].abs() >= OPEN_EDGE_PX {
                inst.clip[0]
            } else {
                inst.clip[0] + dx_px
            },
            if inst.clip[1].abs() >= OPEN_EDGE_PX {
                inst.clip[1]
            } else {
                inst.clip[1] + dy_px
            },
            if inst.clip[2].abs() >= OPEN_EDGE_PX {
                inst.clip[2]
            } else {
                inst.clip[2] + dx_px
            },
            if inst.clip[3].abs() >= OPEN_EDGE_PX {
                inst.clip[3]
            } else {
                inst.clip[3] + dy_px
            },
        ];
        let next_clip = crate::present::intersect_instance_clip(prev_clip, probe_clip);
        if next_clip != prev_clip {
            let mut probe = *inst;
            if !repack_fade_for_clip(
                &mut probe,
                prev_clip,
                next_clip,
                outer_fade,
                outer_fade_origin,
            ) {
                return true;
            }
        }
    }
    false
}
