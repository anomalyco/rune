#![forbid(unsafe_code)]
//! Slot lifecycle helpers (`EXITING`, key-to-slot allocation/lookup, and remap compaction) on
//! [`LayoutStore`].

use crate::cache::{CompactCache, NO_OVERFLOW};
use crate::style::LayoutStyle;

use super::slot::{BoxLayout, MUTATED_BIT, SlotId, SlotMeta, reserve_quarter_octave};
use super::{CommitPhase, EXITING, LayoutStore, PARKED, PARKED_STAGED, UNMOUNTED, is_mounted};

impl LayoutStore {
    /// Total length of the parallel SoA slot arrays (including live, detached, and free slots).
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    #[doc(hidden)]
    pub fn slot_len(&self) -> usize {
        self.meta.len()
    }

    /// Number of resident slots currently marked `EXITING`.
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    #[doc(hidden)]
    pub fn exiting_count(&self) -> usize {
        self.exiting_count
    }

    /// Looks up the resident [`SlotId`] bound to `key` across `dense_by_key` and `sparse_by_key`.
    #[inline]
    #[doc(hidden)]
    pub fn slot_of_key(&self, key: u64) -> Option<SlotId> {
        self.key_get(key).map(SlotId)
    }

    /// Returns the existing [`SlotId`] bound to `key`, or allocates a fresh slot (popping from the
    /// free list before growing the parallel SoA arrays) and registers `key` on it.
    ///
    /// Newly allocated slots start mounted with an empty [`LayoutStyle`] and `MUTATED_BIT` set so
    /// a subsequent `sync_node` treats them as unmeasured and `trim_in_place` never truncates them.
    #[inline]
    #[doc(hidden)]
    pub fn alloc_slot_for_key(&mut self, key: u64) -> SlotId {
        if let Some(existing) = self.key_get(key) {
            return SlotId(existing);
        }
        let (s, reused_free) = match self.free.pop() {
            Some(free_s) => {
                if self.free.len() < self.committed_free_len {
                    self.committed_free_len = self.free.len();
                }
                (free_s, true)
            }
            None => (self.meta.len() as u32, false),
        };
        debug_assert!(is_mounted(s));
        let meta = SlotMeta { child_start: 0, len_and_flags: MUTATED_BIT };
        let idx = s as usize;
        if reused_free {
            self.invalidate_cull_column_slot(s);
            self.mark_box_written(idx);
            self.meta[idx] = meta;
            self.styles[idx] = LayoutStyle::default();
            self.caches[idx] = CompactCache::new();
            self.boxes[idx] = BoxLayout::ZERO;
            self.leaf_hashes[idx] = 0;
            self.cache_overflow[idx] = NO_OVERFLOW;
            self.born_commit[idx] = self.commit_gen;
            self.node_idx[idx] = s;
            self.slot_keys[idx] = key;
            self.parents[idx] = UNMOUNTED;
        } else {
            reserve_quarter_octave(&mut self.meta, 1);
            reserve_quarter_octave(&mut self.styles, 1);
            reserve_quarter_octave(&mut self.caches, 1);
            reserve_quarter_octave(&mut self.boxes, 1);
            reserve_quarter_octave(&mut self.leaf_hashes, 1);
            reserve_quarter_octave(&mut self.cache_overflow, 1);
            reserve_quarter_octave(&mut self.born_commit, 1);
            reserve_quarter_octave(&mut self.node_idx, 1);
            reserve_quarter_octave(&mut self.slot_keys, 1);
            reserve_quarter_octave(&mut self.parents, 1);
            self.meta.push(meta);
            self.styles.push(LayoutStyle::default());
            self.caches.push(CompactCache::new());
            self.boxes.push(BoxLayout::ZERO);
            self.leaf_hashes.push(0);
            self.cache_overflow.push(NO_OVERFLOW);
            self.born_commit.push(self.commit_gen);
            self.node_idx.push(s);
            self.slot_keys.push(key);
            self.parents.push(UNMOUNTED);
            self.mark_new_box_written(idx);
        }
        if self.phase == CommitPhase::PartialFlattening {
            if reused_free {
                self.partial.reused_free_slots.push(s);
            }
            self.partial.born_slots.push(s);
            self.partial.deferred_live_slots.push(s);
        } else {
            reserve_quarter_octave(&mut self.curr_live_slots, 1);
            self.curr_live_slots.push(s);
        }
        self.mutated_slots.push(s);
        self.key_insert(key, s);
        if key == 0 {
            self.zero_key_slot = Some(s);
        }
        self.debug_assert_soa_len();
        SlotId(s)
    }

