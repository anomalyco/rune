#![forbid(unsafe_code)]
//! Pre-commit sparse-tree snapshot overlay backed by [`CommitUndo`] for `commit/apply/`.
//!
//! [`OldTreeScratch`] indexes the earliest pre-commit entry per mutated slot in
//! `O(|undo| + |inserted|)` time and resets only touched slots in `O(|undo|)` time so steady-state
//! commits avoid cloning `TreeState` or clearing `O(slot_cap)` tables.

use std::iter::FusedIterator;

use super::topo::decode;
use super::{CommitUndo, HashMap, MRect, Node, NodeId, NodeSlot, SlotTopo};
use crate::runtime::rest::{shrink_map, shrink_vec};

const UNTOUCHED: u32 = u32::MAX;
const REMOVED_TAG: u32 = 1u32 << 31;
const INDEX_MASK: u32 = !REMOVED_TAG;
const EXIT_UNTOUCHED: u8 = 2;
const SCRATCH_TRIM_FLOOR: usize = 64;
const OVERRIDE_TRIM_FLOOR: usize = 16;

/// Reusable scratch tables indexing [`CommitUndo`] entries for [`OldTreeView`].
#[derive(Default)]
#[doc(hidden)]
pub struct OldTreeScratch {
    undo_node_idx: Vec<u32>,
    undo_topo_idx: Vec<u32>,
    undo_origin_idx: Vec<u32>,
    was_exiting_override: Vec<u8>,
    undo_overrides: HashMap<NodeId, Option<MRect>>,
    inserted_stamp: Vec<u32>,
    inserted_gen: u32,
    parked_stamp: Vec<u32>,
    parked_gen: u32,
    #[cfg(debug_assertions)]
    populated: bool,
}

