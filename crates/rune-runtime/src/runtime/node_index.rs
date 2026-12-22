//! Flat node positions by id. Sequential ids go straight to a slot without hashing. Size the
//! table from the tree being placed, not the largest id ever issued: a virtual list can mint
//! millions of ids with only a few dozen mounted. Old live ids sharing a slot go in `overflow`.
use super::memo_reuse::ReusedSpan;
use super::{HashMap, Node, NodeId};

#[doc(hidden)]
pub use crate::runtime::types::solve_meta::{
    SCAN_ASPECT_FIT, SCAN_AUTO_LINE_WIDGETS, SCAN_SECURE, SCAN_TRAILING, SCAN_VALID, ScanFlags,
    SolveMeta,
};

#[inline(always)]
fn resolve_slot_id(
    old: &Node,
    new_n: &mut Node,
    resolve_id: &mut impl FnMut(&str) -> NodeId,
) -> NodeId {
    let id = if new_n.id != NodeId(0) {
        new_n.id
    } else if !old.is_moved_stub() && old.id != NodeId(0) && new_n.path == old.path {
        debug_assert_eq!(resolve_id(new_n.path.as_str()), old.id);
        old.id
    } else {
        resolve_id(new_n.path.as_str())
    };
    new_n.id = id;
    id
}

#[derive(Default)]
#[doc(hidden)] pub struct NodeIndex {
    slots: Vec<(NodeId, usize)>,
    overflow: HashMap<NodeId, usize>,
    len: usize,
    /// `Some(len)` only when `slots`/`overflow` hold the exact bijection for the committed
    /// `TreeState::nodes[..len]`, cleared on any `rebuild`, `insert`, or matching `remove` until
    /// re-synchronized by `finalize_apply`, `prune_exited`, or `rest`.
    synced_len: Option<usize>,
    scan: ScanFlags,
    solve: SolveMeta,
    #[cfg(any(test, feature = "test-helpers"))]
    rebuilds: u64,
}

