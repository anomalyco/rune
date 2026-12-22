#![forbid(unsafe_code)]
//! Sparse-slot capacity, liveness, opaque CTZ iteration, in-place `SlotTopo` mutation helpers,
//! dense-preview swap storage, and test-only mutators on [`TreeState`].

use std::fmt;
use std::iter::FusedIterator;

use super::super::topo::{
    SlotTopo, rebuild_topo,
};
#[cfg(any(test, feature = "test-helpers"))]
use super::NodeGeomFlags;
use super::{
    CommitUndo, HashMap, MRect, Node, NodeId, NodeSlot, NodeTables, OldTreeScratch, OldTreeView,
    TreeState,
};

#[inline(always)]
pub(crate) fn alive_get(alive: &[u64], slot: NodeSlot) -> bool {
    alive
        .get(slot >> 6)
        .is_some_and(|&w| (w >> (slot & 63)) & 1 != 0)
}

#[inline(always)]
pub(crate) fn alive_set(alive: &mut [u64], slot: NodeSlot, on: bool) {
    let word = slot >> 6;
    let mask = 1u64 << (slot & 63);
    if on {
        alive[word] |= mask;
    } else {
        alive[word] &= !mask;
    }
}

#[inline(always)]
pub(crate) fn mask_tail_bits(alive: &mut [u64], slot_len: usize) {
    let rem = slot_len & 63;
    if rem != 0
        && let Some(last) = alive.last_mut()
    {
        *last &= (1u64 << rem) - 1;
    }
}

/// Disjoint mutable borrow of the fields needed by in-place layout and live-latch passes.
#[doc(hidden)]
pub struct TreeLayoutMut<'a> {
    pub nodes: &'a mut [Node],
    pub topo: &'a [SlotTopo],
    pub alive: &'a [u64],
    pub tables: &'a NodeTables,
    pub local_overrides: &'a mut HashMap<NodeId, MRect>,
    pub root_origins: &'a mut Vec<[f32; 2]>,
    pub exiting_boxes: &'a HashMap<NodeId, rune_layout::BoxLayout>,
    pub hidden_boxes: &'a [(NodeId, rune_layout::BoxLayout)],
}

/// Saved sparse backing storage swapped out while painting a synthetic dense drag preview.
#[doc(hidden)]
pub struct SavedTreeStorage {
    slots: Vec<Node>,
    alive: Vec<u64>,
    exiting_slots: Vec<NodeSlot>,
    topo: Vec<SlotTopo>,
    topo_was_synced: bool,
    root_slot: Option<NodeSlot>,
    app_root: usize,
    live_count: usize,
    present_count: usize,
}

#[derive(Clone)]
struct AliveBitsIter<'a> {
    alive: &'a [u64],
    word_idx: usize,
    cur_word: u64,
    limit: usize,
}

impl<'a> AliveBitsIter<'a> {
    #[inline(always)]
    fn new(alive: &'a [u64], limit: usize) -> Self {
        let cur_word = alive.first().copied().unwrap_or(0);
        Self { alive, word_idx: 0, cur_word, limit }
    }

    #[inline(always)]
    fn next_slot(&mut self) -> Option<NodeSlot> {
        loop {
            if self.cur_word != 0 {
                let bit = self.cur_word.trailing_zeros() as usize;
                self.cur_word &= self.cur_word - 1;
                let s = (self.word_idx << 6) | bit;
                if s < self.limit {
                    return Some(s);
                }
                self.cur_word = 0;
                self.word_idx = self.alive.len();
                return None;
            }
            self.word_idx += 1;
            if self.word_idx >= self.alive.len() {
                return None;
            }
            self.cur_word = self.alive[self.word_idx];
        }
    }
}

/// Opaque CTZ bitset iterator over live `&Node` references in a [`TreeState`].
#[derive(Clone)]
#[doc(hidden)]
pub struct NodesIter<'a> {
    slots: &'a [Node],
    bits: AliveBitsIter<'a>,
    remaining: usize,
    present_only: bool,
}

