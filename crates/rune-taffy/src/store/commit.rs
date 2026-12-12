//! Flatten-pass reconciliation for [`LayoutStore`]: commit begin/end, post-order `sync_node`,
//! memoized slot reuse and rekeying, and unvisited-slot recycling.

#![forbid(unsafe_code)]

use super::slot::{CHILD_LEN_MASK, HAS_CTX_BIT, INSET_MODE_MASK};
use super::*;
use crate::cache::CompactCache;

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
