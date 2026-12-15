//! Flatten-pass reconciliation for [`LayoutStore`]: commit begin/end, post-order `sync_node`,
//! memoized slot reuse and rekeying, and `O(unmounted)` unvisited-slot recycling.

#![forbid(unsafe_code)]

use super::slot::{
    CHILD_LEN_MASK, COMMIT_DIRTY_BIT, HAS_CTX_BIT, INSET_MODE_MASK, reserve_quarter_octave,
};
use super::tables::{apply_parked_inset, clear_slot_resources};
use super::*;
use crate::cache::CompactCache;

impl LayoutStore {
    #[inline]
    fn clear_commit_dirty_slots(&mut self) {
        if !self.commit_dirty_slots.is_empty() {
            for idx in self.commit_dirty_slots.drain(..) {
                if let Some(s) = self.slots.get_mut(idx as usize) {
                    s.child_len_and_flags &= !COMMIT_DIRTY_BIT;
                }
            }
        }
        self.dirty_child_positions.clear();
    }

    #[inline(always)]
    fn dirty_child_positions_start(&self, child_mark: u32) -> usize {
        let mut start = self.dirty_child_positions.len();
        while start > 0 && self.dirty_child_positions[start - 1] >= child_mark {
            start -= 1;
        }
        start
    }

    /// Starts a new flatten pass, swapping the flat child and live-slot arenas without deallocating.
    #[inline]
    pub fn begin_commit(&mut self) {
        self.clear_commit_dirty_slots();
        self.phase = CommitPhase::Flattening;
        self.commit_gen = self.commit_gen.wrapping_add(1);
        if self.commit_gen == 0 {
            self.commit_gen = 1;
            for slot in &mut self.slots {
                slot.born_commit = 0;
            }
        }
        core::mem::swap(&mut self.prev_children, &mut self.curr_children);
        self.curr_children.clear();
        core::mem::swap(&mut self.prev_live_slots, &mut self.curr_live_slots);
        self.curr_live_slots.clear();
        self.child_scratch.clear();
        self.node_idx.fill(UNMOUNTED);
        self.prev_live = self.live_count();
        self.visited_existing = 0;
    }

    #[inline(always)]
    pub fn begin_children(&self) -> usize {
        self.child_scratch.len()
    }

    #[inline(always)]
    pub fn push_child(&mut self, child: SlotId) {
        let pos = self.child_scratch.len();
        self.child_scratch.push(child.0);
        if !self.commit_dirty_slots.is_empty()
            && !self.uniform_grids.is_empty()
            && self.slots[child.0 as usize].is_commit_dirty()
        {
            self.dirty_child_positions.push(pos as u32);
        }
    }

    /// Whether `key` still owns `slot` and has not been claimed or mutated earlier in this commit.
    #[inline]
    pub fn can_reuse(&self, key: u64, slot: SlotId) -> bool {
        let idx = slot.0 as usize;
        let ok = self.slot_owns_key(key, slot)
            && self.node_idx.get(idx).copied() == Some(UNMOUNTED)
            && self.slots.get(idx).is_some_and(|s| !s.has_mutated());
        debug_assert_eq!(
            ok,
            self.key_get(key) == Some(slot.0)
                && self.node_idx.get(idx).copied() == Some(UNMOUNTED)
                && self.slots.get(idx).is_some_and(|s| !s.has_mutated())
        );
        ok
    }

    /// Whether `key` has already been claimed earlier in this commit.
    #[inline]
    pub fn is_used_this_commit(&self, key: u64) -> bool {
        self.key_get(key)
            .is_some_and(|s| self.node_idx.get(s as usize).copied() != Some(UNMOUNTED))
    }