    /// Marks a resident `slot` as `EXITING`, keeping its slot, key binding, and resolved
    /// [`BoxLayout`] alive across commits and compaction while releasing its [`CompactCache`] and
    /// cold [`LayoutStyle`] overflow immediately.
    ///
    /// Out-of-bounds, free (unowned), and already-`EXITING` slots are no-ops.
    #[inline]
    #[doc(hidden)]
    pub fn mark_slot_exiting(&mut self, slot: SlotId) {
        let s = slot.0;
        let idx = s as usize;
        if idx >= self.meta.len() {
            return;
        }
        let prev = self.node_idx[idx];
        if prev == EXITING {
            return;
        }
        let key = self.slot_keys[idx];
        if key == 0 && self.zero_key_slot != Some(s) {
            return;
        }
        let is_preexisting_partial = self.phase == CommitPhase::PartialFlattening
            && idx < self.partial.saved_meta_len
            && self.born_commit[idx] != self.commit_gen;
        if is_preexisting_partial {
            self.record_partial_slot_undo(s);
            self.partial_clear_cache(idx);
            let old_style = core::mem::take(&mut self.styles[idx]);
            self.partial.style_undo.push((s, old_style));
            if !self.grid_infos.is_empty()
                && let Some(info) = self.grid_infos.remove(&(s as u64))
            {
                self.partial.grid_info_undo.push((s as u64, info));
            }
            if !self.uniform_grids.is_empty()
                && let Some(ug) = self.uniform_grids.remove(&(s as u64))
            {
                self.partial.uniform_grid_undo.push((s as u64, ug));
            }
        } else {
            self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
            self.styles[idx] = LayoutStyle::default();
            if !self.grid_infos.is_empty() {
                self.grid_infos.remove(&(s as u64));
            }
            if !self.uniform_grids.is_empty() {
                self.uniform_grids.remove(&(s as u64));
            }
        }
        if self.phase == CommitPhase::Flattening && self.born_commit[idx] != self.commit_gen {
            self.full_undo.state_undo.push((s, prev));
        }
        self.invalidate_cull_column_slot(s);
        if prev == PARKED {
            self.parked_count -= 1;
        } else if prev == PARKED_STAGED {
            self.staged_parked_count -= 1;
        }
        self.exiting_count += 1;
        self.node_idx[idx] = EXITING;
    }

    /// Returns `true` when `slot` is in bounds and currently marked `EXITING`.
    #[inline]
    #[doc(hidden)]
    pub fn is_slot_exiting(&self, slot: SlotId) -> bool {
        self.node_idx.get(slot.0 as usize).copied() == Some(EXITING)
    }

    /// Compacts all resident slots (mounted, `PARKED`, `PARKED_STAGED`, and `EXITING`) into a
    /// contiguous `0..resident_count()` prefix and calls `on_move(old_slot, new_slot)` for every
    /// slot whose index changed (`old_slot != new_slot`).
    #[inline]
    #[doc(hidden)]
    pub fn compact_slots_with_remap<F: FnMut(SlotId, SlotId)>(&mut self, mut on_move: F) {
        debug_assert_eq!(self.phase, CommitPhase::BetweenCommits);
        if self.phase != CommitPhase::BetweenCommits {
            return;
        }
        let resident = self.resident_count();
        if resident == 0 && self.meta.is_empty() {
            return;
        }
        self.compact_slots_inner(
            false,
            resident,
            None,
            false,
            &mut |_, _| {},
            &mut |_: &[u32]| {},
            &mut on_move,
            None,
        );
    }

