//! In-place single-rect fill patching for direct, unsmoothed `El::live_fill` updates.
//!
//! When a quiet ordinary frame wakes solely because one or more direct `Live<Color>` fill bindings
//! changed (`enter.is_none() && leave.is_none()`, `Set`/`Snap`, non-animating `P_FILL`), and every
//! updated node is an intact plain-rect leaf outside layers, caches, lifted passes, borders,
//! shadows, and color filters, patching `RuntimeCore::instances[abs_idx].fill` directly avoids a
//! full `RuntimeCore::build` walk and avoids scanning or copying unchanged sibling paint records.
//! Any stale slot, opacity-class transition (opaque <-> translucent), cull-threshold crossing,
//! coalesced non-fill live/image/shape/layout change, or failed precondition fails closed to an
//! ordinary `build()`.

#![forbid(unsafe_code)]

use crate::render::{KIND_LAYER, KIND_LAYER_END, KIND_RECT};
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::*;

const MAX_DIRECT_FILL_PATCHES: usize = crate::runtime::motion::timer_wake::MAX_DIRECT_FILL_PATCHES;

/// In-flight direct `live_fill` rect emitted by `paint_node_box`, finalized by `finish_node_paint`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct PendingDirectFill {
    #[doc(hidden)]
    pub node_idx: usize,
    #[doc(hidden)]
    pub node_id: NodeId,
    #[doc(hidden)]
    pub abs_idx: u32,
    #[doc(hidden)]
    pub o: f32,
    #[doc(hidden)]
    pub was_opaque: bool,
}

/// Cached single-rect slot descriptor for a direct unsmoothed `live_fill` leaf node.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct DirectFillSlot {
    #[doc(hidden)]
    pub epoch: u32,
    #[doc(hidden)]
    pub inh: u64,
    #[doc(hidden)]
    pub scale_bits: u32,
    #[doc(hidden)]
    pub srgb: bool,
    #[doc(hidden)]
    pub rel_inst: u32,
    #[doc(hidden)]
    pub o: f32,
    #[doc(hidden)]
    pub was_opaque: bool,
    #[doc(hidden)]
    pub draw_bits: u32,
    #[doc(hidden)]
    pub opacity_bits: u32,
    #[doc(hidden)]
    pub painted_fill_bits: [u32; 4],
}

impl PaintContentLiveFillCoreExt for RuntimeCore {
    #[inline]
    fn record_pending_direct_fill(&mut self, pending: PendingDirectFill) {
        if self.paint.is_snapshot()
            || self
                .paint
                .fast
                .get()
                .is_some_and(|fast| fast.isolated_scale_ratio.is_some())
        {
            return;
        }
        self.paint.keep.or_insert().pending_direct_fill = Some(pending);
    }

    fn finish_direct_fill_slot(
        &mut self,
        i: usize,
        eff_brightness: f32,
        has_color_matrix: bool,
        isolate: bool,
        own_faded: bool,
        in_open_layer: bool,
    ) {
        let pending = self
            .paint
            .keep
            .get_mut()
            .and_then(|k| k.pending_direct_fill.take());
        if self.paint.is_snapshot()
            || self
                .paint
                .fast
                .get()
                .is_some_and(|fast| fast.isolated_scale_ratio.is_some())
        {
            return;
        }
        let n = &self.tree.nodes[i];
        let (node_id, node_epoch, layer_opacity) = (n.id, n.epoch, n.vis.layer_opacity);
        let remove = |core: &mut RuntimeCore| {
            if let Some(k) = core.paint.keep.get_mut() {
                k.direct_fill_slots.remove(&node_id);
            }
        };
        let Some(p) = pending.filter(|p| p.node_idx == i && p.node_id == node_id) else {
            remove(self);
            return;
        };
        if isolate
            || own_faded
            || in_open_layer
            || layer_opacity < 1.0
            || (eff_brightness - 1.0).abs() > 1e-6
            || has_color_matrix
            || self.paint.is_capturing_retained()
        {
            remove(self);
            return;
        }
        let Some(presented) = self
            .scene
            .presented(node_id)
            .filter(|pr| pr.phase == rune_motion::Phase::Present)
        else {
            remove(self);
            return;
        };
        let (in_lifted, rec_hdr, in_open_cycle) = {
            let k = self.paint.keep.or_init();
            (
                k.in_lifted,
                k.recording_header(i),
                k.cycles.has_open_cycle(),
            )
        };
        let Some((rec_inst0, rec_inh)) = rec_hdr.filter(|_| !in_lifted && !in_open_cycle) else {
            remove(self);
            return;
        };
        let Some(rel_inst) = p.abs_idx.checked_sub(rec_inst0) else {
            remove(self);
            return;
        };
        let Some(inst) = self.instances.get(p.abs_idx as usize) else {
            remove(self);
            return;
        };
        if inst.params[1] != KIND_RECT
            || inst.params[0] != 0.0
            || inst.params[3].to_bits() != p.o.to_bits()
            || inst.fill[3] <= 0.0005
        {
            remove(self);
            return;
        }
        let slot = DirectFillSlot {
            epoch: node_epoch,
            inh: rec_inh,
            scale_bits: self.env.scale.to_bits(),
            srgb: self.paint.srgb_blend,
            rel_inst,
            o: p.o,
            was_opaque: p.was_opaque,
            draw_bits: presented.draw.to_bits(),
            opacity_bits: presented.opacity.to_bits(),
            painted_fill_bits: inst.fill.map(f32::to_bits),
        };
        self.paint
            .keep
            .or_insert()
            .direct_fill_slots
            .insert(node_id, slot);
    }