impl NodeIndex {
    #[doc(hidden)] pub fn rebuild(&mut self, nodes: usize) {
        self.slots.clear();
        self.slots.resize(nodes.next_power_of_two(), (NodeId(0), usize::MAX));
        self.overflow.clear();
        self.len = 0;
        self.synced_len = None;
        self.scan.clear_committed();
        self.clear_solve_meta();
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.rebuilds = self.rebuilds.wrapping_add(1);
        }
    }

    #[doc(hidden)] pub fn insert(&mut self, id: NodeId, i: usize) {
        self.synced_len = None;
        if self.slots.is_empty() {
            self.slots.resize(1, (NodeId(0), usize::MAX));
        }
        let at = id.0 as usize & (self.slots.len() - 1);
        let slot = &mut self.slots[at];
        if slot.1 == usize::MAX {
            *slot = (id, i);
            // A prior `remove` may have vacated `slots[at]` while `id` was still in `overflow`;
            // drop the stale overflow copy so `slots` and `overflow` remain strictly disjoint.
            if self.overflow.is_empty() || self.overflow.remove(&id).is_none() {
                self.len += 1;
            }
        } else if slot.0 == id {
            slot.1 = i;
        } else if self.overflow.insert(id, i).is_none() {
            self.len += 1;
        }
    }

    /// Removes `id` from `slots` or `overflow`, returning its previous index if present.
    /// Leaves `synced_len` intact when `id` is absent.
    #[doc(hidden)] pub fn remove(&mut self, id: &NodeId) -> Option<usize> {
        let at = id.0 as usize & self.slots.len().wrapping_sub(1);
        let slot = self.slots.get_mut(at)?;
        if slot.1 != usize::MAX && slot.0 == *id {
            let prev = slot.1;
            *slot = (NodeId(0), usize::MAX);
            self.len -= 1;
            self.synced_len = None;
            return Some(prev);
        }
        if self.overflow.is_empty() {
            return None;
        }
        let prev = self.overflow.remove(id)?;
        self.len -= 1;
        self.synced_len = None;
        Some(prev)
    }

    /// Returns whether the direct-mapped `slots` table is sized for `nodes_len` without growing
    /// into excessive overflow or retaining more than twice the target power-of-two capacity.
    #[inline(always)]
    #[doc(hidden)] pub fn fits_len(&self, nodes_len: usize) -> bool {
        let target = nodes_len.max(1).next_power_of_two();
        self.slots.len() >= target && self.slots.len() <= target.saturating_mul(2).max(64)
    }

    /// Marks this index as synchronized with the newly committed `TreeState::nodes` of length
    /// `len`, promoting any staged `solve_inner` scan summary flags.
    #[inline]
    #[doc(hidden)] pub fn mark_synced(&mut self, len: usize) {
        let synced = self.len == len;
        self.synced_len = synced.then_some(len);
        self.scan.promote_pending(synced);
    }

    /// Marks this index as synchronized with `TreeState::nodes` of length `len` without promoting
    /// staged `solve_inner` scan summary flags, clearing `committed_scan_flags` so the next solve
    /// rescans.
    #[inline]
    #[doc(hidden)] pub fn mark_synced_unscanned(&mut self, len: usize) {
        self.scan.clear_pending();
        self.mark_synced(len);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_synced_len(&self, len: usize) -> bool {
        self.synced_len == Some(len) && self.len == len
    }

    #[inline(always)]
    #[doc(hidden)] pub fn committed_scan_flags_if_synced(&self, len: usize) -> Option<u8> {
        if self.is_synced_len(len) {
            self.scan.committed_if_valid()
        } else {
            None
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_pending_scan_flags(&mut self, flags: u8) {
        self.scan.set_pending(flags);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn mark_committed_secure(&mut self) {
        self.scan.mark_committed_secure();
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_last_solve_meta(
        &mut self,
        taffy_visits: usize,
        bumped_reused_epoch: bool,
    ) {
        self.solve.set_last_solve(taffy_visits, bumped_reused_epoch);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn last_solve_taffy_visits(&self) -> Option<usize> {
        self.solve.last_taffy_visits()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn last_solve_bumped_reused_epoch(&self) -> bool {
        self.solve.last_bumped_reused_epoch()
    }

    /// Invalidates per-solve Taffy visit and virtual-grid identity tokens so post-commit
    /// solves (such as `live_size`) never reuse a prior commit's `measure_grid_children` skip.
    #[inline(always)]
    #[doc(hidden)] pub fn clear_solve_meta(&mut self) {
        self.solve.clear();
    }

    #[inline(always)]
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn clear_same_grid(&mut self) {
        self.solve.clear_same_grid();
    }

    #[inline(always)]
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn record_same_grid(&mut self, id: Option<NodeId>) {
        self.solve.record_same_grid(id);
    }

    #[inline(always)]
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn is_same_grid(&self, id: NodeId) -> bool {
        self.solve.is_same_grid(id)
    }

    /// Remaps stored slot indices simultaneously using a dense lookup table
    /// (`remap[old_slot] = new_slot`, with `u32::MAX` marking dead/removed slots).
    ///
    /// Entries mapping to `u32::MAX` or falling past `remap.len()` are evicted, and `synced_len`
    /// is cleared when `remap` is non-empty. Performs zero heap allocations.
    #[doc(hidden)] pub fn remap_slots_table(&mut self, remap: &[u32]) {
        if remap.is_empty() {
            return;
        }
        self.synced_len = None;
        if self.len == 0 {
            return;
        }
        for entry in &mut self.slots {
            if entry.1 == usize::MAX {
                continue;
            }
            if let Some(&new_s) = remap.get(entry.1)
                && new_s != u32::MAX
            {
                entry.1 = new_s as usize;
            } else {
                *entry = (NodeId(0), usize::MAX);
                self.len -= 1;
            }
        }
        if !self.overflow.is_empty() {
            let mut removed = 0usize;
            self.overflow.retain(|_, idx| {
                if let Some(&new_s) = remap.get(*idx)
                    && new_s != u32::MAX
                {
                    *idx = new_s as usize;
                    true
                } else {
                    removed += 1;
                    false
                }
            });
            self.len -= removed;
        }
    }

    /// Returns `true` when this index is already synchronized with `old_nodes` and every node in
    /// `nodes` maps to the exact same `(id, index)` pair, avoiding `rebuild` + `N` inserts.
    /// Skips interior slots of in-place `same_path` [`ReusedSpan`]s whose ids were carried intact
    /// from `old_nodes` at identical indices.
    #[doc(hidden)] pub fn reuse_if_same_ids(
        &self,
        old_nodes: &[Node],
        nodes: &mut [Node],
        reused: &[ReusedSpan],
        mut resolve_id: impl FnMut(&str) -> NodeId,
    ) -> bool {
        let n = nodes.len();
        if reused.is_empty() || !self.is_synced_len(n) || old_nodes.len() != n {
            return false;
        }
        let mut cur = 0usize;
        for span in reused {
            if !span.same_path
                || span.len == 0
                || span.new_start != span.old_start
                || span.new_start < cur
                || span.new_start.checked_add(span.len).is_none_or(|e| e > n)
            {
                continue;
            }
            for j in cur..span.new_start {
                let id = resolve_slot_id(&old_nodes[j], &mut nodes[j], &mut resolve_id);
                if id == NodeId(0) || id != old_nodes[j].id {
                    return false;
                }
                debug_assert_eq!(self.get(&id).copied(), Some(j));
            }
            let r = span.new_start;
            let rid = nodes[r].id;
            if rid == NodeId(0) || rid != old_nodes[r].id {
                return false;
            }
            debug_assert_eq!(self.get(&rid).copied(), Some(r));
            cur = r + span.len;
        }
        for j in cur..n {
            let id = resolve_slot_id(&old_nodes[j], &mut nodes[j], &mut resolve_id);
            if id == NodeId(0) || id != old_nodes[j].id {
                return false;
            }
            debug_assert_eq!(self.get(&id).copied(), Some(j));
        }
        #[cfg(debug_assertions)]
        for (j, (new_n, old_n)) in nodes.iter().zip(old_nodes).enumerate() {
            debug_assert!(
                new_n.id != NodeId(0)
                    && new_n.id == old_n.id
                    && self.get(&new_n.id).copied() == Some(j),
                "reuse_if_same_ids mismatch at node {j}"
            );
        }
        true
    }

    #[inline]
    #[doc(hidden)] pub fn get(&self, id: &NodeId) -> Option<&usize> {
        let (stored, i) = self.slots.get(id.0 as usize & self.slots.len().wrapping_sub(1))?;
        if *stored == *id && *i != usize::MAX { Some(i) }
        else if self.overflow.is_empty() { None }
        else { self.overflow.get(id) }
    }

    #[doc(hidden)] pub fn contains_key(&self, id: &NodeId) -> bool { self.get(id).is_some() }
    #[doc(hidden)] pub fn len(&self) -> usize { self.len }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn rebuilds(&self) -> u64 { self.rebuilds }

    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.slots.capacity() * size_of::<(NodeId, usize)>()
            + self.overflow.capacity() * size_of::<(NodeId, usize)>()
    }

    #[doc(hidden)] pub fn rest(&mut self, nodes: &[Node]) {
        let target_slots = nodes.len().max(1).next_power_of_two();
        let slot_floor = (target_slots.saturating_mul(2)).max(64);
        let overflow_floor = (self.overflow.len().saturating_mul(2)).max(32);
        if self.slots.capacity() > slot_floor || self.overflow.capacity() > overflow_floor {
            let was_synced = self.is_synced_len(nodes.len());
            let saved_flags = self.scan.committed_raw();
            self.rebuild(nodes.len());
            for (i, n) in nodes.iter().enumerate() {
                self.insert(n.id, i);
            }
            if was_synced && self.len == nodes.len() {
                self.synced_len = Some(nodes.len());
                self.scan.restore_committed(saved_flags);
            }
            self.slots.shrink_to(target_slots.max(64));
            let ov_cap = (self.overflow.len().saturating_mul(2)).max(16);
            if self.overflow.capacity() > crate::runtime::hash_usable_cap(ov_cap) {
                self.overflow.shrink_to(ov_cap);
            }
        }
    }
}

