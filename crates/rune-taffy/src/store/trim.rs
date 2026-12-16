//! Slot compaction, trim/rest memory reclamation, and storage accounting for [`LayoutStore`].

#![forbid(unsafe_code)]

use super::slot::reserve_quarter_octave;
use super::tables::{
    PtrSet, detailed_grid_info_bytes, hash_set_bytes, key_map_bytes, key_map_usable_cap,
    remap_key_map, shrink_key_map,
};
use super::*;

impl LayoutStore {
    fn drain_mutated_slots(&mut self) {
        for idx in self.mutated_slots.drain(..) {
            if let Some(s) = self.slots.get_mut(idx as usize) {
                s.child_len_and_flags &= !MUTATED_BIT;
            }
        }
    }

    /// Minimum dead slot count before interior-hole compaction triggers on trim/rest.
    const INTERIOR_COMPACT_MIN_DEAD: usize = 256;

    /// Whether `slots` carries interior free holes exceeding 25% of the live-bounded slot prefix
    /// (excluding any trailing `UNMOUNTED` suffix, with at least `256` interior dead slots).
    #[inline]
    fn has_interior_holes(&self, live: usize) -> bool {
        let trailing_dead = self
            .node_idx
            .iter()
            .rev()
            .take_while(|&&n| n == UNMOUNTED)
            .count();
        let effective_len = self.slots.len().saturating_sub(trailing_dead);
        let interior_dead = effective_len.saturating_sub(live);
        interior_dead >= Self::INTERIOR_COMPACT_MIN_DEAD
            && interior_dead.saturating_mul(4) > effective_len
    }

    /// Whether `slots` capacity exceeds the 2x live-node trim threshold (`(live * 2).max(64)`)
    /// or carries interior free holes exceeding 25% of the live-bounded slot prefix (with at
    /// least `256` interior dead slots).
    #[inline]
    pub fn needs_compact(&self) -> bool {
        if self.phase != CommitPhase::BetweenCommits {
            return false;
        }
        let live = self.live_count();
        self.slots.capacity() > live.saturating_mul(2).max(64) || self.has_interior_holes(live)
    }

