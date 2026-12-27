//! Phase-aligned SoA retained layout store ([`LayoutStore`]).
//!
//! Splits hot per-node storage into parallel arrays indexed by [`SlotId`]:
//! - `meta` (`8 B`/slot): child span + dirty/context flags (8 nodes per 64 B cache line).
//! - `styles` (`48 B`/slot): inline [`LayoutStyle`] with shared `Rc` cold tier.
//! - `caches` (`56 B`/slot): 16-bucket direct-mapped [`CompactCache`].
//! - `boxes` (`32 B`/slot): resolved unrounded [`BoxLayout`] (`x, y, w, h, inset`; 2 per cache line).
//!
//! Reverse `slot_keys` + `zero_key_slot` enable `O(unmounted)` teardown in [`LayoutStore::finish_flatten`].
//! Sparse `grid_infos` and `uniform_grids` side tables allocate zero bytes on Flex-only trees.

mod commit;
#[cfg(test)]
mod commit_tests;
#[cfg(test)]
mod sized_by_style_tests;
pub(crate) mod cull;
#[cfg(test)]
mod cull_tests;
mod lifecycle;
#[cfg(test)]
mod park_tests;
mod partial;
mod prev;
mod query;
mod slot;
mod splice;
#[cfg(test)]
mod splice_tests;
mod tables;
mod trim;
#[cfg_attr(not(any(feature = "css-grid", test)), allow(dead_code))]
pub(crate) mod uniform;

#[doc(hidden)]
pub use lifecycle::RehydrateSlot;
#[doc(hidden)]
pub use prev::PrevBoxesCursor;
pub use slot::{BoxLayout, SlotChildIter, SlotId};
#[cfg(test)]
pub(crate) use slot::SlotMeta as TestSlotMeta;
pub(crate) use cull::{CullCacheKey, CulledColumnCache, UniformCulledRun};
pub(crate) use slot::{SlotMeta, finite_inset_side};
pub(crate) use uniform::{
    UniformDirtyEvent, UniformGridCache, invalidate_uniform_grid_ancestor,
};

use core::cell::{Cell, RefCell};

use crate::cache::{CacheOverflowPool, CompactCache, NO_OVERFLOW, ParkedColdFinal};
use crate::flex::cull::ScrollCullTarget;
use crate::geom::{AvailableSpace, Size};
use crate::scratch::SolverScratch;
use crate::solver::MeasureFn;
use crate::style::LayoutStyle;
use crate::types::{DetailedLayoutInfo, LayoutInput, LayoutOutput};

use partial::{FullCommitUndo, PartialCommitLog};
use slot::reserve_quarter_octave;
use tables::{KeyMap, PtrSet};

/// Self-contained detached layout snapshot for one node in a parked subtree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParkedSlotLayout {
    pub cache: CompactCache,
    pub(crate) cold_final: Option<ParkedColdFinal>,
    pub box_rect: [f32; 4],
    pub inset: [f32; 4],
}

/// Memory breakdown for a [`LayoutStore`] instance.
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

/// Sentinel `u32` slot index for `parents`, `dense_by_key`, `curr_children` padding, and remap tables.
pub(crate) const UNMOUNTED: u32 = u32::MAX;
pub(super) const NODE_IDX_LIMIT: u32 = u32::MAX - 5;

pub(crate) const STATE_MOUNTED: u8 = 0;
pub(crate) const STATE_UNMOUNTED: u8 = 1;
pub(crate) const STATE_PARKED: u8 = 2;
pub(crate) const STATE_PARKED_STAGED: u8 = 3;
pub(crate) const STATE_EXITING: u8 = 4;
pub(crate) const STATE_PARKED_EXITING: u8 = 5;
pub(crate) const STATE_PARKED_STAGED_EXITING: u8 = 6;

