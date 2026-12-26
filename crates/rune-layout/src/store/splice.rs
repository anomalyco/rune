//! Parked subtree splicing and batch rekey-reuse helpers for [`LayoutStore`].

use crate::style::LayoutStyle;

use super::commit::ReconcileMode;
use super::slot::{CHILD_LEN_MASK, COMMIT_DIRTY_BIT, DEFAULT_STYLE_FLAGS, SlotId};
use super::{
    CommitPhase, LayoutStore, NODE_IDX_LIMIT, ParkedSlotLayout, STATE_EXITING, STATE_MOUNTED,
    STATE_PARKED, STATE_PARKED_EXITING, STATE_PARKED_STAGED, STATE_PARKED_STAGED_EXITING,
    STATE_UNMOUNTED, UNMOUNTED, is_mounted, is_valid_node_idx,
};

type RekeyItem = (u64, u64, SlotId, u32);

trait SpliceNodes {
    fn key_at(&self, index: usize) -> u64;
    fn slot_at(&self, index: usize) -> SlotId;
    fn set_slot_at(&mut self, index: usize, slot: SlotId);
}

struct SpliceNodesAdapter<'a, T, K, G, S> {
    nodes: &'a mut [T],
    key_of: &'a K,
    slot_of: &'a G,
    set_slot: &'a S,
}

impl<T, K, G, S> SpliceNodes for SpliceNodesAdapter<'_, T, K, G, S>
where
    K: Fn(&T) -> u64,
    G: Fn(&T) -> SlotId,
    S: Fn(&mut T, SlotId),
{
    fn key_at(&self, index: usize) -> u64 {
        (self.key_of)(&self.nodes[index])
    }

    fn slot_at(&self, index: usize) -> SlotId {
        (self.slot_of)(&self.nodes[index])
    }

    fn set_slot_at(&mut self, index: usize, slot: SlotId) {
        (self.set_slot)(&mut self.nodes[index], slot);
    }
}

struct SpliceSubtree<'a> {
    node_idx_base: u32,
    styles: &'a [LayoutStyle],
    measures: &'a [(u32, u64)],
    child_ends: &'a [u32],
    children: &'a [u32],
    warm_layouts: Option<&'a [ParkedSlotLayout]>,
}

#[cold]
#[inline(never)]
#[track_caller]
fn splice_invalid_empty() -> ! {
    panic!("LayoutStore::splice_parked_subtree: nodes slice must be non-empty");
}

#[cold]
#[inline(never)]
#[track_caller]
fn splice_invalid_len(field: &str, got: usize, expected: usize) -> ! {
    panic!(
        "LayoutStore::splice_parked_subtree: {field} len ({got}) does not match nodes len ({expected})"
    );
}

#[cold]
#[inline(never)]
#[track_caller]
fn splice_invalid_node_idx_range(node_idx_base: u32, len: usize) -> ! {
    panic!(
        "LayoutStore::splice_parked_subtree: node_idx_base ({node_idx_base}) + len ({len}) - 1 exceeds valid node index limit ({NODE_IDX_LIMIT})"
    );
}

#[cold]
#[inline(never)]
#[track_caller]
fn splice_invalid_child_ends(node: usize, prev_end: usize, end: usize, children_len: usize) -> ! {
    panic!(
        "LayoutStore::splice_parked_subtree: child_ends[{node}] ({end}) out of range {prev_end}..={children_len}"
    );
}

#[cold]
#[inline(never)]
#[track_caller]
fn splice_too_many_children(node: usize, count: usize) -> ! {
    panic!(
        "LayoutStore::splice_parked_subtree: node {node} child count ({count}) exceeds max ({CHILD_LEN_MASK})"
    );
}

#[cold]
#[inline(never)]
#[track_caller]
fn splice_invalid_child_index(node: usize, child: usize, len: usize) -> ! {
    let min_child = node + 1;
    panic!(
        "LayoutStore::splice_parked_subtree: node {node} child index ({child}) must be in {min_child}..{len}"
    );
}

