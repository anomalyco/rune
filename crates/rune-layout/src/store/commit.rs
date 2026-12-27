//! Flatten-pass reconciliation for [`LayoutStore`]: commit begin/end, post-order `sync_node`,
//! memoized slot reuse and rekeying, parked subtree splice, and `O(unmounted)` teardown.

use crate::cache::{CompactCache, NO_OVERFLOW};
use crate::style::LayoutStyle;
use crate::types::Display;

use super::slot::{
    ANCESTORS_STALE_BIT, BoxLayout, CHILD_LEN_MASK, COMMIT_DIRTY_BIT, HAS_CTX_BIT,
    HIDDEN_CLEARED_BIT, MUTATED_BIT, OOF_ONLY_DIRTY_BIT, SlotId, SlotMeta, encode_style_flags,
    reserve_quarter_octave,
};
use super::{
    CommitPhase, LayoutStore, ParkedSlotLayout, STATE_EXITING, STATE_MOUNTED, STATE_PARKED,
    STATE_PARKED_EXITING, STATE_PARKED_STAGED, STATE_PARKED_STAGED_EXITING, STATE_UNMOUNTED,
    UNMOUNTED, UniformDirtyEvent, attach_children, attach_children_logged, child_span_cap,
    detach_children, detach_children_logged, is_mounted, is_valid_node_idx,
};

pub(super) enum ReconcileMode<'a> {
    Live { force_measure_dirty: bool },
    Parked(Option<&'a ParkedSlotLayout>),
}

