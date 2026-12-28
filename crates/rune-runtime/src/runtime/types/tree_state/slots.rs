#![forbid(unsafe_code)]
//! Sparse-slot capacity, liveness, opaque CTZ iteration, in-place `SlotTopo` mutation helpers,
//! dense-preview swap storage, and test-only mutators on [`TreeState`].

use std::fmt;
use std::iter::FusedIterator;

use rune_layout::SlotId;

#[cfg(debug_assertions)]
use super::super::topo::decode;
use super::super::topo::{
    SlotTopo, TOPO_NONE, rebuild_topo,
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
pub(super) fn set_parked_bit(bits: &mut Vec<u64>, slot: NodeSlot, on: bool) {
    let word = slot >> 6;
    if on {
        if word >= bits.len() {
            bits.resize(word + 1, 0);
        }
        bits[word] |= 1u64 << (slot & 63);
    } else if word < bits.len() {
        bits[word] &= !(1u64 << (slot & 63));
    }
}

#[inline(always)]
pub(crate) fn mask_tail_bits(bits: &mut [u64], slot_len: usize) {
    let rem = slot_len & 63;
    if rem != 0
        && let Some(tail) = bits.get_mut(slot_len >> 6)
    {
        *tail &= (1u64 << rem) - 1;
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
    parked_bits: Vec<u64>,
    parked_exiting_backup: HashMap<NodeSlot, (Node, SlotTopo)>,
    exiting_slots: Vec<NodeSlot>,
    topo: Vec<SlotTopo>,
    topo_was_synced: bool,
    root_slot: Option<NodeSlot>,
    app_root: usize,
    live_count: usize,
    present_count: usize,
    parked_count: usize,
    implicit_static_count: usize,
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
        if rem != 0 && last == (limit >> 6) {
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

    /// Returns `true` when `slot` currently holds a parked node (may also be live while exiting).
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_parked(&self, slot: NodeSlot) -> bool {
        self.parked_count != 0 && slot < self.slots.len() && alive_get(&self.parked_bits, slot)
    }

    /// Number of currently parked nodes (`popcount` of `parked_bits`).
    #[inline(always)]
    #[doc(hidden)]
    pub fn parked_count(&self) -> usize {
        self.parked_count
    }

    /// Count of live present nodes currently represented in the implicit-static tier.
    #[inline(always)]
    #[doc(hidden)]
    pub fn implicit_static_count(&self) -> usize {
        self.implicit_static_count
    }

    /// Queues a parked root `NodeId` to unmount from `Scene` once `Scene` is borrowed again.
    #[inline]
    #[doc(hidden)]
    pub fn push_pending_scene_unmount(&mut self, id: NodeId) {
        if id != NodeId(0) {
            self.pending_scene_unmounts.push(id);
        }
    }

    /// Unmounts any parked root `NodeId`s queued while `Scene` was unavailable.
    #[inline]
    #[doc(hidden)]
    pub fn flush_pending_scene_unmounts(&mut self, scene: &mut rune_motion::Scene) {
        if self.pending_scene_unmounts.is_empty() {
            return;
        }
        for id in self.pending_scene_unmounts.drain(..) {
            scene.unmount_parked_id(id);
        }
        if self.pending_scene_unmounts.capacity() > 32 {
            self.pending_scene_unmounts = Vec::new();
        }
    }

    /// True when `slot` is live, present (non-exiting), and carries `NodeFlags::IMPLICIT_STATIC`.
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_implicit_static(&self, slot: NodeSlot) -> bool {
        self.implicit_static_count != 0
            && self.is_present(slot)
            && self.slots[slot].flags.has(super::NodeFlags::IMPLICIT_STATIC)
    }

    /// Sets or clears `NodeFlags::IMPLICIT_STATIC` on a live present slot, updating
    /// `implicit_static_count` in lockstep. No-op when already in the requested state.
    #[inline(always)]
    #[doc(hidden)]
    pub fn set_implicit_static(&mut self, slot: NodeSlot, on: bool) {
        debug_assert!(self.is_present(slot), "set_implicit_static on non-present slot {slot}");
        let had = self.slots[slot].flags.has(super::NodeFlags::IMPLICIT_STATIC);
        if had == on {
            return;
        }
        self.slots[slot].flags.set(super::NodeFlags::IMPLICIT_STATIC, on);
        if on {
            self.implicit_static_count += 1;
        } else {
            debug_assert!(self.implicit_static_count > 0);
            self.implicit_static_count -= 1;
            self.implicit_materialized = true;
        }
    }

    /// Clears and returns whether any live present slot left `IMPLICIT_STATIC` since the last call.
    #[inline(always)]
    #[doc(hidden)]
    pub fn take_implicit_materialized(&mut self) -> bool {
        std::mem::take(&mut self.implicit_materialized)
    }

    /// Records that newly mounted implicit-static `slot` has not yet been presented at
    /// `scene_present_gen`. When `all_implicit_new` is `true`, marks all implicit-static nodes
    /// unpresented in `O(1)` with `0 B` heap allocation.
    #[inline]
    #[doc(hidden)]
    pub fn mark_implicit_unpresented(
        &mut self,
        slot: NodeSlot,
        scene_present_gen: u64,
        all_implicit_new: bool,
    ) {
        if self.implicit_unpresented_gen != scene_present_gen {
            self.implicit_unpresented_gen = scene_present_gen;
            self.implicit_all_unpresented = all_implicit_new;
            self.implicit_unpresented_slots.clear();
            if self.implicit_unpresented_slots.capacity() > 256 {
                self.implicit_unpresented_slots = Vec::new();
            }
        } else if all_implicit_new {
            self.implicit_all_unpresented = true;
            self.implicit_unpresented_slots.clear();
        }
        if !self.implicit_all_unpresented {
            self.implicit_unpresented_slots.push(slot as u32);
        }
    }

    /// True when implicit-static `slot` was inserted since the last `Scene::present` / `frame`.
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_implicit_unpresented(&self, slot: NodeSlot, scene_present_gen: u64) -> bool {
        if self.implicit_unpresented_gen != scene_present_gen {
            return false;
        }
        self.implicit_all_unpresented || self.is_implicit_unpresented_cold(slot as u32)
    }

    #[cold]
    #[inline(never)]
    fn is_implicit_unpresented_cold(&self, slot: u32) -> bool {
        self.implicit_unpresented_slots.contains(&slot)
    }

    /// Removes `slot` from the sparse unpresented list if present (for example when `slot` is
    /// materialized into `Scene` before the next `present`).
    #[inline]
    #[doc(hidden)]
    pub fn clear_implicit_unpresented(&mut self, slot: NodeSlot) {
        if !self.implicit_unpresented_slots.is_empty() {
            let s = slot as u32;
            if let Some(pos) = self.implicit_unpresented_slots.iter().position(|&x| x == s) {
                self.implicit_unpresented_slots.swap_remove(pos);
            }
        }
    }

    /// True when at least one implicit-static node is awaiting `Scene::present` at
    /// `scene_present_gen`.
    #[inline(always)]
    #[doc(hidden)]
    pub fn has_implicit_unpresented(&self, scene_present_gen: u64) -> bool {
        self.implicit_static_count != 0
            && self.implicit_unpresented_gen == scene_present_gen
            && (self.implicit_all_unpresented || !self.implicit_unpresented_slots.is_empty())
    }

    /// Borrows the parked [`Node`] payload at `slot` (reading `parked_exiting_backup` when the
    /// slot is simultaneously live and exiting).
    #[inline]
    #[track_caller]
    #[doc(hidden)]
    pub fn parked_node(&self, slot: NodeSlot) -> &Node {
        debug_assert!(self.is_parked(slot), "TreeState::parked_node({slot}) on non-parked slot");
        if self.is_alive(slot) {
            &self
                .parked_exiting_backup
                .get(&slot)
                .expect("parked+alive slot missing backup")
                .0
        } else {
            &self.slots[slot]
        }
    }

    /// Mutably borrows the parked [`Node`] payload at `slot` (reading `parked_exiting_backup` when
    /// the slot is simultaneously live and exiting).
    #[inline]
    #[track_caller]
    #[doc(hidden)]
    pub fn parked_node_mut(&mut self, slot: NodeSlot) -> &mut Node {
        debug_assert!(self.is_parked(slot), "TreeState::parked_node_mut({slot}) on non-parked slot");
        if self.is_alive(slot) {
            &mut self
                .parked_exiting_backup
                .get_mut(&slot)
                .expect("parked+alive slot missing backup")
                .0
        } else {
            &mut self.slots[slot]
        }
    }

    /// Borrows the parked [`Node`] at `slot`, consulting `overwritten` when `slot` was displaced
    /// earlier in the current commit pass.
    #[inline]
    #[doc(hidden)]
    pub fn parked_node_opt<'a>(
        &'a self,
        slot: NodeSlot,
        overwritten: &'a [(NodeSlot, Node, SlotTopo)],
    ) -> Option<&'a Node> {
        if self.is_parked(slot) {
            if self.is_alive(slot) {
                self.parked_exiting_backup.get(&slot).map(|(n, _)| n)
            } else {
                Some(&self.slots[slot])
            }
        } else {
            overwritten.iter().find(|(s, _, _)| *s == slot).map(|(_, n, _)| n)
        }
    }

    /// Collects `expected` parked slots reachable in stackless DFS pre-order from `roots` into
    /// `out` (clearing `out` first). Returns `true` iff every root and visited link stays inside
    /// parked slots and exactly `expected` slots were visited.
    #[doc(hidden)]
    pub fn collect_parked_slots(
        &self,
        roots: &[SlotId],
        expected: usize,
        out: &mut Vec<SlotId>,
    ) -> bool {
        out.clear();
        if self.parked_count < expected || roots.is_empty() || expected == 0 {
            return false;
        }
        if out.capacity() < expected {
            out.reserve(expected);
        }
        let fast = self.parked_exiting_backup.is_empty();
        for &root_sid in roots {
            let root = root_sid.0 as usize;
            if !self.is_parked(root) {
                return false;
            }
            let mut cur = root;
            loop {
                if out.len() >= expected {
                    return false;
                }
                out.push(SlotId(cur as u32));
                let link = if fast || !alive_get(&self.alive, cur) {
                    self.topo[cur]
                } else {
                    let Some((_, t)) = self.parked_exiting_backup.get(&cur) else {
                        return false;
                    };
                    *t
                };
                if link.first_child != TOPO_NONE {
                    let child = link.first_child as usize;
                    if !self.is_parked(child) {
                        return false;
                    }
                    cur = child;
                    continue;
                }
                if cur == root {
                    break;
                }
                if link.next_sibling != TOPO_NONE {
                    let sib = link.next_sibling as usize;
                    if !self.is_parked(sib) {
                        return false;
                    }
                    cur = sib;
                    continue;
                }
                let mut ascend = cur;
                let mut steps = 0usize;
                let next = loop {
                    if steps >= expected {
                        return false;
                    }
                    steps += 1;
                    let parent = if fast || !alive_get(&self.alive, ascend) {
                        self.slots[ascend].parent()
                    } else {
                        self.parked_exiting_backup.get(&ascend).and_then(|(n, _)| n.parent())
                    };
                    let Some(p) = parent else {
                        return false;
                    };
                    if p == root {
                        break None;
                    }
                    if !self.is_parked(p) {
                        return false;
                    }
                    let plink = if fast || !alive_get(&self.alive, p) {
                        self.topo[p]
                    } else {
                        let Some((_, t)) = self.parked_exiting_backup.get(&p) else {
                            return false;
                        };
                        *t
                    };
                    if plink.next_sibling != TOPO_NONE {
                        let sib = plink.next_sibling as usize;
                        if !self.is_parked(sib) {
                            return false;
                        }
                        break Some(sib);
                    }
                    ascend = p;
                };
                match next {
                    Some(n) => cur = n,
                    None => break,
                }
            }
        }
        out.len() == expected
    }

    /// Collects up to `expected` slots reachable in DFS pre-order from `roots` across parked slots
    /// and `overwritten` (pre-displacement `(Node, SlotTopo)` entries from `CommitUndo`), so
    /// evicting a partially adopted parked subtree never orphans its descendants.
    #[doc(hidden)]
    pub fn collect_parked_slots_with_overwritten(
        &self,
        roots: &[SlotId],
        expected: usize,
        overwritten: &[(NodeSlot, Node, SlotTopo)],
        out: &mut Vec<SlotId>,
    ) {
        out.clear();
        if roots.is_empty() || expected == 0 {
            return;
        }
        if overwritten.is_empty() && self.collect_parked_slots(roots, expected, out) {
            return;
        }
        out.clear();
        if out.capacity() < expected {
            out.reserve(expected);
        }
        let lookup = |s: NodeSlot| -> Option<(&Node, SlotTopo)> {
            if self.is_parked(s) {
                if self.is_alive(s) {
                    self.parked_exiting_backup.get(&s).map(|(n, t)| (n, *t))
                } else {
                    Some((&self.slots[s], self.topo[s]))
                }
            } else {
                overwritten.iter().find(|(os, _, _)| *os == s).map(|(_, n, t)| (n, *t))
            }
        };
        for &root_sid in roots {
            let root = root_sid.0 as usize;
            if lookup(root).is_none() {
                continue;
            }
            let mut cur = root;
            loop {
                if out.len() >= expected {
                    return;
                }
                let Some((_, link)) = lookup(cur) else {
                    break;
                };
                out.push(SlotId(cur as u32));
                if link.first_child != TOPO_NONE {
                    let child = link.first_child as usize;
                    if lookup(child).is_some() {
                        cur = child;
                        continue;
                    }
                }
                if cur == root {
                    break;
                }
                if link.next_sibling != TOPO_NONE {
                    let sib = link.next_sibling as usize;
                    if lookup(sib).is_some() {
                        cur = sib;
                        continue;
                    }
                }
                let mut ascend = cur;
                let mut steps = 0usize;
                let next = loop {
                    if steps >= expected {
                        break None;
                    }
                    steps += 1;
                    let Some(p) = lookup(ascend).and_then(|(n, _)| n.parent()) else {
                        break None;
                    };
                    if p == root {
                        break None;
                    }
                    let Some((_, plink)) = lookup(p) else {
                        break None;
                    };
                    if plink.next_sibling != TOPO_NONE {
                        let sib = plink.next_sibling as usize;
                        if lookup(sib).is_some() {
                            break Some(sib);
                        }
                    }
                    ascend = p;
                };
                match next {
                    Some(n) => cur = n,
                    None => break,
                }
            }
        }
    }

    /// Collects up to `expected` live present slots reachable in DFS pre-order from `roots` into
    /// `out` (used when retiring `parked_ids` for an entry spliced back into the live tree).
    #[doc(hidden)]
    pub fn collect_live_roots_preorder(
        &self,
        roots: &[SlotId],
        expected: usize,
        out: &mut Vec<SlotId>,
    ) {
        out.clear();
        if roots.is_empty() || expected == 0 {
            return;
        }
        if out.capacity() < expected {
            out.reserve(expected);
        }
        for &r in roots {
            let rs = r.0 as usize;
            if !self.is_present(rs) {
                continue;
            }
            for s in self.walk_present_from(rs) {
                if out.len() >= expected {
                    return;
                }
                out.push(SlotId(s as u32));
            }
        }
    }

    /// Verifies parked intrusive [`SlotTopo`] links, root parent clearance, `parked_count`, and
    /// `parked_exiting_backup` consistency after `commit_parked` finishes.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn debug_verify_parked_topo(&self) {
        if self.parked_count == 0 {
            assert!(
                self.parked_bits.iter().all(|&w| w == 0),
                "parked_bits non-zero when parked_count == 0"
            );
            assert!(
                self.parked_exiting_backup.is_empty(),
                "orphan parked_exiting_backup when parked_count == 0"
            );
            return;
        }
        let n = self.slots.len();
        let expected_words = n.div_ceil(64);
        assert!(self.parked_bits.len() <= expected_words, "parked_bits/slots len mismatch");
        let rem = n & 63;
        if rem != 0
            && self.parked_bits.len() == expected_words
            && let Some(&last) = self.parked_bits.last()
        {
            assert_eq!(last >> rem, 0, "parked_bits tail padding bits non-zero");
        }
        let pop: usize = self.parked_bits.iter().map(|w| w.count_ones() as usize).sum();
        assert_eq!(pop, self.parked_count, "parked_count != parked_bits popcount");
        let mut child_seen = vec![false; n];
        let mut backup_seen = 0usize;
        for i in 0..n {
            if !self.is_parked(i) {
                continue;
            }
            let (pnode, plink) = if self.is_alive(i) {
                assert!(self.slots[i].geom_flags.is_exiting(), "parked+alive slot {i} must be exiting");
                backup_seen += 1;
                let (pn, pt) = self
                    .parked_exiting_backup
                    .get(&i)
                    .expect("parked+alive slot missing backup");
                (pn, *pt)
            } else {
                (&self.slots[i], self.topo[i])
            };
            if let Some(p) = pnode.parent() {
                assert!(p < n && p != i && self.is_parked(p), "parked slot {i} invalid/unparked parent {p}");
            } else {
                assert_eq!(plink.prev_sibling, TOPO_NONE, "parked root {i} prev_sibling");
                assert_eq!(plink.next_sibling, TOPO_NONE, "parked root {i} next_sibling");
            }
            let empty_ends = (plink.first_child == TOPO_NONE) == (plink.last_child == TOPO_NONE);
            assert!(empty_ends, "parked slot {i} first_child/last_child mismatch");
            let (mut prev, mut cur) = (TOPO_NONE, decode(plink.first_child));
            while let Some(c) = cur {
                assert!(c < n && self.is_parked(c), "parked slot {i} OOB/unparked child {c}");
                let (cnode, clink) = if self.is_alive(c) {
                    let (cn, ct) = self
                        .parked_exiting_backup
                        .get(&c)
                        .expect("parked+alive child missing backup");
                    (cn, *ct)
                } else {
                    (&self.slots[c], self.topo[c])
                };
                assert_eq!(cnode.parent(), Some(i), "parked child {c} parent mismatch");
                assert_eq!(clink.prev_sibling, prev, "parked child {c} prev_sibling mismatch");
                assert!(!child_seen[c], "parked slot {c} duplicate child");
                child_seen[c] = true;
                prev = c as u32;
                cur = decode(clink.next_sibling);
            }
            assert_eq!(prev, plink.last_child, "parked slot {i} last_child mismatch");
        }
        assert_eq!(
            backup_seen,
            self.parked_exiting_backup.len(),
            "orphan entry in parked_exiting_backup"
        );
        for i in 0..n {
            if self.is_parked(i) && self.parked_node(i).parent().is_some() {
                assert!(child_seen[i], "parked non-root {i} unlinked from parent");
            }
        }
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
        undo.saved_implicit_static_count = self.implicit_static_count;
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

    /// Shrinks or drops lazy parked-slot storage (`parked_bits` drops to 0 when no slot is parked).
    pub(crate) fn shrink_parked_storage(&mut self) {
        if self.parked_count == 0 {
            if self.parked_bits.capacity() > 0 {
                self.parked_bits = Vec::new();
            }
            if self.parked_exiting_backup.capacity() > 0 {
                self.parked_exiting_backup = HashMap::default();
            }
        } else {
            crate::runtime::rest::shrink_vec(&mut self.parked_bits, 8);
            if self.parked_exiting_backup.is_empty() {
                if self.parked_exiting_backup.capacity() > 0 {
                    self.parked_exiting_backup = HashMap::default();
                }
            } else {
                crate::runtime::rest::shrink_map(&mut self.parked_exiting_backup, 8);
            }
        }
    }

    /// Shrinks private backing slot vectors during idle rest.
    pub(crate) fn shrink_slot_storage(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.slots, 64);
        crate::runtime::rest::shrink_vec(&mut self.alive, 8);
        crate::runtime::rest::shrink_vec(&mut self.exiting_slots, 16);
        self.shrink_parked_storage();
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
            parked_bits: std::mem::take(&mut self.parked_bits),
            parked_exiting_backup: std::mem::take(&mut self.parked_exiting_backup),
            exiting_slots: std::mem::take(&mut self.exiting_slots),
            topo: std::mem::replace(&mut self.topo, next_topo),
            topo_was_synced: self.topo_gen == self.nodes_gen,
            root_slot: std::mem::replace(&mut self.root_slot, (n > 0).then_some(0)),
            app_root: std::mem::replace(&mut self.app_root, 0),
            live_count: std::mem::replace(&mut self.live_count, n),
            present_count: std::mem::replace(&mut self.present_count, n),
            parked_count: std::mem::replace(&mut self.parked_count, 0),
            implicit_static_count: std::mem::replace(&mut self.implicit_static_count, 0),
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
        self.parked_bits = saved.parked_bits;
        self.parked_exiting_backup = saved.parked_exiting_backup;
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
        self.parked_count = saved.parked_count;
        self.implicit_static_count = saved.implicit_static_count;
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
                let old_id = if alive_get(&self.alive, s) { self.slots[s].id } else { NodeId(0) };
                self.record_built_id_change(s, old_id, NodeId(0), None);
            }
        }
        self.slots.truncate(len);
        self.alive.truncate(len.div_ceil(64));
        mask_tail_bits(&mut self.alive, len);
        if !self.parked_bits.is_empty() {
            self.parked_bits.truncate(len.div_ceil(64));
            mask_tail_bits(&mut self.parked_bits, len);
            self.parked_count = self.parked_bits.iter().map(|w| w.count_ones() as usize).sum();
        }
        if !self.parked_exiting_backup.is_empty() {
            let alive = &self.alive;
            let parked = &self.parked_bits;
            self.parked_exiting_backup
                .retain(|&s, _| s < len && alive_get(alive, s) && alive_get(parked, s));
        }
        self.root_origins.truncate(len);
        self.topo.truncate(len);
        self.exiting_slots.retain(|&s| s < len && alive_get(&self.alive, s));
        self.live_count = self.alive.iter().map(|w| w.count_ones() as usize).sum();
        self.present_count = self.live_count.saturating_sub(self.exiting_slots.len());
        self.implicit_static_count = self.iter_present_nodes().filter(|n| n.flags.has(super::NodeFlags::IMPLICIT_STATIC)).count();
        self.implicit_unpresented_slots.retain(|&s| (s as usize) < len && alive_get(&self.alive, s as usize));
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
                let old_id = if alive_get(&self.alive, s) { self.slots[s].id } else { NodeId(0) };
                self.record_built_id_change(s, old_id, NodeId(0), None);
            }
        }
        self.slots.clear();
        self.alive.clear();
        self.parked_bits.clear();
        self.parked_exiting_backup.clear();
        self.exiting_slots.clear();
        self.root_origins.clear();
        self.topo.clear();
        self.root_slot = None;
        self.app_root = 0;
        self.live_count = 0;
        self.present_count = 0;
        self.parked_count = 0;
        self.implicit_static_count = 0;
        self.implicit_unpresented_gen = u64::MAX;
        self.implicit_all_unpresented = false;
        self.implicit_materialized = false;
        self.implicit_unpresented_slots.clear();
        self.topo_needs_rebuild = true;
        self.nodes_replaced();
    }

    /// Test-only helper swapping two slots in `slots` (plus `alive` bits and `root_origins`).
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn swap_slots_for_test(&mut self, a: NodeSlot, b: NodeSlot) {
        if a != b {
            let old_a = if alive_get(&self.alive, a) { self.slots[a].id } else { NodeId(0) };
            let old_b = if alive_get(&self.alive, b) { self.slots[b].id } else { NodeId(0) };
            self.record_built_id_change(a, old_a, old_b, None);
            self.record_built_id_change(b, old_b, old_a, None);
        }
        self.slots.swap(a, b);
        let aa = alive_get(&self.alive, a);
        let ab = alive_get(&self.alive, b);
        alive_set(&mut self.alive, a, ab);
        alive_set(&mut self.alive, b, aa);
        if a != b && self.parked_count != 0 {
            let pa = alive_get(&self.parked_bits, a);
            let pb = alive_get(&self.parked_bits, b);
            if pa != pb {
                set_parked_bit(&mut self.parked_bits, a, pb);
                set_parked_bit(&mut self.parked_bits, b, pa);
            }
            if !self.parked_exiting_backup.is_empty() {
                let ba = self.parked_exiting_backup.remove(&a);
                let bb = self.parked_exiting_backup.remove(&b);
                if let Some(v) = ba {
                    self.parked_exiting_backup.insert(b, v);
                }
                if let Some(v) = bb {
                    self.parked_exiting_backup.insert(a, v);
                }
            }
        }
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
            if self.slots[slot].flags.has(super::NodeFlags::IMPLICIT_STATIC) {
                self.implicit_static_count += 1;
            }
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
            if self.slots[slot].flags.has(super::NodeFlags::IMPLICIT_STATIC) {
                self.slots[slot].flags.set(super::NodeFlags::IMPLICIT_STATIC, false);
                self.implicit_static_count -= 1;
            }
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
