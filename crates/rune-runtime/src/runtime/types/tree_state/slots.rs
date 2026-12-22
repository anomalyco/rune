#![forbid(unsafe_code)]
//! Sparse-slot capacity, liveness, opaque iteration, and test-only mutation contract on
//! [`TreeState`].
//!
//! While `TreeState::nodes: Vec<Node>` remains densely backed, these accessors decouple callers
//! from slice layout ahead of the sparse-slot storage flip.

use std::fmt;
use std::iter::FusedIterator;

use super::{Node, NodeSlot, TreeState};

/// Opaque iterator over live `&Node` references in a [`TreeState`].
///
/// Intentionally omits `ExactSizeIterator`, `DoubleEndedIterator`, and `as_slice()` so callers
/// cannot depend on dense contiguous backing storage ahead of the sparse-slot flip.
#[derive(Clone)]
#[doc(hidden)]
pub struct NodesIter<'a> {
    inner: std::slice::Iter<'a, Node>,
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
        self.inner.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl FusedIterator for NodesIter<'_> {}

/// Opaque iterator over live `(NodeSlot, &Node)` pairs in a [`TreeState`].
///
/// Intentionally omits `ExactSizeIterator` and `DoubleEndedIterator` so callers cannot depend on
/// dense contiguous backing storage ahead of the sparse-slot flip.
#[derive(Clone)]
#[doc(hidden)]
pub struct SlotNodesIter<'a> {
    inner: std::iter::Enumerate<std::slice::Iter<'a, Node>>,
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
        self.inner.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl FusedIterator for SlotNodesIter<'_> {}

/// Opaque iterator over exiting [`NodeSlot`] indices in a [`TreeState`].
///
/// Intentionally omits public `.start` / `.end` fields so callers cannot depend on contiguous
/// tail indexing ahead of the sparse-slot flip.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ExitingSlots<'a> {
    inner: std::ops::Range<NodeSlot>,
    _marker: std::marker::PhantomData<&'a [NodeSlot]>,
}

impl ExitingSlots<'_> {
    #[inline(always)]
    pub(crate) fn new(inner: std::ops::Range<NodeSlot>) -> Self {
        Self { inner, _marker: std::marker::PhantomData }
    }

    /// Returns `true` when no exiting slots remain in this iterator.
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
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
    /// vectors (distinct from [`Self::live_len`] once dead tombstones can inhabit interior slots).
    #[inline]
    #[doc(hidden)]
    pub fn slot_cap(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` when `slot` refers to a currently live (present or exiting) node.
    #[inline]
    #[doc(hidden)]
    pub fn is_alive(&self, slot: NodeSlot) -> bool {
        slot < self.nodes.len()
    }

    /// Returns `true` when at least one live exiting node is currently held in the tree.
    #[inline]
    #[doc(hidden)]
    pub fn has_exiting(&self) -> bool {
        self.exiting_count() > 0
    }

    /// Iterates every live `&Node` (present plus exiting) without exposing slice layout.
    #[inline]
    #[doc(hidden)]
    pub fn iter_nodes(&self) -> NodesIter<'_> {
        NodesIter { inner: self.nodes.iter() }
    }

    /// Iterates every live present (non-exiting) `&Node` without exposing slice layout.
    #[inline]
    #[doc(hidden)]
    pub fn iter_present_nodes(&self) -> NodesIter<'_> {
        NodesIter { inner: self.nodes[..self.present_count()].iter() }
    }

    /// Iterates every live `(NodeSlot, &Node)` pair (present plus exiting) without exposing slice
    /// layout.
    #[inline]
    #[doc(hidden)]
    pub fn iter_slot_nodes(&self) -> SlotNodesIter<'_> {
        SlotNodesIter { inner: self.nodes.iter().enumerate() }
    }

    /// Test-only helper truncating slot storage (plus `root_origins` and `topo`), clamping
    /// `present_len`, and marking `nodes` replaced.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn truncate_slots_for_test(&mut self, len: usize) {
        self.nodes.truncate(len);
        self.root_origins.truncate(len);
        self.topo.truncate(len);
        self.present_len = self.present_len.min(self.nodes.len());
        self.nodes_replaced();
    }

    /// Test-only helper clearing slot storage (plus `root_origins` and `topo`), resetting
    /// `present_len` to `0`, and marking `nodes` replaced.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn clear_slots_for_test(&mut self) {
        self.nodes.clear();
        self.root_origins.clear();
        self.topo.clear();
        self.present_len = 0;
        self.nodes_replaced();
    }

    /// Test-only helper swapping two slots in `nodes` (and `root_origins` when both indices are in
    /// bounds) and marking `nodes` replaced.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn swap_slots_for_test(&mut self, a: NodeSlot, b: NodeSlot) {
        self.nodes.swap(a, b);
        if a < self.root_origins.len() && b < self.root_origins.len() {
            self.root_origins.swap(a, b);
        }
        self.nodes_replaced();
    }

    /// Test-only helper appending a node (and extending `root_origins` with `[0.0, 0.0]` when
    /// already parallel to `nodes`), marking `nodes` replaced, and returning its assigned slot.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)]
    pub fn push_node_for_test(&mut self, node: Node) -> NodeSlot {
        let slot = self.nodes.len();
        self.nodes.push(node);
        if !self.root_origins.is_empty() && self.root_origins.len() == slot {
            self.root_origins.push([0.0, 0.0]);
        }
        self.nodes_replaced();
        slot
    }
}
