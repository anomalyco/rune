//! Slot compaction, trim/rest memory reclamation, and storage accounting for [`LayoutStore`].

use core::mem::size_of;

use crate::cache::{CompactCache, NO_OVERFLOW};
use crate::style::LayoutStyle;
use crate::types::DetailedLayoutInfo;

use super::slot::{
    ANCESTORS_STALE_BIT, BoxLayout, MUTATED_BIT, SlotId, SlotMeta, reserve_quarter_octave,
};
use super::tables::{
    KeyMap, PtrSet, detailed_grid_info_bytes, hash_set_bytes, key_map_bytes, key_map_usable_cap,
    remap_key_map, shrink_key_map,
};
use super::uniform::UniformGridCache;
use super::{CommitPhase, LayoutStore, StorageStats, UNMOUNTED};

#[inline]
pub(super) fn shrink_vec<T>(v: &mut Vec<T>, idle_rest: bool, cap: usize) {
    if idle_rest {
        if v.is_empty() {
            if v.capacity() > 0 { *v = Vec::new(); }
        } else if v.capacity() > v.len() {
            v.shrink_to_fit();
        }
    } else if v.capacity() > cap {
        v.shrink_to(cap);
    }
}

impl LayoutStore {
    const INTERIOR_COMPACT_MIN_DEAD: usize = 256;

    fn drain_mutated_slots(&mut self) {
        for idx in self.mutated_slots.drain(..) {
            if let Some(m) = self.meta.get_mut(idx as usize) {
                m.len_and_flags &= !(MUTATED_BIT | ANCESTORS_STALE_BIT);
            }
        }
        self.committed_free_len = self.free.len();
        self.reclaim_floor = None;
    }

    #[inline]
    fn has_interior_holes(&self, live: usize) -> bool {
        let trailing_dead = self.node_idx.iter().rev().take_while(|&&n| n == UNMOUNTED).count();
        let effective_len = self.meta.len().saturating_sub(trailing_dead);
        let interior_dead = effective_len.saturating_sub(live);
        interior_dead >= Self::INTERIOR_COMPACT_MIN_DEAD
            && interior_dead.saturating_mul(4) > effective_len
    }

    /// Active-commit compaction predicate (`> 3× live` capacity) so back-to-back tab switches
    /// (`live_old + live_new` coexisting during flatten plus `reserve_quarter_octave` slack)
    /// reuse freed slots via `self.free` instead of compacting and regrowing every commit.
    #[inline]
    pub fn needs_compact(&self) -> bool {
        if self.phase != CommitPhase::BetweenCommits {
            return false;
        }
        let live = self.live_count();
        self.meta.capacity() > live.saturating_mul(3).max(64)
    }

    /// Stricter idle-rest compaction predicate (`> 2× live` capacity or `> 25%` interior dead
    /// slots with at least 256 dead slots) so quiescent memory stays tight.
    #[inline]
    pub fn needs_compact_at_rest(&self) -> bool {
        if self.phase != CommitPhase::BetweenCommits {
            return false;
        }
        let live = self.live_count();
        self.meta.capacity() > live.saturating_mul(2).max(64) || self.has_interior_holes(live)
    }