    /// Unconditionally compacts all resident slots (mounted, `PARKED`, `PARKED_STAGED`, and
    /// `EXITING`) into `0..resident_count()`, calling `remap_parked` when any parked slots are
    /// resident and `on_remap(&remap_table, new_slot_len)` unconditionally whenever compaction
    /// runs (even when `parked_count + staged_parked_count == 0`).
    ///
    /// `remap_table[old_slot]` holds the destination `u32` slot index or `u32::MAX` (`UNMOUNTED`)
    /// for dead/free slots. When `remap_mounted_node_idx` is `true`, mounted slots have their
    /// stored `node_idx` updated to `new_slot` while `PARKED`, `PARKED_STAGED`, and `EXITING`
    /// sentinels remain unchanged.
    #[inline]
    #[doc(hidden)]
    pub fn compact_with_remap_table<F: FnMut(&[u32], usize)>(
        &mut self,
        root: Option<&mut SlotId>,
        remap_mounted_node_idx: bool,
        remap_parked: impl FnOnce(&[u32]),
        mut on_remap: F,
    ) {
        debug_assert_eq!(self.phase, CommitPhase::BetweenCommits);
        if self.phase != CommitPhase::BetweenCommits {
            return;
        }
        let resident = self.resident_count();
        if resident == 0 && self.meta.is_empty() {
            return;
        }
        let mut remap_parked = Some(remap_parked);
        self.compact_slots_inner(
            false,
            resident,
            root,
            remap_mounted_node_idx,
            &mut |_, _| {},
            &mut |table: &[u32]| {
                if let Some(f) = remap_parked.take() {
                    f(table);
                }
            },
            &mut |_, _| {},
            Some(&mut on_remap),
        );
    }

    /// Compacts slots when sparse (matching [`Self::compact_if_sparse_with_parked`]), invoking
    /// `on_remap(&remap_table, new_slot_len)` unconditionally whenever compaction runs and
    /// `remap_parked` when any parked slots are resident.
    #[inline]
    #[doc(hidden)]
    pub fn compact_if_sparse_with_remap_table<F: FnMut(&[u32], usize)>(
        &mut self,
        root: Option<&mut SlotId>,
        remap_mounted_node_idx: bool,
        remap_parked: impl FnOnce(&[u32]),
        mut on_remap: F,
    ) {
        debug_assert_eq!(self.phase, CommitPhase::BetweenCommits);
        if self.phase != CommitPhase::BetweenCommits {
            return;
        }
        let mut remap_parked = Some(remap_parked);
        self.compact_with_root_and_parked_ext(
            root,
            remap_mounted_node_idx,
            &mut |_, _| {},
            &mut |table: &[u32]| {
                if let Some(f) = remap_parked.take() {
                    f(table);
                }
            },
            Some(&mut on_remap),
        );
    }

    /// Trims and optionally compacts slots (matching [`Self::trim_with_parked`]), invoking
    /// `on_remap(&remap_table, new_slot_len)` unconditionally whenever compaction runs (or when
    /// clearing a non-empty all-dead store to `0`) and `remap_parked` when any parked slots are
    /// resident.
    #[inline]
    #[doc(hidden)]
    pub fn trim_with_remap_table<F: FnMut(&[u32], usize)>(
        &mut self,
        idle_rest: bool,
        root: Option<&mut SlotId>,
        remap_mounted_node_idx: bool,
        remap_parked: impl FnOnce(&[u32]),
        mut on_remap: F,
    ) {
        let mut remap_parked = Some(remap_parked);
        self.trim_with_parked_ext(
            idle_rest,
            root,
            remap_mounted_node_idx,
            &mut |_, _| {},
            &mut |table: &[u32]| {
                if let Some(f) = remap_parked.take() {
                    f(table);
                }
            },
            Some(&mut on_remap),
        );
    }

