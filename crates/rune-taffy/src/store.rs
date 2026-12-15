//! Retained no-second-tree layout store (`LayoutStore`) driving Taffy 0.15's solver directly.
//!
//! Instead of maintaining a general-purpose `TaffyTree` (`SlotMap`s / `SparseSet`, parent links,
//! per-node child `Vec`s, dual 92-byte `Layout`s, and `Option<NodeContext>`), `LayoutStore` holds:
//! - Dense 144-byte `RetainedSlot`s indexed directly by `SlotId(u32)` (`NodeId`) with inline
//!   leaf `measure_hash`, sparse side tables for rare `grid_infos` and border/percent
//!   `resolved_insets`, a recycled `CacheOverflowPool` slab for multi-measure / cold-final cache
//!   overflows, and reusable `SolverScratch` arenas for zero-allocation Flexbox/Grid solves.
//! - Double-buffered flat `Vec<u32>` child arenas (`prev_children` / `curr_children`) plus a
//!   reusable DFS `child_scratch` stack so `flatten` allocates zero child `Vec`s.
//! - Single-pass post-order dirty propagation during `flatten`, with an `O(1)` warm unmount check
//!   and `O(unmounted)` hash removal via `prev_live_slots`.

#![forbid(unsafe_code)]

mod commit;
mod slot;
mod tables;
mod trim;
mod uniform_grid;

pub(crate) use slot::RetainedSlot;
pub use slot::{BoxLayout, SlotChildIter, SlotId};
pub(crate) use uniform_grid::{
    ChildPlacementStyle, MAX_UNIFORM_GRID_DIRTY, OverflowEdges, UniformDirtyEvent,
    UniformDirtyState, UniformGridCache, UniformGridSig, align_uniform_item_axis_pair,
    compute_uniform_track_offsets, fixed_track_length, inspect_uniform_explicit_axis,
    invalidate_uniform_grid_ancestor, non_neg_length, rect_bits, uniform_track_sum,
    validate_uniform_child,
};

use taffy::DetailedGridInfo;
use taffy::compute::compute_root_layout;
use taffy::geometry::Size;
use taffy::style::{AvailableSpace, Display};
use taffy::tree::{ClearState, DetailedLayoutInfo, Layout, LayoutInput, LayoutOutput};

use crate::cache::{CacheOverflowPool, NO_OVERFLOW};
use crate::scratch::SolverScratch;
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;
use slot::{INSET_INLINE_PAD, INSET_SIDE, INSET_ZERO, MUTATED_BIT, reserve_quarter_octave};
use tables::{KeyMap, PtrSet, preserve_inline_inset};

/// Self-contained detached layout snapshot for one node in a parked subtree (`CompactCache`,
/// optional OOF-free `ParkedColdFinal`, plus resolved unrounded `box_rect` and `inset`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParkedSlotLayout {
    pub cache: crate::cache::CompactCache,
    pub(crate) cold_final: Option<crate::cache::ParkedColdFinal>,
    pub box_rect: [f32; 4],
    pub inset: [f32; 4],
}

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

