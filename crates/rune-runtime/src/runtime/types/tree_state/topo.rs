//! Zero-allocation intrusive topology synchronization and traversal helpers on [`TreeState`].

use std::ops::Range;

#[cfg(debug_assertions)]
use super::super::topo::debug_verify_topo;
use super::super::topo::{decode, is_ancestor_or_eq, next_skip_unbounded};
use super::{
    ChildrenIter, ChildrenRevIter, Node, NodeId, NodeSlot, PreorderCursor, PreorderIter, SlotTopo,
    TreeState, rebuild_topo, reserve_quarter_octave,
};

impl TreeState {
    /// `nodes` may be replaced or their ids renumbered.
    #[inline]
    #[doc(hidden)]
    pub fn nodes_changed(&mut self) {
        self.nodes_gen = self.nodes_gen.wrapping_add(1);
        *self.built_matches_cache.get_mut() = None;
    }

    /// Bumped by [`Self::nodes_changed`]: unchanged, `nodes` are the nodes they were.
    #[inline]
    #[doc(hidden)]
    pub fn nodes_gen(&self) -> u64 {
        self.nodes_gen
    }

    /// Whether `nodes` are the nodes the last build indexed its scratch by.
    #[inline]
    #[doc(hidden)]
    pub fn built_matches(&self) -> bool {
        let same = || {
            self.nodes.len() == self.built_ids.len()
                && self
                    .nodes
                    .iter()
                    .zip(&self.built_ids)
                    .all(|(n, &id)| n.id == id)
        };
        if self.nodes_gen == self.built_nodes_gen {
            debug_assert!(
                same(),
                "nodes changed since the build without `nodes_changed`"
            );
            return true;
        }
        if let Some(matched) = self.built_matches_cache.get() {
            return matched;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        self.built_matches_scans
            .set(self.built_matches_scans.get().wrapping_add(1));
        let matched = same();
        self.built_matches_cache.set(Some(matched));
        matched
    }

    /// A build indexed its scratch by `nodes`.
    #[inline]
    #[doc(hidden)]
    pub fn note_built(&mut self) {
        *self.built_matches_cache.get_mut() = None;
        if self.nodes_gen == self.built_nodes_gen {
            return;
        }
        self.built_ids.clear();
        reserve_quarter_octave(&mut self.built_ids, self.nodes.len());
        self.built_ids.extend(self.nodes.iter().map(|n| n.id));
        self.built_nodes_gen = self.nodes_gen;
    }

    /// Number of full `nodes`-vs-`built_ids` comparisons performed by [`Self::built_matches`].
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn built_matches_scans(&self) -> u32 {
        self.built_matches_scans.get()
    }

    #[inline(always)]
    fn debug_assert_topo_synced(&self) {
        debug_assert_eq!(
            self.topo_gen, self.nodes_gen,
            "TreeState::topo is stale (call sync_topo first)",
        );
        debug_assert_eq!(
            self.topo.len(),
            self.nodes.len(),
            "TreeState::topo len mismatch",
        );
    }

    #[inline(never)]
    fn sync_topo_slow(&mut self, nodes_gen: u64) {
        rebuild_topo(&self.nodes, &mut self.topo);
        self.topo_gen = nodes_gen;
        #[cfg(debug_assertions)]
        debug_verify_topo(
            &self.nodes,
            self.present_len.min(self.nodes.len()),
            &self.topo,
        );
    }

    /// Returns `true` when [`Self::topo`] matches `nodes_gen` and `nodes.len()`.
    #[inline]
    #[doc(hidden)]
    pub fn topo_is_synced(&self) -> bool {
        self.topo_gen == self.nodes_gen && self.topo.len() == self.nodes.len()
    }

    /// Rebuilds [`Self::topo`] when `nodes_gen` changed or `topo.len() != nodes.len()`.
    #[inline]
    #[doc(hidden)]
    pub fn sync_topo(&mut self) {
        let nodes_gen = self.nodes_gen;
        if self.topo_gen != nodes_gen || self.topo.len() != self.nodes.len() {
            self.sync_topo_slow(nodes_gen);
        }
    }

    /// Updates `present_len` and synchronizes [`Self::topo`] at commit install, staying `O(1)`
    /// when `same_id_topo` proves every slot kept its parent and `topo` matched `prev_nodes_gen`.
    #[inline]
    #[doc(hidden)]
    pub fn sync_topo_after_commit(
        &mut self,
        present_len: usize,
        prev_nodes_gen: u64,
        same_id_topo: bool,
    ) {
        self.present_len = present_len.min(self.nodes.len());
        if same_id_topo && self.topo_gen == prev_nodes_gen && self.topo.len() == self.nodes.len() {
            self.topo_gen = self.nodes_gen;
            #[cfg(debug_assertions)]
            debug_verify_topo(&self.nodes, self.present_len, &self.topo);
            return;
        }
        self.sync_topo();
    }

    /// Updates `present_len` and rebuilds [`Self::topo`] if stale (used by `prune_exited`).
    #[inline]
    #[doc(hidden)]
    pub fn sync_topo_with_present(&mut self, present_len: usize) {
        self.present_len = present_len.min(self.nodes.len());
        self.sync_topo();
    }

    /// Saves the current topology buffer, generation, and `present_len` across a temporary
    /// `self.nodes` swap (e.g. `sync_requested_focus`).
    #[inline]
    #[doc(hidden)]
    pub fn take_topo_for_swap(&mut self) -> (Vec<SlotTopo>, u64, usize) {
        (std::mem::take(&mut self.topo), self.topo_gen, self.present_len)
    }

    /// Restores topology state saved by [`Self::take_topo_for_swap`] after swapping `self.nodes` back.
    #[inline]
    #[doc(hidden)]
    pub fn restore_topo_after_swap(&mut self, saved: (Vec<SlotTopo>, u64, usize)) {
        (self.topo, self.topo_gen, self.present_len) = saved;
    }

    /// Advances `topo_gen` across a `nodes_gen` bump that leaves `nodes`'s topology untouched.
    #[inline]
    #[doc(hidden)]
    pub fn on_identity_nodes_gen(&mut self, before_gen: u64, after_gen: u64) {
        if self.topo_gen == before_gen && self.topo.len() == self.nodes.len() {
            self.topo_gen = after_gen;
        }
    }

    /// Synchronized intrusive topology slice parallel to [`Self::nodes`].
    #[inline]
    #[doc(hidden)]
    pub fn topo(&self) -> &[SlotTopo] {
        self.debug_assert_topo_synced();
        &self.topo
    }

    /// Primary root slot (`0`), or `None` when the tree is empty.
    #[inline]
    #[doc(hidden)]
    pub fn root_slot(&self) -> Option<NodeSlot> {
        (!self.nodes.is_empty()).then_some(0)
    }

    /// Contiguous slot range holding exiting nodes (`present_len..nodes.len()`).
    #[inline]
    #[doc(hidden)]
    pub fn exiting_slots(&self) -> Range<NodeSlot> {
        self.present_len.min(self.nodes.len())..self.nodes.len()
    }

    #[inline]
    #[track_caller]
    #[doc(hidden)]
    pub fn node(&self, s: NodeSlot) -> &Node {
        &self.nodes[s]
    }

    #[inline]
    #[track_caller]
    #[doc(hidden)]
    pub fn node_mut(&mut self, s: NodeSlot) -> &mut Node {
        &mut self.nodes[s]
    }

    #[inline]
    #[doc(hidden)]
    pub fn get_node(&self, s: NodeSlot) -> Option<&Node> {
        self.nodes.get(s)
    }

    #[inline]
    #[doc(hidden)]
    pub fn is_present(&self, s: NodeSlot) -> bool {
        s < self.present_len.min(self.nodes.len())
    }

    #[inline]
    #[doc(hidden)]
    pub fn is_exiting(&self, s: NodeSlot) -> bool {
        s >= self.present_len && s < self.nodes.len()
    }

    #[inline]
    #[doc(hidden)]
    pub fn parent_of(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.nodes.get(s).and_then(Node::parent)
    }

    #[inline]
    #[doc(hidden)]
    pub fn first_child(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        self.topo.get(s).and_then(|t| decode(t.first_child))
    }

    #[inline]
    #[doc(hidden)]
    pub fn last_child(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        self.topo.get(s).and_then(|t| decode(t.last_child))
    }

    #[inline]
    #[doc(hidden)]
    pub fn next_sibling(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        self.topo.get(s).and_then(|t| decode(t.next_sibling))
    }

    #[inline]
    #[doc(hidden)]
    pub fn prev_sibling(&self, s: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        self.topo.get(s).and_then(|t| decode(t.prev_sibling))
    }

    #[inline]
    #[doc(hidden)]
    pub fn children(&self, s: NodeSlot) -> ChildrenIter<'_> {
        self.debug_assert_topo_synced();
        let next = self.topo.get(s).and_then(|t| decode(t.first_child));
        ChildrenIter {
            topo: &self.topo,
            next,
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn children_rev(&self, s: NodeSlot) -> ChildrenRevIter<'_> {
        self.debug_assert_topo_synced();
        let next = self.topo.get(s).and_then(|t| decode(t.last_child));
        ChildrenRevIter {
            topo: &self.topo,
            next,
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn walk_preorder(&self, root: NodeSlot) -> PreorderIter<'_> {
        self.debug_assert_topo_synced();
        let next = (root < self.nodes.len()).then_some(root);
        PreorderIter {
            nodes: &self.nodes,
            topo: &self.topo,
            root,
            next,
            limit: usize::MAX,
        }
    }

    #[inline]
    #[doc(hidden)]
    pub fn walk_preorder_skip(&self, root: NodeSlot) -> PreorderCursor<'_> {
        self.debug_assert_topo_synced();
        let next = (root < self.nodes.len()).then_some(root);
        PreorderCursor {
            nodes: &self.nodes,
            topo: &self.topo,
            root,
            next,
            last: None,
        }
    }

    /// Stackless pre-order walk of the primary root's (`0`) present subtree (`slot < present_len`).
    #[inline]
    #[doc(hidden)]
    pub fn walk_present(&self) -> PreorderIter<'_> {
        self.debug_assert_topo_synced();
        let limit = self.present_len.min(self.nodes.len());
        let next = (limit > 0).then_some(0);
        PreorderIter {
            nodes: &self.nodes,
            topo: &self.topo,
            root: 0,
            next,
            limit,
        }
    }

