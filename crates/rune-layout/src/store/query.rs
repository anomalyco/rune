//! Queries, dirty propagation, box-written tracking, and parking snapshots for [`LayoutStore`].

use crate::cache::{CompactCache, NO_OVERFLOW};
use crate::flex::cull::{ScrollCullTarget, normalize_pinned_children};
use crate::geom::Size;
use crate::style::LayoutStyle;
use crate::types::{ClearState, DetailedGridInfo, DetailedLayoutInfo, Display, Layout};

use super::slot::{ANCESTORS_STALE_BIT, BoxLayout, MUTATED_BIT, SlotChildIter, SlotId};
use super::{
    CommitPhase, LayoutStore, ParkedSlotLayout, UNMOUNTED, UniformDirtyEvent,
    invalidate_uniform_grid_ancestor,
};

impl LayoutStore {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn live_count(&self) -> usize {
        self.dense_live + self.sparse_by_key.len()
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
            && self.node_idx.get(idx).copied().is_some_and(|n| n != UNMOUNTED)
        {
            debug_assert_eq!(self.key_get(key), Some(id.0));
            self.styles.get(idx)
        } else {
            None
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn mark_box_written(&mut self, idx: usize) {
        if !self.boxes_clean_since_apply {
            return;
        }
        let word = idx >> 6;
        if word >= self.box_written_slots.len() {
            self.box_written_slots.resize(word + 1, 0);
        }
        let bit = 1u64 << (idx & 63);
        if self.phase == CommitPhase::PartialFlattening
            && word < self.partial.saved_box_written_len
            && (self.box_written_slots[word] & bit) == 0
        {
            self.partial.box_written_undo.push((word, self.box_written_slots[word]));
        }
        self.box_written_slots[word] |= bit;
    }

    #[inline]
    pub fn clear_box_written(&mut self) {
        self.box_written_slots.fill(0);
        self.boxes_clean_since_apply = true;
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
        self.boxes[idx] = BoxLayout::ZERO;
        if !self.uniform_grids.is_empty() {
            self.uniform_grids.remove(&(idx as u64));
        }
        self.mark_box_written(idx);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn set_box_layout(&mut self, idx: usize, l: &Layout) {
        let next = BoxLayout::from_layout(l);
        if !self.boxes[idx].bit_eq(&next) {
            self.boxes[idx] = next;
            self.mark_box_written(idx);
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
        (idx != UNMOUNTED).then_some(idx as usize)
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
            node_idx,
            prev_children,
            curr_children,
            uniform_grids,
            scratch,
            phase,
            ..
        } = self;
        if meta[idx].child_len() == 0 {
            return;
        }
        let is_flattening = *phase == CommitPhase::Flattening;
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
            let arena = if is_flattening && node_idx.get(cur as usize).copied() == Some(UNMOUNTED) {
                prev_children.as_slice()
            } else {
                curr_children.as_slice()
            };
            if let Some(end) = start.checked_add(len)
                && let Some(kids) = arena.get(start..end)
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