impl LayoutStore {
    #[inline]
    pub(super) fn clear_commit_dirty_slots(&mut self) {
        for idx in self.commit_dirty_slots.drain(..) {
            if let Some(m) = self.meta.get_mut(idx as usize) {
                m.len_and_flags &= !COMMIT_DIRTY_BIT;
            }
        }
        for idx in self.oof_only_slots.drain(..) {
            if let Some(m) = self.meta.get_mut(idx as usize) {
                m.len_and_flags &= !OOF_ONLY_DIRTY_BIT;
            }
        }
        self.dirty_child_positions.clear();
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    fn dirty_child_positions_start(&self, child_mark: u32) -> usize {
        let mut start = self.dirty_child_positions.len();
        while start > 0 && self.dirty_child_positions[start - 1] >= child_mark {
            start -= 1;
        }
        start
    }

    #[inline]
    pub fn begin_commit(&mut self) {
        self.clear_commit_dirty_slots();
        debug_assert!(
            self.staged_retire.is_empty(),
            "begin_commit called with uncommitted staged_retire",
        );
        if !self.staged_retire.is_empty() {
            self.commit_staged_retire();
        }
        if self.dead_children > self.curr_children.len() / 2 {
            self.compact_children_arena();
        }
        self.phase = CommitPhase::Flattening;
        self.commit_gen = self.commit_gen.wrapping_add(1);
        if self.commit_gen == 0 {
            self.commit_gen = 1;
            self.born_commit.fill(0);
        }
        self.partial.clear();
        self.full_undo.begin(
            self.meta.len(),
            self.curr_children.len(),
            self.dead_children,
            self.mutated_slots.len(),
            self.adopted_parked,
            !self.custom_node_idx.is_empty(),
        );
        core::mem::swap(&mut self.prev_mounted_bits, &mut self.mounted_bits);
        let words = self.meta.len().div_ceil(64);
        self.mounted_bits.fill(0);
        if self.mounted_bits.len() < words {
            self.mounted_bits.resize(words, 0);
        } else if self.mounted_bits.len() > words {
            self.mounted_bits.truncate(words);
        }
        self.child_scratch.clear();
        // Reset only previously mounted slots so `PARKED`, `PARKED_STAGED`, and `EXITING` slots
        // stay untouched across commits in `O(slot_cap / 64 + mounted)`.
        let state_len = self.slot_state.len();
        for (wi, &word) in self.prev_mounted_bits.iter().enumerate() {
            if word == 0 {
                continue;
            }
            let base = wi << 6;
            if word == u64::MAX && base + 64 <= state_len {
                debug_assert!(
                    self.slot_state[base..base + 64].iter().all(|&s| s == STATE_MOUNTED)
                );
                self.slot_state[base..base + 64].fill(STATE_UNMOUNTED);
                continue;
            }
            let mut w = word;
            while w != 0 {
                let idx = base + w.trailing_zeros() as usize;
                if let Some(entry) = self.slot_state.get_mut(idx)
                    && *entry == STATE_MOUNTED
                {
                    *entry = STATE_UNMOUNTED;
                }
                w &= w - 1;
            }
        }
        debug_assert!(
            self.slot_state.len() > 4096 || self.slot_state.iter().all(|&s| !is_mounted(s))
        );
        self.prev_live = self.live_count();
        self.visited_existing = 0;
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn begin_children(&self) -> usize {
        self.child_scratch.len()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn push_child(&mut self, child: SlotId) {
        let pos = self.child_scratch.len();
        self.child_scratch.push(child.0);
        if !self.commit_dirty_slots.is_empty()
            && !self.uniform_grids.is_empty()
            && self.meta[child.0 as usize].is_commit_dirty()
        {
            self.dirty_child_positions.push(pos as u32);
        }
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub fn can_reuse(&self, key: u64, slot: SlotId) -> bool {
        let idx = slot.0 as usize;
        self.slot_owns_key(key, slot)
            && self.slot_state.get(idx).copied() == Some(STATE_UNMOUNTED)
            && self.meta.get(idx).is_some_and(|m| !m.has_mutated())
    }

    #[inline]
    pub fn is_used_this_commit(&self, key: u64) -> bool {
        self.key_get(key)
            .is_some_and(|s| self.slot_state.get(s as usize).copied().is_some_and(is_mounted))
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn is_full_flattening(&self) -> bool { self.phase == CommitPhase::Flattening }

    #[inline]
    pub fn reuse_slot(&mut self, slot: SlotId, node_idx: u32) {
        let idx = slot.0 as usize;
        debug_assert!(idx < self.meta.len() && is_valid_node_idx(node_idx));
        let prev = self.slot_state[idx];
        debug_assert!(is_mounted(prev) || prev == STATE_UNMOUNTED);
        if prev == STATE_UNMOUNTED {
            self.visited_existing += 1;
        } else if self.phase == CommitPhase::PartialFlattening
            && idx < self.partial.saved_meta_len
            && self.born_commit[idx] != self.commit_gen
        {
            self.record_partial_slot_undo(slot.0);
        }
        self.set_slot_state(idx, STATE_MOUNTED);
        self.set_mounted_node_idx(slot.0, node_idx);
    }

    #[inline]
    pub fn reuse_contiguous_slots(&mut self, slots: &[SlotId], first_node_idx: u32) {
        self.reuse_slots_iter(slots.iter().copied(), first_node_idx);
    }

    #[inline]
    pub fn reuse_slots_iter(&mut self, slots: impl ExactSizeIterator<Item = SlotId>, first_node_idx: u32) {
        self.reuse_slots_with(slots, Some(first_node_idx));
    }

    /// Reuses resident `slots` in the active commit with identity mapping (`node_idx[s] = s.0`).
    #[inline]
    #[doc(hidden)]
    pub fn reuse_slots_identity(&mut self, slots: impl ExactSizeIterator<Item = SlotId>) {
        self.reuse_slots_with(slots, None);
    }

    /// Reuses contiguous resident slots `start..start + len` with identity mapping (`node_idx[s] = s`).
    /// During `CommitPhase::Flattening` every slot in the range must be `STATE_UNMOUNTED`.
    #[inline]
    #[doc(hidden)]
    pub fn reuse_slot_range_identity(&mut self, start: u32, len: u32) {
        if len == 0 { return; }
        let (s, n) = (start as usize, len as usize);
        let end = s + n;
        debug_assert!(end <= self.meta.len() && end <= self.slot_state.len());
        if self.phase != CommitPhase::Flattening || !self.custom_node_idx.is_empty() {
            self.reuse_slots_identity((0..len).map(|k| SlotId(start + k)));
            return;
        }
        debug_assert!(self.slot_state[s..end].iter().all(|&st| st == STATE_UNMOUNTED));
        self.slot_state[s..end].fill(STATE_MOUNTED);
        self.visited_existing += n;
        let (first_word, last_word) = (s >> 6, (end - 1) >> 6);
        let (start_mask, end_mask) = (!0u64 << (s & 63), !0u64 >> (end.wrapping_neg() & 63));
        if first_word == last_word {
            self.mounted_bits[first_word] |= start_mask & end_mask;
        } else {
            self.mounted_bits[first_word] |= start_mask;
            self.mounted_bits[first_word + 1..last_word].fill(u64::MAX);
            self.mounted_bits[last_word] |= end_mask;
        }
    }

    #[inline]
    fn reuse_slots_with(&mut self, slots: impl ExactSizeIterator<Item = SlotId>, first_node_idx: Option<u32>) {
        if slots.len() == 0 { return; }
        let identity_only = first_node_idx.is_none() && self.custom_node_idx.is_empty();
        if self.phase == CommitPhase::Flattening && identity_only {
            for slot in slots {
                let idx = slot.0 as usize;
                debug_assert!(idx < self.meta.len());
                let prev = self.slot_state[idx];
                debug_assert!(is_mounted(prev) || prev == STATE_UNMOUNTED);
                self.visited_existing += usize::from(prev == STATE_UNMOUNTED);
                self.set_slot_state(idx, STATE_MOUNTED);
            }
            return;
        }
        let partial = self.phase == CommitPhase::PartialFlattening;
        let saved_meta = self.partial.saved_meta_len;
        for (k, slot) in slots.enumerate() {
            let idx = slot.0 as usize;
            debug_assert!(idx < self.meta.len());
            let prev = self.slot_state[idx];
            debug_assert!(is_mounted(prev) || prev == STATE_UNMOUNTED);
            if prev == STATE_UNMOUNTED {
                self.visited_existing += 1;
            } else if partial && idx < saved_meta && self.born_commit[idx] != self.commit_gen {
                self.record_partial_slot_undo(slot.0);
            }
            self.set_slot_state(idx, STATE_MOUNTED);
            if !identity_only {
                self.set_mounted_node_idx(slot.0, first_node_idx.map_or(slot.0, |b| b + k as u32));
            }
        }
    }

    pub fn sync_node(
        &mut self,
        key: u64,
        node_idx: u32,
        style: LayoutStyle,
        measure: Option<u64>,
        force_measure_dirty: bool,
        child_mark: usize,
        children_dirty: bool,
    ) -> (SlotId, bool) {
        self.sync_node_hinted(
            key, None, node_idx, style, measure, force_measure_dirty, child_mark, children_dirty,
        )
    }

    #[inline]
    pub fn sync_node_hinted(
        &mut self,
        key: u64,
        hint: Option<SlotId>,
        node_idx: u32,
        style: LayoutStyle,
        measure: Option<u64>,
        force_measure_dirty: bool,
        child_mark: usize,
        children_dirty: bool,
    ) -> (SlotId, bool) {
        self.reconcile_node(
            key, hint, node_idx, style, measure, child_mark, children_dirty,
            ReconcileMode::Live { force_measure_dirty },
        )
    }

    #[inline]
    pub(super) fn reconcile_node(
        &mut self,
        key: u64,
        hint: Option<SlotId>,
        node_idx: u32,
        style: LayoutStyle,
        measure: Option<u64>,
        child_mark: usize,
        children_dirty: bool,
        mode: ReconcileMode<'_>,
    ) -> (SlotId, bool) {
        let dirty_start = self.dirty_child_positions_start(child_mark as u32);
        debug_assert!((self.child_scratch.len() - child_mark) as u32 <= CHILD_LEN_MASK);
        let existing = match hint {
            Some(h) if self.slot_owns_key(key, h) => Some(h.0),
            _ => self.key_get(key),
        };
        match existing {
            Some(s) => self.reconcile_existing(
                s, node_idx, style, measure, child_mark, children_dirty, dirty_start, mode,
            ),
            None => {
                let warm = match mode {
                    ReconcileMode::Live { .. } => None,
                    ReconcileMode::Parked(w) => w,
                };
                self.insert_new_slot(
                    key, node_idx, style, measure, child_mark, children_dirty, dirty_start, warm,
                )
            }
        }
    }

    fn reconcile_existing(
        &mut self,
        s: u32,
        node_idx: u32,
        style: LayoutStyle,
        measure: Option<u64>,
        child_mark: usize,
        children_dirty: bool,
        dirty_start: usize,
        mode: ReconcileMode<'_>,
    ) -> (SlotId, bool) {
        let child_len = (self.child_scratch.len() - child_mark) as u32;
        let idx = s as usize;
        let is_partial = self.phase == CommitPhase::PartialFlattening;
        let is_full = self.phase == CommitPhase::Flattening;
        let is_preexisting_partial = is_partial
            && idx < self.partial.saved_meta_len
            && self.born_commit[idx] != self.commit_gen;
        let is_preexisting_full = is_full
            && idx < self.full_undo.saved_meta_len
            && self.born_commit[idx] != self.commit_gen;
        let mut full_slot_recorded = false;
        let prev_state = self.slot_state[idx];
        let was_parked = matches!(prev_state, STATE_PARKED | STATE_PARKED_EXITING);
        let was_staged = matches!(prev_state, STATE_PARKED_STAGED | STATE_PARKED_STAGED_EXITING);
        let was_exiting = prev_state == STATE_EXITING;
        let first_visit = !is_mounted(prev_state);
        if prev_state == STATE_UNMOUNTED {
            self.visited_existing += 1;
        } else if was_parked || was_staged || was_exiting {
            if is_preexisting_partial {
                self.record_partial_slot_undo(s);
            } else if is_preexisting_full {
                self.record_full_slot_undo(s);
                full_slot_recorded = true;
                self.full_undo.state_undo.push((s, prev_state));
            }
            if was_parked {
                self.parked_count -= 1;
                self.adopted_parked = true;
            } else if was_staged {
                self.staged_parked_count -= 1;
            } else {
                self.exiting_count -= 1;
            }
            if !is_partial {
                self.born_commit[idx] = self.commit_gen;
            }
            self.mark_box_written(idx);
        } else if is_preexisting_partial {
            self.record_partial_slot_undo(s);
        }
        debug_assert!(is_valid_node_idx(node_idx));
        self.set_slot_state(idx, STATE_MOUNTED);
        self.set_mounted_node_idx(s, node_idx);

        let old_start = self.meta[idx].child_start as usize;
        let old_len = self.meta[idx].child_len();
        let kids_changed = if old_len != child_len {
            true
        } else if child_len == 0 {
            false
        } else {
            &self.curr_children[old_start..old_start + old_len as usize]
                != &self.child_scratch[child_mark..]
        };
        if kids_changed {
            if is_preexisting_full && !full_slot_recorded {
                self.record_full_slot_undo(s);
                full_slot_recorded = true;
            }
            let old_arena = self.curr_children.as_slice();
            if is_partial {
                detach_children_logged(
                    &mut self.parents,
                    old_arena,
                    s,
                    old_start,
                    old_len as usize,
                    self.partial.saved_meta_len,
                    &self.born_commit,
                    self.commit_gen,
                    &mut self.partial.parent_undo,
                );
            } else if is_full {
                detach_children_logged(
                    &mut self.parents,
                    old_arena,
                    s,
                    old_start,
                    old_len as usize,
                    self.full_undo.saved_meta_len,
                    &self.born_commit,
                    self.commit_gen,
                    &mut self.full_undo.parent_undo,
                );
            } else {
                detach_children(&mut self.parents, old_arena, s, old_start, old_len as usize);
            }
        }
        if child_len > 0
            && let Some(new_kids) = self.child_scratch.get(child_mark..)
        {
            if is_partial {
                attach_children_logged(
                    &mut self.parents,
                    s,
                    new_kids,
                    self.partial.saved_meta_len,
                    &self.born_commit,
                    self.commit_gen,
                    &mut self.partial.parent_undo,
                );
            } else if is_full && kids_changed {
                attach_children_logged(
                    &mut self.parents,
                    s,
                    new_kids,
                    self.full_undo.saved_meta_len,
                    &self.born_commit,
                    self.commit_gen,
                    &mut self.full_undo.parent_undo,
                );
            } else {
                attach_children(&mut self.parents, s, new_kids);
            }
        }
        let child_start = if child_len == 0 {
            self.free_children(old_start as u32, old_len);
            0
        } else if !kids_changed {
            old_start as u32
        } else if child_span_cap(old_len) == child_span_cap(child_len) {
            let cap = child_span_cap(child_len);
            let len_usize = child_len as usize;
            if is_partial || is_full {
                let (saved_len, child_undo) = if is_partial {
                    (self.partial.saved_curr_children_len, &mut self.partial.child_undo)
                } else {
                    (self.full_undo.saved_curr_children_len, &mut self.full_undo.child_undo)
                };
                for k in 0..len_usize {
                    let pos = old_start + k;
                    if pos < saved_len {
                        child_undo.push((pos as u32, self.curr_children[pos]));
                    }
                    self.curr_children[pos] = self.child_scratch[child_mark + k];
                }
                for k in len_usize..cap {
                    let pos = old_start + k;
                    if self.curr_children[pos] != UNMOUNTED {
                        if pos < saved_len {
                            child_undo.push((pos as u32, self.curr_children[pos]));
                        }
                        self.curr_children[pos] = UNMOUNTED;
                    }
                }
            } else {
                self.curr_children[old_start..old_start + len_usize]
                    .copy_from_slice(&self.child_scratch[child_mark..]);
                if cap > len_usize {
                    self.curr_children[old_start + len_usize..old_start + cap].fill(UNMOUNTED);
                }
            }
            old_start as u32
        } else {
            self.free_children(old_start as u32, old_len);
            self.alloc_children_from_scratch(child_mark)
        };

        let old_pos = self.styles[idx].position();
        let style_changed = self.styles[idx] != style;
        let style_flags = if style_changed {
            if is_preexisting_partial {
                let prev = core::mem::replace(&mut self.styles[idx], style);
                self.partial.style_undo.push((s, prev));
            } else if is_preexisting_full {
                if !full_slot_recorded { self.record_full_slot_undo(s); full_slot_recorded = true; }
                let prev = core::mem::replace(&mut self.styles[idx], style);
                self.full_undo.style_undo.push((s, prev));
            } else {
                self.styles[idx] = style;
            }
            encode_style_flags(self.styles[idx].compute_style_flags())
        } else {
            debug_assert_eq!(self.meta[idx].style_flags(), encode_style_flags(self.styles[idx].compute_style_flags()));
            self.meta[idx].style_flags()
        };
        let new_pos = self.styles[idx].position();
        let slot_display = self.styles[idx].display();
        if !self.grid_infos.is_empty()
            && (slot_display != Display::Grid || child_len == 0)
            && let Some(prev) = self.grid_infos.remove(&(s as u64))
        {
            if is_preexisting_partial {
                self.partial.grid_info_undo.push((s as u64, prev));
            } else if is_preexisting_full {
                self.full_undo.grid_info_undo.push((s as u64, prev));
            }
        }

        let force_measure_dirty = matches!(mode, ReconcileMode::Live { force_measure_dirty: true });
        let had_measure = self.meta[idx].has_context();
        let has_measure = measure.is_some();
        let measure_will_change = match (had_measure, measure) {
            (false, None) => false,
            (false, Some(_)) | (true, None) => true,
            (true, Some(new_m)) => force_measure_dirty || self.leaf_hashes[idx] != new_m,
        };
        if measure_will_change && is_preexisting_full && !full_slot_recorded {
            self.record_full_slot_undo(s);
            full_slot_recorded = true;
        }
        let measure_changed = match (had_measure, measure) {
            (false, None) => false,
            (false, Some(new_m)) => { self.leaf_hashes[idx] = new_m; true }
            (true, None) => { self.leaf_hashes[idx] = 0; true }
            (true, Some(new_m)) => {
                self.leaf_hashes[idx] = new_m;
                measure_will_change
            }
        };
        let _ = full_slot_recorded;
        let was_mutated = self.meta[idx].has_mutated();
        let ancestors_stale = self.meta[idx].has_ancestors_stale();
        let was_commit_dirty = self.meta[idx].is_commit_dirty();
        let was_oof_only = self.meta[idx].is_oof_only_dirty();
        let was_hidden_cleared = self.meta[idx].is_hidden_cleared();
        let now_mutated = was_mutated || style_changed || kids_changed || measure_changed || was_exiting;
        if style_changed || kids_changed || measure_changed || was_parked || was_staged || was_exiting {
            self.invalidate_cull_column_slot(s);
        }
        let track_grids = !self.uniform_grids.is_empty();

        let (dirty, now_commit_dirty, now_ancestors_stale, now_oof_only) = match mode {
            ReconcileMode::Live { .. } => {
                let self_dirty = style_changed
                    || kids_changed
                    || measure_changed
                    || was_exiting
                    || ancestors_stale
                    || (was_mutated && self.caches[idx].is_empty());
                let dirty = self_dirty || children_dirty;
                // Out-of-flow (`Position::Absolute` / `Fixed`) children cannot change an ancestor's
                // `RunMode::ComputeSize` probe, though `PerformLayout` must still re-enter the
                // containing block to place the child and refresh `scrollable_overflow_rect`.
                // A leaf whose size is fully fixed by style cannot change `ComputeSize` probes when
                // only its `leaf_hash` changes; keep `ComputeSize` caches and re-run `PerformLayout`
                // so baselines, overflow, and caller text-layout side effects stay fresh.
                let sized_by_style_leaf = measure_changed
                    && had_measure
                    && has_measure
                    && !force_measure_dirty
                    && !style_changed
                    && !kids_changed
                    && !was_exiting
                    && !ancestors_stale
                    && !(was_mutated && self.caches[idx].is_empty())
                    && child_len == 0
                    && first_visit
                    && self.styles[idx].is_leaf_sized_by_style();
                let oof_only_children = dirty
                    && !self_dirty
                    && first_visit
                    && (!track_grids || !self.uniform_grids.contains_key(&(s as u64)))
                    && !self.oof_only_slots.is_empty()
                    && child_len > 0
                    && child_len <= 256
                    && {
                        use crate::types::AlignItemsKeyword::Baseline;
                        let baseline_parent = self.styles[idx].align_items().keyword == Baseline
                            || self.styles[idx].justify_items().keyword == Baseline;
                        let mut saw_oof = false;
                        let mut ok = true;
                        for &cs in &self.child_scratch[child_mark..] {
                            let ci = cs as usize;
                            if self.meta[ci].is_oof_only_dirty() {
                                if baseline_parent && !self.styles[ci].position().is_out_of_flow() {
                                    ok = false;
                                    break;
                                }
                                saw_oof = true;
                            } else if self.caches[ci].is_empty() {
                                ok = false;
                                break;
                            }
                        }
                        ok && saw_oof
                    };
                let keep_compute_size = oof_only_children || sized_by_style_leaf;
                if dirty {
                    if is_preexisting_partial {
                        if keep_compute_size {
                            self.partial_clear_cache_final(idx);
                        } else {
                            self.partial_clear_cache(idx);
                        }
                    } else if keep_compute_size {
                        self.caches[idx]
                            .clear_final(&mut self.cache_overflow[idx], &mut self.cache_overflows);
                    } else {
                        self.caches[idx]
                            .clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
                    }
                }
                let stayed_oof = first_visit && old_pos == new_pos && new_pos.is_out_of_flow();
                // Do not propagate `OOF_ONLY_DIRTY` past a node that `clear_final` left empty
                // (no retained `ComputeSize` entries): ancestors must clear fully so a later
                // `mark_dirty_and_ancestors` cannot stop early on `ClearState::AlreadyEmpty`.
                let kept_measure_cache = keep_compute_size && !self.caches[idx].is_empty();
                let oof_only = dirty && (kept_measure_cache || stayed_oof);
                (dirty, was_commit_dirty || (dirty && track_grids), false, oof_only)
            }
            ReconcileMode::Parked(warm) => {
                if track_grids {
                    self.remove_uniform_grid(s as u64);
                }
                if is_preexisting_partial {
                    self.partial_save_cache_for_parked(idx);
                }
                let dirty = if let Some(w) = warm.filter(|w| !children_dirty && !w.cache.is_empty())
                {
                    if self.cache_overflow[idx] != NO_OVERFLOW {
                        self.cache_overflows.release(&mut self.cache_overflow[idx]);
                    }
                    if !self.grid_infos.is_empty()
                        && let Some(prev) = self.grid_infos.remove(&(s as u64))
                    {
                        if is_preexisting_partial {
                            self.partial.grid_info_undo.push((s as u64, prev));
                        } else if is_preexisting_full {
                            self.full_undo.grid_info_undo.push((s as u64, prev));
                        }
                    }
                    self.caches[idx] = w.cache;
                    self.invalidate_cull_cleared_for_slot(s);
                    if let Some(cf) = w.cold_final {
                        self.cache_overflow[idx] = self.cache_overflows.alloc_cold_final(cf);
                    }
                    self.mark_box_written(idx);
                    self.boxes[idx] = BoxLayout {
                        x: w.box_rect[0],
                        y: w.box_rect[1],
                        w: w.box_rect[2],
                        h: w.box_rect[3],
                        inset: w.inset,
                    };
                    false
                } else {
                    self.caches[idx]
                        .clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
                    true
                };
                (dirty, was_commit_dirty || track_grids, ancestors_stale && !dirty, false)
            }
        };

        let now_hidden_cleared = matches!(mode, ReconcileMode::Live { .. })
            && was_hidden_cleared
            && !dirty
            && !was_parked
            && !was_staged
            && !was_exiting
            && self.styles[idx].is_hidden();
        if was_hidden_cleared && !now_hidden_cleared {
            debug_assert!(self.hidden_cleared_count > 0);
            self.hidden_cleared_count = self.hidden_cleared_count.saturating_sub(1);
        }
        self.meta[idx] = SlotMeta {
            child_start,
            len_and_flags: child_len | style_flags
                | if has_measure { HAS_CTX_BIT } else { 0 } | if now_mutated { MUTATED_BIT } else { 0 }
                | if now_commit_dirty { COMMIT_DIRTY_BIT } else { 0 } | if now_ancestors_stale { ANCESTORS_STALE_BIT } else { 0 }
                | if now_oof_only { OOF_ONLY_DIRTY_BIT } else { 0 } | if now_hidden_cleared { HIDDEN_CLEARED_BIT } else { 0 },
        };
        if now_mutated && !was_mutated {
            self.mutated_slots.push(s);
        }
        if now_commit_dirty && !was_commit_dirty {
            self.commit_dirty_slots.push(s);
        }
        if now_oof_only && !was_oof_only {
            self.oof_only_slots.push(s);
        }
        if (kids_changed && child_len > 0) || matches!(mode, ReconcileMode::Parked(_)) {
            self.clear_hidden_cleared_ancestors(s);
        }

        match mode {
            ReconcileMode::Live { .. } if track_grids && self.uniform_grids.contains_key(&(s as u64)) => {
                self.record_uniform_grid_existing(s as u64);
                if !first_visit
                    || style_changed
                    || kids_changed
                    || measure_changed
                    || ancestors_stale
                    || slot_display != Display::Grid
                    || child_len == 0
                {
                    self.uniform_grids.remove(&(s as u64));
                } else {
                    let dirty_slice = &self.dirty_child_positions[dirty_start..];
                    if !dirty_slice.is_empty() {
                        let any_oof = dirty_slice.iter().any(|&pos| {
                            let cs = self.child_scratch[pos as usize] as usize;
                            self.styles[cs].position().is_out_of_flow()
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
            ReconcileMode::Live { .. } => {}
            ReconcileMode::Parked(_) => self.mark_box_written(idx),
        }

        self.dirty_child_positions.truncate(dirty_start);
        self.child_scratch.truncate(child_mark);
        (SlotId(s), dirty)
    }

    fn insert_new_slot(
        &mut self,
        key: u64,
        node_idx: u32,
        style: LayoutStyle,
        measure: Option<u64>,
        child_mark: usize,
        children_dirty: bool,
        dirty_start: usize,
        warm: Option<&ParkedSlotLayout>,
    ) -> (SlotId, bool) {
        let child_len = (self.child_scratch.len() - child_mark) as u32;
        let child_start = self.alloc_children_from_scratch(child_mark);
        self.dirty_child_positions.truncate(dirty_start);
        self.child_scratch.truncate(child_mark);

        let track_grids = !self.uniform_grids.is_empty();
        let (cache, cold_final, box_layout, dirty) = match warm {
            Some(w) => {
                let (c, cf) = if children_dirty || w.cache.is_empty() {
                    (CompactCache::new(), None)
                } else {
                    (w.cache, w.cold_final)
                };
                let bl = BoxLayout {
                    x: w.box_rect[0],
                    y: w.box_rect[1],
                    w: w.box_rect[2],
                    h: w.box_rect[3],
                    inset: w.inset,
                };
                (c, cf, bl, children_dirty || c.is_empty())
            }
            None => (CompactCache::new(), None, BoxLayout::ZERO, true),
        };
        let (s, reused_free, recycled_since_drain) = match self.free.pop() {
            Some(free_s) => {
                let since_drain = self.free.len() >= self.committed_free_len;
                if !since_drain {
                    self.committed_free_len = self.free.len();
                }
                (free_s, true, since_drain)
            }
            None => {
                let s = self.meta.len() as u32;
                let since_drain = self.reclaim_floor.is_some_and(|floor| s >= floor);
                (s, false, since_drain)
            }
        };
        // Keep `MUTATED_BIT` set when recycling a slot freed or trimmed since the last drain: an
        // aborted retry can otherwise reclaim the same `(key, SlotId)` with a different warm
        // snapshot and let `can_reuse` accept a stale committed reference.
        let mutated = dirty || recycled_since_drain;
        let ov = match cold_final {
            Some(cf) => self.cache_overflows.alloc_cold_final(cf),
            None => NO_OVERFLOW,
        };
        let meta = SlotMeta {
            child_start,
            len_and_flags: child_len | encode_style_flags(style.compute_style_flags())
                | if measure.is_some() { HAS_CTX_BIT } else { 0 }
                | if mutated { MUTATED_BIT } else { 0 }
                | if track_grids { COMMIT_DIRTY_BIT } else { 0 },
        };
        let hash = measure.unwrap_or(0);
        let idx = s as usize;
        if reused_free {
            self.invalidate_cull_column_slot(s);
            self.mark_box_written(idx);
            self.meta[idx] = meta;
            self.styles[idx] = style;
            self.caches[idx] = cache;
            self.boxes[idx] = box_layout;
            self.leaf_hashes[idx] = hash;
            self.cache_overflow[idx] = ov;
            self.born_commit[idx] = self.commit_gen;
            self.set_slot_state(idx, STATE_MOUNTED);
            self.set_mounted_node_idx(s, node_idx);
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
            self.styles.push(style);
            self.caches.push(cache);
            self.boxes.push(box_layout);
            self.leaf_hashes.push(hash);
            self.cache_overflow.push(ov);
            self.born_commit.push(self.commit_gen);
            self.slot_state.push(STATE_MOUNTED);
            if !self.custom_node_idx.is_empty() {
                reserve_quarter_octave(&mut self.custom_node_idx, 1);
                self.custom_node_idx.push(node_idx);
            } else if node_idx != s {
                self.write_custom_node_idx(s, node_idx);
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
        let is_partial = self.phase == CommitPhase::PartialFlattening;
        if child_len > 0
            && let Some(end) = (child_start as usize).checked_add(child_len as usize)
            && let Some(kids) = self.curr_children.get(child_start as usize..end)
        {
            if is_partial {
                attach_children_logged(
                    &mut self.parents,
                    s,
                    kids,
                    self.partial.saved_meta_len,
                    &self.born_commit,
                    self.commit_gen,
                    &mut self.partial.parent_undo,
                );
            } else {
                attach_children(&mut self.parents, s, kids);
            }
        }
        if is_partial {
            if reused_free {
                self.partial.reused_free_slots.push(s);
            }
            self.partial.born_slots.push(s);
        }
        if mutated {
            self.mutated_slots.push(s);
        }
        if track_grids {
            self.commit_dirty_slots.push(s);
        }
        self.key_insert(key, s);
        if key == 0 {
            self.zero_key_slot = Some(s);
        }
        self.debug_assert_soa_len();
        (SlotId(s), dirty)
    }


    pub fn finish_flatten(&mut self) {
        self.stage_unvisited_retire();
        self.commit_staged_retire();
    }

    #[inline]
    pub fn end_commit(&mut self, root: &mut SlotId, remap: impl FnMut(u32, SlotId)) {
        self.finish_flatten();
        self.compact_with_root(root, remap);
    }
}
