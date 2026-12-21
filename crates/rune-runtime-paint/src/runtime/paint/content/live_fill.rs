//! In-place single-rect fill patching for direct, unsmoothed `El::live_fill` updates.
//!
//! When a quiet ordinary frame wakes solely because one or more direct `Live<Color>` fill bindings
//! changed (`enter.is_none() && leave.is_none()`, `Set`/`Snap`, non-animating `P_FILL`), and every
//! updated node is an intact, unlifted, single-instance plain-rect leaf outside layers, caches,
//! borders, shadows, blur, and color filters—and the frame has no custom shader, layer-effect, or
//! backdrop draws (`PaintState::has_custom_layer_draws() == false`, avoiding `O(N)` owner scans in
//! `cycle/quiet.rs` and `upload_prefix.rs`)—patching `RuntimeCore::instances[abs_idx].fill`
//! directly avoids `RuntimeCore::build` and avoids scanning or copying unchanged plain siblings.
//!
//! Ordinary `PaintKeep` cache reuse (`PaintRec::keep`) always rejects nodes with `Live` bindings
//! via `keep_scan::static_ok`, so direct-fill eligibility validates the node's own paint record
//! directly (`static_ok_ignoring_live`, `dynamic_ok`, single-rect span, unchanged `own`/`inh`/
//! `keep_frame`/`epoch`, unchanged non-fill `Presented` and `Instance` hashes) without requiring
//! `PaintRec::keep == true` on the mutated leaf itself, while still requiring unchanged siblings
//! (`scene.changed()` and `PaintKeep::moved` contain no other nodes, and `IdlePaintStamp` matches).
//! Any stale slot, opacity-class transition (opaque <-> translucent), cull-threshold crossing,
//! coalesced non-fill live/image/shape/layout change, or failed precondition fails closed to an
//! ordinary `build()`.

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use std::hash::Hasher;

use crate::render::Kind;
use crate::runtime::paint::keep as retained_keep;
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
    pub keep_frame: u64,
    #[doc(hidden)]
    pub epoch: u32,
    #[doc(hidden)]
    pub own: u64,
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
    pub presented_hash: u64,
    #[doc(hidden)]
    pub non_fill_hash: u64,
    #[doc(hidden)]
    pub painted_fill_bits: [u32; 4],
}

#[inline]
fn has_only_direct_fill_bindings(n: &Node) -> bool {
    let mut has_fill = false;
    for b in n.live.iter() {
        if b.property == crate::live::Property::Fill {
            if b.enter.is_some() || b.leave.is_some() || b.is_tween() {
                return false;
            }
            has_fill = true;
        }
    }
    has_fill
}

#[inline]
fn instance_non_fill_hash(inst: &Instance) -> u64 {
    let mut h = rune_motion::Fx::default();
    retained_keep::bits(&mut h, &inst.rect);
    retained_keep::bits(&mut h, &inst.radii);
    retained_keep::bits(&mut h, &inst.border);
    retained_keep::bits(&mut h, &inst.params);
    retained_keep::bits(&mut h, &inst.uv);
    retained_keep::bits(&mut h, &inst.clip);
    for w in inst.fade {
        h.write_u32(w);
    }
    h.finish()
}