impl OldTreeScratch {
    /// Populates the index tables from `undo` and `inserted` in `O(|undo| + |inserted|)` time,
    /// retaining the earliest pre-commit entry whenever a slot was mutated multiple times.
    ///
    /// Callers must pair every [`Self::populate`] with [`Self::reset`] once the view is dropped.
    #[doc(hidden)]
    pub fn populate(&mut self, cur_slot_len: usize, undo: &CommitUndo, inserted: &[NodeSlot]) {
        #[cfg(debug_assertions)]
        debug_assert!(!self.populated, "OldTreeScratch::populate called without reset");
        let saved_len = if undo.saved_valid { undo.saved_slot_len } else { 0 };
        let cap = cur_slot_len.max(saved_len);
        let has_rem = !undo.removed.is_empty();
        if (!undo.updated_nodes.is_empty() || has_rem) && self.undo_node_idx.len() < cap {
            self.undo_node_idx.resize(cap, UNTOUCHED);
        }
        if (!undo.topo.is_empty() || has_rem) && self.undo_topo_idx.len() < cap {
            self.undo_topo_idx.resize(cap, UNTOUCHED);
        }
        if (!undo.origins.is_empty() || has_rem) && self.undo_origin_idx.len() < cap {
            self.undo_origin_idx.resize(cap, UNTOUCHED);
        }
        if (!undo.exiting_changed.is_empty() || has_rem) && self.was_exiting_override.len() < cap {
            self.was_exiting_override.resize(cap, EXIT_UNTOUCHED);
        }
        self.inserted_gen = self.inserted_gen.wrapping_add(1);
        if self.inserted_gen == 0 {
            self.inserted_stamp.fill(0);
            self.inserted_gen = 1;
        }
        if !inserted.is_empty() || !undo.unparked.is_empty() {
            if self.inserted_stamp.len() < cap {
                self.inserted_stamp.resize(cap, 0);
            }
            let stamp = self.inserted_gen;
            for &s in inserted {
                if let Some(cell) = self.inserted_stamp.get_mut(s) {
                    *cell = stamp;
                }
            }
            for &(s, _, _) in &undo.unparked {
                if let Some(cell) = self.inserted_stamp.get_mut(s) {
                    *cell = stamp;
                }
            }
        }
        self.parked_gen = self.parked_gen.wrapping_add(1);
        if self.parked_gen == 0 {
            self.parked_stamp.fill(0);
            self.parked_gen = 1;
        }
        if !undo.parked_staged.is_empty() {
            if self.parked_stamp.len() < cap {
                self.parked_stamp.resize(cap, 0);
            }
            let stamp = self.parked_gen;
            for &s in &undo.parked_staged {
                if let Some(cell) = self.parked_stamp.get_mut(s) {
                    *cell = stamp;
                }
            }
        }
        for (i, (s, _)) in undo.updated_nodes.iter().enumerate() {
            let s = *s;
            debug_assert!(i < INDEX_MASK as usize);
            if let Some(cell) = self.undo_node_idx.get_mut(s)
                && *cell == UNTOUCHED
            {
                *cell = i as u32;
            }
        }
        for (i, &(s, _)) in undo.topo.iter().enumerate() {
            debug_assert!(i < INDEX_MASK as usize);
            if let Some(cell) = self.undo_topo_idx.get_mut(s)
                && *cell == UNTOUCHED
            {
                *cell = i as u32;
            }
        }
        for (i, &(s, _)) in undo.origins.iter().enumerate() {
            debug_assert!(i < INDEX_MASK as usize);
            if let Some(cell) = self.undo_origin_idx.get_mut(s)
                && *cell == UNTOUCHED
            {
                *cell = i as u32;
            }
        }
        for &(s, prev_exiting) in &undo.exiting_changed {
            if let Some(cell) = self.was_exiting_override.get_mut(s)
                && *cell == EXIT_UNTOUCHED
            {
                *cell = u8::from(prev_exiting);
            }
        }
        for (i, (s, _, _, _, was_exiting)) in undo.removed.iter().enumerate() {
            let s = *s;
            debug_assert!(i < INDEX_MASK as usize);
            let tagged = (i as u32) | REMOVED_TAG;
            if let Some(cell) = self.undo_node_idx.get_mut(s)
                && *cell == UNTOUCHED
            {
                *cell = tagged;
            }
            if let Some(cell) = self.undo_topo_idx.get_mut(s)
                && *cell == UNTOUCHED
            {
                *cell = tagged;
            }
            if let Some(cell) = self.undo_origin_idx.get_mut(s)
                && *cell == UNTOUCHED
            {
                *cell = tagged;
            }
            if let Some(cell) = self.was_exiting_override.get_mut(s)
                && *cell == EXIT_UNTOUCHED
            {
                *cell = u8::from(*was_exiting);
            }
        }
        if !undo.overrides.is_empty() {
            for &(id, prev) in &undo.overrides {
                self.undo_overrides.entry(id).or_insert(prev);
            }
        }
        #[cfg(debug_assertions)]
        {
            self.populated = true;
        }
    }

