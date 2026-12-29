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

/// Cap on accumulated dirty topology slots per paint epoch before falling back to a full
/// `cur_topo` slice copy in [`sync_cur_topo`].
const MAX_PENDING_TOPO_SLOTS: usize = 4096;

/// One contiguous chain of commit generations `from_gen -> to_gen` whose topology-mutating slots
/// were accumulated into `slots` (zero-capacity until a topology-changing commit runs).
#[derive(Default)]
struct TopoDeltaEpoch {
    from_gen: u64,
    to_gen: u64,
    cap: usize,
    valid: bool,
    slots: Vec<u32>,
}

impl TopoDeltaEpoch {
    #[inline]
    fn clear(&mut self) {
        self.valid = false;
        self.slots.clear();
        if self.slots.capacity() > 256 {
            self.slots.shrink_to(64);
        }
    }

    #[inline]
    fn extend_from_delta(&mut self, delta: &CommitDelta, added: usize) -> bool {
        let Some(next_len) = self.slots.len().checked_add(added) else {
            return false;
        };
        if next_len > MAX_PENDING_TOPO_SLOTS {
            return false;
        }
        self.slots.reserve(added);
        for &slot in delta
            .inserted
            .iter()
            .chain(&delta.removed)
            .chain(&delta.topo_changed)
            .chain(&delta.parked)
            .chain(&delta.unparked)
        {
            let Ok(su) = u32::try_from(slot) else {
                return false;
            };
            self.slots.push(su);
        }
        true
    }
}

/// Two-epoch ring (`prev`, `cur`) of accumulated topology-mutating slots covering the
/// `N-2 -> N-1 -> N` `cur_topo` / `prev_topo` swap in `keep_swap`.
#[derive(Default)]
pub(super) struct PendingTopo {
    prev: TopoDeltaEpoch,
    cur: TopoDeltaEpoch,
    #[cfg(test)]
    pub(super) last_patched: bool,
}

impl PendingTopo {
    #[inline]
    pub(super) fn clear(&mut self) {
        self.prev.clear();
        self.cur.clear();
    }

    #[inline]
    pub(super) fn on_identity_gen(&mut self, before_gen: u64, after_gen: u64) {
        for epoch in [&mut self.prev, &mut self.cur] {
            if epoch.valid {
                if epoch.from_gen == before_gen {
                    epoch.from_gen = after_gen;
                }
                if epoch.to_gen == before_gen {
                    epoch.to_gen = after_gen;
                }
            }
        }
    }

    #[inline]
    fn record(
        &mut self,
        prev_gen: u64,
        cur_gen: u64,
        slot_cap: usize,
        delta: &CommitDelta,
        topo_unchanged: bool,
    ) {
        if prev_gen == cur_gen {
            if !topo_unchanged {
                self.clear();
            }
            return;
        }
        let added = if topo_unchanged {
            0
        } else {
            delta.inserted.len()
                + delta.removed.len()
                + delta.topo_changed.len()
                + delta.parked.len()
                + delta.unparked.len()
        };
        if self.cur.valid && self.cur.to_gen == prev_gen {
            if added > 0 && !self.cur.extend_from_delta(delta, added) {
                self.clear();
                return;
            }
            self.cur.to_gen = cur_gen;
            self.cur.cap = slot_cap;
            return;
        }
        if !(self.prev.valid && !self.cur.valid && self.prev.to_gen == prev_gen) {
            self.prev.clear();
        }
        self.cur.clear();
        if added > 0 && !self.cur.extend_from_delta(delta, added) {
            self.clear();
            return;
        }
        self.cur.from_gen = prev_gen;
        self.cur.to_gen = cur_gen;
        self.cur.cap = slot_cap;
        self.cur.valid = true;
    }