impl fmt::Debug for NodesIter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodesIter").finish_non_exhaustive()
    }
}

impl<'a> Iterator for NodesIter<'a> {
    type Item = &'a Node;

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        while let Some(s) = self.bits.next_slot() {
            let n = &self.slots[s];
            if !self.present_only || !n.geom_flags.is_exiting() {
                self.remaining = self.remaining.saturating_sub(1);
                return Some(n);
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl FusedIterator for NodesIter<'_> {}

/// Opaque CTZ bitset iterator over live `(NodeSlot, &Node)` pairs in a [`TreeState`].
#[derive(Clone)]
#[doc(hidden)]
pub struct SlotNodesIter<'a> {
    slots: &'a [Node],
    bits: AliveBitsIter<'a>,
    remaining: usize,
    present_only: bool,
}

impl fmt::Debug for SlotNodesIter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlotNodesIter").finish_non_exhaustive()
    }
}

impl<'a> Iterator for SlotNodesIter<'a> {
    type Item = (NodeSlot, &'a Node);

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        while let Some(s) = self.bits.next_slot() {
            let n = &self.slots[s];
            if !self.present_only || !n.geom_flags.is_exiting() {
                self.remaining = self.remaining.saturating_sub(1);
                return Some((s, n));
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl FusedIterator for SlotNodesIter<'_> {}

/// Reverse CTZ iterator over live slots (fallback when `SlotTopo` is unsynced in unit tests).
#[derive(Clone)]
pub(super) struct AliveBitsRevIter<'a> {
    alive: &'a [u64],
    word_idx: usize,
    cur_word: u64,
    started: bool,
}

impl<'a> AliveBitsRevIter<'a> {
    #[inline]
    pub(super) fn new(alive: &'a [u64], limit: usize) -> Self {
        let words = limit.div_ceil(64).min(alive.len());
        if words == 0 {
            return Self { alive: &[], word_idx: 0, cur_word: 0, started: true };
        }
        let last = words - 1;
        let mut cur_word = alive[last];
        let rem = limit & 63;
        if rem != 0 {
            cur_word &= (1u64 << rem) - 1;
        }
        Self { alive: &alive[..words], word_idx: last, cur_word, started: false }
    }
}

impl Iterator for AliveBitsRevIter<'_> {
    type Item = NodeSlot;

    #[inline(always)]
    fn next(&mut self) -> Option<NodeSlot> {
        loop {
            if self.cur_word != 0 {
                let bit = 63 - (self.cur_word.leading_zeros() as usize);
                self.cur_word &= !(1u64 << bit);
                return Some((self.word_idx << 6) | bit);
            }
            if self.started && self.word_idx == 0 {
                return None;
            }
            self.started = true;
            if self.word_idx == 0 {
                return None;
            }
            self.word_idx -= 1;
            self.cur_word = self.alive[self.word_idx];
        }
    }
}

/// Opaque iterator over exiting [`NodeSlot`] indices in exit order.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ExitingSlots<'a> {
    inner: std::iter::Copied<std::slice::Iter<'a, NodeSlot>>,
}

impl<'a> ExitingSlots<'a> {
    #[inline(always)]
    pub(crate) fn new(slice: &'a [NodeSlot]) -> Self {
        Self { inner: slice.iter().copied() }
    }

    /// Returns `true` when no exiting slots remain in this iterator.
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.inner.len() == 0
    }
}

impl Iterator for ExitingSlots<'_> {
    type Item = NodeSlot;

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next()
    }

    #[inline(always)]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }

    #[inline(always)]
    fn count(self) -> usize {
        self.inner.len()
    }

    #[inline(always)]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth(n)
    }

    #[inline(always)]
    fn last(mut self) -> Option<Self::Item> {
        self.inner.next_back()
    }
}

