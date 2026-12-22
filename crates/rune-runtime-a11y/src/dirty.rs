#![forbid(unsafe_code)]
//! Slot-keyed incremental dirty tracker driven by `A11yDeltaTracker` / `CommitDelta` for in-place
//! sparse `SlotId` `TreeState` commits, plus dense-DFS preorder index mapping.

use rune_runtime::runtime::memo_reuse::A11yDeltaTracker;
use rune_runtime::runtime::types::{CommitDelta, NodeSlot};

/// Sentinel used when a `NodeSlot` has no dense DFS position or no previous-frame `NodeSlot`.
pub(crate) const UNMAPPED: u32 = u32::MAX;

/// Borrowed bidirectional map between dense DFS preorder positions `0..dfs_len` and `NodeSlot`s
/// `0..slot_cap`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct DfsMap<'a> {
    pub(crate) dfs_to_slot: &'a [u32],
    pub(crate) slot_to_dfs: &'a [u32],
    pub(crate) identity: bool,
}

impl<'a> DfsMap<'a> {
    #[inline(always)]
    pub(crate) const fn new(dfs_to_slot: &'a [u32], slot_to_dfs: &'a [u32], identity: bool) -> Self {
        Self { dfs_to_slot, slot_to_dfs, identity }
    }

    #[inline(always)]
    pub(crate) const fn len(self) -> usize {
        self.dfs_to_slot.len()
    }

    #[inline(always)]
    pub(crate) const fn slot_cap(self) -> usize {
        self.slot_to_dfs.len()
    }

    #[inline(always)]
    pub(crate) fn slot(self, dfs: usize) -> usize {
        self.dfs_to_slot[dfs] as usize
    }

    #[inline(always)]
    pub(crate) fn dfs_of(self, slot: usize) -> Option<usize> {
        let raw = *self.slot_to_dfs.get(slot)?;
        (raw != UNMAPPED).then_some(raw as usize)
    }

    #[inline(always)]
    pub(crate) fn parent_dfs(self, parent_slot: Option<usize>) -> Option<usize> {
        parent_slot.and_then(|p| self.dfs_of(p))
    }
}

/// Reusable builder populating `dfs_to_slot` and `slot_to_dfs` in one pass with zero steady-state
/// heap allocations.
pub(crate) struct DfsMapBuilder<'a> {
    dfs_to_slot: &'a mut Vec<u32>,
    slot_to_dfs: &'a mut Vec<u32>,
    identity: bool,
}

impl<'a> DfsMapBuilder<'a> {
    #[inline]
    pub(crate) fn start(
        dfs_to_slot: &'a mut Vec<u32>,
        slot_to_dfs: &'a mut Vec<u32>,
        slot_cap: usize,
        live_len: usize,
    ) -> Self {
        dfs_to_slot.clear();
        dfs_to_slot.reserve(live_len);
        slot_to_dfs.clear();
        slot_to_dfs.resize(slot_cap, UNMAPPED);
        Self {
            dfs_to_slot,
            slot_to_dfs,
            identity: slot_cap == live_len,
        }
    }

    #[inline(always)]
    pub(crate) fn push(&mut self, slot: usize) {
        let d = self.dfs_to_slot.len() as u32;
        if slot as u32 != d {
            self.identity = false;
        }
        self.dfs_to_slot.push(slot as u32);
        if slot < self.slot_to_dfs.len() {
            self.slot_to_dfs[slot] = d;
        }
    }

    #[inline(always)]
    pub(crate) fn finish(self) -> bool {
        self.identity && self.dfs_to_slot.len() == self.slot_to_dfs.len()
    }
}

