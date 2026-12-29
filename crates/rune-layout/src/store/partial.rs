//! Scoped partial-commit reconciliation and bit-exact abort rollback for [`LayoutStore`].
//!
//! Lets isolated subtree updates (such as `RetainedRegion` splices) mark only `|dirty|` slots
//! `STATE_UNMOUNTED` without swapping/clearing `curr_children` or `mounted_bits` or filling
//! `slot_state` across the full `N`-slot tree. All mutations to pre-existing slots are recorded
//! into an undo journal (zero heap allocation when unused) so [`LayoutStore::abort_partial_commit`]
//! restores the store to its pre-commit state on fallback.

use core::mem::size_of;

use crate::cache::{CompactCache, NO_OVERFLOW, OverflowSnapshot};
use crate::style::LayoutStyle;
use crate::types::{ClearState, DetailedLayoutInfo};

use super::slot::{BoxLayout, SlotId, SlotMeta, encode_style_flags};
use super::tables::{KeyMap, detailed_grid_info_bytes};
use super::trim::shrink_vec;
use super::uniform::UniformGridCache;
use super::{
    CommitPhase, LayoutStore, STATE_MOUNTED, STATE_UNMOUNTED, UNMOUNTED, child_size_class,
    is_mounted, is_valid_node_idx,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct PartialSlotUndo {
    pub(super) slot: u32,
    pub(super) node_idx: u32,
    pub(super) meta: SlotMeta,
    pub(super) leaf_hash: u64,
    pub(super) born_commit: u32,
    pub(super) state: u8,
}

#[derive(Debug, Clone)]
pub(super) struct PartialCacheUndo {
    pub(super) slot: u32,
    pub(super) cache: CompactCache,
    pub(super) overflow: u32,
    pub(super) overflow_entry: Option<OverflowSnapshot>,
    pub(super) box_layout: BoxLayout,
}

/// Minimal rollback state for a full [`CommitPhase::Flattening`] pass aborted via
/// [`LayoutStore::abort_full_commit`]. Allocates zero heap bytes when no detached slots change
/// state.
#[derive(Debug, Clone, Default)]
pub(super) struct FullCommitUndo {
    pub(super) saved_meta_len: usize,
    pub(super) saved_curr_children_len: usize,
    pub(super) saved_dead_children: usize,
    pub(super) saved_mutated_slots_len: usize,
    pub(super) saved_adopted_parked: bool,
    pub(super) saved_has_custom_node_idx: bool,
    pub(super) state_undo: Vec<(u32, u8)>,
    pub(super) slot_undo: Vec<PartialSlotUndo>,
    pub(super) parent_undo: Vec<(u32, u32)>,
    pub(super) style_undo: Vec<(u32, LayoutStyle)>,
    pub(super) child_undo: Vec<(u32, u32)>,
    pub(super) grid_info_undo: Vec<(u64, DetailedLayoutInfo)>,
    pub(super) uniform_grid_undo: Vec<(u64, Option<UniformGridCache>)>,
    pub(super) deferred_child_frees: Vec<(u32, u32)>,
    pub(super) popped_child_frees: Vec<(u8, u32)>,
}

impl FullCommitUndo {
    #[inline]
    pub(super) fn begin(
        &mut self,
        meta_len: usize,
        curr_children_len: usize,
        dead_children: usize,
        mutated_slots_len: usize,
        adopted_parked: bool,
        has_custom_node_idx: bool,
    ) {
        self.saved_meta_len = meta_len;
        self.saved_curr_children_len = curr_children_len;
        self.saved_dead_children = dead_children;
        self.saved_mutated_slots_len = mutated_slots_len;
        self.saved_adopted_parked = adopted_parked;
        self.saved_has_custom_node_idx = has_custom_node_idx;
        self.state_undo.clear();
        self.slot_undo.clear();
        self.parent_undo.clear();
        self.style_undo.clear();
        self.child_undo.clear();
        self.grid_info_undo.clear();
        self.uniform_grid_undo.clear();
        self.deferred_child_frees.clear();
        self.popped_child_frees.clear();
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        const OVERSIZED: usize = 4096;
        #[inline(always)]
        fn clr<T>(v: &mut Vec<T>, floor: usize) {
            v.clear();
            if v.capacity() > OVERSIZED {
                v.shrink_to(floor);
            }
        }
        self.saved_meta_len = 0;
        self.saved_curr_children_len = 0;
        self.saved_dead_children = 0;
        self.saved_mutated_slots_len = 0;
        self.saved_adopted_parked = false;
        self.saved_has_custom_node_idx = false;
        clr(&mut self.state_undo, 32);
        clr(&mut self.slot_undo, 64);
        clr(&mut self.parent_undo, 64);
        clr(&mut self.style_undo, 32);
        clr(&mut self.child_undo, 32);
        clr(&mut self.grid_info_undo, 8);
        clr(&mut self.uniform_grid_undo, 8);
        clr(&mut self.deferred_child_frees, 32);
        clr(&mut self.popped_child_frees, 32);
    }

    #[inline]
    pub(super) fn trim(&mut self, idle_rest: bool) {
        shrink_vec(&mut self.state_undo, idle_rest, 32);
        shrink_vec(&mut self.slot_undo, idle_rest, 64);
        shrink_vec(&mut self.parent_undo, idle_rest, 64);
        shrink_vec(&mut self.style_undo, idle_rest, 32);
        shrink_vec(&mut self.child_undo, idle_rest, 32);
        shrink_vec(&mut self.grid_info_undo, idle_rest, 8);
        shrink_vec(&mut self.uniform_grid_undo, idle_rest, 8);
        shrink_vec(&mut self.deferred_child_frees, idle_rest, 32);
        shrink_vec(&mut self.popped_child_frees, idle_rest, 32);
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.state_undo.capacity() * size_of::<(u32, u8)>()
            + (self.parent_undo.capacity()
                + self.child_undo.capacity()
                + self.deferred_child_frees.capacity())
                * size_of::<(u32, u32)>()
            + self.slot_undo.capacity() * size_of::<PartialSlotUndo>()
            + self.style_undo.capacity() * size_of::<(u32, LayoutStyle)>()
            + self.grid_info_undo.capacity() * size_of::<(u64, DetailedLayoutInfo)>()
            + self.uniform_grid_undo.capacity() * size_of::<(u64, Option<UniformGridCache>)>()
            + self.popped_child_frees.capacity() * size_of::<(u8, u32)>()
    }
}

/// Reusable undo journal and scope list for [`CommitPhase::PartialFlattening`].
///
/// Allocates zero heap bytes when never used (all `Vec`s start empty).
#[derive(Debug, Clone, Default)]
pub(crate) struct PartialCommitLog {
    pub(super) saved_commit_gen: u32,
    pub(super) commit_gen_wrapped: bool,
    pub(super) saved_prev_live: usize,
    pub(super) saved_visited_existing: usize,
    pub(super) saved_curr_children_len: usize,
    pub(super) saved_mutated_slots_len: usize,
    pub(super) saved_dead_children: usize,
    pub(super) saved_parked_count: usize,
    pub(super) saved_staged_parked_count: usize,
    pub(super) saved_exiting_count: usize,
    pub(super) saved_adopted_parked: bool,
    pub(super) saved_has_custom_node_idx: bool,
    pub(super) saved_meta_len: usize,
    pub(super) saved_dense_len: usize,
    pub(super) saved_committed_free_len: usize,
    pub(super) saved_reclaim_floor: Option<u32>,
    pub(super) saved_zero_key_slot: Option<u32>,
    pub(super) saved_boxes_clean: bool,
    pub(super) saved_box_written_len: usize,
    pub(super) saved_prev_boxes_len: usize,
    pub(super) saved_retired_boxes_len: usize,
    pub(super) saved_retired_boxes_sorted: bool,
    pub(super) box_written_undo: Vec<(usize, u64)>,
    pub(super) scope: Vec<u32>,
    pub(super) slot_undo: Vec<PartialSlotUndo>,
    pub(super) parent_undo: Vec<(u32, u32)>,
    pub(super) style_undo: Vec<(u32, LayoutStyle)>,
    pub(super) child_undo: Vec<(u32, u32)>,
    pub(super) cache_undo: Vec<PartialCacheUndo>,
    pub(super) grid_info_undo: Vec<(u64, DetailedLayoutInfo)>,
    pub(super) uniform_grid_undo: Vec<(u64, Option<UniformGridCache>)>,
    pub(super) deferred_overflow_releases: Vec<u32>,
    pub(super) deferred_child_frees: Vec<(u32, u32)>,
    pub(super) born_slots: Vec<u32>,
    pub(super) reused_free_slots: Vec<u32>,
}

impl PartialCommitLog {
    #[inline]
    pub(super) fn clear(&mut self) {
        self.saved_commit_gen = 0;
        self.commit_gen_wrapped = false;
        self.saved_prev_live = 0;
        self.saved_visited_existing = 0;
        self.saved_curr_children_len = 0;
        self.saved_mutated_slots_len = 0;
        self.saved_dead_children = 0;
        self.saved_parked_count = 0;
        self.saved_staged_parked_count = 0;
        self.saved_exiting_count = 0;
        self.saved_adopted_parked = false;
        self.saved_has_custom_node_idx = false;
        self.saved_meta_len = 0;
        self.saved_dense_len = 0;
        self.saved_committed_free_len = 0;
        self.saved_reclaim_floor = None;
        self.saved_zero_key_slot = None;
        self.saved_boxes_clean = false;
        self.saved_box_written_len = 0;
        self.saved_prev_boxes_len = 0;
        self.saved_retired_boxes_len = 0;
        self.saved_retired_boxes_sorted = true;
        self.box_written_undo.clear();
        self.scope.clear();
        self.slot_undo.clear();
        self.parent_undo.clear();
        self.style_undo.clear();
        self.child_undo.clear();
        self.cache_undo.clear();
        self.grid_info_undo.clear();
        self.uniform_grid_undo.clear();
        self.deferred_overflow_releases.clear();
        self.deferred_child_frees.clear();
        self.born_slots.clear();
        self.reused_free_slots.clear();
    }

    pub(super) fn trim(&mut self, idle_rest: bool) {
        shrink_vec(&mut self.box_written_undo, idle_rest, 16);
        shrink_vec(&mut self.scope, idle_rest, 64);
        shrink_vec(&mut self.slot_undo, idle_rest, 64);
        shrink_vec(&mut self.parent_undo, idle_rest, 64);
        shrink_vec(&mut self.style_undo, idle_rest, 32);
        shrink_vec(&mut self.child_undo, idle_rest, 32);
        shrink_vec(&mut self.cache_undo, idle_rest, 32);
        shrink_vec(&mut self.grid_info_undo, idle_rest, 8);
        shrink_vec(&mut self.uniform_grid_undo, idle_rest, 8);
        shrink_vec(&mut self.deferred_overflow_releases, idle_rest, 16);
        shrink_vec(&mut self.deferred_child_frees, idle_rest, 32);
        shrink_vec(&mut self.born_slots, idle_rest, 32);
        shrink_vec(&mut self.reused_free_slots, idle_rest, 16);
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.box_written_undo.capacity() * size_of::<(usize, u64)>()
            + (self.scope.capacity()
                + self.deferred_overflow_releases.capacity()
                + self.born_slots.capacity()
                + self.reused_free_slots.capacity())
                * size_of::<u32>()
            + self.slot_undo.capacity() * size_of::<PartialSlotUndo>()
            + (self.parent_undo.capacity()
                + self.child_undo.capacity()
                + self.deferred_child_frees.capacity())
                * size_of::<(u32, u32)>()
            + self.style_undo.capacity() * size_of::<(u32, LayoutStyle)>()
            + self.cache_undo.capacity() * size_of::<PartialCacheUndo>()
            + self
                .cache_undo
                .iter()
                .filter_map(|u| u.overflow_entry.as_ref())
                .map(OverflowSnapshot::heap_bytes)
                .sum::<usize>()
            + self.grid_info_undo.capacity() * size_of::<(u64, DetailedLayoutInfo)>()
            + self
                .grid_info_undo
                .iter()
                .map(|(_, d)| match d {
                    DetailedLayoutInfo::Grid(info) => detailed_grid_info_bytes(info),
                    DetailedLayoutInfo::None => 0,
                })
                .sum::<usize>()
            + self.uniform_grid_undo.capacity() * size_of::<(u64, Option<UniformGridCache>)>()
            + self
                .uniform_grid_undo
                .iter()
                .filter_map(|(_, ug)| ug.as_ref())
                .map(UniformGridCache::heap_bytes)
                .sum::<usize>()
    }
}

/// Replays journaled `uniform_grids` entries in reverse order so full and partial aborts restore
/// overwritten/removed caches (`Some`) and delete entries newly created during the commit (`None`).
#[inline]
pub(super) fn replay_uniform_grid_undo(
    uniform_grids: &mut KeyMap<UniformGridCache>,
    undo: &mut Vec<(u64, Option<UniformGridCache>)>,
) {
    for (key, prev) in undo.drain(..).rev() {
        match prev {
            Some(ug) => {
                uniform_grids.insert(key, ug);
            }
            None => {
                uniform_grids.remove(&key);
            }
        }
    }
}

impl LayoutStore {
    /// Returns whether mutating `uniform_grids[key]` must be recorded in the active commit journal.
    ///
    /// Checks `idx < saved_meta_len` without skipping `born_commit[idx] == commit_gen` so slots
    /// resurrected from `STATE_PARKED` (whose `born_commit` is cleared before `clear_slot` on full
    /// abort) still remove entries inserted during the aborted commit.
    #[inline]
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) fn uniform_grid_needs_undo(&self, key: u64) -> bool {
        let Ok(idx) = usize::try_from(key) else {
            return false;
        };
        match self.phase {
            CommitPhase::BetweenCommits => false,
            CommitPhase::Flattening => idx < self.full_undo.saved_meta_len,
            CommitPhase::PartialFlattening => idx < self.partial.saved_meta_len,
        }
    }

    #[inline]
    pub(crate) fn record_uniform_grid_undo(&mut self, key: u64, prev: Option<UniformGridCache>) {
        let Ok(idx) = usize::try_from(key) else {
            return;
        };
        match self.phase {
            CommitPhase::BetweenCommits => {}
            CommitPhase::Flattening if idx < self.full_undo.saved_meta_len => {
                self.full_undo.uniform_grid_undo.push((key, prev));
            }
            CommitPhase::PartialFlattening if idx < self.partial.saved_meta_len => {
                self.partial.uniform_grid_undo.push((key, prev));
            }
            _ => {}
        }
    }

    #[inline]
    pub(super) fn record_uniform_grid_existing(&mut self, key: u64) {
        let Ok(idx) = usize::try_from(key) else {
            return;
        };
        match self.phase {
            CommitPhase::BetweenCommits => {}
            CommitPhase::Flattening if idx < self.full_undo.saved_meta_len => {
                if let Some(ug) = self.uniform_grids.get(&key) {
                    self.full_undo.uniform_grid_undo.push((key, Some(ug.clone())));
                }
            }
            CommitPhase::PartialFlattening if idx < self.partial.saved_meta_len => {
                if let Some(ug) = self.uniform_grids.get(&key) {
                    self.partial.uniform_grid_undo.push((key, Some(ug.clone())));
                }
            }
            _ => {}
        }
    }

    #[inline]
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) fn insert_uniform_grid(&mut self, key: u64, cache: UniformGridCache) {
        let prev = self.uniform_grids.insert(key, cache);
        self.record_uniform_grid_undo(key, prev);
    }

    #[inline]
    pub(crate) fn remove_uniform_grid(&mut self, key: u64) {
        if let Some(prev) = self.uniform_grids.remove(&key) {
            self.record_uniform_grid_undo(key, Some(prev));
        }
    }

    #[inline]
    pub(super) fn invalidate_uniform_grid_ancestor_slot(&mut self, slot: u32, is_oof: bool) {
        self.record_uniform_grid_existing(slot as u64);
        super::invalidate_uniform_grid_ancestor(&mut self.uniform_grids, slot, is_oof);
    }

    /// Whether `uniform_grids` or the active commit's undo journal currently holds any entry.
    #[inline]
    pub(super) fn has_uniform_grid_tracking(&self) -> bool {
        !self.uniform_grids.is_empty()
            || match self.phase {
                CommitPhase::BetweenCommits => false,
                CommitPhase::Flattening => !self.full_undo.uniform_grid_undo.is_empty(),
                CommitPhase::PartialFlattening => !self.partial.uniform_grid_undo.is_empty(),
            }
    }

    /// Removes `key` from `uniform_grids` and purges pending undo snapshots for `key` in the
    /// active commit journal so abort cannot restore a cache predating an unjournaled mutation.
    #[inline]
    pub(super) fn evict_uniform_grid_unjournaled(&mut self, key: u64) {
        if !self.uniform_grids.is_empty() {
            self.uniform_grids.remove(&key);
        }
        let undo = match self.phase {
            CommitPhase::BetweenCommits => return,
            CommitPhase::Flattening => &mut self.full_undo.uniform_grid_undo,
            CommitPhase::PartialFlattening => &mut self.partial.uniform_grid_undo,
        };
        if !undo.is_empty() {
            undo.retain(|&(k, _)| k != key);
        }
    }

    #[inline]
    pub(super) fn record_partial_slot_undo(&mut self, s: u32) {
        let idx = s as usize;
        self.partial.slot_undo.push(PartialSlotUndo {
            slot: s,
            node_idx: self.resolved_node_idx(s),
            meta: self.meta[idx],
            leaf_hash: self.leaf_hashes[idx],
            born_commit: self.born_commit[idx],
            state: self.slot_state[idx],
        });
    }

    #[inline]
    pub(super) fn partial_clear_cache(&mut self, idx: usize) -> ClearState {
        let old_ov = self.cache_overflow[idx];
        if self.caches[idx].is_empty() && old_ov == NO_OVERFLOW {
            return ClearState::AlreadyEmpty;
        }
        self.partial.cache_undo.push(PartialCacheUndo {
            slot: idx as u32,
            cache: self.caches[idx],
            overflow: old_ov,
            overflow_entry: None,
            box_layout: self.boxes[idx],
        });
        if old_ov != NO_OVERFLOW {
            self.partial.deferred_overflow_releases.push(old_ov);
            self.cache_overflow[idx] = NO_OVERFLOW;
        }
        let state = self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
        if old_ov != NO_OVERFLOW { ClearState::Cleared } else { state }
    }

    #[inline]
    pub(super) fn clear_cache_journaled(&mut self, idx: usize) -> ClearState {
        if self.phase == CommitPhase::PartialFlattening
            && idx < self.partial.saved_meta_len
            && self.born_commit[idx] != self.commit_gen
        {
            return self.partial_clear_cache(idx);
        }
        self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows)
    }

    #[inline]
    pub(super) fn partial_clear_cache_final(&mut self, idx: usize) {
        let old_ov = self.cache_overflow[idx];
        let overflow_entry = self.cache_overflows.snapshot(old_ov);
        self.partial.cache_undo.push(PartialCacheUndo {
            slot: idx as u32,
            cache: self.caches[idx],
            overflow: old_ov,
            overflow_entry,
            box_layout: self.boxes[idx],
        });
        self.caches[idx].clear_final(&mut self.cache_overflow[idx], &mut self.cache_overflows);
        if old_ov != NO_OVERFLOW && self.cache_overflow[idx] == NO_OVERFLOW {
            self.cache_overflows.unrelease_top(old_ov);
            self.partial.deferred_overflow_releases.push(old_ov);
        }
    }

    #[inline]
    pub(super) fn partial_save_cache_for_parked(&mut self, idx: usize) {
        let old_ov = self.cache_overflow[idx];
        self.partial.cache_undo.push(PartialCacheUndo {
            slot: idx as u32,
            cache: self.caches[idx],
            overflow: old_ov,
            overflow_entry: None,
            box_layout: self.boxes[idx],
        });
        if old_ov != NO_OVERFLOW {
            self.partial.deferred_overflow_releases.push(old_ov);
            self.cache_overflow[idx] = NO_OVERFLOW;
        }
    }

    #[inline]
    pub(super) fn record_full_slot_undo(&mut self, s: u32) {
        let idx = s as usize;
        self.full_undo.slot_undo.push(PartialSlotUndo {
            slot: s,
            node_idx: self.resolved_node_idx(s),
            meta: self.meta[idx],
            leaf_hash: self.leaf_hashes[idx],
            born_commit: self.born_commit[idx],
            state: self.slot_state[idx],
        });
    }

    /// Number of abandoned child-slot entries in `curr_children` left behind by partial commits
    /// that changed a slot's child count or unmounted a parent slot.
    #[inline]
    pub fn dead_children(&self) -> usize {
        self.dead_children
    }

    /// Whether `curr_children` has accumulated enough dead entries (`> len / 2`) that the caller
    /// should run a single full [`Self::begin_commit`] (or [`Self::trim_in_place`]) to compact it.
    #[inline]
    pub fn needs_children_compact(&self) -> bool {
        self.dead_children > self.curr_children.len() / 2
    }

    /// Updates `slot`'s `node_idx` without re-syncing its style or children, recording undo state
    /// when called inside [`Self::begin_partial_commit`].
    #[inline]
    pub fn set_node_idx(&mut self, slot: SlotId, node_idx: u32) {
        let idx = slot.0 as usize;
        debug_assert!(idx < self.slot_state.len());
        debug_assert!(is_valid_node_idx(node_idx));
        if self.phase == CommitPhase::PartialFlattening
            && (self.slot_state[idx] != STATE_MOUNTED || self.resolved_node_idx(slot.0) != node_idx)
            && idx < self.partial.saved_meta_len
            && self.born_commit[idx] != self.commit_gen
        {
            self.record_partial_slot_undo(slot.0);
        }
        self.set_slot_state(idx, STATE_MOUNTED);
        self.set_mounted_node_idx(slot.0, node_idx);
    }

    /// Starts a scoped partial commit covering `dirty_slots` without swapping or clearing the
    /// child arenas, live-slot lists, or untouched `node_idx` entries.
    ///
    /// Every live slot in `dirty_slots` is temporarily marked `UNMOUNTED` and snapshotted for
    /// rollback; callers must close the phase with either [`Self::finish_partial_commit`] or
    /// [`Self::abort_partial_commit`]. Batch rekeying via [`Self::rekey_and_reuse_batch`] requires
    /// a full [`Self::begin_commit`].
    pub fn begin_partial_commit(&mut self, dirty_slots: impl IntoIterator<Item = SlotId>) {
        debug_assert_eq!(self.phase, CommitPhase::BetweenCommits);
        debug_assert!(self.staged_retire.is_empty());
        self.clear_commit_dirty_slots();
        self.partial.clear();
        self.partial.saved_commit_gen = self.commit_gen;
        self.commit_gen = self.commit_gen.wrapping_add(1);
        if self.commit_gen == 0 {
            self.commit_gen = 1;
            self.partial.commit_gen_wrapped = true;
            self.born_commit.fill(0);
        }
        self.partial.saved_prev_live = self.prev_live;
        self.partial.saved_visited_existing = self.visited_existing;
        self.partial.saved_curr_children_len = self.curr_children.len();
        self.partial.saved_mutated_slots_len = self.mutated_slots.len();
        self.partial.saved_dead_children = self.dead_children;
        self.partial.saved_parked_count = self.parked_count;
        self.partial.saved_staged_parked_count = self.staged_parked_count;
        self.partial.saved_exiting_count = self.exiting_count;
        self.partial.saved_adopted_parked = self.adopted_parked;
        self.partial.saved_has_custom_node_idx = !self.custom_node_idx.is_empty();
        self.partial.saved_meta_len = self.meta.len();
        self.partial.saved_dense_len = self.dense_by_key.len();
        self.partial.saved_committed_free_len = self.committed_free_len;
        self.partial.saved_reclaim_floor = self.reclaim_floor;
        self.partial.saved_zero_key_slot = self.zero_key_slot;
        self.partial.saved_boxes_clean = self.boxes_clean_since_apply;
        self.partial.saved_box_written_len = self.box_written_slots.len();
        self.partial.saved_prev_boxes_len = self.prev_boxes.get_mut().len();
        self.partial.saved_retired_boxes_len = self.retired_boxes.get_mut().len();
        self.partial.saved_retired_boxes_sorted = *self.retired_boxes_sorted.get_mut();
        self.child_scratch.clear();
        self.phase = CommitPhase::PartialFlattening;
        for slot in dirty_slots {
            let s = slot.0;
            let idx = s as usize;
            if idx >= self.meta.len() || !is_mounted(self.slot_state[idx]) {
                continue;
            }
            let prev_node_idx = self.resolved_node_idx(s);
            self.partial.slot_undo.push(PartialSlotUndo {
                slot: s,
                node_idx: prev_node_idx,
                meta: self.meta[idx],
                leaf_hash: self.leaf_hashes[idx],
                born_commit: self.born_commit[idx],
                state: self.slot_state[idx],
            });
            self.partial.scope.push(s);
            self.set_slot_state(idx, STATE_UNMOUNTED);
        }
    }

    /// Returns the raw slot indices scoped into the active partial commit.
    #[inline]
    #[doc(hidden)]
    pub fn partial_scope_slots(&self) -> &[u32] {
        &self.partial.scope
    }

    /// Commits a partial commit started by [`Self::begin_partial_commit`], freeing any scoped slot
    /// that remained `UNMOUNTED` in `O(|dirty|)` and discarding the undo journal.
    pub fn finish_partial_commit(&mut self) {
        debug_assert_eq!(self.phase, CommitPhase::PartialFlattening);
        self.clear_commit_dirty_slots();
        for mut ov in self.partial.deferred_overflow_releases.drain(..) {
            self.cache_overflows.release(&mut ov);
        }
        for (start, len) in self.partial.deferred_child_frees.drain(..) {
            if let Some(cls) = child_size_class(len) {
                self.child_free[cls].push(start);
            }
        }
        // Leave `PartialFlattening` before freeing unvisited scoped slots so `clear_slot`
        // pushes released child spans directly onto `child_free`.
        self.phase = CommitPhase::BetweenCommits;
        for i in 0..self.partial.scope.len() {
            let s = self.partial.scope[i];
            let idx = s as usize;
            if self.slot_state[idx] != STATE_UNMOUNTED {
                continue;
            }
            let key = self.slot_keys[idx];
            if key == 0 && self.zero_key_slot != Some(s) {
                continue;
            }
            self.record_retired_slot(key, s);
            self.key_remove(key);
            self.clear_slot(s);
            self.slot_keys[idx] = 0;
            if key == 0 {
                self.zero_key_slot = None;
            }
            self.free.push(s);
        }
        self.sort_uncommitted_free_desc();
        self.partial.clear();
        self.child_scratch.clear();
    }

    /// Rolls back a partial commit started by [`Self::begin_partial_commit`], reclaiming any
    /// newly allocated slots and restoring `slot_state`, `custom_node_idx`, `mounted_bits`, `meta`, `curr_children`,
    /// `live_count`, `free`, `parents`, `styles`, `boxes`, and `caches` (including overflow
    /// entries) to their pre-commit state.
    pub fn abort_partial_commit(&mut self) {
        debug_assert_eq!(self.phase, CommitPhase::PartialFlattening);
        let mut born = core::mem::take(&mut self.partial.born_slots);
        for s in born.drain(..).rev() {
            let idx = s as usize;
            let key = self.slot_keys[idx];
            if key != 0 || self.zero_key_slot == Some(s) {
                self.key_remove(key);
                if key == 0 {
                    self.zero_key_slot = None;
                }
            }
            self.slot_keys[idx] = 0;
            self.clear_slot(s);
            self.set_slot_state(idx, STATE_UNMOUNTED);
        }
        self.partial.born_slots = born;

        let saved_meta_len = self.partial.saved_meta_len;
        if !self.partial.saved_has_custom_node_idx {
            self.custom_node_idx.clear();
        } else if self.custom_node_idx.len() > saved_meta_len {
            self.custom_node_idx.truncate(saved_meta_len);
        }
        if self.meta.len() > saved_meta_len {
            self.meta.truncate(saved_meta_len);
            self.styles.truncate(saved_meta_len);
            self.caches.truncate(saved_meta_len);
            self.boxes.truncate(saved_meta_len);
            self.leaf_hashes.truncate(saved_meta_len);
            self.cache_overflow.truncate(saved_meta_len);
            self.born_commit.truncate(saved_meta_len);
            self.slot_state.truncate(saved_meta_len);
            self.truncate_mounted_bits(saved_meta_len);
            self.slot_keys.truncate(saved_meta_len);
            self.parents.truncate(saved_meta_len);
        }
        for s in self.partial.reused_free_slots.drain(..).rev() {
            self.free.push(s);
        }
        self.committed_free_len = self.partial.saved_committed_free_len;
        self.reclaim_floor = self.partial.saved_reclaim_floor;

        self.curr_children
            .truncate(self.partial.saved_curr_children_len);
        for (pos, val) in self.partial.child_undo.drain(..).rev() {
            self.curr_children[pos as usize] = val;
        }
        for u in self.partial.cache_undo.drain(..).rev() {
            let idx = u.slot as usize;
            if self.cache_overflow[idx] != NO_OVERFLOW && self.cache_overflow[idx] != u.overflow {
                self.cache_overflows.release(&mut self.cache_overflow[idx]);
            }
            self.caches[idx] = u.cache;
            self.cache_overflow[idx] = u.overflow;
            self.boxes[idx] = u.box_layout;
            if let Some(entry) = u.overflow_entry {
                self.cache_overflows.restore_snapshot(u.overflow, entry);
            }
        }
        for (s, style) in self.partial.style_undo.drain(..).rev() {
            self.styles[s as usize] = style;
        }
        for (key, info) in self.partial.grid_info_undo.drain(..).rev() {
            self.grid_infos.insert(key, info);
        }
        replay_uniform_grid_undo(&mut self.uniform_grids, &mut self.partial.uniform_grid_undo);
        let has_custom = !self.custom_node_idx.is_empty();
        for u in self.partial.slot_undo.drain(..).rev() {
            let idx = u.slot as usize;
            self.slot_state[idx] = u.state;
            let mask = 1u64 << (idx & 63);
            if u.state == STATE_MOUNTED {
                self.mounted_bits[idx >> 6] |= mask;
            } else {
                self.mounted_bits[idx >> 6] &= !mask;
            }
            if has_custom {
                self.custom_node_idx[idx] = u.node_idx;
            }
            self.meta[idx] = u.meta;
            self.leaf_hashes[idx] = u.leaf_hash;
            self.born_commit[idx] = u.born_commit;
        }
        // Clear the advisory `HIDDEN_CLEARED_BIT` on every slot after replaying `slot_undo` so
        // non-journaled operations during `PartialFlattening` (e.g. direct descendant solves or
        // `release_parked_slots`) cannot leave a stale bit or desync `hidden_cleared_count`.
        for (m, st) in self.meta.iter_mut().zip(&self.styles) {
            m.clear_hidden_cleared();
            m.set_style_flags(encode_style_flags(st.compute_style_flags()));
        }
        self.hidden_cleared_count = 0;
        for (child, prev_parent) in self.partial.parent_undo.drain(..).rev() {
            self.parents[child as usize] = prev_parent;
        }
        self.zero_key_slot = self.partial.saved_zero_key_slot;
        if self.dense_by_key.len() > self.partial.saved_dense_len {
            debug_assert!(
                self.dense_by_key[self.partial.saved_dense_len..]
                    .iter()
                    .all(|&s| s == UNMOUNTED)
            );
            self.dense_by_key.truncate(self.partial.saved_dense_len);
        }
        self.mutated_slots
            .truncate(self.partial.saved_mutated_slots_len);
        self.dead_children = self.partial.saved_dead_children;
        self.parked_count = self.partial.saved_parked_count;
        self.staged_parked_count = self.partial.saved_staged_parked_count;
        self.exiting_count = self.partial.saved_exiting_count;
        self.adopted_parked = self.partial.saved_adopted_parked;
        self.prev_live = self.partial.saved_prev_live;
        self.visited_existing = self.partial.saved_visited_existing;
        if !self.partial.commit_gen_wrapped {
            self.commit_gen = self.partial.saved_commit_gen;
        }
        self.box_written_slots
            .truncate(self.partial.saved_box_written_len);
        for (word, prev_bits) in self.partial.box_written_undo.drain(..).rev() {
            self.box_written_slots[word] = prev_bits;
        }
        self.boxes_clean_since_apply = self.partial.saved_boxes_clean;
        {
            let saved_prev = self.partial.saved_prev_boxes_len.min(self.prev_boxes.get_mut().len());
            let saved_meta = self.partial.saved_meta_len.min(self.boxes.len());
            // Drop `PerformLayout` caches from a speculative solve before restoring boxes, so a
            // fallback solve cannot cache-hit a clean sibling with rolled-back descendant boxes.
            self.clear_prev_box_finals_from(saved_prev, saved_meta);
            let prev = self.prev_boxes.get_mut();
            for &(s, b) in prev[saved_prev..].iter().rev() {
                let idx = s as usize;
                if idx < saved_meta {
                    self.boxes[idx] = b;
                }
            }
            prev.truncate(saved_prev);
            self.prev_box_index.get_mut().clamp_len(saved_prev);
        }
        self.retired_boxes.get_mut().truncate(self.partial.saved_retired_boxes_len);
        *self.retired_boxes_sorted.get_mut() = self.partial.saved_retired_boxes_sorted;
        self.clear_cull_column_caches();
        self.clear_commit_dirty_slots();
        self.child_scratch.clear();
        self.partial.clear();
        self.phase = CommitPhase::BetweenCommits;
        self.debug_assert_soa_len();
    }
}
