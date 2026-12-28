#![forbid(unsafe_code)]
//! Slot lifecycle helpers (`EXITING`, key-to-slot allocation/lookup, and remap compaction) on
//! [`LayoutStore`].

use crate::cache::{CompactCache, NO_OVERFLOW};
use crate::style::LayoutStyle;

use super::slot::{
    ANCESTORS_STALE_BIT, BoxLayout, DEFAULT_STYLE_FLAGS, MUTATED_BIT, SlotId, SlotMeta,
    encode_style_flags, reserve_quarter_octave,
};
use super::{
    CommitPhase, LayoutStore, STATE_EXITING, STATE_MOUNTED, STATE_PARKED, STATE_PARKED_EXITING,
    STATE_PARKED_STAGED, STATE_PARKED_STAGED_EXITING, STATE_UNMOUNTED, UNMOUNTED, is_mounted,
    is_valid_node_idx,
};

/// Initial slot state passed to [`LayoutStore::rehydrate_slots`] when rebuilding an empty store
/// to match an already-populated stable-`SlotId` tree (e.g. first commit after `release_hidden`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum RehydrateSlot {
    /// Unowned dead slot (added to the free list).
    Free,
    /// Present node that was live before `LayoutStore` was released (`STATE_MOUNTED` + `MUTATED_BIT`).
    Mounted(u64),
    /// Exiting node still alive in `TreeState` (`STATE_EXITING`).
    Exiting(u64),
}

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
        debug_assert!(is_valid_node_idx(s));
        let meta = SlotMeta { child_start: 0, len_and_flags: MUTATED_BIT | DEFAULT_STYLE_FLAGS };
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
            self.set_slot_state(idx, STATE_MOUNTED);
            if !self.custom_node_idx.is_empty() {
                self.custom_node_idx[idx] = s;
            }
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
            reserve_quarter_octave(&mut self.slot_state, 1);
            reserve_quarter_octave(&mut self.slot_keys, 1);
            reserve_quarter_octave(&mut self.parents, 1);
            self.meta.push(meta);
            self.styles.push(LayoutStyle::default());
            self.caches.push(CompactCache::new());
            self.boxes.push(BoxLayout::ZERO);
            self.leaf_hashes.push(0);
            self.cache_overflow.push(NO_OVERFLOW);
            self.born_commit.push(self.commit_gen);
            self.slot_state.push(STATE_MOUNTED);
            if !self.custom_node_idx.is_empty() {
                reserve_quarter_octave(&mut self.custom_node_idx, 1);
                self.custom_node_idx.push(s);
            }
            if (idx & 63) == 0 {
                self.mounted_bits.push(1);
            } else {
                self.mounted_bits[idx >> 6] |= 1u64 << (idx & 63);
            }
            self.slot_keys.push(key);
            self.parents.push(UNMOUNTED);
            self.mark_new_box_written(idx);
        }
        if self.phase == CommitPhase::PartialFlattening {
            if reused_free {
                self.partial.reused_free_slots.push(s);
            }
            self.partial.born_slots.push(s);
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
        let prev = self.slot_state[idx];
        if matches!(prev, STATE_EXITING | STATE_PARKED_EXITING | STATE_PARKED_STAGED_EXITING) {
            return;
        }
        let key = self.slot_keys[idx];
        if key == 0 && self.zero_key_slot != Some(s) {
            return;
        }
        let is_preexisting_partial = self.phase == CommitPhase::PartialFlattening
            && idx < self.partial.saved_meta_len
            && self.born_commit[idx] != self.commit_gen;
        if matches!(prev, STATE_PARKED | STATE_PARKED_STAGED) {
            if is_preexisting_partial {
                self.record_partial_slot_undo(s);
            } else if self.phase == CommitPhase::Flattening && self.born_commit[idx] != self.commit_gen {
                self.full_undo.state_undo.push((s, prev));
            }
            self.slot_state[idx] = if prev == STATE_PARKED {
                STATE_PARKED_EXITING
            } else {
                STATE_PARKED_STAGED_EXITING
            };
            return;
        }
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
            if !self.uniform_grids.is_empty() {
                self.remove_uniform_grid(s as u64);
            }
        } else {
            self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
            self.styles[idx] = LayoutStyle::default();
            if !self.grid_infos.is_empty() {
                self.grid_infos.remove(&(s as u64));
            }
            if self.has_uniform_grid_tracking() {
                self.evict_uniform_grid_unjournaled(s as u64);
            }
        }
        self.meta[idx].set_style_flags(DEFAULT_STYLE_FLAGS);
        if self.phase == CommitPhase::Flattening && self.born_commit[idx] != self.commit_gen {
            self.full_undo.state_undo.push((s, prev));
        }
        self.invalidate_cull_column_slot(s);
        self.exiting_count += 1;
        self.set_slot_state(idx, STATE_EXITING);
    }

    /// Returns `true` when `slot` is in bounds and currently marked `EXITING`.
    #[inline]
    #[doc(hidden)]
    pub fn is_slot_exiting(&self, slot: SlotId) -> bool {
        matches!(
            self.slot_state.get(slot.0 as usize).copied(),
            Some(STATE_EXITING | STATE_PARKED_EXITING | STATE_PARKED_STAGED_EXITING)
        )
    }

    /// Returns `true` when `slot` is in bounds and currently mounted in the active commit.
    #[inline]
    #[doc(hidden)]
    pub fn is_slot_mounted(&self, slot: SlotId) -> bool {
        self.slot_state.get(slot.0 as usize).copied().is_some_and(is_mounted)
    }

    /// Deterministically shuffles the free-slot list using a seeded SplitMix64 PRNG so tests can
    /// verify that layout, paint, hit-testing, focus, and a11y outputs are independent of `SlotId`
    /// allocation order.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn shuffle_free_slots_for_test(&mut self, seed: u64) {
        let len = self.free.len();
        if len <= 1 {
            return;
        }
        let mut state = seed;
        let mut next_u64 = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        for i in (1..len).rev() {
            let j = (next_u64() as usize) % (i + 1);
            self.free.swap(i, j);
        }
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

    /// Collects unvisited `prev_mounted_bits` (still `STATE_UNMOUNTED` with a live owning key)
    /// into `staged_retire` without freeing them yet, keeping `phase` in `Flattening` until either
    /// [`Self::commit_staged_retire`] frees them or [`Self::abort_full_commit`] restores them.
    #[doc(hidden)]
    pub fn stage_unvisited_retire(&mut self) {
        self.clear_commit_dirty_slots();
        self.staged_retire.clear();
        if self.visited_existing == self.prev_live {
            return;
        }
        for wi in 0..self.prev_mounted_bits.len() {
            let curr = self.mounted_bits.get(wi).copied().unwrap_or(0);
            let mut unvisited = self.prev_mounted_bits[wi] & !curr;
            while unvisited != 0 {
                let idx = (wi << 6) + unvisited.trailing_zeros() as usize;
                unvisited &= unvisited - 1;
                if self.slot_state.get(idx).copied() != Some(STATE_UNMOUNTED) {
                    continue;
                }
                let s = idx as u32;
                let key = self.slot_keys[idx];
                if key == 0 && self.zero_key_slot != Some(s) {
                    continue;
                }
                self.staged_retire.push(SlotId(s));
            }
        }
    }

    /// Returns the slots currently queued for retirement by [`Self::stage_unvisited_retire`].
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    #[doc(hidden)]
    pub fn staged_retire_slots(&self) -> &[SlotId] {
        &self.staged_retire
    }

    /// Restores every slot overwritten since the last [`Self::clear_box_written`] back to its
    /// saved pre-commit `BoxLayout`, invalidates affected layout/ancestor caches and cull column
    /// caches so a subsequent retry cannot cache-hit with restored boxes, and clears the dirty-box
    /// bitset.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn restore_and_clear_prev_boxes(&mut self) {
        let meta_len = self.meta.len();
        let prev_len = self.prev_boxes.get_mut().len();
        for i in 0..prev_len {
            let mut cur = self.prev_boxes.get_mut()[i].0 as usize;
            if cur >= meta_len {
                continue;
            }
            self.caches[cur].clear(&mut self.cache_overflow[cur], &mut self.cache_overflows);
            let mut p = self.parents[cur];
            for _ in 0..meta_len {
                if p == UNMOUNTED || (p as usize) >= meta_len {
                    break;
                }
                let pi = p as usize;
                if matches!(
                    self.caches[pi].clear(&mut self.cache_overflow[pi], &mut self.cache_overflows),
                    crate::types::ClearState::AlreadyEmpty
                ) {
                    break;
                }
                cur = pi;
                p = self.parents[cur];
            }
        }
        self.clear_cull_column_caches();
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
        for (start, len) in self.full_undo.deferred_child_frees.drain(..) {
            if let Some(cls) = super::child_size_class(len) {
                self.child_free[cls].push(start);
            }
        }
        self.full_undo.clear();
        for i in 0..self.staged_retire.len() {
            let s = self.staged_retire[i].0;
            let idx = s as usize;
            if self.slot_state.get(idx).copied() != Some(STATE_UNMOUNTED) {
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
        self.sort_uncommitted_free_desc();
    }

    /// Sorts uncommitted entries in `self.free[self.committed_free_len..]` descending in place so
    /// `pop()` returns recycled slots in ascending pre-order without perturbing committed entries.
    #[inline]
    pub(super) fn sort_uncommitted_free_desc(&mut self) {
        let start = self.committed_free_len.min(self.free.len());
        if self.free.len() - start > 1 {
            self.free[start..].sort_unstable_by(|a, b| b.cmp(a));
        }
    }

    /// Aborts an in-flight full commit (before [`Self::commit_staged_retire`]): discards staged
    /// retirements, restores detached-slot transitions (`PARKED`, `PARKED_STAGED`, `EXITING`),
    /// frees slots newly allocated in this commit, truncates newly appended SoA tail slots back
    /// to their pre-commit length, and restores surviving `prev_mounted_bits` as mounted identity slots.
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
        let saved_has_custom_node_idx = self.full_undo.saved_has_custom_node_idx;
        for (s, prev_state) in self.full_undo.state_undo.drain(..).rev() {
            let idx = s as usize;
            if idx >= self.meta.len() {
                continue;
            }
            let cur = self.slot_state[idx];
            let key = self.slot_keys[idx];
            if cur == STATE_UNMOUNTED && key == 0 && self.zero_key_slot != Some(s) {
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
            match cur {
                STATE_PARKED | STATE_PARKED_EXITING => self.parked_count -= 1,
                STATE_PARKED_STAGED | STATE_PARKED_STAGED_EXITING => self.staged_parked_count -= 1,
                STATE_EXITING => self.exiting_count -= 1,
                _ => {}
            }
            match prev_state {
                STATE_PARKED | STATE_PARKED_EXITING => self.parked_count += 1,
                STATE_PARKED_STAGED | STATE_PARKED_STAGED_EXITING => self.staged_parked_count += 1,
                STATE_EXITING => self.exiting_count += 1,
                _ => {}
            }
            self.slot_state[idx] = prev_state;
        }

        for idx in (0..self.meta.len()).rev() {
            if self.born_commit[idx] != commit_gen {
                continue;
            }
            let s = idx as u32;
            let key = self.slot_keys[idx];
            if key == 0 && self.zero_key_slot != Some(s) {
                continue;
            }
            let cur = self.slot_state[idx];
            match cur {
                STATE_PARKED | STATE_PARKED_EXITING => self.parked_count -= 1,
                STATE_PARKED_STAGED | STATE_PARKED_STAGED_EXITING => self.staged_parked_count -= 1,
                STATE_EXITING => self.exiting_count -= 1,
                _ => {}
            }
            self.key_remove(key);
            self.clear_slot(s);
            self.slot_state[idx] = STATE_UNMOUNTED;
            self.slot_keys[idx] = 0;
            if key == 0 {
                self.zero_key_slot = None;
            }
            if idx < saved_meta_len {
                self.free.push(s);
            }
        }
        if !saved_has_custom_node_idx {
            self.custom_node_idx.clear();
        } else if self.custom_node_idx.len() > saved_meta_len {
            self.custom_node_idx.truncate(saved_meta_len);
        }
        if self.meta.len() > saved_meta_len {
            self.meta.truncate(saved_meta_len);
            self.styles.truncate(saved_meta_len);
            self.caches.truncate(saved_meta_len);
            self.boxes.truncate(saved_meta_len);
            self.leaf_hashes.truncate(saved_meta_len);
            self.cache_overflow.truncate(saved_meta_len);
            self.born_commit.truncate(saved_meta_len);
            self.slot_state.truncate(saved_meta_len);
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
        self.curr_children
            .truncate(self.full_undo.saved_curr_children_len);
        for (pos, val) in self.full_undo.child_undo.drain(..).rev() {
            self.curr_children[pos as usize] = val;
        }
        for (cls, start) in self.full_undo.popped_child_frees.drain(..).rev() {
            self.child_free[cls as usize].push(start);
        }
        self.dead_children = self.full_undo.saved_dead_children;
        for (key, info) in self.full_undo.grid_info_undo.drain(..).rev() {
            self.grid_infos.insert(key, info);
        }
        super::partial::replay_uniform_grid_undo(
            &mut self.uniform_grids,
            &mut self.full_undo.uniform_grid_undo,
        );
        let mut dirty_slots = core::mem::take(&mut self.child_scratch);
        dirty_slots.clear();
        for (s, style) in self.full_undo.style_undo.drain(..).rev() {
            let idx = s as usize;
            if idx < saved_meta_len {
                self.styles[idx] = style;
                dirty_slots.push(s);
            }
        }
        let saved_mut_len = self.full_undo.saved_mutated_slots_len.min(self.mutated_slots.len());
        for &s in &self.mutated_slots[saved_mut_len..] {
            let idx = s as usize;
            if idx < saved_meta_len {
                self.meta[idx].len_and_flags &= !(MUTATED_BIT | ANCESTORS_STALE_BIT);
            }
        }
        self.mutated_slots.truncate(saved_mut_len);
        for mut u in self.full_undo.slot_undo.drain(..).rev() {
            let idx = u.slot as usize;
            if idx < saved_meta_len {
                u.meta.clear_hidden_cleared();
                self.meta[idx] = u.meta;
                self.leaf_hashes[idx] = u.leaf_hash;
                self.born_commit[idx] = u.born_commit;
                dirty_slots.push(u.slot);
            }
        }
        for &s in &dirty_slots { self.meta[s as usize].set_style_flags(encode_style_flags(self.styles[s as usize].compute_style_flags())); }
        if self.hidden_cleared_count != 0 {
            for m in &mut self.meta { m.clear_hidden_cleared(); }
            self.hidden_cleared_count = 0;
        }
        debug_assert!(self.meta.len() > 4096 || self.meta.iter().all(|m| !m.is_hidden_cleared()));
        for (child, prev_parent) in self.full_undo.parent_undo.drain(..).rev() {
            if (child as usize) < saved_meta_len {
                self.parents[child as usize] = prev_parent;
            }
        }
        for s in dirty_slots.drain(..) {
            let mut cur = s as usize;
            if cur >= saved_meta_len {
                continue;
            }
            self.caches[cur].clear(&mut self.cache_overflow[cur], &mut self.cache_overflows);
            let mut p = self.parents[cur];
            for _ in 0..saved_meta_len {
                if p == UNMOUNTED || (p as usize) >= saved_meta_len {
                    break;
                }
                let pi = p as usize;
                let was_empty = matches!(
                    self.caches[pi].clear(&mut self.cache_overflow[pi], &mut self.cache_overflows),
                    crate::types::ClearState::AlreadyEmpty
                );
                if was_empty {
                    break;
                }
                cur = pi;
                p = self.parents[cur];
            }
        }
        self.child_scratch = dirty_slots;
        self.clear_prev_box_finals(saved_meta_len);
        self.restore_prev_boxes();

        core::mem::swap(&mut self.prev_mounted_bits, &mut self.mounted_bits);
        self.prev_mounted_bits.clear();
        let meta_len = self.meta.len();
        let words = meta_len.div_ceil(64);
        if self.mounted_bits.len() < words {
            self.mounted_bits.resize(words, 0);
        }
        self.truncate_mounted_bits(meta_len);
        let has_custom = !self.custom_node_idx.is_empty();
        for wi in 0..self.mounted_bits.len() {
            let mut w = self.mounted_bits[wi];
            let mut clean = w;
            while w != 0 {
                let bit = w.trailing_zeros() as usize;
                let idx = (wi << 6) + bit;
                w &= w - 1;
                if matches!(
                    self.slot_state[idx],
                    STATE_PARKED
                        | STATE_PARKED_EXITING
                        | STATE_PARKED_STAGED
                        | STATE_PARKED_STAGED_EXITING
                        | STATE_EXITING
                ) {
                    clean &= !(1u64 << bit);
                    continue;
                }
                let s = idx as u32;
                let key = self.slot_keys[idx];
                if key != 0 || self.zero_key_slot == Some(s) {
                    self.slot_state[idx] = STATE_MOUNTED;
                    if has_custom {
                        self.custom_node_idx[idx] = s;
                    }
                } else {
                    clean &= !(1u64 << bit);
                }
            }
            self.mounted_bits[wi] = clean;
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

    /// Rebuilds slot indices, key bindings, `mounted_bits`, `exiting_count`, and the free list on
    /// an empty store so the next commit allocates and retires against an existing stable-`SlotId`
    /// tree (such as after `RuntimeCore::release_hidden` replaced `LayoutStore` with capacity 0).
    ///
    /// Rehydrated mounted slots start with `MUTATED_BIT` and empty caches so `can_reuse` returns
    /// `false` and `sync_node` always re-syncs their style, children, and layout boxes.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn rehydrate_slots(
        &mut self,
        slot_len: usize,
        mut slot_at: impl FnMut(usize) -> RehydrateSlot,
    ) {
        debug_assert!(self.meta.is_empty(), "rehydrate_slots requires an empty LayoutStore");
        debug_assert_eq!(self.phase, CommitPhase::BetweenCommits);
        if slot_len == 0 || !self.meta.is_empty() {
            return;
        }
        self.reserve(slot_len);
        self.mounted_bits.resize(slot_len.div_ceil(64), 0);
        for idx in 0..slot_len {
            let s = idx as u32;
            debug_assert!(is_valid_node_idx(s));
            self.styles.push(LayoutStyle::default());
            self.caches.push(CompactCache::new());
            self.boxes.push(BoxLayout::ZERO);
            self.leaf_hashes.push(0);
            self.cache_overflow.push(NO_OVERFLOW);
            self.born_commit.push(0);
            self.parents.push(UNMOUNTED);
            match slot_at(idx) {
                RehydrateSlot::Free => {
                    self.meta.push(SlotMeta::EMPTY);
                    self.slot_state.push(STATE_UNMOUNTED);
                    self.slot_keys.push(0);
                    self.free.push(s);
                }
                RehydrateSlot::Mounted(key) => {
                    self.meta.push(SlotMeta {
                        child_start: 0,
                        len_and_flags: MUTATED_BIT | DEFAULT_STYLE_FLAGS,
                    });
                    self.slot_state.push(STATE_MOUNTED);
                    self.mounted_bits[idx >> 6] |= 1u64 << (idx & 63);
                    self.slot_keys.push(key);
                    self.mutated_slots.push(s);
                    self.key_insert(key, s);
                    if key == 0 {
                        self.zero_key_slot = Some(s);
                    }
                }
                RehydrateSlot::Exiting(key) => {
                    self.meta.push(SlotMeta::EMPTY);
                    self.slot_state.push(STATE_EXITING);
                    self.exiting_count += 1;
                    self.slot_keys.push(key);
                    self.key_insert(key, s);
                    if key == 0 {
                        self.zero_key_slot = Some(s);
                    }
                }
            }
        }
        self.free.reverse();
        self.committed_free_len = self.free.len();
        self.debug_assert_soa_len();
    }
}