/// Reusable slot-keyed dirty tracker shared by desktop `WalkCache` and web `MirrorTreeCache`.
///
/// Callers populate it from an `A11yDeltaTracker` via [`Self::populate_from_tracker`] (or fold
/// individual deltas via [`Self::note_commit_delta`]) under in-place sparse `SlotId` commits where
/// surviving slots keep `old_slot == cur_slot` (`identity == true`).
#[derive(Default)]
#[doc(hidden)]
pub struct A11yDirtyTracker {
    dirty_slots: Vec<u64>,
    box_dirty_slots: Vec<u64>,
    local_xy_dirty_slots: Vec<u64>,
    cur_to_prev: Vec<u32>,
    shift_spans: Vec<(u32, u32, u32)>,
    claimed_old_ranges: Vec<(u32, u32)>,
    prev_ordered_covered: usize,
    prev_max_old_end: u32,
    prev_slots_ordered: bool,
    slot_cap: usize,
    identity: bool,
    all_clean: bool,
    all_box_clean: bool,
    all_local_xy_clean: bool,
    topo_dirty: bool,
    valid: bool,
}

impl A11yDirtyTracker {
    /// Marks the tracker invalid while retaining backing capacities for reuse.
    #[inline]
    pub(crate) fn invalidate(&mut self) {
        self.slot_cap = 0;
        self.identity = false;
        self.all_clean = false;
        self.all_box_clean = false;
        self.all_local_xy_clean = false;
        self.topo_dirty = true;
        self.valid = false;
        self.prev_ordered_covered = 0;
        self.prev_max_old_end = 0;
        self.prev_slots_ordered = false;
    }

    /// Marks every slot in `0..slot_cap` as cleanly mapped to itself in `O(1)` without touching
    /// backing bitsets.
    #[inline]
    pub(crate) fn populate_identity(
        &mut self,
        slot_cap: usize,
        box_clean: bool,
        local_xy_clean: bool,
    ) {
        self.slot_cap = slot_cap;
        self.identity = true;
        self.all_clean = true;
        self.all_box_clean = box_clean;
        self.all_local_xy_clean = local_xy_clean;
        self.topo_dirty = false;
        self.valid = true;
        self.prev_ordered_covered = slot_cap;
        self.prev_max_old_end = u32::try_from(slot_cap).unwrap_or(u32::MAX);
        self.prev_slots_ordered = true;
    }

    /// Populates dirty bitsets from the contiguous `prev_gen -> cur_gen` chain in `tracker`,
    /// seeding every slot in `0..prev_slot_cap` as clean (including box and local-xy flags).
    /// Invalidates (leaving `slot_cap = cur_slot_cap`) when the chain is absent or its final
    /// `slot_cap` does not match `cur_slot_cap`.
    #[inline]
    pub(crate) fn populate_from_tracker(
        &mut self,
        tracker: &A11yDeltaTracker,
        prev_gen: u64,
        cur_gen: u64,
        prev_slot_cap: usize,
        cur_slot_cap: usize,
    ) {
        self.populate_from_tracker_flags(
            tracker,
            prev_gen,
            cur_gen,
            prev_slot_cap,
            cur_slot_cap,
            true,
            true,
        );
    }

