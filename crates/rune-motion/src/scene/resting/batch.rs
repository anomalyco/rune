//! Parent-batched BFS presentation for `present_pending_resting` fast paths (single maximal root
//! or sibling roots sharing one parent). Pushing one 48-byte [`RestingBatch`] per non-leaf parent
//! avoids per-child `VecDeque` traffic for leaves while preserving strict BFS emission order.

use std::collections::VecDeque;

use super::present::RestingBfsItem;
use super::*;
use crate::scene::sparse;
use crate::snap::SnapScale;

/// Parent-level BFS work item representing one contiguous resting sibling list.
/// Pushed only for nodes with `first_child != NONE`, skipping queue traffic for leaves.
#[derive(Clone, Copy)]
pub(in crate::scene) struct RestingBatch {
    old_ox: f64,
    old_oy: f64,
    new_ox: f64,
    new_oy: f64,
    parent_id: NodeId,
    first_child: u32,
    parent_presented: bool,
    anc_parent_intent: u8,
}

const _: () = assert!(core::mem::size_of::<RestingBatch>() <= 48);

/// Debug-only counter verifying every `pending_frames` entry not removed by promotion is consumed
/// before `pending_frames.clear()`. Zero-sized in release builds.
#[derive(Default)]
pub(super) struct PendingCounter {
    #[cfg(debug_assertions)]
    count: usize,
}

impl PendingCounter {
    #[inline(always)]
    pub(super) fn inc(&mut self) {
        #[cfg(debug_assertions)]
        {
            self.count += 1;
        }
    }

    #[inline(always)]
    pub(super) fn assert_eq(self, expected: usize) {
        #[cfg(debug_assertions)]
        debug_assert_eq!(self.count, expected);
        #[cfg(not(debug_assertions))]
        let _ = expected;
    }
}

impl Scene {
    /// Applies a queued pending frame on resting slot `r` using a non-mutating `get` lookup
    /// (paired with a single `pending_frames.clear()` on pass exit) and computes its edge-rounded
    /// display frame once.
    #[inline]
    pub(super) fn apply_pending_resting_frame(
        &mut self,
        r: u32,
        old_frame: Rect,
        consumed: &mut PendingCounter,
    ) -> (Rect, Rect) {
        let (next, changed) = if let Some(&pf) = self.resting.pending_frames.get(&r) {
            consumed.inc();
            (pf, pf != old_frame)
        } else {
            (old_frame, false)
        };
        let (disp, is_edge) = sparse::resolve_edge_frame(next);
        let slot = &mut self.resting.nodes[r as usize];
        slot.frame = next;
        slot.set_pending_frame(false);
        slot.set_edge_frame(is_edge);
        if changed {
            self.bump_frame_land_gen();
        }
        (next, disp)
    }

