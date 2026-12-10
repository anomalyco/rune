//! Retained no-second-tree layout store (`LayoutStore`) driving Taffy 0.15's solver directly.
//!
//! Instead of maintaining a general-purpose `TaffyTree` (`SlotMap`s / `SparseSet`, parent links,
//! per-node child `Vec`s, dual 92-byte `Layout`s, and `Option<NodeContext>`), `LayoutStore` holds:
//! - Dense 160-byte `RetainedSlot`s indexed directly by `SlotId(u32)` (`NodeId`), with sparse
//!   side tables for leaf `measures`, rare `grid_infos`, border/percent `resolved_insets`, and
//!   a recycled `CacheOverflowPool` slab for multi-measure / cold-final cache overflows.
//! - Double-buffered flat `Vec<u32>` child arenas (`prev_children` / `curr_children`) plus a
//!   reusable DFS `child_scratch` stack so `flatten` allocates zero child `Vec`s.
//! - Single-pass post-order dirty propagation during `flatten`, with an `O(1)` warm unmount check
//!   when the mounted key count is unchanged.

#![forbid(unsafe_code)]

mod slot;
mod trim;

pub use slot::{BoxLayout, SlotChildIter, SlotId};
pub(crate) use slot::RetainedSlot;

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use taffy::DetailedGridInfo;
use taffy::compute::compute_root_layout;
use taffy::geometry::Size;
use taffy::style::{AvailableSpace, Display};
use taffy::tree::{ClearState, DetailedLayoutInfo, Layout, LayoutInput, LayoutOutput};

use crate::cache::{CacheOverflowPool, CompactCache, NO_OVERFLOW};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;
use slot::{CHILD_LEN_MASK, HAS_CTX_BIT, INSET_INLINE_PAD, INSET_MODE_MASK, INSET_SIDE, INSET_ZERO, MUTATED_BIT};

/// Memory breakdown for a layout store instance.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageStats {
    pub live_nodes: usize,
    pub slot_capacity: usize,
    pub sparse_capacity: usize,
    pub bytes_per_slot: usize,
    pub inline_buffer_bytes: usize,
    pub child_heap_bytes: usize,
    pub cold_style_bytes: usize,
    pub cold_cache_bytes: usize,
    pub cold_aux_bytes: usize,
    pub total_retained_bytes: usize,
}

const UNMOUNTED: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum CommitPhase {
    #[default]
    BetweenCommits,
    Flattening,
}

#[derive(Default)]
pub(crate) struct FxU64(u64);

