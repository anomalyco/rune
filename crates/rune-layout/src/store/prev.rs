//! Pre-commit box-written tracking, retired-slot snapshots, and cursor queries for [`LayoutStore`].

use core::cell::{Cell, Ref, RefCell};

use super::slot::{BoxLayout, SlotId};
use super::{CommitPhase, LayoutStore, UNMOUNTED};

/// Maximum `prev_boxes` length scanned linearly before populating `PrevBoxIndex`.
const PREV_BOX_LINEAR_MAX: usize = 16;

/// Lazy direct-indexed lookup table mapping `SlotId.0` to its index in `LayoutStore::prev_boxes`.
///
/// Entries are never cleared between commits: readers gate on `box_written_slots` and verify the
/// back-key `prev_boxes[pos].0 == target`, so resetting `indexed_len` to `0` is `O(1)` with zero
/// memset. Allocated only when `prev_boxes.len() > 16` and released to `Vec::new()` on idle rest
/// or when `trim` sees `prev_boxes` within the linear threshold.
#[derive(Debug, Clone, Default)]
pub(crate) struct PrevBoxIndex {
    pub(crate) slots: Vec<u32>,
    pub(crate) indexed_len: usize,
}

impl PrevBoxIndex {
    #[inline]
    pub(super) fn reset(&mut self) {
        self.indexed_len = 0;
    }

    #[inline]
    pub(super) fn clamp_len(&mut self, len: usize) {
        if self.indexed_len > len {
            self.indexed_len = len;
        }
    }

    #[inline]
    pub(super) fn release(&mut self) {
        if self.slots.capacity() > 0 {
            self.slots = Vec::new();
        }
        self.indexed_len = 0;
    }

    #[inline]
    pub(super) fn trim(&mut self, prev_len: usize, slot_len: usize) {
        if prev_len <= PREV_BOX_LINEAR_MAX {
            self.release();
            return;
        }
        let cap = slot_len.saturating_mul(2).max(64);
        if self.slots.len() > slot_len || self.slots.capacity() > cap {
            if self.slots.len() > slot_len {
                self.slots.truncate(slot_len);
                self.indexed_len = 0;
            }
            self.slots.shrink_to(cap);
        }
    }

    #[inline]
    pub(super) fn capacity(&self) -> usize {
        self.slots.capacity()
    }
}

/// Borrowed reader over [`LayoutStore`]'s pre-commit `prev_boxes` log.
///
/// Holds shared `Ref` borrows across a scan, lazily populating `PrevBoxIndex` once up front when
/// `prev_boxes.len() > 16` so concurrent [`LayoutStore::prev_box_layout`] reads never take a
/// conflicting `borrow_mut`.
#[doc(hidden)]
pub struct PrevBoxesCursor<'a> {
    store: &'a LayoutStore,
    prev: Ref<'a, [(u32, BoxLayout)]>,
    index: Option<Ref<'a, [u32]>>,
    boxes_clean: bool,
}

#[inline(always)]
fn lookup_prev_linear(prev: &[(u32, BoxLayout)], target: u32) -> BoxLayout {
    prev.iter().find(|&&(k, _)| k == target).map_or(BoxLayout::ZERO, |&(_, b)| b)
}

#[inline(always)]
fn lookup_prev_indexed(prev: &[(u32, BoxLayout)], slots: &[u32], target: u32) -> BoxLayout {
    slots
        .get(target as usize)
        .and_then(|&pos| prev.get(pos as usize))
        .filter(|&&(k, _)| k == target)
        .map_or(BoxLayout::ZERO, |&(_, b)| b)
}

impl PrevBoxesCursor<'_> {
    /// Looks up `slot`'s pre-commit `BoxLayout`, matching [`LayoutStore::prev_box_layout`].
    #[inline(always)]
    pub fn prev_box_layout(&mut self, slot: SlotId) -> BoxLayout {
        if !self.boxes_clean || !self.store.is_box_written(slot) {
            return self.store.try_box_layout(slot);
        }
        self.prev_box_layout_written(slot)
    }

    /// Looks up `slot`'s pre-commit `BoxLayout` when the caller has already verified
    /// `boxes_clean_since_apply()` and `is_box_written(slot)`.
    #[inline(always)]
    pub fn prev_box_layout_written(&mut self, slot: SlotId) -> BoxLayout {
        debug_assert!(self.boxes_clean && self.store.is_box_written(slot));
        match self.index.as_deref() {
            Some(slots) => lookup_prev_indexed(&self.prev, slots, slot.0),
            None => lookup_prev_linear(&self.prev, slot.0),
        }
    }
}

