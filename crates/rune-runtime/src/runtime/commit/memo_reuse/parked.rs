//! Bounded LRU cache of detached flattened subtrees ([`ParkedSubtrees`]) owned by [`MemoReuseCache`].
//!
//! Eligible unmounted subtrees keep their `LayoutStore` slots (styles, caches, resolved boxes, and
//! child slices) resident as detached `PARKED` slots across commit retirement while
//! `CommitState::layout.live_count() == tree.present_count()` holds at every commit boundary. On
//! warm return `unpark_slots_identity` re-attaches those slots directly without re-inserting keys, cloning styles, or
//! copying child slices; eviction, `rest()`, `release_hidden()`, and `clear()` release the detached
//! slots back to `LayoutStore::free`.

#![forbid(unsafe_code)]

use std::collections::VecDeque;

use super::*;

#[doc(hidden)] pub mod check;
#[doc(hidden)] pub mod data;
#[doc(hidden)] pub mod snapshot;
#[doc(hidden)] pub mod splice;

#[doc(hidden)] pub use snapshot::stage_unmounted_for_park;
#[doc(hidden)] pub use splice::{
    try_splice_parked_list, try_splice_parked_memo, try_splice_parked_sibling_range,
};
#[doc(hidden)] pub use data::{ParkedFlatSubtree, ParkedKey, ParkedVirtualMeta};
#[doc(hidden)] pub use data::{
    MAX_PARKED_BYTES, MAX_PARKED_NODES, MAX_PARKED_SUBTREES, MIN_PARK_LEN, PARKED_TAFFY_SENTINEL,
};
use data::{NestedFlat, ParkedAt, ParkedFlatCore};

/// Bounded oldest-first LRU deck of parked flattened subtrees (newest at back) owned by
/// [`MemoReuseCache`], reporting its Rust-heap bytes into `rune.runtime.memo.cold`.
#[doc(hidden)] pub struct ParkedSubtrees {
    entries: VecDeque<ParkedFlatSubtree>,
    /// O(1) lookup index mapping each cold `ParkedKey` in `entries` to its monotonic sequence
    /// number (`pos = seq.wrapping_sub(head_seq)`), eliminating linear `VecDeque` scans.
    entry_index: HashMap<ParkedKey, u64>,
    head_seq: u64,
    /// Immutable cores of cleanly-spliced subtrees kept while mounted unchanged so repeat
    /// departures can validate and reuse `Arc::clone(&core)` without re-cloning nodes.
    live_cores: HashMap<ParkedKey, Arc<ParkedFlatCore>>,
    /// Reference-counted set of `NodeId`s held by cold `entries` for O(1) `prune_path_ids` checks.
    parked_ids: HashMap<NodeId, u32>,
    /// Keys actually spliced from `entries` during the latest flatten pass.
    spliced_this_commit: std::cell::RefCell<Vec<ParkedKey>>,
    /// Targets freshly written via `PendingFlat` in `commit_flattened` (rebuilt or spliced).
    pending_targets: Vec<ParkedKey>,
    #[doc(hidden)] pub total_nodes: usize,
    #[doc(hidden)] pub total_bytes: usize,
    live_core_bytes: usize,
    #[doc(hidden)] pub lease: procwatch::Lease,
    #[cfg(any(test, feature = "test-helpers"))]
    splices: std::cell::Cell<usize>,
    #[cfg(any(test, feature = "test-helpers"))]
    core_reuses: std::cell::Cell<usize>,
    #[cfg(any(test, feature = "test-helpers"))]
    max_bytes_override: Option<usize>,
}

impl Default for ParkedSubtrees {
    #[inline]
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            entry_index: HashMap::default(),
            head_seq: 0,
            live_cores: HashMap::default(),
            parked_ids: HashMap::default(),
            spliced_this_commit: std::cell::RefCell::new(Vec::new()),
            pending_targets: Vec::new(),
            total_nodes: 0,
            total_bytes: 0,
            live_core_bytes: 0,
            lease: procwatch::Lease::empty(crate::memo::cold_gauge()),
            #[cfg(any(test, feature = "test-helpers"))]
            splices: std::cell::Cell::new(0),
            #[cfg(any(test, feature = "test-helpers"))]
            core_reuses: std::cell::Cell::new(0),
            #[cfg(any(test, feature = "test-helpers"))]
            max_bytes_override: None,
        }
    }
}