#[inline]
fn presented_non_fill_hash(p: &rune_motion::Presented) -> u64 {
    let mut h = rune_motion::Fx::default();
    retained_keep::bits(
        &mut h,
        &[
            p.rect.x,
            p.rect.y,
            p.rect.w,
            p.rect.h,
            p.opacity,
            p.transform.translate.x,
            p.transform.translate.y,
            p.transform.scale.x,
            p.transform.scale.y,
            p.transform.rotate,
            p.anchor.x,
            p.anchor.y,
            p.blur,
            p.draw,
        ],
    );
    retained_keep::bits(&mut h, &p.radius.0);
    retained_keep::bits(&mut h, &p.mask.inset.0);
    retained_keep::bits(&mut h, &p.mask.feather.0);
    h.write_u8(u8::from(p.in_flow));
    // `Scene::present_dirty` emits `ANIMATED` for a leaf-only `scene.set(P_FILL)` versus
    // `ANCESTOR_ANIMATED` (or `0`) on a dirty-parent frame; callers also gate
    // `scene.exact_rest(node_id).is_none()` so `build.rs` keeps `rest == None` across that flip.
    h.write_u32(p.flags & !(rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED));
    h.finish()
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
            || !self
                .paint
                .keep
                .get()
                .is_some_and(|k| k.recording && !k.in_lifted)
        {
            return;
        }
        self.paint.keep.or_insert().pending_direct_fill = Some(pending);
    }

    fn finish_direct_fill_slot(&mut self, i: usize, direct_ok: bool) {
        let pending = self
            .paint
            .keep
            .get_mut()
            .and_then(|k| k.pending_direct_fill.take());
        if !direct_ok
            || self.paint.is_snapshot()
            || self.paint.is_capturing_retained()
            || self
                .paint
                .fast
                .get()
                .is_some_and(|fast| fast.isolated_scale_ratio.is_some())
        {
            return;
        }
        let n = self.tree.node(i);
        let (node_id, node_epoch, layer_opacity) = (n.id, n.epoch, n.vis.layer_opacity);
        let Some(p) = pending.filter(|p| p.node_idx == i && p.node_id == node_id) else {
            return;
        };
        if layer_opacity < 1.0
            || !retained_keep::scan::static_ok_ignoring_live(n)
            || !has_only_direct_fill_bindings(n)
        {
            return;
        }
        if self.scene.exact_rest(node_id).is_some() {
            return;
        }
        let Some(presented) = self.scene.presented(node_id).filter(|pr| {
            pr.phase == rune_motion::Phase::Present && pr.blur == 0.0 && pr.mask.is_none()
        }) else {
            return;
        };
        let Some((keep_frame, rec_inst0, rec_own, rec_inh, scan_flags)) =
            self.paint.keep.get().and_then(|k| {
                if !k.recording || k.in_lifted || k.cycles.has_open_cycle() {
                    return None;
                }
                let rec = k.recs.get(i)?;
                if rec.id != node_id || rec.capture_slot() != 0 || rec.has_marker() {
                    return None;
                }
                Some((
                    k.frame,
                    rec.inst_start,
                    rec.own,
                    rec.inh,
                    k.scan_flags.get(i).copied().unwrap_or(0),
                ))
            })
        else {
            return;
        };
        if !retained_keep::scan::dynamic_ok(self, i, scan_flags) || self.subtree_exiting(i) {
            return;
        }
        if p.abs_idx != rec_inst0 || self.instances.len() as u32 != rec_inst0 + 1 {
            return;
        }
        let Some(inst) = self.instances.get(p.abs_idx as usize) else {
            return;
        };
        if inst.kind() != Some(Kind::Rect)
            || inst.params[0] != 0.0
            || inst.params[2] != 0.0
            || inst.params[3].to_bits() != p.o.to_bits()
            || inst.fill[3] <= 0.0005
        {
            return;
        }
        let slot = DirectFillSlot {
            keep_frame,
            epoch: node_epoch,
            own: rec_own,
            inh: rec_inh,
            scale_bits: self.env.scale.to_bits(),
            srgb: self.paint.srgb_blend,
            rel_inst: 0,
            o: p.o,
            was_opaque: p.was_opaque,
            presented_hash: presented_non_fill_hash(&presented),
            non_fill_hash: instance_non_fill_hash(inst),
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
            || self.paint.has_custom_layer_draws()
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
        if k.direct_fill_slots.is_empty()
            || !k.recording
            || k.cycles.has_open_cycle()
            || k.cycles.retained_conflict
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
        let host_carets = self.paint.host_carets();
        let mut patches = [PendingPatch {
            node_id: NodeId(0),
            abs_idx: 0,
            new_fill: [0.0; 4],
            new_fill_bits: [0; 4],
        }; MAX_DIRECT_FILL_PATCHES];

        for idx in 0..count {
            let (i, node_id) = self.frame.last_latch_direct_fills[idx];
            if i == app_root || !self.is_unlifted_shape_leaf(i) {
                return false;
            }
            let Some(n) = self.tree.get_node(i).filter(|n| n.id == node_id) else {
                return false;
            };
            let scan_flags = k.scan_flags.get(i).copied().unwrap_or(0);
            if !retained_keep::scan::static_ok_ignoring_live(n)
                || !retained_keep::scan::dynamic_ok(self, i, scan_flags)
                || self.subtree_exiting(i)
                || !has_only_direct_fill_bindings(n)
            {
                return false;
            }
            let Some(rec) = k.recs.get(i) else {
                return false;
            };
            let rec_inst = rec.inst(&k.rec_extras);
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
            // Do not require `rec.keep()` here: `keep_scan::static_ok` excludes every node with
            // `Live` bindings from ordinary `PaintKeep` reuse. Validate the single-rect record's
            // own invariants directly instead.
            if rec.id != node_id
                || rec.end as usize != i + 1
                || rec.capture_slot() != 0
                || rec.has_marker()
                || rec.epoch != n.epoch
                || rec.own != slot.own
                || rec.inh != slot.inh
                || slot.keep_frame != k.frame
                || slot.epoch != n.epoch
                || slot.scale_bits != scale_bits
                || slot.srgb != srgb
                || slot.rel_inst != 0
                || rec_inst[1].saturating_sub(rec_inst[0]) != 1
                || inh.in_cache()
                || inh.skip_paint()
                || inh.anchor_hidden()
                || self.paint.inh_mod_of(&inh).turn != 0
                || self.paint.inh_cold_of(&inh).blur != 0.0
                || in_cached_subtree
                || retained_keep::scan::own_key(self, i) != slot.own
                || self.scene.store().is_animating(node_id, P_FILL)
                || self.scene.exact_rest(node_id).is_some()
                || !self.scene.presented(node_id).is_some_and(|p| {
                    p.phase == rune_motion::Phase::Present
                        && p.blur == 0.0
                        && p.mask.is_none()
                        && presented_non_fill_hash(&p) == slot.presented_hash
                })
            {
                return false;
            }
            let abs_idx = rec_inst[0] as usize;
            if abs_idx >= inst_len || rec_inst[1] as usize > inst_len {
                return false;
            }
            if patches[..idx]
                .iter()
                .any(|p| p.node_id == node_id || p.abs_idx == abs_idx)
            {
                return false;
            }
            let wrapped_in_layer = abs_idx > 0
                && self
                    .instances
                    .get(abs_idx - 1)
                    .is_some_and(|q| q.kind() == Some(Kind::Layer))
                && self
                    .instances
                    .get(abs_idx + 1)
                    .is_some_and(|q| q.kind() == Some(Kind::LayerEnd));
            if wrapped_in_layer {
                return false;
            }
            let q = &self.instances[abs_idx];
            if q.kind() != Some(Kind::Rect)
                || q.params[0] != 0.0
                || q.params[2] != 0.0
                || q.params[3].to_bits() != slot.o.to_bits()
                || q.fill.map(f32::to_bits) != slot.painted_fill_bits
                || instance_non_fill_hash(q) != slot.non_fill_hash
                || shape_patch::slice_overlaps_host_dot_cycles(std::slice::from_ref(q), host_dots)
                || shape_patch::slice_overlaps_host_carets(std::slice::from_ref(q), host_carets)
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
            patches[idx] = PendingPatch {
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
            #[cfg(any(test, feature = "test-helpers"))]
            {
                k.direct_live_fill_patches = k.direct_live_fill_patches.saturating_add(1);
            }
        } else {
            k.record_idle_skip();
        }
        true
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub trait PaintContentLiveFillCoreExt {
    fn record_pending_direct_fill(&mut self, pending: PendingDirectFill);
    fn finish_direct_fill_slot(&mut self, i: usize, direct_ok: bool);
    fn prune_direct_fill_slots(&mut self);
    fn try_patch_direct_live_fills_impl(&mut self) -> bool;
}