    #[inline]
    fn prune_direct_fill_slots(&mut self) {
        let empty = {
            let Some(k) = self.paint.keep.get_mut() else {
                return;
            };
            k.pending_direct_fill = None;
            k.direct_fill_slots.is_empty()
        };
        if empty
            || self.paint.is_snapshot()
            || self
                .paint
                .fast
                .get()
                .is_some_and(|fast| fast.isolated_scale_ratio.is_some())
        {
            return;
        }
        let node_index = &self.tree.node_index;
        self.paint
            .keep
            .or_insert()
            .direct_fill_slots
            .retain(|id, _| node_index.contains_key(id));
    }

    fn try_patch_direct_live_fills_impl(&mut self) -> bool {
        #[derive(Clone, Copy)]
        struct PendingPatch {
            node_id: NodeId,
            abs_idx: usize,
            new_fill: [f32; 4],
            new_fill_bits: [u32; 4],
        }

        let count = self.frame.last_latch_direct_fills.len();
        if count == 0 || count > MAX_DIRECT_FILL_PATCHES {
            return false;
        }
        if self.paint.is_snapshot()
            || self.paint.has_active_retained_layers()
            || self
                .paint
                .fast
                .get()
                .is_some_and(|fast| fast.headless_geom_only)
            || !self.splice_frame_preconditions()
            || !self.images.all_shown_current()
        {
            return false;
        }
        let srgb = self.paint.srgb_blend;
        let (_paint_time, _blend) = (
            crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Paint),
            crate::theme::scope(srgb),
        );
        let Some(k) = self.paint.keep.get() else {
            return false;
        };
        if k.direct_fill_slots.is_empty() || k.cycles.has_open_cycle() || k.cycles.retained_conflict
        {
            return false;
        }
        if !k.moved.iter().all(|id| {
            self.frame
                .last_latch_direct_fills
                .iter()
                .any(|&(_, did)| did == *id)
        }) {
            return false;
        }
        let (scale_bits, inst_len, app_root) = (
            self.env.scale.to_bits(),
            self.instances.len(),
            self.app_root(),
        );
        let host_dots = self.paint.host_dot_cycles();
        let mut patches = [PendingPatch {
            node_id: NodeId(0),
            abs_idx: 0,
            new_fill: [0.0; 4],
            new_fill_bits: [0; 4],
        }; MAX_DIRECT_FILL_PATCHES];