/// Incrementally scatters `prev[indexed_len..]` into `prev_box_index`.
///
/// Leaves `prev_boxes` untouched in append order so `CommitPhase::PartialFlattening` abort
/// `truncate` remains exact without skipping indexing.
#[cold]
#[inline(never)]
fn sync_prev_box_index(prev: &[(u32, BoxLayout)], prev_box_index: &RefCell<PrevBoxIndex>) {
    let mut index = prev_box_index.borrow_mut();
    let start = index.indexed_len.min(prev.len());
    if start == prev.len() {
        index.indexed_len = start;
        return;
    }
    let mut max_slot = 0u32;
    for &(slot, _) in &prev[start..] {
        if slot > max_slot {
            max_slot = slot;
        }
    }
    let needed = max_slot as usize + 1;
    if index.slots.len() < needed {
        index.slots.resize(needed, 0);
    }
    let slots = index.slots.as_mut_slice();
    for (i, &(slot, _)) in prev[start..].iter().enumerate() {
        slots[slot as usize] = (start + i) as u32;
    }
    index.indexed_len = prev.len();
}

/// Outlined cold path for [`LayoutStore::prev_box_layout`] when `prev_boxes` has unindexed
/// entries past `PREV_BOX_LINEAR_MAX`.
#[cold]
#[inline(never)]
fn sync_and_lookup_prev_box(
    prev: &[(u32, BoxLayout)],
    prev_box_index: &RefCell<PrevBoxIndex>,
    target: u32,
) -> BoxLayout {
    sync_prev_box_index(prev, prev_box_index);
    lookup_prev_indexed(prev, &prev_box_index.borrow().slots, target)
}

/// Outlined cold path for [`LayoutStore::retired_box`] when unsorted entries exceed 16 outside
/// `CommitPhase::PartialFlattening`.
///
/// Keeps stable `sort_by_key` before `dedup_by_key` because the same node key can be retired more
/// than once before `clear_box_written` (for example across `rekey_insert_new_batch` or multiple
/// commits), and first-entry tie order must match the `<= 16` linear `find` path.
#[cold]
#[inline(never)]
fn sort_and_lookup_retired_box(
    retired_boxes: &RefCell<Vec<(u64, BoxLayout)>>,
    sorted: &Cell<bool>,
    key: u64,
) -> Option<BoxLayout> {
    let mut retired = retired_boxes.borrow_mut();
    retired.sort_by_key(|&(k, _)| k);
    retired.dedup_by_key(|(k, _)| *k);
    sorted.set(true);
    retired.binary_search_by_key(&key, |&(k, _)| k).ok().map(|i| retired[i].1)
}

impl LayoutStore {
    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(super) fn mark_new_box_written(&mut self, idx: usize) {
        if !self.boxes_clean_since_apply {
            return;
        }
        let word = idx >> 6;
        if word >= self.box_written_slots.len() {
            self.box_written_slots.resize(word + 1, 0);
        }
        let bit = 1u64 << (idx & 63);
        if (self.box_written_slots[word] & bit) == 0 {
            if self.phase == CommitPhase::PartialFlattening
                && word < self.partial.saved_box_written_len
            {
                self.partial.box_written_undo.push((word, self.box_written_slots[word]));
            }
            self.box_written_slots[word] |= bit;
        }
    }

    /// Marks `idx` written since the last `clear_box_written`, saving its prior `BoxLayout`
    /// into `prev_boxes` on the first write so old-vs-new diffing can recover committed geometry.
    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn mark_box_written(&mut self, idx: usize) {
        if !self.boxes_clean_since_apply {
            return;
        }
        let word = idx >> 6;
        if word >= self.box_written_slots.len() {
            self.box_written_slots.resize(word + 1, 0);
        }
        let bit = 1u64 << (idx & 63);
        if (self.box_written_slots[word] & bit) == 0 {
            if self.phase == CommitPhase::PartialFlattening
                && word < self.partial.saved_box_written_len
            {
                self.partial.box_written_undo.push((word, self.box_written_slots[word]));
            }
            self.box_written_slots[word] |= bit;
            if let Some(&old) = self.boxes.get(idx) {
                self.prev_boxes.get_mut().push((idx as u32, old));
            }
        }
    }

