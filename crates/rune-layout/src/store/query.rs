//! Queries, dirty propagation, box-written tracking, and parking snapshots for [`LayoutStore`].

use core::cell::Ref;

use crate::cache::{CompactCache, NO_OVERFLOW};
use crate::flex::cull::{ScrollCullTarget, normalize_pinned_children};
use crate::geom::Size;
use crate::style::LayoutStyle;
use crate::types::{ClearState, DetailedGridInfo, DetailedLayoutInfo, Display, Layout};

use super::slot::{
    ANCESTORS_STALE_BIT, BoxLayout, HIDDEN_CLEARED_BIT, MUTATED_BIT, SlotChildIter, SlotId,
};
use super::{
    CommitPhase, LayoutStore, PARKED, PARKED_STAGED, ParkedSlotLayout, UNMOUNTED,
    UniformDirtyEvent, invalidate_uniform_grid_ancestor, is_mounted,
};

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

#[cfg_attr(not(feature = "size-lean"), inline(always))]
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
    #[inline]
    pub fn prev_box_layout(&mut self, slot: SlotId) -> BoxLayout {
        if !self.boxes_clean || !self.store.is_box_written(slot) {
            return self.store.try_box_layout(slot);
        }
        self.prev_box_layout_written(slot)
    }

    /// Looks up `slot`'s pre-commit `BoxLayout` when the caller has already verified
    /// `boxes_clean_since_apply()` and `is_box_written(slot)`.
    #[inline]
    pub fn prev_box_layout_written(&mut self, slot: SlotId) -> BoxLayout {
        debug_assert!(self.boxes_clean && self.store.is_box_written(slot));
        lookup_prev_with_cursor(&self.prev, self.sorted_len, &mut self.cursor, slot.0)
    }
}

