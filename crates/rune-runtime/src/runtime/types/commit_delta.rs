#![forbid(unsafe_code)]
//! Per-commit `O(|dirty|)` slot delta lists and rollback undo journal for in-place `commit/`.
//!
//! Both types retain their backing `Vec` capacities across [`CommitDelta::clear`] and
//! [`CommitUndo::clear`] so steady-state commits allocate zero heap bytes, while `trim()` shrinks
//! oversized buffers back to a small warm floor.

use super::{Node, NodeSlot, SlotTopo};
use crate::runtime::rest::shrink_vec;

const DELTA_TRIM_FLOOR: usize = 64;
const UNDO_TRIM_FLOOR: usize = 32;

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
        self.inserted.clear();
        self.updated.clear();
        self.removed.clear();
        self.topo_changed.clear();
        self.parked.clear();
        self.unparked.clear();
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

/// Single reversible mutation recorded by a tentative in-place commit pass for `O(|dirty|)`
/// rollback (e.g. `discard_measured`, `measure_retry`, and `MeasureMode::Light` probes).
#[derive(Clone)]
#[doc(hidden)]
pub enum UndoOp {
    /// Remove a slot newly inserted during the aborted pass.
    RemoveInserted { slot: NodeSlot },
    /// Restore a slot's previous [`Node`] payload after an in-place update.
    RestoreNode { slot: NodeSlot, prev: Node },
    /// Restore a slot's previous [`SlotTopo`] links after a topology mutation.
    RestoreTopo { slot: NodeSlot, prev: SlotTopo },
    /// Restore a slot's previous root-space `[x0, y0]` origin entry.
    RestoreRootOrigin { slot: NodeSlot, prev: [f32; 2] },
    /// Restore the tree's previous root slot handle.
    RestoreRootSlot { prev: Option<NodeSlot> },
}

/// Reusable undo journal paired with [`CommitDelta`] for `O(|dirty|)` commit rollback.
///
/// Allocates zero heap bytes when empty/unused and retains backing capacity across
/// [`CommitUndo::clear`].
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct CommitUndo {
    #[doc(hidden)] pub ops: Vec<UndoOp>,
}

impl CommitUndo {
    /// Appends one reversible mutation to the journal.
    #[inline]
    #[doc(hidden)]
    pub fn push(&mut self, op: UndoOp) {
        self.ops.push(op);
    }

    /// Drops recorded undo entries while retaining the backing `Vec` capacity.
    #[inline]
    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.ops.clear();
    }

    /// Returns `true` when no undo operations are recorded.
    #[inline]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Number of recorded undo operations.
    #[inline]
    #[doc(hidden)]
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Inline backing `Vec<UndoOp>` capacity in bytes.
    #[inline]
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        self.ops.capacity().saturating_mul(size_of::<UndoOp>())
    }

    /// Shrinks excess capacity above `max(len * 2, 32)` while preserving recorded entries.
    #[inline]
    #[doc(hidden)]
    pub fn trim(&mut self) {
        shrink_vec(&mut self.ops, UNDO_TRIM_FLOOR);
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
    use rune_motion::NodeId;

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
    fn commit_undo_tracks_ops_retains_capacity_and_trims() {
        let mut undo = CommitUndo::default();
        assert!(undo.is_empty());
        assert_eq!(undo.len(), 0);
        assert_eq!(undo.heap_bytes(), 0);

        for i in 0..256 {
            undo.push(UndoOp::RemoveInserted { slot: i });
        }
        undo.push(UndoOp::RestoreNode { slot: 1, prev: bare_node(42) });
        undo.push(UndoOp::RestoreTopo { slot: 1, prev: SlotTopo::EMPTY });
        undo.push(UndoOp::RestoreRootOrigin { slot: 1, prev: [1.0, 2.0] });
        undo.push(UndoOp::RestoreRootSlot { prev: Some(0) });
        assert!(!undo.is_empty());
        assert_eq!(undo.len(), 260);
        let peak_cap = undo.ops.capacity();
        let peak_bytes = undo.heap_bytes();
        assert!(peak_bytes >= 260 * size_of::<UndoOp>());

        undo.clear();
        assert!(undo.is_empty());
        assert_eq!(undo.len(), 0);
        assert_eq!(undo.ops.capacity(), peak_cap);

        undo.trim();
        assert!(undo.is_empty());
        assert!(undo.heap_bytes() < peak_bytes);
        assert!(undo.ops.capacity() >= UNDO_TRIM_FLOOR);
    }
}
