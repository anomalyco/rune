//! Parked subtree splicing and batch rekey-reuse helpers for [`LayoutStore`].

use crate::style::LayoutStyle;

use super::commit::ReconcileMode;
use super::slot::{COMMIT_DIRTY_BIT, SlotId, reserve_quarter_octave};
use super::{CommitPhase, LayoutStore, PARKED, PARKED_STAGED, ParkedSlotLayout, UNMOUNTED, is_mounted};

impl LayoutStore {
    pub fn rekey_and_reuse_batch(
        &mut self,
        items: impl ExactSizeIterator<Item = (u64, u64, SlotId, u32)> + Clone,
    ) {
        debug_assert_ne!(
            self.phase,
            CommitPhase::PartialFlattening,
            "rekey_and_reuse_batch requires a full commit",
        );
        for (old_key, _, slot, _) in items.clone() {
            let removed = self.key_remove(old_key);
            debug_assert_eq!(removed, Some(slot.0));
            self.slot_keys[slot.0 as usize] = 0;
            if old_key == 0 {
                self.zero_key_slot = None;
            }
        }
        for (_, new_key, slot, node_idx) in items {
            if let Some(stale) = self.key_remove(new_key) {
                let si = stale as usize;
                let stale_node_idx = self.node_idx[si];
                let was_prev_live = self.born_commit[si] != self.commit_gen;
                if was_prev_live || stale_node_idx == PARKED_STAGED {
                    self.record_retired_slot(new_key, stale);
                }
                self.clear_slot(stale);
                if stale_node_idx == PARKED {
                    self.parked_count -= 1;
                    self.adopted_parked = true;
                } else if stale_node_idx == PARKED_STAGED {
                    self.staged_parked_count -= 1;
                } else if was_prev_live {
                    if is_mounted(stale_node_idx) {
                        self.visited_existing = self.visited_existing.saturating_sub(1);
                    }
                    self.prev_live = self.prev_live.saturating_sub(1);
                }
                self.node_idx[si] = UNMOUNTED;
                self.slot_keys[si] = 0;
                if new_key == 0 {
                    self.zero_key_slot = None;
                }
                self.free.push(stale);
            }
            self.key_insert(new_key, slot.0);
            self.slot_keys[slot.0 as usize] = new_key;
            if new_key == 0 {
                self.zero_key_slot = Some(slot.0);
            }
            self.reuse_slot(slot, node_idx);
        }
    }

    pub fn splice_parked_subtree<T>(
        &mut self,
        nodes: &mut [T],
        node_idx_base: u32,
        styles: &[LayoutStyle],
        measures: &[(u32, u64)],
        child_ends: &[u32],
        children: &[u32],
        warm_layouts: Option<&[ParkedSlotLayout]>,
        key_of: impl Fn(&T) -> u64,
        slot_of: impl Fn(&T) -> SlotId,
        set_slot: impl Fn(&mut T, SlotId),
    ) -> (SlotId, bool) {
        self.clear_cull_column_caches();
        let len = nodes.len();
        debug_assert!(len > 0 && styles.len() == len && child_ends.len() == len);
        const STACK_DIRTY_WORDS: usize = 32;
        const STACK_DIRTY_NODES: usize = STACK_DIRTY_WORDS * 64;
        let mut dirty_stack = [0u64; STACK_DIRTY_WORDS];
        let mut dirty_heap: Vec<u64> =
            if len > STACK_DIRTY_NODES { vec![0u64; len.div_ceil(64)] } else { Vec::new() };
        let dirty_words: &mut [u64] =
            if len > STACK_DIRTY_NODES { &mut dirty_heap } else { &mut dirty_stack };
        let mut m_cursor = measures.len();
        for k in (0..len).rev() {
            let child_mark = self.begin_children();
            let c_start = if k == 0 { 0 } else { child_ends[k - 1] as usize };
            let mut children_dirty = false;
            for &c in &children[c_start..child_ends[k] as usize] {
                let ci = c as usize;
                self.push_child(slot_of(&nodes[ci]));
                if (dirty_words[ci >> 6] & (1u64 << (ci & 63))) != 0 {
                    children_dirty = true;
                }
            }
            let measure = if m_cursor > 0 && measures[m_cursor - 1].0 as usize == k {
                m_cursor -= 1;
                Some(measures[m_cursor].1)
            } else {
                None
            };
            let warm = warm_layouts.map(|w| &w[k]);
            let (slot, dirty) = self.reconcile_node(
                key_of(&nodes[k]),
                None,
                node_idx_base + k as u32,
                styles[k].clone(),
                measure,
                child_mark,
                children_dirty,
                ReconcileMode::Parked(warm),
            );
            set_slot(&mut nodes[k], slot);
            if dirty {
                dirty_words[k >> 6] |= 1u64 << (k & 63);
            }
        }
        (slot_of(&nodes[0]), (dirty_words[0] & 1) != 0)
    }

