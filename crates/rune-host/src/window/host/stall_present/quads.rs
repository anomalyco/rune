//! Dynamic [`Instance`] quad snapshots for off-thread stall replay of top-level isolated
//! `Kind::Layer` composites (dialogs, exiting sheets/drawers, presence-scaled popovers) and plain
//! fading `Kind::Rect` leaves (modal scrims).

#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(
        test,
        all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]

use rune_motion::{PresenceMotionSnapshot, Vec2, prop};
use rune_paint::{Instance, Kind, LayerTransform};
use rune_present::spatial_motion::SpatialMotionPath;
use rune_render_core::draw::replay::ReplayQuadSlot;

use super::snapshot::{intersect_rect, snap_round};
use crate::runtime::RuntimeCore;

/// Pre-bind motion candidate captured from `RuntimeCore` before `capture_spatial_replay` runs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct QuadMotionCandidate {
    pub inst_idx: u32,
    pub is_layer: bool,
    pub is_presence_scale: bool,
    pub pivot_px: [f32; 2],
    pub opacity_scale: f32,
    pub unscaled_fill: [f32; 4],
    pub bounds_px: [f32; 4],
    pub committed_offset_pt: [f32; 2],
    pub motion: SpatialMotionPath,
    pub presence: Option<PresenceMotionSnapshot>,
}

/// One bound dynamic quad slot matching `SpatialFrameReplay::quad_slots` by index.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CommittedQuad {
    /// Unanimated top-level `Kind::Layer` composite replayed verbatim.
    Static(Instance),
    /// Animated top-level `Kind::Layer` composite or plain fading `Kind::Rect` leaf.
    Animated {
        base_quad: Instance,
        base_rect: [f32; 4],
        is_layer: bool,
        is_affine: bool,
        hw_bilinear: bool,
        pivot_px: [f32; 2],
        opacity_scale: f32,
        unscaled_fill: [f32; 4],
        bounds_px: [f32; 4],
        committed_offset_pt: [f32; 2],
        motion: SpatialMotionPath,
        presence: Option<PresenceMotionSnapshot>,
    },
}

impl CommittedQuad {
    #[inline]
    pub(crate) const fn base_quad(&self) -> &Instance {
        match self {
            Self::Static(q) | Self::Animated { base_quad: q, .. } => q,
        }
    }

    /// Evaluates this quad at `store_now`, returning `Some((instance, settled))` or `None` when
    /// replay must fail closed (delayed segment, unsupported scale, or exposing a cropped edge).
    pub(crate) fn sample_at(
        &self,
        store_now: f64,
        scale_factor: f32,
        viewport_px: [f32; 4],
    ) -> Option<(Instance, bool)> {
        let Self::Animated {
            base_quad,
            base_rect,
            is_layer,
            is_affine,
            hw_bilinear,
            pivot_px,
            opacity_scale,
            unscaled_fill,
            bounds_px,
            committed_offset_pt,
            motion,
            presence,
        } = self
        else {
            return Some((*self.base_quad(), true));
        };

        let (own, mut settled) = motion.sample_at(store_now)?;
        let (pres_op, pres_sc, pres_off) = match presence {
            Some(pm) => {
                let (ps, done) = pm.sample_at(store_now)?;
                settled &= done;
                (ps.opacity, ps.scale, ps.offset)
            }
            None => (1.0, 1.0, [0.0; 2]),
        };
        let opacity = (own.opacity * pres_op).clamp(0.0, 1.0);
        let painted_op = (opacity * *opacity_scale).clamp(0.0, 1.0);
        let total_scale = (own.scale * pres_sc).max(0.0);
        let total_off_pt = [own.position[0] + pres_off[0], own.position[1] + pres_off[1]];
        if !(painted_op.is_finite()
            && total_scale.is_finite()
            && total_off_pt[0].is_finite()
            && total_off_pt[1].is_finite())
        {
            return None;
        }

        let mut quad = *base_quad;
        if !*is_layer {
            quad.fill = unscaled_fill.map(|c| c * painted_op);
            quad.params[3] = painted_op;
            return Some((quad, settled));
        }

        let raw_dx = (total_off_pt[0] - committed_offset_pt[0]) * scale_factor;
        let raw_dy = (total_off_pt[1] - committed_offset_pt[1]) * scale_factor;
        if !(raw_dx.is_finite() && raw_dy.is_finite()) {
            return None;
        }
        let ddx = snap_round(raw_dx);
        let ddy = snap_round(raw_dy);
        let vis_clip = intersect_rect(viewport_px, base_quad.clip);

        const TOL: f32 = 1.0;
        let r0 = base_rect[0];
        let r1 = base_rect[1];
        let r2 = base_rect[0] + base_rect[2];
        let r3 = base_rect[1] + base_rect[3];
        let cropped_l = r0 > bounds_px[0] + TOL;
        let cropped_t = r1 > bounds_px[1] + TOL;
        let cropped_r = r2 < bounds_px[2] - TOL;
        let cropped_b = r3 < bounds_px[3] - TOL;

        if *is_affine {
            if (cropped_l || cropped_t || cropped_r || cropped_b)
                && (ddx != 0.0 || ddy != 0.0 || total_scale < 1.0)
            {
                return None;
            }
            if total_scale <= 1e-5 {
                quad.fill[3] = 0.0;
                return Some((quad, settled));
            }
            let k = f64::from(total_scale);
            let px = f64::from(pivot_px[0]);
            let py = f64::from(pivot_px[1]);
            let tx = (px - k * px + f64::from(raw_dx)) as f32;
            let ty = (py - k * py + f64::from(raw_dy)) as f32;
            let mat = [total_scale, 0.0, 0.0, total_scale, tx, ty];
            if !mat.iter().all(|v| v.is_finite()) {
                return None;
            }
            quad = quad.with_layer_transform(LayerTransform::Affine(mat));
            if *hw_bilinear {
                quad.fill[0] = 1.0;
            }
            quad.fill[3] = painted_op;
            return Some((quad, settled));
        }

        if (total_scale - 1.0).abs() > 1e-5 {
            return None;
        }
        // Fail closed if translating would pull an edge that was cropped when the offscreen layer
        // target was rasterized back inside the visible clip. Outward exits (e.g. a drawer sliding
        // further offscreen) move cropped edges away from the clip and remain valid.
        if (ddx != 0.0 || ddy != 0.0) && vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1] {
            if (cropped_l && r0 + ddx > vis_clip[0] + TOL)
                || (cropped_t && r1 + ddy > vis_clip[1] + TOL)
                || (cropped_r && r2 + ddx < vis_clip[2] - TOL)
                || (cropped_b && r3 + ddy < vis_clip[3] - TOL)
            {
                return None;
            }
        }
        quad.rect[0] = r0 + ddx;
        quad.rect[1] = r1 + ddy;
        quad.fill[3] = painted_op;
        Some((quad, settled))
    }
}

