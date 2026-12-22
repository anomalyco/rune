//! Pre-commit box-written tracking, retired-slot snapshots, and cursor queries for [`LayoutStore`].

use core::cell::{Cell, Ref, RefCell};

use super::slot::{BoxLayout, SlotId};
use super::{CommitPhase, LayoutStore};

/// Borrowed monotonic-cursor reader over [`LayoutStore`]'s pre-commit `prev_boxes` log.
///
/// Holds a single shared `Ref` borrow across a scan, sorting an overflowing unsorted tail
/// (`> 16` entries) once up front outside `CommitPhase::PartialFlattening` so concurrent
/// [`LayoutStore::prev_box_layout`] reads never take a conflicting `borrow_mut`.
#[doc(hidden)]
pub struct PrevBoxesCursor<'a> {
    store: &'a LayoutStore,
    prev: Ref<'a, [(u32, BoxLayout)]>,
    sorted_len: usize,
    cursor: usize,
    boxes_clean: bool,
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn lookup_prev_with_cursor(
    prev: &[(u32, BoxLayout)],
    sorted_len: usize,
    cursor: &mut usize,
    target: u32,
) -> BoxLayout {
    if prev.is_empty() {
        return BoxLayout::ZERO;
    }
    if sorted_len > 0 {
        let sorted = &prev[..sorted_len];
        let cur = (*cursor).min(sorted_len - 1);
        let cur_key = sorted[cur].0;
        if cur_key == target {
            *cursor = cur + 1;
            return sorted[cur].1;
        }
        if target > cur_key {
            let mut i = cur + 1;
            let limit = (i + 8).min(sorted_len);
            while i < limit && sorted[i].0 < target {
                i += 1;
            }
            if i < sorted_len && sorted[i].0 == target {
                *cursor = i + 1;
                return sorted[i].1;
            }
            if i == sorted_len || sorted[i].0 > target {
                *cursor = i;
            } else {
                match sorted[i..].binary_search_by_key(&target, |&(k, _)| k) {
                    Ok(off) => {
                        let idx = i + off;
                        *cursor = idx + 1;
                        return sorted[idx].1;
                    }
                    Err(off) => *cursor = i + off,
                }
            }
        } else {
            match sorted[..cur].binary_search_by_key(&target, |&(k, _)| k) {
                Ok(idx) => {
                    *cursor = idx + 1;
                    return sorted[idx].1;
                }
                Err(idx) => *cursor = idx,
            }
        }
    }
    if sorted_len < prev.len() {
        prev[sorted_len..]
            .iter()
            .find(|&&(k, _)| k == target)
            .map_or(BoxLayout::ZERO, |&(_, b)| b)
    } else {
        BoxLayout::ZERO
    }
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
        lookup_prev_with_cursor(&self.prev, self.sorted_len, &mut self.cursor, slot.0)
    }
}

/// Sorts an overflowing `prev_boxes` tail in place and advances `sorted_len`.
///
/// Every `prev_boxes` key is a unique `SlotId` index guarded by `box_written_slots`, so an
/// unstable sort is deterministic and avoids temporary heap allocation.
#[cold]
#[inline(never)]
fn sort_prev_boxes_overflow(
    prev_boxes: &RefCell<Vec<(u32, BoxLayout)>>,
    sorted_len: &Cell<usize>,
) {
    let mut prev = prev_boxes.borrow_mut();
    prev.sort_unstable_by_key(|&(k, _)| k);
    sorted_len.set(prev.len());
}

/// Outlined cold path for [`LayoutStore::prev_box_layout`] when the unsorted tail exceeds 16
/// entries outside `CommitPhase::PartialFlattening`.
#[cold]
#[inline(never)]
fn sort_and_lookup_prev_box(
    prev_boxes: &RefCell<Vec<(u32, BoxLayout)>>,
    sorted_len: &Cell<usize>,
    target: u32,
) -> BoxLayout {
    sort_prev_boxes_overflow(prev_boxes, sorted_len);
    let prev = prev_boxes.borrow();
    prev.binary_search_by_key(&target, |&(k, _)| k).map_or(BoxLayout::ZERO, |i| prev[i].1)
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
                let key = idx as u32;
                let prev = self.prev_boxes.get_mut();
                let sorted_len = self.prev_boxes_sorted_len.get_mut();
                let len = prev.len();
                if *sorted_len == len {
                    if len == 0 || prev[len - 1].0 < key {
                        prev.push((key, old));
                        *sorted_len = len + 1;
                        return;
                    }
                    // Keep `prev_boxes` append-only during `PartialFlattening` so abort `truncate` is exact.
                    if self.phase != CommitPhase::PartialFlattening {
                        let min_pos = len.saturating_sub(8);
                        let mut pos = len - 1;
                        while pos > min_pos && prev[pos - 1].0 > key {
                            pos -= 1;
                        }
                        if pos == 0 || prev[pos - 1].0 < key {
                            prev.insert(pos, (key, old));
                            *sorted_len = len + 1;
                            return;
                        }
                    }
                }
                prev.push((key, old));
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
        *self.prev_boxes_sorted_len.get_mut() = 0;
        self.retired_boxes.get_mut().clear();
        *self.retired_boxes_sorted.get_mut() = true;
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
        let sorted_len = self.prev_boxes_sorted_len.get();
        if prev.len() - sorted_len <= 16 || self.phase == CommitPhase::PartialFlattening {
            if let Ok(i) = prev[..sorted_len].binary_search_by_key(&target, |&(k, _)| k) {
                return prev[i].1;
            }
            return prev[sorted_len..]
                .iter()
                .find(|&&(k, _)| k == target)
                .map_or(BoxLayout::ZERO, |&(_, b)| b);
        }
        drop(prev);
        sort_and_lookup_prev_box(&self.prev_boxes, &self.prev_boxes_sorted_len, target)
    }

    /// Opens a monotonic cursor borrowing `prev_boxes` once across a scan, matching
    /// [`Self::prev_box_layout`] while keeping `CommitPhase::PartialFlattening` append-only.
    #[doc(hidden)]
    #[inline]
    pub fn prev_boxes_cursor(&self) -> PrevBoxesCursor<'_> {
        let boxes_clean = self.boxes_clean_since_apply;
        if boxes_clean && self.phase != CommitPhase::PartialFlattening {
            let needs_sort =
                self.prev_boxes.borrow().len() - self.prev_boxes_sorted_len.get() > 16;
            if needs_sort {
                sort_prev_boxes_overflow(&self.prev_boxes, &self.prev_boxes_sorted_len);
            }
        }
        let prev = Ref::map(self.prev_boxes.borrow(), Vec::as_slice);
        let sorted_len = self.prev_boxes_sorted_len.get();
        PrevBoxesCursor { store: self, prev, sorted_len, cursor: 0, boxes_clean }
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