impl DoubleEndedIterator for ExitingSlots<'_> {
    #[inline(always)]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back()
    }

    #[inline(always)]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        self.inner.nth_back(n)
    }
}

impl ExactSizeIterator for ExitingSlots<'_> {
    #[inline(always)]
    fn len(&self) -> usize {
        self.inner.len()
    }
}

impl FusedIterator for ExitingSlots<'_> {}

impl TreeState {
    /// Upper-bound slot table length for sizing and bounds-checking `NodeSlot`-indexed side
    /// vectors (may include dead/free/parked tombstones).
    #[inline(always)]
    #[doc(hidden)]
    pub fn slot_cap(&self) -> usize {
        self.slots.len()
    }

    /// Returns `true` when `slot` refers to a currently live (present or exiting) node.
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_alive(&self, slot: NodeSlot) -> bool {
        slot < self.slots.len() && alive_get(&self.alive, slot)
    }

    /// Returns `true` when at least one live exiting node is currently held in the tree.
    #[inline(always)]
    #[doc(hidden)]
    pub fn has_exiting(&self) -> bool {
        !self.exiting_slots.is_empty()
    }

    /// Returns `true` when any live slot may carry `NodeGeomFlags::EXITING` (including synthetic
    /// dense drag-preview snapshots backed by `exiting_boxes`).
    #[inline(always)]
    pub(super) fn may_have_exiting(&self) -> bool {
        !self.exiting_slots.is_empty() || !self.exiting_boxes.is_empty()
    }

    /// Exiting slot indices in exit order.
    #[inline(always)]
    #[doc(hidden)]
    pub fn exiting_slots_slice(&self) -> &[NodeSlot] {
        &self.exiting_slots
    }

    /// Raw contiguous slot slice (may contain `Node::tombstone()` at dead slots).
    /// Callers must only index slots known to be live (`is_alive(s)`).
    #[inline(always)]
    #[doc(hidden)]
    pub fn slots_slice(&self) -> &[Node] {
        &self.slots
    }

    /// Raw mutable contiguous slot slice (may contain `Node::tombstone()` at dead slots).
    #[inline(always)]
    #[doc(hidden)]
    pub fn slots_slice_mut(&mut self) -> &mut [Node] {
        &mut self.slots
    }

    /// Raw liveness bitset parallel to `slots_slice()`.
    #[inline(always)]
    #[doc(hidden)]
    pub fn alive_bits(&self) -> &[u64] {
        &self.alive
    }