impl std::ops::Index<&NodeId> for NodeIndex {
    type Output = usize;
    #[track_caller]
    fn index(&self, id: &NodeId) -> &usize {
        self.get(id).expect("node not indexed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_and_reinsert_keep_slots_and_overflow_disjoint() {
        let mut idx = NodeIndex::default();
        assert_eq!(idx.remove(&NodeId(1)), None);
        assert_eq!(idx.len(), 0);
        assert!(!idx.fits_len(1));

        // Ids 1, 5, and 9 all share slot `1` in a 4-slot table.
        idx.rebuild(4);
        assert!(idx.fits_len(4));
        assert!(!idx.fits_len(5));
        idx.insert(NodeId(1), 0);
        idx.insert(NodeId(5), 1);
        idx.insert(NodeId(9), 2);
        idx.set_pending_scan_flags(SCAN_TRAILING);
        idx.mark_synced(3);
        assert!(idx.is_synced_len(3));
        assert_eq!(idx.overflow.len(), 2);

        // Removing an absent key (empty slot or colliding slot/overflow miss) preserves `synced_len`.
        assert_eq!(idx.remove(&NodeId(99)), None);
        assert_eq!(idx.remove(&NodeId(13)), None);
        assert!(idx.is_synced_len(3));
        assert_eq!(idx.committed_scan_flags_if_synced(3), Some(SCAN_VALID | SCAN_TRAILING));
        assert_eq!(idx.len(), 3);

        // Removing the direct-slot occupant invalidates `synced_len` and leaves overflow live.
        assert_eq!(idx.remove(&NodeId(1)), Some(0));
        assert!(!idx.is_synced_len(3));
        assert!(!idx.is_synced_len(2));
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.get(&NodeId(1)), None);
        assert_eq!(idx.get(&NodeId(5)), Some(&1));
        assert_eq!(idx.get(&NodeId(9)), Some(&2));

        // Updating an overflow key promotes it into the vacated slot without duplicating `len`.
        idx.insert(NodeId(5), 10);
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.overflow.len(), 1);
        assert_eq!(idx.get(&NodeId(5)), Some(&10));
        assert_eq!(idx.get(&NodeId(9)), Some(&2));