    /// Snapshots a retiring slot's pre-commit `BoxLayout` keyed by `key` before clearing it.
    pub(super) fn record_retired_slot(&mut self, key: u64, slot_id: u32) {
        if !self.boxes_clean_since_apply {
            return;
        }
        let prev = self.prev_box_layout(SlotId(slot_id));
        self.mark_box_written(slot_id as usize);
        if key != 0 {
            let retired = self.retired_boxes.get_mut();
            if retired.is_empty() {
                *self.retired_boxes_sorted.get_mut() = true;
            } else if retired.last().is_some_and(|&(last_key, _)| last_key >= key) {
                *self.retired_boxes_sorted.get_mut() = false;
            }
            retired.push((key, prev));
        }
    }

    #[inline]
    pub fn clear_box_written(&mut self) {
        self.box_written_slots.fill(0);
        self.boxes_clean_since_apply = true;
        self.prev_boxes.get_mut().clear();
        self.prev_box_index.get_mut().reset();
        self.retired_boxes.get_mut().clear();
        *self.retired_boxes_sorted.get_mut() = true;
    }

    /// Drops `PerformLayout` (`final_entry`) caches for every slot in `prev_boxes` (and its
    /// ancestors) while preserving warm `ComputeSize` measure entries for slots whose style,
    /// children, and leaf hash did not change. When clearing `final_entry` leaves a slot empty,
    /// ancestors above it are cleared in full so a later `mark_dirty_and_ancestors` cannot stop
    /// early on an `AlreadyEmpty` barrier.
    pub(super) fn clear_prev_box_finals(&mut self, limit: usize) {
        self.clear_prev_box_finals_from(0, limit);
    }

    /// Like [`Self::clear_prev_box_finals`], scoped to `prev_boxes[start..]`.
    pub(super) fn clear_prev_box_finals_from(&mut self, start: usize, limit: usize) {
        let prev_len = self.prev_boxes.get_mut().len();
        for i in start..prev_len {
            let mut cur = self.prev_boxes.get_mut()[i].0 as usize;
            if cur >= limit {
                continue;
            }
            if self.caches[cur].has_final() {
                self.caches[cur].clear_final(&mut self.cache_overflow[cur], &mut self.cache_overflows);
            }
            let mut full = self.caches[cur].is_empty();
            let mut p = self.parents[cur];
            for _ in 0..limit {
                if p == UNMOUNTED || (p as usize) >= limit {
                    break;
                }
                let pi = p as usize;
                if full {
                    if matches!(
                        self.caches[pi].clear(&mut self.cache_overflow[pi], &mut self.cache_overflows),
                        crate::types::ClearState::AlreadyEmpty
                    ) {
                        break;
                    }
                } else if self.caches[pi].has_final() {
                    self.caches[pi].clear_final(&mut self.cache_overflow[pi], &mut self.cache_overflows);
                    full = self.caches[pi].is_empty();
                } else {
                    break;
                }
                cur = pi;
                p = self.parents[cur];
            }
        }
    }

    /// Restores every slot overwritten since the last `clear_box_written` back to its saved
    /// pre-commit `BoxLayout` and resets the dirty bitset (used for in-place reflow rollback).
    pub fn restore_prev_boxes(&mut self) {
        if self.hidden_cleared_count != 0 {
            for i in 0..self.prev_boxes.get_mut().len() {
                let (idx, old_box) = self.prev_boxes.get_mut()[i];
                let slot_idx = idx as usize;
                if slot_idx < self.boxes.len() {
                    self.boxes[slot_idx] = old_box;
                    if self.hidden_cleared_count != 0 && !old_box.bit_eq(&BoxLayout::ZERO) {
                        self.clear_hidden_cleared(slot_idx);
                        self.clear_hidden_cleared_ancestors(idx);
                    }
                }
            }
        } else {
            let prev = self.prev_boxes.get_mut();
            for &(idx, old_box) in prev.iter() {
                if let Some(slot) = self.boxes.get_mut(idx as usize) {
                    *slot = old_box;
                }
            }
        }
        self.clear_box_written();
    }