    /// Whether `candidate` equals `ancestor` or descends from it (false if either slot is OOB).
    #[inline]
    #[doc(hidden)]
    pub fn contains_descendant(&self, ancestor: NodeSlot, candidate: NodeSlot) -> bool {
        ancestor < self.nodes.len()
            && candidate < self.nodes.len()
            && is_ancestor_or_eq(&self.nodes, ancestor, candidate)
    }

    /// Next slot in the enclosing root's pre-order walk after skipping `root`'s entire subtree.
    #[inline]
    #[doc(hidden)]
    pub fn subtree_skip_next(&self, root: NodeSlot) -> Option<NodeSlot> {
        self.debug_assert_topo_synced();
        if root >= self.nodes.len() {
            return None;
        }
        next_skip_unbounded(&self.nodes, &self.topo, root)
    }

    /// Resolves a stable [`NodeId`] to its current [`NodeSlot`] (backed by `node_index` until
    /// `EG2-PR8c` delegates directly to `LayoutStore::slot_of_id`).
    #[inline]
    #[doc(hidden)]
    pub fn slot_of_id(&self, id: NodeId) -> Option<NodeSlot> {
        self.node_index.get(&id).copied()
    }

    /// Number of currently live nodes (present plus exiting).
    #[inline]
    #[doc(hidden)]
    pub fn live_len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether no live nodes (present or exiting) exist in the tree.
    #[inline]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Number of live present (non-exiting) nodes.
    #[inline]
    #[doc(hidden)]
    pub fn present_count(&self) -> usize {
        self.present_len.min(self.nodes.len())
    }