    /// Collects unvisited `prev_live_slots` (still `UNMOUNTED` with a live owning key) into
    /// `staged_retire` without freeing them yet, keeping `phase` in `Flattening` until either
    /// [`Self::commit_staged_retire`] frees them or [`Self::abort_full_commit`] restores them.
    #[doc(hidden)]
    pub fn stage_unvisited_retire(&mut self) {
        self.clear_commit_dirty_slots();
        self.staged_retire.clear();
        if self.visited_existing == self.prev_live {
            return;
        }
        for i in 0..self.prev_live_slots.len() {
            let s = self.prev_live_slots[i];
            let idx = s as usize;
            if self.node_idx.get(idx).copied() != Some(UNMOUNTED) {
                continue;
            }
            let key = self.slot_keys[idx];
            if key == 0 && self.zero_key_slot != Some(s) {
                continue;
            }
            self.staged_retire.push(SlotId(s));
        }
    }

    /// Returns the slots currently queued for retirement by [`Self::stage_unvisited_retire`].
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    #[doc(hidden)]
    pub fn staged_retire_slots(&self) -> &[SlotId] {
        &self.staged_retire
    }

    /// Restores every slot overwritten since the last [`Self::clear_box_written`] back to its
    /// saved pre-commit `BoxLayout` and clears the dirty-box bitset.
    #[inline]
    #[doc(hidden)]
    pub fn restore_and_clear_prev_boxes(&mut self) {
        self.restore_prev_boxes();
    }

    /// Bitset of slots whose computed box has been written since [`Self::clear_box_written`].
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    #[doc(hidden)]
    pub fn box_written_slots(&self) -> &[u64] {
        &self.box_written_slots
    }

    /// Frees every slot queued by [`Self::stage_unvisited_retire`] and returns `phase` to
    /// `BetweenCommits`, matching [`Self::finish_flatten`].
    #[doc(hidden)]
    pub fn commit_staged_retire(&mut self) {
        self.phase = CommitPhase::BetweenCommits;
        self.full_undo.clear();
        for i in 0..self.staged_retire.len() {
            let s = self.staged_retire[i].0;
            let idx = s as usize;
            if self.node_idx.get(idx).copied() != Some(UNMOUNTED) {
                continue;
            }
            let key = self.slot_keys[idx];
            if key == 0 && self.zero_key_slot != Some(s) {
                continue;
            }
            self.record_retired_slot(key, s);
            self.key_remove(key);
            self.clear_slot(s);
            self.slot_keys[idx] = 0;
            if key == 0 {
                self.zero_key_slot = None;
            }
            self.free.push(s);
        }
        self.staged_retire.clear();
    }