#[track_caller]
fn validate_splice_subtree(len: usize, subtree: &SpliceSubtree<'_>) {
    if len == 0 {
        splice_invalid_empty();
    }
    if subtree.styles.len() != len {
        splice_invalid_len("styles", subtree.styles.len(), len);
    }
    if subtree.child_ends.len() != len {
        splice_invalid_len("child_ends", subtree.child_ends.len(), len);
    }
    if let Some(warm) = subtree.warm_layouts
        && warm.len() != len
    {
        splice_invalid_len("warm_layouts", warm.len(), len);
    }
    let valid_node_range = u32::try_from(len - 1)
        .ok()
        .and_then(|last| subtree.node_idx_base.checked_add(last))
        .is_some_and(is_valid_node_idx);
    if !valid_node_range {
        splice_invalid_node_idx_range(subtree.node_idx_base, len);
    }
    let children_len = subtree.children.len();
    let mut prev_end = 0usize;
    for (k, &end_u32) in subtree.child_ends.iter().enumerate() {
        let end = end_u32 as usize;
        if end < prev_end || end > children_len {
            splice_invalid_child_ends(k, prev_end, end, children_len);
        }
        let count = end - prev_end;
        if count > CHILD_LEN_MASK as usize {
            splice_too_many_children(k, count);
        }
        for &child in &subtree.children[prev_end..end] {
            let ci = child as usize;
            if ci <= k || ci >= len {
                splice_invalid_child_index(k, ci, len);
            }
        }
        prev_end = end;
    }
}

impl LayoutStore {
    #[inline]
    pub fn rekey_and_reuse_batch(
        &mut self,
        mut items: impl ExactSizeIterator<Item = (u64, u64, SlotId, u32)> + Clone,
    ) {
        debug_assert_ne!(
            self.phase,
            CommitPhase::PartialFlattening,
            "rekey_and_reuse_batch requires a full commit",
        );
        {
            let mut old_items = items.clone();
            self.rekey_remove_old_batch(&mut old_items);
        }
        self.rekey_insert_new_batch(&mut items);
    }

    #[inline(never)]
    fn rekey_remove_old_batch(&mut self, items: &mut dyn Iterator<Item = RekeyItem>) {
        for (old_key, _, slot, _) in items {
            let removed = self.key_remove(old_key);
            debug_assert_eq!(removed, Some(slot.0));
            self.slot_keys[slot.0 as usize] = 0;
            if old_key == 0 {
                self.zero_key_slot = None;
            }
        }
    }

    #[inline(never)]
    fn rekey_insert_new_batch(&mut self, items: &mut dyn Iterator<Item = RekeyItem>) {
        for (_, new_key, slot, node_idx) in items {
            if let Some(stale) = self.key_remove(new_key) {
                let si = stale as usize;
                let stale_state = self.slot_state[si];
                let was_prev_live = self.born_commit[si] != self.commit_gen;
                if was_prev_live
                    || matches!(
                        stale_state,
                        STATE_PARKED_STAGED | STATE_PARKED_STAGED_EXITING | STATE_EXITING
                    )
                {
                    self.record_retired_slot(new_key, stale);
                }
                self.clear_slot(stale);
                if matches!(stale_state, STATE_PARKED | STATE_PARKED_EXITING) {
                    self.parked_count -= 1;
                    self.adopted_parked = true;
                } else if matches!(stale_state, STATE_PARKED_STAGED | STATE_PARKED_STAGED_EXITING) {
                    self.staged_parked_count -= 1;
                } else if stale_state == STATE_EXITING {
                    self.exiting_count -= 1;
                } else if was_prev_live {
                    if is_mounted(stale_state) {
                        self.visited_existing = self.visited_existing.saturating_sub(1);
                    }
                    self.prev_live = self.prev_live.saturating_sub(1);
                }
                self.set_slot_state(si, STATE_UNMOUNTED);
                self.slot_keys[si] = 0;
                if new_key == 0 {
                    self.zero_key_slot = None;
                }
                self.free.push(stale);
            }
            self.key_insert(new_key, slot.0);
            self.slot_keys[slot.0 as usize] = new_key;
            if new_key == 0 {
                self.zero_key_slot = Some(slot.0);
            }
            self.reuse_slot(slot, node_idx);
        }
    }

