//! Intrusive doubly-linked sibling and first/last-child topology sidecar for [`super::TreeState`].
//!
//! Each entry mirrors the slot at the same index in `nodes`, giving `O(1)` child/sibling
//! navigation and `O(1)`-space stackless pre-order walks without recursion or allocation.

use std::fmt;

use super::{Node, NodeSlot, reserve_quarter_octave};

/// Sentinel slot index stored in [`SlotTopo`] when a node has no child or sibling.
#[doc(hidden)]
pub const TOPO_NONE: u32 = u32::MAX;

/// Intrusive child/sibling links for a single [`NodeSlot`] (`16 B`, `TOPO_NONE` = absent).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SlotTopo {
    pub first_child: u32,
    pub last_child: u32,
    pub prev_sibling: u32,
    pub next_sibling: u32,
}

impl SlotTopo {
    /// Detached slot with no children and no siblings.
    pub const EMPTY: Self = Self {
        first_child: TOPO_NONE,
        last_child: TOPO_NONE,
        prev_sibling: TOPO_NONE,
        next_sibling: TOPO_NONE,
    };
}

impl Default for SlotTopo {
    #[inline(always)]
    fn default() -> Self {
        Self::EMPTY
    }
}

const _: () = assert!(size_of::<SlotTopo>() == 16);

#[inline(always)]
pub(super) const fn decode(raw: u32) -> Option<NodeSlot> {
    if raw == TOPO_NONE {
        None
    } else {
        Some(raw as NodeSlot)
    }
}

#[inline]
fn next_skip_within(
    nodes: &[Node],
    topo: &[SlotTopo],
    root: NodeSlot,
    mut cur: NodeSlot,
    limit: usize,
) -> Option<NodeSlot> {
    while cur != root {
        if let Some(sib) = decode(topo[cur].next_sibling)
            && sib < limit
        {
            return Some(sib);
        }
        cur = nodes[cur].parent()?;
    }
    None
}

#[inline]
pub(super) fn next_skip_unbounded(
    nodes: &[Node],
    topo: &[SlotTopo],
    mut cur: NodeSlot,
) -> Option<NodeSlot> {
    for _ in 0..nodes.len() {
        if let Some(sib) = decode(topo[cur].next_sibling) {
            return Some(sib);
        }
        cur = nodes[cur]
            .parent()
            .filter(|&p| p < nodes.len() && p != cur)?;
    }
    None
}

#[inline]
pub(super) fn is_ancestor_or_eq(nodes: &[Node], ancestor: NodeSlot, mut cur: NodeSlot) -> bool {
    for _ in 0..nodes.len() {
        if cur == ancestor {
            return true;
        }
        let Some(p) = nodes[cur].parent().filter(|&p| p < nodes.len() && p != cur) else {
            return false;
        };
        cur = p;
    }
    false
}

/// Rebuilds `topo` in a single `O(N)` pass over `nodes`, linking each slot `i` under
/// `nodes[i].parent()` in ascending slot order (including non-preorder `p > i` links).
/// Leaves `topo` unallocated when `nodes` is empty.
#[doc(hidden)]
pub fn rebuild_topo(nodes: &[Node], topo: &mut Vec<SlotTopo>) {
    topo.clear();
    let n = nodes.len();
    if n == 0 {
        return;
    }
    assert!(n - 1 < TOPO_NONE as usize, "node count exceeds u32::MAX");
    reserve_quarter_octave(topo, n);
    topo.resize(n, SlotTopo::EMPTY);
    let links = &mut topo[..n];
    for (i, node) in nodes.iter().enumerate() {
        let Some(p) = node.parent() else { continue };
        if p >= n || p == i {
            debug_assert!(false, "node {i} has invalid parent {p} (len {n})");
            continue;
        }
        let slot = i as u32;
        let prev = links[p].last_child;
        if prev == TOPO_NONE {
            links[p].first_child = slot;
        } else {
            links[prev as usize].next_sibling = slot;
            links[i].prev_sibling = prev;
        }
        links[p].last_child = slot;
    }
}