        // Removing the promoted key must not resurrect a stale overflow entry.
        assert_eq!(idx.remove(&NodeId(5)), Some(10));
        assert_eq!(idx.get(&NodeId(5)), None);
        assert_eq!(idx.len(), 1);

        // Removing the remaining overflow key invalidates `synced_len`; misses on empty overflow do not.
        idx.mark_synced(1);
        assert!(idx.is_synced_len(1));
        assert_eq!(idx.remove(&NodeId(9)), Some(2));
        assert!(!idx.is_synced_len(1));
        assert!(!idx.is_synced_len(0));
        assert_eq!(idx.len(), 0);
        idx.mark_synced(0);
        assert_eq!(idx.remove(&NodeId(99)), None);
        assert!(idx.is_synced_len(0));
    }

    #[test]
    fn fits_len_applies_power_of_two_hysteresis() {
        let mut idx = NodeIndex::default();
        idx.rebuild(4096);
        assert!(idx.fits_len(4096));
        assert!(!idx.fits_len(4097));
        assert!(idx.fits_len(2048));
        assert!(!idx.fits_len(1024));
    }

    #[test]
    fn mark_synced_unscanned_sets_len_and_drops_scan_flags() {
        let mut idx = NodeIndex::default();
        idx.rebuild(2);
        idx.insert(NodeId(1), 0);
        idx.insert(NodeId(2), 1);
        idx.set_pending_scan_flags(SCAN_TRAILING);
        idx.mark_synced_unscanned(2);
        assert!(idx.is_synced_len(2));
        assert_eq!(idx.committed_scan_flags_if_synced(2), None);

        // Staged flags must be cleared so a later `mark_synced` cannot promote them.
        idx.mark_synced(2);
        assert_eq!(idx.committed_scan_flags_if_synced(2), None);

        // Mismatched length clears synchronization instead of claiming parity.
        idx.mark_synced_unscanned(3);
        assert!(!idx.is_synced_len(3));
        assert!(!idx.is_synced_len(2));
    }

    fn bare_node(id: u64, path: &str) -> Node {
        use super::super::{Visual, types};
        Node {
            id: NodeId(id),
            path: types::NodePath::from(path),
            key: types::NodeKey::NONE,
            handlers: Default::default(),
            cold: types::NodeColdSlot::NONE,
            vis: Visual::default(),
            taffy: rune_layout::SlotId::default(),
            epoch: 1,
            flags: types::NodeFlags::default(),
            parent_idx: types::ParentIdx::from_option(None),
            role_tag: crate::el::RoleTag::GROUP,
            vis_flags: crate::el::VisualFlags::default(),
            hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
            motion_idx: types::NodeTables::DEFAULT_MOTION,
            geom_flags: types::NodeGeomFlags::ZERO,
            layout_flags: types::NodeLayoutFlags::default(),
            lang_idx: types::NodeTables::NO_LANG,
        }
    }

    #[test]
    fn reuse_if_same_ids_fast_path_matches_paths_and_rejects_mismatches() {
        let lookup = |p: &str| match p {
            "root" => NodeId(10),
            "root/card" => NodeId(11),
            "root/card/t" => NodeId(12),
            "root/tail" => NodeId(13),
            "root/other" => NodeId(99),
            "" => NodeId(77),
            _ => NodeId(88),
        };
        let old_base = [
            bare_node(10, "root"),
            Node::moved_stub(&bare_node(11, "root/card")),
            Node::moved_stub(&bare_node(12, "root/card/t")),
            bare_node(13, "root/tail"),
        ];
        let mut idx = NodeIndex::default();
        idx.rebuild(4);
        for (i, n) in old_base.iter().enumerate() {
            idx.insert(n.id, i);
        }
        idx.mark_synced(4);
        let spans = [ReusedSpan { new_start: 1, old_start: 1, len: 2, same_path: true, moved: true }];

        // Matching paths on unmemoized slots reuse `old.id` without calling `resolve_id` in release.
        let mut nodes = vec![
            bare_node(0, "root"),
            bare_node(11, "root/card"),
            bare_node(12, "root/card/t"),
            bare_node(0, "root/tail"),
        ];
        let mut calls = 0usize;
        assert!(idx.reuse_if_same_ids(&old_base, &mut nodes, &spans, |p| {
            calls += 1;
            lookup(p)
        }));
        assert_eq!((nodes[0].id, nodes[3].id), (NodeId(10), NodeId(13)));
        #[cfg(not(debug_assertions))]
        assert_eq!(calls, 0);
        #[cfg(debug_assertions)]
        assert_eq!(calls, 2);

        // A moved stub at an unmemoized slot must never take the path fast path.
        let mut stub_old = old_base.clone();
        stub_old[0] = Node::moved_stub(&old_base[0]);
        let mut stub_new = vec![
            bare_node(0, ""),
            bare_node(11, "root/card"),
            bare_node(12, "root/card/t"),
            bare_node(0, "root/tail"),
        ];
        calls = 0;
        assert!(!idx.reuse_if_same_ids(&stub_old, &mut stub_new, &spans, |p| {
            calls += 1;
            lookup(p)
        }));
        assert_eq!(calls, 1);

        // A zero `old.id` also bypasses the fast path and rejects the slot.
        let mut zero_old = old_base.clone();
        zero_old[0].id = NodeId(0);
        let mut zero_new = vec![
            bare_node(0, "root"),
            bare_node(11, "root/card"),
            bare_node(12, "root/card/t"),
            bare_node(0, "root/tail"),
        ];
        calls = 0;
        assert!(!idx.reuse_if_same_ids(&zero_old, &mut zero_new, &spans, |p| {
            calls += 1;
            lookup(p)
        }));
        assert_eq!(calls, 1);

        // Trailing path mismatch and span-root id mismatch both reject.
        let mut diff_tail = vec![
            bare_node(0, "root"),
            bare_node(11, "root/card"),
            bare_node(12, "root/card/t"),
            bare_node(0, "root/other"),
        ];
        assert!(!idx.reuse_if_same_ids(&old_base, &mut diff_tail, &spans, lookup));
        assert_eq!(diff_tail[3].id, NodeId(99));

        let mut diff_root = vec![
            bare_node(10, "root"),
            bare_node(99, "root/card"),
            bare_node(12, "root/card/t"),
            bare_node(13, "root/tail"),
        ];
        assert!(!idx.reuse_if_same_ids(&old_base, &mut diff_root, &spans, lookup));
        assert!(!idx.reuse_if_same_ids(&old_base, &mut diff_root, &[], lookup));
    }

    #[test]
    fn remap_slots_table_updates_direct_and_overflow_and_evicts_dead() {
        let mut idx = NodeIndex::default();
        idx.rebuild(4);
        // Ids 1, 5, 9 share bucket 1 (1 direct, 2 overflow); id 2 sits in bucket 2.
        idx.insert(NodeId(1), 0);
        idx.insert(NodeId(5), 1);
        idx.insert(NodeId(9), 2);
        idx.insert(NodeId(2), 5);
        idx.mark_synced(4);
        assert_eq!(idx.overflow.len(), 2);

        // Empty table is a no-op and preserves `synced_len`.
        idx.remap_slots_table(&[]);
        assert!(idx.is_synced_len(4));
        assert_eq!(idx.len(), 4);

        // Swap 0 <-> 2, evict 1 via `u32::MAX`, and evict 5 via out-of-bounds.
        idx.remap_slots_table(&[2, u32::MAX, 0]);
        assert!(!idx.is_synced_len(4));
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.get(&NodeId(1)), Some(&2));
        assert_eq!(idx.get(&NodeId(5)), None);
        assert_eq!(idx.get(&NodeId(9)), Some(&0));
        assert_eq!(idx.get(&NodeId(2)), None);
    }
}
