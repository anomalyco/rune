//! Zero-allocation intrusive topology synchronization and traversal helpers on [`TreeState`].

#[cfg(debug_assertions)]
use super::super::topo::debug_verify_topo;
use super::super::topo::{decode, is_ancestor_or_eq, next_skip_unbounded};
use super::{
    ChildrenIter, ChildrenRevIter, ExitingSlots, Node, NodeId, NodeSlot, PreorderCursor, PreorderIter, SlotTopo,
    TOPO_NONE, TreeState, rebuild_topo, reserve_quarter_octave,
};
use rune_layout::SlotId;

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

    /// Opaque iterator over slots holding exiting nodes.
    #[inline]
    #[doc(hidden)]
    pub fn exiting_slots(&self) -> ExitingSlots<'_> {
        ExitingSlots::new(self.present_len.min(self.nodes.len())..self.nodes.len())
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

    /// Iterates every live `(NodeSlot, &Node)` (present plus exiting) in reverse slot order.
    #[inline]
    #[doc(hidden)]
    pub fn walk_nodes_rev(&self) -> impl Iterator<Item = (NodeSlot, &Node)> + '_ {
        self.nodes.iter().enumerate().rev()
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

    /// Remaps persisted slot-indexed arrays and slot handles using a dense lookup table
    /// (`remap[old_slot] = new_slot`, with `u32::MAX` marking dead/removed slots) and truncates
    /// them to `new_slot_len`.
    ///
    /// Moves `nodes` (updating each node's `parent_idx` and `taffy`), `root_origins`, and `topo`
    /// without allocating hash maps or calling `rebuild_topo`, remaps `node_index`, `app_root`,
    /// `versioned_shape_nodes`, and `present_len`, calls [`Self::nodes_replaced`] to invalidate
    /// cached per-tree tables, and keeps `topo_gen == nodes_gen` when `topo` was synced before the
    /// remap (preserving sparse sibling order).
    ///
    /// Empty tables with matching `new_slot_len` and exact identity tables return without bumping
    /// `nodes_gen`.
    #[inline]
    #[doc(hidden)]
    pub fn apply_slot_remap_table(&mut self, remap: &[u32], new_slot_len: usize) {
        let old_nodes_len = self.nodes.len();
        if remap.is_empty() && new_slot_len == old_nodes_len {
            return;
        }
        let is_identity = remap.len() == old_nodes_len
            && new_slot_len == old_nodes_len
            && (self.root_origins.is_empty() || self.root_origins.len() == old_nodes_len)
            && (self.topo.is_empty() || self.topo.len() == old_nodes_len)
            && remap
                .iter()
                .enumerate()
                .all(|(i, &r)| u32::try_from(i).is_ok_and(|u| r == u));
        if is_identity {
            return;
        }
        let was_topo_synced =
            self.topo_gen == self.nodes_gen && self.topo.len() == old_nodes_len;

        if remap.is_empty() && new_slot_len == 0 {
            self.node_index.rebuild(0);
        } else {
            self.node_index.remap_slots_table(remap);
        }

        if old_nodes_len > 0 {
            let mut staged: Vec<Option<Node>> = Vec::with_capacity(new_slot_len);
            staged.resize_with(new_slot_len, || None);
            for (old, mut node) in self.nodes.drain(..).enumerate() {
                if let Some(&new_raw) = remap.get(old)
                    && new_raw != u32::MAX
                {
                    let new_s = new_raw as usize;
                    if new_s < new_slot_len {
                        if let Some(p) = node.parent() {
                            let next_p = remap
                                .get(p)
                                .copied()
                                .filter(|&r| r != u32::MAX && (r as usize) < new_slot_len)
                                .map(|r| r as usize);
                            node.set_parent(next_p);
                        }
                        if let Some(&new_taffy) = remap.get(node.taffy.0 as usize)
                            && new_taffy != u32::MAX
                        {
                            node.taffy = SlotId(new_taffy);
                        }
                        debug_assert!(
                            staged[new_s].is_none(),
                            "duplicate destination slot {new_s} in remap table",
                        );
                        staged[new_s] = Some(node);
                    }
                }
            }
            debug_assert!(
                staged.iter().all(Option::is_some),
                "apply_slot_remap_table requires a dense bijection into 0..new_slot_len while nodes is Vec<Node>",
            );
            self.nodes.extend(staged.into_iter().flatten());
        }

        if !self.root_origins.is_empty() {
            let mut next_origins = vec![[0.0, 0.0]; new_slot_len];
            for (old, &origin) in self.root_origins.iter().enumerate() {
                if let Some(&new_raw) = remap.get(old)
                    && new_raw != u32::MAX
                {
                    let new_s = new_raw as usize;
                    if new_s < new_slot_len {
                        next_origins[new_s] = origin;
                    }
                }
            }
            self.root_origins = next_origins;
        }

        if !self.topo.is_empty() {
            let remap_link = |raw: u32| -> u32 {
                if raw == TOPO_NONE {
                    return TOPO_NONE;
                }
                match remap.get(raw as usize).copied() {
                    Some(new_raw) if new_raw != u32::MAX && (new_raw as usize) < new_slot_len => {
                        new_raw
                    }
                    _ => TOPO_NONE,
                }
            };
            let mut next_topo = vec![SlotTopo::EMPTY; new_slot_len];
            for (old, &link) in self.topo.iter().enumerate() {
                if let Some(&new_raw) = remap.get(old)
                    && new_raw != u32::MAX
                {
                    let new_s = new_raw as usize;
                    if new_s < new_slot_len {
                        next_topo[new_s] = SlotTopo {
                            first_child: remap_link(link.first_child),
                            last_child: remap_link(link.last_child),
                            prev_sibling: remap_link(link.prev_sibling),
                            next_sibling: remap_link(link.next_sibling),
                        };
                    }
                }
            }
            self.topo = next_topo;
        }

        if let Some(&new_root) = remap.get(self.app_root)
            && new_root != u32::MAX
            && (new_root as usize) < new_slot_len
        {
            self.app_root = new_root as usize;
        } else if self.app_root >= new_slot_len
            || remap.get(self.app_root).copied() == Some(u32::MAX)
        {
            self.app_root = 0;
        }

        if !self.versioned_shape_nodes.is_empty() {
            self.versioned_shape_nodes.retain_mut(|slot| {
                if let Some(&new_s) = remap.get(*slot)
                    && new_s != u32::MAX
                    && (new_s as usize) < new_slot_len
                {
                    *slot = new_s as usize;
                    true
                } else {
                    false
                }
            });
        }

        if !self.nodes.is_empty() {
            let old_present = self.present_len.min(old_nodes_len);
            let mut survived_present = 0usize;
            for old in 0..old_present {
                if let Some(&new_s) = remap.get(old)
                    && new_s != u32::MAX
                    && (new_s as usize) < self.nodes.len()
                {
                    survived_present += 1;
                }
            }
            self.present_len = survived_present;
        } else {
            self.present_len = 0;
        }

        self.nodes_replaced();
        if was_topo_synced && self.topo.len() == self.nodes.len() {
            self.topo_gen = self.nodes_gen;
        }
    }

    /// Raw address of the backing node storage, used as an identity stamp for per-tree caches.
    #[inline]
    #[doc(hidden)]
    pub fn storage_ptr(&self) -> usize {
        self.nodes.as_ptr().addr()
    }

    /// Visits every live node (present and exiting) mutably.
    #[inline]
    #[doc(hidden)]
    pub fn for_each_node_mut(&mut self, mut f: impl FnMut(&mut Node)) {
        for n in &mut self.nodes {
            f(n);
        }
    }

    /// Visits every live node mutably alongside `aspect_snap` for split-borrowed updates.
    #[inline]
    #[doc(hidden)]
    pub fn for_each_node_with_aspect_snap(&mut self, mut f: impl FnMut(&mut Node, &mut Vec<NodeId>)) {
        let aspect_snap = &mut self.aspect_snap;
        for n in &mut self.nodes {
            f(n, aspect_snap);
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

        tree.nodes.push(bare_node(1, None));
        tree.node_index.rebuild(1);
        tree.node_index.insert(NodeId(1), 0);
        tree.node_index.mark_synced(1);
        tree.nodes_changed();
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
    fn apply_slot_remap_table_moves_arrays_and_keeps_topo_synced() {
        let mut tree = TreeState::new();
        let mut n0 = bare_node(10, None);
        n0.taffy = SlotId(0);
        let mut n1 = bare_node(20, Some(0));
        n1.taffy = SlotId(1);
        let mut n2 = bare_node(30, Some(0));
        n2.taffy = SlotId(2);
        tree.nodes = vec![n0, n1, n2];
        tree.root_origins = vec![[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]];
        tree.present_len = 2;
        tree.attach_playground();
        tree.app_root = 2;
        tree.versioned_shape_nodes = vec![1, 2];
        tree.node_index.rebuild(3);
        tree.node_index.insert(NodeId(10), 0);
        tree.node_index.insert(NodeId(20), 1);
        tree.node_index.insert(NodeId(30), 2);
        tree.node_index.mark_synced(3);
        tree.nodes_changed();
        tree.sync_topo();
        let gen_before = tree.nodes_gen();
        assert!(tree.topo_is_synced());

        // Compact slot 2 into vacated slot 1 (evicting dead slot 1).
        tree.apply_slot_remap_table(&[0, u32::MAX, 1], 2);
        assert_eq!(tree.nodes_gen(), gen_before.wrapping_add(1));
        assert!(tree.topo_is_synced());
        assert_eq!(tree.slot_cap(), 2);
        assert_eq!(tree.live_len(), 2);
        assert_eq!(tree.present_count(), 1);
        assert_eq!(tree.exiting_count(), 1);
        assert!(tree.has_exiting());
        assert_eq!(tree.node(0).id, NodeId(10));
        assert_eq!(tree.node(0).parent(), None);
        assert_eq!(tree.node(0).taffy, SlotId(0));
        assert_eq!(tree.node(1).id, NodeId(30));
        assert_eq!(tree.node(1).parent(), Some(0));
        assert_eq!(tree.node(1).taffy, SlotId(1));
        assert_eq!(tree.root_origins, vec![[1.0, 2.0], [5.0, 6.0]]);
        assert_eq!(tree.slot_of_id(NodeId(10)), Some(0));
        assert_eq!(tree.slot_of_id(NodeId(20)), None);
        assert_eq!(tree.slot_of_id(NodeId(30)), Some(1));
        assert_eq!(tree.node_index.len(), 2);
        assert_eq!(tree.app_root(), 1);
        assert_eq!(tree.versioned_shape_nodes, vec![1]);
        assert_eq!(tree.topo.len(), 2);
        assert_eq!(tree.topo[0].first_child, TOPO_NONE);
        assert_eq!(tree.topo[0].last_child, 1);
        assert_eq!(tree.topo[1].prev_sibling, TOPO_NONE);

        // Simultaneous swap preserves non-rebuilt `topo` links and stays synced.
        tree.topo[0].first_child = 1;
        tree.topo[0].last_child = 1;
        tree.apply_slot_remap_table(&[1, 0], 2);
        assert!(tree.topo_is_synced());
        assert_eq!(tree.node(0).id, NodeId(30));
        assert_eq!(tree.node(0).parent(), Some(1));
        assert_eq!(tree.node(0).taffy, SlotId(0));
        assert_eq!(tree.node(1).id, NodeId(10));
        assert_eq!(tree.node(1).parent(), None);
        assert_eq!(tree.node(1).taffy, SlotId(1));
        assert_eq!(tree.root_origins, vec![[5.0, 6.0], [1.0, 2.0]]);
        assert_eq!(tree.slot_of_id(NodeId(10)), Some(1));
        assert_eq!(tree.slot_of_id(NodeId(30)), Some(0));
        assert_eq!(tree.app_root(), 0);
        assert_eq!(tree.versioned_shape_nodes, vec![0]);
        assert_eq!(tree.topo[1].first_child, 0);
        assert_eq!(tree.topo[1].last_child, 0);
        assert_eq!(tree.topo[0], SlotTopo::EMPTY);

        // Evicting all remaining slots clears arrays and keeps `topo` synced.
        tree.apply_slot_remap_table(&[u32::MAX, u32::MAX], 0);
        assert!(tree.topo_is_synced());
        assert_eq!(tree.slot_cap(), 0);
        assert!(tree.root_origins.is_empty());
        assert!(tree.topo.is_empty());
        assert_eq!(tree.present_count(), 0);
        assert!(!tree.has_exiting());
        assert_eq!(tree.app_root(), 0);
        assert!(tree.versioned_shape_nodes.is_empty());
        assert_eq!(tree.node_index.len(), 0);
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
        tree.present_len = 2;
        assert_eq!(tree.slot_cap(), 3);
        assert!(tree.is_alive(2));
        assert!(!tree.is_alive(3));
        assert!(tree.has_exiting());

        let all_ids: Vec<NodeId> = tree.iter_nodes().map(|n| n.id).collect();
        let present_ids: Vec<NodeId> = tree.iter_present_nodes().map(|n| n.id).collect();
        let slot_ids: Vec<(NodeSlot, NodeId)> =
            tree.iter_slot_nodes().map(|(s, n)| (s, n.id)).collect();
        assert_eq!(all_ids, vec![NodeId(1), NodeId(2), NodeId(3)]);
        assert_eq!(present_ids, vec![NodeId(1), NodeId(2)]);
        assert_eq!(slot_ids, vec![(0, NodeId(1)), (1, NodeId(2)), (2, NodeId(3))]);
        assert_eq!(tree.exiting_slots().len(), 1);
        assert_eq!(tree.exiting_slots().next(), Some(2));
        assert_eq!(tree.exiting_slots().nth(1), None);
        assert_eq!(tree.exiting_slots().next_back(), Some(2));
        assert_eq!(tree.exiting_slots().rev().collect::<Vec<_>>(), vec![2]);
        let rev_ids: Vec<(NodeSlot, NodeId)> =
            tree.walk_nodes_rev().map(|(s, n)| (s, n.id)).collect();
        assert_eq!(rev_ids, vec![(2, NodeId(3)), (1, NodeId(2)), (0, NodeId(1))]);

        // Cloned opaque iterator yields the same remaining sequence.
        let mut it = tree.iter_nodes();
        assert_eq!(it.next().unwrap().id, NodeId(1));
        let rest: Vec<NodeId> = it.clone().map(|n| n.id).collect();
        assert_eq!(rest, vec![NodeId(2), NodeId(3)]);

        tree.root_origins = vec![[1.0, 0.0], [2.0, 0.0], [3.0, 0.0]];
        tree.swap_slots_for_test(1, 2);
        assert_eq!(tree.node(1).id, NodeId(3));
        assert_eq!(tree.node(2).id, NodeId(2));
        assert_eq!(tree.root_origins[1], [3.0, 0.0]);
        assert_eq!(tree.root_origins[2], [2.0, 0.0]);

        tree.truncate_slots_for_test(1);
        assert_eq!(tree.slot_cap(), 1);
        assert_eq!(tree.present_count(), 1);
        assert_eq!(tree.root_origins.len(), 1);

        tree.clear_slots_for_test();
        assert_eq!(tree.slot_cap(), 0);
        assert_eq!(tree.present_count(), 0);
        assert!(tree.root_origins.is_empty());
    }
}