    /// Builds and records a [`Presented`] snapshot for a presented resting node.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_resting_snapshot(
        &mut self,
        rn: &RestingNode,
        parent_id: Option<NodeId>,
        disp: Rect,
        new_ox: f64,
        new_oy: f64,
        fl: u32,
        snap_scale: SnapScale,
    ) {
        let shown = Rect::new(new_ox as f32, new_oy as f32, disp.w, disp.h);
        let (radius, fill) = self.visuals.get(rn.visual, rn.id);
        self.push_changed_snapshot(Presented {
            node: rn.id,
            parent: parent_id,
            rect: snap_scale.snap_rect(shown),
            opacity: rn.opacity.clamp(0.0, 1.0),
            transform: Transform {
                translate: Vec2::ZERO,
                scale: Vec2::new(1.0, 1.0),
                rotate: 0.0,
            },
            anchor: Vec2::new(shown.x + 0.5 * shown.w, shown.y + 0.5 * shown.h),
            blur: 0.0,
            radius,
            fill,
            mask: Mask::default(),
            phase: Phase::Present,
            in_flow: true,
            flags: fl,
            draw: 1.0,
        });
    }

    /// Presents one or more maximal pending resting roots that all share `p0` as their immediate
    /// parent (so they share one depth and parent pose), walking a reusable flat
    /// `Vec<RestingBatch>` with a read cursor. When `ordered_roots` is `None`, sibling order is
    /// read directly from `p0`'s resting child list (`slots_reordered == true`).
    pub(super) fn present_pending_resting_batch(
        &mut self,
        p0: u32,
        ordered_roots: Option<&[u32]>,
        scale: f32,
        consumed: &mut PendingCounter,
    ) {
        let (pox, poy, parent_id, parent_presented) = match decode_slot(p0) {
            None => (0.0, 0.0, None, true),
            Some(SlotRef::Active(ap)) => {
                let an = &self.nodes[ap];
                if !an.last.is_presented() {
                    (0.0, 0.0, Some(an.id), false)
                } else {
                    let ar = &self.rests[ap];
                    (ar.origin_x, ar.origin_y, Some(an.id), true)
                }
            }
            Some(SlotRef::Resting(pr)) => {
                let pid = Some(self.resting.nodes[pr].id);
                if let Some(pose) = self.resting_world_pose(pr) {
                    (pose.origin_x64, pose.origin_y64, pid, true)
                } else {
                    (0.0, 0.0, pid, false)
                }
            }
        };
        let snap_scale = SnapScale::new(scale);
        let mut emit_snap = self.wants_changed_snapshot();
        let mut batches = core::mem::take(&mut self.resting.batch_queue);
        batches.clear();
        if let Some(roots) = ordered_roots {
            for &r in roots {
                let rn = self.resting.nodes[r as usize];
                self.emit_resting_batch_node(
                    r,
                    rn,
                    pox,
                    poy,
                    pox,
                    poy,
                    parent_id,
                    parent_presented,
                    false,
                    0,
                    snap_scale,
                    &mut emit_snap,
                    &mut batches,
                    consumed,
                );
            }
        } else {
            let mut c = match decode_slot(p0) {
                None => self.resting.root_head,
                Some(SlotRef::Resting(pr)) => self.resting.nodes[pr].first_child,
                Some(SlotRef::Active(ap)) => self
                    .resting
                    .active_children
                    .get(&(ap as u32))
                    .map_or(NONE, |&(f, _)| f),
            };
            while c != NONE {
                let rn = self.resting.nodes[c as usize];
                let next_sib = rn.next_sibling;
                if rn.has_pending_frame() {
                    self.emit_resting_batch_node(
                        c,
                        rn,
                        pox,
                        poy,
                        pox,
                        poy,
                        parent_id,
                        parent_presented,
                        false,
                        0,
                        snap_scale,
                        &mut emit_snap,
                        &mut batches,
                        consumed,
                    );
                }
                c = next_sib;
            }
        }
        self.drain_resting_batches::<false>(snap_scale, &mut emit_snap, &mut batches, consumed);
        batches.clear();
        self.resting.batch_queue = batches;
    }

    /// Drains the remaining all-cascading `resting_queue` tail from `present_mixed` through the
    /// reusable flat `batch_queue` once all active queues and seeds are empty (`!scale_changed`).
    ///
    /// Preserves exact FIFO level-by-level BFS order because `resting_queue` is already sorted in
    /// `(depth, BfsKey)` order across depths `{d, d + 1}`, so every pushed child batch starts at
    /// depth `>= d + 1` strictly after queued depth-`d + 1` items.
    pub(super) fn drain_mixed_resting_tail(
        &mut self,
        resting_queue: &mut VecDeque<RestingBfsItem>,
        snap_scale: SnapScale,
        consumed: &mut PendingCounter,
    ) {
        let mut emit_snap = self.wants_changed_snapshot();
        let mut batches = core::mem::take(&mut self.resting.batch_queue);
        batches.clear();
        while let Some(item) = resting_queue.pop_front() {
            debug_assert!(item.cascading && !item.is_root);
            debug_assert!(item.anc_parent_intent <= u32::from(u8::MAX));
            let rn = self.resting.nodes[item.slot as usize];
            let parent_id = if emit_snap && rn.is_alive() {
                match decode_slot(rn.parent) {
                    None => None,
                    Some(SlotRef::Active(ap)) => Some(self.nodes[ap].id),
                    Some(SlotRef::Resting(pr)) => Some(self.resting.nodes[pr].id),
                }
            } else {
                None
            };
            self.emit_resting_batch_node(
                item.slot,
                rn,
                item.old_parent_ox,
                item.old_parent_oy,
                item.new_parent_ox,
                item.new_parent_oy,
                parent_id,
                item.parent_presented,
                true,
                item.anc_parent_intent as u8,
                snap_scale,
                &mut emit_snap,
                &mut batches,
                consumed,
            );
        }
        self.drain_resting_batches::<true>(snap_scale, &mut emit_snap, &mut batches, consumed);
        batches.clear();
        self.resting.batch_queue = batches;
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn drain_resting_batches<const HAS_INTENT: bool>(
        &mut self,
        snap_scale: SnapScale,
        emit_snap: &mut bool,
        batches: &mut Vec<RestingBatch>,
        consumed: &mut PendingCounter,
    ) {
        let mut read = 0usize;
        while read < batches.len() {
            let batch = batches[read];
            read += 1;
            let pid = Some(batch.parent_id);
            let mut ch = batch.first_child;
            while ch != NONE {
                let rn = self.resting.nodes[ch as usize];
                let next_sib = rn.next_sibling;
                if !self.resting.is_presented(&rn) {
                    debug_assert!(!rn.has_pending_frame() && !rn.has_subtree_pending());
                    if batch.parent_presented && !rn.ancestor_presented() {
                        self.resting.nodes[ch as usize].set_ancestor_presented(true);
                    }
                    ch = next_sib;
                    continue;
                }
                self.emit_resting_batch_node(
                    ch,
                    rn,
                    batch.old_ox,
                    batch.old_oy,
                    batch.new_ox,
                    batch.new_oy,
                    pid,
                    batch.parent_presented,
                    true,
                    if HAS_INTENT { batch.anc_parent_intent } else { 0 },
                    snap_scale,
                    emit_snap,
                    batches,
                    consumed,
                );
                ch = next_sib;
            }
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn emit_resting_batch_node(
        &mut self,
        r: u32,
        rn: RestingNode,
        old_pox: f64,
        old_poy: f64,
        new_pox: f64,
        new_poy: f64,
        parent_id: Option<NodeId>,
        parent_presented: bool,
        parent_dirty: bool,
        anc_parent_intent: u8,
        snap_scale: SnapScale,
        emit_snap: &mut bool,
        batches: &mut Vec<RestingBatch>,
        consumed: &mut PendingCounter,
    ) {
        if !rn.is_alive() {
            return;
        }
        if rn.has_subtree_pending() {
            self.resting.nodes[r as usize].set_subtree_pending(false);
        }
        debug_assert!(self.resting.is_presented(&rn));
        let old_frame = rn.frame;
        let (own_dirty, new_frame, own_disp) = if rn.has_pending_frame() {
            let (next, disp) = self.apply_pending_resting_frame(r, old_frame, consumed);
            (true, next, Some(disp))
        } else {
            (false, old_frame, None)
        };
        if !parent_presented {
            if rn.first_child != NONE {
                batches.push(RestingBatch {
                    old_ox: 0.0,
                    old_oy: 0.0,
                    new_ox: 0.0,
                    new_oy: 0.0,
                    parent_id: rn.id,
                    first_child: rn.first_child,
                    parent_presented: false,
                    anc_parent_intent: 0,
                });
            }
            return;
        }
        debug_assert!(parent_dirty || own_dirty);
        let old_ox = old_pox + f64::from(old_frame.x);
        let old_oy = old_poy + f64::from(old_frame.y);
        let new_ox = new_pox + f64::from(new_frame.x);
        let new_oy = new_poy + f64::from(new_frame.y);
        if rn.ancestor_presented() != parent_dirty {
            self.resting.nodes[r as usize].set_ancestor_presented(parent_dirty);
        }
        if *emit_snap {
            let disp = own_disp.unwrap_or_else(|| rn.display_frame());
            let fl = if parent_dirty {
                flags::ANCESTOR_ANIMATED | (u32::from(anc_parent_intent) << 16)
            } else {
                flags::ANIMATED
            };
            self.emit_resting_snapshot(&rn, parent_id, disp, new_ox, new_oy, fl, snap_scale);
            *emit_snap = self.wants_changed_snapshot();
        } else {
            self.record_changed_id_only(rn.id);
        }
        let orig_changed = old_ox.to_bits() != new_ox.to_bits() || old_oy.to_bits() != new_oy.to_bits();
        if own_dirty || orig_changed {
            self.paint_changed.push(rn.id);
        }
        if orig_changed && !self.slot_to_scene.is_empty() {
            self.origin_moved.push(rn.id);
        }
        if rn.first_child != NONE {
            batches.push(RestingBatch {
                old_ox,
                old_oy,
                new_ox,
                new_oy,
                parent_id: rn.id,
                first_child: rn.first_child,
                parent_presented: true,
                anc_parent_intent,
            });
        }
    }
}