    /// Like [`Self::populate_from_tracker`], seeding the initial identity state with explicit
    /// `box_clean` and `local_xy_clean` flags.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn populate_from_tracker_flags(
        &mut self,
        tracker: &A11yDeltaTracker,
        prev_gen: u64,
        cur_gen: u64,
        prev_slot_cap: usize,
        cur_slot_cap: usize,
        box_clean: bool,
        local_xy_clean: bool,
    ) {
        if prev_gen == cur_gen {
            if prev_slot_cap == cur_slot_cap {
                self.populate_identity(cur_slot_cap, box_clean, local_xy_clean);
            } else {
                self.invalidate();
                self.slot_cap = cur_slot_cap;
            }
            return;
        }
        self.populate_identity(prev_slot_cap, box_clean, local_xy_clean);
        let ok = tracker.for_each_since(prev_gen, cur_gen, |e| {
            let extra_removed = &e.prune_inline[..usize::from(e.prune_inline_len)];
            self.note_commit_delta_inner(e.slot_cap, &e.delta, &e.box_dirty, &e.local_xy_dirty, extra_removed);
        });
        if !ok || self.slot_cap != cur_slot_cap {
            self.invalidate();
            self.slot_cap = cur_slot_cap;
        }
    }

    /// Folds an in-place `CommitDelta` (plus optional layout `box_dirty` / `local_xy_dirty` slot
    /// lists) into an already-valid identity tracker. Invalidates if the tracker is not valid or
    /// carries a non-identity dense remap.
    pub(crate) fn note_commit_delta(
        &mut self,
        slot_cap: usize,
        delta: &CommitDelta,
        box_dirty: &[NodeSlot],
        local_xy_dirty: &[NodeSlot],
    ) {
        self.note_commit_delta_inner(slot_cap, delta, box_dirty, local_xy_dirty, &[]);
    }

    fn note_commit_delta_inner(
        &mut self,
        slot_cap: usize,
        delta: &CommitDelta,
        box_dirty: &[NodeSlot],
        local_xy_dirty: &[NodeSlot],
        extra_removed: &[NodeSlot],
    ) {
        if !self.valid || !self.identity {
            self.invalidate();
            self.slot_cap = slot_cap;
            return;
        }
        if delta.is_empty()
            && extra_removed.is_empty()
            && box_dirty.is_empty()
            && local_xy_dirty.is_empty()
            && slot_cap == self.slot_cap
        {
            return;
        }
        let old_cap = self.slot_cap;
        let words = slot_cap.div_ceil(64);
        if self.all_clean {
            self.dirty_slots.clear();
            self.dirty_slots.resize(words, 0);
            self.box_dirty_slots.clear();
            self.box_dirty_slots
                .resize(words, if self.all_box_clean { 0 } else { !0u64 });
            self.local_xy_dirty_slots.clear();
            self.local_xy_dirty_slots
                .resize(words, if self.all_local_xy_clean { 0 } else { !0u64 });
            if slot_cap > old_cap {
                set_bit_range(&mut self.dirty_slots, old_cap, slot_cap);
                set_bit_range(&mut self.box_dirty_slots, old_cap, slot_cap);
                set_bit_range(&mut self.local_xy_dirty_slots, old_cap, slot_cap);
            }
            set_bit_range(&mut self.dirty_slots, slot_cap, words * 64);
            set_bit_range(&mut self.box_dirty_slots, slot_cap, words * 64);
            set_bit_range(&mut self.local_xy_dirty_slots, slot_cap, words * 64);
            self.all_clean = false;
            self.all_box_clean = false;
            self.all_local_xy_clean = false;
        } else {
            self.dirty_slots.resize(words, !0u64);
            self.box_dirty_slots.resize(words, !0u64);
            self.local_xy_dirty_slots.resize(words, !0u64);
            set_bit_range(&mut self.dirty_slots, slot_cap, words * 64);
            set_bit_range(&mut self.box_dirty_slots, slot_cap, words * 64);
            set_bit_range(&mut self.local_xy_dirty_slots, slot_cap, words * 64);
        }
        self.slot_cap = slot_cap;
        if slot_cap < old_cap {
            self.prev_slots_ordered = false;
            self.prev_ordered_covered = 0;
        }
        let max_old = self.prev_max_old_end as usize;
        for &s in delta
            .inserted
            .iter()
            .chain(&delta.updated)
            .chain(&delta.removed)
            .chain(extra_removed)
            .chain(&delta.topo_changed)
            .chain(&delta.parked)
            .chain(&delta.unparked)
        {
            if s < slot_cap {
                if set_bit(&mut self.dirty_slots, s) && self.prev_slots_ordered && s < max_old {
                    self.prev_ordered_covered = self.prev_ordered_covered.saturating_sub(1);
                }
                set_bit(&mut self.box_dirty_slots, s);
                set_bit(&mut self.local_xy_dirty_slots, s);
            }
        }
        for &s in box_dirty {
            if s < slot_cap {
                set_bit(&mut self.box_dirty_slots, s);
            }
        }
        for &s in local_xy_dirty {
            if s < slot_cap {
                set_bit(&mut self.local_xy_dirty_slots, s);
            }
        }
        if !delta.inserted.is_empty()
            || !delta.removed.is_empty()
            || !extra_removed.is_empty()
            || !delta.topo_changed.is_empty()
            || !delta.parked.is_empty()
            || !delta.unparked.is_empty()
        {
            self.topo_dirty = true;
        }
    }

    #[inline(always)]
    pub(crate) fn is_valid(&self) -> bool {
        self.valid
    }

    #[inline(always)]
    pub(crate) fn is_all_clean(&self) -> bool {
        self.valid && self.all_clean
    }

    #[inline(always)]
    pub(crate) fn slot_cap(&self) -> usize {
        self.slot_cap
    }

    #[inline(always)]
    pub(crate) fn is_identity(&self) -> bool {
        self.identity
    }

    #[inline(always)]
    pub(crate) fn is_topo_dirty(&self) -> bool {
        self.topo_dirty
    }

    #[inline(always)]
    pub(crate) fn is_clean(&self, slot: usize) -> bool {
        if !self.valid || slot >= self.slot_cap {
            return false;
        }
        self.all_clean || !get_bit(&self.dirty_slots, slot)
    }

    #[inline(always)]
    pub(crate) fn is_dirty(&self, slot: usize) -> bool {
        !self.is_clean(slot)
    }

    #[inline(always)]
    pub(crate) fn is_box_clean(&self, slot: usize) -> bool {
        if !self.valid || slot >= self.slot_cap {
            return false;
        }
        if self.all_clean {
            self.all_box_clean
        } else {
            !get_bit(&self.box_dirty_slots, slot)
        }
    }

    #[inline(always)]
    pub(crate) fn is_local_xy_clean(&self, slot: usize) -> bool {
        if !self.valid || slot >= self.slot_cap {
            return false;
        }
        if self.all_clean {
            self.all_local_xy_clean
        } else {
            !get_bit(&self.local_xy_dirty_slots, slot)
        }
    }

    /// Returns the previous walk's `NodeSlot` for a clean `cur_slot`, or `None` when dirty/unmapped.
    #[inline(always)]
    pub(crate) fn prev_slot(&self, cur_slot: usize) -> Option<usize> {
        if !self.is_clean(cur_slot) {
            return None;
        }
        if self.identity {
            Some(cur_slot)
        } else {
            let raw = *self.cur_to_prev.get(cur_slot)?;
            (raw != UNMAPPED).then_some(raw as usize)
        }
    }

    /// Returns `true` when every slot in `start_slot..start_slot + len` satisfies the requested
    /// cleanliness bits and maps contiguously to `old_start_slot..old_start_slot + len`.
    #[inline]
    pub(crate) fn range_maps_contiguously(
        &self,
        start_slot: usize,
        old_start_slot: usize,
        len: usize,
        require_box: bool,
        require_local_xy: bool,
    ) -> bool {
        if len == 0 {
            return true;
        }
        let Some(end_slot) = start_slot.checked_add(len) else {
            return false;
        };
        if !self.valid || end_slot > self.slot_cap {
            return false;
        }
        if self.all_clean && self.identity {
            return start_slot == old_start_slot
                && (!require_box || self.all_box_clean)
                && (!require_local_xy || self.all_local_xy_clean);
        }
        if self.identity {
            if start_slot != old_start_slot {
                return false;
            }
        } else {
            let idx = self
                .shift_spans
                .partition_point(|&(ns, _, l)| (ns as usize).saturating_add(l as usize) <= start_slot);
            let Some(&(ns, os, l)) = self.shift_spans.get(idx) else {
                return false;
            };
            let ns = ns as usize;
            let ne = ns.saturating_add(l as usize);
            if start_slot < ns || end_slot > ne || (os as usize) + (start_slot - ns) != old_start_slot
            {
                return false;
            }
        }
        if require_box && !range_bits_clear(&self.box_dirty_slots, start_slot, end_slot) {
            return false;
        }
        if require_local_xy && !range_bits_clear(&self.local_xy_dirty_slots, start_slot, end_slot) {
            return false;
        }
        if !require_box && !require_local_xy && !range_bits_clear(&self.dirty_slots, start_slot, end_slot)
        {
            return false;
        }
        true
    }

    /// Lowest slot in `start_slot..max_end` whose cleanliness bit (and `box_dirty` when
    /// `require_box` is set) is clear under an identity mapping, or `max_end` when none exists.
    #[inline]
    pub(crate) fn first_clean_slot(
        &self,
        start_slot: usize,
        max_end: usize,
        require_box: bool,
    ) -> usize {
        let limit = max_end.min(self.slot_cap);
        if !self.valid || !self.identity || start_slot >= limit {
            return max_end;
        }
        if self.all_clean {
            return if !require_box || self.all_box_clean {
                start_slot
            } else {
                max_end
            };
        }
        let bits = if require_box {
            &self.box_dirty_slots
        } else {
            &self.dirty_slots
        };
        let w0 = start_slot >> 6;
        let w1 = (limit - 1) >> 6;
        for (i, &word) in bits[w0..=w1].iter().enumerate() {
            let wi = w0 + i;
            let mut clean = !word;
            if wi == w0 {
                clean &= !0u64 << (start_slot & 63);
            }
            if wi == w1 {
                clean &= !0u64 >> (63 - ((limit - 1) & 63));
            }
            if clean != 0 {
                return (wi << 6) + clean.trailing_zeros() as usize;
            }
        }
        max_end
    }

    /// Invokes `f` in ascending slot order for every dirty slot in `0..self.slot_cap` when valid
    /// and using the identity mapping.
    #[inline]
    pub(crate) fn for_each_dirty_slot(
        &self,
        require_box: bool,
        require_local_xy: bool,
        mut f: impl FnMut(usize),
    ) {
        if !self.valid || !self.identity || self.slot_cap == 0 {
            return;
        }
        if self.all_clean {
            let ok = (!require_box || self.all_box_clean)
                && (!require_local_xy || self.all_local_xy_clean);
            if !ok {
                for slot in 0..self.slot_cap {
                    f(slot);
                }
            }
            return;
        }
        let cap = self.slot_cap;
        let words = cap.div_ceil(64);
        for wi in 0..words {
            let mut w = self.dirty_slots[wi];
            if require_box {
                w |= self.box_dirty_slots[wi];
            }
            if require_local_xy {
                w |= self.local_xy_dirty_slots[wi];
            }
            let base = wi << 6;
            while w != 0 {
                let bit = w.trailing_zeros() as usize;
                w &= w - 1;
                let slot = base + bit;
                if slot >= cap {
                    return;
                }
                f(slot);
            }
        }
    }

    /// Exclusive upper bound `<= max_end` of the maximal clean, contiguously mapped slot run
    /// beginning at `start_slot`.
    #[inline]
    pub(crate) fn clean_run_end(
        &self,
        start_slot: usize,
        max_end: usize,
        require_box: bool,
        require_local_xy: bool,
    ) -> usize {
        let mut limit = max_end.min(self.slot_cap);
        if !self.valid || limit <= start_slot {
            return start_slot;
        }
        if self.all_clean && self.identity {
            let ok = (!require_box || self.all_box_clean)
                && (!require_local_xy || self.all_local_xy_clean);
            return if ok { limit } else { start_slot };
        }
        if !self.identity {
            let idx = self
                .shift_spans
                .partition_point(|&(ns, _, l)| (ns as usize).saturating_add(l as usize) <= start_slot);
            let Some(&(ns, _, l)) = self.shift_spans.get(idx) else {
                return start_slot;
            };
            let ns = ns as usize;
            if start_slot < ns {
                return start_slot;
            }
            limit = limit.min(ns.saturating_add(l as usize));
        }
        if require_box && require_local_xy {
            first_set_bit(
                &self.box_dirty_slots,
                Some(&self.local_xy_dirty_slots),
                start_slot,
                limit,
            )
        } else if require_box {
            first_set_bit(&self.box_dirty_slots, None, start_slot, limit)
        } else if require_local_xy {
            first_set_bit(&self.local_xy_dirty_slots, None, start_slot, limit)
        } else {
            first_set_bit(&self.dirty_slots, None, start_slot, limit)
        }
    }

    /// Whether at most `limit` previous slots in `0..prev_slot_cap` are left unclaimed by clean
    /// mappings, enabling linear gap scanning without building a `by_id` hash map.
    #[inline]
    pub(crate) fn can_scan_unclaimed_gaps(&self, prev_slot_cap: usize, limit: usize) -> bool {
        self.valid
            && !self.all_clean
            && self.prev_slots_ordered
            && (self.prev_max_old_end as usize) <= prev_slot_cap
            && prev_slot_cap.saturating_sub(self.prev_ordered_covered) <= limit
    }

    /// Invokes `f` for each unclaimed previous `NodeSlot` in `0..prev_slot_cap`, returning the
    /// first `Some` result.
    #[inline]
    pub(crate) fn find_unclaimed_old(
        &self,
        prev_slot_cap: usize,
        mut f: impl FnMut(usize) -> Option<usize>,
    ) -> Option<usize> {
        if !self.valid || !self.prev_slots_ordered || self.all_clean {
            return None;
        }
        if self.identity {
            let shared = prev_slot_cap.min(self.slot_cap);
            for (wi, &word) in self.dirty_slots.iter().enumerate() {
                let base = wi << 6;
                if base >= shared {
                    break;
                }
                let mut w = word;
                while w != 0 {
                    let bit = w.trailing_zeros() as usize;
                    w &= w - 1;
                    let slot = base + bit;
                    if slot >= shared {
                        break;
                    }
                    if let Some(hit) = f(slot) {
                        return Some(hit);
                    }
                }
            }
            for slot in shared..prev_slot_cap {
                if let Some(hit) = f(slot) {
                    return Some(hit);
                }
            }
            return None;
        }
        let mut pos = 0usize;
        for &(os, oe) in &self.claimed_old_ranges {
            let os = (os as usize).min(prev_slot_cap);
            for slot in pos..os {
                if let Some(hit) = f(slot) {
                    return Some(hit);
                }
            }
            pos = pos.max((oe as usize).min(prev_slot_cap));
        }
        for slot in pos..prev_slot_cap {
            if let Some(hit) = f(slot) {
                return Some(hit);
            }
        }
        None
    }

    /// Heap capacity in bytes across all backing vectors.
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        let b = |cap: usize, sz: usize| cap.saturating_mul(sz);
        b(self.dirty_slots.capacity(), std::mem::size_of::<u64>())
            + b(self.box_dirty_slots.capacity(), std::mem::size_of::<u64>())
            + b(self.local_xy_dirty_slots.capacity(), std::mem::size_of::<u64>())
            + b(self.cur_to_prev.capacity(), std::mem::size_of::<u32>())
            + b(self.shift_spans.capacity(), std::mem::size_of::<(u32, u32, u32)>())
            + b(self.claimed_old_ranges.capacity(), std::mem::size_of::<(u32, u32)>())
    }

    /// Clears and shrinks backing buffers above `max_slot_cap` (pass `0` on `rest()`).
    #[inline]
    pub(crate) fn clear_and_cap(&mut self, max_slot_cap: usize) {
        fn trim<T>(v: &mut Vec<T>, max_cap: usize) {
            v.clear();
            if v.capacity() > max_cap {
                v.shrink_to(max_cap);
            }
        }
        self.invalidate();
        let max_words = max_slot_cap.div_ceil(64);
        trim(&mut self.dirty_slots, max_words);
        trim(&mut self.box_dirty_slots, max_words);
        trim(&mut self.local_xy_dirty_slots, max_words);
        trim(&mut self.cur_to_prev, max_slot_cap);
        let span_cap = max_slot_cap.min(64);
        trim(&mut self.shift_spans, span_cap);
        trim(&mut self.claimed_old_ranges, span_cap);
    }
}