    fn compact_slots_inner(
        &mut self,
        idle_rest: bool,
        cap: usize,
        root: Option<&mut SlotId>,
        mut remap: impl FnMut(u32, SlotId),
    ) {
        let Self {
            slots,
            node_idx,
            slot_keys,
            zero_key_slot,
            dense_by_key,
            dense_live,
            sparse_by_key,
            free,
            curr_children,
            mutated_slots,
            curr_live_slots,
            prev_live_slots,
            box_written_slots,
            boxes_clean_since_apply,
            cache_overflows,
            grid_infos,
            uniform_grids,
            resolved_insets,
            ..
        } = self;
        let mut remap_table = vec![UNMOUNTED; slots.len()];
        let mut new_slots = Vec::with_capacity(cap);
        let mut new_node_idx = Vec::with_capacity(cap);
        let mut new_slot_keys = Vec::with_capacity(cap);
        let mut new_live_slots = Vec::with_capacity(cap);
        let mut new_zero_key_slot = None;
        let new_dense_cap = new_slots.capacity().saturating_mul(2).max(256);
        let mut new_dense: Vec<u32> = Vec::new();
        let mut new_dense_live = 0usize;
        let mut new_sparse: KeyMap<u32> = KeyMap::default();
        let mut push_live = |key: u64, old_s: u32| {
            let old_idx = old_s as usize;
            let new_s = new_slots.len() as u32;
            remap_table[old_idx] = new_s;
            let mut slot = core::mem::replace(&mut slots[old_idx], RetainedSlot::empty());
            if idle_rest {
                slot.cache
                    .strip_overflow_measures(&mut slot.cache_overflow, cache_overflows);
            }
            let me = node_idx[old_idx];
            remap(me, SlotId(new_s));
            new_slots.push(slot);
            new_node_idx.push(me);
            new_slot_keys.push(key);
            new_live_slots.push(new_s);
            if key == 0 {
                new_zero_key_slot = Some(new_s);
            }
            if let Ok(k) = usize::try_from(key)
                && k < new_dense_cap
            {
                if k >= new_dense.len() {
                    let extra = (k + 1) - new_dense.len();
                    reserve_quarter_octave(&mut new_dense, extra);
                    new_dense.resize(k + 1, UNMOUNTED);
                }
                new_dense[k] = new_s;
                new_dense_live += 1;
            } else {
                new_sparse.insert(key, new_s);
            }
        };
        for (k, &old_s) in dense_by_key.iter().enumerate() {
            if old_s != UNMOUNTED {
                push_live(k as u64, old_s);
            }
        }
        for (key, old_s) in sparse_by_key.drain() {
            push_live(key, old_s);
        }
        if let Some(root) = root
            && let Some(&new_root) = remap_table.get(root.0 as usize)
            && new_root != UNMOUNTED
        {
            root.0 = new_root;
        }
        for c in curr_children.iter_mut() {
            *c = remap_table.get(*c as usize).copied().unwrap_or(UNMOUNTED);
        }
        mutated_slots.retain_mut(|old_s| {
            if let Some(&new_s) = remap_table.get(*old_s as usize)
                && new_s != UNMOUNTED
            {
                *old_s = new_s;
                true
            } else {
                false
            }
        });
        remap_key_map(grid_infos, &remap_table, idle_rest, 8);
        uniform_grids.clear();
        shrink_key_map(uniform_grids, idle_rest, 4);
        remap_key_map(resolved_insets, &remap_table, idle_rest, 8);
        for slot in &mut new_slots {
            if slot.cache_overflow != NO_OVERFLOW {
                slot.cache.remap_oof_candidates(
                    &mut slot.cache_overflow,
                    cache_overflows,
                    &remap_table,
                    UNMOUNTED,
                );
            }
        }
        cache_overflows.compact_handles(
            idle_rest,
            new_slots.iter_mut().map(|s| &mut s.cache_overflow),
        );
        *slots = new_slots;
        *node_idx = new_node_idx;
        *slot_keys = new_slot_keys;
        *curr_live_slots = new_live_slots;
        prev_live_slots.clear();
        *zero_key_slot = new_zero_key_slot;
        *dense_by_key = new_dense;
        *dense_live = new_dense_live;
        *sparse_by_key = new_sparse;
        if idle_rest || box_written_slots.iter().any(|&w| w != 0) {
            *boxes_clean_since_apply = false;
        }
        box_written_slots.clear();
        *free = Vec::new();
    }