/// Forward iterator over a slot's direct children in ascending slot order.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ChildrenIter<'a> {
    pub(super) topo: &'a [SlotTopo],
    pub(super) next: Option<NodeSlot>,
}

impl Iterator for ChildrenIter<'_> {
    type Item = NodeSlot;
    #[inline]
    fn next(&mut self) -> Option<NodeSlot> {
        let cur = self.next?;
        self.next = decode(self.topo[cur].next_sibling);
        Some(cur)
    }
}

impl std::iter::FusedIterator for ChildrenIter<'_> {}

/// Reverse iterator over a slot's direct children in descending slot order.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ChildrenRevIter<'a> {
    pub(super) topo: &'a [SlotTopo],
    pub(super) next: Option<NodeSlot>,
}

impl Iterator for ChildrenRevIter<'_> {
    type Item = NodeSlot;
    #[inline]
    fn next(&mut self) -> Option<NodeSlot> {
        let cur = self.next?;
        self.next = decode(self.topo[cur].prev_sibling);
        Some(cur)
    }
}

impl std::iter::FusedIterator for ChildrenRevIter<'_> {}

/// Stackless `O(1)`-space pre-order DFS iterator over a single subtree (never escaping `root`).
#[derive(Clone)]
#[doc(hidden)]
pub struct PreorderIter<'a> {
    pub(super) nodes: &'a [Node],
    pub(super) topo: &'a [SlotTopo],
    pub(super) root: NodeSlot,
    pub(super) next: Option<NodeSlot>,
    pub(super) limit: usize,
}

impl fmt::Debug for PreorderIter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreorderIter")
            .field("root", &self.root)
            .field("next", &self.next)
            .field("limit", &self.limit)
            .finish()
    }
}

impl Iterator for PreorderIter<'_> {
    type Item = NodeSlot;
    #[inline]
    fn next(&mut self) -> Option<NodeSlot> {
        let cur = self.next?;
        self.next = if let Some(c) = decode(self.topo[cur].first_child)
            && c < self.limit
        {
            Some(c)
        } else {
            next_skip_within(self.nodes, self.topo, self.root, cur, self.limit)
        };
        Some(cur)
    }
}

impl std::iter::FusedIterator for PreorderIter<'_> {}

/// Stackless `O(1)`-space pre-order DFS cursor supporting subtree pruning without escaping `root`.
#[derive(Clone)]
#[doc(hidden)]
pub struct PreorderCursor<'a> {
    pub(super) nodes: &'a [Node],
    pub(super) topo: &'a [SlotTopo],
    pub(super) root: NodeSlot,
    pub(super) next: Option<NodeSlot>,
    pub(super) last: Option<NodeSlot>,
}

impl PreorderCursor<'_> {
    /// Skips all unvisited descendants of `slot` (the last yielded slot or one of its ancestors).
    #[inline]
    pub fn skip_subtree(&mut self, slot: NodeSlot) {
        if self.next.is_none() || slot >= self.nodes.len() {
            self.next = None;
            return;
        }
        debug_assert!(
            is_ancestor_or_eq(self.nodes, slot, self.last.unwrap_or(self.root)),
            "skip_subtree({slot}) requires last yielded slot or ancestor (last={:?})",
            self.last
        );
        if slot == self.root
            || (self.last != Some(slot) && !is_ancestor_or_eq(self.nodes, self.root, slot))
        {
            self.next = None;
            self.last = Some(self.root);
            return;
        }
        self.last = Some(slot);
        self.next = next_skip_within(self.nodes, self.topo, self.root, slot, usize::MAX);
    }

    /// Skips any unvisited descendants of the last yielded slot and returns the next slot.
    #[inline]
    pub fn next_skipping_children(&mut self) -> Option<NodeSlot> {
        if let Some(last) = self.last {
            self.skip_subtree(last);
        }
        self.next()
    }
}