impl Hasher for FxU64 {
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h = (h.rotate_left(5) ^ (b as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
        self.0 = h;
    }

    #[inline(always)]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline(always)]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

pub(crate) type KeyMap<V> = HashMap<u64, V, BuildHasherDefault<FxU64>>;

#[inline]
fn clear_slot_resources(
    slot: &mut RetainedSlot,
    slot_id: u32,
    cache_overflows: &mut CacheOverflowPool,
    grid_infos: &mut KeyMap<DetailedLayoutInfo>,
    measures: &mut KeyMap<u64>,
    resolved_insets: &mut KeyMap<[f32; 4]>,
) {
    if slot.cache_overflow != NO_OVERFLOW {
        cache_overflows.release(&mut slot.cache_overflow);
    }
    if slot.has_context() {
        measures.remove(&(slot_id as u64));
    }
    if slot.inset_mode() == INSET_SIDE {
        resolved_insets.remove(&(slot_id as u64));
    }
    if !grid_infos.is_empty() {
        grid_infos.remove(&(slot_id as u64));
    }
    *slot = RetainedSlot::empty();
}

#[inline]
fn preserve_inline_inset(
    slot: &mut RetainedSlot,
    slot_id: u32,
    new_style: &CompactStyle,
    resolved_insets: &mut KeyMap<[f32; 4]>,
) {
    if slot.inset_mode() == INSET_INLINE_PAD
        && let Some(old_pad) = slot.style.inline_length_padding()
        && new_style.inline_length_padding().map(|p| p.map(f32::to_bits)) != Some(old_pad.map(f32::to_bits))
    {
        resolved_insets.insert(slot_id as u64, old_pad);
        slot.set_inset_mode(INSET_SIDE);
    }
}

/// Retained layout store integrated directly with Rune's commit pass.
#[derive(Debug, Clone, Default)]
pub struct LayoutStore {
    pub(crate) slots: Vec<RetainedSlot>,
    pub(crate) node_idx: Vec<u32>,
    by_key: KeyMap<u32>,
    free: Vec<u32>,
    prev_children: Vec<u32>,
    pub(crate) curr_children: Vec<u32>,
    child_scratch: Vec<u32>,
    mutated_slots: Vec<u32>,
    pub(crate) cache_overflows: CacheOverflowPool,
    pub(crate) grid_infos: KeyMap<DetailedLayoutInfo>,
    measures: KeyMap<u64>,
    resolved_insets: KeyMap<[f32; 4]>,
    phase: CommitPhase,
    prev_live: usize,
    visited_existing: usize,
    last_computed: usize,
    total_computed: usize,
}

impl LayoutStore {
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(32)
    }

    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            slots: Vec::with_capacity(capacity),
            node_idx: Vec::with_capacity(capacity),
            by_key: KeyMap::with_capacity_and_hasher(capacity, Default::default()),
            free: Vec::new(),
            prev_children: Vec::with_capacity(capacity),
            curr_children: Vec::with_capacity(capacity),
            child_scratch: Vec::with_capacity(if capacity == 0 { 0 } else { 64 }),
            mutated_slots: Vec::new(),
            cache_overflows: CacheOverflowPool::new(),
            grid_infos: KeyMap::default(),
            measures: KeyMap::default(),
            resolved_insets: KeyMap::default(),
            phase: CommitPhase::BetweenCommits,
            prev_live: 0,
            visited_existing: 0,
            last_computed: 0,
            total_computed: 0,
        }
    }

    #[inline]
    pub fn live_count(&self) -> usize {
        self.by_key.len()
    }

    /// Starts a new flatten pass, swapping the flat child arena without deallocating.
    #[inline]
    pub fn begin_commit(&mut self) {
        self.phase = CommitPhase::Flattening;
        core::mem::swap(&mut self.prev_children, &mut self.curr_children);
        self.curr_children.clear();
        self.child_scratch.clear();
        self.node_idx.fill(UNMOUNTED);
        self.prev_live = self.by_key.len();
        self.visited_existing = 0;
    }

    #[inline(always)]
    pub fn begin_children(&self) -> usize {
        self.child_scratch.len()
    }

    #[inline(always)]
    pub fn push_child(&mut self, child: SlotId) {
        self.child_scratch.push(child.0);
    }

    /// Whether `key` still owns `slot` and has not been claimed or mutated earlier in this commit.
    #[inline]
    pub fn can_reuse(&self, key: u64, slot: SlotId) -> bool {
        let idx = slot.0 as usize;
        self.by_key.get(&key) == Some(&slot.0)
            && self.node_idx.get(idx).copied() == Some(UNMOUNTED)
            && self.slots.get(idx).is_some_and(|s| !s.has_mutated())
    }

    /// Whether `key` has already been claimed earlier in this commit.
    #[inline]
    pub fn is_used_this_commit(&self, key: u64) -> bool {
        self.by_key
            .get(&key)
            .is_some_and(|&s| self.node_idx.get(s as usize).copied() != Some(UNMOUNTED))
    }

    /// Reuses an unchanged slot (`memo_reuse`) by copying its previous child slice into
    /// `curr_children` and updating its `node_idx` without re-checking style or cache.
    #[inline]
    pub fn reuse_slot(&mut self, slot: SlotId, node_idx: u32) {
        let idx = slot.0 as usize;
        debug_assert!(idx < self.slots.len());
        if self.node_idx[idx] == UNMOUNTED {
            self.visited_existing += 1;
        }
        self.node_idx[idx] = node_idx;
        let old_start = self.slots[idx].child_start as usize;
        let len = self.slots[idx].child_len() as usize;
        let new_start = self.curr_children.len() as u32;
        if len > 0 {
            self.curr_children
                .extend_from_slice(&self.prev_children[old_start..old_start + len]);
        }
        self.slots[idx].child_start = new_start;
    }

    /// Rebases a slice of `(old_key, new_key, slot, node_idx)` entries when a memoized subtree
    /// moves to a new parent path, preserving each slot's warm cache and children.
    pub fn rekey_and_reuse_batch(
        &mut self,
        items: impl ExactSizeIterator<Item = (u64, u64, SlotId, u32)> + Clone,
    ) {
        for (old_key, _, slot, _) in items.clone() {
            let removed = self.by_key.remove(&old_key);
            debug_assert_eq!(removed, Some(slot.0));
        }
        for (_, new_key, slot, node_idx) in items {
            if let Some(stale) = self.by_key.remove(&new_key) {
                clear_slot_resources(
                    &mut self.slots[stale as usize],
                    stale,
                    &mut self.cache_overflows,
                    &mut self.grid_infos,
                    &mut self.measures,
                    &mut self.resolved_insets,
                );
                self.node_idx[stale as usize] = UNMOUNTED;
                self.free.push(stale);
                self.prev_live = self.prev_live.saturating_sub(1);
            }
            self.by_key.insert(new_key, slot.0);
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
        let new_kids = &self.child_scratch[child_mark..];
        let child_start = self.curr_children.len() as u32;
        let child_len = new_kids.len() as u32;
        debug_assert!(child_len <= CHILD_LEN_MASK);
        self.curr_children.extend_from_slice(new_kids);

        if let Some(&s) = self.by_key.get(&key) {
            let idx = s as usize;
            let prev_idx = &mut self.node_idx[idx];
            let first_visit = *prev_idx == UNMOUNTED;
            if first_visit {
                self.visited_existing += 1;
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
            if !self.grid_infos.is_empty() && (slot.style.display() != Display::Grid || child_len == 0) {
                self.grid_infos.remove(&(s as u64));
            }
            slot.child_start = child_start;

            let had_measure = slot.has_context();
            let has_measure = measure.is_some();
            let measure_changed = match (had_measure, measure) {
                (false, None) => false,
                (false, Some(new_m)) => {
                    self.measures.insert(s as u64, new_m);
                    true
                }
                (true, None) => {
                    self.measures.remove(&(s as u64));
                    true
                }
                (true, Some(new_m)) => {
                    if let Some(old_m) = self.measures.get_mut(&(s as u64)) {
                        let changed = force_measure_dirty || *old_m != new_m;
                        *old_m = new_m;
                        changed
                    } else {
                        self.measures.insert(s as u64, new_m);
                        true
                    }
                }
            };
            let was_mutated = slot.has_mutated();
            let now_mutated = was_mutated || style_changed || kids_changed || measure_changed;
            let inset_bits = slot.child_len_and_flags & INSET_MODE_MASK;
            slot.child_len_and_flags = child_len
                | inset_bits
                | if has_measure { HAS_CTX_BIT } else { 0 }
                | if now_mutated { MUTATED_BIT } else { 0 };

            let dirty = style_changed || kids_changed || measure_changed || children_dirty;
            if dirty {
                slot.cache.clear(&mut slot.cache_overflow, &mut self.cache_overflows);
            }
            if now_mutated && !was_mutated {
                self.mutated_slots.push(s);
            }
            self.child_scratch.truncate(child_mark);
            (SlotId(s), dirty)
        } else {
            self.child_scratch.truncate(child_mark);
            let new_slot = RetainedSlot {
                style,
                cache: CompactCache::new(),
                box_rect: [0.0; 4],
                child_start,
                child_len_and_flags: child_len
                    | if measure.is_some() { HAS_CTX_BIT } else { 0 }
                    | MUTATED_BIT,
                cache_overflow: NO_OVERFLOW,
            };
            let s = if let Some(free_s) = self.free.pop() {
                let idx = free_s as usize;
                self.slots[idx] = new_slot;
                self.node_idx[idx] = node_idx;
                free_s
            } else {
                let s = self.slots.len() as u32;
                self.slots.push(new_slot);
                self.node_idx.push(node_idx);
                s
            };
            if let Some(m) = measure {
                self.measures.insert(s as u64, m);
            }
            self.mutated_slots.push(s);
            self.by_key.insert(key, s);
            (SlotId(s), true)
        }
    }

    /// Frees any slots not visited during `flatten` without renumbering kept `SlotId`s, so
    /// measurement retries still see stable `SlotId`s on `old_nodes`.
    #[inline]
    pub fn finish_flatten(&mut self) {
        self.phase = CommitPhase::BetweenCommits;
        if self.visited_existing == self.prev_live {
            return;
        }
        let Self {
            slots,
            node_idx,
            by_key,
            free,
            cache_overflows,
            grid_infos,
            measures,
            resolved_insets,
            ..
        } = self;
        by_key.retain(|_, &mut s| {
            let idx = s as usize;
            if node_idx[idx] == UNMOUNTED {
                clear_slot_resources(
                    &mut slots[idx],
                    s,
                    cache_overflows,
                    grid_infos,
                    measures,
                    resolved_insets,
                );
                free.push(s);
                false
            } else {
                true
            }
        });
    }

    /// Finishes a flatten pass, recycling unvisited slots and compacting when sparse.
    #[inline]
    pub fn end_commit(&mut self, root: &mut SlotId, remap: impl FnMut(u32, SlotId)) {
        self.finish_flatten();
        self.compact_with_root(root, remap);
    }

    #[inline(always)]
    pub fn style(&self, id: SlotId) -> &CompactStyle {
        &self.slots[id.0 as usize].style
    }

    /// Returns the stored style for `(key, id)` when `id` is still mounted for `key` in the
    /// current commit, or `None` if `id` was retired, recycled, or invalidated by compaction.
    #[inline]
    pub fn mounted_style(&self, key: u64, id: SlotId) -> Option<&CompactStyle> {
        let idx = id.0 as usize;
        if self.by_key.get(&key) == Some(&id.0)
            && self.node_idx.get(idx).copied().is_some_and(|n| n != UNMOUNTED)
        {
            self.slots.get(idx).map(|s| &s.style)
        } else {
            None
        }
    }

    #[inline(always)]
    pub(crate) fn clear_box_layout(&mut self, idx: usize) {
        let slot = &mut self.slots[idx];
        slot.box_rect = [0.0; 4];
        if slot.inset_mode() == INSET_SIDE {
            self.resolved_insets.remove(&(idx as u64));
        }
        slot.set_inset_mode(INSET_ZERO);
    }

    #[inline(always)]
    pub(crate) fn set_box_layout(&mut self, idx: usize, l: &Layout) {
        let slot = &mut self.slots[idx];
        slot.box_rect = [l.location.x, l.location.y, l.size.width, l.size.height];
        let inset = [
            l.padding.left + l.border.left,
            l.padding.top + l.border.top,
            l.padding.right + l.border.right,
            l.padding.bottom + l.border.bottom,
        ];
        let inset_bits = inset.map(f32::to_bits);
        let prev_mode = slot.inset_mode();
        if inset_bits == [0; 4] {
            if prev_mode == INSET_SIDE {
                self.resolved_insets.remove(&(idx as u64));
            }
            slot.set_inset_mode(INSET_ZERO);
        } else if slot
            .style
            .inline_length_padding()
            .is_some_and(|p| p.map(f32::to_bits) == inset_bits)
        {
            if prev_mode == INSET_SIDE {
                self.resolved_insets.remove(&(idx as u64));
            }
            slot.set_inset_mode(INSET_INLINE_PAD);
        } else {
            slot.set_inset_mode(INSET_SIDE);
            self.resolved_insets.insert(idx as u64, inset);
        }
    }

    #[inline(always)]
    pub fn box_layout(&self, id: SlotId) -> BoxLayout {
        let slot = &self.slots[id.0 as usize];
        let [x, y, w, h] = slot.box_rect;
        let inset = match slot.inset_mode() {
            INSET_ZERO => [0.0; 4],
            INSET_INLINE_PAD => slot.style.inline_length_padding().unwrap_or([0.0; 4]),
            _ => self.resolved_insets.get(&(id.0 as u64)).copied().unwrap_or([0.0; 4]),
        };
        BoxLayout { x, y, w, h, inset }
    }

    /// Resolved grid track positions, counts, line names, and item placements from the most
    /// recent `PerformLayout` of a `Display::Grid` container with children, or `None` otherwise.
    #[inline]
    pub fn detailed_grid_info(&self, id: SlotId) -> Option<&DetailedGridInfo> {
        match self.grid_infos.get(&(id.0 as u64))? {
            DetailedLayoutInfo::Grid(info) => Some(info.as_ref()),
            DetailedLayoutInfo::None => None,
        }
    }

    /// First baseline offset from `id`'s top border edge in layout points, when the most recent
    /// `PerformLayout` produced one (a text leaf or a container with an in-flow baseline).
    #[inline(always)]
    pub fn first_baseline(&self, id: SlotId) -> Option<f32> {
        self.slots[id.0 as usize].cache.final_first_baseline()
    }

    /// Whether `id` currently holds a warm cached layout entry (false after `mark_all_dirty`).
    #[inline(always)]
    pub fn has_cached_layout(&self, id: SlotId) -> bool {
        self.slots
            .get(id.0 as usize)
            .is_some_and(|s| !s.cache.is_empty())
    }

    /// Returns the index in the current commit's `nodes` slice for `key`, if mounted this commit.
    #[inline]
    pub fn mounted_node_index(&self, key: u64) -> Option<usize> {
        let &s = self.by_key.get(&key)?;
        let idx = *self.node_idx.get(s as usize)?;
        (idx != UNMOUNTED).then_some(idx as usize)
    }

    pub fn measure_hash(&self, key: u64) -> Option<Option<u64>> {
        let &s = self.by_key.get(&key)?;
        let slot = &self.slots[s as usize];
        Some(slot.has_context().then(|| self.measures.get(&(s as u64)).copied().unwrap_or(0)))
    }

    /// Updates `id`'s style (for intra-commit two-pass refits like `aspect_fit` and `anchored_fit`)
    /// and clears `id`'s and its ancestors' layout caches.
    #[inline]
    pub fn set_style_and_mark_ancestors(
        &mut self,
        id: SlotId,
        style: CompactStyle,
        ancestors: impl IntoIterator<Item = SlotId>,
    ) {
        let Self {
            slots,
            mutated_slots,
            cache_overflows,
            grid_infos,
            resolved_insets,
            ..
        } = self;
        let slot = &mut slots[id.0 as usize];
        if !slot.has_mutated() {
            slot.child_len_and_flags |= MUTATED_BIT;
            mutated_slots.push(id.0);
        }
        preserve_inline_inset(slot, id.0, &style, resolved_insets);
        slot.style = style;
        if !grid_infos.is_empty() && slot.style.display() != Display::Grid {
            grid_infos.remove(&(id.0 as u64));
        }
        slot.cache.clear(&mut slot.cache_overflow, cache_overflows);
        for anc in ancestors {
            let anc_slot = &mut slots[anc.0 as usize];
            if matches!(
                anc_slot.cache.clear(&mut anc_slot.cache_overflow, cache_overflows),
                ClearState::AlreadyEmpty
            ) {
                break;
            }
        }
    }

    /// Clears `id`'s and its ancestors' layout caches without modifying style.
    #[inline]
    pub fn mark_dirty_and_ancestors(&mut self, id: SlotId, ancestors: impl IntoIterator<Item = SlotId>) {
        let Self {
            slots,
            cache_overflows,
            ..
        } = self;
        let slot = &mut slots[id.0 as usize];
        slot.cache.clear(&mut slot.cache_overflow, cache_overflows);
        for anc in ancestors {
            let anc_slot = &mut slots[anc.0 as usize];
            if matches!(
                anc_slot.cache.clear(&mut anc_slot.cache_overflow, cache_overflows),
                ClearState::AlreadyEmpty
            ) {
                break;
            }
        }
    }

    /// Clears every live slot's layout cache (e.g. when switching font families).
    pub fn mark_all_dirty(&mut self) {
        let Self {
            slots,
            by_key,
            cache_overflows,
            ..
        } = self;
        for &s in by_key.values() {
            let slot = &mut slots[s as usize];
            slot.cache.clear(&mut slot.cache_overflow, cache_overflows);
        }
    }

    /// Number of cache-miss node layout evaluations executed by the most recent
    /// [`Self::compute_layout`] or [`Self::compute_subtree_layout`] call.
    #[inline]
    pub fn last_computed_nodes(&self) -> usize {
        self.last_computed
    }

    /// Resets the cumulative multi-pass node evaluation counter before starting a layout pass.
    #[inline]
    pub fn reset_computed_nodes(&mut self) {
        self.total_computed = 0;
    }

    /// Cumulative cache-miss node layout evaluations executed across all [`Self::compute_layout`]
    /// and [`Self::compute_subtree_layout`] calls since the last [`Self::reset_computed_nodes`].
    #[inline]
    pub fn total_computed_nodes(&self) -> usize {
        self.total_computed
    }

    /// Whether [`Self::compute_subtree_layout`] preserves `subroot`'s location inside its parent.
    #[inline]
    pub const fn supports_subtree_layout(&self) -> bool {
        true
    }

    pub fn compute_layout<F>(&mut self, root: SlotId, available_space: Size<AvailableSpace>, measure_leaf: F)
    where
        F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
    {
        let mut view = LayoutStoreView {
            store: self,
            measure_leaf,
            in_whole_rows_col: false,
            container_ctx: None,
            computed_nodes: 0,
        };
        compute_root_layout(&mut view, root.to_taffy(), available_space);
        let computed = view.computed_nodes;
        self.last_computed = computed;
        self.total_computed = self.total_computed.saturating_add(computed);
    }

    /// Recomputes layout rooted at an interior node whose border-box size is already fixed by its
    /// definite style, preserving its parent-space `(x, y)` origin.
    pub fn compute_subtree_layout<F>(
        &mut self,
        subroot: SlotId,
        available_space: Size<AvailableSpace>,
        measure_leaf: F,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
    {
        let (orig_x, orig_y) = {
            let r = self.slots[subroot.0 as usize].box_rect;
            (r[0], r[1])
        };
        let mut view = LayoutStoreView {
            store: self,
            measure_leaf,
            in_whole_rows_col: false,
            container_ctx: None,
            computed_nodes: 0,
        };
        compute_root_layout(&mut view, subroot.to_taffy(), available_space);
        let computed = view.computed_nodes;
        let slot = &mut self.slots[subroot.0 as usize];
        slot.box_rect[0] = orig_x;
        slot.box_rect[1] = orig_y;
        self.last_computed = computed;
        self.total_computed = self.total_computed.saturating_add(computed);
    }
}

#[cfg(test)]
mod store_tests {
    use super::LayoutStore;

    #[test]
    fn with_capacity_zero_allocates_no_child_scratch() {
        let zero = LayoutStore::with_capacity(0);
        assert_eq!(zero.slots.capacity(), 0);
        assert_eq!(zero.node_idx.capacity(), 0);
        assert_eq!(zero.by_key.capacity(), 0);
        assert_eq!(zero.prev_children.capacity(), 0);
        assert_eq!(zero.curr_children.capacity(), 0);
        assert_eq!(zero.child_scratch.capacity(), 0);
        assert_eq!(zero.grid_infos.capacity(), 0);
        assert_eq!(zero.measures.capacity(), 0);
        assert_eq!(zero.resolved_insets.capacity(), 0);
        assert_eq!(zero.cache_overflows.capacity(), 0);

        let nonzero = LayoutStore::with_capacity(8);
        assert!(nonzero.child_scratch.capacity() >= 64);
    }

    #[test]
    fn first_baseline_reads_cached_perform_layout_entry() {
        use taffy::geometry::Size;
        use taffy::style::AvailableSpace;
        use taffy::tree::{Baselines, LayoutOutput};
        use crate::style::CompactStyle;

        let mut store = LayoutStore::new();
        store.begin_commit();
        let mark = store.begin_children();
        let (mut root, _) = store.sync_node(1, 0, CompactStyle::default(), Some(7), false, mark, false);
        store.end_commit(&mut root, |_, _| {});
        assert_eq!(store.first_baseline(root), None);

        let room = Size {
            width: AvailableSpace::MaxContent,
            height: AvailableSpace::MaxContent,
        };
        store.compute_layout(root, room, |_, _, _| {
            let mut out = LayoutOutput::from_outer_size(Size { width: 40.0, height: 20.0 });
            out.baselines = Baselines::from_first(Some(14.5));
            out
        });
        assert_eq!(store.first_baseline(root), Some(14.5));

        store.mark_all_dirty();
        assert_eq!(store.first_baseline(root), None);
    }

    #[test]
    fn mounted_style_rejects_retired_and_compacted_slots() {
        use crate::style::CompactStyle;

        let mut store = LayoutStore::new();
        store.begin_commit();
        let mut stale_slot = None;
        let mark_root = store.begin_children();
        for i in 1..=200u64 {
            let m = store.begin_children();
            let (s, _) = store.sync_node(i + 1, i as u32, CompactStyle::default(), None, false, m, false);
            if i == 200 {
                stale_slot = Some((i + 1, s));
            }
            store.push_child(s);
        }
        let (mut root, _) = store.sync_node(1, 0, CompactStyle::default(), None, false, mark_root, false);
        store.end_commit(&mut root, |_, _| {});
        let (stale_key, stale_id) = stale_slot.unwrap();
        assert!(store.mounted_style(stale_key, stale_id).is_some());

        // Drop all 200 children so compaction shrinks `slots` well below `stale_id`.
        store.begin_commit();
        let mark_root = store.begin_children();
        let (mut root2, _) = store.sync_node(1, 0, CompactStyle::default(), None, false, mark_root, false);
        store.end_commit(&mut root2, |_, _| {});
        assert!(
            (stale_id.0 as usize) >= store.slots.len(),
            "compaction should shrink slots below stale_id ({} >= {})",
            stale_id.0,
            store.slots.len()
        );
        assert!(store.mounted_style(stale_key, stale_id).is_none());
        assert!(store.mounted_style(1, root2).is_some());
    }

    #[test]
    fn total_computed_nodes_accumulates_across_multi_pass_and_subtree_solves() {
        use taffy::geometry::Size;
        use taffy::style::{AvailableSpace, Dimension};
        use taffy::tree::LayoutOutput;
        use crate::style::CompactStyle;

        let mut store = LayoutStore::new();
        store.begin_commit();
        let m_leaf = store.begin_children();
        let (leaf, _) = store.sync_node(3, 2, CompactStyle::default(), Some(1), false, m_leaf, false);
        let m_sub = store.begin_children();
        store.push_child(leaf);
        let mut sub_style = CompactStyle::default();
        sub_style.set_width(Dimension::length(120.0));
        sub_style.set_height(Dimension::length(80.0));
        let (sub, _) = store.sync_node(2, 1, sub_style, None, false, m_sub, true);
        let m_root = store.begin_children();
        store.push_child(sub);
        let (mut root, _) = store.sync_node(1, 0, CompactStyle::default(), None, false, m_root, true);
        store.end_commit(&mut root, |_, _| {});

        store.reset_computed_nodes();
        let room_a = Size {
            width: AvailableSpace::Definite(300.0),
            height: AvailableSpace::Definite(200.0),
        };
        store.compute_layout(root, room_a, |_, _, _| {
            LayoutOutput::from_outer_size(Size { width: 40.0, height: 20.0 })
        });
        let pass1 = store.last_computed_nodes();
        assert!(pass1 >= 3);
        assert_eq!(store.total_computed_nodes(), pass1);

        // Second pass inside the same commit (e.g. subtree refit) adds onto total_computed_nodes
        // while last_computed_nodes reflects only the most recent pass.
        store.mark_dirty_and_ancestors(leaf, [sub]);
        let sub_room = Size {
            width: AvailableSpace::Definite(120.0),
            height: AvailableSpace::Definite(80.0),
        };
        store.compute_subtree_layout(sub, sub_room, |_, _, _| {
            LayoutOutput::from_outer_size(Size { width: 48.0, height: 22.0 })
        });
        let pass2 = store.last_computed_nodes();
        assert!(pass2 >= 2);
        assert_eq!(store.total_computed_nodes(), pass1 + pass2);

        store.reset_computed_nodes();
        assert_eq!(store.total_computed_nodes(), 0);
    }
}