        for (idx, dst) in patches[..count].iter_mut().enumerate() {
            let (i, node_id) = self.frame.last_latch_direct_fills[idx];
            if i == app_root || self.paint.is_lifted_anchor(i) {
                return false;
            }
            let Some(n) = self.tree.nodes.get(i).filter(|n| n.id == node_id) else {
                return false;
            };
            let Some((rec_id, rec_end, rec_inst, rec_inh, rec_keep)) = k.leaf_splice_info(i) else {
                return false;
            };
            let Some(&slot) = k.direct_fill_slots.get(&node_id) else {
                return false;
            };
            let Some(inh) = self.paint.inh_scratch.get(i).copied() else {
                return false;
            };
            let in_cached_subtree = self.tree.has_cache
                && self
                    .paint
                    .cache_inside_scratch
                    .get(i)
                    .copied()
                    .unwrap_or(true);
            if rec_id != node_id
                || rec_end as usize != i + 1
                || !rec_keep
                || slot.epoch != n.epoch
                || slot.inh != rec_inh
                || slot.scale_bits != scale_bits
                || slot.srgb != srgb
                || inh.in_cache()
                || inh.skip_paint()
                || inh.anchor_hidden()
                || self.paint.inh_mod_of(&inh).turn != 0
                || self.paint.inh_cold_of(&inh).blur != 0.0
                || in_cached_subtree
                || self.scene.store().is_animating(node_id, P_FILL)
                || !self.scene.presented(node_id).is_some_and(|p| {
                    p.phase == rune_motion::Phase::Present
                        && p.draw.to_bits() == slot.draw_bits
                        && p.opacity.to_bits() == slot.opacity_bits
                })
            {
                return false;
            }
            let Some(abs_idx) = rec_inst[0].checked_add(slot.rel_inst).map(|v| v as usize) else {
                return false;
            };
            if abs_idx >= rec_inst[1] as usize || rec_inst[1] as usize > inst_len {
                return false;
            }
            let wrapped_in_layer = abs_idx > 0
                && self
                    .instances
                    .get(abs_idx - 1)
                    .is_some_and(|q| q.params[1] == KIND_LAYER)
                && self
                    .instances
                    .get(abs_idx + 1)
                    .is_some_and(|q| q.params[1] == KIND_LAYER_END);
            if wrapped_in_layer {
                return false;
            }
            let q = &self.instances[abs_idx];
            if q.params[1] != KIND_RECT
                || q.params[0] != 0.0
                || q.params[3].to_bits() != slot.o.to_bits()
                || q.fill.map(f32::to_bits) != slot.painted_fill_bits
                || shape_patch::slice_overlaps_host_dot_cycles(std::slice::from_ref(q), host_dots)
            {
                return false;
            }
            let resolved_fill = self.color(node_id, P_FILL, n.vis.fill);
            let new_opaque = resolved_fill.a * slot.o >= 1.0;
            if new_opaque != slot.was_opaque {
                return false;
            }
            let new_fill = blend::flat_base(resolved_fill, srgb, !new_opaque).map(|ch| ch * slot.o);
            if new_fill[3] <= 0.0005 || !new_fill.iter().all(|ch| ch.is_finite()) {
                return false;
            }
            *dst = PendingPatch {
                node_id,
                abs_idx,
                new_fill,
                new_fill_bits: new_fill.map(f32::to_bits),
            };
        }

        let (pre_paint, pre_len) = (self.paint_count(), inst_len);
        let (mut dirty_min, mut dirty_max_end) = (pre_len, 0usize);
        let mut changed_count = 0usize;
        for patch in &patches[..count] {
            let q = &mut self.instances[patch.abs_idx];
            if q.fill.map(f32::to_bits) != patch.new_fill_bits {
                q.fill = patch.new_fill;
                changed_count += 1;
                dirty_min = dirty_min.min(patch.abs_idx);
                dirty_max_end = dirty_max_end.max(patch.abs_idx + 1);
                if let Some(slot) = self
                    .paint
                    .keep
                    .or_insert()
                    .direct_fill_slots
                    .get_mut(&patch.node_id)
                {
                    slot.painted_fill_bits = patch.new_fill_bits;
                }
            }
        }
        {
            let k = self.paint.keep.or_insert();
            k.moved.clear();
            k.kept = 0;
            k.last_kept = 0;
            if changed_count > 0 {
                k.cycles.begin(self.commit.commits);
            }
        }
        if changed_count > 0 {
            self.finish_upload_prefix_splice(
                (pre_paint, pre_len),
                (dirty_min, dirty_max_end),
                false,
                false,
                false,
            );
        } else {
            self.sync_quiet_idle_upload_prefix(&[], (pre_paint, pre_len));
        }
        let total = self.tree.nodes.len();
        let misses = changed_count.min(total);
        let k = self.paint.keep.or_insert();
        k.frame_hits = (total - misses).min(u32::MAX as usize) as u32;
        k.frame_misses = misses.min(u32::MAX as usize) as u32;
        if changed_count > 0 {
            k.record_shape_splice();
        } else {
            k.record_idle_skip();
        }
        #[cfg(any(test, feature = "test-helpers"))]
        {
            k.direct_fill_patches += 1;
        }
        true
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub trait PaintContentLiveFillCoreExt {
    fn record_pending_direct_fill(&mut self, pending: PendingDirectFill);
    fn finish_direct_fill_slot(
        &mut self,
        i: usize,
        eff_brightness: f32,
        has_color_matrix: bool,
        isolate: bool,
        own_faded: bool,
        in_open_layer: bool,
    );
    fn prune_direct_fill_slots(&mut self);
    fn try_patch_direct_live_fills_impl(&mut self) -> bool;
}