/// Retained layout store integrated directly with Rune's commit pass.
#[derive(Debug, Clone, Default)]
pub struct LayoutStore {
    pub(crate) slots: Vec<RetainedSlot>,
    pub(crate) node_idx: Vec<u32>,
    /// Dense parallel owner key per slot (`0` when dead/freed or owned by key `0`, disambiguated
    /// by `zero_key_slot`), avoiding `by_key` hash probes on `can_reuse` / `mounted_style`.
    pub(crate) slot_keys: Vec<u64>,
    /// Slot currently owned by key `0`, if any, so key `0` never false-matches a freed slot.
    pub(crate) zero_key_slot: Option<u32>,
    /// Hybrid `key -> slot_id` index: direct `Vec<u32>` (`UNMOUNTED` sentinel) for dense keys
    /// below `dense_key_cap()`, spilling sparse high keys into `sparse_by_key`.
    dense_by_key: Vec<u32>,
    dense_live: usize,
    sparse_by_key: KeyMap<u32>,
    free: Vec<u32>,
    prev_children: Vec<u32>,
    pub(crate) curr_children: Vec<u32>,
    child_scratch: Vec<u32>,
    commit_dirty_slots: Vec<u32>,
    dirty_child_positions: Vec<u32>,
    mutated_slots: Vec<u32>,
    /// Dense lists of mounted slot indices from the current and previous commits so
    /// `finish_flatten` unmounts only slots whose `node_idx[s] == UNMOUNTED`.
    curr_live_slots: Vec<u32>,
    prev_live_slots: Vec<u32>,
    /// Per-`slot_idx` bitset of slots whose layout box or style was written since the last
    /// committed `clear_box_written()`. Survives discarded/retried passes so aborted Taffy
    /// writes are never lost.
    pub(crate) box_written_slots: Vec<u64>,
    /// True only after `clear_box_written()` arms per-slot tracking at a committed `apply`.
    pub(crate) boxes_clean_since_apply: bool,
    pub(crate) cache_overflows: CacheOverflowPool,
    pub(crate) grid_infos: KeyMap<DetailedLayoutInfo>,
    pub(crate) uniform_grids: KeyMap<UniformGridCache>,
    /// Whether to retain `DetailedGridInfo` for grids without out-of-flow children (inspector opt-in).
    pub(crate) retain_grid_info: bool,
    resolved_insets: KeyMap<[f32; 4]>,
    seen_styles_scratch: core::cell::RefCell<PtrSet>,
    pub(crate) scroll_cull_targets: Vec<crate::flex::cull::ScrollCullTarget>,
    pub(crate) scratch: SolverScratch,
    phase: CommitPhase,
    commit_gen: u32,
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
            slot_keys: Vec::with_capacity(capacity),
            zero_key_slot: None,
            dense_by_key: Vec::new(),
            dense_live: 0,
            sparse_by_key: KeyMap::default(),
            free: Vec::new(),
            prev_children: Vec::with_capacity(capacity),
            curr_children: Vec::with_capacity(capacity),
            child_scratch: Vec::with_capacity(if capacity == 0 { 0 } else { 64 }),
            commit_dirty_slots: Vec::new(),
            dirty_child_positions: Vec::new(),
            mutated_slots: Vec::new(),
            curr_live_slots: Vec::with_capacity(capacity),
            prev_live_slots: Vec::with_capacity(capacity),
            box_written_slots: Vec::new(),
            boxes_clean_since_apply: false,
            cache_overflows: CacheOverflowPool::new(),
            grid_infos: KeyMap::default(),
            uniform_grids: KeyMap::default(),
            retain_grid_info: false,
            resolved_insets: KeyMap::default(),
            seen_styles_scratch: core::cell::RefCell::new(PtrSet::default()),
            scroll_cull_targets: Vec::new(),
            scratch: SolverScratch::new(),
            phase: CommitPhase::BetweenCommits,
            commit_gen: 0,
            prev_live: 0,
            visited_existing: 0,
            last_computed: 0,
            total_computed: 0,
        }
    }

    #[inline(always)]
    pub(super) fn dense_key_cap(&self) -> usize {
        self.slots.capacity().saturating_mul(2).max(256)
    }

    #[inline(always)]
    pub(super) fn key_get(&self, key: u64) -> Option<u32> {
        if let Ok(k) = usize::try_from(key)
            && let Some(&s) = self.dense_by_key.get(k)
            && s != UNMOUNTED
        {
            return Some(s);
        }
        if self.sparse_by_key.is_empty() {
            return None;
        }
        self.sparse_by_key.get(&key).copied()
    }

    #[inline]
    pub(super) fn key_insert(&mut self, key: u64, slot: u32) {
        let dense_cap = self.dense_key_cap();
        if let Ok(k) = usize::try_from(key)
            && k < dense_cap
        {
            if !self.sparse_by_key.is_empty() {
                self.sparse_by_key.remove(&key);
            }
            if k >= self.dense_by_key.len() {
                let extra = (k + 1) - self.dense_by_key.len();
                reserve_quarter_octave(&mut self.dense_by_key, extra);
                self.dense_by_key.resize(k + 1, UNMOUNTED);
            }
            let prev = core::mem::replace(&mut self.dense_by_key[k], slot);
            if prev == UNMOUNTED {
                self.dense_live += 1;
            }
        } else {
            if let Ok(k) = usize::try_from(key)
                && let Some(entry) = self.dense_by_key.get_mut(k)
                && *entry != UNMOUNTED
            {
                *entry = UNMOUNTED;
                self.dense_live -= 1;
            }
            self.sparse_by_key.insert(key, slot);
        }
    }

    #[inline]
    pub(super) fn key_remove(&mut self, key: u64) -> Option<u32> {
        if let Ok(k) = usize::try_from(key)
            && let Some(entry) = self.dense_by_key.get_mut(k)
            && *entry != UNMOUNTED
        {
            let prev = core::mem::replace(entry, UNMOUNTED);
            self.dense_live -= 1;
            return Some(prev);
        }
        if self.sparse_by_key.is_empty() {
            return None;
        }
        self.sparse_by_key.remove(&key)
    }

    #[inline]
    pub fn live_count(&self) -> usize {
        self.dense_live + self.sparse_by_key.len()
    }

    #[inline(always)]
    pub fn style(&self, id: SlotId) -> &CompactStyle {
        &self.slots[id.0 as usize].style
    }

    #[inline(always)]
    pub(super) fn slot_owns_key(&self, key: u64, slot: SlotId) -> bool {
        if key != 0 {
            self.slot_keys.get(slot.0 as usize).copied() == Some(key)
        } else {
            self.zero_key_slot == Some(slot.0)
        }
    }

    /// Returns the stored style for `(key, id)` when `id` is still mounted for `key` in the
    /// current commit, or `None` if `id` was retired, recycled, or invalidated by compaction.
    #[inline]
    pub fn mounted_style(&self, key: u64, id: SlotId) -> Option<&CompactStyle> {
        let idx = id.0 as usize;
        if self.slot_owns_key(key, id)
            && self
                .node_idx
                .get(idx)
                .copied()
                .is_some_and(|n| n != UNMOUNTED)
        {
            debug_assert_eq!(self.key_get(key), Some(id.0));
            self.slots.get(idx).map(|s| &s.style)
        } else {
            debug_assert!(
                self.key_get(key) != Some(id.0)
                    || self
                        .node_idx
                        .get(idx)
                        .copied()
                        .is_none_or(|n| n == UNMOUNTED)
            );
            None
        }
    }

    #[inline(always)]
    pub(super) fn mark_box_written(&mut self, idx: usize) {
        if !self.boxes_clean_since_apply {
            return;
        }
        let word = idx >> 6;
        if word >= self.box_written_slots.len() {
            self.box_written_slots.resize(word + 1, 0);
        }
        self.box_written_slots[word] |= 1u64 << (idx & 63);
    }

    /// Marks every currently committed slot's layout box as synchronized with the applied tree.
    /// Called only when a commit lands in `apply`; discarded/retried measure passes keep all
    /// previously marked slot bits intact until the next committed `apply`.
    #[inline]
    pub fn clear_box_written(&mut self) {
        self.box_written_slots.fill(0);
        self.boxes_clean_since_apply = true;
    }

    /// Whether per-slot box-write tracking is currently armed since the last committed `apply`.
    #[inline(always)]
    pub fn boxes_clean_since_apply(&self) -> bool {
        self.boxes_clean_since_apply
    }

    /// Whether `slot`'s layout box or style was written since the last committed
    /// [`Self::clear_box_written`]. Returns `true` when tracking is disarmed (fresh store, after
    /// compaction, or after `idle_rest`).
    #[inline(always)]
    pub fn is_box_written(&self, slot: SlotId) -> bool {
        if !self.boxes_clean_since_apply {
            return true;
        }
        let idx = slot.0 as usize;
        self.box_written_slots
            .get(idx >> 6)
            .is_some_and(|&w| (w & (1u64 << (idx & 63))) != 0)
    }

    #[inline(always)]
    pub(crate) fn clear_box_layout(&mut self, idx: usize) {
        let slot = &mut self.slots[idx];
        slot.box_rect = [0.0; 4];
        if slot.inset_mode() == INSET_SIDE {
            self.resolved_insets.remove(&(idx as u64));
        }
        slot.set_inset_mode(INSET_ZERO);
        self.uniform_grids.clear();
        self.mark_box_written(idx);
    }

    #[inline(always)]
    pub(crate) fn set_box_layout(&mut self, idx: usize, l: &Layout) {
        let slot = &mut self.slots[idx];
        let new_rect = [l.location.x, l.location.y, l.size.width, l.size.height];
        let rect_changed = slot.box_rect.map(f32::to_bits) != new_rect.map(f32::to_bits);
        slot.box_rect = new_rect;
        let inset = [
            l.padding.left + l.border.left,
            l.padding.top + l.border.top,
            l.padding.right + l.border.right,
            l.padding.bottom + l.border.bottom,
        ];
        let inset_bits = inset.map(f32::to_bits);
        let prev_mode = slot.inset_mode();
        let inset_changed = if inset_bits == [0; 4] {
            if prev_mode == INSET_SIDE {
                let prev = self.resolved_insets.remove(&(idx as u64));
                slot.set_inset_mode(INSET_ZERO);
                prev.map(|p| p.map(f32::to_bits)) != Some([0; 4])
            } else if prev_mode == INSET_INLINE_PAD {
                slot.set_inset_mode(INSET_ZERO);
                slot.style
                    .inline_length_padding()
                    .map(|p| p.map(f32::to_bits))
                    != Some([0; 4])
            } else {
                false
            }
        } else if slot
            .style
            .inline_length_padding()
            .is_some_and(|p| p.map(f32::to_bits) == inset_bits)
        {
            if prev_mode == INSET_SIDE {
                let prev = self.resolved_insets.remove(&(idx as u64));
                slot.set_inset_mode(INSET_INLINE_PAD);
                prev.map(|p| p.map(f32::to_bits)) != Some(inset_bits)
            } else if prev_mode == INSET_INLINE_PAD {
                false
            } else {
                slot.set_inset_mode(INSET_INLINE_PAD);
                true
            }
        } else if prev_mode == INSET_SIDE {
            let prev = self.resolved_insets.insert(idx as u64, inset);
            prev.map(|p| p.map(f32::to_bits)) != Some(inset_bits)
        } else {
            slot.set_inset_mode(INSET_SIDE);
            self.resolved_insets.insert(idx as u64, inset);
            true
        };
        if rect_changed || inset_changed {
            self.mark_box_written(idx);
        }
    }

    /// Captures a self-contained [`ParkedSlotLayout`] (`CompactCache` with overflow measures
    /// stripped, optional OOF-free `ParkedColdFinal`, `box_rect`, and `inset`) before recycling.
    /// Clears the snapshotted cache only when `DetailedGridInfo` or `OofCandidates` are present.
    #[inline]
    pub fn snapshot_parked_slot(&mut self, id: SlotId) -> ParkedSlotLayout {
        let idx = id.0 as usize;
        let (box_rect, inset) = (self.slots[idx].box_rect, self.box_layout(id).inset);
        let has_grid_info =
            !self.grid_infos.is_empty() && self.grid_infos.contains_key(&(id.0 as u64));
        let slot = &mut self.slots[idx];
        slot.cache
            .strip_overflow_measures(&mut slot.cache_overflow, &mut self.cache_overflows);
        let (cache, cold_final) = if has_grid_info {
            (crate::cache::CompactCache::new(), None)
        } else if slot.cache_overflow == NO_OVERFLOW {
            (slot.cache, None)
        } else if let Some(cf) = self.cache_overflows.parked_cold_final(slot.cache_overflow) {
            (slot.cache, Some(cf))
        } else {
            (crate::cache::CompactCache::new(), None)
        };
        ParkedSlotLayout { cache, cold_final, box_rect, inset }
    }

    #[inline(always)]
    pub fn box_layout(&self, id: SlotId) -> BoxLayout {
        let slot = &self.slots[id.0 as usize];
        let [x, y, w, h] = slot.box_rect;
        let inset = match slot.inset_mode() {
            INSET_ZERO => [0.0; 4],
            INSET_INLINE_PAD => slot.style.inline_length_padding().unwrap_or([0.0; 4]),
            _ => self
                .resolved_insets
                .get(&(id.0 as u64))
                .copied()
                .unwrap_or([0.0; 4]),
        };
        BoxLayout { x, y, w, h, inset }
    }

    /// Enables or disables retaining `DetailedGridInfo` on `Display::Grid` containers that have
    /// no out-of-flow children (disabled by default to avoid per-grid heap allocations).
    #[inline]
    pub fn set_retain_grid_info(&mut self, retain: bool) {
        if retain && !self.retain_grid_info {
            self.mark_all_dirty();
        }
        self.retain_grid_info = retain;
    }

    /// Whether `DetailedGridInfo` is retained for grids without out-of-flow children.
    #[inline]
    pub fn retain_grid_info(&self) -> bool {
        self.retain_grid_info
    }

    /// Resolved grid track positions, counts, line names, and item placements from the most
    /// recent `PerformLayout` of a `Display::Grid` container with out-of-flow children (or when
    /// [`Self::set_retain_grid_info`] is enabled), or `None` otherwise.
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

    /// Updates the cached `first_baseline` on a warm `PerformLayout` slot without invalidating its
    /// layout cache key or size, used after a bounded subtree solve when a first-in-flow child's
    /// baseline propagates up a baseline-inactive flex spine.
    #[inline(always)]
    pub fn set_first_baseline(&mut self, id: SlotId, baseline: Option<f32>) {
        self.slots[id.0 as usize]
            .cache
            .set_final_first_baseline(baseline);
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
        let s = self.key_get(key)?;
        let idx = *self.node_idx.get(s as usize)?;
        (idx != UNMOUNTED).then_some(idx as usize)
    }

    pub fn measure_hash(&self, key: u64) -> Option<Option<u64>> {
        let s = self.key_get(key)?;
        let slot = &self.slots[s as usize];
        Some(slot.has_context().then_some(slot.measure_hash))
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
            uniform_grids,
            resolved_insets,
            ..
        } = self;
        let slot = &mut slots[id.0 as usize];
        if !slot.has_mutated() {
            slot.child_len_and_flags |= MUTATED_BIT;
            mutated_slots.push(id.0);
        }
        preserve_inline_inset(slot, id.0, &style, resolved_insets);
        let is_oof = style.position().is_out_of_flow();
        slot.style = style;
        if !grid_infos.is_empty() && slot.style.display() != Display::Grid {
            grid_infos.remove(&(id.0 as u64));
        }
        if !uniform_grids.is_empty() {
            uniform_grids.remove(&(id.0 as u64));
        }
        slot.cache.clear(&mut slot.cache_overflow, cache_overflows);
        for anc in ancestors {
            let anc_slot = &mut slots[anc.0 as usize];
            let was_empty = matches!(
                anc_slot
                    .cache
                    .clear(&mut anc_slot.cache_overflow, cache_overflows),
                ClearState::AlreadyEmpty
            );
            if !uniform_grids.is_empty() {
                invalidate_uniform_grid_ancestor(uniform_grids, anc.0, is_oof);
            } else if was_empty {
                break;
            }
        }
        self.mark_box_written(id.0 as usize);
    }

    /// Restores `id`'s authored style immediately after a temporarily pinned
    /// [`Self::compute_subtree_layout`] pass: preserves resolved `box_rect`, `inset`, and
    /// `first_baseline`, keeps `FINAL_VALID_BIT` set so ancestor dirty propagation cannot
    /// early-stop, and invalidates all cached `LayoutInput` keys so future solves cannot hit on
    /// the temporary pinned style.
    #[inline]
    pub fn restore_style_after_subtree(&mut self, id: SlotId, style: CompactStyle) {
        let slot = &mut self.slots[id.0 as usize];
        preserve_inline_inset(slot, id.0, &style, &mut self.resolved_insets);
        slot.style = style;
        if !self.grid_infos.is_empty() && slot.style.display() != Display::Grid {
            self.grid_infos.remove(&(id.0 as u64));
        }
        self.uniform_grids.clear();
        slot.cache
            .invalidate_for_style_restore(&mut slot.cache_overflow, &mut self.cache_overflows);
        self.mark_box_written(id.0 as usize);
    }

    /// Clears `id`'s and its ancestors' layout caches without modifying style.
    #[inline]
    pub fn mark_dirty_and_ancestors(
        &mut self,
        id: SlotId,
        ancestors: impl IntoIterator<Item = SlotId>,
    ) {
        let Self {
            slots,
            cache_overflows,
            uniform_grids,
            ..
        } = self;
        let slot = &mut slots[id.0 as usize];
        slot.cache.clear(&mut slot.cache_overflow, cache_overflows);
        if !uniform_grids.is_empty() {
            invalidate_uniform_grid_ancestor(uniform_grids, id.0, false);
        }
        for anc in ancestors {
            let anc_slot = &mut slots[anc.0 as usize];
            let was_empty = matches!(
                anc_slot
                    .cache
                    .clear(&mut anc_slot.cache_overflow, cache_overflows),
                ClearState::AlreadyEmpty
            );
            if !uniform_grids.is_empty() {
                invalidate_uniform_grid_ancestor(uniform_grids, anc.0, false);
            } else if was_empty {
                break;
            }
        }
    }

    /// Clears `id`'s own layout cache without dirtying ancestors, used when deferring an
    /// offscreen definite-height row so its next entry into the active window solves cleanly.
    #[inline]
    pub fn clear_slot_cache(&mut self, id: SlotId) {
        if let Some(slot) = self.slots.get_mut(id.0 as usize) {
            slot.cache
                .clear(&mut slot.cache_overflow, &mut self.cache_overflows);
        }
        self.overflow_uniform_grids(None);
    }

    /// Installs active offscreen scroll-cull targets for the upcoming layout solve.
    #[inline]
    pub fn set_scroll_cull_targets(&mut self, targets: Vec<crate::flex::cull::ScrollCullTarget>) {
        self.scroll_cull_targets = targets;
    }

    /// Reads the currently armed scroll-cull targets and their solve outcomes.
    #[inline]
    pub fn scroll_cull_targets(&self) -> &[crate::flex::cull::ScrollCullTarget] {
        &self.scroll_cull_targets
    }

    /// Takes and clears the armed scroll-cull targets after layout completes.
    #[inline]
    pub fn take_scroll_cull_targets(&mut self) -> Vec<crate::flex::cull::ScrollCullTarget> {
        core::mem::take(&mut self.scroll_cull_targets)
    }

    /// Clears all armed scroll-cull targets.
    #[inline]
    pub fn clear_scroll_cull_targets(&mut self) {
        self.scroll_cull_targets.clear();
    }

    /// Clears every live slot's layout cache (e.g. when switching font families).
    pub fn mark_all_dirty(&mut self) {
        let Self {
            slots,
            dense_by_key,
            sparse_by_key,
            cache_overflows,
            ..
        } = self;
        for &s in dense_by_key.iter() {
            if s != UNMOUNTED {
                let slot = &mut slots[s as usize];
                slot.cache.clear(&mut slot.cache_overflow, cache_overflows);
            }
        }
        for &s in sparse_by_key.values() {
            let slot = &mut slots[s as usize];
            slot.cache.clear(&mut slot.cache_overflow, cache_overflows);
        }
        self.uniform_grids.clear();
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

    fn compute_layout_inner<F>(
        &mut self,
        root: SlotId,
        available_space: Size<AvailableSpace>,
        measure_leaf: F,
        leaf_parent_independent: bool,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
    {
        let mut view = LayoutStoreView {
            store: self,
            measure_leaf,
            leaf_parent_independent,
            in_whole_rows_col: false,
            keep_grid_info: false,
            container_ctx: None,
            computed_nodes: 0,
        };
        compute_root_layout(&mut view, root.to_taffy(), available_space);
        let computed = view.computed_nodes;
        self.scratch.sync_gauge();
        self.last_computed = computed;
        self.total_computed = self.total_computed.saturating_add(computed);
    }

    fn compute_subtree_layout_inner<F>(
        &mut self,
        subroot: SlotId,
        available_space: Size<AvailableSpace>,
        measure_leaf: F,
        leaf_parent_independent: bool,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
    {
        self.overflow_uniform_grids(Some(subroot.0 as u64));
        let (orig_x, orig_y) = {
            let r = self.slots[subroot.0 as usize].box_rect;
            (r[0], r[1])
        };
        let mut view = LayoutStoreView {
            store: self,
            measure_leaf,
            leaf_parent_independent,
            in_whole_rows_col: false,
            keep_grid_info: false,
            container_ctx: None,
            computed_nodes: 0,
        };
        compute_root_layout(&mut view, subroot.to_taffy(), available_space);
        let computed = view.computed_nodes;
        self.scratch.sync_gauge();
        let slot = &mut self.slots[subroot.0 as usize];
        slot.box_rect[0] = orig_x;
        slot.box_rect[1] = orig_y;
        self.last_computed = computed;
        self.total_computed = self.total_computed.saturating_add(computed);
    }

    pub fn compute_layout<F>(
        &mut self,
        root: SlotId,
        available_space: Size<AvailableSpace>,
        measure_leaf: F,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
    {
        self.compute_layout_inner(root, available_space, measure_leaf, false);
    }

    /// Like [`Self::compute_layout`], when the caller guarantees `measure_leaf` only depends on
    /// `inputs.parent_size` through CSS style properties (`compute_leaf_layout` and percentage
    /// padding/border insets), allowing parent-invariant leaves to hit `CompactCache` across
    /// parent-axis resizes.
    pub fn compute_layout_with_parent_independent_measure<F>(
        &mut self,
        root: SlotId,
        available_space: Size<AvailableSpace>,
        measure_leaf: F,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
    {
        self.compute_layout_inner(root, available_space, measure_leaf, true);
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
        self.compute_subtree_layout_inner(subroot, available_space, measure_leaf, false);
    }

    /// Like [`Self::compute_subtree_layout`], with the same parent-independence contract on
    /// `measure_leaf` as [`Self::compute_layout_with_parent_independent_measure`].
    pub fn compute_subtree_layout_with_parent_independent_measure<F>(
        &mut self,
        subroot: SlotId,
        available_space: Size<AvailableSpace>,
        measure_leaf: F,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
    {
        self.compute_subtree_layout_inner(subroot, available_space, measure_leaf, true);
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod dense_index_tests;