#[inline(always)]
fn get_bit(bits: &[u64], idx: usize) -> bool {
    (bits[idx >> 6] & (1u64 << (idx & 63))) != 0
}

#[inline(always)]
fn set_bit(bits: &mut [u64], idx: usize) -> bool {
    let w = &mut bits[idx >> 6];
    let mask = 1u64 << (idx & 63);
    let was_clear = (*w & mask) == 0;
    *w |= mask;
    was_clear
}

#[inline]
fn set_bit_range(bits: &mut [u64], lo: usize, hi: usize) {
    if lo >= hi {
        return;
    }
    let w0 = lo >> 6;
    let w1 = (hi - 1) >> 6;
    let lo_mask = !0u64 << (lo & 63);
    let hi_mask = !0u64 >> (63 - ((hi - 1) & 63));
    if w0 == w1 {
        bits[w0] |= lo_mask & hi_mask;
    } else {
        bits[w0] |= lo_mask;
        for w in &mut bits[w0 + 1..w1] {
            *w = !0u64;
        }
        bits[w1] |= hi_mask;
    }
}

#[inline]
fn range_bits_clear(bits: &[u64], lo: usize, hi: usize) -> bool {
    if lo >= hi {
        return true;
    }
    let w0 = lo >> 6;
    let w1 = (hi - 1) >> 6;
    let lo_mask = !0u64 << (lo & 63);
    let hi_mask = !0u64 >> (63 - ((hi - 1) & 63));
    if w0 == w1 {
        (bits[w0] & lo_mask & hi_mask) == 0
    } else {
        (bits[w0] & lo_mask) == 0
            && bits[w0 + 1..w1].iter().all(|&w| w == 0)
            && (bits[w1] & hi_mask) == 0
    }
}

