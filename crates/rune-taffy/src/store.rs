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
    UniformDirtyState, UniformGridCache, UniformGridSig, align_uniform_item_axis,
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
use tables::{KeyMap, preserve_inline_inset};

/// Self-contained detached layout snapshot for one node in a parked subtree (`CompactCache`
/// without overflow slab handles, plus resolved unrounded `box_rect` and `inset`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParkedSlotLayout {
    pub cache: crate::cache::CompactCache,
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
    /// stripped + `box_rect` + `inset`) for an outgoing slot before `finish_flatten` recycles it.
    /// Clears the snapshotted cache when `cold_final` or `DetailedGridInfo` would be required.
    #[inline]
    pub fn snapshot_parked_slot(&mut self, id: SlotId) -> ParkedSlotLayout {
        let idx = id.0 as usize;
        let box_rect = self.slots[idx].box_rect;
        let inset = self.box_layout(id).inset;
        let has_grid_info =
            !self.grid_infos.is_empty() && self.grid_infos.contains_key(&(id.0 as u64));
        let slot = &mut self.slots[idx];
        slot.cache
            .strip_overflow_measures(&mut slot.cache_overflow, &mut self.cache_overflows);
        let cache = if slot.cache_overflow == NO_OVERFLOW && !has_grid_info {
            slot.cache
        } else {
            crate::cache::CompactCache::new()
        };
        ParkedSlotLayout {
            cache,
            box_rect,
            inset,
        }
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
mod store_tests {
    use super::LayoutStore;

    #[test]
    fn with_capacity_zero_allocates_no_child_scratch() {
        let zero = LayoutStore::with_capacity(0);
        assert_eq!(zero.slots.capacity(), 0);
        assert_eq!(zero.node_idx.capacity(), 0);
        assert_eq!(zero.slot_keys.capacity(), 0);
        assert_eq!(zero.box_written_slots.capacity(), 0);
        assert!(!zero.boxes_clean_since_apply());
        assert_eq!(zero.dense_by_key.capacity(), 0);
        assert_eq!(zero.sparse_by_key.capacity(), 0);
        assert_eq!(zero.prev_children.capacity(), 0);
        assert_eq!(zero.curr_children.capacity(), 0);
        assert_eq!(zero.child_scratch.capacity(), 0);
        assert_eq!(zero.curr_live_slots.capacity(), 0);
        assert_eq!(zero.prev_live_slots.capacity(), 0);
        assert_eq!(zero.grid_infos.capacity(), 0);
        assert_eq!(zero.resolved_insets.capacity(), 0);
        assert_eq!(zero.cache_overflows.capacity(), 0);
        assert_eq!(zero.scratch.heap_bytes(), 0);

        let nonzero = LayoutStore::with_capacity(8);
        assert!(nonzero.child_scratch.capacity() >= 64);
    }

    #[test]
    fn first_baseline_reads_cached_perform_layout_entry() {
        use crate::style::CompactStyle;
        use taffy::geometry::Size;
        use taffy::style::AvailableSpace;
        use taffy::tree::{Baselines, LayoutOutput};

        let mut store = LayoutStore::new();
        store.begin_commit();
        let mark = store.begin_children();
        let (mut root, _) =
            store.sync_node(1, 0, CompactStyle::default(), Some(7), false, mark, false);
        store.end_commit(&mut root, |_, _| {});
        assert_eq!(store.first_baseline(root), None);

        let room = Size {
            width: AvailableSpace::MaxContent,
            height: AvailableSpace::MaxContent,
        };
        store.compute_layout(root, room, |_, _, _| {
            let mut out = LayoutOutput::from_outer_size(Size {
                width: 40.0,
                height: 20.0,
            });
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
            let (s, _) = store.sync_node(
                i + 1,
                i as u32,
                CompactStyle::default(),
                None,
                false,
                m,
                false,
            );
            if i == 200 {
                stale_slot = Some((i + 1, s));
            }
            store.push_child(s);
        }
        let (mut root, _) =
            store.sync_node(1, 0, CompactStyle::default(), None, false, mark_root, false);
        store.end_commit(&mut root, |_, _| {});
        let (stale_key, stale_id) = stale_slot.unwrap();
        assert!(store.mounted_style(stale_key, stale_id).is_some());

        // Drop all 200 children so compaction shrinks `slots` well below `stale_id`.
        store.begin_commit();
        let mark_root = store.begin_children();
        let (mut root2, _) =
            store.sync_node(1, 0, CompactStyle::default(), None, false, mark_root, false);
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
        use crate::style::CompactStyle;
        use taffy::geometry::Size;
        use taffy::style::{AvailableSpace, Dimension};
        use taffy::tree::LayoutOutput;

        let mut store = LayoutStore::new();
        store.begin_commit();
        let m_leaf = store.begin_children();
        let (leaf, _) =
            store.sync_node(3, 2, CompactStyle::default(), Some(1), false, m_leaf, false);
        let m_sub = store.begin_children();
        store.push_child(leaf);
        let mut sub_style = CompactStyle::default();
        sub_style.set_width(Dimension::length(120.0));
        sub_style.set_height(Dimension::length(80.0));
        let (sub, _) = store.sync_node(2, 1, sub_style, None, false, m_sub, true);
        let m_root = store.begin_children();
        store.push_child(sub);
        let (mut root, _) =
            store.sync_node(1, 0, CompactStyle::default(), None, false, m_root, true);
        store.end_commit(&mut root, |_, _| {});

        store.reset_computed_nodes();
        let room_a = Size {
            width: AvailableSpace::Definite(300.0),
            height: AvailableSpace::Definite(200.0),
        };
        store.compute_layout(root, room_a, |_, _, _| {
            LayoutOutput::from_outer_size(Size {
                width: 40.0,
                height: 20.0,
            })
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
            LayoutOutput::from_outer_size(Size {
                width: 48.0,
                height: 22.0,
            })
        });
        let pass2 = store.last_computed_nodes();
        assert!(pass2 >= 2);
        assert_eq!(store.total_computed_nodes(), pass1 + pass2);

        store.reset_computed_nodes();
        assert_eq!(store.total_computed_nodes(), 0);
    }

    #[test]
    fn slot_keys_sync_across_insert_reuse_remove_key_zero_rekey_and_clear() {
        use crate::style::CompactStyle;

        let mut store = LayoutStore::new();
        // Commit 1: mount keys 0, 1, 2, and u64::MAX under root key 10.
        store.begin_commit();
        let m0 = store.begin_children();
        let (s0, _) = store.sync_node(0, 1, CompactStyle::default(), None, false, m0, false);
        let m1 = store.begin_children();
        let (s1, _) = store.sync_node(1, 2, CompactStyle::default(), None, false, m1, false);
        let m2 = store.begin_children();
        let (s2, _) = store.sync_node(2, 3, CompactStyle::default(), None, false, m2, false);
        let mmax = store.begin_children();
        let (smax, _) = store.sync_node(
            u64::MAX,
            4,
            CompactStyle::default(),
            None,
            false,
            mmax,
            false,
        );
        let mroot = store.begin_children();
        store.push_child(s0);
        store.push_child(s1);
        store.push_child(s2);
        store.push_child(smax);
        let (mut root, _) =
            store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
        store.end_commit(&mut root, |_, _| {});

        assert!(store.mounted_style(0, s0).is_some());
        assert!(store.mounted_style(0, s1).is_none());
        assert!(store.mounted_style(1, s1).is_some());
        assert!(store.mounted_style(u64::MAX, smax).is_some());

        // Commit 2: drop key 0 and key 2; verify neither false-matches after retirement.
        store.begin_commit();
        assert!(store.can_reuse(0, s0));
        assert!(store.can_reuse(1, s1));
        assert!(store.can_reuse(u64::MAX, smax));
        assert!(!store.can_reuse(0, s2));
        store.reuse_slot(s1, 1);
        store.reuse_slot(smax, 2);
        let mroot = store.begin_children();
        store.push_child(s1);
        store.push_child(smax);
        let (mut root, _) =
            store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
        store.end_commit(&mut root, |_, _| {});

        assert!(store.mounted_style(0, s0).is_none());
        assert!(store.mounted_style(0, s2).is_none());
        assert!(store.mounted_style(2, s2).is_none());
        assert!(store.mounted_style(1, s1).is_some());
        assert!(store.mounted_style(u64::MAX, smax).is_some());

        // Commit 3: freed slots (with slot_keys[idx] == 0) must NEVER false-match key 0 in can_reuse.
        store.begin_commit();
        assert!(!store.can_reuse(0, s0));
        assert!(!store.can_reuse(0, s2));
        assert!(!store.can_reuse(2, s2));
        // Rekey s1 (key 1 -> key 0) and smax (u64::MAX -> key 77), and recycle a freed slot for key 99.
        let rekeys = [(1u64, 0u64, s1, 1u32), (u64::MAX, 77u64, smax, 2u32)];
        store.rekey_and_reuse_batch(rekeys.into_iter());
        let m99 = store.begin_children();
        let (s99, _) = store.sync_node(99, 3, CompactStyle::default(), None, false, m99, false);
        let mroot = store.begin_children();
        store.push_child(s1);
        store.push_child(smax);
        store.push_child(s99);
        let (mut root, _) =
            store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
        store.end_commit(&mut root, |_, _| {});

        assert!(store.mounted_style(0, s1).is_some());
        assert!(store.mounted_style(0, s0).is_none());
        assert!(store.mounted_style(1, s1).is_none());
        assert!(store.mounted_style(77, smax).is_some());
        assert!(store.mounted_style(u64::MAX, smax).is_none());
        assert!(store.mounted_style(99, s99).is_some());

        // Grow past the 64-slot compaction threshold, drop the fillers without compacting, then
        // compact via `trim` so `compact_slots_inner` remaps key `0` alongside non-zero keys.
        store.begin_commit();
        store.reuse_slot(s1, 1);
        store.reuse_slot(smax, 2);
        store.reuse_slot(s99, 3);
        let mut fillers = Vec::new();
        for f in 0..80u32 {
            let mf = store.begin_children();
            let (sf, _) = store.sync_node(
                1000 + f as u64,
                4 + f,
                CompactStyle::default(),
                None,
                false,
                mf,
                false,
            );
            fillers.push(sf);
        }
        let mroot = store.begin_children();
        store.push_child(s1);
        store.push_child(smax);
        store.push_child(s99);
        for sf in fillers {
            store.push_child(sf);
        }
        let _ = store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
        store.finish_flatten();

        store.begin_commit();
        store.reuse_slot(s1, 1);
        store.reuse_slot(smax, 2);
        store.reuse_slot(s99, 3);
        let mroot = store.begin_children();
        store.push_child(s1);
        store.push_child(smax);
        store.push_child(s99);
        let (mut root_slot, _) =
            store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
        store.finish_flatten();
        assert!(store.needs_compact());

        let mut remapped = [root_slot, s1, smax, s99];
        store.trim(false, Some(&mut root_slot), |me, s| {
            remapped[me as usize] = s
        });
        assert_eq!(remapped[0], root_slot);
        assert!(store.mounted_style(10, remapped[0]).is_some());
        assert!(store.mounted_style(0, remapped[1]).is_some());
        assert!(store.mounted_style(77, remapped[2]).is_some());
        assert!(store.mounted_style(99, remapped[3]).is_some());

        // Clear all nodes (live == 0) and trim both active and idle_rest.
        store.begin_commit();
        store.finish_flatten();
        store.trim(false, None, |_, _| {});
        assert!(store.mounted_style(0, remapped[1]).is_none());
        assert!(store.zero_key_slot.is_none());
        store.trim(true, None, |_, _| {});
        assert_eq!(store.slot_keys.capacity(), 0);
        assert!(store.zero_key_slot.is_none());
    }

    #[test]
    fn box_written_slots_persist_across_discarded_passes_until_clear_box_written() {
        use crate::style::CompactStyle;
        use taffy::geometry::Size;
        use taffy::style::{AvailableSpace, Dimension};
        use taffy::tree::LayoutOutput;

        let mut store = LayoutStore::new();
        store.begin_commit();
        let mut kids = Vec::new();
        for i in 1..=70u32 {
            let m = store.begin_children();
            let mut st = CompactStyle::default();
            st.set_width(Dimension::length(10.0));
            st.set_height(Dimension::length(10.0));
            let (s, _) = store.sync_node(i as u64 + 1, i, st, None, false, m, false);
            kids.push(s);
        }
        let mroot = store.begin_children();
        for &k in &kids {
            store.push_child(k);
        }
        let (mut root, _) =
            store.sync_node(1, 0, CompactStyle::default(), None, false, mroot, true);
        store.end_commit(&mut root, |_, _| {});

        // Fresh store reports written until the first committed `clear_box_written()`.
        assert!(!store.boxes_clean_since_apply());
        assert!(store.is_box_written(root));
        assert!(store.is_box_written(kids[69]));

        store.clear_box_written();
        assert!(store.boxes_clean_since_apply());
        assert!(!store.is_box_written(root));
        assert!(!store.is_box_written(kids[63]));
        assert!(!store.is_box_written(kids[64]));

        let room = Size {
            width: AvailableSpace::Definite(200.0),
            height: AvailableSpace::Definite(200.0),
        };
        store.compute_layout(root, room, |_, _, _| {
            LayoutOutput::from_outer_size(Size {
                width: 10.0,
                height: 10.0,
            })
        });
        assert!(store.is_box_written(root));
        assert!(store.is_box_written(kids[62]));
        assert!(store.is_box_written(kids[63]));
        assert!(store.is_box_written(kids[69]));

        // Simulating a discarded pass (`reset_computed_nodes` + `begin_commit` without
        // `clear_box_written`) MUST retain every written slot bit.
        store.reset_computed_nodes();
        store.begin_commit();
        assert!(store.is_box_written(root));
        assert!(store.is_box_written(kids[63]));
        assert!(store.is_box_written(kids[69]));

        // Landing `apply` clears the bitset cleanly.
        store.clear_box_written();
        assert!(!store.is_box_written(root));
        assert!(!store.is_box_written(kids[63]));
        assert!(!store.is_box_written(kids[69]));
    }

    #[test]
    fn splice_parked_subtree_hits_compact_cache_at_same_width_and_reflows_on_resize() {
        use super::SlotId;
        use crate::style::CompactStyle;
        use taffy::geometry::Size;
        use taffy::style::{AvailableSpace, Dimension, FlexDirection};
        use taffy::tree::LayoutOutput;

        let make_styles = || {
            let mut root_st = CompactStyle::default();
            root_st.set_flex_direction(FlexDirection::Column);
            root_st.set_width(Dimension::percent(1.0));
            root_st.set_height(Dimension::percent(1.0));

            let mut panel_st = CompactStyle::default();
            panel_st.set_flex_direction(FlexDirection::Column);
            panel_st.set_width(Dimension::percent(1.0));
            panel_st.set_padding_all(8.0);
            panel_st.set_border([1.0, 1.0, 1.0, 1.0]);

            let mut leaf_st = CompactStyle::default();
            leaf_st.set_width(Dimension::percent(1.0));
            (root_st, panel_st, leaf_st)
        };
        let (root_st, panel_st, leaf_st) = make_styles();

        // Wrapping leaf measure: height grows when available width shrinks.
        let measure_fn =
            |input: taffy::tree::LayoutInput, _ctx: Option<usize>, _: &CompactStyle| {
                let w = input
                    .known_dimensions
                    .width
                    .or(match input.available_space.width {
                        AvailableSpace::Definite(w) => Some(w),
                        _ => None,
                    })
                    .unwrap_or(200.0);
                let h = if w >= 220.0 { 24.0 } else { 48.0 };
                LayoutOutput::from_outer_size(Size {
                    width: w,
                    height: h,
                })
            };

        // Commit 1: mount outer root(1) -> panel(10) -> [leaf(11), leaf(12)].
        let mut store = LayoutStore::new();
        store.begin_commit();
        let m11 = store.begin_children();
        let (s11, _) = store.sync_node(11, 2, leaf_st.clone(), Some(101), false, m11, false);
        let m12 = store.begin_children();
        let (s12, _) = store.sync_node(12, 3, leaf_st.clone(), Some(102), false, m12, false);
        let m10 = store.begin_children();
        store.push_child(s11);
        store.push_child(s12);
        let (s10, _) = store.sync_node(10, 1, panel_st.clone(), None, false, m10, true);
        let m1 = store.begin_children();
        store.push_child(s10);
        let (mut root, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
        store.end_commit(&mut root, |_, _| {});

        let room_wide = Size {
            width: AvailableSpace::Definite(300.0),
            height: AvailableSpace::Definite(200.0),
        };
        store.compute_layout(root, room_wide, measure_fn);
        let orig_panel = store.box_layout(s10);
        let orig_l11 = store.box_layout(s11);
        let orig_l12 = store.box_layout(s12);

        // Commit 2: unmount panel(10) -> snapshot warm slots before finish_flatten recycles them.
        store.begin_commit();
        let m1 = store.begin_children();
        let (root2, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
        let snap = [
            store.snapshot_parked_slot(s10),
            store.snapshot_parked_slot(s11),
            store.snapshot_parked_slot(s12),
        ];
        store.finish_flatten();
        assert_eq!(
            store.live_count(),
            1,
            "only outer root remains live while parked"
        );
        assert!(
            !snap[0].cache.is_empty(),
            "panel snapshot keeps warm CompactCache"
        );
        assert!(
            !snap[1].cache.is_empty(),
            "leaf snapshot keeps warm CompactCache"
        );

        // Commit 3: warm-splice panel(10) back under root(1) at identical width (300x200).
        store.begin_commit();
        let mut parked_nodes = [(10u64, SlotId(0)), (11u64, SlotId(0)), (12u64, SlotId(0))];
        let styles = [panel_st.clone(), leaf_st.clone(), leaf_st.clone()];
        let measures = [(1u32, 101u64), (2u32, 102u64)];
        let child_ends = [2u32, 2u32, 2u32];
        let children = [1u32, 2u32];
        let (sp_root, sp_dirty) = store.splice_parked_subtree(
            &mut parked_nodes,
            1,
            &styles,
            &measures,
            &child_ends,
            &children,
            Some(&snap),
            |n| n.0,
            |n| n.1,
            |n, s| n.1 = s,
        );
        assert!(!sp_dirty, "interior parked slots stay clean on warm splice");
        let m1 = store.begin_children();
        store.push_child(sp_root);
        let (root3, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
        store.finish_flatten();
        assert_eq!(root3, root2);

        let mut leaf_calls = 0usize;
        store.compute_layout(root3, room_wide, |inp, ctx, st| {
            leaf_calls += 1;
            measure_fn(inp, ctx, st)
        });
        assert_eq!(
            leaf_calls, 0,
            "warm parked splice must incur 0 interior leaf_measure calls at same width"
        );
        assert_eq!(
            store.last_computed_nodes(),
            1,
            "only outer root computes; parked root hits CompactCache"
        );
        assert_eq!(store.box_layout(parked_nodes[0].1), orig_panel);
        assert_eq!(store.box_layout(parked_nodes[1].1), orig_l11);
        assert_eq!(store.box_layout(parked_nodes[2].1), orig_l12);

        // Resize viewport to narrow width (180x200): CacheKey must miss and reflow identically to cold build.
        let room_narrow = Size {
            width: AvailableSpace::Definite(180.0),
            height: AvailableSpace::Definite(200.0),
        };
        store.compute_layout(root3, room_narrow, |inp, ctx, st| {
            leaf_calls += 1;
            measure_fn(inp, ctx, st)
        });
        assert!(
            leaf_calls >= 2,
            "viewport width change must miss CompactCache and re-measure leaves"
        );

        let mut cold = LayoutStore::new();
        cold.begin_commit();
        let m11 = cold.begin_children();
        let (c11, _) = cold.sync_node(11, 2, leaf_st.clone(), Some(101), false, m11, false);
        let m12 = cold.begin_children();
        let (c12, _) = cold.sync_node(12, 3, leaf_st.clone(), Some(102), false, m12, false);
        let m10 = cold.begin_children();
        cold.push_child(c11);
        cold.push_child(c12);
        let (c10, _) = cold.sync_node(10, 1, panel_st, None, false, m10, true);
        let m1 = cold.begin_children();
        cold.push_child(c10);
        let (mut croot, _) = cold.sync_node(1, 0, root_st, None, false, m1, true);
        cold.end_commit(&mut croot, |_, _| {});
        cold.compute_layout(croot, room_narrow, measure_fn);

        assert_eq!(store.box_layout(parked_nodes[0].1), cold.box_layout(c10));
        assert_eq!(store.box_layout(parked_nodes[1].1), cold.box_layout(c11));
        assert_eq!(store.box_layout(parked_nodes[2].1), cold.box_layout(c12));
    }

    #[test]
    fn splice_parked_subtree_overwrites_intervening_view_geometry_on_existing_slots() {
        use super::SlotId;
        use crate::style::CompactStyle;
        use taffy::geometry::Size;
        use taffy::style::{AvailableSpace, Dimension, FlexDirection};
        use taffy::tree::LayoutOutput;

        let mut root_st = CompactStyle::default();
        root_st.set_flex_direction(FlexDirection::Column);
        root_st.set_width(Dimension::percent(1.0));
        root_st.set_height(Dimension::percent(1.0));

        let mut panel_a = CompactStyle::default();
        panel_a.set_flex_direction(FlexDirection::Column);
        panel_a.set_width(Dimension::percent(1.0));
        panel_a.set_padding_all(8.0);

        let mut panel_b = CompactStyle::default();
        panel_b.set_flex_direction(FlexDirection::Column);
        panel_b.set_width(Dimension::percent(1.0));
        panel_b.set_padding_all(24.0);

        let mut leaf_st = CompactStyle::default();
        leaf_st.set_width(Dimension::percent(1.0));

        let measure_fn = |input: taffy::tree::LayoutInput, _: Option<usize>, _: &CompactStyle| {
            let w = input
                .known_dimensions
                .width
                .or(match input.available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    _ => None,
                })
                .unwrap_or(200.0);
            LayoutOutput::from_outer_size(Size {
                width: w,
                height: 24.0,
            })
        };
        let room = Size {
            width: AvailableSpace::Definite(300.0),
            height: AvailableSpace::Definite(200.0),
        };

        // Commit 1: panel_a (padding 8) -> [leaf 11, leaf 12].
        let mut store = LayoutStore::new();
        store.begin_commit();
        let m11 = store.begin_children();
        let (s11, _) = store.sync_node(11, 2, leaf_st.clone(), Some(101), false, m11, false);
        let m12 = store.begin_children();
        let (s12, _) = store.sync_node(12, 3, leaf_st.clone(), Some(102), false, m12, false);
        let m10 = store.begin_children();
        store.push_child(s11);
        store.push_child(s12);
        let (s10, _) = store.sync_node(10, 1, panel_a.clone(), None, false, m10, true);
        let m1 = store.begin_children();
        store.push_child(s10);
        let (mut root, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
        store.end_commit(&mut root, |_, _| {});
        store.compute_layout(root, room, measure_fn);
        let orig_l11 = store.box_layout(s11);
        let orig_l12 = store.box_layout(s12);
        assert_eq!(orig_l11.x, 8.0);
        assert_eq!(orig_l11.w, 284.0);

        // Snapshot panel_a + [11, 12] right before Commit 2 mounts panel_b (padding 24) reusing
        // the exact same child keys 11 and 12.
        let snap = [
            store.snapshot_parked_slot(s10),
            store.snapshot_parked_slot(s11),
            store.snapshot_parked_slot(s12),
        ];

        store.begin_commit();
        let m11 = store.begin_children();
        let (b11, d11) = store.sync_node(11, 2, leaf_st.clone(), Some(101), false, m11, false);
        let m12 = store.begin_children();
        let (b12, d12) = store.sync_node(12, 3, leaf_st.clone(), Some(102), false, m12, false);
        let m20 = store.begin_children();
        store.push_child(b11);
        store.push_child(b12);
        let (s20, _) = store.sync_node(20, 1, panel_b, None, false, m20, d11 || d12);
        let m1 = store.begin_children();
        store.push_child(s20);
        let (mut root2, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
        store.end_commit(&mut root2, |_, _| {});
        store.compute_layout(root2, room, measure_fn);
        assert_eq!(store.box_layout(b11).x, 24.0);
        assert_eq!(store.box_layout(b11).w, 252.0);

        // Commit 3: splice parked panel_a -> [11, 12] back while keys 11 and 12 still exist live
        // in `by_key` from panel_b at x=24, w=252. Must restore exact panel_a geometry (x=8, w=284).
        store.begin_commit();
        let mut parked_nodes = [(10u64, SlotId(0)), (11u64, SlotId(0)), (12u64, SlotId(0))];
        let styles = [panel_a, leaf_st.clone(), leaf_st];
        let measures = [(1u32, 101u64), (2u32, 102u64)];
        let child_ends = [2u32, 2u32, 2u32];
        let children = [1u32, 2u32];
        let (sp_root, sp_dirty) = store.splice_parked_subtree(
            &mut parked_nodes,
            1,
            &styles,
            &measures,
            &child_ends,
            &children,
            Some(&snap),
            |n| n.0,
            |n| n.1,
            |n, s| n.1 = s,
        );
        assert!(!sp_dirty);
        let m1 = store.begin_children();
        store.push_child(sp_root);
        let (mut root3, _) = store.sync_node(1, 0, root_st, None, false, m1, true);
        store.end_commit(&mut root3, |_, _| {});

        let mut leaf_calls = 0usize;
        store.compute_layout(root3, room, |inp, ctx, st| {
            leaf_calls += 1;
            measure_fn(inp, ctx, st)
        });
        assert_eq!(leaf_calls, 0);
        assert_eq!(store.box_layout(parked_nodes[1].1), orig_l11);
        assert_eq!(store.box_layout(parked_nodes[2].1), orig_l12);
    }
}

#[cfg(test)]
mod dense_index_tests;