    /// Borrows a read-only pre-commit view over the current tree arrays and populated `undo`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn view<'a>(
        &'a self,
        cur_nodes: &'a [Node],
        cur_topo: &'a [SlotTopo],
        cur_origins: &'a [[f32; 2]],
        cur_overrides: &'a HashMap<NodeId, MRect>,
        cur_alive: Option<&'a [u64]>,
        undo: &'a CommitUndo,
    ) -> OldTreeView<'a> {
        let saved_slot_len = if undo.saved_valid { undo.saved_slot_len } else { cur_nodes.len() };
        OldTreeView {
            cur_nodes,
            cur_topo,
            cur_origins,
            cur_overrides,
            cur_alive,
            undo,
            scratch: self,
            saved_slot_len,
        }
    }

    /// Clears only the slots written during [`Self::populate`] in `O(|undo|)` time while retaining
    /// backing capacities for reuse across commits.
    #[doc(hidden)]
    pub fn reset(&mut self, undo: &CommitUndo) {
        for (s, _) in &undo.updated_nodes {
            if let Some(cell) = self.undo_node_idx.get_mut(*s) {
                *cell = UNTOUCHED;
            }
        }
        for &(s, _) in &undo.topo {
            if let Some(cell) = self.undo_topo_idx.get_mut(s) {
                *cell = UNTOUCHED;
            }
        }
        for &(s, _) in &undo.origins {
            if let Some(cell) = self.undo_origin_idx.get_mut(s) {
                *cell = UNTOUCHED;
            }
        }
        for &(s, _) in &undo.exiting_changed {
            if let Some(cell) = self.was_exiting_override.get_mut(s) {
                *cell = EXIT_UNTOUCHED;
            }
        }
        for (s, _, _, _, _) in &undo.removed {
            let s = *s;
            if let Some(cell) = self.undo_node_idx.get_mut(s) {
                *cell = UNTOUCHED;
            }
            if let Some(cell) = self.undo_topo_idx.get_mut(s) {
                *cell = UNTOUCHED;
            }
            if let Some(cell) = self.undo_origin_idx.get_mut(s) {
                *cell = UNTOUCHED;
            }
            if let Some(cell) = self.was_exiting_override.get_mut(s) {
                *cell = EXIT_UNTOUCHED;
            }
        }
        if !self.undo_overrides.is_empty() {
            self.undo_overrides.clear();
        }
        #[cfg(debug_assertions)]
        {
            self.populated = false;
        }
    }

    /// Retained heap capacity in bytes across all index arrays and the override map.
    #[inline]
    #[doc(hidden)]
    pub fn heap_bytes(&self) -> usize {
        (self.undo_node_idx.capacity()
            + self.undo_topo_idx.capacity()
            + self.undo_origin_idx.capacity()
            + self.inserted_stamp.capacity()
            + self.parked_stamp.capacity())
        .saturating_mul(size_of::<u32>())
        .saturating_add(self.was_exiting_override.capacity())
        .saturating_add(
            self.undo_overrides
                .capacity()
                .saturating_mul(size_of::<(NodeId, Option<MRect>)>().saturating_add(1)),
        )
    }

    /// Drops and shrinks backing storage after an idle rest when no view is active.
    #[doc(hidden)]
    pub fn trim(&mut self) {
        #[cfg(debug_assertions)]
        debug_assert!(!self.populated, "OldTreeScratch::trim called while populated");
        self.undo_node_idx.clear();
        self.undo_topo_idx.clear();
        self.undo_origin_idx.clear();
        self.was_exiting_override.clear();
        self.inserted_stamp.clear();
        self.inserted_gen = 0;
        self.parked_stamp.clear();
        self.parked_gen = 0;
        self.undo_overrides.clear();
        shrink_vec(&mut self.undo_node_idx, SCRATCH_TRIM_FLOOR);
        shrink_vec(&mut self.undo_topo_idx, SCRATCH_TRIM_FLOOR);
        shrink_vec(&mut self.undo_origin_idx, SCRATCH_TRIM_FLOOR);
        shrink_vec(&mut self.was_exiting_override, SCRATCH_TRIM_FLOOR);
        shrink_vec(&mut self.inserted_stamp, SCRATCH_TRIM_FLOOR);
        shrink_vec(&mut self.parked_stamp, SCRATCH_TRIM_FLOOR);
        shrink_map(&mut self.undo_overrides, OVERRIDE_TRIM_FLOOR);
    }
}

/// Read-only overlay yielding the pre-commit state of a mutated tree using [`OldTreeScratch`].
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct OldTreeView<'a> {
    cur_nodes: &'a [Node],
    cur_topo: &'a [SlotTopo],
    cur_origins: &'a [[f32; 2]],
    cur_overrides: &'a HashMap<NodeId, MRect>,
    cur_alive: Option<&'a [u64]>,
    undo: &'a CommitUndo,
    scratch: &'a OldTreeScratch,
    saved_slot_len: usize,
}

impl<'a> OldTreeView<'a> {
    #[inline]
    fn is_inserted(&self, slot: NodeSlot) -> bool {
        self.scratch.inserted_gen != 0
            && self.scratch.inserted_stamp.get(slot).copied() == Some(self.scratch.inserted_gen)
    }

    #[inline]
    fn is_parked_staged(&self, slot: NodeSlot) -> bool {
        self.scratch.parked_gen != 0
            && self.scratch.parked_stamp.get(slot).copied() == Some(self.scratch.parked_gen)
    }

    #[inline]
    fn is_cur_alive(&self, slot: NodeSlot) -> bool {
        match self.cur_alive {
            Some(bits) => {
                slot < self.cur_nodes.len()
                    && bits.get(slot >> 6).is_some_and(|&w| (w >> (slot & 63)) & 1 != 0)
            }
            None => slot < self.cur_nodes.len(),
        }
    }

    /// Pre-commit slot table length.
    #[inline]
    #[doc(hidden)]
    pub fn saved_slot_len(&self) -> usize {
        self.saved_slot_len
    }