#[inline]
fn first_set_bit(a: &[u64], b: Option<&[u64]>, lo: usize, hi: usize) -> usize {
    if lo >= hi {
        return hi;
    }
    let w0 = lo >> 6;
    let w1 = (hi - 1) >> 6;
    for (wi, &wa) in a[w0..=w1].iter().enumerate() {
        let wi = w0 + wi;
        let mut w = wa | b.map_or(0, |bs| bs[wi]);
        if wi == w0 {
            w &= !0u64 << (lo & 63);
        }
        if wi == w1 {
            w &= !0u64 >> (63 - ((hi - 1) & 63));
        }
        if w != 0 {
            return (wi << 6) + w.trailing_zeros() as usize;
        }
    }
    hi
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn populate_from_tracker_folds_chain_and_invalidates_on_gap_or_cap_mismatch() {
        let mut log = A11yDeltaTracker::default();
        let mut d1 = CommitDelta::default();
        d1.updated.push(3);
        d1.inserted.push(64);
        d1.inserted.push(65);
        log.record_commit(1, 2, 66, &d1, &[10], &[11]);
        log.on_identity_gen(2, 3);
        log.record_prune(3, 4, 66, &[20]);

        let mut t = A11yDirtyTracker::default();
        // Same gen + matching cap stays O(1) all_clean.
        t.populate_from_tracker(&log, 4, 4, 66, 66);
        assert!(t.is_valid() && t.is_identity() && t.is_all_clean());
        assert_eq!(t.first_clean_slot(0, 66, true), 0);

        // Same gen + mismatched cap invalidates.
        t.populate_from_tracker(&log, 4, 4, 64, 66);
        assert!(!t.is_valid());
        assert_eq!(t.slot_cap(), 66);

        // Full chain 1 -> 4 folds update, growth, identity gen, and prune.
        t.populate_from_tracker(&log, 1, 4, 64, 66);
        assert!(t.is_valid() && t.is_identity() && !t.is_all_clean());
        assert!(t.is_dirty(3) && t.is_dirty(20) && t.is_dirty(64) && t.is_dirty(65));
        assert!(t.is_clean(10) && !t.is_box_clean(10) && t.is_local_xy_clean(10));
        assert!(t.is_clean(11) && t.is_box_clean(11) && !t.is_local_xy_clean(11));
        assert_eq!(t.first_clean_slot(3, 66, false), 4);
        assert_eq!(t.first_clean_slot(10, 66, true), 11);
        assert_eq!(t.first_clean_slot(64, 66, false), 66);
        let mut dirty = Vec::new();
        t.for_each_dirty_slot(false, false, |s| dirty.push(s));
        assert_eq!(dirty, vec![3, 20, 64, 65]);
        assert!(t.can_scan_unclaimed_gaps(64, 64));

        // Final slot_cap mismatch or missing chain start invalidates.
        t.populate_from_tracker(&log, 1, 4, 64, 67);
        assert!(!t.is_valid());
        t.populate_from_tracker(&log, 0, 4, 64, 66);
        assert!(!t.is_valid());

        // Explicit flags are preserved when all_clean.
        t.populate_from_tracker_flags(&log, 4, 4, 16, 16, false, true);
        assert!(t.is_all_clean() && !t.is_box_clean(0) && t.is_local_xy_clean(0));
        assert_eq!(t.first_clean_slot(0, 16, true), 16);
    }

    #[test]
    fn commit_delta_handles_growth_shrink_and_regrowth() {
        let mut t = A11yDirtyTracker::default();
        t.populate_identity(70, true, true);
        let mut d_shrink = CommitDelta::default();
        d_shrink.removed.push(68);
        t.note_commit_delta(60, &d_shrink, &[], &[]);
        assert!(t.is_valid() && t.is_topo_dirty());
        assert!(t.is_clean(59) && t.is_dirty(60));
        assert!(!t.can_scan_unclaimed_gaps(70, 64));

        let mut d_grow = CommitDelta::default();
        d_grow.inserted.push(60);
        t.note_commit_delta(65, &d_grow, &[], &[]);
        assert!(t.is_clean(59));
        for s in 60..65 {
            assert!(t.is_dirty(s));
        }
    }

    #[test]
    fn commit_delta_marks_identity_bits() {
        let mut t = A11yDirtyTracker::default();
        t.populate_identity(130, true, true);
        let mut delta = CommitDelta::default();
        delta.updated.push(64);
        t.note_commit_delta(130, &delta, &[65], &[66]);
        assert!(t.is_identity());
        assert!(t.is_dirty(64));
        assert!(!t.is_box_clean(64));
        assert!(t.is_clean(65));
        assert!(!t.is_box_clean(65));
        assert!(t.is_local_xy_clean(65));
        assert!(t.is_box_clean(66));
        assert!(!t.is_local_xy_clean(66));
        assert_eq!(t.clean_run_end(60, 70, true, true), 64);
        assert_eq!(t.clean_run_end(65, 70, false, true), 66);
        assert!(t.can_scan_unclaimed_gaps(130, 64));
        let hit = t.find_unclaimed_old(130, |s| (s == 64).then_some(s));
        assert_eq!(hit, Some(64));
        t.clear_and_cap(0);
        assert_eq!(t.heap_bytes(), 0);
    }
}