    /// Splices a pre-order parked subtree into the active commit, returning `(root_slot, dirty)`.
    ///
    /// # Panics
    ///
    /// Panics before mutating the store if `nodes` is empty, `styles` / `child_ends` /
    /// `warm_layouts` (when `Some`) do not match `nodes.len()`, `node_idx_base + nodes.len() - 1`
    /// exceeds the valid node-index range, `child_ends` is non-monotonic or exceeds
    /// `children.len()`, any node has more than `CHILD_LEN_MASK` children, or any referenced child
    /// index for node `k` is not in `(k + 1)..nodes.len()`.
    #[inline]
    #[track_caller]
    pub fn splice_parked_subtree<T>(
        &mut self,
        nodes: &mut [T],
        node_idx_base: u32,
        styles: &[LayoutStyle],
        measures: &[(u32, u64)],
        child_ends: &[u32],
        children: &[u32],
        warm_layouts: Option<&[ParkedSlotLayout]>,
        key_of: impl Fn(&T) -> u64,
        slot_of: impl Fn(&T) -> SlotId,
        set_slot: impl Fn(&mut T, SlotId),
    ) -> (SlotId, bool) {
        let len = nodes.len();
        let mut adapter = SpliceNodesAdapter {
            nodes,
            key_of: &key_of,
            slot_of: &slot_of,
            set_slot: &set_slot,
        };
        let subtree = SpliceSubtree {
            node_idx_base,
            styles,
            measures,
            child_ends,
            children,
            warm_layouts,
        };
        self.splice_parked_subtree_inner(len, &mut adapter, &subtree)
    }

    #[inline(never)]
    #[track_caller]
    fn splice_parked_subtree_inner(
        &mut self,
        len: usize,
        nodes: &mut dyn SpliceNodes,
        subtree: &SpliceSubtree<'_>,
    ) -> (SlotId, bool) {
        validate_splice_subtree(len, subtree);
        self.clear_cull_column_caches();
        const STACK_DIRTY_WORDS: usize = 32;
        const STACK_DIRTY_NODES: usize = STACK_DIRTY_WORDS * 64;
        let mut dirty_stack = [0u64; STACK_DIRTY_WORDS];
        let mut dirty_heap: Vec<u64> =
            if len > STACK_DIRTY_NODES { vec![0u64; len.div_ceil(64)] } else { Vec::new() };
        let dirty_words: &mut [u64] =
            if len > STACK_DIRTY_NODES { &mut dirty_heap } else { &mut dirty_stack };
        let mut m_cursor = subtree.measures.len();
        for k in (0..len).rev() {
            let child_mark = self.begin_children();
            let c_start = if k == 0 { 0 } else { subtree.child_ends[k - 1] as usize };
            let mut children_dirty = false;
            for &c in &subtree.children[c_start..subtree.child_ends[k] as usize] {
                let ci = c as usize;
                self.push_child(nodes.slot_at(ci));
                if (dirty_words[ci >> 6] & (1u64 << (ci & 63))) != 0 {
                    children_dirty = true;
                }
            }
            let measure = if m_cursor > 0 && subtree.measures[m_cursor - 1].0 as usize == k {
                m_cursor -= 1;
                Some(subtree.measures[m_cursor].1)
            } else {
                None
            };
            let warm = subtree.warm_layouts.map(|w| &w[k]);
            let (slot, dirty) = self.reconcile_node(
                nodes.key_at(k),
                None,
                subtree.node_idx_base + k as u32,
                subtree.styles[k].clone(),
                measure,
                child_mark,
                children_dirty,
                ReconcileMode::Parked(warm),
            );
            nodes.set_slot_at(k, slot);
            if dirty {
                dirty_words[k >> 6] |= 1u64 << (k & 63);
            }
        }
        (nodes.slot_at(0), (dirty_words[0] & 1) != 0)
    }

    #[inline]
    fn detach_slot_for_park(
        &mut self,
        slot: SlotId,
        is_root: bool,
        clear_cache: bool,
        target_state: u8,
    ) -> bool {
        let idx = slot.0 as usize;
        self.caches[idx].strip_overflow_measures(
            &mut self.cache_overflow[idx],
            &mut self.cache_overflows,
        );
        let had_grid_info =
            !self.grid_infos.is_empty() && self.grid_infos.remove(&(slot.0 as u64)).is_some();
        if !self.uniform_grids.is_empty() {
            self.uniform_grids.remove(&(slot.0 as u64));
        }
        self.invalidate_cull_column_slot(slot.0);
        let cleared = if clear_cache || had_grid_info || self.caches[idx].is_empty() {
            self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
            true
        } else {
            false
        };
        if is_root {
            self.clear_hidden_cleared_ancestors(slot.0);
            self.parents[idx] = UNMOUNTED;
        }
        self.set_slot_state(idx, target_state);
        cleared
    }

