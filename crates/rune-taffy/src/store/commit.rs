//! Flatten-pass reconciliation for [`LayoutStore`]: commit begin/end, post-order `sync_node`,
//! memoized slot reuse and rekeying, and unvisited-slot recycling.

#![forbid(unsafe_code)]

use super::slot::{CHILD_LEN_MASK, HAS_CTX_BIT, INSET_MODE_MASK};
use super::*;
use crate::cache::CompactCache;

#[inline]
fn apply_parked_inset(
    slot_id: u32,
    style: &CompactStyle,
    prev_mode: u32,
    inset: [f32; 4],
    resolved_insets: &mut KeyMap<[f32; 4]>,
) -> u32 {
    let inset_bits = inset.map(f32::to_bits);
    if inset_bits == [0; 4] {
        if prev_mode == INSET_SIDE {
            resolved_insets.remove(&(slot_id as u64));
        }
        INSET_ZERO
    } else if style
        .inline_length_padding()
        .is_some_and(|p| p.map(f32::to_bits) == inset_bits)
    {
        if prev_mode == INSET_SIDE {
            resolved_insets.remove(&(slot_id as u64));
        }
        INSET_INLINE_PAD
    } else {
        resolved_insets.insert(slot_id as u64, inset);
        INSET_SIDE
    }
}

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

