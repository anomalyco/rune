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

#[inline(always)]
fn first_visible_child(
    nodes: &[Node],
    topo: &[SlotTopo],
    cur: NodeSlot,
) -> Option<NodeSlot> {
    let mut raw = topo[cur].first_child;
    while raw != TOPO_NONE {
        let s = raw as NodeSlot;
        if !nodes[s].geom_flags.is_exiting() {
            return Some(s);
        }
        raw = topo[s].next_sibling;
    }
    None
}

#[inline(always)]
fn next_skip_all_ascend(
    nodes: &[Node],
    topo: &[SlotTopo],
    root: NodeSlot,
    mut cur: NodeSlot,
) -> Option<NodeSlot> {
    #[cfg(debug_assertions)]
    let limit = nodes.len().min(topo.len());
    #[cfg(debug_assertions)]
    let mut steps = 0usize;
    loop {
        #[cfg(debug_assertions)]
        {
            if cur >= limit || steps >= limit {
                return None;
            }
            steps += 1;
        }
        cur = nodes[cur].parent()?;
        if cur == root || cur >= nodes.len() {
            return None;
        }
        let sib = topo.get(cur)?.next_sibling;
        if sib != TOPO_NONE {
            return Some(sib as NodeSlot);
        }
    }
}

#[inline(always)]
fn next_skip_present_within(
    nodes: &[Node],
    topo: &[SlotTopo],
    root: NodeSlot,
    mut cur: NodeSlot,
) -> Option<NodeSlot> {
    #[cfg(debug_assertions)]
    let limit = nodes.len().min(topo.len());
    #[cfg(debug_assertions)]
    let mut steps = 0usize;
    while cur != root {
        #[cfg(debug_assertions)]
        {
            if cur >= limit || steps >= limit {
                break;
            }
            steps += 1;
        }
        let mut raw = topo[cur].next_sibling;
        #[cfg(debug_assertions)]
        let mut sib_steps = 0usize;
        while raw != TOPO_NONE {
            let s = raw as NodeSlot;
            #[cfg(debug_assertions)]
            {
                if s >= limit || sib_steps >= limit {
                    break;
                }
                sib_steps += 1;
            }
            if !nodes[s].geom_flags.is_exiting() {
                return Some(s);
            }
            raw = topo[s].next_sibling;
        }
        cur = nodes[cur].parent()?;
    }
    None
}

#[inline(always)]
fn next_skip_within(
    nodes: &[Node],
    topo: &[SlotTopo],
    root: NodeSlot,
    cur: NodeSlot,
    present_only: bool,
) -> Option<NodeSlot> {
    if !present_only {
        if cur == root {
            return None;
        }
        let sib = topo[cur].next_sibling;
        if sib != TOPO_NONE {
            return Some(sib as NodeSlot);
        }
        return next_skip_all_ascend(nodes, topo, root, cur);
    }
    next_skip_present_within(nodes, topo, root, cur)
}

#[inline(always)]
fn next_preorder_within(
    nodes: &[Node],
    topo: &[SlotTopo],
    root: NodeSlot,
    cur: NodeSlot,
    present_only: bool,
) -> Option<NodeSlot> {
    if !present_only {
        let link = topo[cur];
        if link.first_child != TOPO_NONE {
            return Some(link.first_child as NodeSlot);
        }
        if cur == root {
            return None;
        }
        if link.next_sibling != TOPO_NONE {
            return Some(link.next_sibling as NodeSlot);
        }
        return next_skip_all_ascend(nodes, topo, root, cur);
    }
    match first_visible_child(nodes, topo, cur) {
        Some(c) => Some(c),
        None => next_skip_present_within(nodes, topo, root, cur),
    }
}

/// Descends to the rightmost deepest visible child starting at `cur`.
#[inline]
pub(crate) fn rightmost_present_pub(nodes: &[Node], topo: &[SlotTopo], cur: NodeSlot) -> NodeSlot { rightmost_present(nodes, topo, cur) }

#[inline]
pub(crate) fn prev_present_within_pub(nodes: &[Node], topo: &[SlotTopo], root: NodeSlot, cur: NodeSlot) -> Option<NodeSlot> { prev_present_within(nodes, topo, root, cur) }