    #[inline]
    fn try_patch(
        &self,
        cur_topo: &mut Vec<SlotTopo>,
        src: &[SlotTopo],
        cap: usize,
        base_gen: u64,
        nodes_gen: u64,
    ) -> bool {
        let (a, b): (&[u32], &[u32]) = if self.cur.valid
            && self.cur.from_gen == base_gen
            && self.cur.to_gen == nodes_gen
            && self.cur.cap == cap
        {
            (&self.cur.slots, &[])
        } else if self.prev.valid
            && self.prev.from_gen == base_gen
            && self.prev.to_gen == nodes_gen
            && self.prev.cap == cap
        {
            (&self.prev.slots, &[])
        } else if self.prev.valid
            && self.cur.valid
            && self.prev.from_gen == base_gen
            && self.prev.to_gen == self.cur.from_gen
            && self.cur.to_gen == nodes_gen
            && self.cur.cap == cap
        {
            (&self.prev.slots, &self.cur.slots)
        } else {
            return false;
        };
        let total = a.len().saturating_add(b.len());
        if total == 0 {
            if cur_topo.len() != cap {
                return false;
            }
            debug_assert_eq!(
                cur_topo.as_slice(),
                src,
                "paint keep: unchanged cur_topo diverged from tree.topo()",
            );
            return true;
        }
        if total > MAX_PENDING_TOPO_SLOTS || (cap > 64 && total > cap / 4) {
            return false;
        }
        resize_topo_buf(cur_topo, cap);
        for &slot in a.iter().chain(b) {
            let idx = slot as usize;
            if idx < cap {
                cur_topo[idx] = src[idx];
            }
        }
        debug_assert_eq!(
            cur_topo.as_slice(),
            src,
            "paint keep: patched cur_topo diverged from tree.topo()",
        );
        true
    }

    #[inline]
    fn advance_after_paint(&mut self, prev_topo_gen: Option<u64>, nodes_gen: u64) {
        if self.cur.valid {
            if prev_topo_gen == Some(self.cur.from_gen) && self.cur.to_gen == nodes_gen {
                std::mem::swap(&mut self.prev, &mut self.cur);
                self.cur.clear();
            } else {
                self.clear();
            }
        } else if !(self.prev.valid
            && prev_topo_gen == Some(self.prev.from_gen)
            && self.prev.to_gen == nodes_gen)
        {
            self.prev.clear();
        }
    }
}

