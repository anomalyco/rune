#![forbid(unsafe_code)]
//! Per-commit `O(|dirty|)` slot delta lists and rollback undo journal for in-place `commit/`.
//!
//! Both types retain their backing `Vec` capacities across [`CommitDelta::clear`] and
//! [`CommitUndo::clear`] so steady-state commits allocate zero heap bytes, while `trim()` shrinks
//! oversized buffers back to a small warm floor.

use super::{MRect, Node, NodeId, NodeSlot, SlotTopo};
use crate::runtime::rest::shrink_vec;

const DELTA_TRIM_FLOOR: usize = 64;
const UNDO_TRIM_FLOOR: usize = 32;
const OVERSIZED_CAP: usize = 4096;

/// Flag packed into [`CommitUndo::unparked`] / [`CommitUndo::unparked_exiting`] `prev_flags`
/// marking a root of the unparked entry whose `parent_idx` must reset to `None` on rollback.
pub(super) const UNPARKED_ROOT_BIT: u32 = 1 << 0;
/// Flag packed into [`CommitUndo::unparked`] / [`CommitUndo::unparked_exiting`] `prev_flags`
/// recording the node's prior `NodeLayoutFlags::LAYOUT_RELEASED` bit for rollback.
pub(super) const UNPARKED_LAYOUT_RELEASED_BIT: u32 = 1 << 1;

const _: () = assert!(
    (super::NodeFlags::EPOCH_IGNORE & (UNPARKED_ROOT_BIT | UNPARKED_LAYOUT_RELEASED_BIT)) == 0
);

#[inline(always)]
fn clear_shrink_oversized<T>(v: &mut Vec<T>, floor: usize) {
    v.clear();
    if v.capacity() > OVERSIZED_CAP {
        v.shrink_to(floor);
    }
}

/// Slots touched during a single in-place commit pass (`O(|dirty|)`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct CommitDelta {
    #[doc(hidden)] pub inserted: Vec<NodeSlot>,
    #[doc(hidden)] pub updated: Vec<NodeSlot>,
    #[doc(hidden)] pub removed: Vec<NodeSlot>,
    #[doc(hidden)] pub topo_changed: Vec<NodeSlot>,
    #[doc(hidden)] pub parked: Vec<NodeSlot>,
    #[doc(hidden)] pub unparked: Vec<NodeSlot>,
}

impl CommitDelta {
    /// Empties every slot list while retaining backing capacities for reuse.
    #[inline]
    #[doc(hidden)]
    pub fn clear(&mut self) {
        clear_shrink_oversized(&mut self.inserted, DELTA_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.updated, DELTA_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.removed, DELTA_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.topo_changed, DELTA_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.parked, DELTA_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.unparked, DELTA_TRIM_FLOOR);
    }

    /// Returns `true` when no slot was recorded in any delta list.
    #[inline]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.inserted.is_empty()
            && self.updated.is_empty()
            && self.removed.is_empty()
            && self.topo_changed.is_empty()
            && self.parked.is_empty()
            && self.unparked.is_empty()
    }

    /// Inline backing `Vec` capacity in bytes across all six delta lists.
    #[inline]
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        (self.inserted.capacity()
            + self.updated.capacity()
            + self.removed.capacity()
            + self.topo_changed.capacity()
            + self.parked.capacity()
            + self.unparked.capacity())
        .saturating_mul(size_of::<NodeSlot>())
    }

    /// Shrinks excess capacity above `max(len * 2, 64)` while preserving existing entries.
    #[inline]
    #[doc(hidden)]
    pub fn trim(&mut self) {
        shrink_vec(&mut self.inserted, DELTA_TRIM_FLOOR);
        shrink_vec(&mut self.updated, DELTA_TRIM_FLOOR);
        shrink_vec(&mut self.removed, DELTA_TRIM_FLOOR);
        shrink_vec(&mut self.topo_changed, DELTA_TRIM_FLOOR);
        shrink_vec(&mut self.parked, DELTA_TRIM_FLOOR);
        shrink_vec(&mut self.unparked, DELTA_TRIM_FLOOR);
    }
}