    fn trim_auxiliary_buffers(&mut self, idle_rest: bool, already_remapped_aux: bool) {
        let dense_cap = self.dense_key_cap();
        if self.dense_by_key.len() > dense_cap {
            for (offset, &s) in self.dense_by_key[dense_cap..].iter().enumerate() {
                if s != UNMOUNTED {
                    self.sparse_by_key.insert((dense_cap + offset) as u64, s);
                    self.dense_live -= 1;
                }
            }
            self.dense_by_key.truncate(dense_cap);
        }
        shrink_key_map(&mut self.sparse_by_key, idle_rest, 64);
        while self.dense_by_key.last() == Some(&UNMOUNTED) {
            self.dense_by_key.pop();
        }
        if idle_rest {
            if self.dense_by_key.is_empty() {
                self.dense_by_key = Vec::new();
            } else if self.dense_by_key.capacity() > self.dense_by_key.len() {
                self.dense_by_key.shrink_to_fit();
            }
        } else {
            let dense_limit = self.dense_by_key.len().saturating_mul(2).max(256);
            if self.dense_by_key.capacity() > dense_limit {
                self.dense_by_key.shrink_to(dense_limit);
            }
        }
        if !already_remapped_aux {
            shrink_key_map(&mut self.grid_infos, idle_rest, 8);
            if idle_rest {
                self.uniform_grids.clear();
            }
            shrink_key_map(&mut self.uniform_grids, idle_rest, 4);
            shrink_key_map(&mut self.resolved_insets, idle_rest, 8);
            let Self {
                slots,
                dense_by_key,
                sparse_by_key,
                cache_overflows,
                ..
            } = self;
            if idle_rest {
                for &s in dense_by_key.iter() {
                    if s != UNMOUNTED {
                        let slot = &mut slots[s as usize];
                        slot.cache
                            .strip_overflow_measures(&mut slot.cache_overflow, cache_overflows);
                    }
                }
                for &s in sparse_by_key.values() {
                    let slot = &mut slots[s as usize];
                    slot.cache
                        .strip_overflow_measures(&mut slot.cache_overflow, cache_overflows);
                }
            }
            cache_overflows
                .compact_handles(idle_rest, slots.iter_mut().map(|s| &mut s.cache_overflow));
        }
        self.child_scratch.clear();
        self.dirty_child_positions.clear();
        if idle_rest {
            self.prev_children = Vec::new();
            self.prev_live_slots = Vec::new();
            self.child_scratch = Vec::new();
            self.commit_dirty_slots = Vec::new();
            self.dirty_child_positions = Vec::new();
            if self.curr_live_slots.is_empty() {
                self.curr_live_slots = Vec::new();
            } else if self.curr_live_slots.capacity() > self.curr_live_slots.len() {
                self.curr_live_slots.shrink_to_fit();
            }
            if self.mutated_slots.is_empty() {
                self.mutated_slots = Vec::new();
            } else if self.mutated_slots.capacity() > self.mutated_slots.len() {
                self.mutated_slots.shrink_to_fit();
            }
            if self.curr_children.is_empty() {
                self.curr_children = Vec::new();
            } else if self.curr_children.capacity() > self.curr_children.len() {
                self.curr_children.shrink_to_fit();
            }
            if self.free.is_empty() {
                self.free = Vec::new();
            } else if self.free.capacity() > self.free.len() {
                self.free.shrink_to_fit();
            }
            self.box_written_slots = Vec::new();
            self.boxes_clean_since_apply = false;
        } else {
            self.prev_children.clear();
            let prev_cap = self.curr_children.len().max(64);
            if self.prev_children.capacity() > prev_cap.saturating_mul(2) {
                self.prev_children.shrink_to(prev_cap);
            }
            self.prev_live_slots.clear();
            let live_cap = self.curr_live_slots.len().saturating_mul(2).max(64);
            if self.prev_live_slots.capacity() > live_cap {
                self.prev_live_slots.shrink_to(live_cap);
            }
            if self.curr_live_slots.capacity() > live_cap {
                self.curr_live_slots.shrink_to(live_cap);
            }
            let curr_cap = self.curr_children.len().saturating_mul(2).max(64);
            if self.curr_children.capacity() > curr_cap {
                self.curr_children.shrink_to(curr_cap);
            }
            if self.child_scratch.capacity() > 64 {
                self.child_scratch.shrink_to(64);
            }
            if self.commit_dirty_slots.capacity() > 64 {
                self.commit_dirty_slots.shrink_to(64);
            }
            if self.dirty_child_positions.capacity() > 64 {
                self.dirty_child_positions.shrink_to(64);
            }
            let mut_cap = self.mutated_slots.len().saturating_mul(2).max(64);
            if self.mutated_slots.capacity() > mut_cap {
                self.mutated_slots.shrink_to(mut_cap);
            }
            let free_cap = self.free.len().saturating_mul(2).max(32);
            if self.free.capacity() > free_cap {
                self.free.shrink_to(free_cap);
            }
            let bits_cap = self.slots.len().div_ceil(64).saturating_mul(2).max(16);
            if self.box_written_slots.capacity() > bits_cap {
                if self.box_written_slots.iter().any(|&w| w != 0) {
                    self.boxes_clean_since_apply = false;
                }
                self.box_written_slots.clear();
                self.box_written_slots.shrink_to(bits_cap);
            }
        }
        self.scratch.trim(idle_rest);
    }

    /// Shrinks storage when live occupancy drops below 25% of capacity.
    #[inline]
    pub fn compact_if_sparse(&mut self, remap: impl FnMut(u32, SlotId)) {
        let mut dummy = SlotId(UNMOUNTED);
        self.compact_with_root(&mut dummy, remap);
    }

    pub(super) fn compact_with_root(&mut self, root: &mut SlotId, remap: impl FnMut(u32, SlotId)) {
        self.drain_mutated_slots();
        let live = self.live_count();
        if self.slots.capacity() <= 64 || live.saturating_mul(4) > self.slots.capacity() {
            return;
        }
        let cap = live.saturating_mul(2).max(32);
        self.compact_slots_inner(false, cap, Some(root), remap);
        self.sparse_by_key.shrink_to(cap);
        self.curr_children.shrink_to(cap);
        self.prev_children = Vec::with_capacity(cap);
        self.prev_live_slots = Vec::with_capacity(cap);
        self.child_scratch.shrink_to(64);
    }