    /// Number of live exiting nodes.
    #[inline]
    #[doc(hidden)]
    pub fn exiting_count(&self) -> usize {
        self.nodes.len().saturating_sub(self.present_len)
    }

    /// Mutable reference to the node at `s`, or `None` if out of bounds.
    #[inline]
    #[doc(hidden)]
    pub fn get_node_mut(&mut self, s: NodeSlot) -> Option<&mut Node> {
        self.nodes.get_mut(s)
    }

    /// Iterates every live `(NodeSlot, &Node)` (present plus exiting).
    #[inline]
    #[doc(hidden)]
    pub fn walk_nodes(&self) -> impl Iterator<Item = (NodeSlot, &Node)> + '_ {
        self.nodes.iter().enumerate()
    }

    /// Iterates every live present `(NodeSlot, &Node)` in slot order.
    #[inline]
    #[doc(hidden)]
    pub fn walk_present_nodes(&self) -> impl Iterator<Item = (NodeSlot, &Node)> + '_ {
        self.nodes[..self.present_count()].iter().enumerate()
    }

    /// Finds the first live `NodeSlot` (present or exiting) whose node satisfies `pred`.
    #[inline]
    #[doc(hidden)]
    pub fn find_slot(&self, mut pred: impl FnMut(&Node) -> bool) -> Option<NodeSlot> {
        self.nodes.iter().position(|n| pred(n))
    }

    /// Finds the first present `NodeSlot` whose node satisfies `pred`.
    #[inline]
    #[doc(hidden)]
    pub fn find_present_slot(&self, mut pred: impl FnMut(&Node) -> bool) -> Option<NodeSlot> {
        self.nodes[..self.present_count()].iter().position(|n| pred(n))
    }
}
