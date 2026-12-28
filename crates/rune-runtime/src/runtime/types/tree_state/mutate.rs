#![forbid(unsafe_code)]
//! Authoritative in-place `SlotTopo` and slot-table mutation helpers on [`TreeState`].

use rune_core::SmallVec;
use rune_layout::SlotId;

use super::super::commit_delta::{UNPARKED_LAYOUT_RELEASED_BIT, UNPARKED_ROOT_BIT};
use super::super::topo::{
    SlotTopo, TOPO_NONE, decode, link_child_after, link_child_tail, unlink_slot_if_linked,
};
use super::slots::alive_set;
use super::{
    CommitDelta, CommitUndo, MRect, Node, NodeFlags, NodeGeomFlags, NodeId, NodeSlot, NodeTables,
    TreeState, reserve_quarter_octave,
};

impl TreeState {
    /// Empties tree storage while retaining backing `Vec`/`HashMap` capacities (for `spare_tree`).
    #[doc(hidden)]
    pub fn clear_keep_cap(&mut self) {
        self.slots.clear();
        self.alive.clear();
        self.parked_bits.clear();
        self.parked_exiting_backup.clear();
        self.pending_scene_unmounts.clear();
        self.parked_count = 0;
        self.implicit_static_count = 0;
        self.implicit_unpresented_gen = u64::MAX;
        self.implicit_all_unpresented = false;
        self.implicit_materialized = false;
        self.implicit_unpresented_slots.clear();
        self.exiting_slots.clear();
        self.topo.clear();
        self.root_origins.clear();
        self.local_overrides.clear();
        self.exiting_boxes.clear();
        self.hidden_boxes.clear();
        self.exit_slots.clear();
        self.node_index.rebuild(0);
        self.path_ids.clear();
        self.clear_built_state();
        self.aspect_snap.clear();
        self.versioned_shape_nodes.clear();
        self.pinned_unmounted_paths.clear();
        self.retired_paths.clear();
        self.input_indices.clear();
        self.key_index.forget();
        self.exit_mask.forget();
        self.lists.forget();
        self.tables = NodeTables::default();
        self.root_slot = None;
        self.app_root = 0;
        self.live_count = 0;
        self.present_count = 0;
        self.next_id = 1;
        self.built = false;
        self.has_released_text_layouts = false;
        self.nodes_changed();
        self.topo_gen = self.nodes_gen;
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.topo_needs_rebuild = false;
        }
    }

    /// Grows `slots`, `alive`, `topo`, and `root_origins` (when non-empty) to at least `len`.
    #[inline]
    #[doc(hidden)]
    pub fn ensure_slot_len(&mut self, len: usize) {
        if len > self.slots.len() {
            let add = len - self.slots.len();
            reserve_quarter_octave(&mut self.slots, add);
            self.slots.resize_with(len, Node::tombstone);
        }
        let words = len.div_ceil(64);
        if words > self.alive.len() {
            self.alive.resize(words, 0);
        }
        if self.topo.len() < len {
            let add = len - self.topo.len();
            reserve_quarter_octave(&mut self.topo, add);
            self.topo.resize(len, SlotTopo::EMPTY);
        }
        if !self.root_origins.is_empty() && self.root_origins.len() < len {
            let add = len - self.root_origins.len();
            reserve_quarter_octave(&mut self.root_origins, add);
            self.root_origins.resize(len, [0.0, 0.0]);
        }
    }

    /// Ensures `root_origins` is allocated and sized to `self.slots.len()`.
    #[inline]
    #[doc(hidden)]
    pub fn ensure_origins(&mut self) {
        let len = self.slots.len();
        if self.root_origins.len() < len {
            let add = len - self.root_origins.len();
            reserve_quarter_octave(&mut self.root_origins, add);
            self.root_origins.resize(len, [0.0, 0.0]);
        }
    }

    /// Sets the primary present root slot.
    #[inline(always)]
    #[doc(hidden)]
    pub fn set_root_slot(&mut self, root: Option<NodeSlot>) {
        self.root_slot = root;
    }

    /// Sets `app_root` (used by `find_app_root` / rollback).
    #[inline(always)]
    #[doc(hidden)]
    pub fn set_app_root(&mut self, app_root: usize) {
        self.app_root = app_root;
    }

    /// Writes `root_origins[slot]` only if changed, recording the previous value in `undo`.
    #[inline]
    #[doc(hidden)]
    pub fn set_origin(&mut self, slot: NodeSlot, origin: [f32; 2], undo: Option<&mut CommitUndo>) {
        self.ensure_origins();
        let prev = self.root_origins[slot];
        if prev[0].to_bits() != origin[0].to_bits() || prev[1].to_bits() != origin[1].to_bits() {
            if let Some(u) = undo {
                u.record_origin(slot, prev);
            }
            self.root_origins[slot] = origin;
        }
    }

    /// Inserts/updates a sparse `local_overrides` entry, recording the previous value in `undo`.
    #[inline]
    #[doc(hidden)]
    pub fn set_override(&mut self, id: NodeId, rect: MRect, undo: Option<&mut CommitUndo>) {
        let prev = self.local_overrides.insert(id, rect);
        if let Some(u) = undo {
            let same = prev.is_some_and(|p| super::rect_bits_eq(p, rect));
            if !same {
                u.record_override(id, prev);
            }
        }
    }

    /// Removes a sparse `local_overrides` entry, recording the previous value in `undo` if present.
    #[inline]
    #[doc(hidden)]
    pub fn clear_override(&mut self, id: NodeId, undo: Option<&mut CommitUndo>) {
        if let Some(prev) = self.local_overrides.remove(&id)
            && let Some(u) = undo
        {
            u.record_override(id, Some(prev));
        }
    }

    /// Inserts `(id, slot)` into `node_index`, recording the previous binding in `undo`.
    #[inline]
    #[doc(hidden)]
    pub fn insert_index(&mut self, id: NodeId, slot: NodeSlot, undo: &mut CommitUndo) {
        let prev = self.node_index.insert_prev(id, slot);
        if prev != Some(slot) {
            undo.record_index_op(id, prev);
        }
    }

    /// Removes `id` from `node_index` when it currently points to `slot`, recording in `undo`.
    #[inline]
    #[doc(hidden)]
    pub fn remove_index_if(&mut self, id: NodeId, slot: NodeSlot, undo: &mut CommitUndo) {
        if self.node_index.get(&id) == Some(slot) {
            let prev = self.node_index.remove(&id);
            undo.record_index_op(id, prev);
        }
    }

    /// Inserts a newly allocated live present node at dead `slot` (unlinked in `SlotTopo`; caller
    /// links via `replace_children` / `attach_child_tail`), updating `alive`, counts, `node_index`,
    /// `undo`, and `delta`.
    #[inline]
    #[doc(hidden)]
    pub fn insert_slot(
        &mut self,
        slot: NodeSlot,
        mut node: Node,
        parent: Option<NodeSlot>,
        undo: &mut CommitUndo,
        delta: &mut CommitDelta,
    ) {
        self.ensure_slot_len(slot + 1);
        debug_assert!(!self.is_alive(slot), "insert_slot on live slot {slot}");
        if self.is_parked(slot) {
            let old_node = std::mem::replace(&mut self.slots[slot], Node::tombstone());
            let old_topo = std::mem::replace(&mut self.topo[slot], SlotTopo::EMPTY);
            let _ = self.parked_exiting_backup.remove(&slot);
            alive_set(&mut self.parked_bits, slot, false);
            self.parked_count -= 1;
            undo.record_overwritten_parked(slot, old_node, old_topo);
        }
        let id = node.id;
        let exiting = node.geom_flags.is_exiting();
        node.taffy = SlotId(slot as u32);
        node.flags.set(NodeFlags::IMPLICIT_STATIC, false);
        node.set_parent(parent);
        self.slots[slot] = node;
        self.topo[slot] = SlotTopo::EMPTY;
        if slot < self.root_origins.len() {
            self.root_origins[slot] = [0.0, 0.0];
        }
        alive_set(&mut self.alive, slot, true);
        self.live_count += 1;
        if exiting {
            undo.save_exiting_slots(self.exiting_slots.iter().copied());
            self.exiting_slots.push(slot);
        } else {
            self.present_count += 1;
        }
        undo.record_inserted(slot);
        delta.inserted.push(slot);
        self.record_built_id_change(slot, NodeId(0), id, Some(undo));
        if id != NodeId(0) {
            self.insert_index(id, slot, undo);
        }
    }

    /// Replaces the payload of an already-live present slot `slot`, saving the prior node in `undo`
    /// and updating `node_index` if `id` changed. Preserves `slot`'s `SlotTopo` links.
    #[inline]
    #[doc(hidden)]
    pub fn update_slot(
        &mut self,
        slot: NodeSlot,
        mut node: Node,
        undo: &mut CommitUndo,
        delta: &mut CommitDelta,
    ) {
        debug_assert!(self.is_alive(slot), "update_slot on dead slot {slot}");
        debug_assert!(!self.slots[slot].geom_flags.is_exiting(), "revive exiting slot before update");
        node.taffy = SlotId(slot as u32);
        let new_id = node.id;
        let had_implicit = self.slots[slot].flags.has(NodeFlags::IMPLICIT_STATIC);
        let old_id = self.slots[slot].id;
        if had_implicit && new_id == old_id {
            node.flags.set(NodeFlags::IMPLICIT_STATIC, true);
        } else {
            node.flags.set(NodeFlags::IMPLICIT_STATIC, false);
            if had_implicit {
                self.implicit_static_count -= 1;
            }
        }
        let prev = std::mem::replace(&mut self.slots[slot], node);
        undo.record_updated_node(slot, prev);
        delta.updated.push(slot);
        if new_id != old_id {
            self.record_built_id_change(slot, old_id, new_id, Some(undo));
            if old_id != NodeId(0) {
                self.remove_index_if(old_id, slot, undo);
            }
            if new_id != NodeId(0) {
                self.insert_index(new_id, slot, undo);
            }
        }
    }

    /// Saves a clone of `self.slots[slot]` into `undo.updated_nodes` prior to an in-place field
    /// mutation and pushes `slot` to `delta.updated` (if `delta` is `Some`).
    #[inline]
    #[doc(hidden)]
    pub fn record_node_mutation(
        &self,
        slot: NodeSlot,
        undo: &mut CommitUndo,
        delta: Option<&mut CommitDelta>,
    ) {
        debug_assert!(self.is_alive(slot));
        if !undo.saved_valid || slot < undo.saved_slot_len {
            undo.record_updated_node(slot, self.slots[slot].clone());
        }
        if let Some(d) = delta {
            d.updated.push(slot);
        }
    }

    /// Saves only the `NodeFlags::EPOCH_IGNORE` (`REBUILT | REPAINTED | VIRTUAL_MOUNT`) bits of
    /// `self.slots[slot]` without cloning `Node`, and pushes `slot` to `delta.updated` if `Some`.
    #[inline]
    #[doc(hidden)]
    pub fn record_commit_flags(
        &self,
        slot: NodeSlot,
        undo: &mut CommitUndo,
        delta: Option<&mut CommitDelta>,
    ) {
        debug_assert!(self.is_alive(slot));
        if undo.saved_valid && slot < undo.saved_slot_len {
            undo.record_commit_flags(slot, self.slots[slot].flags.0 & super::super::NodeFlags::EPOCH_IGNORE);
        }
        if let Some(d) = delta {
            d.updated.push(slot);
        }
    }

    /// Detaches live `slot` from its parent (if still linked), clears its alive bit, stores its
    /// pre-removal state in `undo.removed`, writes `Node::tombstone()`, removes its `node_index`
    /// entry, and pushes `slot` to `delta.removed`.
    #[doc(hidden)]
    pub fn remove_slot(
        &mut self,
        slot: NodeSlot,
        undo: &mut CommitUndo,
        delta: &mut CommitDelta,
    ) {
        if !self.is_alive(slot) {
            return;
        }
        // Snapshot topo and unlink from parent's child list while keeping `parent_idx` intact on
        // the saved node so `OldTreeView::old_node(slot).parent()` remains accurate.
        let prev_topo = self.topo[slot];
        if let Some(p) = self.slots[slot].parent()
            && self.is_alive(p)
        {
            let prev_sib = prev_topo.prev_sibling;
            let next_sib = prev_topo.next_sibling;
            let prev_live = prev_sib != TOPO_NONE && self.is_alive(prev_sib as usize);
            let next_live = next_sib != TOPO_NONE && self.is_alive(next_sib as usize);
            let is_linked = prev_live
                || next_live
                || self.topo[p].first_child == slot as u32
                || self.topo[p].last_child == slot as u32;
            if is_linked {
                undo.record_topo(p, self.topo[p]);
                let new_next = if next_live { next_sib } else { TOPO_NONE };
                let new_prev = if prev_live { prev_sib } else { TOPO_NONE };
                if prev_live {
                    let ps = prev_sib as usize;
                    undo.record_topo(ps, self.topo[ps]);
                    self.topo[ps].next_sibling = new_next;
                    delta.topo_changed.push(ps);
                } else if self.topo[p].first_child == slot as u32 {
                    self.topo[p].first_child = new_next;
                }
                if next_live {
                    let ns = next_sib as usize;
                    undo.record_topo(ns, self.topo[ns]);
                    self.topo[ns].prev_sibling = new_prev;
                    delta.topo_changed.push(ns);
                } else if self.topo[p].last_child == slot as u32 {
                    self.topo[p].last_child = new_prev;
                }
                delta.topo_changed.push(p);
            }
        }
        let prev_origin = self.root_origins.get(slot).copied().unwrap_or([0.0, 0.0]);
        let was_exiting = self.slots[slot].geom_flags.is_exiting();
        let prev_node = std::mem::replace(&mut self.slots[slot], Node::tombstone());
        let id = prev_node.id;
        self.topo[slot] = SlotTopo::EMPTY;
        if slot < self.root_origins.len() {
            self.root_origins[slot] = [0.0, 0.0];
        }
        alive_set(&mut self.alive, slot, false);
        self.live_count -= 1;
        if was_exiting {
            undo.save_exiting_slots(self.exiting_slots.iter().copied());
            if let Some(pos) = self.exiting_slots.iter().position(|&s| s == slot) {
                self.exiting_slots.remove(pos);
            }
        } else {
            if prev_node.flags.has(NodeFlags::IMPLICIT_STATIC) {
                self.implicit_static_count -= 1;
            }
            self.present_count -= 1;
        }
        undo.record_removed(slot, prev_node, prev_topo, prev_origin, was_exiting);
        delta.removed.push(slot);
        self.record_built_id_change(slot, id, NodeId(0), Some(undo));
        if id != NodeId(0) {
            self.remove_index_if(id, slot, undo);
        }
    }

    /// Unlinks `slot` from its current parent's child list (if linked) without removing `slot` or
    /// its children.
    #[doc(hidden)]
    pub fn detach_slot(
        &mut self,
        slot: NodeSlot,
        undo: &mut CommitUndo,
        delta: &mut CommitDelta,
    ) {
        let Some(p) = self.slots[slot].parent() else {
            return;
        };
        let t = self.topo[slot];
        let prev_sib = t.prev_sibling;
        let next_sib = t.next_sibling;
        let is_linked = self.is_alive(p)
            && ((prev_sib != TOPO_NONE && self.is_alive(prev_sib as usize))
                || (next_sib != TOPO_NONE && self.is_alive(next_sib as usize))
                || self.topo[p].first_child == slot as u32
                || self.topo[p].last_child == slot as u32);
        if is_linked {
            undo.record_topo(p, self.topo[p]);
            if prev_sib != TOPO_NONE {
                undo.record_topo(prev_sib as usize, self.topo[prev_sib as usize]);
            }
            if next_sib != TOPO_NONE {
                undo.record_topo(next_sib as usize, self.topo[next_sib as usize]);
            }
            undo.record_topo(slot, t);
            unlink_slot_if_linked(&mut self.topo, &mut self.slots, slot, false);
            if prev_sib != TOPO_NONE {
                delta.topo_changed.push(prev_sib as usize);
            }
            if next_sib != TOPO_NONE {
                delta.topo_changed.push(next_sib as usize);
            }
            delta.topo_changed.push(p);
            delta.topo_changed.push(slot);
        }
    }

    /// Appends detached `child` to the tail of `parent`'s child list, recording touched `SlotTopo`
    /// entries in `undo` (and recording `updated_nodes` if `child`'s parent changed).
    #[doc(hidden)]
    pub fn attach_child_tail(
        &mut self,
        parent: NodeSlot,
        child: NodeSlot,
        undo: &mut CommitUndo,
        delta: &mut CommitDelta,
    ) {
        if self.slots[child].parent() != Some(parent) {
            undo.record_updated_node(child, self.slots[child].clone());
        }
        undo.record_topo(parent, self.topo[parent]);
        let prev = self.topo[parent].last_child;
        if prev != TOPO_NONE {
            undo.record_topo(prev as usize, self.topo[prev as usize]);
            delta.topo_changed.push(prev as usize);
        }
        undo.record_topo(child, self.topo[child]);
        self.slots[child].set_parent(None);
        link_child_tail(&mut self.topo, &mut self.slots, parent, child);
        delta.topo_changed.push(parent);
        delta.topo_changed.push(child);
    }

    /// Inserts detached `child` into `parent`'s child list immediately after `after` (or at the
    /// head when `after` is `None`).
    #[doc(hidden)]
    pub fn insert_child_after(
        &mut self,
        parent: NodeSlot,
        after: Option<NodeSlot>,
        child: NodeSlot,
        undo: &mut CommitUndo,
        delta: &mut CommitDelta,
    ) {
        if self.slots[child].parent() != Some(parent) {
            undo.record_updated_node(child, self.slots[child].clone());
        }
        undo.record_topo(parent, self.topo[parent]);
        let next = match after {
            None => self.topo[parent].first_child,
            Some(a) => {
                undo.record_topo(a, self.topo[a]);
                delta.topo_changed.push(a);
                self.topo[a].next_sibling
            }
        };
        if next != TOPO_NONE {
            undo.record_topo(next as usize, self.topo[next as usize]);
            delta.topo_changed.push(next as usize);
        }
        undo.record_topo(child, self.topo[child]);
        self.slots[child].set_parent(None);
        link_child_after(&mut self.topo, &mut self.slots, parent, after, child);
        delta.topo_changed.push(parent);
        delta.topo_changed.push(child);
    }

    /// Replaces `parent`'s direct present child list with `new_children`, keeping any existing
    /// exiting children linked at the tail. Returns immediately with zero writes when `parent`'s
    /// present children already equal `new_children` in exact order.
    #[doc(hidden)]
    pub fn replace_children(
        &mut self,
        parent: NodeSlot,
        new_children: &[NodeSlot],
        undo: &mut CommitUndo,
        delta: &mut CommitDelta,
    ) {
        // Fast path: check if existing present children match `new_children` (or a strict prefix).
        let mut cur = decode(self.topo[parent].first_child);
        let mut idx = 0usize;
        let mut matched = true;
        let mut last_present: Option<NodeSlot> = None;
        while let Some(c) = cur {
            if !self.slots[c].geom_flags.is_exiting() {
                if new_children.get(idx).copied() != Some(c) {
                    matched = false;
                    break;
                }
                last_present = Some(c);
                idx += 1;
            }
            cur = decode(self.topo[c].next_sibling);
        }
        if matched && idx == new_children.len() {
            // Ensure every child in `new_children` has `parent_idx == Some(parent)`.
            for &c in new_children {
                if self.slots[c].parent() != Some(parent) {
                    undo.record_updated_node(c, self.slots[c].clone());
                    self.slots[c].set_parent(Some(parent));
                }
            }
            return;
        }
        if matched
            && idx < new_children.len()
            && new_children[idx..].iter().all(|&c| {
                self.topo[c].prev_sibling == TOPO_NONE
                    && self.topo[c].next_sibling == TOPO_NONE
                    && self.topo[parent].first_child != c as u32
                    && self.topo[parent].last_child != c as u32
                    && self.slots[c].parent().is_none_or(|p| p == parent)
            })
        {
            // Pure tail append: touch only `parent`, `last_present`, and appended slots so
            // `delta.topo_changed` stays `O(|appended|)` instead of `O(len)`.
            let mut anchor = last_present;
            for &c in &new_children[idx..] {
                self.insert_child_after(parent, anchor, c, undo, delta);
                anchor = Some(c);
            }
            return;
        }

        // Preserve any exiting children currently under `parent` at the tail after `new_children`.
        let mut exiting_tail: SmallVec<NodeSlot, 4> = SmallVec::new();
        undo.record_topo(parent, self.topo[parent]);
        let mut cur = decode(self.topo[parent].first_child);
        while let Some(c) = cur {
            let next = decode(self.topo[c].next_sibling);
            if self.slots[c].geom_flags.is_exiting() {
                exiting_tail.push(c);
            }
            undo.record_topo(c, self.topo[c]);
            self.topo[c].prev_sibling = TOPO_NONE;
            self.topo[c].next_sibling = TOPO_NONE;
            delta.topo_changed.push(c);
            cur = next;
        }
        self.topo[parent].first_child = TOPO_NONE;
        self.topo[parent].last_child = TOPO_NONE;

        let mut prev_u32 = TOPO_NONE;
        for &c in new_children.iter().chain(exiting_tail.iter()) {
            // If `c` is still linked under a different parent, unlink it cleanly first.
            if let Some(old_p) = self.slots[c].parent()
                && old_p != parent
                && self.is_alive(old_p)
            {
                let ct = self.topo[c];
                if ct.prev_sibling != TOPO_NONE
                    || ct.next_sibling != TOPO_NONE
                    || self.topo[old_p].first_child == c as u32
                    || self.topo[old_p].last_child == c as u32
                {
                    undo.record_topo(old_p, self.topo[old_p]);
                    if ct.prev_sibling != TOPO_NONE {
                        undo.record_topo(
                            ct.prev_sibling as usize,
                            self.topo[ct.prev_sibling as usize],
                        );
                    }
                    if ct.next_sibling != TOPO_NONE {
                        undo.record_topo(
                            ct.next_sibling as usize,
                            self.topo[ct.next_sibling as usize],
                        );
                    }
                    undo.record_topo(c, ct);
                    unlink_slot_if_linked(&mut self.topo, &mut self.slots, c, false);
                    if ct.prev_sibling != TOPO_NONE {
                        delta.topo_changed.push(ct.prev_sibling as usize);
                    }
                    if ct.next_sibling != TOPO_NONE {
                        delta.topo_changed.push(ct.next_sibling as usize);
                    }
                    delta.topo_changed.push(old_p);
                }
            }
            if self.slots[c].parent() != Some(parent) {
                undo.record_updated_node(c, self.slots[c].clone());
                self.slots[c].set_parent(Some(parent));
            }
            undo.record_topo(c, self.topo[c]);
            let c_u32 = c as u32;
            self.topo[c].prev_sibling = prev_u32;
            self.topo[c].next_sibling = TOPO_NONE;
            if prev_u32 == TOPO_NONE {
                self.topo[parent].first_child = c_u32;
            } else {
                self.topo[prev_u32 as usize].next_sibling = c_u32;
            }
            prev_u32 = c_u32;
            delta.topo_changed.push(c);
        }
        self.topo[parent].last_child = prev_u32;
        delta.topo_changed.push(parent);
    }

    /// Transitions a live present slot to `EXITING`, decrementing `present_count` and appending to
    /// `exiting_slots`.
    #[inline]
    #[doc(hidden)]
    pub fn mark_slot_exiting(&mut self, slot: NodeSlot, undo: Option<&mut CommitUndo>) {
        debug_assert!(self.is_alive(slot));
        if self.slots[slot].geom_flags.is_exiting() {
            return;
        }
        if let Some(u) = undo {
            u.save_exiting_slots(self.exiting_slots.iter().copied());
            u.record_exiting_changed(slot, false);
        }
        if self.slots[slot].flags.has(NodeFlags::IMPLICIT_STATIC) {
            self.slots[slot].flags.set(NodeFlags::IMPLICIT_STATIC, false);
            self.implicit_static_count -= 1;
        }
        self.slots[slot].geom_flags.set(NodeGeomFlags::EXITING, true);
        self.present_count -= 1;
        self.exiting_slots.push(slot);
    }

    /// Revives a live `EXITING` slot back to present during a tentative commit pass.
    #[inline]
    #[doc(hidden)]
    pub fn revive_exiting_slot(&mut self, slot: NodeSlot, undo: &mut CommitUndo) {
        debug_assert!(self.is_alive(slot));
        if !self.slots[slot].geom_flags.is_exiting() {
            return;
        }
        undo.save_exiting_slots(self.exiting_slots.iter().copied());
        undo.record_exiting_changed(slot, true);
        undo.record_updated_node(slot, self.slots[slot].clone());
        self.slots[slot].geom_flags.set(NodeGeomFlags::EXITING, false);
        if let Some(pos) = self.exiting_slots.iter().position(|&s| s == slot) {
            self.exiting_slots.remove(pos);
        }
        self.present_count += 1;
        if self.is_parked(slot) {
            if let Some((old_node, old_topo)) = self.parked_exiting_backup.remove(&slot) {
                undo.record_overwritten_parked(slot, old_node, old_topo);
            }
            alive_set(&mut self.parked_bits, slot, false);
            self.parked_count -= 1;
        }
    }

    /// Stages present `slots` (rooted at `roots`) for parking in place without moving or cloning
    /// any [`Node`] or touching interior [`SlotTopo`] links.
    ///
    /// Detaches only `roots` from their live parents (leaving root `parent_idx` intact until
    /// `commit_parked` so `OldTreeView` reads the original parent without cloning) and detaches
    /// any live exiting direct children of `slots`.
    #[doc(hidden)]
    pub fn stage_park_subtree(
        &mut self,
        roots: &[NodeSlot],
        slots: &[NodeSlot],
        undo: &mut CommitUndo,
        delta: &mut CommitDelta,
    ) {
        if slots.is_empty() {
            return;
        }
        for &r in roots {
            if self.is_alive(r) {
                self.detach_slot(r, undo, delta);
            }
        }
        if self.has_exiting() {
            for &s in slots {
                if !self.is_alive(s) {
                    continue;
                }
                let mut cur = decode(self.topo[s].first_child);
                while let Some(c) = cur {
                    let next = decode(self.topo[c].next_sibling);
                    if self.is_exiting(c) {
                        self.detach_slot(c, undo, delta);
                        self.record_node_mutation(c, undo, None);
                        self.slots[c].set_parent(None);
                    }
                    cur = next;
                }
            }
        }
        let words = self.slots.len().div_ceil(64);
        if self.parked_bits.len() < words {
            self.parked_bits.resize(words, 0);
        }
        undo.parked_staged.reserve(slots.len());
        delta.parked.reserve(slots.len());
        for &s in slots {
            debug_assert!(self.is_present(s), "stage_park_subtree on non-present slot {s}");
            debug_assert!(!self.is_parked(s), "stage_park_subtree on already-parked slot {s}");
            let old_id = self.slots[s].id;
            alive_set(&mut self.alive, s, false);
            alive_set(&mut self.parked_bits, s, true);
            if self.slots[s].flags.has(NodeFlags::IMPLICIT_STATIC) {
                self.implicit_static_count -= 1;
            }
            self.live_count -= 1;
            self.present_count -= 1;
            self.parked_count += 1;
            self.record_built_id_change(s, old_id, NodeId(0), Some(undo));
            if old_id != NodeId(0) {
                self.remove_index_if(old_id, s, undo);
            }
            undo.record_parked_staged(s);
            delta.parked.push(s);
        }
    }

    /// Re-attaches parked `slots` (rooted at `roots`) back into the live tree in place with zero
    /// [`Node`] clones and intact interior [`SlotTopo`] links.
    ///
    /// For any `PARKED_EXITING` slot (`alive == 1 && parked == 1`), detaches all exiting slots in
    /// the batch (and any unrelated exiting children beneath them) before swapping parked
    /// `(Node, SlotTopo)` payloads back from `parked_exiting_backup`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn unpark_slots(
        &mut self,
        roots: &[SlotId],
        slots: &[SlotId],
        fast_ids: bool,
        parent: Option<NodeSlot>,
        root_vm: bool,
        undo: &mut CommitUndo,
        delta: &mut CommitDelta,
    ) {
        if slots.is_empty() {
            return;
        }
        if self.has_exiting() {
            // Pass 1: unlink every exiting slot in the batch before any parked `SlotTopo` is
            // swapped in, so unlinking an exiting child never mutates a restored parent's links.
            for &slot in slots {
                let s = slot.0 as usize;
                if self.is_alive(s) {
                    undo.record_topo(s, self.topo[s]);
                    self.detach_slot(s, undo, delta);
                    delta.topo_changed.push(s);
                }
            }
            // Pass 2: any remaining direct child of an exiting slot in this batch is outside the
            // batch (e.g. an earlier-commit exiting child); detach it as a standalone exiting root.
            for &slot in slots {
                let s = slot.0 as usize;
                if !self.is_alive(s) {
                    continue;
                }
                let mut cur = decode(self.topo[s].first_child);
                while let Some(c) = cur {
                    let next = decode(self.topo[c].next_sibling);
                    if self.is_alive(c) {
                        self.detach_slot(c, undo, delta);
                        self.record_node_mutation(c, undo, None);
                        self.slots[c].set_parent(None);
                    }
                    cur = next;
                }
            }
        }
        let single_root = roots.len() == 1;
        delta.unparked.reserve(slots.len());
        for (k, &slot) in slots.iter().enumerate() {
            let s = slot.0 as usize;
            let is_root = if single_root { k == 0 } else { roots.contains(&slot) };
            debug_assert!(self.is_parked(s), "unpark_slots on non-parked slot {s}");
            let is_exiting_dual = self.is_alive(s);
            if !fast_ids {
                let existing_path = {
                    let pnode = if is_exiting_dual {
                        &self.parked_exiting_backup[&s].0
                    } else {
                        &self.slots[s]
                    };
                    match self.path_ids.get_key_value(pnode.path.as_str()) {
                        Some((existing, &id)) => {
                            debug_assert_eq!(id, pnode.id);
                            Some(existing.clone())
                        }
                        None => None,
                    }
                };
                if let Some(p) = existing_path {
                    if is_exiting_dual {
                        self.parked_exiting_backup
                            .get_mut(&s)
                            .expect("parked+alive slot missing backup")
                            .0
                            .path = p;
                    } else {
                        self.slots[s].path = p;
                    }
                } else {
                    let (p, id) = if is_exiting_dual {
                        let pn = &self.parked_exiting_backup[&s].0;
                        (pn.path.clone(), pn.id)
                    } else {
                        let pn = &self.slots[s];
                        (pn.path.clone(), pn.id)
                    };
                    self.path_ids.insert(p, id);
                }
            } else {
                #[cfg(debug_assertions)]
                {
                    let pnode = if is_exiting_dual {
                        &self.parked_exiting_backup[&s].0
                    } else {
                        &self.slots[s]
                    };
                    debug_assert_eq!(
                        self.path_ids.get(pnode.path.as_str()).copied(),
                        Some(pnode.id),
                        "fast parked splice requires resident path_ids mapping"
                    );
                }
            }
            let update_node = |n: &mut Node| -> (u32, u32) {
                let prev_epoch = n.epoch;
                let prev_flags = (n.flags.0 & NodeFlags::EPOCH_IGNORE)
                    | if is_root { UNPARKED_ROOT_BIT } else { 0 }
                    | if n.layout_released() { UNPARKED_LAYOUT_RELEASED_BIT } else { 0 };
                n.taffy = slot;
                let keep_epoch = fast_ids
                    && prev_epoch != 0
                    && n.input.is_none()
                    && !n.is_secure()
                    && !n.has_table_overflow()
                    && n.vis.cold.get().and_then(|vc| vc.shape_builder.as_ref()).is_none();
                if !keep_epoch {
                    n.epoch = crate::runtime::paint::state::next_epoch();
                }
                n.flags.set(NodeFlags::REBUILT, true);
                n.flags.set(NodeFlags::REPAINTED, true);
                n.flags.set(NodeFlags::IMPLICIT_STATIC, false);
                n.set_virtual_mount(is_root && root_vm);
                if is_root {
                    debug_assert!(
                        n.parent().is_none(),
                        "committed parked root {s} must have parent=None"
                    );
                    n.set_parent(parent);
                }
                (prev_epoch, prev_flags)
            };
            if is_exiting_dual {
                debug_assert!(self.slots[s].geom_flags.is_exiting());
                undo.save_exiting_slots(self.exiting_slots.iter().copied());
                undo.record_exiting_changed(s, true);
                if let Some(pos) = self.exiting_slots.iter().position(|&es| es == s) {
                    self.exiting_slots.remove(pos);
                }
                self.present_count += 1;
                let (mut parked_node, parked_topo) = self
                    .parked_exiting_backup
                    .remove(&s)
                    .expect("parked+alive slot missing backup");
                let (prev_epoch, prev_flags) = update_node(&mut parked_node);
                let new_id = parked_node.id;
                let exit_node = std::mem::replace(&mut self.slots[s], parked_node);
                debug_assert_eq!(exit_node.id, new_id);
                undo.record_updated_node(s, exit_node);
                self.topo[s] = parked_topo;
                alive_set(&mut self.parked_bits, s, false);
                self.parked_count -= 1;
                undo.record_unparked_exiting(s, parked_topo, prev_epoch, prev_flags);
                delta.unparked.push(s);
            } else {
                let (prev_epoch, prev_flags) = update_node(&mut self.slots[s]);
                let new_id = self.slots[s].id;
                alive_set(&mut self.parked_bits, s, false);
                alive_set(&mut self.alive, s, true);
                self.parked_count -= 1;
                self.live_count += 1;
                self.present_count += 1;
                undo.record_unparked(s, prev_epoch, prev_flags);
                self.record_built_id_change(s, NodeId(0), new_id, Some(undo));
                if new_id != NodeId(0) {
                    self.insert_index(new_id, s, undo);
                }
                delta.unparked.push(s);
            }
        }
    }

    /// Re-inserts a removed node into its exact former `slot` as a live `EXITING` node during
    /// `finalize_apply` (after `apply` has finished reading `OldTreeView`).
    #[doc(hidden)]
    pub fn reinsert_exiting_slot(
        &mut self,
        slot: NodeSlot,
        mut node: Node,
        parent: Option<NodeSlot>,
        origin: [f32; 2],
        delta: &mut CommitDelta,
    ) {
        self.ensure_slot_len(slot + 1);
        debug_assert!(!self.is_alive(slot), "reinsert_exiting_slot on live slot {slot}");
        if self.is_parked(slot) {
            let parked_node = std::mem::replace(&mut self.slots[slot], Node::tombstone());
            let parked_topo = std::mem::replace(&mut self.topo[slot], SlotTopo::EMPTY);
            self.parked_exiting_backup.insert(slot, (parked_node, parked_topo));
        }
        let id = node.id;
        node.taffy = SlotId(slot as u32);
        node.flags.set(NodeFlags::IMPLICIT_STATIC, false);
        node.geom_flags.set(NodeGeomFlags::EXITING, true);
        node.set_parent(None);
        self.slots[slot] = node;
        self.topo[slot] = SlotTopo::EMPTY;
        if slot < self.root_origins.len() {
            self.root_origins[slot] = origin;
        }
        alive_set(&mut self.alive, slot, true);
        self.live_count += 1;
        self.exiting_slots.push(slot);
        if let Some(p) = parent
            && self.is_alive(p)
            && p != slot
        {
            let prev_tail = self.topo[p].last_child;
            link_child_tail(&mut self.topo, &mut self.slots, p, slot);
            if prev_tail != TOPO_NONE {
                delta.topo_changed.push(prev_tail as usize);
            }
            delta.topo_changed.push(p);
        }
        delta.topo_changed.push(slot);
        self.record_built_id_change(slot, NodeId(0), id, None);
        if id != NodeId(0) {
            self.node_index.insert(id, slot);
        }
    }

    /// Permanently frees live `slot` during `prune_exited` (between commits, no undo): detaches
    /// from its parent, detaches any still-alive children (`parent = None`), swaps in
    /// `Node::tombstone()`, clears its alive bit, and updates counts. Returns the removed `Node`.
    /// Caller is responsible for compacting `exiting_slots` and removing from `node_index`.
    #[doc(hidden)]
    pub fn free_slot(&mut self, slot: NodeSlot) -> Node {
        debug_assert!(self.is_alive(slot), "free_slot on dead slot {slot}");
        unlink_slot_if_linked(&mut self.topo, &mut self.slots, slot, false);
        let mut child = decode(self.topo[slot].first_child);
        while let Some(c) = child {
            let next = decode(self.topo[c].next_sibling);
            if self.is_alive(c) {
                self.slots[c].set_parent(None);
            }
            self.topo[c].prev_sibling = TOPO_NONE;
            self.topo[c].next_sibling = TOPO_NONE;
            child = next;
        }
        let was_exiting = self.slots[slot].geom_flags.is_exiting();
        let (next_node, next_topo) = if self.is_parked(slot) {
            debug_assert!(
                self.parked_exiting_backup.contains_key(&slot),
                "parked+alive slot {slot} missing backup in free_slot"
            );
            self.parked_exiting_backup
                .remove(&slot)
                .unwrap_or_else(|| (Node::tombstone(), SlotTopo::EMPTY))
        } else {
            (Node::tombstone(), SlotTopo::EMPTY)
        };
        let prev = std::mem::replace(&mut self.slots[slot], next_node);
        self.record_built_id_change(slot, prev.id, NodeId(0), None);
        self.topo[slot] = next_topo;
        if slot < self.root_origins.len() {
            self.root_origins[slot] = [0.0, 0.0];
        }
        alive_set(&mut self.alive, slot, false);
        self.live_count -= 1;
        if !was_exiting {
            if prev.flags.has(NodeFlags::IMPLICIT_STATIC) {
                self.implicit_static_count -= 1;
            }
            self.present_count -= 1;
        }
        prev
    }

    /// Releases the parked half of `slot` on eviction or staged-park discard.
    ///
    /// No-op when `slot` is not currently parked (so Pass 2 `retain_retry_staging` never
    /// tombstones a slot already restored to live by rollback). When `slot` is simultaneously
    /// `EXITING`, removes only its `parked_exiting_backup` entry; otherwise tombstones
    /// `slots[slot]` and clears `topo[slot]`.
    #[inline]
    #[doc(hidden)]
    pub fn free_parked_slot(&mut self, slot: NodeSlot) {
        if !self.is_parked(slot) {
            return;
        }
        alive_set(&mut self.parked_bits, slot, false);
        self.parked_count -= 1;
        if self.is_alive(slot) {
            let _ = self.parked_exiting_backup.remove(&slot);
        } else {
            self.slots[slot] = Node::tombstone();
            if slot < self.topo.len() && self.topo[slot] != SlotTopo::EMPTY {
                self.topo[slot] = SlotTopo::EMPTY;
                self.parked_topo_gen = self.parked_topo_gen.wrapping_add(1);
            }
        }
    }
}