    /// Trims oversized slot, hash-table, child-arena, solver-scratch, and overflow-slab capacity
    /// between commits.
    pub fn trim(
        &mut self,
        idle_rest: bool,
        root: Option<&mut SlotId>,
        remap: impl FnMut(u32, SlotId),
    ) {
        debug_assert_eq!(
            self.phase,
            CommitPhase::BetweenCommits,
            "LayoutStore::trim must be called between flatten passes"
        );
        if self.phase != CommitPhase::BetweenCommits {
            return;
        }
        let live = self.live_count();
        if live == 0 {
            self.mutated_slots.clear();
            self.commit_dirty_slots.clear();
            self.dirty_child_positions.clear();
            self.uniform_grids.clear();
            self.curr_live_slots.clear();
            self.prev_live_slots.clear();
            self.zero_key_slot = None;
            self.dense_live = 0;
            if idle_rest {
                self.slots = Vec::new();
                self.node_idx = Vec::new();
                self.slot_keys = Vec::new();
                self.dense_by_key = Vec::new();
                self.free = Vec::new();
                if self.seen_styles_scratch.get_mut().capacity() > 0 {
                    *self.seen_styles_scratch.get_mut() = PtrSet::default();
                }
            } else {
                self.slots.clear();
                self.node_idx.clear();
                self.slot_keys.clear();
                self.dense_by_key.clear();
                self.free.clear();
                if self.slots.capacity() > 64 {
                    self.slots.shrink_to(64);
                }
                if self.node_idx.capacity() > 64 {
                    self.node_idx.shrink_to(64);
                }
                if self.slot_keys.capacity() > 64 {
                    self.slot_keys.shrink_to(64);
                }
                if self.dense_by_key.capacity() > 256 {
                    self.dense_by_key.shrink_to(256);
                }
            }
            self.curr_children.clear();
            self.trim_auxiliary_buffers(idle_rest, false);
            return;
        }
        let slot_limit = live.saturating_mul(2).max(64);
        let compacted = if self.slots.capacity() > slot_limit || self.has_interior_holes(live) {
            let cap = if idle_rest {
                live
            } else {
                live.saturating_add(live / 4).max(32)
            };
            self.compact_slots_inner(idle_rest, cap, root, remap);
            true
        } else {
            self.trim_slots_in_place(idle_rest);
            false
        };
        self.trim_auxiliary_buffers(idle_rest, compacted);
    }

    fn trim_slots_in_place(&mut self, idle_rest: bool) {
        let prev_len = self.slots.len();
        let dead = self
            .node_idx
            .iter()
            .rev()
            .take_while(|&&n| n == UNMOUNTED)
            .count();
        if dead > 0 {
            self.node_idx.truncate(self.node_idx.len() - dead);
            self.slot_keys
                .truncate(self.slot_keys.len().saturating_sub(dead));
            self.slots.truncate(prev_len.saturating_sub(dead));
        }
        let new_len = self.slots.len();
        if new_len < prev_len {
            self.free.retain(|&s| (s as usize) < new_len);
            self.mutated_slots.retain(|&s| (s as usize) < new_len);
        }
        if idle_rest {
            if self.slots.capacity() > new_len {
                self.slots.shrink_to_fit();
            }
            if self.node_idx.capacity() > new_len {
                self.node_idx.shrink_to_fit();
            }
            if self.slot_keys.capacity() > new_len {
                self.slot_keys.shrink_to_fit();
            }
        } else {
            let cap = new_len.saturating_mul(2).max(64);
            if self.slots.capacity() > cap {
                self.slots.shrink_to(cap);
            }
            if self.node_idx.capacity() > cap {
                self.node_idx.shrink_to(cap);
            }
            if self.slot_keys.capacity() > cap {
                self.slot_keys.shrink_to(cap);
            }
        }
    }

    /// Trims auxiliary tables, trailing dead slots, solver scratch arenas, and (when `idle_rest`)
    /// measure-only overflow entries and double-buffered child arenas between commits without
    /// renumbering any live `SlotId` or clearing live `MUTATED_BIT` flags.
    pub fn trim_in_place(&mut self, idle_rest: bool) {
        debug_assert_eq!(
            self.phase,
            CommitPhase::BetweenCommits,
            "LayoutStore::trim_in_place must be called between flatten passes"
        );
        if self.phase != CommitPhase::BetweenCommits {
            return;
        }
        if self.live_count() == 0 {
            self.trim(idle_rest, None, |_, _| {});
            return;
        }
        self.trim_slots_in_place(idle_rest);
        self.trim_auxiliary_buffers(idle_rest, false);
    }