#[inline]
fn resize_topo_buf(cur_topo: &mut Vec<SlotTopo>, cap: usize) {
    if cur_topo.len() < cap {
        reserve_twin_headroom(cur_topo, cap, 64);
        cur_topo.resize(cap, SlotTopo::EMPTY);
    } else if cur_topo.len() > cap {
        cur_topo.truncate(cap);
    }
}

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
    ///
    /// Callers must invoke this after `retire_removed_nodes_cold` (and any exiting re-insertion or
    /// compaction) so `delta`, `cur_gen`, and `slot_cap` match the final `TreeState` observed in
    /// `keep_end`'s `sync_cur_topo`.
    #[inline]
    #[doc(hidden)] pub fn note_commit_delta(
        &mut self,
        prev_gen: u64,
        cur_gen: u64,
        slot_cap: usize,
        delta: &CommitDelta,
        text_fill_gen: u64,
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
            st.epoch_after_apply = super::super::state::current_epoch();
            st.text_fill_gen_after_apply = text_fill_gen;
        } else {
            // Keep `pending_topo` intact so `record` below can chain across a two-frame swap.
            self.same_topo.valid = false;
            self.same_topo.clean_spans.clear();
        }
        self.pending_topo.record(prev_gen, cur_gen, slot_cap, delta, topo_unchanged);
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

    /// True when `i`'s `len`-node subtree occupies contiguous dense pre-order slots `i..i + len`
    /// in the current frame.
    #[inline(always)]
    pub(in crate::runtime::paint) fn cur_subtree_dense(&self, i: usize, len: usize) -> bool {
        len <= 1 || self.cur_dense_preorder || self.cur_dense_sub.get(i).copied().unwrap_or(false)
    }

    /// True when `o`'s `len`-node subtree occupied contiguous dense pre-order slots `o..o + len`
    /// in the previous frame.
    #[inline(always)]
    pub(super) fn prev_subtree_dense(&self, o: usize, len: usize) -> bool {
        len <= 1 || self.prev_dense_preorder || self.prev_dense_sub.get(o).copied().unwrap_or(false)
    }

    /// True when a `len`-node subtree is guaranteed contiguous in both current (`i..i + len`) and
    /// previous (`o..o + len`) frames.
    #[inline(always)]
    pub(super) fn subtrees_dense_preorder(&self, i: usize, o: usize, len: usize) -> bool {
        len <= 1
            || (self.cur_subtree_dense(i, len)
                && self.prev_subtree_dense(o, len)
                && i.checked_add(len).is_some_and(|e| e <= self.subtree_len.len())
                && o.checked_add(len).is_some_and(|e| e <= self.prev.len()))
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
pub(super) fn compute_subtree_lens(
    tree: &TreeState,
    out: &mut Vec<u32>,
    dense_sub: &mut super::super::state::BitVec,
) -> bool {
    let cap = tree.slot_cap();
    out.clear();
    reserve_twin_headroom(out, cap, 64);
    out.resize(cap, 0);
    dense_sub.clear();
    let topo_synced = tree.topo_is_synced();
    let (mut dense, mut expected) = (true, cap);
    let (mut prev_visited, mut prev_present, mut run_len) = (usize::MAX, false, 0usize);
    let mut rev = helpers::RevAllSlots::new(tree);
    let backfill_tail = |expected: usize, out: &[u32], dense_sub: &mut super::super::state::BitVec| {
        dense_sub.clear_and_resize(cap);
        let (mut bp, mut b_present, mut br) = (usize::MAX, false, 0usize);
        for s in (expected..cap).rev() {
            if out[s] > 0 {
                let sp = tree.is_present(s);
                br = if bp == s + 1 && b_present == sp { br + 1 } else { 1 };
                bp = s;
                b_present = sp;
                if out[s] > 1 && br >= out[s] as usize {
                    dense_sub.set(s, true);
                }
            } else {
                bp = usize::MAX;
                br = 0;
            }
        }
    };
    while let Some(i) = rev.next(tree) {
        if expected == 0 || i != expected - 1 {
            if dense {
                dense = false;
                if topo_synced {
                    backfill_tail(expected, out, dense_sub);
                }
            }
        } else {
            expected -= 1;
        }
        let is_present = tree.is_present(i);
        run_len = if prev_visited == i + 1 && prev_present == is_present { run_len + 1 } else { 1 };
        prev_visited = i;
        prev_present = is_present;
        let len = out[i].saturating_add(1);
        out[i] = len;
        if !dense && topo_synced && len > 1 && run_len >= len as usize {
            dense_sub.set(i, true);
        }
        if let Some(p) = tree.parent_of(i)
            && p < cap
            && p != i
            && is_present == tree.is_present(p)
        {
            out[p] = out[p].saturating_add(len);
        }
    }
    let all_dense = dense && expected == 0;
    if all_dense {
        dense_sub.clear();
    } else if dense && topo_synced {
        backfill_tail(expected, out, dense_sub);
    }
    all_dense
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

/// Refreshes `k.cur_topo` from `tree.topo()` only when synchronized and out of date, patching in
/// `O(|delta|)` when `k.cur_topo_gen` matches the exact base generation of accumulated
/// `note_commit_delta` topology epochs, or falling back to a full copy / clearing when stale.
#[inline]
pub(super) fn sync_cur_topo(k: &mut PaintKeep, tree: &TreeState, nodes_gen: u64) {
    #[cfg(test)]
    {
        k.pending_topo.last_patched = false;
    }
    if !tree.topo_is_synced() {
        k.cur_topo.clear();
        k.cur_topo_gen = None;
        k.pending_topo.clear();
        return;
    }
    let src = tree.topo();
    let parked_gen = tree.parked_topo_gen();
    if k.cur_topo_gen == Some(nodes_gen)
        && k.cur_topo_parked_gen == parked_gen
        && k.cur_topo.len() == src.len()
    {
        k.pending_topo.advance_after_paint(k.prev_topo_gen, nodes_gen);
        return;
    }
    let cap = tree.slot_cap();
    if src.len() == cap
        && k.cur_topo_parked_gen == parked_gen
        && let Some(base_gen) = k.cur_topo_gen
        && k.pending_topo.try_patch(&mut k.cur_topo, src, cap, base_gen, nodes_gen)
    {
        k.cur_topo_gen = Some(nodes_gen);
        #[cfg(test)]
        {
            k.pending_topo.last_patched = true;
        }
        k.pending_topo.advance_after_paint(k.prev_topo_gen, nodes_gen);
        return;
    }
    k.cur_topo.clear();
    reserve_twin_headroom(&mut k.cur_topo, src.len(), 64);
    k.cur_topo.extend_from_slice(src);
    k.cur_topo_gen = Some(nodes_gen);
    k.cur_topo_parked_gen = parked_gen;
    k.pending_topo.advance_after_paint(k.prev_topo_gen, nodes_gen);
}

/// Patches `cur_topo` in `O(|delta|)` for `delta.topo_changed ∪ delta.inserted ∪ delta.unparked`
/// and `delta.removed ∪ delta.parked`, resizing to `tree.slot_cap()` when needed so sparse commits
/// avoid copying `16 B × slot_cap`.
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
    resize_topo_buf(cur_topo, cap);
    for &slot in delta.removed.iter().chain(&delta.parked) {
        if slot < cap {
            cur_topo[slot] = SlotTopo::EMPTY;
        }
    }
    for &slot in delta
        .topo_changed
        .iter()
        .chain(&delta.inserted)
        .chain(&delta.unparked)
    {
        if slot < cap {
            cur_topo[slot] = src[slot];
        }
    }
    true
}