    /// Reuses an unchanged slot (`memo_reuse`) by copying its previous child slice into
    /// `curr_children` and updating its `node_idx` without re-checking style or cache.
    #[inline]
    pub fn reuse_slot(&mut self, slot: SlotId, node_idx: u32) {
        let idx = slot.0 as usize;
        debug_assert!(idx < self.slots.len());
        if self.node_idx[idx] == UNMOUNTED {
            self.visited_existing += 1;
            reserve_quarter_octave(&mut self.curr_live_slots, 1);
            self.curr_live_slots.push(slot.0);
        }
        self.node_idx[idx] = node_idx;
        let old_start = self.slots[idx].child_start as usize;
        let len = self.slots[idx].child_len() as usize;
        let new_start = self.curr_children.len() as u32;
        if len > 0 {
            reserve_quarter_octave(&mut self.curr_children, len);
            self.curr_children
                .extend_from_slice(&self.prev_children[old_start..old_start + len]);
        }
        self.slots[idx].child_start = new_start;
    }

    /// Reuses a contiguous slice of unchanged slots (`slots[k]` -> `first_node_idx + k`),
    /// pre-reserving `curr_live_slots` once and coalescing adjacent `prev_children` ranges.
    #[inline]
    pub fn reuse_contiguous_slots(&mut self, slots: &[SlotId], first_node_idx: u32) {
        self.reuse_slots_iter(slots.iter().copied(), first_node_idx);
    }

    /// Iterator counterpart of [`Self::reuse_contiguous_slots`] for zero-allocation reuse from
    /// node slices (`old_slice.iter().map(|n| n.taffy)`).
    #[inline]
    pub fn reuse_slots_iter(
        &mut self,
        slots: impl ExactSizeIterator<Item = SlotId>,
        first_node_idx: u32,
    ) {
        let count = slots.len();
        if count == 0 { return; }
        reserve_quarter_octave(&mut self.curr_live_slots, count);
        let mut run: Option<(usize, usize)> = None;
        for (k, slot) in slots.enumerate() {
            let idx = slot.0 as usize;
            debug_assert!(idx < self.slots.len());
            if self.node_idx[idx] == UNMOUNTED {
                self.visited_existing += 1;
                self.curr_live_slots.push(slot.0);
            }
            self.node_idx[idx] = first_node_idx + k as u32;
            let old_start = self.slots[idx].child_start as usize;
            let len = self.slots[idx].child_len() as usize;
            if len == 0 {
                self.slots[idx].child_start = (self.curr_children.len() + run.map_or(0, |(a, b)| b - a)) as u32;
                continue;
            }
            match run {
                Some((a, b)) if b == old_start => {
                    self.slots[idx].child_start = (self.curr_children.len() + (b - a)) as u32;
                    run = Some((a, old_start + len));
                }
                Some((a, b)) => {
                    reserve_quarter_octave(&mut self.curr_children, b - a);
                    self.curr_children.extend_from_slice(&self.prev_children[a..b]);
                    self.slots[idx].child_start = self.curr_children.len() as u32;
                    run = Some((old_start, old_start + len));
                }
                None => {
                    self.slots[idx].child_start = self.curr_children.len() as u32;
                    run = Some((old_start, old_start + len));
                }
            }
        }
        if let Some((a, b)) = run {
            reserve_quarter_octave(&mut self.curr_children, b - a);
            self.curr_children.extend_from_slice(&self.prev_children[a..b]);
        }
    }