    /// Iterates every live `&Node` (present plus exiting) in slot order via CTZ scan.
    #[inline]
    #[doc(hidden)]
    pub fn iter_nodes(&self) -> NodesIter<'_> {
        NodesIter {
            slots: &self.slots,
            bits: AliveBitsIter::new(&self.alive, self.slots.len()),
            remaining: self.live_count,
            present_only: false,
        }
    }

    /// Iterates every live present (non-exiting) `&Node` in slot order via CTZ scan.
    #[inline]
    #[doc(hidden)]
    pub fn iter_present_nodes(&self) -> NodesIter<'_> {
        NodesIter {
            slots: &self.slots,
            bits: AliveBitsIter::new(&self.alive, self.slots.len()),
            remaining: self.present_count,
            present_only: self.may_have_exiting(),
        }
    }

    /// Iterates every live `(NodeSlot, &Node)` pair (present plus exiting) in slot order via CTZ.
    #[inline]
    #[doc(hidden)]
    pub fn iter_slot_nodes(&self) -> SlotNodesIter<'_> {
        SlotNodesIter {
            slots: &self.slots,
            bits: AliveBitsIter::new(&self.alive, self.slots.len()),
            remaining: self.live_count,
            present_only: false,
        }
    }

    /// Iterates every live present `(NodeSlot, &Node)` pair in slot order via CTZ.
    #[inline]
    #[doc(hidden)]
    pub fn iter_present_slot_nodes(&self) -> SlotNodesIter<'_> {
        SlotNodesIter {
            slots: &self.slots,
            bits: AliveBitsIter::new(&self.alive, self.slots.len()),
            remaining: self.present_count,
            present_only: self.may_have_exiting(),
        }
    }

    /// Saves pre-commit scalar counters into `undo`.
    #[inline]
    #[doc(hidden)]
    pub fn save_commit_scalars(&self, undo: &mut CommitUndo) {
        undo.save_scalars(
            self.slots.len(),
            self.root_slot,
            self.app_root,
            self.present_count,
            self.live_count,
        );
    }

    /// Borrows a pre-commit [`OldTreeView`] over `self` and a populated `scratch` / `undo`.
    #[inline]
    #[doc(hidden)]
    pub fn old_tree_view<'a>(
        &'a self,
        scratch: &'a OldTreeScratch,
        undo: &'a CommitUndo,
    ) -> OldTreeView<'a> {
        scratch.view(
            &self.slots,
            &self.topo,
            &self.root_origins,
            &self.local_overrides,
            Some(&self.alive),
            undo,
        )
    }

    /// Shrinks private backing slot vectors during idle rest.
    pub(crate) fn shrink_slot_storage(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.slots, 64);
        crate::runtime::rest::shrink_vec(&mut self.alive, 8);
        crate::runtime::rest::shrink_vec(&mut self.exiting_slots, 16);
    }

    /// Shrinks/rebuilds `node_index` from live slots during idle rest.
    pub(crate) fn rest_node_index(&mut self) {
        self.node_index.rest_alive(&self.slots, &self.alive, self.live_count);
    }

    /// Direct mutable access to `exiting_slots` for order-preserving compaction in `prune_exited`.
    #[inline(always)]
    pub(crate) fn exiting_slots_mut(&mut self) -> &mut Vec<NodeSlot> {
        &mut self.exiting_slots
    }

    /// Swaps in a synthetic dense preorder `nodes` buffer for painting a drag preview without
    /// bumping `nodes_gen`. Pair with [`Self::restore_after_dense_preview`].
    #[doc(hidden)]
    pub fn swap_in_dense_preview(&mut self, nodes: &mut Vec<Node>) -> SavedTreeStorage {
        let n = nodes.len();
        let mut next_alive = vec![!0u64; n.div_ceil(64)];
        mask_tail_bits(&mut next_alive, n);
        let mut next_topo = Vec::new();
        rebuild_topo(nodes, &mut next_topo);
        let saved = SavedTreeStorage {
            slots: std::mem::take(nodes),
            alive: std::mem::replace(&mut self.alive, next_alive),
            exiting_slots: std::mem::take(&mut self.exiting_slots),
            topo: std::mem::replace(&mut self.topo, next_topo),
            topo_was_synced: self.topo_gen == self.nodes_gen,
            root_slot: std::mem::replace(&mut self.root_slot, (n > 0).then_some(0)),
            app_root: std::mem::replace(&mut self.app_root, 0),
            live_count: std::mem::replace(&mut self.live_count, n),
            present_count: std::mem::replace(&mut self.present_count, n),
        };
        let mut saved = saved;
        std::mem::swap(&mut self.slots, &mut saved.slots);
        self.topo_gen = self.nodes_gen;
        saved
    }

    /// Restores sparse storage saved by [`Self::swap_in_dense_preview`].
    #[doc(hidden)]
    pub fn restore_after_dense_preview(&mut self, nodes: &mut Vec<Node>, saved: SavedTreeStorage) {
        *nodes = std::mem::replace(&mut self.slots, saved.slots);
        self.alive = saved.alive;
        self.exiting_slots = saved.exiting_slots;
        self.topo = saved.topo;
        self.topo_gen = if saved.topo_was_synced {
            self.nodes_gen
        } else {
            self.nodes_gen.wrapping_sub(1)
        };
        self.root_slot = saved.root_slot;
        self.app_root = saved.app_root;
        self.live_count = saved.live_count;
        self.present_count = saved.present_count;
    }

    /// Consumes a freshly flattened dense `TreeState` (no dead holes) and returns its backing `Vec`.
    #[inline]
    #[doc(hidden)]
    pub fn into_dense_nodes(self) -> Vec<Node> {
        debug_assert_eq!(self.live_count, self.slots.len());
        self.slots
    }

    /// Test-only helper truncating slot storage (plus `alive`, `root_origins`, `topo`, and
    /// `exiting_slots`), updating counts, and marking `nodes` replaced.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn truncate_slots_for_test(&mut self, len: usize) {
        if len >= self.slots.len() {
            self.nodes_replaced();
            return;
        }
        let tracked_end = self.slots.len().min(self.built_slot_cap);
        if !self.built_compacted && len < tracked_end {
            for s in len..tracked_end {
                let old_id = self.slots[s].id;
                self.record_built_id_change(s, old_id, NodeId(0), None);
            }
        }
        self.slots.truncate(len);
        self.alive.truncate(len.div_ceil(64));
        mask_tail_bits(&mut self.alive, len);
        self.root_origins.truncate(len);
        self.topo.truncate(len);
        self.exiting_slots.retain(|&s| s < len && alive_get(&self.alive, s));
        self.live_count = self.alive.iter().map(|w| w.count_ones() as usize).sum();
        self.present_count = self.live_count.saturating_sub(self.exiting_slots.len());
        if self.root_slot.is_some_and(|r| r >= len || !alive_get(&self.alive, r)) {
            self.root_slot = self.iter_present_slot_nodes().next().map(|(s, _)| s);
        }
        self.topo_needs_rebuild = true;
        self.nodes_replaced();
    }

    /// Test-only helper clearing slot storage and resetting counters.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn clear_slots_for_test(&mut self) {
        let tracked_end = self.slots.len().min(self.built_slot_cap);
        if !self.built_compacted && tracked_end > 0 {
            for s in 0..tracked_end {
                let old_id = self.slots[s].id;
                self.record_built_id_change(s, old_id, NodeId(0), None);
            }
        }
        self.slots.clear();
        self.alive.clear();
        self.exiting_slots.clear();
        self.root_origins.clear();
        self.topo.clear();
        self.root_slot = None;
        self.app_root = 0;
        self.live_count = 0;
        self.present_count = 0;
        self.topo_needs_rebuild = true;
        self.nodes_replaced();
    }

    /// Test-only helper swapping two slots in `slots` (plus `alive` bits and `root_origins`).
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn swap_slots_for_test(&mut self, a: NodeSlot, b: NodeSlot) {
        if a != b {
            let old_a = self.slots[a].id;
            let old_b = self.slots[b].id;
            self.record_built_id_change(a, old_a, old_b, None);
            self.record_built_id_change(b, old_b, old_a, None);
        }
        self.slots.swap(a, b);
        let aa = alive_get(&self.alive, a);
        let ab = alive_get(&self.alive, b);
        alive_set(&mut self.alive, a, ab);
        alive_set(&mut self.alive, b, aa);
        if a < self.root_origins.len() && b < self.root_origins.len() {
            self.root_origins.swap(a, b);
        }
        for s in &mut self.exiting_slots {
            if *s == a {
                *s = b;
            } else if *s == b {
                *s = a;
            }
        }
        if self.root_slot == Some(a) {
            self.root_slot = Some(b);
        } else if self.root_slot == Some(b) {
            self.root_slot = Some(a);
        }
        self.topo_needs_rebuild = true;
        self.nodes_replaced();
    }

    /// Test-only helper appending a node (marking it alive, updating `root_slot` / counts /
    /// `exiting_slots`), marking `nodes` replaced, and returning its assigned slot.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn push_node_for_test(&mut self, node: Node) -> NodeSlot {
        let slot = self.slots.len();
        let id = node.id;
        let exiting = node.geom_flags.is_exiting();
        let is_root = !exiting && node.parent().is_none();
        self.slots.push(node);
        self.record_built_id_change(slot, NodeId(0), id, None);
        let words = self.slots.len().div_ceil(64);
        if self.alive.len() < words {
            self.alive.resize(words, 0);
        }
        alive_set(&mut self.alive, slot, true);
        self.live_count += 1;
        if exiting {
            self.exiting_slots.push(slot);
        } else {
            self.present_count += 1;
            if is_root && self.root_slot.is_none() {
                self.root_slot = Some(slot);
            }
        }
        if !self.root_origins.is_empty() && self.root_origins.len() == slot {
            self.root_origins.push([0.0, 0.0]);
        }
        self.topo_needs_rebuild = true;
        self.nodes_replaced();
        slot
    }

    /// Test-only helper returning the backing slot buffer's allocated capacity.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn slots_capacity_for_test(&self) -> usize {
        self.slots.capacity()
    }

    /// Test-only helper reserving exact capacity for at least `additional` additional slots.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn reserve_slots_exact_for_test(&mut self, additional: usize) {
        self.slots.reserve_exact(additional);
    }

    /// Test-only helper toggling `NodeGeomFlags::EXITING` on live `slot` and keeping
    /// `exiting_slots`, `present_count`, and `root_slot` consistent.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn set_slot_exiting_for_test(&mut self, slot: NodeSlot, exiting: bool) {
        if !self.is_alive(slot) {
            return;
        }
        let was = self.slots[slot].geom_flags.is_exiting();
        if was == exiting {
            return;
        }
        self.slots[slot].geom_flags.set(NodeGeomFlags::EXITING, exiting);
        if exiting {
            self.present_count -= 1;
            self.exiting_slots.push(slot);
            if self.root_slot == Some(slot) {
                self.root_slot = self.iter_present_slot_nodes().next().map(|(s, _)| s);
            }
        } else {
            if let Some(pos) = self.exiting_slots.iter().position(|&s| s == slot) {
                self.exiting_slots.remove(pos);
            }
            self.present_count += 1;
            if self.root_slot.is_none() && self.slots[slot].parent().is_none() {
                self.root_slot = Some(slot);
            }
        }
        self.nodes_replaced();
    }

    /// Test-only helper constructing a `TreeState` directly from a dense slice of nodes.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn set_dense_nodes_for_test(&mut self, nodes: Vec<Node>) {
        self.clear_slots_for_test();
        for n in nodes {
            self.push_node_for_test(n);
        }
    }

    /// Disjoint mutable borrow of a single node slot alongside read-only geometry/table state.
    #[inline]
    #[allow(clippy::type_complexity)]
    #[doc(hidden)]
    pub fn split_node_mut(
        &mut self,
        slot: NodeSlot,
    ) -> (
        &mut Node,
        &NodeTables,
        &HashMap<NodeId, MRect>,
        &HashMap<NodeId, rune_layout::BoxLayout>,
        &[(NodeId, rune_layout::BoxLayout)],
        &[[f32; 2]],
    ) {
        debug_assert!(self.is_alive(slot));
        (
            &mut self.slots[slot],
            &self.tables,
            &self.local_overrides,
            &self.exiting_boxes,
            &self.hidden_boxes,
            &self.root_origins,
        )
    }

    /// Disjoint mutable borrow of the fields needed by in-place layout and live-latch passes.
    #[inline]
    #[doc(hidden)]
    pub fn split_layout_mut(&mut self) -> TreeLayoutMut<'_> {
        TreeLayoutMut {
            nodes: &mut self.slots,
            topo: &self.topo,
            alive: &self.alive,
            tables: &self.tables,
            local_overrides: &mut self.local_overrides,
            root_origins: &mut self.root_origins,
            exiting_boxes: &self.exiting_boxes,
            hidden_boxes: &self.hidden_boxes,
        }
    }
}