impl ParkedSubtrees {
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.live_cores.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn begin_flatten(&self) {
        self.spliced_this_commit.borrow_mut().clear();
    }

    #[inline]
    #[doc(hidden)] pub fn note_spliced(&self, key: ParkedKey) {
        self.spliced_this_commit.borrow_mut().push(key);
    }

    #[inline]
    #[doc(hidden)] pub fn clear_pending_targets(&mut self) {
        self.pending_targets.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn note_pending_target(&mut self, target: FlatTarget) {
        self.pending_targets.push(ParkedKey::from_flat_target(target));
    }

    #[inline]
    #[doc(hidden)] pub fn parked_id_count(&self) -> usize {
        self.parked_ids.len()
    }

    #[inline]
    #[doc(hidden)] pub fn contains_node_id(&self, id: NodeId) -> bool {
        self.parked_ids.contains_key(&id)
    }

    /// Notes that `tree.path_ids` pruned parked entries (e.g. during `rest()` or `trim_unused()`),
    /// so any surviving parked subtree will re-verify and re-register its `path_ids` on splice.
    #[inline]
    #[doc(hidden)] pub fn mark_path_ids_pruned(&mut self) {
        for e in &mut self.entries {
            e.path_ids_resident = false;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn has_pixels(&self) -> bool {
        self.entries.iter().any(|e| e.core.has_pixels)
            || self.live_cores.values().any(|c| c.has_pixels)
    }

    /// Returns the snapshotted virtual-list metadata for a parked memo or list key, if present.
    #[inline]
    #[doc(hidden)] pub fn virtuals_for(&self, key: ParkedKey) -> Option<Arc<[ParkedVirtualMeta]>> {
        let entry = self.get(key)?;
        (!entry.core.virtuals.is_empty()).then(|| Arc::clone(&entry.core.virtuals))
    }

    #[inline]
    #[doc(hidden)] pub fn live_core(&self, key: ParkedKey) -> Option<&Arc<ParkedFlatCore>> {
        self.live_cores.get(&key)
    }

    #[inline]
    fn byte_budget(&self) -> usize {
        #[cfg(any(test, feature = "test-helpers"))]
        if let Some(limit) = self.max_bytes_override {
            return limit;
        }
        MAX_PARKED_BYTES
    }

    #[inline]
    fn deck_bytes_for_cap(cap: usize) -> usize {
        cap.saturating_mul(size_of::<ParkedFlatSubtree>())
    }

    #[inline]
    fn index_table_bytes(&self) -> usize {
        self.entry_index
            .capacity()
            .saturating_mul(size_of::<(ParkedKey, u64)>() + 1)
    }

    #[inline]
    fn projected_index_table_bytes(&self, next_len: usize) -> usize {
        let cap = self.entry_index.capacity();
        let next_cap = if next_len <= cap {
            cap
        } else if cap == 0 {
            next_len.max(4)
        } else {
            cap.saturating_mul(2).max(next_len)
        };
        next_cap.saturating_mul(size_of::<(ParkedKey, u64)>() + 1)
    }

    #[inline]
    fn ids_table_bytes(&self) -> usize {
        self.parked_ids
            .capacity()
            .saturating_mul(size_of::<(NodeId, u32)>() + 1)
    }

    #[inline]
    fn live_table_bytes(&self) -> usize {
        self.live_cores
            .capacity()
            .saturating_mul(size_of::<(ParkedKey, Arc<ParkedFlatCore>)>() + 1)
    }

    #[inline]
    fn projected_live_table_bytes(&self, next_len: usize) -> usize {
        let cap = self.live_cores.capacity();
        let next_cap = if next_len <= cap {
            cap
        } else if cap == 0 {
            next_len.max(4)
        } else {
            cap.saturating_mul(2).max(next_len)
        };
        next_cap.saturating_mul(size_of::<(ParkedKey, Arc<ParkedFlatCore>)>() + 1)
    }

    #[inline]
    fn projected_deck_bytes(&self, next_len: usize) -> usize {
        let cap = self.entries.capacity();
        let next_cap = if next_len <= cap {
            cap
        } else if cap == 0 {
            next_len.max(7)
        } else {
            cap.saturating_mul(2).max(next_len)
        };
        Self::deck_bytes_for_cap(next_cap)
    }

    #[inline]
    #[doc(hidden)] pub fn accounted_bytes(&self) -> usize {
        self.total_bytes
            .saturating_add(self.total_nodes.saturating_mul(size_of::<SlotId>()))
            .saturating_add(self.live_core_bytes)
            .saturating_add(Self::deck_bytes_for_cap(self.entries.capacity()))
            .saturating_add(self.index_table_bytes())
            .saturating_add(self.ids_table_bytes())
            .saturating_add(self.live_table_bytes())
    }

    #[inline]
    fn add_parked_ids(&mut self, core: &ParkedFlatCore) {
        for n in core.nodes.iter() {
            if n.id != NodeId(0) {
                *self.parked_ids.entry(n.id).or_insert(0) += 1;
            }
        }
    }

    #[inline]
    fn remove_parked_ids(&mut self, core: &ParkedFlatCore) {
        remove_parked_ids_from(&mut self.parked_ids, core);
    }

    #[inline]
    fn pop_oldest(&mut self, taffy: &mut LayoutEngine) -> Option<ParkedFlatSubtree> {
        let evicted = self.entries.pop_front()?;
        self.head_seq = self.head_seq.wrapping_add(1);
        self.entry_index.remove(&evicted.core.key);
        self.total_nodes = self.total_nodes.saturating_sub(evicted.core.nodes.len());
        self.total_bytes = self.total_bytes.saturating_sub(evicted.core.estimated_bytes);
        self.remove_parked_ids(&evicted.core);
        taffy.release_parked_slots(evicted.id_slot_pairs());
        Some(evicted)
    }

    #[inline]
    fn pop_newest(&mut self, taffy: &mut LayoutEngine) -> Option<ParkedFlatSubtree> {
        let evicted = self.entries.pop_back()?;
        self.entry_index.remove(&evicted.core.key);
        self.total_nodes = self.total_nodes.saturating_sub(evicted.core.nodes.len());
        self.total_bytes = self.total_bytes.saturating_sub(evicted.core.estimated_bytes);
        self.remove_parked_ids(&evicted.core);
        taffy.release_parked_slots(evicted.id_slot_pairs());
        Some(evicted)
    }

    fn remove_by_key(&mut self, key: ParkedKey, taffy: &mut LayoutEngine) {
        let Some(seq) = self.entry_index.remove(&key) else {
            return;
        };
        let pos = seq.wrapping_sub(self.head_seq) as usize;
        if pos == 0 {
            if let Some(old) = self.entries.pop_front() {
                self.head_seq = self.head_seq.wrapping_add(1);
                self.total_nodes = self.total_nodes.saturating_sub(old.core.nodes.len());
                self.total_bytes = self.total_bytes.saturating_sub(old.core.estimated_bytes);
                self.remove_parked_ids(&old.core);
                taffy.release_parked_slots(old.id_slot_pairs());
            }
            return;
        }
        if let Some(old) = self.entries.remove(pos) {
            self.total_nodes = self.total_nodes.saturating_sub(old.core.nodes.len());
            self.total_bytes = self.total_bytes.saturating_sub(old.core.estimated_bytes);
            self.remove_parked_ids(&old.core);
            taffy.release_parked_slots(old.id_slot_pairs());
            for i in pos..self.entries.len() {
                let k = self.entries[i].core.key;
                self.entry_index.insert(k, self.head_seq.wrapping_add(i as u64));
            }
        }
    }

    fn retain_entries(
        &mut self,
        mut layout: Option<&mut LayoutEngine>,
        mut keep: impl FnMut(&mut ParkedFlatSubtree, Option<&LayoutEngine>) -> bool,
    ) {
        let len = self.entries.len();
        if len == 0 {
            return;
        }
        let (mut kept_nodes, mut kept_bytes, mut dropped_any) = (0usize, 0usize, false);
        for _ in 0..len {
            let mut entry = self.entries.pop_front().expect("len entries");
            if keep(&mut entry, layout.as_deref()) {
                kept_nodes += entry.core.nodes.len();
                kept_bytes = kept_bytes.saturating_add(entry.core.estimated_bytes);
                self.entries.push_back(entry);
            } else {
                dropped_any = true;
                remove_parked_ids_from(&mut self.parked_ids, &entry.core);
                debug_assert!(
                    layout.is_some(),
                    "ParkedSubtrees evicted parked slots without LayoutEngine"
                );
                if let Some(taffy) = layout.as_deref_mut() {
                    taffy.release_parked_slots(entry.id_slot_pairs());
                }
            }
        }
        if dropped_any {
            self.rebuild_entry_index();
        }
        self.total_nodes = kept_nodes;
        self.total_bytes = kept_bytes;
    }

    fn rebuild_entry_index(&mut self) {
        self.entry_index.clear();
        self.head_seq = 0;
        for (i, e) in self.entries.iter().enumerate() {
            self.entry_index.insert(e.core.key, i as u64);
        }
    }

    #[inline]
    fn shrink_aux_tables(&mut self) {
        if self.entry_index.is_empty() {
            if self.entry_index.capacity() > 0 { self.entry_index.shrink_to_fit(); }
        } else {
            let cap = self.entry_index.len().saturating_mul(2);
            if self.entry_index.capacity() > crate::runtime::hash_usable_cap(cap) { self.entry_index.shrink_to(cap); }
        }
        if self.parked_ids.is_empty() {
            if self.parked_ids.capacity() > 0 { self.parked_ids.shrink_to_fit(); }
        } else {
            let cap = self.parked_ids.len().saturating_mul(2);
            if self.parked_ids.capacity() > crate::runtime::hash_usable_cap(cap) { self.parked_ids.shrink_to(cap); }
        }
        if self.live_cores.is_empty() {
            if self.live_cores.capacity() > 0 { self.live_cores.shrink_to_fit(); }
        } else {
            let cap = self.live_cores.len().saturating_mul(2);
            if self.live_cores.capacity() > crate::runtime::hash_usable_cap(cap) { self.live_cores.shrink_to(cap); }
        }
        if self.pending_targets.capacity() > 32 {
            self.pending_targets.shrink_to(32);
        }
        let mut spliced = self.spliced_this_commit.borrow_mut();
        if spliced.capacity() > 32 {
            spliced.shrink_to(32);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_live_cores(&mut self) {
        if self.live_cores.is_empty() && self.live_cores.capacity() == 0 {
            return;
        }
        self.live_cores.clear();
        self.live_cores.shrink_to_fit();
        self.live_core_bytes = 0;
        self.sync_lease();
    }

    #[inline]
    fn sync_lease(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.accounted_bytes());
        } else if self.lease.bytes() != 0 {
            self.lease.set(0);
        }
    }

    /// Inserts `entry` at the back of the LRU deck, evicting oldest entries to enforce
    /// `MAX_PARKED_SUBTREES`, `MAX_PARKED_NODES`, and `MAX_PARKED_BYTES` (including deque and
    /// index backing capacity so `lease_bytes()` never exceeds `MAX_PARKED_BYTES`).
    #[doc(hidden)] pub fn park(&mut self, entry: ParkedFlatSubtree, taffy: &mut LayoutEngine) {
        let len = entry.core.nodes.len();
        let entry_bytes = entry.core.estimated_bytes;
        let slots_bytes = len.saturating_mul(size_of::<SlotId>());
        let max_bytes = self.byte_budget();
        if !(MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&len)
            || entry_bytes
                .saturating_add(slots_bytes)
                .saturating_add(Self::deck_bytes_for_cap(1))
                > max_bytes
        {
            taffy.release_staged_park_slots(entry.id_slot_pairs());
            return;
        }
        self.remove_by_key(entry.core.key, taffy);
        let projected_for = |this: &Self, next_len: usize| -> usize {
            this.total_bytes
                .saturating_add(this.total_nodes.saturating_add(len).saturating_mul(size_of::<SlotId>()))
                .saturating_add(this.live_core_bytes)
                .saturating_add(entry_bytes)
                .saturating_add(this.projected_deck_bytes(next_len))
                .saturating_add(this.projected_index_table_bytes(next_len))
                .saturating_add(this.ids_table_bytes())
                .saturating_add(this.live_table_bytes())
        };
        if !self.live_cores.is_empty() && projected_for(self, self.entries.len() + 1) > max_bytes {
            self.clear_live_cores();
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_PARKED_SUBTREES
                || self.total_nodes.saturating_add(len) > MAX_PARKED_NODES
                || projected_for(self, self.entries.len() + 1) > max_bytes)
        {
            self.pop_oldest(taffy);
        }
        if self.entries.is_empty()
            && entry_bytes
                .saturating_add(slots_bytes)
                .saturating_add(self.projected_deck_bytes(1))
                .saturating_add(self.projected_index_table_bytes(1))
                .saturating_add(self.ids_table_bytes())
                > max_bytes
        {
            self.entries.shrink_to_fit();
            self.entry_index.shrink_to_fit();
            self.parked_ids.shrink_to_fit();
        }
        debug_assert!(entry.all_slots_staged_in(taffy));
        taffy.commit_staged_park_slots(&entry.slots);
        let key = entry.core.key;
        let seq = self.head_seq.wrapping_add(self.entries.len() as u64);
        self.total_nodes = self.total_nodes.saturating_add(len);
        self.total_bytes = self.total_bytes.saturating_add(entry_bytes);
        self.add_parked_ids(&entry.core);
        self.entries.push_back(entry);
        self.entry_index.insert(key, seq);
        if self.accounted_bytes() > max_bytes && !self.live_cores.is_empty() {
            self.clear_live_cores();
        }
        while self.entries.len() > 1 && self.accounted_bytes() > max_bytes {
            self.pop_oldest(taffy);
        }
        if self.accounted_bytes() > max_bytes {
            self.entries.shrink_to_fit();
            self.shrink_aux_tables();
        }
        if self.accounted_bytes() > max_bytes {
            self.pop_newest(taffy);
            self.entries.shrink_to_fit();
            self.shrink_aux_tables();
        }
        debug_assert_eq!(self.entry_index.len(), self.entries.len());
        self.sync_lease();
    }

    #[inline]
    #[doc(hidden)] pub fn stamp_pending(&mut self, now_s: f64) {
        if !self.entries.is_empty() {
            let stamp = ParkedAt::from_clock(now_s);
            for entry in &mut self.entries {
                if entry.parked_at == ParkedAt::Pending {
                    entry.parked_at = stamp;
                }
            }
        }
    }

    /// Expires parked subtrees aged `>= max_age_s` at `now_s`, drops live-core reuse handles,
    /// releases evicted `PARKED` slots, and shrinks slack deck and index capacity.
    #[doc(hidden)] pub fn trim_unused(
        &mut self,
        now_s: f64,
        max_age_s: f64,
        layout: Option<&mut LayoutEngine>,
    ) {
        if !self.live_cores.is_empty() {
            self.clear_live_cores();
        }
        if now_s.is_finite() && !self.entries.is_empty() {
            self.retain_entries(layout, |e, _| match e.parked_at {
                ParkedAt::Pending => {
                    e.parked_at = ParkedAt::At(now_s);
                    true
                }
                ParkedAt::Unstamped => true,
                ParkedAt::At(t) => !crate::memo::MemoCache::cold_aged(t, now_s, max_age_s),
            });
        }
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 { self.entries.shrink_to_fit(); }
        } else {
            let cap = self.entries.len().saturating_mul(2);
            if self.entries.capacity() > cap { self.entries.shrink_to(cap); }
        }
        self.shrink_aux_tables();
        self.sync_lease();
    }

    /// Drops parked subtrees whose owning `Built::id` is no longer kept by `MemoCache`, releasing
    /// their resident `PARKED` slots.
    #[doc(hidden)] pub fn retain_built_ids(
        &mut self,
        keep: impl Fn(u64) -> bool,
        layout: Option<&mut LayoutEngine>,
    ) {
        if self.entries.is_empty() && self.live_cores.is_empty() {
            return;
        }
        self.retain_entries(layout, |e, _| e.core.key.built_id().is_none_or(&keep));
        let mut kept_live_bytes = 0usize;
        self.live_cores.retain(|key, core| {
            let ok = key.built_id().is_none_or(&keep);
            if ok { kept_live_bytes = kept_live_bytes.saturating_add(core.estimated_bytes); }
            ok
        });
        self.live_core_bytes = kept_live_bytes;
        self.shrink_aux_tables();
        self.sync_lease();
    }

    /// Evicts any parked entry whose resident `PARKED` slots were partially or wholly adopted or
    /// displaced by a normal rebuild or rekey, releasing any remaining `PARKED` slots it held.
    #[doc(hidden)] pub fn evict_invalid_slots(&mut self, taffy: &mut LayoutEngine) {
        if self.entries.is_empty() {
            return;
        }
        let prev_len = self.entries.len();
        self.retain_entries(Some(taffy), |entry, layout| {
            layout.is_some_and(|t| entry.all_slots_parked_in(t))
        });
        if self.entries.len() != prev_len {
            self.shrink_aux_tables();
            self.sync_lease();
        }
    }

    /// Returns any slots unparked during a discarded committing flatten pass back to `PARKED` so a
    /// same-commit retry can warm-splice them again.
    #[doc(hidden)] pub fn rollback_spliced(&mut self, taffy: Option<&mut LayoutEngine>) {
        let mut spliced = self.spliced_this_commit.borrow_mut();
        if spliced.is_empty() {
            return;
        }
        if let Some(taffy) = taffy {
            for key in spliced.drain(..) {
                if let Some(&seq) = self.entry_index.get(&key)
                    && let Some(entry) = self.entries.get(seq.wrapping_sub(self.head_seq) as usize)
                {
                    taffy.repark_slots(
                        &entry.slots,
                        |k| entry.core.nodes[k].id.0,
                        |k| entry.core.nodes[k].parent().is_none(),
                        |k| snapshot::should_clear_parked_cache(&entry.core.nodes[k]),
                    );
                }
            }
        } else {
            spliced.clear();
        }
    }

    /// Updates every parked entry's `SlotId`s after `LayoutStore` slot compaction.
    #[inline]
    #[doc(hidden)] pub fn remap_slots(&mut self, remap_table: &[u32]) {
        for entry in &mut self.entries {
            entry.remap_slots(remap_table);
        }
    }

    /// Removes cold entries that just became live in `flattened`/`flattened_lists`/
    /// `flattened_siblings`, promoting into `live_cores` ONLY keys actually spliced cleanly this
    /// rebuild (never after a rejected splice or fresh rebuild), releasing `PARKED` slots for
    /// non-spliced entries, and evicting any existing `live_core` whose key was rebuilt/re-flattened
    /// (e.g. a same-size edit) or non-rebuild.
    #[doc(hidden)] pub fn remove_live(
        &mut self,
        is_rebuild: bool,
        flattened: &HashMap<u64, FlattenedMemo>,
        lists: &HashMap<u64, FlattenedMemo>,
        siblings: &HashMap<SiblingSpanKey, FlattenedSiblingSpan>,
        taffy: &mut LayoutEngine,
    ) {
        let spliced: Vec<ParkedKey> = self.spliced_this_commit.borrow_mut().drain(..).collect();
        let pending = std::mem::take(&mut self.pending_targets);
        if self.entries.is_empty() && self.live_cores.is_empty() {
            self.pending_targets = pending;
            self.pending_targets.clear();
            return;
        }
        let is_live = |key: ParkedKey| match key {
            ParkedKey::Memo(id) => flattened.contains_key(&id),
            ParkedKey::List(id) => lists.contains_key(&id),
            ParkedKey::Sibling(k) => siblings.contains_key(&k),
        };
        if !self.live_cores.is_empty() {
            if !is_rebuild {
                self.live_cores.clear();
                self.live_core_bytes = 0;
            } else {
                let mut kept_live = 0usize;
                self.live_cores.retain(|&k, core| {
                    let clean = is_live(k) && (!pending.contains(&k) || spliced.contains(&k));
                    if clean { kept_live = kept_live.saturating_add(core.estimated_bytes); }
                    clean
                });
                self.live_core_bytes = kept_live;
            }
        }
        if !self.entries.is_empty() {
            let (mut kept_nodes, mut kept_bytes, mut dropped_any) = (0usize, 0usize, false);
            let mut became_live = Vec::new();
            let len = self.entries.len();
            for _ in 0..len {
                let entry = self.entries.pop_front().expect("len entries");
                let key = entry.core.key;
                let was_spliced = spliced.contains(&key);
                if is_live(key) || was_spliced {
                    dropped_any = true;
                    remove_parked_ids_from(&mut self.parked_ids, &entry.core);
                    if !was_spliced {
                        taffy.release_parked_slots(entry.id_slot_pairs());
                    } else if is_rebuild && is_live(key) {
                        became_live.push(entry.core);
                    }
                } else {
                    kept_nodes += entry.core.nodes.len();
                    kept_bytes = kept_bytes.saturating_add(entry.core.estimated_bytes);
                    self.entries.push_back(entry);
                }
            }
            self.total_nodes = kept_nodes;
            self.total_bytes = kept_bytes;
            if dropped_any {
                self.rebuild_entry_index();
            }
            let max_bytes = self.byte_budget();
            for core in became_live {
                let key = core.key;
                let bytes = core.estimated_bytes;
                let projected = self
                    .total_bytes
                    .saturating_add(self.total_nodes.saturating_mul(size_of::<SlotId>()))
                    .saturating_add(self.live_core_bytes)
                    .saturating_add(bytes)
                    .saturating_add(Self::deck_bytes_for_cap(self.entries.capacity()))
                    .saturating_add(self.index_table_bytes())
                    .saturating_add(self.ids_table_bytes())
                    .saturating_add(self.projected_live_table_bytes(self.live_cores.len() + 1));
                if self.live_cores.len() < MAX_PARKED_SUBTREES
                    && !self.live_cores.contains_key(&key)
                    && projected <= max_bytes
                {
                    self.live_core_bytes = self.live_core_bytes.saturating_add(bytes);
                    self.live_cores.insert(key, core);
                    if self.accounted_bytes() > max_bytes {
                        self.live_cores.remove(&key);
                        self.live_core_bytes = self.live_core_bytes.saturating_sub(bytes);
                        self.live_cores.shrink_to_fit();
                    }
                }
            }
        }
        self.pending_targets = pending;
        self.pending_targets.clear();
        self.shrink_aux_tables();
        self.sync_lease();
    }

    /// Drops all parked subtrees and live reuse cores, releasing their `PARKED` slots and backing
    /// storage immediately.
    #[doc(hidden)] pub fn clear(&mut self, mut layout: Option<&mut LayoutEngine>) {
        if !self.entries.is_empty() {
            debug_assert!(
                layout.is_some(),
                "ParkedSubtrees::clear dropped parked slots without LayoutEngine"
            );
            if let Some(taffy) = layout.as_deref_mut() {
                for entry in self.entries.drain(..) {
                    taffy.release_parked_slots(entry.id_slot_pairs());
                }
            }
        }
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.entry_index.clear();
        self.entry_index.shrink_to_fit();
        self.head_seq = 0;
        self.live_cores.clear();
        self.live_cores.shrink_to_fit();
        self.parked_ids.clear();
        self.parked_ids.shrink_to_fit();
        self.spliced_this_commit.borrow_mut().clear();
        self.spliced_this_commit.borrow_mut().shrink_to_fit();
        self.pending_targets.clear();
        self.pending_targets.shrink_to_fit();
        self.total_nodes = 0;
        self.total_bytes = 0;
        self.live_core_bytes = 0;
        self.lease.set(0);
    }

    #[inline]
    #[doc(hidden)] pub fn get(&self, key: ParkedKey) -> Option<&ParkedFlatSubtree> {
        let &seq = self.entry_index.get(&key)?;
        self.entries.get(seq.wrapping_sub(self.head_seq) as usize)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn len(&self) -> usize { self.entries.len() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn entry_index_len(&self) -> usize { self.entry_index.len() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn live_core_len(&self) -> usize { self.live_cores.len() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn core_reuse_count(&self) -> usize { self.core_reuses.get() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn total_nodes(&self) -> usize { self.total_nodes }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn total_bytes(&self) -> usize { self.total_bytes }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn lease_bytes(&self) -> usize { self.lease.bytes() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn splice_count(&self) -> usize { self.splices.get() }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn set_max_bytes_for_test(&mut self, limit: Option<usize>) { self.max_bytes_override = limit; }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn all_slots_parked_in(&self, taffy: &LayoutEngine) -> bool {
        self.entries.iter().all(|e| e.all_slots_parked_in(taffy))
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn retained_text_layout_count(&self) -> usize {
        self.entries.iter().flat_map(|e| e.core.nodes.iter()).filter(|n| n.text_layout().is_some()).count()
    }
}

#[inline]
fn remove_parked_ids_from(parked_ids: &mut HashMap<NodeId, u32>, core: &ParkedFlatCore) {
    for n in core.nodes.iter() {
        if n.id != NodeId(0)
            && let std::collections::hash_map::Entry::Occupied(mut occ) = parked_ids.entry(n.id)
        {
            let count = occ.get_mut();
            if *count <= 1 { occ.remove(); } else { *count -= 1; }
        }
    }
}