#[inline]
pub(super) fn rightmost_present(nodes: &[Node], topo: &[SlotTopo], mut cur: NodeSlot) -> NodeSlot {
    loop {
        let mut c = decode(topo[cur].last_child);
        let mut found = None;
        while let Some(s) = c {
            if !nodes[s].geom_flags.is_exiting() {
                found = Some(s);
                break;
            }
            c = decode(topo[s].prev_sibling);
        }
        match found {
            Some(next) => cur = next,
            None => return cur,
        }
    }
}

/// Steps one slot backward in reverse pre-order among present (non-exiting) nodes within `root`.
#[inline]
pub(super) fn prev_present_within(
    nodes: &[Node],
    topo: &[SlotTopo],
    root: NodeSlot,
    cur: NodeSlot,
) -> Option<NodeSlot> {
    if cur == root {
        return None;
    }
    let mut sib = decode(topo[cur].prev_sibling);
    while let Some(s) = sib {
        if !nodes[s].geom_flags.is_exiting() {
            return Some(rightmost_present(nodes, topo, s));
        }
        sib = decode(topo[s].prev_sibling);
    }
    nodes[cur].parent()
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
    #[inline(always)]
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
    #[inline(always)]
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
    pub(super) present_only: bool,
}

impl fmt::Debug for PreorderIter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreorderIter")
            .field("root", &self.root)
            .field("next", &self.next)
            .field("present_only", &self.present_only)
            .finish()
    }
}

impl Iterator for PreorderIter<'_> {
    type Item = NodeSlot;
    #[inline(always)]
    fn next(&mut self) -> Option<NodeSlot> {
        let cur = self.next?;
        self.next = next_preorder_within(self.nodes, self.topo, self.root, cur, self.present_only);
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
    pub(super) present_only: bool,
}

impl PreorderCursor<'_> {
    /// Skips all unvisited descendants of `slot` (the last yielded slot or one of its ancestors).
    #[inline(always)]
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
        self.next = next_skip_within(self.nodes, self.topo, self.root, slot, self.present_only);
    }

    /// Skips any unvisited descendants of the last yielded slot and returns the next slot.
    #[inline(always)]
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
            .field("present_only", &self.present_only)
            .finish()
    }
}

impl Iterator for PreorderCursor<'_> {
    type Item = NodeSlot;
    #[inline(always)]
    fn next(&mut self) -> Option<NodeSlot> {
        let cur = self.next?;
        self.last = Some(cur);
        self.next = next_preorder_within(self.nodes, self.topo, self.root, cur, self.present_only);
        Some(cur)
    }
}

impl std::iter::FusedIterator for PreorderCursor<'_> {}