/// Reusable typed parallel SoA undo journal paired with [`CommitDelta`] for `O(|dirty|)` commit
/// rollback (e.g. `discard_measured`, `measure_retry`, and tentative probes).
///
/// Storing each mutation kind in its own `Vec` avoids wide enum padding and skips `Node` drops on
/// topology/origin-only entries. Allocates zero heap bytes when empty/unused and retains backing
/// capacities across [`CommitUndo::clear`].
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct CommitUndo {
    #[doc(hidden)] pub inserted: Vec<NodeSlot>,
    #[doc(hidden)] pub updated_nodes: Vec<(NodeSlot, Node)>,
    /// Prior `NodeFlags::EPOCH_IGNORE` (`REBUILT | REPAINTED | VIRTUAL_MOUNT`) bits for
    /// flag-only reused-slot updates, avoiding full `Node` clones.
    #[doc(hidden)] pub commit_flags: Vec<(NodeSlot, u32)>,
    #[doc(hidden)] pub removed: Vec<(NodeSlot, Node, SlotTopo, [f32; 2], bool)>,
    #[doc(hidden)] pub topo: Vec<(NodeSlot, SlotTopo)>,
    #[doc(hidden)] pub origins: Vec<(NodeSlot, [f32; 2])>,
    #[doc(hidden)] pub overrides: Vec<(NodeId, Option<MRect>)>,
    #[doc(hidden)] pub exiting_changed: Vec<(NodeSlot, bool)>,
    #[doc(hidden)] pub index_ops: Vec<(NodeId, Option<NodeSlot>)>,
    #[doc(hidden)] pub built_prev_ids: Vec<(NodeSlot, Option<NodeId>)>,
    #[doc(hidden)] pub parked_staged: Vec<NodeSlot>,
    #[doc(hidden)] pub unparked: Vec<(NodeSlot, u32, u32)>,
    #[doc(hidden)] pub unparked_exiting: Vec<(NodeSlot, SlotTopo, u32, u32)>,
    #[doc(hidden)] pub overwritten_parked: Vec<(NodeSlot, Node, SlotTopo)>,
    #[doc(hidden)] pub exiting_slots_snapshot: Vec<NodeSlot>,
    #[doc(hidden)] pub saved_slot_len: usize,
    #[doc(hidden)] pub saved_root_slot: Option<NodeSlot>,
    #[doc(hidden)] pub saved_app_root: usize,
    #[doc(hidden)] pub saved_present_count: usize,
    #[doc(hidden)] pub saved_live_count: usize,
    #[doc(hidden)] pub saved_implicit_static_count: usize,
    #[doc(hidden)] pub saved_exiting_slots: bool,
    #[doc(hidden)] pub saved_valid: bool,
}

impl CommitUndo {
    /// Records the pre-commit scalar tree header counters and marks them valid.
    #[inline]
    #[doc(hidden)]
    pub fn save_scalars(
        &mut self,
        slot_len: usize,
        root_slot: Option<NodeSlot>,
        app_root: usize,
        present_count: usize,
        live_count: usize,
    ) {
        self.saved_slot_len = slot_len;
        self.saved_root_slot = root_slot;
        self.saved_app_root = app_root;
        self.saved_present_count = present_count;
        self.saved_live_count = live_count;
        self.saved_valid = true;
    }

    /// Lazily snapshots the pre-commit exiting slots once per tentative commit pass.
    ///
    /// Guarded by `saved_exiting_slots` (not `!exiting_slots_snapshot.is_empty()`) so an
    /// initially empty snapshot is preserved and restored on rollback.
    #[inline]
    #[doc(hidden)]
    pub fn save_exiting_slots(&mut self, iter: impl Iterator<Item = NodeSlot>) {
        if !self.saved_exiting_slots {
            self.exiting_slots_snapshot.clear();
            self.exiting_slots_snapshot.extend(iter);
            self.saved_exiting_slots = true;
        }
    }

    /// Records a slot newly inserted during the tentative commit pass.
    #[inline]
    #[doc(hidden)]
    pub fn record_inserted(&mut self, slot: NodeSlot) {
        self.inserted.push(slot);
    }

    /// Records a slot's previous [`Node`] payload prior to an in-place update.
    #[inline]
    #[doc(hidden)]
    pub fn record_updated_node(&mut self, slot: NodeSlot, prev: Node) {
        self.updated_nodes.push((slot, prev));
    }

    /// Records a slot's prior `NodeFlags::EPOCH_IGNORE` bits without cloning `Node`.
    #[inline]
    #[doc(hidden)]
    pub fn record_commit_flags(&mut self, slot: NodeSlot, prev_bits: u32) {
        self.commit_flags.push((slot, prev_bits));
    }

    /// Records a removed slot's prior payload, topology links, origin, and exiting flag.
    #[inline]
    #[doc(hidden)]
    pub fn record_removed(
        &mut self,
        slot: NodeSlot,
        prev: Node,
        topo: SlotTopo,
        origin: [f32; 2],
        was_exiting: bool,
    ) {
        self.removed.push((slot, prev, topo, origin, was_exiting));
    }