impl LayoutStore {
    /// Number of currently mounted slots (excludes detached `PARKED` / `PARKED_STAGED` slots).
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn live_count(&self) -> usize {
        let resident = self.resident_count();
        let detached = self.parked_count + self.staged_parked_count;
        debug_assert!(resident >= detached);
        resident.saturating_sub(detached)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn parked_count(&self) -> usize {
        self.parked_count
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn staged_parked_count(&self) -> usize {
        self.staged_parked_count
    }

    /// Total resident slots (mounted plus `PARKED` and `PARKED_STAGED`).
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn resident_count(&self) -> usize {
        self.dense_live + self.sparse_by_key.len()
    }

    #[inline]
    pub fn is_slot_parked(&self, key: u64, slot: SlotId) -> bool {
        self.slot_owns_key(key, slot) && self.node_idx.get(slot.0 as usize).copied() == Some(PARKED)
    }

    #[inline]
    pub fn is_slot_staged_parked(&self, key: u64, slot: SlotId) -> bool {
        self.slot_owns_key(key, slot)
            && self.node_idx.get(slot.0 as usize).copied() == Some(PARKED_STAGED)
    }

    /// Returns and clears whether any `PARKED` slot was adopted or displaced by a normal
    /// `sync_node` or `rekey_and_reuse_batch` since the last call.
    #[inline]
    pub fn take_adopted_parked(&mut self) -> bool {
        core::mem::replace(&mut self.adopted_parked, false)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn style(&self, id: SlotId) -> &LayoutStyle {
        &self.styles[id.0 as usize]
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn child_ids(&self, id: SlotId) -> SlotChildIter<'_> {
        let m = self.meta[id.0 as usize];
        let start = m.child_start as usize;
        let end = start + m.child_len() as usize;
        SlotChildIter(self.curr_children[start..end].iter())
    }


    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn slot_owns_key(&self, key: u64, slot: SlotId) -> bool {
        if key != 0 {
            self.slot_keys.get(slot.0 as usize).copied() == Some(key)
        } else {
            self.zero_key_slot == Some(slot.0)
        }
    }

    #[inline]
    pub fn mounted_style(&self, key: u64, id: SlotId) -> Option<&LayoutStyle> {
        let idx = id.0 as usize;
        if self.slot_owns_key(key, id)
            && self.node_idx.get(idx).copied().is_some_and(is_mounted)
        {
            debug_assert_eq!(self.key_get(key), Some(id.0));
            self.styles.get(idx)
        } else {
            None
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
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
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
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

    #[inline]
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
        let mut prev = self.prev_boxes.borrow_mut();
        prev.sort_unstable_by_key(|&(k, _)| k);
        self.prev_boxes_sorted_len.set(prev.len());
        prev.binary_search_by_key(&target, |&(k, _)| k)
            .map_or(BoxLayout::ZERO, |i| prev[i].1)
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
                let mut prev = self.prev_boxes.borrow_mut();
                prev.sort_unstable_by_key(|&(k, _)| k);
                self.prev_boxes_sorted_len.set(prev.len());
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
        let mut retired = self.retired_boxes.borrow_mut();
        retired.sort_by_key(|&(k, _)| k);
        retired.dedup_by_key(|(k, _)| *k);
        self.retired_boxes_sorted.set(true);
        retired.binary_search_by_key(&key, |&(k, _)| k).ok().map(|i| retired[i].1)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn try_box_layout(&self, id: SlotId) -> BoxLayout {
        self.boxes.get(id.0 as usize).copied().unwrap_or(BoxLayout::ZERO)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn boxes_clean_since_apply(&self) -> bool {
        self.boxes_clean_since_apply
    }

    #[inline]
    pub fn has_any_box_written(&self) -> bool {
        self.box_written_slots.iter().any(|&w| w != 0)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn is_box_written(&self, slot: SlotId) -> bool {
        if !self.boxes_clean_since_apply {
            return true;
        }
        let idx = slot.0 as usize;
        self.box_written_slots
            .get(idx >> 6)
            .is_some_and(|&w| (w & (1u64 << (idx & 63))) != 0)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn clear_box_layout(&mut self, idx: usize) {
        if !self.boxes[idx].bit_eq(&BoxLayout::ZERO) {
            self.mark_box_written(idx);
            self.boxes[idx] = BoxLayout::ZERO;
        }
        if !self.uniform_grids.is_empty() {
            self.uniform_grids.remove(&(idx as u64));
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn set_box_layout(&mut self, idx: usize, l: &Layout) {
        let next = BoxLayout::from_layout(l);
        if !self.boxes[idx].bit_eq(&next) {
            self.mark_box_written(idx);
            self.boxes[idx] = next;
            self.clear_hidden_cleared(idx);
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn set_box_x(&mut self, idx: usize, next_x: f32) {
        if self.boxes[idx].x.to_bits() != next_x.to_bits() {
            self.mark_box_written(idx);
            self.boxes[idx].x = next_x;
            self.clear_hidden_cleared(idx);
        }
    }

    /// Marks hidden slot `idx` as having `BoxLayout::ZERO`, no `uniform_grids` entry, and
    /// cleared boxes, `uniform_grids`, and caches across all strict descendants.
    ///
    /// Skipped during `PartialFlattening`; aborted partial commits conservatively clear all
    /// `HIDDEN_CLEARED_BIT` flags, and committed ones re-flag on the next hidden clear.
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn set_hidden_cleared(&mut self, idx: usize) {
        if self.phase != CommitPhase::PartialFlattening && !self.meta[idx].is_hidden_cleared() {
            self.meta[idx].len_and_flags |= HIDDEN_CLEARED_BIT;
            self.hidden_cleared_count += 1;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn clear_hidden_cleared(&mut self, idx: usize) {
        if self.hidden_cleared_count != 0 && self.meta[idx].is_hidden_cleared() {
            self.meta[idx].clear_hidden_cleared();
            self.hidden_cleared_count -= 1;
        }
    }

    #[cfg(test)]
    pub(crate) fn hidden_cleared_count(&self) -> usize {
        self.hidden_cleared_count
    }

    #[inline]
    pub(super) fn clear_hidden_cleared_ancestors(&mut self, start_slot: u32) {
        if self.hidden_cleared_count == 0 {
            return;
        }
        let mut cur = self.parents.get(start_slot as usize).copied().unwrap_or(UNMOUNTED);
        for _ in 0..self.parents.len() {
            if cur == UNMOUNTED || cur == start_slot {
                break;
            }
            let ci = cur as usize;
            if ci >= self.meta.len() {
                break;
            }
            if self.meta[ci].is_hidden_cleared() {
                self.clear_hidden_cleared(ci);
                if self.hidden_cleared_count == 0 {
                    break;
                }
            }
            cur = self.parents.get(ci).copied().unwrap_or(UNMOUNTED);
        }
    }


    #[inline]
    pub fn snapshot_parked_slot(&mut self, id: SlotId) -> ParkedSlotLayout {
        let idx = id.0 as usize;
        let bl = self.boxes[idx];
        let has_grid_info = !self.grid_infos.is_empty() && self.grid_infos.contains_key(&(id.0 as u64));
        self.caches[idx]
            .strip_overflow_measures(&mut self.cache_overflow[idx], &mut self.cache_overflows);
        let ov = self.cache_overflow[idx];
        let (cache, cold_final) = if has_grid_info {
            (CompactCache::new(), None)
        } else if ov == NO_OVERFLOW {
            (self.caches[idx], None)
        } else if let Some(cf) = self.cache_overflows.parked_cold_final(ov) {
            (self.caches[idx], Some(cf))
        } else {
            (CompactCache::new(), None)
        };
        ParkedSlotLayout {
            cache,
            cold_final,
            box_rect: [bl.x, bl.y, bl.w, bl.h],
            inset: bl.inset,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn box_layout(&self, id: SlotId) -> BoxLayout {
        self.boxes[id.0 as usize]
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn layout(&self, id: SlotId) -> BoxLayout {
        self.boxes[id.0 as usize]
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn inset(&self, id: SlotId) -> [f32; 4] {
        self.boxes[id.0 as usize].inset
    }

    #[inline]
    pub fn content_size(&self, id: SlotId) -> Size<f32> {
        let idx = id.0 as usize;
        let r = self.caches[idx].final_overflow_rect(self.cache_overflow[idx], &self.cache_overflows);
        Size { width: r.right, height: r.bottom }
    }

    #[inline]
    pub fn set_retain_grid_info(&mut self, retain: bool) {
        if retain && !self.retain_grid_info {
            self.mark_all_dirty();
        }
        self.retain_grid_info = retain;
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn retain_grid_info(&self) -> bool {
        self.retain_grid_info
    }

    #[inline]
    pub fn detailed_grid_info(&self, id: SlotId) -> Option<&DetailedGridInfo> {
        match self.grid_infos.get(&(id.0 as u64))? {
            DetailedLayoutInfo::Grid(info) => Some(info.as_ref()),
            DetailedLayoutInfo::None => None,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn first_baseline(&self, id: SlotId) -> Option<f32> {
        self.caches[id.0 as usize].final_first_baseline()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn set_first_baseline(&mut self, id: SlotId, baseline: Option<f32>) {
        self.caches[id.0 as usize].set_final_first_baseline(baseline);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn has_cached_layout(&self, id: SlotId) -> bool {
        self.caches.get(id.0 as usize).is_some_and(|c| !c.is_empty())
    }

    #[inline]
    pub fn mounted_node_index(&self, key: u64) -> Option<usize> {
        let s = self.key_get(key)?;
        let idx = *self.node_idx.get(s as usize)?;
        is_mounted(idx).then_some(idx as usize)
    }

    #[inline]
    pub fn measure_hash(&self, key: u64) -> Option<Option<u64>> {
        let s = self.key_get(key)? as usize;
        Some(self.meta[s].has_context().then_some(self.leaf_hashes[s]))
    }

    #[inline]
    pub fn clear_leaf_hash(&mut self, slot: SlotId) -> u64 {
        let idx = slot.0 as usize;
        if self.phase == CommitPhase::PartialFlattening && idx < self.partial.saved_meta_len && self.born_commit[idx] != self.commit_gen {
            self.record_partial_slot_undo(slot.0);
        }
        self.leaf_hashes.get_mut(idx).map_or(0, |h| core::mem::replace(h, 0))
    }

    #[inline]
    pub fn set_leaf_hash(&mut self, slot: SlotId, hash: u64) {
        let idx = slot.0 as usize;
        if self.phase == CommitPhase::PartialFlattening && idx < self.partial.saved_meta_len && self.born_commit[idx] != self.commit_gen {
            self.record_partial_slot_undo(slot.0);
        }
        if let Some(h) = self.leaf_hashes.get_mut(idx) { *h = hash; }
    }

    #[inline]
    pub fn set_style_and_mark_ancestors(
        &mut self,
        id: SlotId,
        style: LayoutStyle,
        ancestors: impl IntoIterator<Item = SlotId>,
    ) {
        let idx = id.0 as usize;
        if !self.meta[idx].has_mutated() {
            self.meta[idx].len_and_flags |= MUTATED_BIT;
            self.mutated_slots.push(id.0);
        }
        let is_oof = style.position().is_out_of_flow();
        self.styles[idx] = style;
        self.clear_hidden_cleared(idx);
        if !self.grid_infos.is_empty() && self.styles[idx].display() != Display::Grid {
            self.grid_infos.remove(&(id.0 as u64));
        }
        if !self.uniform_grids.is_empty() {
            self.uniform_grids.remove(&(id.0 as u64));
        }
        self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
        let mut had_ancestors = false;
        for anc in ancestors {
            had_ancestors = true;
            let ai = anc.0 as usize;
            let was_empty = matches!(
                self.caches[ai].clear(&mut self.cache_overflow[ai], &mut self.cache_overflows),
                ClearState::AlreadyEmpty
            );
            if !self.uniform_grids.is_empty() {
                invalidate_uniform_grid_ancestor(&mut self.uniform_grids, anc.0, is_oof);
            } else if was_empty {
                break;
            }
        }
        if !had_ancestors {
            self.meta[idx].len_and_flags |= ANCESTORS_STALE_BIT;
        }
        self.mark_box_written(idx);
    }

    #[inline]
    pub fn restore_style_after_subtree(&mut self, id: SlotId, style: LayoutStyle) {
        let idx = id.0 as usize;
        self.styles[idx] = style;
        self.clear_hidden_cleared(idx);
        if !self.grid_infos.is_empty() && self.styles[idx].display() != Display::Grid {
            self.grid_infos.remove(&(id.0 as u64));
        }
        if !self.uniform_grids.is_empty() {
            self.uniform_grids.remove(&(id.0 as u64));
        }
        self.caches[idx]
            .invalidate_for_style_restore(&mut self.cache_overflow[idx], &mut self.cache_overflows);
        self.mark_box_written(idx);
    }

    #[inline]
    pub fn mark_dirty_and_ancestors(
        &mut self,
        id: SlotId,
        ancestors: impl IntoIterator<Item = SlotId>,
    ) {
        let idx = id.0 as usize;
        self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
        if !self.uniform_grids.is_empty() {
            invalidate_uniform_grid_ancestor(&mut self.uniform_grids, id.0, false);
        }
        for anc in ancestors {
            let ai = anc.0 as usize;
            let was_empty = matches!(
                self.caches[ai].clear(&mut self.cache_overflow[ai], &mut self.cache_overflows),
                ClearState::AlreadyEmpty
            );
            if !self.uniform_grids.is_empty() {
                invalidate_uniform_grid_ancestor(&mut self.uniform_grids, anc.0, false);
            } else if was_empty {
                break;
            }
        }
    }

    #[inline]
    pub fn clear_slot_cache(&mut self, id: SlotId) {
        let idx = id.0 as usize;
        if idx < self.caches.len() {
            self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
        }
        self.overflow_uniform_grids(None);
    }

    /// Clears `subroot`'s cached layout and, when uniform grids exist, marks `Overflow` only on
    /// `subroot` and uniform grids inside its descendant subtree, leaving ancestors and unrelated
    /// sibling grids on their incremental fast paths.
    #[inline]
    pub(crate) fn clear_culled_subtree_cache(&mut self, subroot: SlotId) {
        let sub = subroot.0;
        let idx = sub as usize;
        if idx < self.caches.len() {
            self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
        }
        if self.uniform_grids.is_empty() || idx >= self.meta.len() {
            return;
        }
        if let Some(ug) = self.uniform_grids.get_mut(&(sub as u64)) {
            ug.dirty.step(UniformDirtyEvent::Overflow);
        }
        let Self {
            meta,
            curr_children,
            uniform_grids,
            scratch,
            ..
        } = self;
        if meta[idx].child_len() == 0 {
            return;
        }
        let stack = &mut scratch.hidden_stack;
        let base = stack.len();
        let mut cur = sub;
        let mut remaining = meta.len();
        while remaining > 0 {
            remaining -= 1;
            let Some(m) = meta.get(cur as usize).copied() else {
                break;
            };
            let start = m.child_start as usize;
            let len = m.child_len() as usize;
            if let Some(end) = start.checked_add(len)
                && let Some(kids) = curr_children.get(start..end)
            {
                for &child in kids {
                    if child != sub
                        && let Some(ug) = uniform_grids.get_mut(&(child as u64))
                    {
                        ug.dirty.step(UniformDirtyEvent::Overflow);
                    }
                    if child != sub
                        && meta.get(child as usize).is_some_and(|cm| cm.child_len() != 0)
                    {
                        stack.push(child);
                    }
                }
            }
            if stack.len() <= base {
                break;
            }
            cur = stack.pop().expect("len > base");
        }
        stack.truncate(base);
    }

    #[inline]
    pub fn set_scroll_cull_targets(&mut self, mut targets: Vec<ScrollCullTarget>) {
        for target in &mut targets {
            normalize_pinned_children(&mut target.pinned_children);
        }
        self.scroll_cull_targets = targets;
    }

    #[inline]
    pub fn scroll_cull_targets(&self) -> &[ScrollCullTarget] {
        &self.scroll_cull_targets
    }

    #[inline]
    pub fn take_scroll_cull_targets(&mut self) -> Vec<ScrollCullTarget> {
        core::mem::take(&mut self.scroll_cull_targets)
    }

    #[inline]
    pub fn clear_scroll_cull_targets(&mut self) {
        self.scroll_cull_targets.clear();
    }

    pub fn mark_all_dirty(&mut self) {
        let Self {
            caches,
            cache_overflow,
            dense_by_key,
            sparse_by_key,
            cache_overflows,
            uniform_grids,
            ..
        } = self;
        for &s in dense_by_key.iter() {
            if s != UNMOUNTED {
                let i = s as usize;
                caches[i].clear(&mut cache_overflow[i], cache_overflows);
            }
        }
        for &s in sparse_by_key.values() {
            let i = s as usize;
            caches[i].clear(&mut cache_overflow[i], cache_overflows);
        }
        uniform_grids.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::{BoxLayout, LayoutStore, LayoutStyle, SlotId};
    use crate::types::FlexDirection;

    fn saved_box(slot: SlotId) -> BoxLayout {
        BoxLayout { x: slot.0 as f32, y: 1.0, w: 10.0, h: 20.0, inset: [0.0; 4] }
    }

    fn make_store(count: usize) -> (LayoutStore, Vec<SlotId>) {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut slots = Vec::with_capacity(count);
        for i in 0..count {
            let m = st.begin_children();
            let (slot, _) = st.sync_node(
                (i + 1) as u64,
                i as u32,
                LayoutStyle::rune_base(FlexDirection::Row),
                None,
                false,
                m,
                false,
            );
            slots.push(slot);
        }
        let mr = st.begin_children();
        for &slot in &slots {
            st.push_child(slot);
        }
        st.sync_node(
            9999,
            count as u32,
            LayoutStyle::rune_base(FlexDirection::Column),
            None,
            false,
            mr,
            false,
        );
        st.finish_flatten();
        slots.sort_by_key(|s| s.0);
        for &slot in &slots {
            st.boxes[slot.0 as usize] = saved_box(slot);
        }
        st.clear_box_written();
        (st, slots)
    }

    fn write_slot(st: &mut LayoutStore, slot: SlotId) {
        st.mark_box_written(slot.0 as usize);
        st.boxes[slot.0 as usize] = BoxLayout::ZERO;
    }

    #[test]
    fn prev_boxes_bounded_insert_tail_scan_overflow_sort_and_partial_flatten() {
        let (mut st, slots) = make_store(48);

        // Build a 10-element strictly ascending prefix: indices 2, 4, ..., 20.
        let mut written = Vec::new();
        for i in (2..=20).step_by(2) {
            write_slot(&mut st, slots[i]);
            written.push(slots[i]);
        }
        assert_eq!(st.prev_boxes_sorted_len.get(), 10);

        // Index 5 belongs after index 4 (shifting 8 elements `6..=20`), so bounded insertion keeps it sorted.
        write_slot(&mut st, slots[5]);
        written.push(slots[5]);
        assert_eq!(st.prev_boxes_sorted_len.get(), 11);
        assert!(st.prev_boxes.borrow().windows(2).all(|w| w[0].0 < w[1].0));

        // Index 1 belongs at 0 (would shift 11 > 8 elements), starting the unsorted tail.
        write_slot(&mut st, slots[1]);
        written.push(slots[1]);
        assert_eq!(st.prev_boxes_sorted_len.get(), 11);
        assert_eq!(st.prev_boxes.borrow().len(), 12);
        assert_eq!(st.prev_boxes.borrow()[11].0, slots[1].0);

        // Fill tail to exactly 16 entries (1 + 15 more); lookup must scan tail without sorting.
        for i in 21..36 {
            write_slot(&mut st, slots[i]);
            written.push(slots[i]);
        }
        assert_eq!(st.prev_boxes.borrow().len() - st.prev_boxes_sorted_len.get(), 16);
        for &slot in &[slots[2], slots[5], slots[20], slots[1], slots[28], slots[35]] {
            assert!(st.prev_box_layout(slot).bit_eq(&saved_box(slot)));
        }
        assert_eq!(st.prev_boxes_sorted_len.get(), 11);

        // 17th tail entry overflows the scan limit and triggers a single sort on lookup.
        write_slot(&mut st, slots[36]);
        written.push(slots[36]);
        assert!(st.prev_box_layout(slots[36]).bit_eq(&saved_box(slots[36])));
        assert_eq!(st.prev_boxes_sorted_len.get(), written.len());
        assert!(st.prev_boxes.borrow().windows(2).all(|w| w[0].0 < w[1].0));
        for &slot in &written {
            assert!(st.prev_box_layout(slot).bit_eq(&saved_box(slot)));
        }

        // `PartialFlattening` must keep `prev_boxes` append-only and never sort even past 16 tail items.
        let (mut st, slots) = make_store(48);
        write_slot(&mut st, slots[20]);
        write_slot(&mut st, slots[30]);
        assert_eq!(st.prev_boxes_sorted_len.get(), 2);

        st.begin_partial_commit([slots[0]]);
        // Index 25 is only 1 slot behind 30, yet must append instead of shifting during `PartialFlattening`.
        write_slot(&mut st, slots[25]);
        assert_eq!(st.prev_boxes_sorted_len.get(), 2);
        let head: Vec<u32> = st.prev_boxes.borrow().iter().map(|&(k, _)| k).collect();
        assert_eq!(head, vec![slots[20].0, slots[30].0, slots[25].0]);

        for i in 1..=17 {
            write_slot(&mut st, slots[i]);
        }
        assert_eq!(st.prev_boxes.borrow().len(), 20);
        assert!(st.prev_box_layout(slots[20]).bit_eq(&saved_box(slots[20])));
        assert!(st.prev_box_layout(slots[25]).bit_eq(&saved_box(slots[25])));
        assert!(st.prev_box_layout(slots[17]).bit_eq(&saved_box(slots[17])));
        assert!(st.prev_box_layout(slots[40]).bit_eq(&saved_box(slots[40])));
        assert_eq!(st.prev_boxes_sorted_len.get(), 2);
        assert_eq!(
            st.prev_boxes.borrow()[..3].iter().map(|&(k, _)| k).collect::<Vec<_>>(),
            vec![slots[20].0, slots[30].0, slots[25].0]
        );

        st.abort_partial_commit();
        assert_eq!(st.prev_boxes_sorted_len.get(), 2);
        let after: Vec<u32> = st.prev_boxes.borrow().iter().map(|&(k, _)| k).collect();
        assert_eq!(after, vec![slots[20].0, slots[30].0]);
        assert!(!st.is_box_written(slots[25]));
        assert!(st.prev_box_layout(slots[20]).bit_eq(&saved_box(slots[20])));
    }

    #[test]
    fn prev_boxes_cursor_matches_prev_box_layout_across_orders_tail_sort_and_partial() {
        let check_all = |st: &LayoutStore, query: &[SlotId]| {
            let mut cur = st.prev_boxes_cursor();
            for &slot in query {
                let expected = st.prev_box_layout(slot);
                assert!(cur.prev_box_layout(slot).bit_eq(&expected));
                if st.boxes_clean_since_apply() && st.is_box_written(slot) {
                    assert!(cur.prev_box_layout_written(slot).bit_eq(&expected));
                }
            }
        };

        // 1. `!boxes_clean_since_apply` returns current `boxes[slot]`.
        let mut dirty = LayoutStore::new();
        dirty.begin_commit();
        let m = dirty.begin_children();
        let (s0, _) = dirty.sync_node(
            1,
            0,
            LayoutStyle::rune_base(FlexDirection::Row),
            None,
            false,
            m,
            false,
        );
        dirty.finish_flatten();
        dirty.boxes[s0.0 as usize] = saved_box(s0);
        assert!(!dirty.boxes_clean_since_apply());
        assert!(!dirty.has_retired_boxes());
        check_all(&dirty, &[s0, SlotId(999)]);

        // 2. Sorted prefix + exact 16-item unsorted tail (must not sort) + missing & unwritten slots.
        let (mut st, slots) = make_store(64);
        assert!(!st.has_retired_boxes());
        for i in (2..=40).step_by(2) {
            write_slot(&mut st, slots[i]);
        }
        assert_eq!(st.prev_boxes_sorted_len.get(), 20);
        write_slot(&mut st, slots[1]);
        for i in 41..56 {
            write_slot(&mut st, slots[i]);
        }
        // Marked written as new without a `prev_boxes` entry -> must resolve to `ZERO`.
        st.mark_new_box_written(slots[60].0 as usize);
        assert_eq!(st.prev_boxes.borrow().len() - st.prev_boxes_sorted_len.get(), 16);

        let mixed = [
            slots[2],
            slots[4],
            slots[3],
            slots[30], // gap > 8 triggers binary search
            slots[30], // duplicate query triggers backward search
            slots[1],  // in unsorted tail
            slots[55], // end of unsorted tail
            slots[60], // written without prev entry -> ZERO
            slots[61], // unwritten -> saved_box
            slots[0],  // jump to start (unwritten)
            slots[40],
            SlotId(999),
        ];
        check_all(&st, &slots);
        check_all(&st, &mixed);
        assert_eq!(st.prev_boxes_sorted_len.get(), 20);

        // 3. 17th tail item triggers a single sort in `prev_boxes_cursor` without `BorrowMutError`.
        write_slot(&mut st, slots[56]);
        check_all(&st, &mixed);
        assert_eq!(st.prev_boxes_sorted_len.get(), st.prev_boxes.borrow().len());
        assert!(st.prev_boxes.borrow().windows(2).all(|w| w[0].0 < w[1].0));
        check_all(&st, &slots);

        // 4. `PartialFlattening` keeps `prev_boxes` append-only and unsorted past 16 tail items.
        let (mut st, slots) = make_store(48);
        write_slot(&mut st, slots[20]);
        write_slot(&mut st, slots[30]);
        st.begin_partial_commit([slots[0]]);
        write_slot(&mut st, slots[25]);
        for i in 1..=17 {
            write_slot(&mut st, slots[i]);
        }
        let head: Vec<u32> = st.prev_boxes.borrow()[..3].iter().map(|&(k, _)| k).collect();
        check_all(&st, &slots);
        check_all(&st, &[slots[30], slots[25], slots[1], slots[17], slots[40], slots[20]]);
        assert_eq!(st.prev_boxes_sorted_len.get(), 2);
        assert_eq!(
            st.prev_boxes.borrow()[..3].iter().map(|&(k, _)| k).collect::<Vec<_>>(),
            head
        );
        st.abort_partial_commit();
        check_all(&st, &[slots[20], slots[25], slots[30], slots[40]]);
    }
}