/// Rebuilds `topo` in ascending slot order over live slots only (`alive` bit set).
/// Used strictly by test mutators when dense/synthetic trees are rebuilt; never call on a sparse
/// production tree whose `SlotTopo` carries authoritative sibling order.
#[doc(hidden)]
pub fn rebuild_topo_alive(nodes: &[Node], alive: &[u64], topo: &mut Vec<SlotTopo>) {
    topo.clear();
    let n = nodes.len();
    if n == 0 {
        return;
    }
    assert!(n - 1 < TOPO_NONE as usize, "node count exceeds u32::MAX");
    reserve_quarter_octave(topo, n);
    topo.resize(n, SlotTopo::EMPTY);
    let is_alive = |i: usize| alive.get(i >> 6).is_some_and(|&w| (w >> (i & 63)) & 1 != 0);
    let links = &mut topo[..n];
    for (i, node) in nodes.iter().enumerate() {
        if !is_alive(i) {
            continue;
        }
        let Some(p) = node.parent() else { continue };
        if p >= n || p == i || !is_alive(p) {
            debug_assert!(false, "node {i} has invalid/dead parent {p} (len {n})");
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

/// Verifies that `topo` is an exact, acyclic, doubly-linked forest mirror of live `slots`'
/// `parent()` pointers (with arbitrary sparse sibling order), that dead slots hold empty links,
/// that `exiting_slots` matches the exact set of live exiting slots without duplicates, and that
/// root walks visit every live (and present) slot exactly once after its parent.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn debug_verify_topo(
    slots: &[Node],
    alive: &[u64],
    exiting_slots: &[NodeSlot],
    root_slot: Option<NodeSlot>,
    present_count: usize,
    live_count: usize,
    topo: &[SlotTopo],
) {
    debug_verify_topo_with_parked(
        slots,
        alive,
        exiting_slots,
        root_slot,
        present_count,
        live_count,
        topo,
        &[],
        0,
        |_| false,
    );
}

/// Like [`debug_verify_topo`], allowing non-empty [`SlotTopo`] on parked (`parked` bit set) slots
/// and verifying `parked_count == popcount(parked)` plus `PARKED_EXITING` backup presence.
#[cfg(debug_assertions)]
#[allow(clippy::too_many_arguments)]
pub(super) fn debug_verify_topo_with_parked(
    slots: &[Node],
    alive: &[u64],
    exiting_slots: &[NodeSlot],
    root_slot: Option<NodeSlot>,
    present_count: usize,
    live_count: usize,
    topo: &[SlotTopo],
    parked: &[u64],
    parked_count: usize,
    has_parked_backup: impl Fn(usize) -> bool,
) {
    let n = slots.len();
    let expected_words = n.div_ceil(64);
    assert_eq!(topo.len(), n, "topo/slots len mismatch");
    assert_eq!(alive.len(), expected_words, "alive/slots len mismatch");
    assert!(parked.len() <= expected_words, "parked/slots len mismatch");
    let rem = n & 63;
    if rem != 0
        && let Some(&last) = alive.last()
    {
        assert_eq!(last >> rem, 0, "alive tail padding bits non-zero");
    }
    if rem != 0
        && parked.len() == expected_words
        && let Some(&last) = parked.last()
    {
        assert_eq!(last >> rem, 0, "parked tail padding bits non-zero");
    }
    let is_alive = |i: usize| i < n && ((alive[i >> 6] >> (i & 63)) & 1 != 0);
    let is_parked = |i: usize| {
        parked_count != 0
            && i < n
            && parked.get(i >> 6).is_some_and(|&w| (w >> (i & 63)) & 1 != 0)
    };
    let pop: usize = alive.iter().map(|w| w.count_ones() as usize).sum();
    assert_eq!(pop, live_count, "live_count != alive popcount");
    let parked_pop: usize = parked.iter().map(|w| w.count_ones() as usize).sum();
    assert_eq!(parked_pop, parked_count, "parked_count != parked popcount");
    assert_eq!(
        present_count + exiting_slots.len(),
        live_count,
        "present_count + exiting_slots.len() != live_count",
    );
    const CHILD: u8 = 1;
    const SEEN: u8 = 2;
    const EXIT_SEEN: u8 = 4;
    rune_core::tls::thread_local! {
        static VERIFY_MARKS: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    VERIFY_MARKS.with(|cell| {
    let mut marks = cell.borrow_mut();
    marks.clear();
    marks.resize(n, 0);
    for &es in exiting_slots {
        assert!(is_alive(es), "exiting slot {es} is dead");
        assert!(slots[es].geom_flags.is_exiting(), "exiting slot {es} missing EXITING flag");
        assert_eq!(marks[es] & EXIT_SEEN, 0, "duplicate exiting slot {es}");
        marks[es] |= EXIT_SEEN;
    }
    let mut present_roots = 0usize;
    for (i, (node, link)) in slots.iter().zip(topo).enumerate() {
        if !is_alive(i) {
            if !is_parked(i) {
                assert_eq!(*link, SlotTopo::EMPTY, "dead slot {i} has non-empty topo");
            }
            continue;
        }
        if is_parked(i) {
            assert!(node.geom_flags.is_exiting(), "parked+alive slot {i} must be exiting");
            assert!(has_parked_backup(i), "parked+alive slot {i} missing parked_exiting_backup");
        }
        if node.geom_flags.is_exiting() {
            assert_ne!(marks[i] & EXIT_SEEN, 0, "exiting node {i} missing from exiting_slots");
        }
        if let Some(p) = node.parent() {
            assert!(p < n && p != i && is_alive(p), "node {i} invalid/dead parent {p}");
        } else {
            assert_eq!(link.prev_sibling, TOPO_NONE, "root {i} prev_sibling");
            assert_eq!(link.next_sibling, TOPO_NONE, "root {i} next_sibling");
            if !node.geom_flags.is_exiting() {
                present_roots += 1;
            }
        }
        let empty_ends = (link.first_child == TOPO_NONE) == (link.last_child == TOPO_NONE);
        assert!(empty_ends, "slot {i} first_child/last_child mismatch");
        let (mut prev, mut cur) = (TOPO_NONE, decode(link.first_child));
        while let Some(c) = cur {
            assert!(c < n && is_alive(c), "slot {i} OOB/dead child {c}");
            assert_eq!(slots[c].parent(), Some(i), "child {c} parent mismatch");
            assert_eq!(topo[c].prev_sibling, prev, "child {c} prev_sibling");
            assert_eq!(marks[c] & CHILD, 0, "slot {c} duplicate child");
            marks[c] |= CHILD;
            prev = c as u32;
            cur = decode(topo[c].next_sibling);
        }
        assert_eq!(prev, link.last_child, "slot {i} last_child mismatch");
    }
    for (i, node) in slots.iter().enumerate() {
        if is_alive(i) && node.parent().is_some() {
            assert_ne!(marks[i] & CHILD, 0, "non-root {i} unlinked");
        }
    }
    if present_count > 0
        && let Some(r) = root_slot
    {
        assert!(is_alive(r) && !slots[r].geom_flags.is_exiting(), "root_slot {r} not present");
        assert_eq!(slots[r].parent(), None, "root_slot {r} has parent");
    }
    let mk = |r, present_only| PreorderIter {
        nodes: slots,
        topo,
        root: r,
        next: Some(r),
        present_only,
    };
    let (mut visited, mut visited_present) = (0usize, 0usize);
    for (r, node) in slots.iter().enumerate() {
        if !is_alive(r) || node.parent().is_some() {
            continue;
        }
        for s in mk(r, false) {
            assert_eq!(marks[s] & SEEN, 0, "slot {s} visited twice");
            if s != r {
                let p = slots[s].parent().expect("non-root parent");
                assert_ne!(marks[p] & SEEN, 0, "slot {s} before parent {p}");
            }
            marks[s] |= SEEN;
            visited += 1;
            if !slots[s].geom_flags.is_exiting() {
                visited_present += 1;
            }
        }
    }
    assert_eq!(visited_present, present_count, "missing present slots");
    assert_eq!(visited, live_count, "visited {visited}/{live_count} (cycle/unreachable)");
    if present_roots == 1
        && let Some(r) = root_slot
        && slots
            .iter()
            .enumerate()
            .all(|(i, x)| !is_alive(i) || x.geom_flags.is_exiting() || x.parent().is_none_or(|p| !slots[p].geom_flags.is_exiting()))
    {
        let walked = mk(r, true).count();
        assert_eq!(walked, present_count, "walk_present count mismatch");
    }
    });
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

/// Unlinks `slot` from its parent's intrusive child list when currently linked (safe when a prior
/// `replace_children` already cleared sibling links while leaving `parent_idx` intact).
#[inline]
pub(super) fn unlink_slot_if_linked(
    topo: &mut [SlotTopo],
    nodes: &mut [Node],
    slot: NodeSlot,
    clear_parent: bool,
) -> Option<NodeSlot> {
    let parent = nodes[slot].parent()?;
    if parent < topo.len() {
        let prev = topo[slot].prev_sibling;
        let next = topo[slot].next_sibling;
        let linked = prev != TOPO_NONE
            || next != TOPO_NONE
            || topo[parent].first_child == slot as u32
            || topo[parent].last_child == slot as u32;
        if linked {
            if prev == TOPO_NONE {
                if topo[parent].first_child == slot as u32 {
                    topo[parent].first_child = next;
                }
            } else {
                topo[prev as usize].next_sibling = next;
            }
            if next == TOPO_NONE {
                if topo[parent].last_child == slot as u32 {
                    topo[parent].last_child = prev;
                }
            } else {
                topo[next as usize].prev_sibling = prev;
            }
            topo[slot].prev_sibling = TOPO_NONE;
            topo[slot].next_sibling = TOPO_NONE;
        }
    }
    if clear_parent {
        nodes[slot].set_parent(None);
    }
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

    #[test]
    fn next_skip_all_ascend_stops_on_oob_parent() {
        let mut nodes: Vec<Node> = (0..3).map(|_| Node::tombstone()).collect();
        let topo = vec![SlotTopo::EMPTY; 3];
        nodes[2].set_parent(Some(13));
        assert_eq!(next_skip_all_ascend(&nodes, &topo, 0, 2), None);
        nodes[1].set_parent(Some(2));
        assert_eq!(next_skip_all_ascend(&nodes, &topo[..2], 0, 1), None);
    }
}