    pub fn storage_stats(&self) -> StorageStats {
        let slot_capacity = self.slots.capacity();
        let bytes_per_slot = core::mem::size_of::<RetainedSlot>()
            + core::mem::size_of::<u32>()
            + core::mem::size_of::<u64>();
        let inline_buffer_bytes = slot_capacity * core::mem::size_of::<RetainedSlot>()
            + self.node_idx.capacity() * core::mem::size_of::<u32>()
            + (self.slot_keys.capacity() + self.box_written_slots.capacity())
                * core::mem::size_of::<u64>()
            + (self.prev_children.capacity()
                + self.curr_children.capacity()
                + self.child_scratch.capacity()
                + self.commit_dirty_slots.capacity()
                + self.dirty_child_positions.capacity()
                + self.mutated_slots.capacity()
                + self.curr_live_slots.capacity()
                + self.prev_live_slots.capacity()
                + self.free.capacity()
                + self.dense_by_key.capacity())
                * core::mem::size_of::<u32>()
            + key_map_bytes(&self.sparse_by_key);
        let mut cold_style_bytes = 0usize;
        let mut stack_seen = [0usize; 32];
        let mut stack_len = 0usize;
        let mut spilled: Option<core::cell::RefMut<'_, PtrSet>> = None;
        {
            let mut mark_seen = |ptr: usize| -> bool {
                if let Some(set) = spilled.as_mut() {
                    return set.insert(ptr);
                }
                if stack_seen[..stack_len].contains(&ptr) {
                    return false;
                }
                if stack_len < stack_seen.len() {
                    stack_seen[stack_len] = ptr;
                    stack_len += 1;
                    return true;
                }
                let mut set = self.seen_styles_scratch.borrow_mut();
                set.clear();
                set.reserve(stack_len + 1);
                for &prev in &stack_seen[..stack_len] {
                    set.insert(prev);
                }
                let inserted = set.insert(ptr);
                spilled = Some(set);
                inserted
            };
            for &s in self.dense_by_key.iter() {
                if s != UNMOUNTED {
                    let slot = &self.slots[s as usize];
                    cold_style_bytes += slot.style.heap_bytes_dedup_with(&mut mark_seen);
                }
            }
            for &s in self.sparse_by_key.values() {
                let slot = &self.slots[s as usize];
                cold_style_bytes += slot.style.heap_bytes_dedup_with(&mut mark_seen);
            }
        }
        let seen_scratch_bytes = if let Some(mut set) = spilled {
            let keep = set.len();
            set.clear();
            if set.capacity() > key_map_usable_cap(keep) {
                set.shrink_to(keep);
            }
            hash_set_bytes(&set)
        } else {
            let mut set = self.seen_styles_scratch.borrow_mut();
            if set.capacity() > 0 {
                *set = PtrSet::default();
            }
            0
        };
        let cold_cache_bytes = self.cache_overflows.heap_bytes();
        let grid_payload_bytes: usize = self
            .grid_infos
            .values()
            .map(|detail| match detail {
                DetailedLayoutInfo::Grid(info) => detailed_grid_info_bytes(info),
                DetailedLayoutInfo::None => 0,
            })
            .sum();
        let uniform_grid_payload_bytes: usize = self
            .uniform_grids
            .values()
            .map(UniformGridCache::heap_bytes)
            .sum();
        let cold_aux_bytes = key_map_bytes(&self.grid_infos)
            + grid_payload_bytes
            + key_map_bytes(&self.uniform_grids)
            + uniform_grid_payload_bytes
            + key_map_bytes(&self.resolved_insets)
            + seen_scratch_bytes;
        StorageStats {
            live_nodes: self.live_count(),
            slot_capacity,
            sparse_capacity: self.sparse_by_key.capacity(),
            bytes_per_slot,
            inline_buffer_bytes,
            child_heap_bytes: 0,
            cold_style_bytes,
            cold_cache_bytes,
            cold_aux_bytes,
            total_retained_bytes: inline_buffer_bytes
                + cold_style_bytes
                + cold_cache_bytes
                + cold_aux_bytes,
        }
    }
}