impl fmt::Debug for PreorderCursor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreorderCursor")
            .field("root", &self.root)
            .field("next", &self.next)
            .field("last", &self.last)
            .finish()
    }
}

impl Iterator for PreorderCursor<'_> {
    type Item = NodeSlot;
    #[inline]
    fn next(&mut self) -> Option<NodeSlot> {
        let cur = self.next?;
        self.last = Some(cur);
        self.next = decode(self.topo[cur].first_child)
            .or_else(|| next_skip_within(self.nodes, self.topo, self.root, cur, usize::MAX));
        Some(cur)
    }
}

impl std::iter::FusedIterator for PreorderCursor<'_> {}

/// Verifies that `topo` is an exact, acyclic, doubly-linked forest mirror of `nodes[..].parent()`
/// with strictly ascending sibling order, and that root `PreorderIter` walks visit every slot in
/// `0..nodes.len()` (and `0..present_len`) exactly once after its parent.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn debug_verify_topo(nodes: &[Node], present_len: usize, topo: &[SlotTopo]) {
    let n = nodes.len();
    assert_eq!(topo.len(), n, "topo/nodes len mismatch");
    assert!(present_len <= n, "present_len ({present_len}) > len ({n})");
    const CHILD: u8 = 1;
    const SEEN: u8 = 2;
    let mut marks = vec![0u8; n];
    for (i, (node, link)) in nodes.iter().zip(topo).enumerate() {
        if let Some(p) = node.parent() {
            assert!(p < n && p != i, "node {i} invalid parent {p}");
        } else {
            assert_eq!(link.prev_sibling, TOPO_NONE, "root {i} prev_sibling");
            assert_eq!(link.next_sibling, TOPO_NONE, "root {i} next_sibling");
        }
        let empty_ends = (link.first_child == TOPO_NONE) == (link.last_child == TOPO_NONE);
        assert!(empty_ends, "slot {i} first_child/last_child mismatch");
        let (mut prev, mut cur) = (TOPO_NONE, decode(link.first_child));
        while let Some(c) = cur {
            assert!(c < n, "slot {i} OOB child {c}");
            assert_eq!(nodes[c].parent(), Some(i), "child {c} parent mismatch");
            assert_eq!(topo[c].prev_sibling, prev, "child {c} prev_sibling");
            assert!(prev == TOPO_NONE || c > prev as usize, "slot {i} order");
            assert_eq!(marks[c] & CHILD, 0, "slot {c} duplicate child");
            marks[c] |= CHILD;
            prev = c as u32;
            cur = decode(topo[c].next_sibling);
        }
        assert_eq!(prev, link.last_child, "slot {i} last_child mismatch");
    }
    for (i, node) in nodes.iter().enumerate() {
        if node.parent().is_some() {
            assert_ne!(marks[i] & CHILD, 0, "non-root {i} unlinked");
        }
    }
    let closed = nodes[..present_len]
        .iter()
        .all(|x| x.parent().is_none_or(|p| p < present_len));
    let mk = |r, limit| PreorderIter {
        nodes,
        topo,
        root: r,
        next: Some(r),
        limit,
    };
    let (mut visited, mut visited_present) = (0usize, 0usize);
    for (r, _) in nodes
        .iter()
        .enumerate()
        .filter(|(_, x)| x.parent().is_none())
    {
        let mut pi = (r == 0 && present_len > 0 && closed).then_some(mk(0, present_len));
        for s in mk(r, usize::MAX) {
            assert_eq!(marks[s] & SEEN, 0, "slot {s} visited twice");
            if s != r {
                let p = nodes[s].parent().expect("non-root parent");
                assert_ne!(marks[p] & SEEN, 0, "slot {s} before parent {p}");
            }
            marks[s] |= SEEN;
            visited += 1;
            if s < present_len {
                visited_present += 1;
                if let Some(it) = pi.as_mut() {
                    assert_eq!(it.next(), Some(s), "walk_present mismatch at {s}");
                }
            }
        }
        if let Some(mut it) = pi {
            assert_eq!(it.next(), None, "walk_present trailing slot");
        }
    }
    assert_eq!(visited_present, present_len, "missing present slots");
    assert_eq!(visited, n, "visited {visited}/{n} (cycle/unreachable)");
}