    /// Pre-commit [`Node`] at `slot`, or `None` if `slot` was out of bounds, dead, or inserted in
    /// the current commit pass.
    #[inline(always)]
    #[doc(hidden)]
    pub fn old_node(&self, slot: NodeSlot) -> Option<&'a Node> {
        if slot >= self.saved_slot_len {
            return None;
        }
        if !self.scratch.inserted_stamp.is_empty() && self.is_inserted(slot) {
            return None;
        }
        if !self.undo.updated_nodes.is_empty() || !self.undo.removed.is_empty() {
            let raw = self.scratch.undo_node_idx.get(slot).copied().unwrap_or(UNTOUCHED);
            if raw != UNTOUCHED {
                let idx = (raw & INDEX_MASK) as usize;
                return if (raw & REMOVED_TAG) != 0 {
                    Some(&self.undo.removed[idx].1)
                } else {
                    Some(&self.undo.updated_nodes[idx].1)
                };
            }
        }
        if self.is_cur_alive(slot)
            || (!self.scratch.parked_stamp.is_empty() && self.is_parked_staged(slot))
        {
            self.cur_nodes.get(slot)
        } else {
            None
        }
    }

    /// Whether `slot` held a live (present or exiting) node immediately before the commit pass.
    #[inline]
    #[doc(hidden)]
    pub fn was_alive(&self, slot: NodeSlot) -> bool {
        self.old_node(slot).is_some()
    }

    /// Whether `slot` was live and marked `EXITING` immediately before the commit pass.
    #[inline]
    #[doc(hidden)]
    pub fn was_exiting(&self, slot: NodeSlot) -> bool {
        if slot >= self.saved_slot_len || self.is_inserted(slot) {
            return false;
        }
        let ov = self.scratch.was_exiting_override.get(slot).copied().unwrap_or(EXIT_UNTOUCHED);
        if ov != EXIT_UNTOUCHED {
            return ov == 1;
        }
        self.old_node(slot).is_some_and(|n| n.geom_flags.is_exiting())
    }

    /// Pre-commit [`SlotTopo`] links for `slot` (`SlotTopo::EMPTY` when dead or newly inserted).
    #[inline]
    #[doc(hidden)]
    pub fn old_topo(&self, slot: NodeSlot) -> SlotTopo {
        if slot >= self.saved_slot_len || self.is_inserted(slot) {
            return SlotTopo::EMPTY;
        }
        let raw = self.scratch.undo_topo_idx.get(slot).copied().unwrap_or(UNTOUCHED);
        if raw != UNTOUCHED {
            let idx = (raw & INDEX_MASK) as usize;
            return if (raw & REMOVED_TAG) != 0 {
                self.undo.removed[idx].2
            } else {
                self.undo.topo[idx].1
            };
        }
        if self.is_cur_alive(slot)
            || (!self.scratch.parked_stamp.is_empty() && self.is_parked_staged(slot))
        {
            self.cur_topo.get(slot).copied().unwrap_or(SlotTopo::EMPTY)
        } else {
            SlotTopo::EMPTY
        }
    }

    /// Pre-commit root-space `[x0, y0]` origin for `slot`.
    #[inline]
    #[doc(hidden)]
    pub fn old_origin(&self, slot: NodeSlot) -> [f32; 2] {
        if slot >= self.saved_slot_len || self.is_inserted(slot) {
            return [0.0, 0.0];
        }
        let raw = self.scratch.undo_origin_idx.get(slot).copied().unwrap_or(UNTOUCHED);
        if raw != UNTOUCHED {
            let idx = (raw & INDEX_MASK) as usize;
            return if (raw & REMOVED_TAG) != 0 {
                self.undo.removed[idx].3
            } else {
                self.undo.origins[idx].1
            };
        }
        if self.is_cur_alive(slot)
            || (!self.scratch.parked_stamp.is_empty() && self.is_parked_staged(slot))
        {
            self.cur_origins.get(slot).copied().unwrap_or([0.0, 0.0])
        } else {
            [0.0, 0.0]
        }
    }

    /// Pre-commit sparse `local_overrides` entry for `id`.
    #[inline]
    #[doc(hidden)]
    pub fn old_override(&self, id: NodeId) -> Option<MRect> {
        if let Some(&prev) = self.scratch.undo_overrides.get(&id) {
            return prev;
        }
        self.cur_overrides.get(&id).copied()
    }

    /// Forward iterator over `parent`'s pre-commit direct children (present and exiting).
    #[inline]
    #[doc(hidden)]
    pub fn old_children(&self, parent: NodeSlot) -> OldChildrenIter<'a> {
        OldChildrenIter { view: *self, next: decode(self.old_topo(parent).first_child), reverse: false }
    }

    /// Reverse iterator over `parent`'s pre-commit direct children (present and exiting).
    #[inline]
    #[doc(hidden)]
    pub fn old_children_rev(&self, parent: NodeSlot) -> OldChildrenIter<'a> {
        OldChildrenIter { view: *self, next: decode(self.old_topo(parent).last_child), reverse: true }
    }

    /// First pre-commit live, non-exiting direct child of `parent`, if any.
    #[inline(always)]
    #[doc(hidden)]
    pub fn old_first_present_child(&self, parent: NodeSlot) -> Option<NodeSlot> {
        self.old_children(parent).find(|&c| self.was_alive(c) && !self.was_exiting(c))
    }

    /// Whether `slot` was live and non-exiting immediately before the commit pass.
    #[inline]
    #[doc(hidden)]
    pub fn old_is_present(&self, slot: NodeSlot) -> bool {
        self.was_alive(slot) && !self.was_exiting(slot)
    }

    /// Pre-commit parent slot of `slot`, if live and non-root.
    #[inline]
    #[doc(hidden)]
    pub fn old_parent_of(&self, slot: NodeSlot) -> Option<NodeSlot> {
        self.old_node(slot).and_then(Node::parent)
    }

    /// Pre-commit primary present root slot.
    #[inline]
    #[doc(hidden)]
    pub fn old_root_slot(&self) -> Option<NodeSlot> {
        self.undo.saved_root_slot
    }

    /// Pre-commit present node count.
    #[inline]
    #[doc(hidden)]
    pub fn old_present_count(&self) -> usize {
        self.undo.saved_present_count
    }

    /// Pre-commit total live node count (present + exiting).
    #[inline]
    #[doc(hidden)]
    pub fn old_live_count(&self) -> usize {
        self.undo.saved_live_count
    }

    /// Pre-commit exiting slots snapshot when mutated during the pass, otherwise `cur_exiting`.
    #[inline]
    #[doc(hidden)]
    pub fn old_exiting_slots<'b>(&'b self, cur_exiting: &'b [NodeSlot]) -> &'b [NodeSlot] {
        if self.undo.saved_exiting_slots {
            &self.undo.exiting_slots_snapshot
        } else {
            cur_exiting
        }
    }

    /// Whether `candidate` equaled `ancestor` or descended from it in the pre-commit tree.
    #[inline]
    #[doc(hidden)]
    pub fn old_contains_descendant(&self, ancestor: NodeSlot, mut candidate: NodeSlot) -> bool {
        let mut limit = self.saved_slot_len;
        while limit > 0 {
            limit -= 1;
            if candidate == ancestor {
                return true;
            }
            let Some(p) = self.old_parent_of(candidate) else {
                return false;
            };
            if p == candidate {
                return false;
            }
            candidate = p;
        }
        false
    }

    /// Resolves `id` to its pre-commit slot using `cur_hint` first (O(1) when `id` stayed in
    /// place), falling back to scanning `undo.removed` and `undo.updated_nodes`.
    #[inline]
    #[doc(hidden)]
    pub fn old_slot_by_id(&self, id: NodeId, cur_hint: Option<NodeSlot>) -> Option<NodeSlot> {
        if let Some(s) = cur_hint
            && self.old_node(s).is_some_and(|n| n.id == id)
        {
            return Some(s);
        }
        for (s, _, _, _, _) in &self.undo.removed {
            if self.old_node(*s).is_some_and(|n| n.id == id) {
                return Some(*s);
            }
        }
        for (s, _) in &self.undo.updated_nodes {
            if self.old_node(*s).is_some_and(|n| n.id == id) {
                return Some(*s);
            }
        }
        for &s in &self.undo.parked_staged {
            if self.old_node(s).is_some_and(|n| n.id == id) {
                return Some(s);
            }
        }
        None
    }

    /// Searches removed, updated, and staged-parked pre-commit entries for the first slot whose
    /// old `path` matches.
    #[inline]
    #[doc(hidden)]
    pub fn old_slot_in_undo_by_path(&self, path: &str) -> Option<NodeSlot> {
        for (s, _, _, _, _) in &self.undo.removed {
            if self.old_node(*s).is_some_and(|n| n.path == path) {
                return Some(*s);
            }
        }
        for (s, _) in &self.undo.updated_nodes {
            if self.old_node(*s).is_some_and(|n| n.path == path) {
                return Some(*s);
            }
        }
        for &s in &self.undo.parked_staged {
            if self.old_node(s).is_some_and(|n| n.path == path) {
                return Some(s);
            }
        }
        None
    }

    /// Underlying pre-commit undo journal borrowed by this view.
    #[inline]
    #[doc(hidden)]
    pub fn undo(&self) -> &'a CommitUndo {
        self.undo
    }
}

