//! Slot-keyed topology helpers for `PaintKeep` and `keep_scan`.
//!
//! Replaces flat pre-order `PaintRec::{up, end}` offset arithmetic and open-stack scans with
//! `SlotTopo`-backed subtree lengths, `O(1)` sibling-order checks, and stackless slot iteration.

#![forbid(unsafe_code)]

use crate::runtime::paint::helpers;
pub(super) use crate::runtime::paint::helpers::AllSlots;
use crate::runtime::types::{CommitDelta, SlotTopo, TOPO_NONE, TreeState};

use super::{
    NONE, PaintKeep, PaintRec, SCAN_CLEAN, SCAN_DYNAMIC_EXCL, SCAN_FITS, SCAN_KEEP,
    SCAN_LAYOUT_CAND, SCAN_LIFTED_EXCL, SCAN_MOVED, SCAN_RANGED, reserve_twin_headroom,
};

const _: () = assert!(TOPO_NONE == NONE);

pub(super) const FIT_MASK: u8 = SCAN_FITS | SCAN_RANGED | SCAN_LIFTED_EXCL | SCAN_DYNAMIC_EXCL;

impl PaintKeep {
    /// Records slots modified since the last recorded paint (`0`-cap until called).
    #[inline]
    #[doc(hidden)] pub fn note_dirty_slots(&mut self, dirty: &[usize], slot_cap: usize) {
        self.dirty_slots.clear_and_resize(slot_cap);
        for &slot in dirty {
            if slot < slot_cap {
                self.dirty_slots.set(slot, true);
            }
        }
        self.dirty_slots_valid = true;
    }

    /// Clears the pending dirty-slot bitset while retaining its word capacity.
    #[inline]
    #[doc(hidden)] pub fn clear_dirty_slots(&mut self) {
        self.dirty_slots.clear();
        self.dirty_slots_valid = false;
    }

    /// Records an incremental in-place commit delta ahead of the next paint (`EG2-PR8b`).
    #[inline]
    #[doc(hidden)] pub fn note_commit_delta(
        &mut self,
        prev_gen: u64,
        cur_gen: u64,
        slot_cap: usize,
        delta: &CommitDelta,
        _text_fill_gen: u64,
    ) {
        let topo_unchanged = delta.inserted.is_empty()
            && delta.removed.is_empty()
            && delta.topo_changed.is_empty()
            && delta.parked.is_empty()
            && delta.unparked.is_empty();
        if topo_unchanged {
            let prev_painted = self.cur_nodes_gen == Some(prev_gen);
            let st = &mut self.same_topo;
            if !prev_painted && st.valid && st.to_gen == prev_gen && st.len == slot_cap {
                st.to_gen = cur_gen;
            } else {
                (st.base_gen, st.to_gen, st.len, st.valid) = (prev_gen, cur_gen, slot_cap, true);
            }
            st.clean_spans.clear();
        } else {
            self.clear_same_id_topo();
        }
        let merge = self.dirty_slots_valid
            && self.dirty_slots.len() == slot_cap
            && self.cur_nodes_gen != Some(prev_gen);
        if !merge {
            self.dirty_slots.clear_and_resize(slot_cap);
        }
        for &slot in delta
            .inserted
            .iter()
            .chain(&delta.updated)
            .chain(&delta.removed)
            .chain(&delta.topo_changed)
            .chain(&delta.parked)
            .chain(&delta.unparked)
        {
            if slot < slot_cap {
                self.dirty_slots.set(slot, true);
            }
        }
        self.dirty_slots_valid = true;
    }

    /// True when both the current and previous frames occupy contiguous dense pre-order slots.
    #[inline(always)]
    pub(super) const fn both_dense_preorder(&self) -> bool {
        self.cur_dense_preorder && self.prev_dense_preorder
    }

    /// True when a `len`-node subtree is guaranteed contiguous in both current and previous frames.
    #[inline(always)]
    pub(super) const fn subtrees_dense_preorder(&self, len: usize) -> bool {
        len <= 1 || self.both_dense_preorder()
    }

    /// Whether any previously recorded `DotCycle` sits at or inside `o`'s recorded subtree.
    #[inline]
    #[doc(hidden)] pub fn has_prev_dot_cycle_in_subtree(&self, o: usize) -> bool {
        if self.prev_dot_cycles.is_empty() {
            return false;
        }
        if self.prev_dense_preorder {
            let Some(r) = self.prev.get(o) else { return false };
            return self.has_prev_dot_cycle_in(o, o.saturating_add(r.subtree_len as usize));
        }
        let max_steps = self.prev.len();
        self.prev_dot_cycles
            .iter()
            .any(|kd| prev_contains_descendant(&self.prev, o, kd.node, max_steps))
    }
}