    /// Records a slot's previous [`SlotTopo`] links prior to a topology mutation.
    #[inline]
    #[doc(hidden)]
    pub fn record_topo(&mut self, slot: NodeSlot, prev: SlotTopo) {
        self.topo.push((slot, prev));
    }

    /// Records a slot's previous root-space `[x0, y0]` origin entry.
    #[inline]
    #[doc(hidden)]
    pub fn record_origin(&mut self, slot: NodeSlot, prev: [f32; 2]) {
        self.origins.push((slot, prev));
    }

    /// Records a node's previous sparse `local_overrides` entry (`None` if previously absent).
    #[inline]
    #[doc(hidden)]
    pub fn record_override(&mut self, id: NodeId, prev: Option<MRect>) {
        self.overrides.push((id, prev));
    }

    /// Records a slot's previous exiting state prior to toggling `EXITING`.
    #[inline]
    #[doc(hidden)]
    pub fn record_exiting_changed(&mut self, slot: NodeSlot, prev_exiting: bool) {
        self.exiting_changed.push((slot, prev_exiting));
    }

    /// Records a `node_index` entry's previous slot binding (`None` if previously absent).
    #[inline]
    #[doc(hidden)]
    pub fn record_index_op(&mut self, id: NodeId, prev: Option<NodeSlot>) {
        self.index_ops.push((id, prev));
    }

    /// Records a `built_prev_ids` entry's previous value (`None` if previously absent).
    #[inline]
    #[doc(hidden)]
    pub fn record_built_prev_id(&mut self, slot: NodeSlot, prev: Option<NodeId>) {
        self.built_prev_ids.push((slot, prev));
    }

    /// Records a slot staged for parking in place during the tentative commit pass.
    #[inline]
    #[doc(hidden)]
    pub fn record_parked_staged(&mut self, slot: NodeSlot) {
        self.parked_staged.push(slot);
    }

    /// Records a non-exiting parked slot unparked in place during the tentative commit pass.
    #[inline]
    #[doc(hidden)]
    pub fn record_unparked(&mut self, slot: NodeSlot, prev_epoch: u32, prev_flags: u32) {
        self.unparked.push((slot, prev_epoch, prev_flags));
    }

    /// Records a `PARKED_EXITING` slot unparked in place during the tentative commit pass.
    #[inline]
    #[doc(hidden)]
    pub fn record_unparked_exiting(
        &mut self,
        slot: NodeSlot,
        parked_topo: SlotTopo,
        prev_epoch: u32,
        prev_flags: u32,
    ) {
        self.unparked_exiting.push((slot, parked_topo, prev_epoch, prev_flags));
    }

    /// Records a parked slot's prior `(Node, SlotTopo)` displaced by a normal insert or revive.
    #[inline]
    #[doc(hidden)]
    pub fn record_overwritten_parked(&mut self, slot: NodeSlot, prev_node: Node, prev_topo: SlotTopo) {
        self.overwritten_parked.push((slot, prev_node, prev_topo));
    }

    /// Drops recorded undo entries and clears saved scalars while retaining backing `Vec`
    /// capacities for reuse.
    #[inline]
    #[doc(hidden)]
    pub fn clear(&mut self) {
        clear_shrink_oversized(&mut self.inserted, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.updated_nodes, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.commit_flags, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.removed, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.topo, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.origins, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.overrides, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.exiting_changed, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.index_ops, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.built_prev_ids, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.parked_staged, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.unparked, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.unparked_exiting, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.overwritten_parked, UNDO_TRIM_FLOOR);
        clear_shrink_oversized(&mut self.exiting_slots_snapshot, UNDO_TRIM_FLOOR);
        self.saved_slot_len = 0;
        self.saved_root_slot = None;
        self.saved_app_root = 0;
        self.saved_present_count = 0;
        self.saved_live_count = 0;
        self.saved_implicit_static_count = 0;
        self.saved_exiting_slots = false;
        self.saved_valid = false;
    }