    #[inline]
    fn detach_slot_for_park(
        &mut self,
        slot: SlotId,
        is_root: bool,
        clear_cache: bool,
        target_state: u32,
    ) -> bool {
        let idx = slot.0 as usize;
        self.caches[idx].strip_overflow_measures(
            &mut self.cache_overflow[idx],
            &mut self.cache_overflows,
        );
        let had_grid_info =
            !self.grid_infos.is_empty() && self.grid_infos.remove(&(slot.0 as u64)).is_some();
        if !self.uniform_grids.is_empty() {
            self.uniform_grids.remove(&(slot.0 as u64));
        }
        self.invalidate_cull_column_slot(slot.0);
        let cleared = if clear_cache || had_grid_info || self.caches[idx].is_empty() {
            self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
            true
        } else {
            false
        };
        if is_root {
            self.clear_hidden_cleared_ancestors(slot.0);
            self.parents[idx] = UNMOUNTED;
        }
        self.node_idx[idx] = target_state;
        cleared
    }

    fn propagate_parked_cache_clears(
        &mut self,
        slots: &[SlotId],
        is_root: &impl Fn(usize) -> bool,
        target_state: u32,
    ) {
        for (k, &slot) in slots.iter().enumerate().rev() {
            if is_root(k) {
                continue;
            }
            let idx = slot.0 as usize;
            if self.node_idx.get(idx).copied() != Some(target_state)
                || !self.caches[idx].is_empty()
            {
                continue;
            }
            let mut cur = self.parents[idx];
            while cur != UNMOUNTED {
                let ci = cur as usize;
                if self.node_idx.get(ci).copied() != Some(target_state)
                    || self.caches[ci].is_empty()
                {
                    break;
                }
                self.caches[ci].clear(&mut self.cache_overflow[ci], &mut self.cache_overflows);
                cur = self.parents[ci];
            }
        }
    }

    /// Transitions eligible `UNMOUNTED` slots into `PARKED_STAGED` before `finish_flatten` so
    /// their styles, caches, boxes, and child slices stay resident while remaining excluded from
    /// `live_count()`.
    ///
    /// Strips overflow measure entries, clears caches for slots where `clear_cache(k)` is true or
    /// that retain `grid_infos`, drops `uniform_grids` entries, clears `parents[s]` on detached
    /// subtree roots (`is_root(k)`), and enforces the warm-ancestor invariant within `slots`.
    pub fn stage_park_slots(
        &mut self,
        slots: &[SlotId],
        is_root: impl Fn(usize) -> bool,
        clear_cache: impl Fn(usize) -> bool,
    ) {
        debug_assert_eq!(self.phase, CommitPhase::Flattening);
        let mut any_cleared = false;
        for (k, &slot) in slots.iter().enumerate() {
            let idx = slot.0 as usize;
            debug_assert!(idx < self.meta.len());
            debug_assert_eq!(self.node_idx[idx], UNMOUNTED);
            any_cleared |=
                self.detach_slot_for_park(slot, is_root(k), clear_cache(k), PARKED_STAGED);
            self.staged_parked_count += 1;
        }
        if any_cleared {
            self.propagate_parked_cache_clears(slots, &is_root, PARKED_STAGED);
        }
    }