#[inline]
fn prev_contains_descendant(
    prev: &[PaintRec],
    ancestor: usize,
    mut candidate: usize,
    max_steps: usize,
) -> bool {
    if ancestor >= prev.len() || candidate >= prev.len() {
        return false;
    }
    for _ in 0..max_steps {
        if candidate == ancestor {
            return true;
        }
        let p = prev[candidate].parent_slot;
        if p == NONE || p as usize == candidate || p as usize >= prev.len() {
            return false;
        }
        candidate = p as usize;
    }
    false
}

/// Computes inclusive same-band subtree node counts for every live slot (`1` = leaf, `0` = dead),
/// walking strictly child-before-parent via [`helpers::RevAllSlots`] with zero allocation.
/// Returns `true` iff all slots `0..slot_cap` were visited in strict reverse dense pre-order.
#[inline]
pub(super) fn compute_subtree_lens(tree: &TreeState, out: &mut Vec<u32>) -> bool {
    let cap = tree.slot_cap();
    out.clear();
    reserve_twin_headroom(out, cap, 64);
    out.resize(cap, 0);
    let (mut dense, mut expected) = (true, cap);
    let mut rev = helpers::RevAllSlots::new(tree);
    while let Some(i) = rev.next(tree) {
        if expected == 0 || i != expected - 1 {
            dense = false;
        } else {
            expected -= 1;
        }
        let len = out[i].saturating_add(1);
        out[i] = len;
        if let Some(p) = tree.parent_of(i)
            && p < cap
            && p != i
            && tree.is_present(i) == tree.is_present(p)
        {
            out[p] = out[p].saturating_add(len);
        }
    }
    dense && expected == 0
}

/// Returns `slot`'s previous direct sibling in the same presence band (skipping retained
/// exiting tail siblings when `slot` is present). Requires `tree.topo_is_synced()`.
#[inline]
fn prev_same_band_sibling(tree: &TreeState, slot: usize) -> Option<usize> {
    let present = tree.is_present(slot);
    let mut cur = tree.prev_sibling(slot);
    while let Some(s) = cur {
        if !(present && tree.is_exiting(s)) {
            return Some(s);
        }
        cur = tree.prev_sibling(s);
    }
    None
}

/// Returns `slot`'s next direct sibling in the same presence band (skipping retained
/// exiting tail siblings when `slot` is present). Requires `tree.topo_is_synced()`.
#[allow(dead_code)]
#[inline]
pub(super) fn next_same_band_sibling(tree: &TreeState, slot: usize) -> Option<usize> {
    let present = tree.is_present(slot);
    let mut cur = tree.next_sibling(slot);
    while let Some(s) = cur {
        if !(present && tree.is_exiting(s)) {
            return Some(s);
        }
        cur = tree.next_sibling(s);
    }
    None
}