/// Appends detached `child` to the tail of `parent`'s intrusive child list and sets its parent.
#[inline]
#[doc(hidden)]
pub fn link_child_tail(topo: &mut [SlotTopo], nodes: &mut [Node], parent: NodeSlot, child: NodeSlot) {
    debug_assert!(parent < topo.len() && parent < nodes.len());
    debug_assert!(child < topo.len() && child < nodes.len());
    debug_assert_ne!(parent, child);
    debug_assert!(child < TOPO_NONE as usize);
    debug_assert!(nodes[child].parent().is_none(), "link_child_tail requires detached child");
    debug_assert_eq!(topo[child].prev_sibling, TOPO_NONE);
    debug_assert_eq!(topo[child].next_sibling, TOPO_NONE);
    let child_u32 = child as u32;
    let prev = topo[parent].last_child;
    if prev == TOPO_NONE {
        topo[parent].first_child = child_u32;
    } else {
        topo[prev as usize].next_sibling = child_u32;
    }
    topo[child].prev_sibling = prev;
    topo[child].next_sibling = TOPO_NONE;
    topo[parent].last_child = child_u32;
    nodes[child].set_parent(Some(parent));
}

/// Inserts detached `child` into `parent`'s intrusive child list right after `after` (or at the
/// head when `after` is `None`) and sets its parent.
#[inline]
#[doc(hidden)]
pub fn link_child_after(
    topo: &mut [SlotTopo],
    nodes: &mut [Node],
    parent: NodeSlot,
    after: Option<NodeSlot>,
    child: NodeSlot,
) {
    debug_assert!(parent < topo.len() && parent < nodes.len());
    debug_assert!(child < topo.len() && child < nodes.len());
    debug_assert_ne!(parent, child);
    debug_assert!(child < TOPO_NONE as usize);
    debug_assert!(nodes[child].parent().is_none(), "link_child_after requires detached child");
    debug_assert_eq!(topo[child].prev_sibling, TOPO_NONE);
    debug_assert_eq!(topo[child].next_sibling, TOPO_NONE);
    let child_u32 = child as u32;
    match after {
        None => {
            let next = topo[parent].first_child;
            topo[child].prev_sibling = TOPO_NONE;
            topo[child].next_sibling = next;
            if next == TOPO_NONE {
                topo[parent].last_child = child_u32;
            } else {
                topo[next as usize].prev_sibling = child_u32;
            }
            topo[parent].first_child = child_u32;
        }
        Some(prev) => {
            debug_assert!(prev < topo.len() && prev < nodes.len() && prev != child);
            debug_assert_eq!(nodes[prev].parent(), Some(parent));
            let prev_u32 = prev as u32;
            let next = topo[prev].next_sibling;
            topo[child].prev_sibling = prev_u32;
            topo[child].next_sibling = next;
            topo[prev].next_sibling = child_u32;
            if next == TOPO_NONE {
                topo[parent].last_child = child_u32;
            } else {
                topo[next as usize].prev_sibling = child_u32;
            }
        }
    }
    nodes[child].set_parent(Some(parent));
}