    /// Returns `true` when no undo entries are recorded and saved scalars are unset.
    #[inline]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        !self.saved_valid
            && !self.saved_exiting_slots
            && self.inserted.is_empty()
            && self.updated_nodes.is_empty()
            && self.commit_flags.is_empty()
            && self.removed.is_empty()
            && self.topo.is_empty()
            && self.origins.is_empty()
            && self.overrides.is_empty()
            && self.exiting_changed.is_empty()
            && self.index_ops.is_empty()
            && self.built_prev_ids.is_empty()
            && self.parked_staged.is_empty()
            && self.unparked.is_empty()
            && self.unparked_exiting.is_empty()
            && self.overwritten_parked.is_empty()
            && self.exiting_slots_snapshot.is_empty()
    }

    /// Total number of recorded undo entries across all typed lists.
    #[inline]
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.inserted.len()
            + self.updated_nodes.len()
            + self.commit_flags.len()
            + self.removed.len()
            + self.topo.len()
            + self.origins.len()
            + self.overrides.len()
            + self.exiting_changed.len()
            + self.index_ops.len()
            + self.built_prev_ids.len()
            + self.parked_staged.len()
            + self.unparked.len()
            + self.unparked_exiting.len()
            + self.overwritten_parked.len()
    }

    /// Inline backing `Vec` capacity in bytes across all typed undo lists.
    #[inline]
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        self.inserted.capacity().saturating_mul(size_of::<NodeSlot>())
            .saturating_add(self.updated_nodes.capacity().saturating_mul(size_of::<(NodeSlot, Node)>()))
            .saturating_add(self.commit_flags.capacity().saturating_mul(size_of::<(NodeSlot, u32)>()))
            .saturating_add(self.removed.capacity().saturating_mul(size_of::<(NodeSlot, Node, SlotTopo, [f32; 2], bool)>()))
            .saturating_add(self.topo.capacity().saturating_mul(size_of::<(NodeSlot, SlotTopo)>()))
            .saturating_add(self.origins.capacity().saturating_mul(size_of::<(NodeSlot, [f32; 2])>()))
            .saturating_add(self.overrides.capacity().saturating_mul(size_of::<(NodeId, Option<MRect>)>()))
            .saturating_add(self.exiting_changed.capacity().saturating_mul(size_of::<(NodeSlot, bool)>()))
            .saturating_add(self.index_ops.capacity().saturating_mul(size_of::<(NodeId, Option<NodeSlot>)>()))
            .saturating_add(self.built_prev_ids.capacity().saturating_mul(size_of::<(NodeSlot, Option<NodeId>)>()))
            .saturating_add(self.parked_staged.capacity().saturating_mul(size_of::<NodeSlot>()))
            .saturating_add(self.unparked.capacity().saturating_mul(size_of::<(NodeSlot, u32, u32)>()))
            .saturating_add(self.unparked_exiting.capacity().saturating_mul(size_of::<(NodeSlot, SlotTopo, u32, u32)>()))
            .saturating_add(self.overwritten_parked.capacity().saturating_mul(size_of::<(NodeSlot, Node, SlotTopo)>()))
            .saturating_add(self.exiting_slots_snapshot.capacity().saturating_mul(size_of::<NodeSlot>()))
    }

    /// Shrinks excess capacity above `max(len * 2, 32)` on every list while preserving entries.
    #[inline]
    #[doc(hidden)]
    pub fn trim(&mut self) {
        shrink_vec(&mut self.inserted, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.updated_nodes, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.commit_flags, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.removed, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.topo, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.origins, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.overrides, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.exiting_changed, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.index_ops, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.built_prev_ids, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.parked_staged, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.unparked, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.unparked_exiting, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.overwritten_parked, UNDO_TRIM_FLOOR);
        shrink_vec(&mut self.exiting_slots_snapshot, UNDO_TRIM_FLOOR);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::el::{RoleTag, Visual, VisualFlags};
    use crate::runtime::types::{
        NodeColdSlot, NodeFlags, NodeGeomFlags, NodeKey, NodeLayoutFlags, NodePath, NodeTables,
        ParentIdx,
    };
    use rune_layout::SlotId;

    fn bare_node(id: u64) -> Node {
        Node {
            id: NodeId(id),
            path: NodePath::empty(),
            key: NodeKey::NONE,
            handlers: Default::default(),
            cold: NodeColdSlot::NONE,
            vis: Visual::default(),
            taffy: SlotId(0),
            epoch: 0,
            flags: NodeFlags::default(),
            parent_idx: ParentIdx::NONE,
            role_tag: RoleTag::GROUP,
            vis_flags: VisualFlags::default(),
            hover_within_idx: NodeTables::NO_HOVER_WITHIN,
            motion_idx: NodeTables::DEFAULT_MOTION,
            geom_flags: NodeGeomFlags::ZERO,
            layout_flags: NodeLayoutFlags::default(),
            lang_idx: NodeTables::NO_LANG,
        }
    }

    #[test]
    fn commit_delta_clear_retains_capacity_and_trim_shrinks() {
        let mut delta = CommitDelta::default();
        assert!(delta.is_empty());
        assert_eq!(delta.heap_bytes(), 0);

        delta.inserted.extend(0..512);
        delta.updated.push(3);
        delta.removed.push(4);
        delta.topo_changed.push(5);
        delta.parked.push(6);
        delta.unparked.push(7);
        assert!(!delta.is_empty());
        let peak_cap = delta.inserted.capacity();
        let peak_bytes = delta.heap_bytes();
        assert!(peak_cap >= 512);
        assert!(peak_bytes >= 512 * size_of::<NodeSlot>());

        delta.clear();
        assert!(delta.is_empty());
        assert_eq!(delta.inserted.capacity(), peak_cap);
        assert_eq!(delta.heap_bytes(), peak_bytes);

        delta.trim();
        assert!(delta.is_empty());
        assert!(delta.heap_bytes() < peak_bytes);
        assert!(delta.inserted.capacity() >= DELTA_TRIM_FLOOR);
    }

    #[test]
    fn commit_undo_soa_retains_capacity_resets_scalars_and_trims() {
        let mut undo = CommitUndo::default();
        assert!(undo.is_empty());
        assert_eq!(undo.len(), 0);
        assert_eq!(undo.heap_bytes(), 0);

        undo.save_scalars(10, Some(0), 1, 8, 9);
        assert!(!undo.is_empty());
        assert_eq!(undo.len(), 0);
        assert!(undo.saved_valid);
        assert_eq!(
            (undo.saved_slot_len, undo.saved_root_slot, undo.saved_app_root, undo.saved_present_count, undo.saved_live_count),
            (10, Some(0), 1, 8, 9),
        );
        undo.save_exiting_slots(std::iter::empty());
        assert!(undo.saved_exiting_slots && undo.exiting_slots_snapshot.is_empty());
        // Second snapshot call in the same pass keeps the initial empty snapshot.
        undo.save_exiting_slots([7, 8].into_iter());
        assert!(undo.exiting_slots_snapshot.is_empty());

        for i in 0..256 {
            undo.record_inserted(i);
            undo.record_topo(i, SlotTopo::EMPTY);
        }
        undo.record_updated_node(1, bare_node(42));
        undo.record_removed(2, bare_node(43), SlotTopo::EMPTY, [3.0, 4.0], true);
        undo.record_origin(1, [1.0, 2.0]);
        undo.record_override(NodeId(42), Some(MRect::new(1.0, 2.0, 3.0, 4.0)));
        undo.record_exiting_changed(2, false);
        undo.record_index_op(NodeId(42), Some(1));
        undo.record_built_prev_id(3, Some(NodeId(44)));
        assert!(!undo.is_empty());
        assert_eq!(undo.len(), 519);
        assert_eq!(undo.updated_nodes.len(), 1);
        assert_eq!(undo.removed.len(), 1);
        assert!(undo.removed[0].4);
        assert_eq!(undo.origins, vec![(1, [1.0, 2.0])]);
        assert_eq!(undo.exiting_changed, vec![(2, false)]);
        assert_eq!(undo.index_ops, vec![(NodeId(42), Some(1))]);
        assert_eq!(undo.built_prev_ids, vec![(3, Some(NodeId(44)))]);

        let peak_inserted_cap = undo.inserted.capacity();
        let peak_topo_cap = undo.topo.capacity();
        let peak_bytes = undo.heap_bytes();
        let min_bytes = 256 * size_of::<NodeSlot>()
            + 256 * size_of::<(NodeSlot, SlotTopo)>()
            + size_of::<(NodeSlot, Node)>()
            + size_of::<(NodeSlot, Node, SlotTopo, [f32; 2], bool)>();
        assert!(peak_bytes >= min_bytes);

        undo.clear();
        assert!(undo.is_empty());
        assert_eq!(undo.len(), 0);
        assert!(!undo.saved_valid);
        assert!(!undo.saved_exiting_slots);
        assert_eq!(undo.saved_slot_len, 0);
        assert_eq!(undo.saved_root_slot, None);
        assert_eq!(undo.saved_app_root, 0);
        assert_eq!(undo.saved_present_count, 0);
        assert_eq!(undo.saved_live_count, 0);
        assert_eq!(undo.inserted.capacity(), peak_inserted_cap);
        assert_eq!(undo.topo.capacity(), peak_topo_cap);
        assert_eq!(undo.heap_bytes(), peak_bytes);

        undo.trim();
        assert!(undo.is_empty());
        assert!(undo.heap_bytes() < peak_bytes);
        assert!(undo.inserted.capacity() >= UNDO_TRIM_FLOOR);
        assert!(undo.topo.capacity() >= UNDO_TRIM_FLOOR);
    }
}