pub(super) const CHILD_FREE_CLASSES: usize = 5;

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn is_mounted(state: u8) -> bool {
    state == STATE_MOUNTED
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn is_valid_node_idx(n: u32) -> bool {
    n < NODE_IDX_LIMIT
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn child_size_class(len: u32) -> Option<usize> {
    if len == 0 || len > 16 {
        None
    } else {
        Some(len.next_power_of_two().trailing_zeros() as usize)
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn child_span_cap(len: u32) -> usize {
    if len == 0 {
        0
    } else if len <= 16 {
        len.next_power_of_two() as usize
    } else {
        len as usize
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum CommitPhase {
    #[default]
    BetweenCommits,
    Flattening,
    PartialFlattening,
}

/// Phase-aligned SoA retained layout store.
#[derive(Debug, Clone, Default)]
pub struct LayoutStore {
    // --- Hot SoA parallel arrays indexed by SlotId(u32) ---
    pub(crate) meta: Vec<SlotMeta>,
    pub(crate) styles: Vec<LayoutStyle>,
    pub(crate) caches: Vec<CompactCache>,
    pub(crate) boxes: Vec<BoxLayout>,
    pub(crate) leaf_hashes: Vec<u64>,
    pub(crate) cache_overflow: Vec<u32>,
    pub(crate) born_commit: Vec<u32>,
    pub(crate) slot_state: Vec<u8>,
    /// Lazily allocated (0 B when empty) mapping for callers passing `node_idx != slot.0`.
    /// When empty, every mounted slot resolves to its own identity `SlotId.0`.
    pub(crate) custom_node_idx: Vec<u32>,
    pub(crate) slot_keys: Vec<u64>,
    pub(super) parents: Vec<u32>,

    // --- Key indexing & persistent free-listed flat child arena ---
    pub(crate) zero_key_slot: Option<u32>,
    pub(super) dense_by_key: Vec<u32>,
    pub(super) dense_live: usize,
    pub(super) sparse_by_key: KeyMap<u32>,
    pub(super) free: Vec<u32>,
    /// Prefix of `free` already empty at the last `drain_mutated_slots`; entries at or past this
    /// index were freed in the current uncommitted cycle (e.g. an aborted multi-pass retry).
    pub(super) committed_free_len: usize,
    /// Lowest slot index freed since the last `drain_mutated_slots` and subsequently dropped from
    /// `free` by truncation or compaction before draining, so re-pushing it stays flagged mutated.
    pub(super) reclaim_floor: Option<u32>,
    pub(crate) curr_children: Vec<u32>,
    pub(super) child_free: [Vec<u32>; CHILD_FREE_CLASSES],
    pub(super) dead_children: usize,
    pub(super) parked_count: usize,
    pub(super) staged_parked_count: usize,
    pub(super) exiting_count: usize,
    pub(super) hidden_cleared_count: usize,
    pub(super) adopted_parked: bool,
    pub(super) partial: PartialCommitLog,
    pub(super) child_scratch: Vec<u32>,
    pub(super) commit_dirty_slots: Vec<u32>,
    pub(super) oof_only_slots: Vec<u32>,
    pub(super) dirty_child_positions: Vec<u32>,
    pub(super) mutated_slots: Vec<u32>,
    /// Bitset mirroring `slot_state[i] == STATE_MOUNTED` (`meta.len().div_ceil(64)` words).
    pub(super) mounted_bits: Vec<u64>,
    /// Snapshot of `mounted_bits` captured at `begin_commit` for `O(slot_cap / 64)` diffing.
    pub(super) prev_mounted_bits: Vec<u64>,
    pub(super) staged_retire: Vec<SlotId>,
    pub(super) full_undo: FullCommitUndo,
    pub(crate) box_written_slots: Vec<u64>,
    pub(crate) boxes_clean_since_apply: bool,
    pub(crate) prev_boxes: RefCell<Vec<(u32, BoxLayout)>>,
    pub(crate) prev_box_index: RefCell<prev::PrevBoxIndex>,
    pub(crate) retired_boxes: RefCell<Vec<(u64, BoxLayout)>>,
    pub(crate) retired_boxes_sorted: Cell<bool>,

    // --- Sparse side tables (0 B on standard Flex trees) ---
    pub(crate) cache_overflows: CacheOverflowPool,
    pub(crate) grid_infos: KeyMap<DetailedLayoutInfo>,
    pub(crate) uniform_grids: KeyMap<UniformGridCache>,
    pub(crate) retain_grid_info: bool,
    pub(super) seen_styles_scratch: RefCell<PtrSet>,
    pub(crate) scroll_cull_targets: Vec<ScrollCullTarget>,
    pub(crate) cull_column_caches: Vec<CulledColumnCache>,
    pub(crate) scratch: SolverScratch,

    // --- Commit generation & evaluation counters ---
    pub(super) phase: CommitPhase,
    pub(super) commit_gen: u32,
    pub(super) prev_live: usize,
    pub(super) visited_existing: usize,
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
            meta: Vec::with_capacity(capacity),
            styles: Vec::with_capacity(capacity),
            caches: Vec::with_capacity(capacity),
            boxes: Vec::with_capacity(capacity),
            leaf_hashes: Vec::with_capacity(capacity),
            cache_overflow: Vec::with_capacity(capacity),
            born_commit: Vec::with_capacity(capacity),
            slot_state: Vec::with_capacity(capacity),
            custom_node_idx: Vec::new(),
            slot_keys: Vec::with_capacity(capacity),
            parents: Vec::with_capacity(capacity),
            zero_key_slot: None,
            dense_by_key: Vec::new(),
            dense_live: 0,
            sparse_by_key: KeyMap::default(),
            free: Vec::new(),
            committed_free_len: 0,
            reclaim_floor: None,
            curr_children: Vec::with_capacity(capacity),
            child_free: Default::default(),
            dead_children: 0,
            parked_count: 0,
            staged_parked_count: 0,
            exiting_count: 0,
            hidden_cleared_count: 0,
            adopted_parked: false,
            partial: PartialCommitLog::default(),
            child_scratch: Vec::with_capacity(if capacity == 0 { 0 } else { 64 }),
            commit_dirty_slots: Vec::new(),
            oof_only_slots: Vec::new(),
            dirty_child_positions: Vec::new(),
            mutated_slots: Vec::new(),
            mounted_bits: Vec::with_capacity(capacity.div_ceil(64)),
            prev_mounted_bits: Vec::with_capacity(capacity.div_ceil(64)),
            staged_retire: Vec::new(),
            full_undo: FullCommitUndo::default(),
            box_written_slots: Vec::new(),
            boxes_clean_since_apply: false,
            prev_boxes: RefCell::new(Vec::new()),
            prev_box_index: RefCell::new(prev::PrevBoxIndex::default()),
            retired_boxes: RefCell::new(Vec::new()),
            retired_boxes_sorted: Cell::new(true),
            cache_overflows: CacheOverflowPool::new(),
            grid_infos: KeyMap::default(),
            uniform_grids: KeyMap::default(),
            retain_grid_info: false,
            seen_styles_scratch: RefCell::new(PtrSet::default()),
            scroll_cull_targets: Vec::new(),
            cull_column_caches: Vec::new(),
            scratch: SolverScratch::new(),
            phase: CommitPhase::BetweenCommits,
            commit_gen: 0,
            prev_live: 0,
            visited_existing: 0,
            last_computed: 0,
            total_computed: 0,
        }
    }

    /// Removes all slots, keys, and transient solver state while keeping backing allocations for
    /// reuse across non-committing measurement passes.
    pub fn clear(&mut self) {
        self.meta.clear();
        self.styles.clear();
        self.caches.clear();
        self.boxes.clear();
        self.leaf_hashes.clear();
        self.cache_overflow.clear();
        self.born_commit.clear();
        self.slot_state.clear();
        self.custom_node_idx.clear();
        self.slot_keys.clear();
        self.parents.clear();
        self.zero_key_slot = None;
        self.dense_by_key.clear();
        self.dense_live = 0;
        self.sparse_by_key.clear();
        self.free.clear();
        self.committed_free_len = 0;
        self.reclaim_floor = None;
        self.curr_children.clear();
        for free in &mut self.child_free {
            free.clear();
        }
        self.dead_children = 0;
        self.parked_count = 0;
        self.staged_parked_count = 0;
        self.exiting_count = 0;
        self.hidden_cleared_count = 0;
        self.adopted_parked = false;
        self.partial.clear();
        self.child_scratch.clear();
        self.commit_dirty_slots.clear();
        self.oof_only_slots.clear();
        self.dirty_child_positions.clear();
        self.mutated_slots.clear();
        self.mounted_bits.clear();
        self.prev_mounted_bits.clear();
        self.staged_retire.clear();
        self.full_undo.clear();
        self.box_written_slots.clear();
        self.boxes_clean_since_apply = false;
        self.prev_boxes.get_mut().clear();
        self.prev_box_index.get_mut().reset();
        self.retired_boxes.get_mut().clear();
        *self.retired_boxes_sorted.get_mut() = true;
        self.cache_overflows.clear();
        self.grid_infos.clear();
        self.uniform_grids.clear();
        self.retain_grid_info = false;
        self.seen_styles_scratch.get_mut().clear();
        self.scroll_cull_targets.clear();
        self.clear_cull_column_caches();
        self.scratch.clear_transient();
        self.phase = CommitPhase::BetweenCommits;
        self.commit_gen = 0;
        self.prev_live = 0;
        self.visited_existing = 0;
        self.last_computed = 0;
        self.total_computed = 0;
    }

    /// Ensures the primary slot and child arenas can hold at least `capacity` additional elements.
    pub fn reserve(&mut self, capacity: usize) {
        self.meta.reserve(capacity);
        self.styles.reserve(capacity);
        self.caches.reserve(capacity);
        self.boxes.reserve(capacity);
        self.leaf_hashes.reserve(capacity);
        self.cache_overflow.reserve(capacity);
        self.born_commit.reserve(capacity);
        self.slot_state.reserve(capacity);
        self.slot_keys.reserve(capacity);
        self.parents.reserve(capacity);
        self.curr_children.reserve(capacity);
        if capacity > 0 && self.child_scratch.capacity() < 64 {
            self.child_scratch.reserve(64usize.saturating_sub(self.child_scratch.len()));
        }
        let target_words = self.meta.len().saturating_add(capacity).div_ceil(64);
        self.mounted_bits.reserve(target_words.saturating_sub(self.mounted_bits.len()));
        self.prev_mounted_bits
            .reserve(target_words.saturating_sub(self.prev_mounted_bits.len()));
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn resolved_node_idx(&self, s: u32) -> u32 {
        if self.custom_node_idx.is_empty() { s } else { self.custom_node_idx[s as usize] }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_mounted_node_idx(&mut self, s: u32, node_idx: u32) {
        if !self.custom_node_idx.is_empty() || node_idx != s {
            self.write_custom_node_idx(s, node_idx);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn write_custom_node_idx(&mut self, s: u32, node_idx: u32) {
        let len = self.meta.len();
        if self.custom_node_idx.is_empty() {
            reserve_quarter_octave(&mut self.custom_node_idx, len);
            self.custom_node_idx.extend(
                (0..len as u32).map(|i| if is_mounted(self.slot_state[i as usize]) { i } else { UNMOUNTED }),
            );
        }
        self.custom_node_idx[s as usize] = node_idx;
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn set_slot_state(&mut self, idx: usize, state: u8) {
        self.slot_state[idx] = state;
        let mask = 1u64 << (idx & 63);
        let word = &mut self.mounted_bits[idx >> 6];
        if state == STATE_MOUNTED {
            *word |= mask;
        } else {
            *word &= !mask;
            if !self.custom_node_idx.is_empty() {
                self.custom_node_idx[idx] = UNMOUNTED;
            }
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn truncate_mounted_bits(&mut self, n: usize) {
        let keep_words = n.div_ceil(64);
        if self.mounted_bits.len() > keep_words {
            self.mounted_bits.truncate(keep_words);
        }
        if let Some(last) = self.mounted_bits.get_mut(n >> 6) {
            let rem = n & 63;
            if rem != 0 {
                *last &= (1u64 << rem) - 1;
            }
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn debug_assert_soa_len(&self) {
        let n = self.meta.len();
        debug_assert_eq!(self.styles.len(), n);
        debug_assert_eq!(self.caches.len(), n);
        debug_assert_eq!(self.boxes.len(), n);
        debug_assert_eq!(self.leaf_hashes.len(), n);
        debug_assert_eq!(self.cache_overflow.len(), n);
        debug_assert_eq!(self.born_commit.len(), n);
        debug_assert_eq!(self.slot_state.len(), n);
        debug_assert!(self.custom_node_idx.is_empty() || self.custom_node_idx.len() == n);
        debug_assert_eq!(self.mounted_bits.len(), n.div_ceil(64));
        debug_assert_eq!(self.slot_keys.len(), n);
        debug_assert_eq!(self.parents.len(), n);
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(super) fn dense_key_cap(&self) -> usize {
        self.meta.capacity().saturating_mul(2).max(256)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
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
        if let Ok(k) = usize::try_from(key) && k < dense_cap {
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
    pub(super) fn alloc_children_from_scratch(&mut self, child_mark: usize) -> u32 {
        let len = self.child_scratch.len() - child_mark;
        if len == 0 {
            return 0;
        }
        let len_u32 = len as u32;
        let cap = child_span_cap(len_u32);
        // Keep `child_free` untouched during `PartialFlattening` so `abort_partial_commit`
        // restores `curr_children` and `child_free` bit-identically via truncation alone.
        if self.phase != CommitPhase::PartialFlattening
            && let Some(cls) = child_size_class(len_u32)
            && let Some(start) = self.child_free[cls].pop()
        {
            if self.phase == CommitPhase::Flattening {
                self.full_undo.popped_child_frees.push((cls as u8, start));
            }
            let si = start as usize;
            self.curr_children[si..si + len].copy_from_slice(&self.child_scratch[child_mark..]);
            if cap > len {
                self.curr_children[si + len..si + cap].fill(UNMOUNTED);
            }
            self.dead_children = self.dead_children.saturating_sub(cap);
            return start;
        }
        let start = self.curr_children.len() as u32;
        reserve_quarter_octave(&mut self.curr_children, cap);
        self.curr_children.extend_from_slice(&self.child_scratch[child_mark..]);
        if cap > len {
            self.curr_children.resize(self.curr_children.len() + (cap - len), UNMOUNTED);
        }
        start
    }

    #[inline]
    pub(super) fn free_children(&mut self, start: u32, len: u32) {
        if len == 0 {
            return;
        }
        let cap = child_span_cap(len);
        self.dead_children = self.dead_children.saturating_add(cap);
        if self.phase == CommitPhase::PartialFlattening {
            self.partial.deferred_child_frees.push((start, len));
            return;
        }
        if self.phase == CommitPhase::Flattening {
            self.full_undo.deferred_child_frees.push((start, len));
            return;
        }
        if let Some(cls) = child_size_class(len) {
            self.child_free[cls].push(start);
        }
    }

    #[inline]
    pub(super) fn clear_slot(&mut self, slot_id: u32) {
        let idx = slot_id as usize;
        if self.cache_overflow[idx] != NO_OVERFLOW {
            self.cache_overflows.release(&mut self.cache_overflow[idx]);
        }
        if !self.grid_infos.is_empty() {
            self.grid_infos.remove(&(slot_id as u64));
        }
        if !self.uniform_grids.is_empty() {
            self.uniform_grids.remove(&(slot_id as u64));
        }
        self.invalidate_cull_column_slot(slot_id);
        // Clear enclosing hidden ancestors before detaching `parents[idx]` so recycling this slot
        // index (e.g. a displaced slot reclaimed by a clean warm splice) cannot leave an ancestor
        // marked `HIDDEN_CLEARED` with the unchanged child index.
        self.clear_hidden_cleared_ancestors(slot_id);
        let m = self.meta[idx];
        if m.is_hidden_cleared() {
            debug_assert!(self.hidden_cleared_count > 0);
            self.hidden_cleared_count = self.hidden_cleared_count.saturating_sub(1);
        }
        let child_len = m.child_len();
        detach_children(
            &mut self.parents,
            self.curr_children.as_slice(),
            slot_id,
            m.child_start as usize,
            child_len as usize,
        );
        self.free_children(m.child_start, child_len);
        self.meta[idx] = SlotMeta::EMPTY;
        self.styles[idx] = LayoutStyle::default();
        self.caches[idx] = CompactCache::new();
        self.boxes[idx] = BoxLayout::ZERO;
        self.leaf_hashes[idx] = 0;
        self.born_commit[idx] = 0;
        if !self.custom_node_idx.is_empty() {
            self.custom_node_idx[idx] = UNMOUNTED;
        }
        self.parents[idx] = UNMOUNTED;
    }

    #[inline]
    pub(super) fn overflow_uniform_grids(&mut self, except: Option<u64>) {
        if self.uniform_grids.is_empty() {
            return;
        }
        for (&k, ug) in self.uniform_grids.iter_mut() {
            if Some(k) != except {
                ug.dirty.step(UniformDirtyEvent::Overflow);
            }
        }
    }

    /// Marks `Overflow` only on cached uniform grids intersecting `subroot`'s subtree (proper
    /// descendants and strict ancestors), keeping `subroot` itself and unrelated sibling grids
    /// on their incremental fast paths.
    ///
    /// Runs in `O(|subtree| + depth)` without inspecting unrelated sibling grids, using
    /// bounds-checked child and parent lookups into the persistent `curr_children` arena.
    fn overflow_uniform_grids_for_subtree(&mut self, subroot: SlotId) {
        if self.uniform_grids.is_empty() {
            return;
        }
        let sub = subroot.0;
        let Self {
            meta,
            parents,
            curr_children,
            uniform_grids,
            scratch,
            ..
        } = self;
        let stack = &mut scratch.hidden_stack;
        stack.clear();
        if meta.get(sub as usize).is_some_and(|m| m.child_len() != 0) {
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
                let Some(next) = stack.pop() else {
                    break;
                };
                cur = next;
            }
            stack.clear();
        }
        let mut cur = sub;
        for _ in 0..parents.len() {
            let Some(&parent) = parents.get(cur as usize) else {
                break;
            };
            if parent == UNMOUNTED || parent == sub {
                break;
            }
            if let Some(ug) = uniform_grids.get_mut(&(parent as u64)) {
                ug.dirty.step(UniformDirtyEvent::Overflow);
            }
            cur = parent;
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn last_computed_nodes(&self) -> usize {
        self.last_computed
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn reset_computed_nodes(&mut self) {
        self.total_computed = 0;
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub fn total_computed_nodes(&self) -> usize {
        self.total_computed
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub const fn supports_subtree_layout(&self) -> bool {
        true
    }

    fn compute_layout_dyn(
        &mut self,
        root: SlotId,
        available_space: Size<AvailableSpace>,
        measure: MeasureFn<'_>,
        leaf_parent_independent: bool,
    ) {
        self.clear_hidden_cleared_ancestors(root.0);
        let computed = crate::solver::solve_root(
            self,
            root,
            available_space,
            measure,
            leaf_parent_independent,
        );
        self.scratch.sync_gauge();
        self.last_computed = computed;
        self.total_computed = self.total_computed.saturating_add(computed);
    }

    fn compute_subtree_layout_dyn(
        &mut self,
        subroot: SlotId,
        available_space: Size<AvailableSpace>,
        measure: MeasureFn<'_>,
        leaf_parent_independent: bool,
    ) {
        self.clear_hidden_cleared_ancestors(subroot.0);
        self.overflow_uniform_grids_for_subtree(subroot);
        let orig = self.boxes[subroot.0 as usize];
        let computed = crate::solver::solve_root(
            self,
            subroot,
            available_space,
            measure,
            leaf_parent_independent,
        );
        self.scratch.sync_gauge();
        self.boxes[subroot.0 as usize].x = orig.x;
        self.boxes[subroot.0 as usize].y = orig.y;
        if orig.x.to_bits() != 0 || orig.y.to_bits() != 0 {
            self.clear_hidden_cleared(subroot.0 as usize);
        }
        self.last_computed = computed;
        self.total_computed = self.total_computed.saturating_add(computed);
    }

    #[inline]
    pub fn compute_layout<F>(
        &mut self,
        root: SlotId,
        available_space: Size<AvailableSpace>,
        mut measure_leaf: F,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &LayoutStyle) -> LayoutOutput,
    {
        self.compute_layout_dyn(root, available_space, &mut measure_leaf, false);
    }

    #[inline]
    pub fn compute_layout_with_measure(
        &mut self,
        root: SlotId,
        available_space: Size<AvailableSpace>,
        measure_leaf: MeasureFn<'_>,
    ) {
        self.compute_layout_dyn(root, available_space, measure_leaf, false);
    }

    #[inline]
    pub fn compute_layout_with_parent_independent_measure<F>(
        &mut self,
        root: SlotId,
        available_space: Size<AvailableSpace>,
        mut measure_leaf: F,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &LayoutStyle) -> LayoutOutput,
    {
        self.compute_layout_dyn(root, available_space, &mut measure_leaf, true);
    }

    #[inline]
    pub fn compute_subtree_layout<F>(
        &mut self,
        subroot: SlotId,
        available_space: Size<AvailableSpace>,
        mut measure_leaf: F,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &LayoutStyle) -> LayoutOutput,
    {
        self.compute_subtree_layout_dyn(subroot, available_space, &mut measure_leaf, false);
    }

    #[inline]
    pub fn compute_subtree_layout_with_parent_independent_measure<F>(
        &mut self,
        subroot: SlotId,
        available_space: Size<AvailableSpace>,
        mut measure_leaf: F,
    ) where
        F: FnMut(LayoutInput, Option<usize>, &LayoutStyle) -> LayoutOutput,
    {
        self.compute_subtree_layout_dyn(subroot, available_space, &mut measure_leaf, true);
    }
}

#[inline]
pub(super) fn detach_children(
    parents: &mut [u32],
    arena: &[u32],
    parent: u32,
    start: usize,
    len: usize,
) {
    if len == 0 {
        return;
    }
    if let Some(end) = start.checked_add(len)
        && let Some(kids) = arena.get(start..end)
    {
        for &c in kids {
            if let Some(p) = parents.get_mut(c as usize)
                && *p == parent
            {
                *p = UNMOUNTED;
            }
        }
    }
}

#[inline]
pub(super) fn attach_children(parents: &mut [u32], parent: u32, kids: &[u32]) {
    for &c in kids {
        if let Some(p) = parents.get_mut(c as usize)
            && *p != parent
        {
            *p = parent;
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn detach_children_logged(
    parents: &mut [u32],
    arena: &[u32],
    parent: u32,
    start: usize,
    len: usize,
    saved_meta_len: usize,
    born_commit: &[u32],
    commit_gen: u32,
    undo: &mut Vec<(u32, u32)>,
) {
    if len == 0 {
        return;
    }
    if let Some(end) = start.checked_add(len)
        && let Some(kids) = arena.get(start..end)
    {
        for &c in kids {
            let ci = c as usize;
            if let Some(p) = parents.get_mut(ci)
                && *p == parent
            {
                if ci < saved_meta_len && born_commit[ci] != commit_gen {
                    undo.push((c, *p));
                }
                *p = UNMOUNTED;
            }
        }
    }
}

#[inline]
pub(super) fn attach_children_logged(
    parents: &mut [u32],
    parent: u32,
    kids: &[u32],
    saved_meta_len: usize,
    born_commit: &[u32],
    commit_gen: u32,
    undo: &mut Vec<(u32, u32)>,
) {
    for &c in kids {
        let ci = c as usize;
        if let Some(p) = parents.get_mut(ci)
            && *p != parent
        {
            if ci < saved_meta_len && born_commit[ci] != commit_gen {
                undo.push((c, *p));
            }
            *p = parent;
        }
    }
}