    #[inline(always)]
    pub fn prev_box_layout(&self, slot: SlotId) -> BoxLayout {
        let idx = slot.0 as usize;
        if !self.boxes_clean_since_apply || !self.is_box_written(slot) {
            return self.boxes.get(idx).copied().unwrap_or(BoxLayout::ZERO);
        }
        let prev = self.prev_boxes.borrow();
        if prev.is_empty() {
            return BoxLayout::ZERO;
        }
        let target = slot.0;
        if prev.len() <= PREV_BOX_LINEAR_MAX {
            return lookup_prev_linear(&prev, target);
        }
        let index = self.prev_box_index.borrow();
        if index.indexed_len == prev.len() {
            return lookup_prev_indexed(&prev, &index.slots, target);
        }
        drop(index);
        sync_and_lookup_prev_box(&prev, &self.prev_box_index, target)
    }

    /// Opens a reader borrowing `prev_boxes` (and its lazy index when `len > 16`) once across a
    /// scan, matching [`Self::prev_box_layout`] while keeping `prev_boxes` append-only.
    #[doc(hidden)]
    #[inline]
    pub fn prev_boxes_cursor(&self) -> PrevBoxesCursor<'_> {
        let boxes_clean = self.boxes_clean_since_apply;
        let prev = Ref::map(self.prev_boxes.borrow(), Vec::as_slice);
        let index = if boxes_clean && prev.len() > PREV_BOX_LINEAR_MAX {
            let needs_sync = self.prev_box_index.borrow().indexed_len != prev.len();
            if needs_sync {
                sync_prev_box_index(&prev, &self.prev_box_index);
            }
            Some(Ref::map(self.prev_box_index.borrow(), |idx| idx.slots.as_slice()))
        } else {
            None
        };
        PrevBoxesCursor { store: self, prev, index, boxes_clean }
    }

    /// Whether any retired-slot box snapshots are queued since the last `clear_box_written`.
    #[doc(hidden)]
    #[inline]
    pub fn has_retired_boxes(&self) -> bool {
        !self.retired_boxes.borrow().is_empty()
    }

    #[inline]
    pub fn retired_box(&self, key: u64) -> Option<BoxLayout> {
        if key == 0 {
            return None;
        }
        let retired = self.retired_boxes.borrow();
        if retired.is_empty() {
            return None;
        }
        if self.retired_boxes_sorted.get() {
            return retired.binary_search_by_key(&key, |&(k, _)| k).ok().map(|i| retired[i].1);
        }
        if retired.len() <= 16 || self.phase == CommitPhase::PartialFlattening {
            return retired.iter().find(|&&(k, _)| k == key).map(|&(_, b)| b);
        }
        drop(retired);
        sort_and_lookup_retired_box(&self.retired_boxes, &self.retired_boxes_sorted, key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::LayoutStyle;
    use crate::types::FlexDirection;

    fn saved_box(slot: SlotId) -> BoxLayout {
        BoxLayout { x: slot.0 as f32 + 1.0, y: 2.0, w: 30.0, h: 40.0, inset: [0.0; 4] }
    }

    fn sync(st: &mut LayoutStore, key: u64, node_idx: u32, kids: &[SlotId]) -> SlotId {
        let m = st.begin_children();
        for &c in kids {
            st.push_child(c);
        }
        st.sync_node(key, node_idx, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false).0
    }

    #[test]
    fn prev_box_index_clear_stale_slot_retain_and_trim_release() {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut slots = Vec::with_capacity(40);
        for i in 0..39 {
            slots.push(sync(&mut st, (i + 1) as u64, i as u32, &[]));
        }
        sync(&mut st, 9999, 39, &slots);
        st.finish_flatten();

        // Mount `tail` in a second commit so it occupies the final slot index for in-place trim.
        st.begin_commit();
        let tail = sync(&mut st, 40, 40, &[]);
        slots.push(tail);
        for i in 0..39 {
            sync(&mut st, (i + 1) as u64, i as u32, &[]);
        }
        sync(&mut st, 9999, 39, &slots);
        st.finish_flatten();
        assert_eq!(tail.0 as usize + 1, st.boxes.len());

        for &s in &slots {
            st.boxes[s.0 as usize] = saved_box(s);
        }
        st.clear_box_written();

        // 1. Reverse-order writes populate the lazy index; `slots[19]` sits at `prev_boxes[0]`.
        for i in (0..20).rev() {
            st.mark_box_written(slots[i].0 as usize);
            st.boxes[slots[i].0 as usize] = BoxLayout::ZERO;
        }
        assert!(st.prev_box_layout(slots[0]).bit_eq(&saved_box(slots[0])));
        let cap = st.prev_box_index.borrow().slots.capacity();
        assert!(cap > 0);
        assert_eq!(st.prev_box_index.borrow().indexed_len, 20);

        // 2. `clear_box_written` resets `indexed_len` in O(1) without dropping capacity or leaking stale entries.
        let cur_19 = BoxLayout { x: 999.0, y: 2.0, w: 3.0, h: 4.0, inset: [0.0; 4] };
        st.boxes[slots[19].0 as usize] = cur_19;
        st.clear_box_written();
        assert_eq!(st.prev_box_index.borrow().indexed_len, 0);
        assert_eq!(st.prev_box_index.borrow().slots.capacity(), cap);
        assert!(st.prev_box_layout(slots[19]).bit_eq(&cur_19));

        // 3. Stale index slot `slots[19] -> 0` must resolve to `ZERO` when `slots[20]` reuses index `0`.
        st.mark_new_box_written(slots[19].0 as usize);
        for &s in &slots[20..38] {
            st.mark_box_written(s.0 as usize);
            st.boxes[s.0 as usize] = BoxLayout::ZERO;
        }
        assert!(st.prev_box_layout(slots[19]).bit_eq(&BoxLayout::ZERO));
        assert!(st.prev_boxes_cursor().prev_box_layout_written(slots[19]).bit_eq(&BoxLayout::ZERO));
        assert!(st.prev_box_layout(slots[20]).bit_eq(&saved_box(slots[20])));

        // 4. Active `trim_in_place(false)` releases the index once `prev_boxes` is empty.
        st.clear_box_written();
        st.trim_in_place(false);
        assert_eq!(st.prev_box_index.borrow().slots.capacity(), 0);
        assert_eq!(st.prev_box_index.borrow().indexed_len, 0);

        // 5. Tail truncation retaining `> 16` entries shifts `prev_boxes` indices and resets `indexed_len`.
        for &s in &slots {
            st.boxes[s.0 as usize] = saved_box(s);
        }
        st.clear_box_written();
        st.mark_box_written(slots[18].0 as usize);
        st.mark_box_written(tail.0 as usize);
        for &s in &slots[..18] {
            st.mark_box_written(s.0 as usize);
        }
        for &s in &slots[..19] {
            st.boxes[s.0 as usize] = BoxLayout::ZERO;
        }
        st.boxes[tail.0 as usize] = BoxLayout::ZERO;
        assert!(st.prev_box_layout(slots[0]).bit_eq(&saved_box(slots[0])));
        assert_eq!(st.prev_box_index.borrow().indexed_len, 20);

        st.begin_commit();
        for i in 0..39 {
            sync(&mut st, (i + 1) as u64, i as u32, &[]);
        }
        sync(&mut st, 9999, 39, &slots[..39]);
        st.finish_flatten();
        st.trim_in_place(false);
        assert_eq!(st.boxes.len(), tail.0 as usize);
        assert_eq!(st.prev_box_index.borrow().indexed_len, 0);
        assert!(st.prev_boxes.borrow().len() > PREV_BOX_LINEAR_MAX);
        for &s in &slots[..19] {
            assert!(st.prev_box_layout(s).bit_eq(&saved_box(s)));
        }
        assert_eq!(st.prev_box_index.borrow().indexed_len, st.prev_boxes.borrow().len());

        // 6. Idle `trim_in_place(true)` drops `prev_box_index` to 0 B and reflects it in `storage_stats`.
        let before_trim = st.storage_stats().inline_buffer_bytes;
        let index_bytes = st.prev_box_index.borrow().slots.capacity() * core::mem::size_of::<u32>();
        assert!(index_bytes > 0);
        st.trim_in_place(true);
        assert_eq!(st.prev_box_index.borrow().slots.capacity(), 0);
        assert_eq!(st.prev_box_index.borrow().slots.len(), 0);
        assert_eq!(st.prev_box_index.borrow().indexed_len, 0);
        assert!(st.storage_stats().inline_buffer_bytes + index_bytes <= before_trim);
    }
}
