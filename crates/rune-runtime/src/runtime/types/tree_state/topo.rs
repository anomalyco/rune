//! Zero-allocation intrusive topology synchronization and traversal helpers on [`TreeState`].

#[cfg(debug_assertions)]
use super::super::topo::debug_verify_topo_with_parked;
use super::super::topo::{
    decode, is_ancestor_or_eq, next_skip_unbounded, prev_present_within, rightmost_present,
};
use super::slots::{AliveBitsRevIter, SlotNodesIter, alive_get, alive_set};
#[cfg(any(test, feature = "test-helpers"))]
use super::rebuild_topo_alive;
use super::{
    ChildrenIter, ChildrenRevIter, ExitingSlots, Node, NodeId, NodeSlot, PreorderCursor,
    PreorderIter, SlotTopo, TOPO_NONE, TreeState, reserve_quarter_octave,
};
use rune_layout::SlotId;

enum WalkNodesInner<'a> {
    Synced {
        slots: &'a [Node],
        present: PreorderIter<'a>,
        exiting: std::slice::Iter<'a, NodeSlot>,
    },
    Unsynced(SlotNodesIter<'a>),
}

/// Iterator over every live `(NodeSlot, &Node)` in pre-order (present, then exiting) when
/// `SlotTopo` is synced, or in ascending live-slot order otherwise.
pub struct WalkNodes<'a>(WalkNodesInner<'a>);

impl<'a> Iterator for WalkNodes<'a> {
    type Item = (NodeSlot, &'a Node);

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            WalkNodesInner::Synced { slots, present, exiting } => {
                if let Some(s) = present.next() {
                    Some((s, &slots[s]))
                } else {
                    exiting.next().map(|&s| (s, &slots[s]))
                }
            }
            WalkNodesInner::Unsynced(it) => it.next(),
        }
    }
}

enum WalkNodesRevInner<'a> {
    Synced {
        slots: &'a [Node],
        topo: &'a [SlotTopo],
        root: Option<NodeSlot>,
        exiting: std::iter::Rev<std::slice::Iter<'a, NodeSlot>>,
        cur_present: Option<NodeSlot>,
    },
    Unsynced {
        slots: &'a [Node],
        bits: AliveBitsRevIter<'a>,
    },
}

/// Iterator over every live `(NodeSlot, &Node)` in reverse exit + reverse pre-order when
/// `SlotTopo` is synced, or in descending live-slot order otherwise.
pub struct WalkNodesRev<'a>(WalkNodesRevInner<'a>);

impl<'a> Iterator for WalkNodesRev<'a> {
    type Item = (NodeSlot, &'a Node);

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            WalkNodesRevInner::Synced { slots, topo, root, exiting, cur_present } => {
                if let Some(&s) = exiting.next() {
                    return Some((s, &slots[s]));
                }
                let cur = (*cur_present)?;
                let r = (*root)?;
                *cur_present = prev_present_within(slots, topo, r, cur);
                Some((cur, &slots[cur]))
            }
            WalkNodesRevInner::Unsynced { slots, bits } => bits.next().map(|s| (s, &slots[s])),
        }
    }
}

enum WalkPresentNodesInner<'a> {
    Synced {
        slots: &'a [Node],
        present: PreorderIter<'a>,
    },
    Unsynced(SlotNodesIter<'a>),
}

/// Iterator over every live present `(NodeSlot, &Node)` in pre-order when `SlotTopo` is synced,
/// or in ascending live-slot order otherwise.
pub struct WalkPresentNodes<'a>(WalkPresentNodesInner<'a>);

impl<'a> Iterator for WalkPresentNodes<'a> {
    type Item = (NodeSlot, &'a Node);

    #[inline(always)]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.0 {
            WalkPresentNodesInner::Synced { slots, present } => {
                present.next().map(|s| (s, &slots[s]))
            }
            WalkPresentNodesInner::Unsynced(it) => it.next(),
        }
    }
}

impl TreeState {
    /// Marks slot storage as modified (or renumbered) so dependent caches refresh.
    #[inline]
    #[doc(hidden)]
    pub fn nodes_changed(&mut self) {
        self.nodes_gen = self.nodes_gen.wrapping_add(1);
    }

    /// Bumped by [`Self::nodes_changed`]: unchanged, slots match what they were.
    #[inline]
    #[doc(hidden)]
    pub fn nodes_gen(&self) -> u64 {
        self.nodes_gen
    }

    /// Slot table length (`slots.len()`) recorded at the last [`Self::note_built`].
    #[inline(always)]
    #[doc(hidden)]
    pub fn built_slot_cap(&self) -> usize {
        self.built_slot_cap
    }

    /// Whether a non-identity [`Self::apply_slot_remap_table`] ran since the last
    /// [`Self::note_built`], invalidating pre-compaction built-slot indices.
    #[inline(always)]
    #[doc(hidden)]
    pub fn built_compacted(&self) -> bool {
        self.built_compacted
    }

    /// Whether `slots` match the node ids the last build indexed its scratch by.
    /// Tracked incrementally via `built_prev_ids` so checks stay `O(1)` with zero scans.
    #[inline]
    #[doc(hidden)]
    pub fn built_matches(&self) -> bool {
        !self.built_compacted
            && self.slots.len() == self.built_slot_cap
            && self.built_prev_ids.is_empty()
    }

    /// Returns the `NodeId` (or `NodeId(0)` for a tombstone) that occupied slot `s` at the last
    /// [`Self::note_built`], or `None` if `s >= built_slot_cap()` or the tree was compacted.
    #[inline]
    #[doc(hidden)]
    pub fn built_id_at(&self, s: usize) -> Option<NodeId> {
        if self.built_compacted || s >= self.built_slot_cap {
            return None;
        }
        if let Some(prev) = self.built_prev_ids.get(s) {
            return Some(prev);
        }
        Some(if self.is_alive(s) { self.slots[s].id } else { NodeId(0) })
    }

    /// Resolves `id` to the slot it occupied at the last [`Self::note_built`], checking `hint`
    /// and `node_index` in `O(1)` before scanning the sparse `built_prev_ids` delta.
    #[inline]
    #[doc(hidden)]
    pub fn built_slot_of_id(&self, hint: usize, id: NodeId) -> Option<usize> {
        if self.built_compacted || id == NodeId(0) {
            return None;
        }
        if self.built_id_at(hint) == Some(id) {
            return Some(hint);
        }
        if let Some(cur) = self.slot_of_id(id)
            && cur != hint
            && self.built_id_at(cur) == Some(id)
        {
            return Some(cur);
        }
        if self.built_prev_ids.is_empty() {
            return None;
        }
        self.built_prev_ids.find_slot(id)
    }

    /// Number of slots currently tracked in the sparse `built_prev_ids` delta.
    #[inline(always)]
    pub(crate) fn built_prev_len(&self) -> usize {
        self.built_prev_ids.len()
    }

