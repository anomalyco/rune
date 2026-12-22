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
        }
        reserve_quarter_octave(&mut self.curr_live_slots, 1);
        self.curr_live_slots.push(s);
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
            &mut |_, _| {},
            &mut |_: &[u32]| {},
            &mut on_move,
        );
    }
}