    /// Rebases a slice of `(old_key, new_key, slot, node_idx)` entries when a memoized subtree
    /// moves to a new parent path, preserving each slot's warm cache and children.
    pub fn rekey_and_reuse_batch(
        &mut self,
        items: impl ExactSizeIterator<Item = (u64, u64, SlotId, u32)> + Clone,
    ) {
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
                let was_prev_live = self.slots[stale as usize].born_commit != self.commit_gen;
                clear_slot_resources(
                    &mut self.slots[stale as usize],
                    stale,
                    &mut self.cache_overflows,
                    &mut self.grid_infos,
                    &mut self.uniform_grids,
                    &mut self.resolved_insets,
                );
                if was_prev_live {
                    if self.node_idx[stale as usize] != UNMOUNTED {
                        self.visited_existing = self.visited_existing.saturating_sub(1);
                    }
                    self.prev_live = self.prev_live.saturating_sub(1);
                }
                self.node_idx[stale as usize] = UNMOUNTED;
                self.slot_keys[stale as usize] = 0;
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

    /// Reconciles one node in post-order after its children have pushed onto `child_scratch[child_mark..]`.
    /// Returns `(slot_id, subtree_dirty)` and clears this slot's cache immediately if dirty.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn sync_node(
        &mut self,
        key: u64,
        node_idx: u32,
        style: CompactStyle,
        measure: Option<u64>,
        force_measure_dirty: bool,
        child_mark: usize,
        children_dirty: bool,
    ) -> (SlotId, bool) {
        self.sync_node_hinted(
            key,
            None,
            node_idx,
            style,
            measure,
            force_measure_dirty,
            child_mark,
            children_dirty,
        )
    }