    /// Scans the sparse `built_prev_ids` delta for a slot whose last-built id equals `id`.
    #[inline]
    pub(crate) fn find_built_prev_slot(&self, id: NodeId) -> Option<NodeSlot> {
        self.built_prev_ids.find_slot(id)
    }

    /// Builds a reverse `NodeId -> NodeSlot` lookup map over the sparse `built_prev_ids` delta.
    #[inline]
    pub(crate) fn build_built_prev_id_index(&self) -> super::HashMap<NodeId, NodeSlot> {
        self.built_prev_ids.build_id_index()
    }

    /// Records that a paint build indexed its scratch by the current `slots`.
    #[inline]
    #[doc(hidden)]
    pub fn note_built(&mut self) {
        self.built_slot_cap = self.slots.len();
        self.built_compacted = false;
        self.built_prev_ids.clear();
    }

    /// Number of full slot comparisons performed by [`Self::built_matches`] (always `0`).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn built_matches_scans(&self) -> u32 {
        0
    }

    #[inline(always)]
    fn debug_assert_topo_synced(&self) {
        debug_assert_eq!(
            self.topo_gen, self.nodes_gen,
            "TreeState::topo is stale (call mark_topo_synced/sync_topo first)",
        );
        debug_assert_eq!(
            self.topo.len(),
            self.slots.len(),
            "TreeState::topo len mismatch",
        );
    }

    /// Returns `true` when [`Self::topo`] matches `nodes_gen` and `slots.len()`.
    #[inline]
    #[doc(hidden)]
    pub fn topo_is_synced(&self) -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        if self.topo_needs_rebuild {
            return false;
        }
        self.topo_gen == self.nodes_gen && self.topo.len() == self.slots.len()
    }

    /// Monotonic generation bumped when freeing a non-live parked slot clears a non-empty `topo` entry.
    #[inline(always)]
    #[doc(hidden)]
    pub const fn parked_topo_gen(&self) -> u64 {
        self.parked_topo_gen
    }

    /// Marks the authoritatively maintained in-place [`Self::topo`] synchronized with the current
    /// `nodes_gen` without rebuilding sibling links, verifying invariants in debug builds.
    #[inline]
    #[doc(hidden)]
    pub fn mark_topo_synced(&mut self) {
        debug_assert_eq!(self.topo.len(), self.slots.len(), "topo/slots len mismatch");
        self.topo_gen = self.nodes_gen;
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.topo_needs_rebuild = false;
        }
        #[cfg(debug_assertions)]
        {
            if self.parked_count == 0 {
                debug_assert!(
                    self.parked_exiting_backup.is_empty(),
                    "orphan parked_exiting_backup when parked_count == 0"
                );
            }
            debug_verify_topo_with_parked(
                &self.slots,
                &self.alive,
                &self.exiting_slots,
                self.root_slot,
                self.present_count,
                self.live_count,
                &self.topo,
                &self.parked_bits,
                self.parked_count,
                |i| self.parked_exiting_backup.contains_key(&i),
            );
        }
    }

    /// Synchronizes [`Self::topo`]: never rebuilds a sparse production tree (where `SlotTopo` is
    /// maintained authoritatively in place); only rebuilds in test-only builds after synthetic
    /// dense test mutators (`push_node_for_test` / `swap_slots_for_test` / `truncate_slots_for_test`).
    #[inline]
    #[doc(hidden)]
    pub fn sync_topo(&mut self) {
        #[cfg(any(test, feature = "test-helpers"))]
        if self.topo_needs_rebuild || self.topo.len() != self.slots.len() {
            if self.parked_count == 0 {
                rebuild_topo_alive(&self.slots, &self.alive, &mut self.topo);
            } else {
                let prev = std::mem::take(&mut self.topo);
                rebuild_topo_alive(&self.slots, &self.alive, &mut self.topo);
                let limit = prev.len().min(self.topo.len());
                for (i, &link) in prev[..limit].iter().enumerate() {
                    if alive_get(&self.parked_bits, i) && !alive_get(&self.alive, i) {
                        self.topo[i] = link;
                    }
                }
            }
            self.topo_needs_rebuild = false;
            self.mark_topo_synced();
            return;
        }
        if self.topo_gen != self.nodes_gen || self.topo.len() != self.slots.len() {
            self.mark_topo_synced();
        }
    }

    /// Advances `topo_gen` across a `nodes_gen` bump that leaves `topo` untouched.
    #[inline]
    #[doc(hidden)]
    pub fn on_identity_nodes_gen(&mut self, before_gen: u64, after_gen: u64) {
        if self.topo_gen == before_gen && self.topo.len() == self.slots.len() {
            self.topo_gen = after_gen;
        }
    }

    /// Synchronized intrusive topology slice parallel to `slots`.
    #[inline]
    #[doc(hidden)]
    pub fn topo(&self) -> &[SlotTopo] {
        self.debug_assert_topo_synced();
        &self.topo
    }

    /// Primary present root slot, or `None` when the tree has no present root.
    #[inline(always)]
    #[doc(hidden)]
    pub fn root_slot(&self) -> Option<NodeSlot> {
        self.root_slot
    }

    /// Opaque iterator over exiting slots in exit order.
    #[inline(always)]
    #[doc(hidden)]
    pub fn exiting_slots(&self) -> ExitingSlots<'_> {
        ExitingSlots::new(&self.exiting_slots)
    }

    #[inline(always)]
    #[track_caller]
    #[doc(hidden)]
    pub fn node(&self, s: NodeSlot) -> &Node {
        debug_assert!(self.is_alive(s), "TreeState::node({s}) on dead/OOB slot");
        &self.slots[s]
    }

    #[inline(always)]
    #[track_caller]
    #[doc(hidden)]
    pub fn node_mut(&mut self, s: NodeSlot) -> &mut Node {
        debug_assert!(self.is_alive(s), "TreeState::node_mut({s}) on dead/OOB slot");
        &mut self.slots[s]
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn get_node(&self, s: NodeSlot) -> Option<&Node> {
        self.is_alive(s).then(|| &self.slots[s])
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn get_node_mut(&mut self, s: NodeSlot) -> Option<&mut Node> {
        self.is_alive(s).then(|| &mut self.slots[s])
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn is_present(&self, s: NodeSlot) -> bool {
        self.is_alive(s) && !self.slots[s].geom_flags.is_exiting()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn is_exiting(&self, s: NodeSlot) -> bool {
        self.is_alive(s) && self.slots[s].geom_flags.is_exiting()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn parent_of(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.get_node(s).and_then(Node::parent)
    }

    #[inline]
    #[doc(hidden)]
    pub fn first_child(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        self.is_alive(s)
            .then(|| self.topo.get(s).and_then(|t| decode(t.first_child)))
            .flatten()
    }

    /// First live, non-exiting direct child of `s`.
    #[inline]
    #[doc(hidden)]
    pub fn first_present_child(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.children(s).find(|&c| self.is_present(c))
    }

    #[inline]
    #[doc(hidden)]
    pub fn last_child(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        self.is_alive(s)
            .then(|| self.topo.get(s).and_then(|t| decode(t.last_child)))
            .flatten()
    }

    #[inline]
    #[doc(hidden)]
    pub fn next_sibling(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        self.is_alive(s)
            .then(|| self.topo.get(s).and_then(|t| decode(t.next_sibling)))
            .flatten()
    }

    #[inline]
    #[doc(hidden)]
    pub fn prev_sibling(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        self.is_alive(s)
            .then(|| self.topo.get(s).and_then(|t| decode(t.prev_sibling)))
            .flatten()
    }

    #[inline]
    #[doc(hidden)]
    pub fn children(&self, s: NodeSlot) -> ChildrenIter<'_> {
        self.debug_assert_topo_synced();
        let next = self
            .is_alive(s)
            .then(|| self.topo.get(s).and_then(|t| decode(t.first_child)))
            .flatten();
        ChildrenIter { topo: &self.topo, next }
    }

    #[inline]
    #[doc(hidden)]
    pub fn children_rev(&self, s: NodeSlot) -> ChildrenRevIter<'_> {
        self.debug_assert_topo_synced();
        let next = self
            .is_alive(s)
            .then(|| self.topo.get(s).and_then(|t| decode(t.last_child)))
            .flatten();
        ChildrenRevIter { topo: &self.topo, next }
    }

    /// Stackless pre-order DFS over `root`'s subtree (both present and exiting descendants).
    #[inline(always)]
    #[doc(hidden)]
    pub fn walk_preorder(&self, root: NodeSlot) -> PreorderIter<'_> {
        self.debug_assert_topo_synced();
        let next = self.is_alive(root).then_some(root);
        PreorderIter {
            nodes: &self.slots,
            topo: &self.topo,
            root,
            next,
            present_only: false,
        }
    }

    /// Stackless pre-order DFS cursor over `root`'s subtree (both present and exiting).
    #[inline(always)]
    #[doc(hidden)]
    pub fn walk_preorder_skip(&self, root: NodeSlot) -> PreorderCursor<'_> {
        self.debug_assert_topo_synced();
        let next = self.is_alive(root).then_some(root);
        PreorderCursor {
            nodes: &self.slots,
            topo: &self.topo,
            root,
            next,
            last: None,
            present_only: false,
        }
    }

    /// Stackless pre-order DFS over the primary root's present (non-exiting) subtree.
    #[inline(always)]
    #[doc(hidden)]
    pub fn walk_present(&self) -> PreorderIter<'_> {
        self.debug_assert_topo_synced();
        let next = self.root_slot.filter(|&r| self.is_present(r));
        PreorderIter {
            nodes: &self.slots,
            topo: &self.topo,
            root: next.unwrap_or(0),
            next,
            present_only: self.may_have_exiting(),
        }
    }

    /// Stackless pre-order DFS over `root`'s present (non-exiting) subtree.
    #[inline(always)]
    #[doc(hidden)]
    pub fn walk_present_from(&self, root: NodeSlot) -> PreorderIter<'_> {
        self.debug_assert_topo_synced();
        let next = self.is_present(root).then_some(root);
        PreorderIter {
            nodes: &self.slots,
            topo: &self.topo,
            root,
            next,
            present_only: self.may_have_exiting(),
        }
    }

    /// Stackless pre-order DFS cursor over the primary root's present (non-exiting) subtree.
    #[inline(always)]
    #[doc(hidden)]
    pub fn walk_present_skip(&self) -> PreorderCursor<'_> {
        self.debug_assert_topo_synced();
        let next = self.root_slot.filter(|&r| self.is_present(r));
        PreorderCursor {
            nodes: &self.slots,
            topo: &self.topo,
            root: next.unwrap_or(0),
            next,
            last: None,
            present_only: self.may_have_exiting(),
        }
    }

    /// Stackless pre-order DFS cursor over `root`'s present (non-exiting) subtree.
    #[inline(always)]
    #[doc(hidden)]
    pub fn walk_present_from_skip(&self, root: NodeSlot) -> PreorderCursor<'_> {
        self.debug_assert_topo_synced();
        let next = self.is_present(root).then_some(root);
        PreorderCursor {
            nodes: &self.slots,
            topo: &self.topo,
            root,
            next,
            last: None,
            present_only: self.may_have_exiting(),
        }
    }

    /// Whether `candidate` equals `ancestor` or descends from it (false if either slot is dead).
    #[inline]
    #[doc(hidden)]
    pub fn contains_descendant(&self, ancestor: NodeSlot, candidate: NodeSlot) -> bool {
        self.is_alive(ancestor)
            && self.is_alive(candidate)
            && is_ancestor_or_eq(&self.slots, ancestor, candidate)
    }

    /// Next slot in the enclosing root's pre-order walk after skipping `root`'s entire subtree.
    #[inline]
    #[doc(hidden)]
    pub fn subtree_skip_next(&self, root: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        if !self.is_alive(root) {
            return None;
        }
        next_skip_unbounded(&self.slots, &self.topo, root)
    }

    /// Resolves a stable [`NodeId`] to its current [`NodeSlot`].
    #[inline(always)]
    #[doc(hidden)]
    pub fn slot_of_id(&self, id: NodeId) -> Option<NodeSlot> {
        self.node_index.get(&id)
    }

    /// Number of currently live nodes (present plus exiting).
    #[inline(always)]
    #[doc(hidden)]
    pub fn live_len(&self) -> usize {
        self.live_count
    }

    /// Whether no live nodes (present or exiting) exist in the tree.
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.live_count == 0
    }

    /// Number of live present (non-exiting) nodes.
    #[inline(always)]
    #[doc(hidden)]
    pub fn present_count(&self) -> usize {
        self.present_count
    }

    /// Number of live exiting nodes.
    #[inline(always)]
    #[doc(hidden)]
    pub fn exiting_count(&self) -> usize {
        self.exiting_slots.len()
    }

    /// Iterates every live `(NodeSlot, &Node)` (present in pre-order, then exiting) when `topo`
    /// is synced, falling back to CTZ slot order when unsynced.
    #[inline]
    #[doc(hidden)]
    pub fn walk_nodes(&self) -> WalkNodes<'_> {
        if self.topo_is_synced() {
            WalkNodes(WalkNodesInner::Synced {
                slots: &self.slots,
                present: self.walk_present(),
                exiting: self.exiting_slots.iter(),
            })
        } else {
            WalkNodes(WalkNodesInner::Unsynced(self.iter_slot_nodes()))
        }
    }

    /// Iterates every live `(NodeSlot, &Node)` in reverse exit + reverse pre-order when `topo`
    /// is synced, falling back to reverse CTZ slot order when unsynced.
    #[inline]
    #[doc(hidden)]
    pub fn walk_nodes_rev(&self) -> WalkNodesRev<'_> {
        if self.topo_is_synced() {
            let root = self.root_slot.filter(|&r| self.is_present(r));
            let cur_present = root.map(|r| rightmost_present(&self.slots, &self.topo, r));
            WalkNodesRev(WalkNodesRevInner::Synced {
                slots: &self.slots,
                topo: &self.topo,
                root,
                exiting: self.exiting_slots.iter().rev(),
                cur_present,
            })
        } else {
            WalkNodesRev(WalkNodesRevInner::Unsynced {
                slots: &self.slots,
                bits: AliveBitsRevIter::new(&self.alive, self.slots.len()),
            })
        }
    }

    /// Iterates every live present `(NodeSlot, &Node)` in pre-order when `topo` is synced,
    /// falling back to CTZ slot order when unsynced.
    #[inline]
    #[doc(hidden)]
    pub fn walk_present_nodes(&self) -> WalkPresentNodes<'_> {
        if self.topo_is_synced() {
            WalkPresentNodes(WalkPresentNodesInner::Synced {
                slots: &self.slots,
                present: self.walk_present(),
            })
        } else {
            WalkPresentNodes(WalkPresentNodesInner::Unsynced(self.iter_present_slot_nodes()))
        }
    }

    /// Finds the first live `NodeSlot` (present or exiting, pre-order when synced) matching `pred`.
    #[inline]
    #[doc(hidden)]
    pub fn find_slot(&self, mut pred: impl FnMut(&Node) -> bool) -> Option<NodeSlot> {
        self.walk_nodes().find_map(|(s, n)| pred(n).then_some(s))
    }

    /// Finds the first present `NodeSlot` (pre-order when synced) matching `pred`.
    #[inline]
    #[doc(hidden)]
    pub fn find_present_slot(&self, mut pred: impl FnMut(&Node) -> bool) -> Option<NodeSlot> {
        self.walk_present_nodes().find_map(|(s, n)| pred(n).then_some(s))
    }

    /// Remaps persisted slot-indexed arrays and slot handles using a dense lookup table
    /// (`remap[old_slot] = new_slot`, `u32::MAX` = removed/dead) and resizes them to
    /// `new_slot_len`. `PARKED` slots in `LayoutStore` occupy `0..new_slot_len` as tombstones
    /// (`alive == 0`) because only slots with `old_is_alive(old)` are moved.
    #[doc(hidden)]
    pub fn apply_slot_remap_table(&mut self, remap: &[u32], new_slot_len: usize) {
        let old_len = self.slots.len();
        if remap.is_empty() && new_slot_len == old_len {
            return;
        }
        let is_identity = remap.len() == old_len
            && new_slot_len == old_len
            && (self.root_origins.is_empty() || self.root_origins.len() == old_len)
            && (self.topo.is_empty() || self.topo.len() == old_len)
            && remap
                .iter()
                .enumerate()
                .all(|(i, &r)| u32::try_from(i).is_ok_and(|u| r == u));
        if is_identity {
            return;
        }
        let was_topo_synced =
            self.topo_gen == self.nodes_gen && self.topo.len() == old_len;
        let old_alive = std::mem::take(&mut self.alive);
        let old_parked = std::mem::take(&mut self.parked_bits);
        let old_backup = std::mem::take(&mut self.parked_exiting_backup);
        let had_parked = self.parked_count != 0;
        let old_is_alive = |old: usize| old < old_len && alive_get(&old_alive, old);
        let old_is_parked = |old: usize| had_parked && old < old_len && alive_get(&old_parked, old);
        let remap_opt = |old: usize| -> Option<NodeSlot> {
            let new_raw = *remap.get(old)?;
            (new_raw != u32::MAX && (new_raw as usize) < new_slot_len).then_some(new_raw as usize)
        };

        if remap.is_empty() && new_slot_len == 0 {
            self.node_index.rebuild(0);
        } else {
            self.node_index.remap_slots_table(remap);
        }

        let mut next_slots = Vec::new();
        reserve_quarter_octave(&mut next_slots, new_slot_len);
        next_slots.resize_with(new_slot_len, Node::tombstone);
        let mut next_alive = vec![0u64; new_slot_len.div_ceil(64)];
        let mut next_parked = if had_parked {
            vec![0u64; new_slot_len.div_ceil(64)]
        } else {
            Vec::new()
        };
        let (mut new_live, mut new_present, mut new_parked, mut new_implicit) = (0usize, 0usize, 0usize, 0usize);
        for (old, mut node) in self.slots.drain(..).enumerate() {
            let was_alive = old_is_alive(old);
            let was_parked = old_is_parked(old);
            if !was_alive && !was_parked {
                continue;
            }
            let Some(new_s) = remap_opt(old) else { continue };
            if let Some(p) = node.parent() {
                node.set_parent(remap_opt(p));
            }
            node.taffy = SlotId(new_s as u32);
            if was_alive {
                debug_assert!(!alive_get(&next_alive, new_s), "duplicate destination slot {new_s}");
                alive_set(&mut next_alive, new_s, true);
                new_live += 1;
                if !node.geom_flags.is_exiting() {
                    new_present += 1;
                    if node.flags.has(super::NodeFlags::IMPLICIT_STATIC) {
                        new_implicit += 1;
                    }
                }
            }
            if was_parked {
                debug_assert!(!alive_get(&next_parked, new_s), "duplicate parked destination slot {new_s}");
                alive_set(&mut next_parked, new_s, true);
                new_parked += 1;
            }
            next_slots[new_s] = node;
        }
        if new_parked == 0 && !next_parked.is_empty() {
            next_parked = Vec::new();
        }
        self.slots = next_slots;
        self.alive = next_alive;
        self.parked_bits = next_parked;
        self.parked_count = new_parked;

        if !self.root_origins.is_empty() {
            let mut next_origins = vec![[0.0, 0.0]; new_slot_len];
            for (old, &origin) in self.root_origins.iter().enumerate() {
                if old_is_alive(old)
                    && let Some(new_s) = remap_opt(old)
                {
                    next_origins[new_s] = origin;
                }
            }
            self.root_origins = next_origins;
        }

        let remap_link = |raw: u32| -> u32 {
            if raw == TOPO_NONE {
                TOPO_NONE
            } else {
                remap_opt(raw as usize).map_or(TOPO_NONE, |s| s as u32)
            }
        };
        if !self.topo.is_empty() || new_slot_len > 0 {
            let mut next_topo = vec![SlotTopo::EMPTY; new_slot_len];
            for (old, &link) in self.topo.iter().enumerate() {
                if (old_is_alive(old) || old_is_parked(old))
                    && let Some(new_s) = remap_opt(old)
                {
                    next_topo[new_s] = SlotTopo {
                        first_child: remap_link(link.first_child),
                        last_child: remap_link(link.last_child),
                        prev_sibling: remap_link(link.prev_sibling),
                        next_sibling: remap_link(link.next_sibling),
                    };
                }
            }
            self.topo = next_topo;
        }
        if !old_backup.is_empty() {
            let mut next_backup =
                super::HashMap::with_capacity_and_hasher(old_backup.len(), Default::default());
            for (old, (mut pnode, ptopo)) in old_backup {
                if let Some(new_s) = remap_opt(old)
                    && alive_get(&self.alive, new_s)
                    && alive_get(&self.parked_bits, new_s)
                {
                    if let Some(p) = pnode.parent() {
                        pnode.set_parent(remap_opt(p));
                    }
                    pnode.taffy = SlotId(new_s as u32);
                    next_backup.insert(
                        new_s,
                        (
                            pnode,
                            SlotTopo {
                                first_child: remap_link(ptopo.first_child),
                                last_child: remap_link(ptopo.last_child),
                                prev_sibling: remap_link(ptopo.prev_sibling),
                                next_sibling: remap_link(ptopo.next_sibling),
                            },
                        ),
                    );
                }
            }
            self.parked_exiting_backup = next_backup;
        }

        self.root_slot = self.root_slot.and_then(remap_opt);
        self.app_root = remap_opt(self.app_root).unwrap_or_else(|| self.root_slot.unwrap_or(0));
        self.exiting_slots.retain_mut(|slot| {
            if let Some(new_s) = remap_opt(*slot)
                && alive_get(&self.alive, new_s)
                && self.slots[new_s].geom_flags.is_exiting()
            {
                *slot = new_s;
                true
            } else {
                false
            }
        });
        if !self.versioned_shape_nodes.is_empty() {
            self.versioned_shape_nodes.retain_mut(|slot| {
                if let Some(new_s) = remap_opt(*slot)
                    && alive_get(&self.alive, new_s)
                {
                    *slot = new_s;
                    true
                } else {
                    false
                }
            });
            if self.versioned_shape_nodes.len() > 1 {
                self.versioned_shape_nodes.sort_unstable();
                self.versioned_shape_nodes.dedup();
            }
        }

        self.live_count = new_live;
        self.present_count = new_present;
        self.implicit_static_count = new_implicit;
        if !self.implicit_unpresented_slots.is_empty() {
            self.implicit_unpresented_slots.retain_mut(|slot| {
                if let Some(new_s) = remap_opt(*slot as usize)
                    && alive_get(&self.alive, new_s)
                    && self.slots[new_s].flags.has(super::NodeFlags::IMPLICIT_STATIC)
                {
                    *slot = new_s as u32;
                    true
                } else {
                    false
                }
            });
        }
        if self.built_slot_cap > 0 {
            self.built_compacted = true;
            self.built_prev_ids.clear();
        }
        self.nodes_replaced();
        if was_topo_synced && self.topo.len() == self.slots.len() {
            self.topo_gen = self.nodes_gen;
        }
        if self.node_index.len() == self.live_count {
            self.node_index.mark_synced_unscanned(self.live_count);
        }
    }

    /// Raw address of the backing node storage, used as an identity stamp for per-tree caches.
    #[inline(always)]
    #[doc(hidden)]
    pub fn storage_ptr(&self) -> usize {
        self.slots.as_ptr().addr()
    }

    /// Visits every live node (present and exiting) mutably via CTZ scan over `alive`.
    #[inline]
    #[doc(hidden)]
    pub fn for_each_node_mut(&mut self, mut f: impl FnMut(&mut Node)) {
        let len = self.slots.len();
        for (wi, &raw) in self.alive.iter().enumerate() {
            let base = wi << 6;
            if base >= len {
                break;
            }
            let mut w = raw;
            while w != 0 {
                let s = base | (w.trailing_zeros() as usize);
                w &= w - 1;
                if s >= len {
                    break;
                }
                f(&mut self.slots[s]);
            }
        }
    }

    /// Visits every live node mutably alongside `aspect_snap` via CTZ scan over `alive`.
    #[inline]
    #[doc(hidden)]
    pub fn for_each_node_with_aspect_snap(&mut self, mut f: impl FnMut(&mut Node, &mut Vec<NodeId>)) {
        let (slots, alive, aspect_snap) = (&mut self.slots, &self.alive, &mut self.aspect_snap);
        let len = slots.len();
        for (wi, &raw) in alive.iter().enumerate() {
            let base = wi << 6;
            if base >= len {
                break;
            }
            let mut w = raw;
            while w != 0 {
                let s = base | (w.trailing_zeros() as usize);
                w &= w - 1;
                if s >= len {
                    break;
                }
                f(&mut slots[s], aspect_snap);
            }
        }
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
    fn bare_node(id: u64, parent: Option<usize>) -> Node {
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
            parent_idx: ParentIdx::from_option(parent),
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
    fn apply_slot_remap_table_empty_and_identity_are_noop() {
        let mut tree = TreeState::new();
        assert!(tree.topo_is_synced());
        let gen0 = tree.nodes_gen();
        tree.apply_slot_remap_table(&[], 0);
        assert_eq!(tree.nodes_gen(), gen0);
        assert!(tree.topo_is_synced());

        tree.push_node_for_test(bare_node(1, None));
        tree.node_index.rebuild(1);
        tree.node_index.insert(NodeId(1), 0);
        tree.node_index.mark_synced(1);
        tree.sync_topo();
        let gen1 = tree.nodes_gen();
        assert!(tree.topo_is_synced());

        tree.apply_slot_remap_table(&[], 1);
        assert_eq!(tree.nodes_gen(), gen1);
        assert!(tree.topo_is_synced());
        assert!(tree.node_index.is_synced_len(1));
        assert_eq!(tree.slot_of_id(NodeId(1)), Some(0));

        tree.apply_slot_remap_table(&[0], 1);
        assert_eq!(tree.nodes_gen(), gen1);
        assert!(tree.topo_is_synced());
        assert!(tree.node_index.is_synced_len(1));
        assert_eq!(tree.slot_of_id(NodeId(1)), Some(0));
    }

    #[test]
    fn apply_slot_remap_table_moves_arrays_preserves_parked_holes_and_keeps_topo_synced() {
        let mut tree = TreeState::new();
        tree.push_node_for_test(bare_node(10, None));
        tree.push_node_for_test(bare_node(20, Some(0)));
        tree.push_node_for_test(bare_node(30, Some(0)));
        tree.root_origins = vec![[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]];
        tree.set_slot_exiting_for_test(2, true);
        tree.attach_playground();
        tree.set_app_root(2);
        tree.versioned_shape_nodes = vec![1, 2];
        tree.node_index.rebuild(3);
        tree.node_index.insert(NodeId(10), 0);
        tree.node_index.insert(NodeId(20), 1);
        tree.node_index.insert(NodeId(30), 2);
        tree.node_index.mark_synced(3);
        tree.sync_topo();
        let gen_before = tree.nodes_gen();

        // Compact slot 2 into slot 2 leaving slot 1 as a PARKED hole (new_slot_len = 3).
        tree.apply_slot_remap_table(&[0, u32::MAX, 2], 3);
        assert_eq!(tree.nodes_gen(), gen_before.wrapping_add(1));
        assert!(tree.topo_is_synced());
        assert_eq!(tree.slot_cap(), 3);
        assert_eq!(tree.live_len(), 2);
        assert_eq!(tree.present_count(), 1);
        assert_eq!(tree.exiting_count(), 1);
        assert!(!tree.is_alive(1));
        assert_eq!(tree.node(0).id, NodeId(10));
        assert_eq!(tree.node(2).id, NodeId(30));
        assert_eq!(tree.root_slot(), Some(0));

        // Simultaneous swap preserves non-rebuilt `topo` links and remaps `root_slot`.
        tree.topo[0].first_child = 2;
        tree.topo[0].last_child = 2;
        tree.apply_slot_remap_table(&[1, u32::MAX, 0], 2);
        assert!(tree.topo_is_synced());
        assert_eq!(tree.slot_cap(), 2);
        assert_eq!(tree.root_slot(), Some(1));
        assert_eq!(tree.node(0).id, NodeId(30));
        assert_eq!(tree.node(0).parent(), Some(1));
        assert_eq!(tree.node(1).id, NodeId(10));
        assert_eq!(tree.node(1).parent(), None);
        assert_eq!(tree.root_origins, vec![[5.0, 6.0], [1.0, 2.0]]);
        assert_eq!(tree.app_root(), 0);
        assert_eq!(tree.exiting_slots().collect::<Vec<_>>(), vec![0]);

        // Evicting all remaining slots clears arrays and keeps `topo` synced.
        tree.apply_slot_remap_table(&[u32::MAX, u32::MAX], 0);
        assert!(tree.topo_is_synced());
        assert_eq!(tree.slot_cap(), 0);
        assert_eq!(tree.root_slot(), None);
        assert_eq!(tree.live_len(), 0);
        assert_eq!(tree.present_count(), 0);
        assert!(!tree.has_exiting());
    }

    #[test]
    fn apply_slot_remap_table_sorts_and_dedups_versioned_shape_nodes() {
        let mut tree = TreeState::new();
        for (i, id) in [(0, 1), (1, 2), (2, 3), (3, 4)] {
            tree.push_node_for_test(bare_node(id, (i > 0).then_some(0)));
        }
        tree.node_index.rebuild(4);
        for (i, id) in [(0, 1), (1, 2), (2, 3), (3, 4)] {
            tree.node_index.insert(NodeId(id), i);
        }
        tree.node_index.mark_synced(4);
        tree.sync_topo();

        // Reverse surviving slots (0 -> 2, 2 -> 1, 3 -> 0), drop slot 1, and collapse a duplicate.
        tree.versioned_shape_nodes = vec![0, 1, 2, 2, 3];
        tree.apply_slot_remap_table(&[2, u32::MAX, 1, 0], 3);
        assert_eq!(tree.versioned_shape_nodes, vec![0, 1, 2]);
    }

    #[test]
    fn remap_layer_paint_order_remaps_drops_dead_and_clears_identity() {
        let mut tree = TreeState::new();
        tree.push_node_for_test(bare_node(1, None));
        tree.push_node_for_test(bare_node(2, Some(0)));
        tree.push_node_for_test(bare_node(3, Some(0)));
        tree.push_node_for_test(bare_node(4, Some(0)));
        tree.set_slot_exiting_for_test(3, true);
        tree.node_index.rebuild(4);
        for (i, id) in [(0, 1), (1, 2), (2, 3), (3, 4)] {
            tree.node_index.insert(NodeId(id), i);
        }
        tree.node_index.mark_synced(4);
        tree.sync_topo();

        let mut paint = crate::runtime::paint::state::PaintState::new();
        let gen0 = paint.layer_order_gen();
        // Empty stays a no-op without bumping layer_order_gen.
        paint.remap_layer_paint_order(&[0, 1, 2, 3], 4, &tree);
        assert_eq!(paint.layer_order_gen(), gen0);

        // Non-identity order: exiting slot 3 drawn before present slot 2; slot 1 dies during compact.
        paint.layer_paint_order = vec![0, 3, 1, 2, 99];
        paint.lifted_anchors = vec![1, 2, 3];
        let remap = [2u32, u32::MAX, 1, 0];
        tree.apply_slot_remap_table(&remap, 3);
        paint.remap_layer_paint_order(&remap, 3, &tree);
        assert_ne!(paint.layer_order_gen(), gen0);
        assert_eq!(paint.layer_paint_order(), &[2, 0, 1]);
        assert_eq!(paint.lifted_anchors, vec![0, 1]);

        // Matching `tree.walk_nodes()` clears both vectors.
        let gen1 = paint.layer_order_gen();
        let walk: Vec<u32> = tree.walk_nodes().map(|(i, _)| i as u32).collect();
        paint.layer_paint_order = walk;
        paint.lifted_anchors = vec![1];
        paint.remap_layer_paint_order(&[0, 1, 2], 3, &tree);
        assert_ne!(paint.layer_order_gen(), gen1);
        assert!(paint.layer_paint_order().is_empty());
        assert!(paint.lifted_anchors.is_empty());
    }

    #[test]
    fn sparse_slot_contract_helpers_and_test_mutators() {
        let mut tree = TreeState::new();
        assert_eq!(tree.slot_cap(), 0);
        assert!(!tree.is_alive(0));
        assert!(!tree.has_exiting());
        assert_eq!(tree.iter_nodes().count(), 0);
        assert_eq!(tree.iter_present_nodes().count(), 0);
        assert_eq!(tree.iter_slot_nodes().count(), 0);

        let s0 = tree.push_node_for_test(bare_node(1, None));
        let s1 = tree.push_node_for_test(bare_node(2, Some(0)));
        let s2 = tree.push_node_for_test(bare_node(3, Some(0)));
        assert_eq!((s0, s1, s2), (0, 1, 2));
        tree.set_slot_exiting_for_test(2, true);
        assert_eq!(tree.slot_cap(), 3);
        assert!(tree.is_alive(2));
        assert!(!tree.is_alive(3));
        assert!(tree.has_exiting());

        assert_eq!(tree.iter_nodes().map(|n| n.id).collect::<Vec<_>>(), vec![NodeId(1), NodeId(2), NodeId(3)]);
        assert_eq!(tree.iter_present_nodes().map(|n| n.id).collect::<Vec<_>>(), vec![NodeId(1), NodeId(2)]);
        assert_eq!(tree.exiting_slots().collect::<Vec<_>>(), vec![2]);
        assert_eq!(tree.walk_nodes_rev().map(|(s, n)| (s, n.id)).collect::<Vec<_>>(), vec![(2, NodeId(3)), (1, NodeId(2)), (0, NodeId(1))]);

        tree.root_origins = vec![[1.0, 0.0], [2.0, 0.0], [3.0, 0.0]];
        tree.swap_slots_for_test(1, 2);
        assert_eq!(tree.node(1).id, NodeId(3));
        assert_eq!(tree.node(2).id, NodeId(2));
        assert_eq!(tree.exiting_slots().collect::<Vec<_>>(), vec![1]);

        tree.truncate_slots_for_test(1);
        assert_eq!(tree.slot_cap(), 1);
        assert_eq!(tree.present_count(), 1);
        assert_eq!(tree.exiting_count(), 0);

        tree.clear_slots_for_test();
        assert_eq!(tree.slot_cap(), 0);
        assert_eq!(tree.present_count(), 0);
        assert!(tree.root_origins.is_empty());
    }

    #[test]
    fn built_prev_ids_tracks_spill_swap_back_and_rollback_undo() {
        let mut tree = TreeState::new();
        let mut undo = crate::runtime::types::CommitUndo::default();
        let mut delta = crate::runtime::types::CommitDelta::default();
        for s in 0..8usize {
            tree.insert_slot(s, bare_node(100 + s as u64, None), None, &mut undo, &mut delta);
        }
        undo.clear();
        delta.clear();
        tree.note_built();
        assert!(tree.built_matches());
        assert_eq!(tree.built_slot_cap(), 8);
        assert_eq!(tree.built_prev_len(), 0);

        // Diverge 2 slots (stays inline, 0 overflow heap bytes).
        tree.update_slot(1, bare_node(201, None), &mut undo, &mut delta);
        tree.remove_slot(2, &mut undo, &mut delta);
        undo.clear();
        delta.clear();
        assert!(!tree.built_matches());
        assert_eq!(tree.built_prev_len(), 2);
        assert_eq!(tree.built_prev_ids.retained_bytes(), 0);
        assert_eq!(tree.built_id_at(1), Some(NodeId(101)));
        assert_eq!(tree.built_id_at(2), Some(NodeId(102)));
        assert_eq!(tree.built_slot_of_id(99, NodeId(101)), Some(1));
        assert_eq!(tree.built_slot_of_id(99, NodeId(102)), Some(2));
        assert_eq!(tree.built_slot_of_id(99, NodeId(105)), Some(5));

        // Tentative commit: restore slot 1 back to 101, then mutate again, and spill past 4 inline entries.
        undo.save_scalars(tree.slot_cap(), tree.root_slot(), tree.app_root(), tree.present_count(), tree.live_len());
        tree.update_slot(1, bare_node(101, None), &mut undo, &mut delta);
        tree.update_slot(1, bare_node(301, None), &mut undo, &mut delta);
        tree.update_slot(3, bare_node(203, None), &mut undo, &mut delta);
        tree.update_slot(4, bare_node(204, None), &mut undo, &mut delta);
        tree.update_slot(5, bare_node(205, None), &mut undo, &mut delta);
        tree.update_slot(6, bare_node(206, None), &mut undo, &mut delta);
        tree.insert_slot(8, bare_node(108, None), None, &mut undo, &mut delta);
        assert_eq!(tree.built_prev_len(), 6);
        assert!(tree.built_prev_ids.retained_bytes() > 0);
        assert_eq!(tree.built_id_at(8), None);
        assert_eq!(tree.built_slot_of_id(99, NodeId(106)), Some(6));

        // Rollback restores exact pre-tentative delta (only slots 1 and 2 diverged).
        tree.rollback_undo(&mut undo);
        delta.clear();
        assert_eq!(tree.slot_cap(), 8);
        assert_eq!(tree.built_prev_len(), 2);
        assert_eq!(tree.built_id_at(1), Some(NodeId(101)));
        assert_eq!(tree.built_id_at(2), Some(NodeId(102)));
        assert_eq!(tree.built_id_at(6), Some(NodeId(106)));
        assert_eq!(tree.node(1).id, NodeId(201));
        assert!(!tree.is_alive(2));

        // Reinsert slot 2 as exiting with original id and restore slot 1 -> back to exact match.
        tree.reinsert_exiting_slot(2, bare_node(102, None), None, [0.0, 0.0], &mut delta);
        tree.update_slot(1, bare_node(101, None), &mut undo, &mut delta);
        undo.clear();
        delta.clear();
        assert!(tree.built_matches());
        assert_eq!(tree.built_prev_len(), 0);

        // Free exiting slot 2 (simulating prune_exited) records prior id 102 inline.
        let freed = tree.free_slot(2);
        assert_eq!(freed.id, NodeId(102));
        tree.node_index.remove(&NodeId(102));
        tree.exiting_slots_mut().clear();
        assert!(!tree.built_matches());
        assert_eq!(tree.built_id_at(2), Some(NodeId(102)));
        assert_eq!(tree.built_slot_of_id(99, NodeId(102)), Some(2));
        assert!(!tree.has_exiting());

        // `note_built()` resets cap and clears delta; `release_built_state()` frees overflow storage.
        tree.note_built();
        assert!(tree.built_matches());
        assert_eq!(tree.built_id_at(2), Some(NodeId(0)));
        tree.release_built_state();
        assert_eq!(tree.built_slot_cap(), 0);
        assert_eq!(tree.built_prev_ids.retained_bytes(), 0);
    }

    fn named_node(tree: &mut TreeState, id: u64, name: &str) -> Node {
        let mut n = bare_node(id, None);
        let path = NodePath::from(name);
        n.path = path.clone();
        tree.path_ids.insert(path, n.id);
        n
    }

    #[test]
    fn parked_transitions_track_built_matches_and_built_id_at() {
        let mut tree = TreeState::new();
        let mut undo = crate::runtime::types::CommitUndo::default();
        let mut delta = crate::runtime::types::CommitDelta::default();
        let n0 = named_node(&mut tree, 100, "r");
        let n1 = named_node(&mut tree, 101, "r/a");
        let n2 = named_node(&mut tree, 102, "r/a/b");
        tree.insert_slot(0, n0, None, &mut undo, &mut delta);
        tree.insert_slot(1, n1, None, &mut undo, &mut delta);
        tree.insert_slot(2, n2, None, &mut undo, &mut delta);
        tree.attach_child_tail(0, 1, &mut undo, &mut delta);
        tree.attach_child_tail(1, 2, &mut undo, &mut delta);
        tree.set_root_slot(Some(0));
        tree.mark_topo_synced();
        undo.clear();
        delta.clear();

        tree.note_built();
        assert!(tree.built_matches());
        assert_eq!(tree.built_id_at(1), Some(NodeId(101)));

        // Parking slot 1..=2 diverges from the built snapshot and remembers prior live ids.
        tree.save_commit_scalars(&mut undo);
        tree.stage_park_subtree(&[1], &[1, 2], &mut undo, &mut delta);
        tree.parked_node_mut(1).set_parent(None);
        assert!(!tree.built_matches());
        assert_eq!(tree.built_id_at(1), Some(NodeId(101)));
        assert_eq!(tree.built_id_at(2), Some(NodeId(102)));
        assert_eq!(tree.built_slot_of_id(99, NodeId(101)), Some(1));
        assert!(!tree.is_alive(1) && tree.is_parked(1));
        assert_eq!(tree.parked_count(), 2);

        // After note_built() while parked, parked slots report NodeId(0) instead of retained n.id.
        undo.clear();
        delta.clear();
        tree.note_built();
        assert!(tree.built_matches());
        assert_eq!(tree.built_id_at(1), Some(NodeId(0)));
        assert_eq!(tree.built_id_at(2), Some(NodeId(0)));

        // Unparking diverges again until note_built(); freeing a parked slot stays a match.
        tree.save_commit_scalars(&mut undo);
        tree.unpark_slots(&[SlotId(1)], &[SlotId(1), SlotId(2)], true, Some(0), false, &mut undo, &mut delta);
        assert!(!tree.built_matches());
        assert_eq!(tree.built_id_at(1), Some(NodeId(0)));
        tree.rollback_undo(&mut undo);
        delta.clear();
        assert!(tree.built_matches());
        assert_eq!(tree.built_id_at(1), Some(NodeId(0)));

        tree.free_parked_slot(1);
        tree.free_parked_slot(2);
        assert_eq!(tree.parked_count(), 0);
        assert!(tree.built_matches());
        assert_eq!(tree.built_id_at(1), Some(NodeId(0)));
    }

    #[test]
    fn rollback_undo_restores_parked_staged_unparked_exiting_and_overwritten() {
        let mut tree = TreeState::new();
        let mut undo = crate::runtime::types::CommitUndo::default();
        let mut delta = crate::runtime::types::CommitDelta::default();
        for s in 0..7usize {
            let mut n = named_node(&mut tree, 100 + s as u64, &format!("r/n{s}"));
            n.epoch = 10 + s as u32;
            tree.insert_slot(s, n, None, &mut undo, &mut delta);
        }
        tree.attach_child_tail(0, 1, &mut undo, &mut delta);
        tree.attach_child_tail(1, 2, &mut undo, &mut delta);
        tree.attach_child_tail(0, 3, &mut undo, &mut delta);
        tree.attach_child_tail(0, 4, &mut undo, &mut delta);
        tree.attach_child_tail(4, 5, &mut undo, &mut delta);
        tree.attach_child_tail(0, 6, &mut undo, &mut delta);
        tree.set_root_slot(Some(0));
        tree.mark_topo_synced();
        undo.clear();
        delta.clear();

        // Commit 1: park [1, 2], park+exit [3], and park [4, 5]; keep [0, 6] live.
        tree.save_commit_scalars(&mut undo);
        tree.stage_park_subtree(&[1, 3, 4], &[1, 2, 3, 4, 5], &mut undo, &mut delta);
        for r in [1, 3, 4] {
            tree.parked_node_mut(r).set_parent(None);
        }
        let exit3 = tree.parked_node(3).clone();
        tree.reinsert_exiting_slot(3, exit3, Some(0), [0.0, 0.0], &mut delta);
        tree.mark_topo_synced();
        #[cfg(debug_assertions)]
        tree.debug_verify_parked_topo();
        undo.clear();
        delta.clear();
        tree.note_built();
        assert_eq!((tree.live_len(), tree.present_count(), tree.parked_count()), (3, 2, 5));

        // Tentative commit: unpark [1, 2], unpark PARKED_EXITING [3], overwrite parked [4],
        // and stage-park live [6].
        tree.save_commit_scalars(&mut undo);
        tree.unpark_slots(&[SlotId(1)], &[SlotId(1), SlotId(2)], true, Some(0), true, &mut undo, &mut delta);
        tree.unpark_slots(&[SlotId(3)], &[SlotId(3)], true, Some(0), false, &mut undo, &mut delta);
        let repl4 = named_node(&mut tree, 204, "r/new4");
        tree.insert_slot(4, repl4, Some(0), &mut undo, &mut delta);
        tree.replace_children(0, &[1, 3, 4, 6], &mut undo, &mut delta);
        tree.stage_park_subtree(&[6], &[6], &mut undo, &mut delta);
        assert_eq!(undo.overwritten_parked.len(), 1);
        assert_eq!(undo.unparked.len(), 2);
        assert_eq!(undo.unparked_exiting.len(), 1);
        assert_eq!(undo.parked_staged.len(), 1);
        assert!(tree.is_alive(4) && !tree.is_parked(4));
        assert!(!tree.is_alive(6) && tree.is_parked(6));

        // Rollback must restore exact pre-commit state across all four slot transitions.
        tree.rollback_undo(&mut undo);
        delta.clear();
        assert_eq!((tree.live_len(), tree.present_count(), tree.parked_count()), (3, 2, 5));
        assert!(tree.built_matches());
        assert!(!tree.is_alive(1) && tree.is_parked(1));
        assert_eq!(tree.parked_node(1).parent(), None);
        assert_eq!(tree.parked_node(1).epoch, 11);
        assert!(!tree.parked_node(1).virtual_mount());
        assert!(!tree.is_alive(2) && tree.is_parked(2));
        assert_eq!(tree.parked_node(2).parent(), Some(1));
        assert!(tree.is_alive(3) && tree.is_exiting(3) && tree.is_parked(3));
        assert_eq!(tree.parked_node(3).parent(), None);
        assert!(!tree.is_alive(4) && tree.is_parked(4));
        assert_eq!(tree.parked_node(4).id, NodeId(104));
        let mut buf = Vec::new();
        assert!(tree.collect_parked_slots(&[SlotId(4)], 2, &mut buf));
        assert_eq!(buf, vec![SlotId(4), SlotId(5)]);
        assert!(tree.is_present(6) && !tree.is_parked(6));
        #[cfg(debug_assertions)]
        tree.debug_verify_parked_topo();

        // Finishing exit on [3] restores its parked copy in place; free_parked_slot on live [6] is a no-op.
        let freed3 = tree.free_slot(3);
        tree.node_index.remove(&freed3.id);
        tree.exiting_slots_mut().clear();
        assert!(!tree.is_alive(3) && tree.is_parked(3));
        tree.free_parked_slot(6);
        assert!(tree.is_present(6));
        #[cfg(debug_assertions)]
        tree.debug_verify_parked_topo();
    }
}