/// Returns `true` iff `i`'s previous sibling in the same presence band maps via `old`
/// to `o`'s recorded previous sibling in `prev_topo` (or both are absent).
/// Catches sibling swaps (`[A, B] -> [B, A]`) and insertions (`[A] -> [X, A]`) in `O(1)`
/// without relying on pre-order slot offsets; fails closed when `prev_topo` is unavailable.
#[inline]
pub(super) fn same_prev_sibling(
    tree: &TreeState,
    prev_topo: &[SlotTopo],
    old: &[u32],
    i: usize,
    o: usize,
) -> bool {
    if !tree.topo_is_synced() {
        return false;
    }
    let Some(prev) = prev_topo.get(o) else {
        return false;
    };
    match prev_same_band_sibling(tree, i) {
        Some(s) => old
            .get(s)
            .copied()
            .is_some_and(|so| so != NONE && so == prev.prev_sibling),
        None => prev.prev_sibling == NONE,
    }
}

/// Returns `true` iff `rec`'s recorded parent slot matches `parent_old` (`NONE` for root).
#[inline(always)]
pub(super) const fn prev_same_parent(rec: PaintRec, parent_old: u32) -> bool {
    rec.parent_slot == parent_old
}

/// Updates one slot's `scan_flags` byte for a proven unchanged-epoch clean slot.
#[inline(always)]
pub(super) fn apply_slot_clean_flags(f: &mut u8) {
    let flags = *f;
    let mut next = flags & !SCAN_LAYOUT_CAND;
    if (flags & FIT_MASK) == SCAN_FITS {
        next |= SCAN_KEEP;
        if (flags & SCAN_LAYOUT_CAND) == 0 {
            next |= SCAN_LAYOUT_CAND;
            if (flags & SCAN_MOVED) == 0 {
                next |= SCAN_CLEAN;
            }
        }
    }
    *f = next;
}

/// Applies `default_own` and clean-slot flags to an arbitrary sequence of clean slots (`EG2-PR8b`).
#[allow(dead_code)]
#[inline]
pub(super) fn finish_clean_slots(
    k: &mut PaintKeep,
    slots: impl IntoIterator<Item = usize>,
    default_own: u64,
) {
    for i in slots {
        k.own_at[i] = default_own;
        apply_slot_clean_flags(&mut k.scan_flags[i]);
    }
}

/// Refreshes `k.cur_topo` from `tree.topo()` only when synchronized and out of date, or clears
/// `cur_topo` when `tree`'s topology sidecar is stale.
#[inline]
pub(super) fn sync_cur_topo(k: &mut PaintKeep, tree: &TreeState, nodes_gen: u64) {
    if !tree.topo_is_synced() {
        k.cur_topo.clear();
        k.cur_topo_gen = None;
        return;
    }
    let src = tree.topo();
    if k.cur_topo_gen == Some(nodes_gen) && k.cur_topo.len() == src.len() {
        return;
    }
    k.cur_topo.clear();
    reserve_twin_headroom(&mut k.cur_topo, src.len(), 64);
    k.cur_topo.extend_from_slice(src);
    k.cur_topo_gen = Some(nodes_gen);
}

/// Patches `cur_topo` in `O(|delta|)` for `delta.topo_changed ∪ delta.inserted ∪ delta.removed`,
/// resizing to `tree.slot_cap()` when needed so sparse commits avoid copying `16 B × slot_cap`.
/// Returns `true` when updated in place, or `false` to fall back to [`sync_cur_topo`].
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn patch_cur_topo(
    cur_topo: &mut Vec<SlotTopo>,
    tree: &TreeState,
    delta: &CommitDelta,
) -> bool {
    if !tree.topo_is_synced() {
        return false;
    }
    let cap = tree.slot_cap();
    let src = tree.topo();
    if src.len() != cap {
        return false;
    }
    if cur_topo.len() < cap {
        reserve_twin_headroom(cur_topo, cap, 64);
        cur_topo.resize(cap, SlotTopo::EMPTY);
    } else if cur_topo.len() > cap {
        cur_topo.truncate(cap);
    }
    for &slot in &delta.removed {
        if slot < cap {
            cur_topo[slot] = SlotTopo::EMPTY;
        }
    }
    for &slot in delta.topo_changed.iter().chain(&delta.inserted) {
        if slot < cap {
            cur_topo[slot] = src[slot];
        }
    }
    true
}
