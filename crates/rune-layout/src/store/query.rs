//! Queries, dirty propagation, box updates, and parking snapshots for [`LayoutStore`].

use crate::cache::{CompactCache, NO_OVERFLOW};
use crate::flex::cull::{ScrollCullTarget, normalize_pinned_children};
use crate::geom::Size;
use crate::style::LayoutStyle;
use crate::types::{ClearState, DetailedGridInfo, DetailedLayoutInfo, Display, Layout};

use super::slot::{ANCESTORS_STALE_BIT, BoxLayout, HIDDEN_CLEARED_BIT, MUTATED_BIT, SlotChildIter, SlotId, encode_style_flags};
use super::{
    CommitPhase, LayoutStore, ParkedSlotLayout, STATE_PARKED, STATE_PARKED_EXITING,
    STATE_PARKED_STAGED, STATE_PARKED_STAGED_EXITING, UNMOUNTED, UniformDirtyEvent,
    is_mounted,
};

impl LayoutStore {
    /// Number of currently mounted slots (excludes detached `PARKED`, `PARKED_STAGED`, and `EXITING` slots).
    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub fn live_count(&self) -> usize {
        let resident = self.resident_count();
        let detached = self.parked_count + self.staged_parked_count + self.exiting_count;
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

    /// Total resident slots (mounted plus `PARKED`, `PARKED_STAGED`, and `EXITING`).
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn resident_count(&self) -> usize {
        self.dense_live + self.sparse_by_key.len()
    }

    #[inline]
    pub fn is_slot_parked(&self, key: u64, slot: SlotId) -> bool {
        self.slot_owns_key(key, slot)
            && matches!(
                self.slot_state.get(slot.0 as usize).copied(),
                Some(STATE_PARKED | STATE_PARKED_EXITING)
            )
    }

    #[inline]
    pub fn is_slot_staged_parked(&self, key: u64, slot: SlotId) -> bool {
        self.slot_owns_key(key, slot)
            && matches!(
                self.slot_state.get(slot.0 as usize).copied(),
                Some(STATE_PARKED_STAGED | STATE_PARKED_STAGED_EXITING)
            )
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

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub fn child_ids(&self, id: SlotId) -> SlotChildIter<'_> {
        let m = self.meta[id.0 as usize];
        let start = m.child_start as usize;
        let end = start + m.child_len() as usize;
        SlotChildIter(self.curr_children[start..end].iter())
    }


    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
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
            && self.slot_state.get(idx).copied().is_some_and(is_mounted)
        {
            debug_assert_eq!(self.key_get(key), Some(id.0));
            self.styles.get(idx)
        } else {
            None
        }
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

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub fn is_box_written(&self, slot: SlotId) -> bool {
        if !self.boxes_clean_since_apply {
            return true;
        }
        let idx = slot.0 as usize;
        self.box_written_slots
            .get(idx >> 6)
            .is_some_and(|&w| (w & (1u64 << (idx & 63))) != 0)
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn clear_box_layout(&mut self, idx: usize) {
        if self.scratch.baseline_probe_depth != 0 { return; }
        if !self.boxes[idx].bit_eq(&BoxLayout::ZERO) {
            self.mark_box_written(idx);
            self.boxes[idx] = BoxLayout::ZERO;
        }
        if self.has_uniform_grid_tracking() {
            self.evict_uniform_grid_unjournaled(idx as u64);
        }
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn set_box_layout(&mut self, idx: usize, l: &Layout) {
        self.set_box_layout_precomputed(idx, BoxLayout::from_layout(l));
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn set_box_x(&mut self, idx: usize, next_x: f32) {
        if self.scratch.baseline_probe_depth != 0 { return; }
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
    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
    pub(crate) fn set_hidden_cleared(&mut self, idx: usize) {
        if self.phase != CommitPhase::PartialFlattening && !self.meta[idx].is_hidden_cleared() {
            self.meta[idx].len_and_flags |= HIDDEN_CLEARED_BIT;
            self.hidden_cleared_count += 1;
        }
    }

    #[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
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
        let state = *self.slot_state.get(s as usize)?;
        is_mounted(state).then(|| self.resolved_node_idx(s) as usize)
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
        } else if self.phase == CommitPhase::Flattening && idx < self.full_undo.saved_meta_len && self.born_commit[idx] != self.commit_gen {
            self.record_full_slot_undo(slot.0);
        }
        self.leaf_hashes.get_mut(idx).map_or(0, |h| core::mem::replace(h, 0))
    }

    #[inline]
    pub fn set_leaf_hash(&mut self, slot: SlotId, hash: u64) {
        let idx = slot.0 as usize;
        if self.phase == CommitPhase::PartialFlattening && idx < self.partial.saved_meta_len && self.born_commit[idx] != self.commit_gen {
            self.record_partial_slot_undo(slot.0);
        } else if self.phase == CommitPhase::Flattening && idx < self.full_undo.saved_meta_len && self.born_commit[idx] != self.commit_gen {
            self.record_full_slot_undo(slot.0);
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
        let is_pre_full = self.phase == CommitPhase::Flattening
            && idx < self.full_undo.saved_meta_len
            && self.born_commit[idx] != self.commit_gen;
        if is_pre_full {
            let prev = core::mem::replace(&mut self.styles[idx], style);
            self.full_undo.style_undo.push((id.0, prev));
        } else { self.styles[idx] = style; }
        self.meta[idx].set_style_flags(encode_style_flags(self.styles[idx].compute_style_flags()));
        self.invalidate_cull_column_slot(id.0);
        self.clear_hidden_cleared(idx);
        if !self.grid_infos.is_empty() && self.styles[idx].display() != Display::Grid
            && let Some(prev) = self.grid_infos.remove(&(id.0 as u64))
            && is_pre_full
        {
            self.full_undo.grid_info_undo.push((id.0 as u64, prev));
        }
        let style_journaled = self.phase == CommitPhase::BetweenCommits || is_pre_full;
        if self.has_uniform_grid_tracking() {
            if style_journaled {
                self.remove_uniform_grid(id.0 as u64);
            } else {
                self.evict_uniform_grid_unjournaled(id.0 as u64);
            }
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
            if self.has_uniform_grid_tracking() {
                if style_journaled {
                    self.invalidate_uniform_grid_ancestor_slot(anc.0, is_oof);
                } else {
                    self.evict_uniform_grid_unjournaled(anc.0 as u64);
                }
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
        let is_pre_full = self.phase == CommitPhase::Flattening
            && idx < self.full_undo.saved_meta_len
            && self.born_commit[idx] != self.commit_gen;
        if is_pre_full {
            let prev = core::mem::replace(&mut self.styles[idx], style);
            self.full_undo.style_undo.push((id.0, prev));
        } else { self.styles[idx] = style; }
        self.meta[idx].set_style_flags(encode_style_flags(self.styles[idx].compute_style_flags()));
        self.invalidate_cull_column_slot(id.0);
        self.clear_hidden_cleared(idx);
        if !self.grid_infos.is_empty() && self.styles[idx].display() != Display::Grid {
            self.grid_infos.remove(&(id.0 as u64));
        }
        if self.has_uniform_grid_tracking() {
            if self.phase == CommitPhase::BetweenCommits || is_pre_full {
                self.remove_uniform_grid(id.0 as u64);
            } else {
                self.evict_uniform_grid_unjournaled(id.0 as u64);
            }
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
        if self.has_uniform_grid_tracking() {
            if self.phase == CommitPhase::BetweenCommits {
                self.invalidate_uniform_grid_ancestor_slot(id.0, false);
            } else {
                self.evict_uniform_grid_unjournaled(id.0 as u64);
            }
        }
        for anc in ancestors {
            let ai = anc.0 as usize;
            let was_empty = matches!(
                self.caches[ai].clear(&mut self.cache_overflow[ai], &mut self.cache_overflows),
                ClearState::AlreadyEmpty
            );
            if self.has_uniform_grid_tracking() {
                if self.phase == CommitPhase::BetweenCommits {
                    self.invalidate_uniform_grid_ancestor_slot(anc.0, false);
                } else {
                    self.evict_uniform_grid_unjournaled(anc.0 as u64);
                }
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
        self.invalidate_active_scroll_cull_auto_height();
        self.scroll_cull_targets = targets;
        self.invalidate_active_scroll_cull_auto_height();
    }

    #[inline]
    pub fn scroll_cull_targets(&self) -> &[ScrollCullTarget] {
        &self.scroll_cull_targets
    }

    #[inline]
    pub fn take_scroll_cull_targets(&mut self) -> Vec<ScrollCullTarget> {
        self.invalidate_active_scroll_cull_auto_height();
        core::mem::take(&mut self.scroll_cull_targets)
    }

    #[inline]
    pub fn clear_scroll_cull_targets(&mut self) {
        self.invalidate_active_scroll_cull_auto_height();
        self.scroll_cull_targets.clear();
        self.clear_cull_materializing();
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
    fn prev_boxes_append_only_lazy_index_and_partial_flatten() {
        let (mut st, slots) = make_store(48);

        // Exactly 16 reverse-order writes stay append-only on the 0 B linear fast path.
        let mut written = Vec::new();
        for i in (2..33).step_by(2).rev() {
            write_slot(&mut st, slots[i]);
            written.push(slots[i]);
        }
        assert_eq!(written.len(), 16);
        assert_eq!(
            st.prev_boxes.borrow().iter().map(|&(k, _)| k).collect::<Vec<_>>(),
            written.iter().map(|s| s.0).collect::<Vec<_>>()
        );
        for &slot in &written {
            assert!(st.prev_box_layout(slot).bit_eq(&saved_box(slot)));
        }
        assert_eq!(st.prev_box_index.borrow().indexed_len, 0);
        assert_eq!(st.prev_box_index.borrow().slots.capacity(), 0);

        // 17th write allocates the lazy direct index on lookup without reordering `prev_boxes`.
        write_slot(&mut st, slots[1]);
        written.push(slots[1]);
        assert_eq!(st.prev_box_index.borrow().slots.capacity(), 0);
        let inline_before = st.storage_stats().inline_buffer_bytes;
        assert!(st.prev_box_layout(slots[1]).bit_eq(&saved_box(slots[1])));
        let index_cap = st.prev_box_index.borrow().slots.capacity();
        assert!(index_cap > slots[32].0 as usize);
        assert_eq!(st.prev_box_index.borrow().indexed_len, 17);
        assert_eq!(
            st.storage_stats().inline_buffer_bytes,
            inline_before + index_cap * core::mem::size_of::<u32>()
        );
        assert_eq!(
            st.prev_boxes.borrow().iter().map(|&(k, _)| k).collect::<Vec<_>>(),
            written.iter().map(|s| s.0).collect::<Vec<_>>()
        );

        // Incremental writes between lookups scatter only the new tail on the next lookup.
        for i in [35, 3, 33, 5, 34] {
            write_slot(&mut st, slots[i]);
            written.push(slots[i]);
        }
        assert_eq!(st.prev_box_index.borrow().indexed_len, 17);
        assert!(st.prev_box_layout(slots[35]).bit_eq(&saved_box(slots[35])));
        assert_eq!(st.prev_box_index.borrow().indexed_len, written.len());
        for &slot in &written {
            assert!(st.prev_box_layout(slot).bit_eq(&saved_box(slot)));
        }

        // `PartialFlattening` keeps `prev_boxes` append-only while indexing past 16 items, and abort clamps cleanly.
        let (mut st, slots) = make_store(48);
        write_slot(&mut st, slots[20]);
        write_slot(&mut st, slots[30]);
        st.begin_partial_commit([slots[0]]);
        write_slot(&mut st, slots[25]);
        for i in 1..=17 {
            write_slot(&mut st, slots[i]);
        }
        let head = vec![slots[20].0, slots[30].0, slots[25].0];
        assert_eq!(st.prev_boxes.borrow().len(), 20);
        assert!(st.prev_box_layout(slots[20]).bit_eq(&saved_box(slots[20])));
        assert!(st.prev_box_layout(slots[25]).bit_eq(&saved_box(slots[25])));
        assert!(st.prev_box_layout(slots[17]).bit_eq(&saved_box(slots[17])));
        assert!(st.prev_box_layout(slots[40]).bit_eq(&saved_box(slots[40])));
        assert_eq!(st.prev_box_index.borrow().indexed_len, 20);
        assert_eq!(st.prev_boxes.borrow()[..3].iter().map(|&(k, _)| k).collect::<Vec<_>>(), head);

        st.abort_partial_commit();
        assert_eq!(st.prev_box_index.borrow().indexed_len, 2);
        assert_eq!(
            st.prev_boxes.borrow().iter().map(|&(k, _)| k).collect::<Vec<_>>(),
            vec![slots[20].0, slots[30].0]
        );
        assert!(!st.is_box_written(slots[25]));
        assert!(st.prev_box_layout(slots[20]).bit_eq(&saved_box(slots[20])));

        // Stale entry `slots[25] -> 2` left by abort must not alias `slots[31]` after reusing index `2`.
        st.mark_new_box_written(slots[25].0 as usize);
        for i in 31..=45 {
            write_slot(&mut st, slots[i]);
        }
        assert!(st.prev_box_layout(slots[25]).bit_eq(&BoxLayout::ZERO));
        assert!(st.prev_box_layout(slots[31]).bit_eq(&saved_box(slots[31])));
    }

    #[test]
    fn prev_boxes_cursor_matches_prev_box_layout_across_orders_index_and_partial() {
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

        // 2. Exactly 16 out-of-order entries stay unindexed + written-without-prev & unwritten slots.
        let (mut st, slots) = make_store(64);
        assert!(!st.has_retired_boxes());
        for i in (2..33).step_by(2).rev() {
            write_slot(&mut st, slots[i]);
        }
        st.mark_new_box_written(slots[60].0 as usize);
        let mixed = [
            slots[2],
            slots[4],
            slots[3],
            slots[30],
            slots[30],
            slots[1],
            slots[55],
            slots[60], // written without prev entry -> ZERO
            slots[61], // unwritten -> saved_box
            slots[0],  // jump to start (unwritten)
            slots[40],
            SlotId(999),
        ];
        check_all(&st, &slots);
        check_all(&st, &mixed);
        assert_eq!(st.prev_box_index.borrow().indexed_len, 0);
        assert_eq!(st.prev_box_index.borrow().slots.capacity(), 0);

        // 3. 17th+ entry populates `prev_box_index` in `prev_boxes_cursor` without `BorrowMutError`.
        write_slot(&mut st, slots[1]);
        for i in (40..=56).rev() {
            write_slot(&mut st, slots[i]);
        }
        let order: Vec<u32> = st.prev_boxes.borrow().iter().map(|&(k, _)| k).collect();
        check_all(&st, &mixed);
        assert_eq!(st.prev_box_index.borrow().indexed_len, st.prev_boxes.borrow().len());
        assert_eq!(st.prev_boxes.borrow().iter().map(|&(k, _)| k).collect::<Vec<_>>(), order);
        check_all(&st, &slots);

        // 4. `PartialFlattening` keeps `prev_boxes` append-only past 16 items and rolls back cleanly.
        let (mut st, slots) = make_store(48);
        write_slot(&mut st, slots[20]);
        write_slot(&mut st, slots[30]);
        st.begin_partial_commit([slots[0]]);
        write_slot(&mut st, slots[25]);
        for i in 1..=17 {
            write_slot(&mut st, slots[i]);
        }
        let head = vec![slots[20].0, slots[30].0, slots[25].0];
        check_all(&st, &slots);
        check_all(&st, &[slots[30], slots[25], slots[1], slots[17], slots[40], slots[20]]);
        assert_eq!(st.prev_box_index.borrow().indexed_len, 20);
        assert_eq!(st.prev_boxes.borrow()[..3].iter().map(|&(k, _)| k).collect::<Vec<_>>(), head);
        st.abort_partial_commit();
        assert_eq!(st.prev_box_index.borrow().indexed_len, 2);
        check_all(&st, &[slots[20], slots[25], slots[30], slots[40]]);
    }
}