    #[inline(never)]
    fn propagate_parked_cache_clears(
        &mut self,
        slots: &[SlotId],
        is_root: &dyn Fn(usize) -> bool,
        target_state: u8,
    ) {
        for (k, &slot) in slots.iter().enumerate().rev() {
            if is_root(k) {
                continue;
            }
            let idx = slot.0 as usize;
            if self.slot_state.get(idx).copied() != Some(target_state)
                || !self.caches[idx].is_empty()
            {
                continue;
            }
            let mut cur = self.parents[idx];
            while cur != UNMOUNTED {
                let ci = cur as usize;
                if self.slot_state.get(ci).copied() != Some(target_state)
                    || self.caches[ci].is_empty()
                {
                    break;
                }
                self.caches[ci].clear(&mut self.cache_overflow[ci], &mut self.cache_overflows);
                cur = self.parents[ci];
            }
        }
    }

    /// Transitions eligible `UNMOUNTED` slots into `PARKED_STAGED` before `finish_flatten` so
    /// their styles, caches, boxes, and child slices stay resident while remaining excluded from
    /// `live_count()`.
    ///
    /// Strips overflow measure entries, clears caches for slots where `clear_cache(k)` is true or
    /// that retain `grid_infos`, drops `uniform_grids` entries, clears `parents[s]` on detached
    /// subtree roots (`is_root(k)`), and enforces the warm-ancestor invariant within `slots`.
    #[inline]
    pub fn stage_park_slots(
        &mut self,
        slots: &[SlotId],
        is_root: impl Fn(usize) -> bool,
        clear_cache: impl Fn(usize) -> bool,
    ) {
        self.stage_park_slots_inner(slots, &is_root, &clear_cache);
    }

    #[inline(never)]
    fn stage_park_slots_inner(
        &mut self,
        slots: &[SlotId],
        is_root: &dyn Fn(usize) -> bool,
        clear_cache: &dyn Fn(usize) -> bool,
    ) {
        debug_assert_eq!(self.phase, CommitPhase::Flattening);
        let mut any_cleared = false;
        for (k, &slot) in slots.iter().enumerate() {
            let idx = slot.0 as usize;
            debug_assert!(idx < self.meta.len());
            debug_assert_eq!(self.slot_state[idx], STATE_UNMOUNTED);
            if self.phase == CommitPhase::Flattening && self.born_commit[idx] != self.commit_gen {
                self.full_undo.state_undo.push((slot.0, STATE_UNMOUNTED));
            }
            any_cleared |=
                self.detach_slot_for_park(slot, is_root(k), clear_cache(k), STATE_PARKED_STAGED);
            self.staged_parked_count += 1;
        }
        if any_cleared {
            self.propagate_parked_cache_clears(slots, is_root, STATE_PARKED_STAGED);
        }
    }

    /// Promotes `PARKED_STAGED` slots to `PARKED` once their staged entry is committed.
    pub fn commit_staged_park_slots(&mut self, slots: &[SlotId]) {
        for &slot in slots {
            if let Some(entry) = self.slot_state.get_mut(slot.0 as usize) {
                let next = match *entry {
                    STATE_PARKED_STAGED => Some(STATE_PARKED),
                    STATE_PARKED_STAGED_EXITING => Some(STATE_PARKED_EXITING),
                    _ => None,
                };
                if let Some(next) = next {
                    *entry = next;
                    self.staged_parked_count -= 1;
                    self.parked_count += 1;
                }
            }
        }
    }

    /// Re-attaches resident `PARKED` slots back into the active commit starting at
    /// `first_node_idx` without re-inserting keys, cloning styles, or copying child slices.
    pub fn unpark_slots(&mut self, slots: &[SlotId], first_node_idx: u32) {
        self.unpark_slots_with(slots, Some(first_node_idx));
    }