/// Iterator over a slot's pre-commit direct children yielded by [`OldTreeView`].
#[derive(Clone)]
#[doc(hidden)]
pub struct OldChildrenIter<'a> {
    view: OldTreeView<'a>,
    next: Option<NodeSlot>,
    reverse: bool,
}

impl Iterator for OldChildrenIter<'_> {
    type Item = NodeSlot;

    #[inline]
    fn next(&mut self) -> Option<NodeSlot> {
        let cur = self.next?;
        let topo = self.view.old_topo(cur);
        self.next = decode(if self.reverse { topo.prev_sibling } else { topo.next_sibling });
        Some(cur)
    }
}

impl FusedIterator for OldChildrenIter<'_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::types::NodeGeomFlags;
    use crate::runtime::types::topo::link_child_tail;

    fn node_with_id(id: u64, exiting: bool) -> Node {
        let mut n = Node::tombstone();
        n.id = NodeId(id);
        if exiting {
            n.geom_flags.set(NodeGeomFlags::EXITING, true);
        }
        n
    }

    #[test]
    fn old_tree_view_first_wins_removed_children_and_o_undo_reset() {
        // Pre-commit: slot 0 = root, children in order [3 (exiting), 1 (present), 2 (present)],
        // slot 4 = dead hole.
        let mut cur_nodes = vec![
            node_with_id(10, false),
            node_with_id(11, false),
            node_with_id(12, false),
            node_with_id(13, true),
            Node::tombstone(),
        ];
        let mut cur_topo = vec![SlotTopo::EMPTY; 5];
        link_child_tail(&mut cur_topo, &mut cur_nodes, 0, 3);
        link_child_tail(&mut cur_topo, &mut cur_nodes, 0, 1);
        link_child_tail(&mut cur_topo, &mut cur_nodes, 0, 2);
        let mut cur_origins = vec![[0.0, 0.0], [1.0, 2.0], [3.0, 4.0], [5.0, 6.0], [0.0, 0.0]];
        let mut cur_overrides = HashMap::default();
        cur_overrides.insert(NodeId(11), MRect::new(1.0, 2.0, 3.0, 4.0));
        cur_overrides.insert(NodeId(10), MRect::new(9.0, 8.0, 7.0, 6.0));

        let mut undo = CommitUndo::default();
        undo.save_scalars(5, Some(0), 0, 3, 4);

        // Double-update slot 1 (first pre-commit node/origin/override must win).
        let orig_1 = cur_nodes[1].clone();
        undo.record_updated_node(1, orig_1);
        cur_nodes[1] = node_with_id(110, false);
        undo.record_updated_node(1, cur_nodes[1].clone());
        cur_nodes[1] = node_with_id(111, false);
        undo.record_origin(1, [1.0, 2.0]);
        undo.record_origin(1, [99.0, 99.0]);
        cur_origins[1] = [200.0, 200.0];
        undo.record_override(NodeId(11), Some(MRect::new(1.0, 2.0, 3.0, 4.0)));
        undo.record_override(NodeId(11), Some(MRect::new(50.0, 50.0, 50.0, 50.0)));
        cur_overrides.remove(&NodeId(11));
        undo.record_override(NodeId(12), None);
        cur_overrides.insert(NodeId(12), MRect::new(7.0, 7.0, 7.0, 7.0));

        // Update then remove slot 3 (exiting): updated_nodes entry must win over removed entry.
        let orig_3 = cur_nodes[3].clone();
        let orig_3_topo = cur_topo[3];
        undo.record_updated_node(3, orig_3);
        cur_nodes[3] = node_with_id(130, false);
        undo.record_topo(0, cur_topo[0]);
        cur_topo[0] = SlotTopo::EMPTY;
        undo.record_removed(3, cur_nodes[3].clone(), orig_3_topo, [5.0, 6.0], true);
        cur_nodes[3] = Node::tombstone();
        cur_topo[3] = SlotTopo::EMPTY;

        // Remove slot 2 (present) after flipping exiting_changed twice (first = false wins).
        undo.record_exiting_changed(2, false);
        undo.record_exiting_changed(2, true);
        undo.record_removed(2, cur_nodes[2].clone(), cur_topo[2], [3.0, 4.0], true);
        cur_nodes[2] = Node::tombstone();
        cur_topo[2] = SlotTopo::EMPTY;

        // Insert into dead hole slot 4 and append slot 5 beyond saved_slot_len.
        cur_nodes[4] = node_with_id(14, false);
        cur_nodes.push(node_with_id(15, false));
        cur_topo.push(SlotTopo::EMPTY);
        cur_origins.push([0.0, 0.0]);
        let alive_bits = [(1u64 << 0) | (1u64 << 1) | (1u64 << 4) | (1u64 << 5)];

        let mut scratch = OldTreeScratch::default();
        scratch.populate(cur_nodes.len(), &undo, &[4, 5]);
        let view = scratch.view(&cur_nodes, &cur_topo, &cur_origins, &cur_overrides, Some(&alive_bits), &undo);

        assert_eq!(view.saved_slot_len(), 5);
        assert_eq!(view.old_node(0).map(|n| n.id), Some(NodeId(10)));
        assert_eq!(view.old_node(1).map(|n| n.id), Some(NodeId(11)));
        assert_eq!(view.old_node(2).map(|n| n.id), Some(NodeId(12)));
        assert_eq!(view.old_node(3).map(|n| n.id), Some(NodeId(13)));
        assert_eq!(view.old_node(4).map(|n| n.id), None);
        assert_eq!(view.old_node(5).map(|n| n.id), None);
        assert!(!view.was_alive(4) && !view.was_alive(5));
        assert!(view.was_exiting(3));
        assert!(!view.was_exiting(2));
        assert!(!view.was_exiting(1));
        assert_eq!(view.old_origin(1), [1.0, 2.0]);
        assert_eq!(view.old_origin(3), [5.0, 6.0]);
        assert_eq!(view.old_override(NodeId(11)).map(|r| (r.x, r.y, r.w, r.h)), Some((1.0, 2.0, 3.0, 4.0)));
        assert_eq!(view.old_override(NodeId(10)).map(|r| (r.x, r.y, r.w, r.h)), Some((9.0, 8.0, 7.0, 6.0)));
        assert!(view.old_override(NodeId(12)).is_none());
        assert_eq!(view.old_children(0).collect::<Vec<_>>(), vec![3, 1, 2]);
        assert_eq!(view.old_children_rev(0).collect::<Vec<_>>(), vec![2, 1, 3]);
        assert_eq!(view.old_first_present_child(0), Some(1));

        let cap_before = scratch.heap_bytes();
        scratch.reset(&undo);
        assert_eq!(scratch.heap_bytes(), cap_before);

        // After reset, an empty undo reflects current state and treats dead sparse slots as absent.
        let empty = CommitUndo::default();
        scratch.populate(cur_nodes.len(), &empty, &[]);
        let v2 = scratch.view(&cur_nodes, &cur_topo, &cur_origins, &cur_overrides, Some(&alive_bits), &empty);
        assert_eq!(v2.old_node(1).map(|n| n.id), Some(NodeId(111)));
        assert!(v2.old_node(2).is_none());
        assert!(v2.old_node(3).is_none());
        assert_eq!(v2.old_node(4).map(|n| n.id), Some(NodeId(14)));
        assert!(v2.old_override(NodeId(11)).is_none());
        scratch.reset(&empty);
        scratch.trim();
    }
}