    /// Promotes `PARKED_STAGED` slots to `PARKED` once their staged entry is committed.
    pub fn commit_staged_park_slots(&mut self, slots: &[SlotId]) {
        for &slot in slots {
            if let Some(entry) = self.node_idx.get_mut(slot.0 as usize)
                && *entry == PARKED_STAGED
            {
                *entry = PARKED;
                self.staged_parked_count -= 1;
                self.parked_count += 1;
            }
        }
    }

    /// Re-attaches resident `PARKED` slots back into the active commit starting at
    /// `first_node_idx` without re-inserting keys, cloning styles, or copying child slices.
    pub fn unpark_slots(&mut self, slots: &[SlotId], first_node_idx: u32) {
        debug_assert_eq!(self.phase, CommitPhase::Flattening);
        reserve_quarter_octave(&mut self.curr_live_slots, slots.len());
        let track_grids = !self.uniform_grids.is_empty();
        for (k, &slot) in slots.iter().enumerate() {
            let idx = slot.0 as usize;
            debug_assert!(idx < self.meta.len());
            debug_assert_eq!(self.node_idx[idx], PARKED);
            let next_idx = first_node_idx + k as u32;
            debug_assert!(is_mounted(next_idx));
            self.node_idx[idx] = next_idx;
            self.born_commit[idx] = self.commit_gen;
            self.parked_count -= 1;
            self.curr_live_slots.push(slot.0);
            if track_grids && !self.meta[idx].is_commit_dirty() {
                self.meta[idx].len_and_flags |= COMMIT_DIRTY_BIT;
                self.commit_dirty_slots.push(slot.0);
            }
            self.mark_box_written(idx);
        }
    }

    /// Returns slots previously unparked during a discarded committing pass back to `PARKED` so a
    /// same-commit retry can warm-splice them again.
    ///
    /// Runs the same per-slot cache/grid cleanup and upward warm-ancestor invalidation as
    /// [`Self::stage_park_slots`] so artifacts populated by a discarded `solve` (overflow measure
    /// entries, `grid_infos`, `uniform_grids`, auto line-widget caches, or warm ancestors above
    /// cleared children) never linger on `PARKED` slots.
    pub fn repark_slots(
        &mut self,
        slots: &[SlotId],
        key_of: impl Fn(usize) -> u64,
        is_root: impl Fn(usize) -> bool,
        clear_cache: impl Fn(usize) -> bool,
    ) {
        let mut any_cleared = false;
        for (k, &slot) in slots.iter().enumerate() {
            let idx = slot.0 as usize;
            if self.slot_owns_key(key_of(k), slot)
                && self.node_idx.get(idx).copied().is_some_and(is_mounted)
            {
                any_cleared |= self.detach_slot_for_park(slot, is_root(k), clear_cache(k), PARKED);
                self.parked_count += 1;
            }
        }
        if any_cleared {
            self.propagate_parked_cache_clears(slots, &is_root, PARKED);
        }
    }

    /// Frees resident `PARKED` slots whose owning key still matches `key`, returning their child
    /// spans to `child_free` and their slot indices to `free`.
    pub fn release_parked_slots(&mut self, items: impl IntoIterator<Item = (u64, SlotId)>) {
        self.release_detached_slots(items, PARKED);
    }

    /// Frees resident `PARKED_STAGED` slots from a discarded or rejected staged entry.
    pub fn release_staged_park_slots(&mut self, items: impl IntoIterator<Item = (u64, SlotId)>) {
        self.release_detached_slots(items, PARKED_STAGED);
    }

    fn release_detached_slots(
        &mut self,
        items: impl IntoIterator<Item = (u64, SlotId)>,
        expected_state: u32,
    ) {
        for (key, slot) in items {
            let s = slot.0;
            let idx = s as usize;
            if !self.slot_owns_key(key, slot)
                || self.node_idx.get(idx).copied() != Some(expected_state)
            {
                continue;
            }
            if expected_state == PARKED {
                self.parked_count -= 1;
            } else {
                self.staged_parked_count -= 1;
            }
            if expected_state == PARKED_STAGED {
                self.record_retired_slot(key, s);
            }
            self.key_remove(key);
            self.clear_slot(s);
            self.node_idx[idx] = UNMOUNTED;
            self.slot_keys[idx] = 0;
            if key == 0 {
                self.zero_key_slot = None;
            }
            self.free.push(s);
        }
    }
}