    /// Aborts an in-flight full commit (before [`Self::commit_staged_retire`]): discards staged
    /// retirements, restores detached-slot transitions (`PARKED`, `PARKED_STAGED`, `EXITING`),
    /// frees slots newly allocated in this commit, truncates newly appended SoA tail slots back
    /// to their pre-commit length, and restores surviving `prev_live_slots` with `node_idx[s] = s`.
    #[doc(hidden)]
    pub fn abort_full_commit(&mut self) {
        debug_assert_eq!(self.phase, CommitPhase::Flattening);
        if self.phase != CommitPhase::Flattening {
            return;
        }
        self.clear_commit_dirty_slots();
        self.staged_retire.clear();
        let commit_gen = self.commit_gen;
        let saved_meta_len = self.full_undo.saved_meta_len;
        let saved_adopted_parked = self.full_undo.saved_adopted_parked;
        for (s, prev_state) in self.full_undo.state_undo.drain(..).rev() {
            let idx = s as usize;
            if idx >= self.meta.len() {
                continue;
            }
            let cur = self.node_idx[idx];
            let key = self.slot_keys[idx];
            if cur == UNMOUNTED && key == 0 && self.zero_key_slot != Some(s) {
                continue;
            }
            // Clear `born_commit` before the `cur == prev_state` check so a resurrected detached
            // slot that later returned to `prev_state` is not misclassified as newly born below.
            if self.born_commit[idx] == commit_gen {
                self.born_commit[idx] = 0;
            }
            if cur == prev_state {
                continue;
            }
            if cur == PARKED {
                self.parked_count -= 1;
            } else if cur == PARKED_STAGED {
                self.staged_parked_count -= 1;
            } else if cur == EXITING {
                self.exiting_count -= 1;
            }
            if prev_state == PARKED {
                self.parked_count += 1;
            } else if prev_state == PARKED_STAGED {
                self.staged_parked_count += 1;
            } else if prev_state == EXITING {
                self.exiting_count += 1;
            }
            self.node_idx[idx] = prev_state;
        }

        let mut curr = core::mem::take(&mut self.curr_live_slots);
        for s in curr.drain(..).rev() {
            let idx = s as usize;
            if idx >= self.meta.len() || self.born_commit[idx] != commit_gen {
                continue;
            }
            let key = self.slot_keys[idx];
            if key == 0 && self.zero_key_slot != Some(s) {
                continue;
            }
            let cur = self.node_idx[idx];
            if cur == PARKED {
                self.parked_count -= 1;
            } else if cur == PARKED_STAGED {
                self.staged_parked_count -= 1;
            } else if cur == EXITING {
                self.exiting_count -= 1;
            }
            self.key_remove(key);
            self.clear_slot(s);
            self.node_idx[idx] = UNMOUNTED;
            self.slot_keys[idx] = 0;
            if key == 0 {
                self.zero_key_slot = None;
            }
            if idx < saved_meta_len {
                self.free.push(s);
            }
        }
        if self.meta.len() > saved_meta_len {
            self.meta.truncate(saved_meta_len);
            self.styles.truncate(saved_meta_len);
            self.caches.truncate(saved_meta_len);
            self.boxes.truncate(saved_meta_len);
            self.leaf_hashes.truncate(saved_meta_len);
            self.cache_overflow.truncate(saved_meta_len);
            self.born_commit.truncate(saved_meta_len);
            self.node_idx.truncate(saved_meta_len);
            self.slot_keys.truncate(saved_meta_len);
            self.parents.truncate(saved_meta_len);
            let keep_words = saved_meta_len.div_ceil(64);
            if self.box_written_slots.len() > keep_words {
                self.box_written_slots.truncate(keep_words);
            }
            self.scratch.height_mono.truncate(saved_meta_len);
            self.free.retain(|&s| (s as usize) < saved_meta_len);
            self.committed_free_len = self.committed_free_len.min(self.free.len());
            self.mutated_slots.retain(|&s| (s as usize) < saved_meta_len);
        }
        for &(s, _) in self.prev_boxes.get_mut().iter() {
            let idx = s as usize;
            if idx < saved_meta_len && !self.meta[idx].has_mutated() {
                self.meta[idx].len_and_flags |= MUTATED_BIT;
                self.mutated_slots.push(s);
            }
        }
        self.restore_prev_boxes();

        core::mem::swap(&mut self.prev_live_slots, &mut curr);
        self.curr_live_slots = curr;
        for &s in &self.curr_live_slots {
            let idx = s as usize;
            if idx >= self.meta.len()
                || matches!(self.node_idx[idx], PARKED | PARKED_STAGED | EXITING)
            {
                continue;
            }
            let key = self.slot_keys[idx];
            if key != 0 || self.zero_key_slot == Some(s) {
                self.node_idx[idx] = s;
            }
        }
        self.adopted_parked = saved_adopted_parked;
        self.full_undo.clear();
        self.clear_cull_column_caches();
        self.child_scratch.clear();
        self.prev_live = 0;
        self.visited_existing = 0;
        self.phase = CommitPhase::BetweenCommits;
        self.debug_assert_soa_len();
    }
}