/// Unlinks `slot` from its parent's intrusive child list, leaving `slot`'s own `first_child` /
/// `last_child` subtree intact, clearing its sibling links and `parent`, and returning the former
/// parent (or `None` if already detached).
#[inline]
#[doc(hidden)]
pub fn unlink_slot(topo: &mut [SlotTopo], nodes: &mut [Node], slot: NodeSlot) -> Option<NodeSlot> {
    let parent = nodes[slot].parent()?;
    let prev = topo[slot].prev_sibling;
    let next = topo[slot].next_sibling;
    if prev == TOPO_NONE {
        debug_assert_eq!(topo[parent].first_child, slot as u32);
        topo[parent].first_child = next;
    } else {
        topo[prev as usize].next_sibling = next;
    }
    if next == TOPO_NONE {
        debug_assert_eq!(topo[parent].last_child, slot as u32);
        topo[parent].last_child = prev;
    } else {
        topo[next as usize].prev_sibling = prev;
    }
    topo[slot].prev_sibling = TOPO_NONE;
    topo[slot].next_sibling = TOPO_NONE;
    nodes[slot].set_parent(None);
    Some(parent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kids(topo: &[SlotTopo], parent: NodeSlot) -> Vec<NodeSlot> {
        ChildrenIter { topo, next: decode(topo[parent].first_child) }.collect()
    }

    fn kids_rev(topo: &[SlotTopo], parent: NodeSlot) -> Vec<NodeSlot> {
        ChildrenRevIter { topo, next: decode(topo[parent].last_child) }.collect()
    }

    #[test]
    fn sparse_link_and_unlink_handles_all_positions_and_subtrees() {
        // Non-monotonic sparse slot layout: parent = 7, children = [5, 1, 9, 2], grandchild = 4 under 1.
        let mut nodes: Vec<Node> = (0..10).map(|_| Node::tombstone()).collect();
        let mut topo = vec![SlotTopo::EMPTY; 10];

        assert_eq!(unlink_slot(&mut topo, &mut nodes, 7), None);

        // Single child via `link_child_after(None)`.
        link_child_after(&mut topo, &mut nodes, 7, None, 1);
        link_child_tail(&mut topo, &mut nodes, 1, 4);
        assert_eq!(kids(&topo, 7), vec![1]);
        assert_eq!(kids_rev(&topo, 7), vec![1]);
        assert_eq!(nodes[1].parent(), Some(7));

        // Insert head (5), tail (2), middle (9 after 1).
        link_child_after(&mut topo, &mut nodes, 7, None, 5);
        link_child_tail(&mut topo, &mut nodes, 7, 2);
        link_child_after(&mut topo, &mut nodes, 7, Some(1), 9);
        assert_eq!(kids(&topo, 7), vec![5, 1, 9, 2]);
        assert_eq!(kids_rev(&topo, 7), vec![2, 9, 1, 5]);

        // Unlink middle (1) — preserves its grandchild (4).
        assert_eq!(unlink_slot(&mut topo, &mut nodes, 1), Some(7));
        assert_eq!(nodes[1].parent(), None);
        assert_eq!(topo[1].prev_sibling, TOPO_NONE);
        assert_eq!(topo[1].next_sibling, TOPO_NONE);
        assert_eq!(kids(&topo, 1), vec![4]);
        assert_eq!(kids(&topo, 7), vec![5, 9, 2]);
        assert_eq!(kids_rev(&topo, 7), vec![2, 9, 5]);

        // Re-insert 1 after tail (2).
        link_child_after(&mut topo, &mut nodes, 7, Some(2), 1);
        assert_eq!(kids(&topo, 7), vec![5, 9, 2, 1]);
        assert_eq!(kids_rev(&topo, 7), vec![1, 2, 9, 5]);

        // Unlink first (5), last (1), middle/remaining (9, 2).
        assert_eq!(unlink_slot(&mut topo, &mut nodes, 5), Some(7));
        assert_eq!(kids(&topo, 7), vec![9, 2, 1]);
        assert_eq!(unlink_slot(&mut topo, &mut nodes, 1), Some(7));
        assert_eq!(kids(&topo, 7), vec![9, 2]);
        assert_eq!(unlink_slot(&mut topo, &mut nodes, 9), Some(7));
        assert_eq!(kids(&topo, 7), vec![2]);
        assert_eq!(kids_rev(&topo, 7), vec![2]);
        assert_eq!(unlink_slot(&mut topo, &mut nodes, 2), Some(7));
        assert_eq!(topo[7], SlotTopo::EMPTY);
    }
}