/// Captures validated `QuadMotionCandidate`s and sorted, unique `rect_overrides` from `rt`.
pub(crate) fn capture_quad_candidates(
    rt: &RuntimeCore,
) -> (Vec<QuadMotionCandidate>, Vec<(u32, Instance)>) {
    let records = &rt.paint.spatial.rigid.motion_quads;
    if records.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let store = rt.scene.store();
    let mut cands = Vec::with_capacity(records.len());
    let mut rects = Vec::new();
    for rec in records {
        let Some(&inst) = rt.instances.get(rec.inst_idx as usize) else {
            continue;
        };
        if inst.spatial_id() != 0 {
            continue;
        }
        let want_kind = if rec.is_layer { Kind::Layer } else { Kind::Rect };
        if inst.kind() != Some(want_kind) {
            continue;
        }
        let id = rec.node_id;
        let own_off = store.get(id, prop::OFFSET).unwrap_or(Vec2::ZERO);
        let base_opacity = store.get(id, prop::OPACITY).unwrap_or_else(|| {
            rt.tree
                .slot_of_id(id)
                .map_or(1.0, |s| rt.tree.node(s).vis.opacity)
        });
        let position = if rec.is_layer {
            store.snapshot_moving_vec2(id, prop::OFFSET)
        } else {
            None
        };
        let opacity = store.snapshot_moving_f32(id, prop::OPACITY);
        let presence = rt.scene.snapshot_presence_motion(id);
        if !rec.is_layer && presence.is_some_and(|pm| !pm.is_pure_opacity()) {
            continue;
        }
        let motion = SpatialMotionPath {
            base_position: [own_off.x, own_off.y],
            base_opacity,
            base_scale: 1.0,
            position,
            opacity,
            scale: None,
        };
        if !motion.is_moving() && presence.is_none() {
            continue;
        }
        if !rec.is_layer {
            rects.push((rec.inst_idx, inst));
        }
        cands.push(QuadMotionCandidate {
            inst_idx: rec.inst_idx,
            is_layer: rec.is_layer,
            is_presence_scale: rec.is_presence_scale,
            pivot_px: rec.pivot_px,
            opacity_scale: rec.opacity_scale,
            unscaled_fill: rec.unscaled_fill,
            bounds_px: rec.bounds_px,
            committed_offset_pt: rec.committed_offset_pt,
            motion,
            presence,
        });
    }
    if rects.len() > 1 {
        rects.sort_unstable_by_key(|(idx, _)| *idx);
        rects.dedup_by_key(|(idx, _)| *idx);
    }
    (cands, rects)
}

#[inline]
fn masks_overlap(a: [u64; 4], b: [u64; 4]) -> bool {
    (a[0] & b[0]) != 0 || (a[1] & b[1]) != 0 || (a[2] & b[2]) != 0 || (a[3] & b[3]) != 0
}

/// Binds `candidates` onto `slots` in slot-index order. Returns `None` if any captured layer
/// target baked a moving `SpatialNode` or disagrees with its candidate's affine mode.
pub(crate) fn bind_quad_slots(
    slots: &[ReplayQuadSlot],
    candidates: &[QuadMotionCandidate],
    moved_spatial_mask: [u64; 4],
) -> Option<(Vec<CommittedQuad>, bool)> {
    let mut out = Vec::with_capacity(slots.len());
    let mut any_moving = false;
    for slot in slots {
        if slot.is_layer && masks_overlap(slot.spatial_mask, moved_spatial_mask) {
            return None;
        }
        if let Some(c) = candidates
            .iter()
            .find(|c| c.inst_idx == slot.inst_idx && c.is_layer == slot.is_layer)
        {
            if slot.is_layer && slot.is_affine != c.is_presence_scale {
                return None;
            }
            any_moving = true;
            out.push(CommittedQuad::Animated {
                base_quad: slot.base_quad,
                base_rect: slot.rect,
                is_layer: slot.is_layer,
                is_affine: slot.is_affine,
                hw_bilinear: slot.hw_bilinear,
                pivot_px: c.pivot_px,
                opacity_scale: c.opacity_scale,
                unscaled_fill: c.unscaled_fill,
                bounds_px: c.bounds_px,
                committed_offset_pt: c.committed_offset_pt,
                motion: c.motion,
                presence: c.presence,
            });
        } else {
            out.push(CommittedQuad::Static(slot.base_quad));
        }
    }
    Some((out, any_moving))
}