    /// Reconciles one node in post-order using an optional previous-commit [`SlotId`] hint.
    /// Verifies `self.slot_owns_key(key, hint)` in one slice load before falling back to
    /// `dense_by_key` / `sparse_by_key`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn sync_node_hinted(
        &mut self,
        key: u64,
        hint: Option<SlotId>,
        node_idx: u32,
        style: CompactStyle,
        measure: Option<u64>,
        force_measure_dirty: bool,
        child_mark: usize,
        children_dirty: bool,
    ) -> (SlotId, bool) {
        let dirty_start = self.dirty_child_positions_start(child_mark as u32);
        let child_len = (self.child_scratch.len() - child_mark) as u32;
        debug_assert!(child_len <= CHILD_LEN_MASK);

        let existing = match hint {
            Some(h) if self.slot_owns_key(key, h) => {
                debug_assert_eq!(self.key_get(key), Some(h.0));
                Some(h.0)
            }
            _ => self.key_get(key),
        };
        if let Some(s) = existing {
            debug_assert!(self.slot_owns_key(key, SlotId(s)));
            let idx = s as usize;
            let prev_idx = &mut self.node_idx[idx];
            let first_visit = *prev_idx == UNMOUNTED;
            if first_visit {
                self.visited_existing += 1;
                reserve_quarter_octave(&mut self.curr_live_slots, 1);
                self.curr_live_slots.push(s);
            }
            *prev_idx = node_idx;

            let old_start = self.slots[idx].child_start as usize;
            let old_len = self.slots[idx].child_len();
            let kids_changed = if old_len != child_len {
                true
            } else if child_len == 0 {
                false
            } else {
                let new_kids = &self.child_scratch[child_mark..];
                if first_visit {
                    &self.prev_children[old_start..old_start + old_len as usize] != new_kids
                } else {
                    &self.curr_children[old_start..old_start + old_len as usize] != new_kids
                }
            };
            let child_start = if child_len == 0 {
                self.curr_children.len() as u32
            } else if !first_visit && !kids_changed {
                old_start as u32
            } else {
                let start = self.curr_children.len() as u32;
                let new_kids = &self.child_scratch[child_mark..];
                reserve_quarter_octave(&mut self.curr_children, new_kids.len());
                self.curr_children.extend_from_slice(new_kids);
                start
            };

            let slot = &mut self.slots[idx];
            let style_changed = slot.style != style;
            if style_changed {
                preserve_inline_inset(slot, s, &style, &mut self.resolved_insets);
                slot.style = style;
            }
            let slot_display = slot.style.display();
            if !self.grid_infos.is_empty() && (slot_display != Display::Grid || child_len == 0) {
                self.grid_infos.remove(&(s as u64));
            }
            slot.child_start = child_start;

            let had_measure = slot.has_context();
            let has_measure = measure.is_some();
            let measure_changed = match (had_measure, measure) {
                (false, None) => false,
                (false, Some(new_m)) => {
                    slot.measure_hash = new_m;
                    true
                }
                (true, None) => {
                    slot.measure_hash = 0;
                    true
                }
                (true, Some(new_m)) => {
                    let changed = force_measure_dirty || slot.measure_hash != new_m;
                    slot.measure_hash = new_m;
                    changed
                }
            };
            let was_mutated = slot.has_mutated();
            let was_commit_dirty = slot.is_commit_dirty();
            let now_mutated = was_mutated || style_changed || kids_changed || measure_changed;
            let dirty = style_changed || kids_changed || measure_changed || children_dirty;
            let track_grids = !self.uniform_grids.is_empty();
            let now_commit_dirty = was_commit_dirty || (dirty && track_grids);
            let inset_bits = slot.child_len_and_flags & INSET_MODE_MASK;
            slot.child_len_and_flags = child_len
                | inset_bits
                | if has_measure { HAS_CTX_BIT } else { 0 }
                | if now_mutated { MUTATED_BIT } else { 0 }
                | if now_commit_dirty {
                    COMMIT_DIRTY_BIT
                } else {
                    0
                };

            if dirty {
                slot.cache
                    .clear(&mut slot.cache_overflow, &mut self.cache_overflows);
            }
            if now_mutated && !was_mutated {
                self.mutated_slots.push(s);
            }
            if now_commit_dirty && !was_commit_dirty {
                self.commit_dirty_slots.push(s);
            }
            if track_grids && self.uniform_grids.contains_key(&(s as u64)) {
                if !first_visit
                    || style_changed
                    || kids_changed
                    || measure_changed
                    || slot_display != Display::Grid
                    || child_len == 0
                {
                    self.uniform_grids.remove(&(s as u64));
                } else {
                    let dirty_slice = &self.dirty_child_positions[dirty_start..];
                    if !dirty_slice.is_empty() {
                        let any_oof = dirty_slice.iter().any(|&pos| {
                            let child_slot = self.child_scratch[pos as usize];
                            self.slots[child_slot as usize]
                                .style
                                .position()
                                .is_out_of_flow()
                        });
                        if any_oof {
                            self.uniform_grids.remove(&(s as u64));
                        } else if let Some(ug) = self.uniform_grids.get_mut(&(s as u64)) {
                            let base = child_mark as u32;
                            for &pos in dirty_slice {
                                ug.dirty.step(UniformDirtyEvent::MarkChild(pos - base));
                            }
                        }
                    } else if children_dirty
                        && let Some(ug) = self.uniform_grids.get_mut(&(s as u64))
                    {
                        ug.dirty.step(UniformDirtyEvent::Overflow);
                    }
                }
            }
            self.dirty_child_positions.truncate(dirty_start);
            self.child_scratch.truncate(child_mark);
            (SlotId(s), dirty)
        } else {
            let child_start = self.curr_children.len() as u32;
            if child_len > 0 {
                let new_kids = &self.child_scratch[child_mark..];
                reserve_quarter_octave(&mut self.curr_children, new_kids.len());
                self.curr_children.extend_from_slice(new_kids);
            }
            self.dirty_child_positions.truncate(dirty_start);
            self.child_scratch.truncate(child_mark);
            let track_grids = !self.uniform_grids.is_empty();
            let new_slot = RetainedSlot {
                style,
                cache: CompactCache::new(),
                box_rect: [0.0; 4],
                measure_hash: measure.unwrap_or(0),
                child_start,
                child_len_and_flags: child_len
                    | if measure.is_some() { HAS_CTX_BIT } else { 0 }
                    | MUTATED_BIT
                    | if track_grids { COMMIT_DIRTY_BIT } else { 0 },
                cache_overflow: NO_OVERFLOW,
                born_commit: self.commit_gen,
            };
            let s = if let Some(free_s) = self.free.pop() {
                let idx = free_s as usize;
                self.slots[idx] = new_slot;
                self.node_idx[idx] = node_idx;
                self.slot_keys[idx] = key;
                free_s
            } else {
                let s = self.slots.len() as u32;
                reserve_quarter_octave(&mut self.slots, 1);
                reserve_quarter_octave(&mut self.node_idx, 1);
                reserve_quarter_octave(&mut self.slot_keys, 1);
                self.slots.push(new_slot);
                self.node_idx.push(node_idx);
                self.slot_keys.push(key);
                s
            };
            reserve_quarter_octave(&mut self.curr_live_slots, 1);
            self.curr_live_slots.push(s);
            self.mutated_slots.push(s);
            if track_grids {
                self.commit_dirty_slots.push(s);
            }
            self.key_insert(key, s);
            if key == 0 {
                self.zero_key_slot = Some(s);
            }
            self.mark_box_written(s as usize);
            (SlotId(s), true)
        }
    }

    /// Reconciles one node of a parked subtree in post-order after its children have pushed onto
    /// `child_scratch[child_mark..]`, restoring `warm`'s `CompactCache`, `box_rect`, and `inset`
    /// when `!children_dirty`.
    #[allow(clippy::too_many_arguments)]
    fn splice_parked_node(
        &mut self,
        key: u64,
        node_idx: u32,
        style: CompactStyle,
        measure: Option<u64>,
        warm: Option<&ParkedSlotLayout>,
        child_mark: usize,
        children_dirty: bool,
    ) -> (SlotId, bool) {
        let dirty_start = self.dirty_child_positions_start(child_mark as u32);
        let new_kids = &self.child_scratch[child_mark..];
        let child_start = self.curr_children.len() as u32;
        let child_len = new_kids.len() as u32;
        debug_assert!(child_len <= CHILD_LEN_MASK);
        if child_len > 0 {
            reserve_quarter_octave(&mut self.curr_children, new_kids.len());
            self.curr_children.extend_from_slice(new_kids);
        }

        if let Some(s) = self.key_get(key) {
            debug_assert!(self.slot_owns_key(key, SlotId(s)));
            let idx = s as usize;
            let prev_idx = &mut self.node_idx[idx];
            let first_visit = *prev_idx == UNMOUNTED;
            if first_visit {
                self.visited_existing += 1;
                reserve_quarter_octave(&mut self.curr_live_slots, 1);
                self.curr_live_slots.push(s);
            }
            *prev_idx = node_idx;

            let slot = &mut self.slots[idx];
            let old_start = slot.child_start as usize;
            let old_end = old_start + slot.child_len() as usize;
            let kids_changed = if first_visit {
                &self.prev_children[old_start..old_end] != new_kids
            } else {
                self.curr_children[old_start..old_end] != self.curr_children[child_start as usize..]
            };
            let style_changed = slot.style != style;
            if style_changed {
                preserve_inline_inset(slot, s, &style, &mut self.resolved_insets);
                slot.style = style;
            }
            if !self.grid_infos.is_empty()
                && (slot.style.display() != Display::Grid || child_len == 0)
            {
                self.grid_infos.remove(&(s as u64));
            }
            slot.child_start = child_start;

            let had_measure = slot.has_context();
            let has_measure = measure.is_some();
            let measure_changed = match (had_measure, measure) {
                (false, None) => false,
                (false, Some(new_m)) => {
                    slot.measure_hash = new_m;
                    true
                }
                (true, None) => {
                    slot.measure_hash = 0;
                    true
                }
                (true, Some(new_m)) => {
                    let changed = slot.measure_hash != new_m;
                    slot.measure_hash = new_m;
                    changed
                }
            };
            let was_mutated = slot.has_mutated();
            let was_commit_dirty = slot.is_commit_dirty();
            let now_mutated = was_mutated || style_changed || kids_changed || measure_changed;
            let mut inset_bits = slot.child_len_and_flags & INSET_MODE_MASK;
            let track_grids = !self.uniform_grids.is_empty();
            if track_grids {
                self.uniform_grids.remove(&(s as u64));
            }
            let dirty = if let Some(w) = warm.filter(|w| !children_dirty && !w.cache.is_empty()) {
                if slot.cache_overflow != NO_OVERFLOW {
                    self.cache_overflows.release(&mut slot.cache_overflow);
                }
                if !self.grid_infos.is_empty() {
                    self.grid_infos.remove(&(s as u64));
                }
                slot.cache = w.cache;
                if let Some(cf) = w.cold_final {
                    slot.cache_overflow = self.cache_overflows.alloc_cold_final(cf);
                }
                slot.box_rect = w.box_rect;
                inset_bits = apply_parked_inset(
                    s,
                    &slot.style,
                    slot.inset_mode(),
                    w.inset,
                    &mut self.resolved_insets,
                );
                false
            } else {
                slot.cache
                    .clear(&mut slot.cache_overflow, &mut self.cache_overflows);
                true
            };
            let now_commit_dirty = was_commit_dirty || track_grids;
            slot.child_len_and_flags = child_len
                | inset_bits
                | if has_measure { HAS_CTX_BIT } else { 0 }
                | if now_mutated { MUTATED_BIT } else { 0 }
                | if now_commit_dirty {
                    COMMIT_DIRTY_BIT
                } else {
                    0
                };
            if now_mutated && !was_mutated {
                self.mutated_slots.push(s);
            }
            if now_commit_dirty && !was_commit_dirty {
                self.commit_dirty_slots.push(s);
            }
            self.mark_box_written(idx);
            self.dirty_child_positions.truncate(dirty_start);
            self.child_scratch.truncate(child_mark);
            (SlotId(s), dirty)
        } else {
            self.dirty_child_positions.truncate(dirty_start);
            self.child_scratch.truncate(child_mark);
            let track_grids = !self.uniform_grids.is_empty();
            let (cache, cold_final, box_rect, dirty) = match warm {
                Some(w) => {
                    let (c, cf) = if children_dirty || w.cache.is_empty() {
                        (CompactCache::new(), None)
                    } else {
                        (w.cache, w.cold_final)
                    };
                    (c, cf, w.box_rect, children_dirty || c.is_empty())
                }
                None => (CompactCache::new(), None, [0.0; 4], true),
            };
            let s = if let Some(free_s) = self.free.pop() {
                free_s
            } else {
                let s = self.slots.len() as u32;
                reserve_quarter_octave(&mut self.slots, 1);
                reserve_quarter_octave(&mut self.node_idx, 1);
                reserve_quarter_octave(&mut self.slot_keys, 1);
                self.slots.push(RetainedSlot::empty());
                self.node_idx.push(UNMOUNTED);
                self.slot_keys.push(0);
                s
            };
            let inset_mode = match warm {
                Some(w) => {
                    apply_parked_inset(s, &style, INSET_ZERO, w.inset, &mut self.resolved_insets)
                }
                None => INSET_ZERO,
            };
            let cache_overflow = match cold_final {
                Some(cf) => self.cache_overflows.alloc_cold_final(cf),
                None => NO_OVERFLOW,
            };
            let idx = s as usize;
            self.slots[idx] = RetainedSlot {
                style,
                cache,
                box_rect,
                measure_hash: measure.unwrap_or(0),
                child_start,
                child_len_and_flags: child_len
                    | inset_mode
                    | if measure.is_some() { HAS_CTX_BIT } else { 0 }
                    | MUTATED_BIT
                    | if track_grids { COMMIT_DIRTY_BIT } else { 0 },
                cache_overflow,
                born_commit: self.commit_gen,
            };
            self.node_idx[idx] = node_idx;
            self.slot_keys[idx] = key;
            reserve_quarter_octave(&mut self.curr_live_slots, 1);
            self.curr_live_slots.push(s);
            self.mutated_slots.push(s);
            if track_grids {
                self.commit_dirty_slots.push(s);
            }
            self.key_insert(key, s);
            if key == 0 {
                self.zero_key_slot = Some(s);
            }
            self.mark_box_written(idx);
            (SlotId(s), dirty)
        }
    }

    /// Restores an entire parked subtree in post-order directly into `LayoutStore`, reinstating
    /// each slot's warm `CompactCache`, `box_rect`, and `inset` when `warm_layouts` is `Some`.
    #[allow(clippy::too_many_arguments)]
    pub fn splice_parked_subtree<T>(
        &mut self,
        nodes: &mut [T],
        node_idx_base: u32,
        styles: &[CompactStyle],
        measures: &[(u32, u64)],
        child_ends: &[u32],
        children: &[u32],
        warm_layouts: Option<&[ParkedSlotLayout]>,
        key_of: impl Fn(&T) -> u64,
        slot_of: impl Fn(&T) -> SlotId,
        set_slot: impl Fn(&mut T, SlotId),
    ) -> (SlotId, bool) {
        let len = nodes.len();
        debug_assert!(len > 0);
        debug_assert_eq!(styles.len(), len);
        debug_assert_eq!(child_ends.len(), len);
        debug_assert!(warm_layouts.is_none_or(|w| w.len() == len));
        let mut dirty_stack = [0u64; 8];
        let mut dirty_heap: Vec<u64> = if len > 512 {
            vec![0u64; len.div_ceil(64)]
        } else {
            Vec::new()
        };
        let dirty_words: &mut [u64] = if len > 512 {
            &mut dirty_heap
        } else {
            &mut dirty_stack
        };

        let mut m_cursor = measures.len();
        for k in (0..len).rev() {
            let child_mark = self.begin_children();
            let c_start = if k == 0 {
                0
            } else {
                child_ends[k - 1] as usize
            };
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
            let (slot, dirty) = self.splice_parked_node(
                key_of(&nodes[k]),
                node_idx_base + k as u32,
                styles[k].clone(),
                measure,
                warm,
                child_mark,
                children_dirty,
            );
            set_slot(&mut nodes[k], slot);
            if dirty {
                dirty_words[k >> 6] |= 1u64 << (k & 63);
            }
        }
        (slot_of(&nodes[0]), (dirty_words[0] & 1) != 0)
    }

    /// Frees any slots not visited during `flatten` without renumbering kept `SlotId`s, removing
    /// only unmounted slots from `by_key` in `O(unmounted)` hash operations via `prev_live_slots`.
    #[inline]
    pub fn finish_flatten(&mut self) {
        self.clear_commit_dirty_slots();
        self.phase = CommitPhase::BetweenCommits;
        if self.visited_existing == self.prev_live {
            return;
        }
        let Self {
            slots,
            node_idx,
            slot_keys,
            zero_key_slot,
            dense_by_key,
            dense_live,
            sparse_by_key,
            free,
            prev_live_slots,
            cache_overflows,
            grid_infos,
            uniform_grids,
            resolved_insets,
            ..
        } = self;
        for &s in prev_live_slots.iter() {
            let idx = s as usize;
            if node_idx[idx] != UNMOUNTED {
                continue;
            }
            let key = slot_keys[idx];
            if key == 0 && *zero_key_slot != Some(s) {
                continue;
            }
            if let Ok(k) = usize::try_from(key)
                && let Some(entry) = dense_by_key.get_mut(k)
                && *entry != UNMOUNTED
            {
                *entry = UNMOUNTED;
                *dense_live -= 1;
            } else if !sparse_by_key.is_empty() {
                sparse_by_key.remove(&key);
            }
            clear_slot_resources(
                &mut slots[idx],
                s,
                cache_overflows,
                grid_infos,
                uniform_grids,
                resolved_insets,
            );
            slot_keys[idx] = 0;
            if key == 0 {
                *zero_key_slot = None;
            }
            free.push(s);
        }
    }

    /// Finishes a flatten pass, recycling unvisited slots and compacting when sparse.
    #[inline]
    pub fn end_commit(&mut self, root: &mut SlotId, remap: impl FnMut(u32, SlotId)) {
        self.finish_flatten();
        self.compact_with_root(root, remap);
    }
}