    /// Re-attaches resident `PARKED` slots back into the active commit with identity mapping
    /// (`node_idx[s] = s.0`) without re-inserting keys, cloning styles, or copying child slices.
    #[inline]
    #[doc(hidden)]
    pub fn unpark_slots_identity(&mut self, slots: &[SlotId]) {
        self.unpark_slots_with(slots, None);
    }

    #[inline]
    fn unpark_slots_with(&mut self, slots: &[SlotId], first_node_idx: Option<u32>) {
        debug_assert_eq!(self.phase, CommitPhase::Flattening);
        if self.phase == CommitPhase::Flattening && !slots.is_empty() {
            self.full_undo.state_undo.reserve(slots.len());
            for &slot in slots {
                self.full_undo.state_undo.push((slot.0, self.slot_state[slot.0 as usize]));
            }
        }
        let identity_only = first_node_idx.is_none() && self.custom_node_idx.is_empty();
        let track_grids = !self.uniform_grids.is_empty();
        for (k, &slot) in slots.iter().enumerate() {
            let idx = slot.0 as usize;
            debug_assert!(idx < self.meta.len());
            debug_assert!(matches!(self.slot_state[idx], STATE_PARKED | STATE_PARKED_EXITING));
            self.meta[idx].debug_assert_style_flags(&self.styles[idx]);
            self.set_slot_state(idx, STATE_MOUNTED);
            if !identity_only {
                let next_idx = first_node_idx.map_or(slot.0, |base| base + k as u32);
                debug_assert!(is_valid_node_idx(next_idx));
                self.set_mounted_node_idx(slot.0, next_idx);
            }
            self.born_commit[idx] = self.commit_gen;
            self.parked_count -= 1;
            if track_grids && !self.meta[idx].is_commit_dirty() {
                self.meta[idx].len_and_flags |= COMMIT_DIRTY_BIT;
                self.commit_dirty_slots.push(slot.0);
            }
            self.mark_box_written(idx);
        }
    }

    /// Returns slots previously unparked during a discarded committing pass back to `PARKED` so a
    /// same-commit retry can warm-splice them again.
    ///
    /// Runs the same per-slot cache/grid cleanup and upward warm-ancestor invalidation as
    /// [`Self::stage_park_slots`] so artifacts populated by a discarded `solve` (overflow measure
    /// entries, `grid_infos`, `uniform_grids`, auto line-widget caches, or warm ancestors above
    /// cleared children) never linger on `PARKED` slots.
    #[inline]
    pub fn repark_slots(
        &mut self,
        slots: &[SlotId],
        key_of: impl Fn(usize) -> u64,
        is_root: impl Fn(usize) -> bool,
        clear_cache: impl Fn(usize) -> bool,
    ) {
        self.repark_slots_inner(slots, &key_of, &is_root, &clear_cache);
    }

    #[inline(never)]
    fn repark_slots_inner(
        &mut self,
        slots: &[SlotId],
        key_of: &dyn Fn(usize) -> u64,
        is_root: &dyn Fn(usize) -> bool,
        clear_cache: &dyn Fn(usize) -> bool,
    ) {
        let mut any_cleared = false;
        for (k, &slot) in slots.iter().enumerate() {
            let idx = slot.0 as usize;
            if self.slot_owns_key(key_of(k), slot)
                && self.slot_state.get(idx).copied().is_some_and(is_mounted)
            {
                any_cleared |=
                    self.detach_slot_for_park(slot, is_root(k), clear_cache(k), STATE_PARKED);
                self.parked_count += 1;
            }
        }
        if any_cleared {
            self.propagate_parked_cache_clears(slots, is_root, STATE_PARKED);
        }
    }

    /// Frees resident `PARKED` slots whose owning key still matches `key`, returning their child
    /// spans to `child_free` and their slot indices to `free`.
    #[inline]
    pub fn release_parked_slots(&mut self, items: impl IntoIterator<Item = (u64, SlotId)>) {
        let mut items = items.into_iter();
        self.release_detached_slots(&mut items, STATE_PARKED);
    }