    fn compact_slots_inner(
        &mut self,
        idle_rest: bool,
        cap: usize,
        root: Option<&mut SlotId>,
        mut remap: impl FnMut(u32, SlotId),
    ) {
        if self.dead_children > 0 {
            self.compact_children_arena();
        }
        let had_uncommitted_free =
            self.free.len() > self.committed_free_len || self.reclaim_floor.is_some();
        let old_len = self.meta.len();
        let mut remap_table = vec![UNMOUNTED; old_len];
        let mut new_meta = Vec::with_capacity(cap);
        let mut new_styles = Vec::with_capacity(cap);
        let mut new_caches = Vec::with_capacity(cap);
        let mut new_boxes = Vec::with_capacity(cap);
        let mut new_hashes = Vec::with_capacity(cap);
        let mut new_ov = Vec::with_capacity(cap);
        let mut new_born = Vec::with_capacity(cap);
        let mut new_node_idx = Vec::with_capacity(cap);
        let mut new_slot_keys = Vec::with_capacity(cap);
        let mut new_parents = Vec::with_capacity(cap);
        let mut new_live_slots = Vec::with_capacity(cap);
        let mut new_zero_key_slot = None;
        let new_dense_cap = new_meta.capacity().saturating_mul(2).max(256);
        let mut new_dense: Vec<u32> = Vec::new();
        let mut new_dense_live = 0usize;
        let mut new_sparse: KeyMap<u32> = KeyMap::default();

        let mut push_live = |key: u64, old_s: u32, store: &mut Self| {
            let oi = old_s as usize;
            let new_s = new_meta.len() as u32;
            remap_table[oi] = new_s;
            let mut cache = store.caches[oi];
            let mut ov = store.cache_overflow[oi];
            if idle_rest {
                cache.strip_overflow_measures(&mut ov, &mut store.cache_overflows);
            }
            let me = store.node_idx[oi];
            remap(me, SlotId(new_s));
            let mut meta = store.meta[oi];
            if had_uncommitted_free && !meta.has_mutated() {
                meta.len_and_flags |= MUTATED_BIT;
                store.mutated_slots.push(old_s);
            }
            new_meta.push(meta);
            new_styles.push(core::mem::take(&mut store.styles[oi]));
            new_caches.push(cache);
            new_boxes.push(store.boxes[oi]);
            new_hashes.push(store.leaf_hashes[oi]);
            new_ov.push(ov);
            new_born.push(store.born_commit[oi]);
            new_node_idx.push(me);
            new_slot_keys.push(key);
            new_parents.push(store.parents[oi]);
            new_live_slots.push(new_s);
            if key == 0 {
                new_zero_key_slot = Some(new_s);
            }
            if let Ok(k) = usize::try_from(key) && k < new_dense_cap {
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

        let old_dense = core::mem::take(&mut self.dense_by_key);
        let mut old_sparse = core::mem::take(&mut self.sparse_by_key);
        for (k, old_s) in old_dense.into_iter().enumerate() {
            if old_s != UNMOUNTED {
                push_live(k as u64, old_s, self);
            }
        }
        for (key, old_s) in old_sparse.drain() {
            push_live(key, old_s, self);
        }
        if let Some(root) = root
            && let Some(&new_root) = remap_table.get(root.0 as usize)
            && new_root != UNMOUNTED
        {
            root.0 = new_root;
        }
        for c in &mut self.curr_children {
            *c = remap_table.get(*c as usize).copied().unwrap_or(UNMOUNTED);
        }
        for p in &mut new_parents {
            if *p != UNMOUNTED {
                *p = remap_table.get(*p as usize).copied().unwrap_or(UNMOUNTED);
            }
        }
        self.mutated_slots.retain_mut(|old_s| {
            if let Some(&new_s) = remap_table.get(*old_s as usize) && new_s != UNMOUNTED {
                *old_s = new_s;
                true
            } else {
                false
            }
        });
        remap_key_map(&mut self.grid_infos, &remap_table, idle_rest, 8);
        self.uniform_grids.clear();
        shrink_key_map(&mut self.uniform_grids, idle_rest, 4);
        for (cache, ov) in new_caches.iter_mut().zip(new_ov.iter_mut()) {
            if *ov != NO_OVERFLOW {
                cache.remap_oof_candidates(ov, &mut self.cache_overflows, &remap_table, UNMOUNTED);
            }
        }
        self.cache_overflows.compact_handles(idle_rest, new_ov.iter_mut());
        self.meta = new_meta;
        self.styles = new_styles;
        self.caches = new_caches;
        self.boxes = new_boxes;
        self.leaf_hashes = new_hashes;
        self.cache_overflow = new_ov;
        self.born_commit = new_born;
        self.node_idx = new_node_idx;
        self.slot_keys = new_slot_keys;
        self.parents = new_parents;
        self.curr_live_slots = new_live_slots;
        self.prev_live_slots.clear();
        self.zero_key_slot = new_zero_key_slot;
        self.dense_by_key = new_dense;
        self.dense_live = new_dense_live;
        self.sparse_by_key = new_sparse;
        if idle_rest || self.box_written_slots.iter().any(|&w| w != 0) {
            self.boxes_clean_since_apply = false;
        }
        self.box_written_slots.clear();
        if had_uncommitted_free {
            self.reclaim_floor = Some(0);
        }
        self.committed_free_len = 0;
        self.free = Vec::new();
    }

    fn trim_soa_vecs(&mut self, idle_rest: bool, cap: usize) {
        shrink_vec(&mut self.meta, idle_rest, cap);
        shrink_vec(&mut self.styles, idle_rest, cap);
        shrink_vec(&mut self.caches, idle_rest, cap);
        shrink_vec(&mut self.boxes, idle_rest, cap);
        shrink_vec(&mut self.leaf_hashes, idle_rest, cap);
        shrink_vec(&mut self.cache_overflow, idle_rest, cap);
        shrink_vec(&mut self.born_commit, idle_rest, cap);
        shrink_vec(&mut self.node_idx, idle_rest, cap);
        shrink_vec(&mut self.slot_keys, idle_rest, cap);
        shrink_vec(&mut self.parents, idle_rest, cap);
    }

    fn trim_auxiliary_buffers(&mut self, idle_rest: bool, already_remapped: bool) {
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
        let dense_limit = self.dense_by_key.len().saturating_mul(2).max(256);
        shrink_vec(&mut self.dense_by_key, idle_rest, dense_limit);

        if !already_remapped {
            shrink_key_map(&mut self.grid_infos, idle_rest, 8);
            if idle_rest {
                self.uniform_grids.clear();
            }
            shrink_key_map(&mut self.uniform_grids, idle_rest, 4);
            if idle_rest {
                let Self { caches, cache_overflow, dense_by_key, sparse_by_key, cache_overflows, .. } = self;
                for &s in dense_by_key.iter().filter(|&&s| s != UNMOUNTED) {
                    let i = s as usize;
                    caches[i].strip_overflow_measures(&mut cache_overflow[i], cache_overflows);
                }
                for &s in sparse_by_key.values() {
                    let i = s as usize;
                    caches[i].strip_overflow_measures(&mut cache_overflow[i], cache_overflows);
                }
            }
            self.cache_overflows.compact_handles(idle_rest, self.cache_overflow.iter_mut());
        }

        self.child_scratch.clear();
        self.dirty_child_positions.clear();
        let live = self.live_count();
        if !already_remapped && self.dead_children > self.curr_children.len() / 2 {
            self.compact_children_arena();
        } else if self.curr_live_slots.len() > live.saturating_mul(2).saturating_add(64) {
            self.rebuild_curr_live_slots();
        }
        self.prev_children.clear();
        self.prev_live_slots.clear();
        self.partial.trim(idle_rest);
        if idle_rest {
            self.commit_dirty_slots = Vec::new();
            self.oof_only_slots = Vec::new();
            self.box_written_slots = Vec::new();
            self.boxes_clean_since_apply = false;
        }
        let prev_cap = self.curr_children.len().max(64).saturating_mul(2);
        let live_cap = self.curr_live_slots.len().saturating_mul(2).max(64);
        let curr_cap = self.curr_children.len().saturating_mul(2).max(64);
        let mut_cap = self.mutated_slots.len().saturating_mul(2).max(64);
        let free_cap = self.free.len().saturating_mul(2).max(32);
        shrink_vec(&mut self.prev_children, idle_rest, prev_cap);
        shrink_vec(&mut self.prev_live_slots, idle_rest, live_cap);
        shrink_vec(&mut self.curr_live_slots, idle_rest, live_cap);
        shrink_vec(&mut self.curr_children, idle_rest, curr_cap);
        shrink_vec(&mut self.child_scratch, idle_rest, 64);
        shrink_vec(&mut self.commit_dirty_slots, idle_rest, 64);
        shrink_vec(&mut self.oof_only_slots, idle_rest, 64);
        shrink_vec(&mut self.dirty_child_positions, idle_rest, 64);
        shrink_vec(&mut self.mutated_slots, idle_rest, mut_cap);
        shrink_vec(&mut self.free, idle_rest, free_cap);
        if !idle_rest {
            let bits_cap = self.meta.len().div_ceil(64).saturating_mul(2).max(16);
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

    #[inline]
    pub fn compact_if_sparse(&mut self, remap: impl FnMut(u32, SlotId)) {
        let mut dummy = SlotId(UNMOUNTED);
        self.compact_with_root(&mut dummy, remap);
    }

    pub(super) fn compact_with_root(&mut self, root: &mut SlotId, remap: impl FnMut(u32, SlotId)) {
        self.drain_mutated_slots();
        let live = self.live_count();
        if self.meta.capacity() <= 64 || live.saturating_mul(4) > self.meta.capacity() {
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

    pub fn trim(
        &mut self,
        idle_rest: bool,
        root: Option<&mut SlotId>,
        remap: impl FnMut(u32, SlotId),
    ) {
        if self.phase != CommitPhase::BetweenCommits {
            return;
        }
        let live = self.live_count();
        if live == 0 {
            if self.free.len() > self.committed_free_len {
                self.reclaim_floor = Some(0);
            }
            self.committed_free_len = 0;
            self.meta.clear();
            self.styles.clear();
            self.caches.clear();
            self.boxes.clear();
            self.leaf_hashes.clear();
            self.cache_overflow.clear();
            self.born_commit.clear();
            self.node_idx.clear();
            self.slot_keys.clear();
            self.parents.clear();
            self.dense_by_key.clear();
            self.free.clear();
            self.mutated_slots.clear();
            self.commit_dirty_slots.clear();
            self.oof_only_slots.clear();
            self.dirty_child_positions.clear();
            self.uniform_grids.clear();
            self.curr_live_slots.clear();
            self.prev_live_slots.clear();
            self.curr_children.clear();
            self.dead_children = 0;
            self.partial.clear();
            self.zero_key_slot = None;
            self.dense_live = 0;
            self.trim_soa_vecs(idle_rest, 64);
            if idle_rest && self.seen_styles_scratch.get_mut().capacity() > 0 {
                *self.seen_styles_scratch.get_mut() = PtrSet::default();
            }
            self.trim_auxiliary_buffers(idle_rest, false);
            return;
        }
        let should_compact = if idle_rest {
            self.needs_compact_at_rest()
        } else {
            self.needs_compact()
        };
        let compacted = if should_compact {
            let cap = if idle_rest { live } else { live.saturating_add(live / 4).max(32) };
            self.compact_slots_inner(idle_rest, cap, root, remap);
            true
        } else {
            self.trim_slots_in_place(idle_rest);
            false
        };
        self.trim_auxiliary_buffers(idle_rest, compacted);
    }

    fn rebuild_curr_live_slots(&mut self) {
        self.curr_live_slots.clear();
        self.curr_live_slots.reserve(self.live_count());
        for &s in self.dense_by_key.iter().filter(|&&s| s != UNMOUNTED) {
            self.curr_live_slots.push(s);
        }
        for &s in self.sparse_by_key.values() {
            self.curr_live_slots.push(s);
        }
    }

    pub(super) fn compact_children_arena(&mut self) {
        self.prev_children.clear();
        let live_children = self.curr_children.len().saturating_sub(self.dead_children);
        self.prev_children.reserve(live_children);
        let Self {
            meta,
            curr_children,
            prev_children,
            dense_by_key,
            sparse_by_key,
            ..
        } = self;
        let mut copy_slot = |s: u32| {
            let idx = s as usize;
            let len = meta[idx].child_len() as usize;
            let new_start = prev_children.len() as u32;
            if len > 0 {
                let old_start = meta[idx].child_start as usize;
                reserve_quarter_octave(prev_children, len);
                prev_children.extend_from_slice(&curr_children[old_start..old_start + len]);
            }
            meta[idx].child_start = new_start;
        };
        for &s in dense_by_key.iter().filter(|&&s| s != UNMOUNTED) {
            copy_slot(s);
        }
        for &s in sparse_by_key.values() {
            copy_slot(s);
        }
        core::mem::swap(&mut self.prev_children, &mut self.curr_children);
        self.prev_children.clear();
        self.dead_children = 0;
        let live = self.live_count();
        if self.curr_live_slots.len() > live.saturating_mul(2).saturating_add(64) {
            self.rebuild_curr_live_slots();
        }
    }

    fn trim_slots_in_place(&mut self, idle_rest: bool) {
        let prev_len = self.meta.len();
        let dead = self.node_idx.iter().rev().take_while(|&&n| n == UNMOUNTED).count();
        if dead > 0 {
            let n = prev_len - dead;
            self.meta.truncate(n);
            self.styles.truncate(n);
            self.caches.truncate(n);
            self.boxes.truncate(n);
            self.leaf_hashes.truncate(n);
            self.cache_overflow.truncate(n);
            self.born_commit.truncate(n);
            self.node_idx.truncate(n);
            self.slot_keys.truncate(n);
            self.parents.truncate(n);
            let committed_len = self.committed_free_len.min(self.free.len());
            let mut kept_committed = 0usize;
            let mut idx = 0usize;
            let mut dropped_floor = self.reclaim_floor;
            self.free.retain(|&s| {
                let is_committed = idx < committed_len;
                idx += 1;
                if (s as usize) < n {
                    if is_committed {
                        kept_committed += 1;
                    }
                    true
                } else {
                    if !is_committed {
                        dropped_floor = Some(dropped_floor.map_or(s, |f| f.min(s)));
                    }
                    false
                }
            });
            self.committed_free_len = kept_committed;
            self.reclaim_floor = dropped_floor;
            self.mutated_slots.retain(|&s| (s as usize) < n);
            self.curr_live_slots.retain(|&s| (s as usize) < n);
        }
        let cap = self.meta.len().saturating_mul(2).max(64);
        self.trim_soa_vecs(idle_rest, cap);
    }

    pub fn trim_in_place(&mut self, idle_rest: bool) {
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
        let slot_capacity = self.meta.capacity();
        let bytes_per_slot = size_of::<SlotMeta>()
            + size_of::<LayoutStyle>()
            + size_of::<CompactCache>()
            + size_of::<BoxLayout>()
            + size_of::<u64>() * 2
            + size_of::<u32>() * 4;
        let inline_buffer_bytes = self.meta.capacity() * size_of::<SlotMeta>()
            + self.styles.capacity() * size_of::<LayoutStyle>()
            + self.caches.capacity() * size_of::<CompactCache>()
            + self.boxes.capacity() * size_of::<BoxLayout>()
            + (self.leaf_hashes.capacity()
                + self.slot_keys.capacity()
                + self.box_written_slots.capacity())
                * size_of::<u64>()
            + (self.cache_overflow.capacity()
                + self.born_commit.capacity()
                + self.node_idx.capacity()
                + self.parents.capacity()
                + self.prev_children.capacity()
                + self.curr_children.capacity()
                + self.child_scratch.capacity()
                + self.commit_dirty_slots.capacity()
                + self.oof_only_slots.capacity()
                + self.dirty_child_positions.capacity()
                + self.mutated_slots.capacity()
                + self.curr_live_slots.capacity()
                + self.prev_live_slots.capacity()
                + self.free.capacity()
                + self.dense_by_key.capacity())
                * size_of::<u32>()
            + key_map_bytes(&self.sparse_by_key)
            + self.partial.heap_bytes();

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
            for &s in self.dense_by_key.iter().filter(|&&s| s != UNMOUNTED) {
                cold_style_bytes += self.styles[s as usize].heap_bytes_dedup_with(&mut mark_seen);
            }
            for &s in self.sparse_by_key.values() {
                cold_style_bytes += self.styles[s as usize].heap_bytes_dedup_with(&mut mark_seen);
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
        let grid_payload: usize = self
            .grid_infos
            .values()
            .map(|d| match d {
                DetailedLayoutInfo::Grid(info) => detailed_grid_info_bytes(info),
                DetailedLayoutInfo::None => 0,
            })
            .sum();
        let ug_payload: usize = self.uniform_grids.values().map(UniformGridCache::heap_bytes).sum();
        let scratch_bytes = self.scratch.heap_bytes();
        let cold_aux_bytes = key_map_bytes(&self.grid_infos)
            + grid_payload
            + key_map_bytes(&self.uniform_grids)
            + ug_payload
            + seen_scratch_bytes
            + scratch_bytes;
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