impl LayoutStore {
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
        let ok = self.slot_owns_key(key, slot)
            && self.node_idx.get(idx).copied() == Some(UNMOUNTED)
            && self.slots.get(idx).is_some_and(|s| !s.has_mutated());
        debug_assert_eq!(
            ok,
            self.by_key.get(&key) == Some(&slot.0)
                && self.node_idx.get(idx).copied() == Some(UNMOUNTED)
                && self.slots.get(idx).is_some_and(|s| !s.has_mutated())
        );
        ok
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
            self.slot_keys[slot.0 as usize] = 0;
            if old_key == 0 {
                self.zero_key_slot = None;
            }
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
                self.slot_keys[stale as usize] = 0;
                if new_key == 0 {
                    self.zero_key_slot = None;
                }
                self.free.push(stale);
                self.prev_live = self.prev_live.saturating_sub(1);
            }
            self.by_key.insert(new_key, slot.0);
            self.slot_keys[slot.0 as usize] = new_key;
            if new_key == 0 {
                self.zero_key_slot = Some(slot.0);
            }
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
            debug_assert!(self.slot_owns_key(key, SlotId(s)));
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
                self.slot_keys[idx] = key;
                free_s
            } else {
                let s = self.slots.len() as u32;
                self.slots.push(new_slot);
                self.node_idx.push(node_idx);
                self.slot_keys.push(key);
                s
            };
            if let Some(m) = measure {
                self.measures.insert(s as u64, m);
            }
            self.mutated_slots.push(s);
            self.by_key.insert(key, s);
            if key == 0 {
                self.zero_key_slot = Some(s);
            }
            self.mark_box_written(s as usize);
            (SlotId(s), true)
        }
    }

    /// Reconciles one node of a parked subtree in post-order after its children have pushed onto
    /// `child_scratch[child_mark..]`, restoring `warm`'s `CompactCache`, `box_rect`, and `inset`
    /// when `!children_dirty`.
    #[allow(clippy::too_many_arguments)]
    fn splice_parked_node(
        &mut self,
        key: u64,
        node_idx: u32,
        style: CompactStyle,
        measure: Option<u64>,
        warm: Option<&ParkedSlotLayout>,
        child_mark: usize,
        children_dirty: bool,
    ) -> (SlotId, bool) {
        let new_kids = &self.child_scratch[child_mark..];
        let child_start = self.curr_children.len() as u32;
        let child_len = new_kids.len() as u32;
        debug_assert!(child_len <= CHILD_LEN_MASK);
        self.curr_children.extend_from_slice(new_kids);

        if let Some(&s) = self.by_key.get(&key) {
            debug_assert!(self.slot_owns_key(key, SlotId(s)));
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
            if !self.grid_infos.is_empty()
                && (slot.style.display() != Display::Grid || child_len == 0)
            {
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
                        let changed = *old_m != new_m;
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
            let mut inset_bits = slot.child_len_and_flags & INSET_MODE_MASK;
            let dirty = if let Some(w) = warm.filter(|_| !children_dirty && !w.cache.is_empty()) {
                // Always overwrite the slot's cache, box_rect, and inset from the parked snapshot
                // so an intervening view that reused this key under different parent padding/gaps
                // cannot leave stale child geometry beneath a warm parked parent cache.
                if slot.cache_overflow != NO_OVERFLOW {
                    self.cache_overflows.release(&mut slot.cache_overflow);
                }
                if !self.grid_infos.is_empty() {
                    self.grid_infos.remove(&(s as u64));
                }
                slot.cache = w.cache;
                slot.box_rect = w.box_rect;
                inset_bits = apply_parked_inset(
                    s,
                    &slot.style,
                    slot.inset_mode(),
                    w.inset,
                    &mut self.resolved_insets,
                );
                false
            } else {
                slot.cache
                    .clear(&mut slot.cache_overflow, &mut self.cache_overflows);
                true
            };
            slot.child_len_and_flags = child_len
                | inset_bits
                | if has_measure { HAS_CTX_BIT } else { 0 }
                | if now_mutated { MUTATED_BIT } else { 0 };
            if now_mutated && !was_mutated {
                self.mutated_slots.push(s);
            }
            self.mark_box_written(idx);
            self.child_scratch.truncate(child_mark);
            (SlotId(s), dirty)
        } else {
            self.child_scratch.truncate(child_mark);
            let (cache, box_rect, dirty) = match warm {
                Some(w) => {
                    let c = if children_dirty {
                        CompactCache::new()
                    } else {
                        w.cache
                    };
                    (c, w.box_rect, children_dirty || c.is_empty())
                }
                None => (CompactCache::new(), [0.0; 4], true),
            };
            let s = if let Some(free_s) = self.free.pop() {
                free_s
            } else {
                let s = self.slots.len() as u32;
                self.slots.push(RetainedSlot::empty());
                self.node_idx.push(UNMOUNTED);
                self.slot_keys.push(0);
                s
            };
            let inset_mode = match warm {
                Some(w) => {
                    apply_parked_inset(s, &style, INSET_ZERO, w.inset, &mut self.resolved_insets)
                }
                None => INSET_ZERO,
            };
            let idx = s as usize;
            self.slots[idx] = RetainedSlot {
                style,
                cache,
                box_rect,
                child_start,
                child_len_and_flags: child_len
                    | inset_mode
                    | if measure.is_some() { HAS_CTX_BIT } else { 0 }
                    | MUTATED_BIT,
                cache_overflow: NO_OVERFLOW,
            };
            self.node_idx[idx] = node_idx;
            self.slot_keys[idx] = key;
            if let Some(m) = measure {
                self.measures.insert(s as u64, m);
            }
            self.mutated_slots.push(s);
            self.by_key.insert(key, s);
            if key == 0 {
                self.zero_key_slot = Some(s);
            }
            self.mark_box_written(idx);
            (SlotId(s), dirty)
        }
    }

    /// Restores an entire parked subtree in post-order directly into `LayoutStore`, reinstating
    /// each slot's warm `CompactCache`, `box_rect`, and `inset` when `warm_layouts` is `Some`.
    ///
    /// Returns `(root_slot, root_dirty)`. Even when `root_dirty == false` (every interior cache
    /// stayed warm), callers attaching `root_slot` to an outer parent must still treat the outer
    /// parent's child edge as dirty so Taffy checks the parked root's `CacheKey` against the
    /// container's current `(AvailableSpace, parent_size)`.
    #[allow(clippy::too_many_arguments)]
    pub fn splice_parked_subtree<T>(
        &mut self,
        nodes: &mut [T],
        node_idx_base: u32,
        styles: &[CompactStyle],
        measures: &[(u32, u64)],
        child_ends: &[u32],
        children: &[u32],
        warm_layouts: Option<&[ParkedSlotLayout]>,
        key_of: impl Fn(&T) -> u64,
        slot_of: impl Fn(&T) -> SlotId,
        set_slot: impl Fn(&mut T, SlotId),
    ) -> (SlotId, bool) {
        let len = nodes.len();
        debug_assert!(len > 0);
        debug_assert_eq!(styles.len(), len);
        debug_assert_eq!(child_ends.len(), len);
        debug_assert!(warm_layouts.is_none_or(|w| w.len() == len));
        let mut dirty_stack = [0u64; 8];
        let mut dirty_heap: Vec<u64> = if len > 512 {
            vec![0u64; len.div_ceil(64)]
        } else {
            Vec::new()
        };
        let dirty_words: &mut [u64] = if len > 512 {
            &mut dirty_heap
        } else {
            &mut dirty_stack
        };

        let mut m_cursor = measures.len();
        for k in (0..len).rev() {
            let child_mark = self.begin_children();
            let c_start = if k == 0 {
                0
            } else {
                child_ends[k - 1] as usize
            };
            let mut children_dirty = false;
            for &c in &children[c_start..child_ends[k] as usize] {
                let ci = c as usize;
                self.push_child(slot_of(&nodes[ci]));
                if (dirty_words[ci >> 6] & (1u64 << (ci & 63))) != 0 {
                    children_dirty = true;
                }
            }
            let measure = if m_cursor > 0 && measures[m_cursor - 1].0 as usize == k {
                m_cursor -= 1;
                Some(measures[m_cursor].1)
            } else {
                None
            };
            let warm = warm_layouts.map(|w| &w[k]);
            let (slot, dirty) = self.splice_parked_node(
                key_of(&nodes[k]),
                node_idx_base + k as u32,
                styles[k].clone(),
                measure,
                warm,
                child_mark,
                children_dirty,
            );
            set_slot(&mut nodes[k], slot);
            if dirty {
                dirty_words[k >> 6] |= 1u64 << (k & 63);
            }
        }
        (slot_of(&nodes[0]), (dirty_words[0] & 1) != 0)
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
            slot_keys,
            zero_key_slot,
            by_key,
            free,
            cache_overflows,
            grid_infos,
            measures,
            resolved_insets,
            ..
        } = self;
        by_key.retain(|&key, &mut s| {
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
                slot_keys[idx] = 0;
                if key == 0 {
                    *zero_key_slot = None;
                }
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
}