    /// Frees resident `PARKED_STAGED` slots from a discarded or rejected staged entry.
    #[inline]
    pub fn release_staged_park_slots(&mut self, items: impl IntoIterator<Item = (u64, SlotId)>) {
        let mut items = items.into_iter();
        self.release_detached_slots(&mut items, STATE_PARKED_STAGED);
    }

    /// Frees resident `EXITING` slots whose owning key still matches `key`, decrementing
    /// `exiting_count` and returning their child spans to `child_free` and slot indices to `free`.
    ///
    /// Out-of-bounds, mismatched-key, and non-`EXITING` (e.g. live or already freed) slots are
    /// skipped. An empty iterator is a no-op.
    #[inline]
    #[doc(hidden)]
    pub fn release_exiting_slots(&mut self, items: impl IntoIterator<Item = (u64, SlotId)>) {
        if self.exiting_count == 0 && self.parked_count == 0 && self.staged_parked_count == 0 {
            return;
        }
        let mut items = items.into_iter();
        if matches!(items.size_hint(), (0, Some(0))) {
            return;
        }
        self.release_detached_slots(&mut items, STATE_EXITING);
    }

    #[inline(never)]
    fn release_detached_slots(
        &mut self,
        items: &mut dyn Iterator<Item = (u64, SlotId)>,
        expected_state: u8,
    ) {
        let prev_free_len = self.free.len();
        for (key, slot) in items {
            let s = slot.0;
            let idx = s as usize;
            let Some(cur) = self.slot_state.get(idx).copied() else {
                continue;
            };
            if !self.slot_owns_key(key, slot) {
                continue;
            }
            match (expected_state, cur) {
                (STATE_PARKED, STATE_PARKED) => {
                    debug_assert!(self.parked_count > 0);
                    self.parked_count -= 1;
                }
                (STATE_PARKED, STATE_PARKED_EXITING) => {
                    debug_assert!(self.parked_count > 0);
                    self.parked_count -= 1;
                    self.exiting_count += 1;
                    self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
                    self.styles[idx] = Default::default();
                    self.meta[idx].set_style_flags(DEFAULT_STYLE_FLAGS);
                    if !self.grid_infos.is_empty() {
                        self.grid_infos.remove(&(s as u64));
                    }
                    if !self.uniform_grids.is_empty() {
                        self.uniform_grids.remove(&(s as u64));
                    }
                    self.slot_state[idx] = STATE_EXITING;
                    continue;
                }
                (STATE_PARKED_STAGED, STATE_PARKED_STAGED) => {
                    debug_assert!(self.staged_parked_count > 0);
                    self.staged_parked_count -= 1;
                    self.record_retired_slot(key, s);
                }
                (STATE_PARKED_STAGED, STATE_PARKED_STAGED_EXITING) => {
                    debug_assert!(self.staged_parked_count > 0);
                    self.staged_parked_count -= 1;
                    self.exiting_count += 1;
                    self.caches[idx].clear(&mut self.cache_overflow[idx], &mut self.cache_overflows);
                    self.styles[idx] = Default::default();
                    self.meta[idx].set_style_flags(DEFAULT_STYLE_FLAGS);
                    if !self.grid_infos.is_empty() {
                        self.grid_infos.remove(&(s as u64));
                    }
                    if !self.uniform_grids.is_empty() {
                        self.uniform_grids.remove(&(s as u64));
                    }
                    self.slot_state[idx] = STATE_EXITING;
                    continue;
                }
                (STATE_EXITING, STATE_EXITING) => {
                    debug_assert!(self.exiting_count > 0);
                    self.exiting_count -= 1;
                }
                (STATE_EXITING, STATE_PARKED_EXITING) => {
                    self.slot_state[idx] = STATE_PARKED;
                    continue;
                }
                (STATE_EXITING, STATE_PARKED_STAGED_EXITING) => {
                    self.slot_state[idx] = STATE_PARKED_STAGED;
                    continue;
                }
                _ => continue,
            }
            self.key_remove(key);
            self.clear_slot(s);
            self.slot_state[idx] = STATE_UNMOUNTED;
            self.slot_keys[idx] = 0;
            if key == 0 {
                self.zero_key_slot = None;
            }
            self.free.push(s);
        }
        if self.phase == CommitPhase::BetweenCommits && self.free.len() > prev_free_len {
            self.sort_uncommitted_free_desc();
        }
    }
}
