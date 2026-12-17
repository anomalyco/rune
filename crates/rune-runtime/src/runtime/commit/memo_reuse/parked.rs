//! Bounded LRU cache of detached flattened subtrees ([`ParkedSubtrees`]) owned by [`MemoReuseCache`].
//!
//! Outgoing Taffy slots are retired normally in `LayoutEngine::finish_flatten` so
//! `CommitState::layout.live_count() == present_len` (zero parked Taffy nodes retained) holds at
//! every commit boundary. Before `finish_flatten` clears unvisited slots, eligible unmounted spans
//! are snapshotted into immutable `Arc<ParkedFlatCore>` records (preserving `NodeId`s and warm
//! `CompactCache` / `box_rect` / `inset` snapshots without pinning `Rc<BrokenParagraph>`) and spliced
//! linearly back into `nodes`, `tables`, and `taffy` on a warm switch back to the same tab.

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
use data::{NestedFlat, ParkedAt, ParkedFlatCore, ParkedLayoutSnap};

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
        for n in core.nodes.iter() {
            if n.id != NodeId(0)
                && let std::collections::hash_map::Entry::Occupied(mut occ) =
                    self.parked_ids.entry(n.id)
            {
                let count = occ.get_mut();
                if *count <= 1 { occ.remove(); } else { *count -= 1; }
            }
        }
    }

    #[inline]
    fn pop_oldest(&mut self) -> Option<ParkedFlatSubtree> {
        let evicted = self.entries.pop_front()?;
        self.head_seq = self.head_seq.wrapping_add(1);
        self.entry_index.remove(&evicted.core.key);
        self.total_nodes = self.total_nodes.saturating_sub(evicted.core.nodes.len());
        self.total_bytes = self.total_bytes.saturating_sub(evicted.core.estimated_bytes);
        self.remove_parked_ids(&evicted.core);
        Some(evicted)
    }

    #[inline]
    fn pop_newest(&mut self) -> Option<ParkedFlatSubtree> {
        let evicted = self.entries.pop_back()?;
        self.entry_index.remove(&evicted.core.key);
        self.total_nodes = self.total_nodes.saturating_sub(evicted.core.nodes.len());
        self.total_bytes = self.total_bytes.saturating_sub(evicted.core.estimated_bytes);
        self.remove_parked_ids(&evicted.core);
        Some(evicted)
    }

    fn remove_by_key(&mut self, key: ParkedKey) {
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
            }
            return;
        }
        if let Some(old) = self.entries.remove(pos) {
            self.total_nodes = self.total_nodes.saturating_sub(old.core.nodes.len());
            self.total_bytes = self.total_bytes.saturating_sub(old.core.estimated_bytes);
            self.remove_parked_ids(&old.core);
            for i in pos..self.entries.len() {
                let k = self.entries[i].core.key;
                self.entry_index.insert(k, self.head_seq.wrapping_add(i as u64));
            }
        }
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
    #[doc(hidden)] pub fn park(&mut self, entry: ParkedFlatSubtree) {
        let len = entry.core.nodes.len();
        let entry_bytes = entry.core.estimated_bytes;
        let max_bytes = self.byte_budget();
        if !(MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&len)
            || entry_bytes.saturating_add(Self::deck_bytes_for_cap(1)) > max_bytes
        {
            return;
        }
        self.remove_by_key(entry.core.key);
        let projected_for = |this: &Self, next_len: usize| -> usize {
            this.total_bytes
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
            self.pop_oldest();
        }
        if self.entries.is_empty()
            && entry_bytes
                .saturating_add(self.projected_deck_bytes(1))
                .saturating_add(self.projected_index_table_bytes(1))
                .saturating_add(self.ids_table_bytes())
                > max_bytes
        {
            self.entries.shrink_to_fit();
            self.entry_index.shrink_to_fit();
            self.parked_ids.shrink_to_fit();
        }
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
            self.pop_oldest();
        }
        if self.accounted_bytes() > max_bytes {
            self.entries.shrink_to_fit();
            self.shrink_aux_tables();
        }
        if self.accounted_bytes() > max_bytes {
            self.pop_newest();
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

    /// Expires parked subtrees aged `>= max_age_s` at `now_s`, drops live-core reuse handles, and
    /// shrinks slack deck and index capacity.
    #[doc(hidden)] pub fn trim_unused(&mut self, now_s: f64, max_age_s: f64) {
        if !self.live_cores.is_empty() {
            self.clear_live_cores();
        }
        if now_s.is_finite() && !self.entries.is_empty() {
            let (mut kept_nodes, mut kept_bytes) = (0usize, 0usize);
            let mut expired = Vec::new();
            self.entries.retain_mut(|e| match e.parked_at {
                ParkedAt::Pending => {
                    e.parked_at = ParkedAt::At(now_s);
                    kept_nodes += e.core.nodes.len();
                    kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
                    true
                }
                ParkedAt::Unstamped => {
                    kept_nodes += e.core.nodes.len();
                    kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
                    true
                }
                ParkedAt::At(t) => {
                    if crate::memo::MemoCache::cold_aged(t, now_s, max_age_s) {
                        expired.push(Arc::clone(&e.core));
                        false
                    } else {
                        kept_nodes += e.core.nodes.len();
                        kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
                        true
                    }
                }
            });
            if !expired.is_empty() {
                for core in expired { self.remove_parked_ids(&core); }
                self.rebuild_entry_index();
            }
            self.total_nodes = kept_nodes;
            self.total_bytes = kept_bytes;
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

    /// Drops parked subtrees whose owning `Built::id` is no longer kept by `MemoCache`.
    #[doc(hidden)] pub fn retain_built_ids(&mut self, keep: impl Fn(u64) -> bool) {
        if self.entries.is_empty() && self.live_cores.is_empty() {
            return;
        }
        let (mut kept_nodes, mut kept_bytes) = (0usize, 0usize);
        let mut dropped = Vec::new();
        self.entries.retain(|e| {
            let ok = e.core.key.built_id().is_none_or(&keep);
            if ok {
                kept_nodes += e.core.nodes.len();
                kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
            } else {
                dropped.push(Arc::clone(&e.core));
            }
            ok
        });
        if !dropped.is_empty() {
            for core in dropped { self.remove_parked_ids(&core); }
            self.rebuild_entry_index();
        }
        self.total_nodes = kept_nodes;
        self.total_bytes = kept_bytes;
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

    /// Removes cold entries that just became live in `flattened`/`flattened_lists`/
    /// `flattened_siblings`, promoting into `live_cores` ONLY keys actually spliced cleanly this
    /// rebuild (never after a rejected splice or fresh rebuild), and evicting any existing
    /// `live_core` whose key was rebuilt/re-flattened (e.g. a same-size edit) or non-rebuild.
    #[doc(hidden)] pub fn remove_live(
        &mut self,
        is_rebuild: bool,
        flattened: &HashMap<u64, FlattenedMemo>,
        lists: &HashMap<u64, FlattenedMemo>,
        siblings: &HashMap<SiblingSpanKey, FlattenedMemo>,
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
            let (mut kept_nodes, mut kept_bytes) = (0usize, 0usize);
            let mut became_live = Vec::new();
            self.entries.retain(|e| {
                let live = is_live(e.core.key);
                if live {
                    became_live.push(Arc::clone(&e.core));
                } else {
                    kept_nodes += e.core.nodes.len();
                    kept_bytes = kept_bytes.saturating_add(e.core.estimated_bytes);
                }
                !live
            });
            self.total_nodes = kept_nodes;
            self.total_bytes = kept_bytes;
            if !became_live.is_empty() {
                self.rebuild_entry_index();
            }
            let max_bytes = self.byte_budget();
            for core in became_live {
                self.remove_parked_ids(&core);
                let key = core.key;
                if !is_rebuild || !spliced.contains(&key) {
                    continue;
                }
                let bytes = core.estimated_bytes;
                let projected = self
                    .total_bytes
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

    /// Drops all parked subtrees and live reuse cores and releases backing storage immediately.
    #[doc(hidden)] pub fn clear(&mut self) {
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
    #[doc(hidden)] pub fn all_taffy_sentinels(&self) -> bool {
        self.entries.iter().all(|e| e.core.nodes.iter().all(|n| n.taffy == PARKED_TAFFY_SENTINEL))
    }
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn retained_text_layout_count(&self) -> usize {
        self.entries.iter().flat_map(|e| e.core.nodes.iter()).filter(|n| n.text_layout().is_some()).count()
    }
}
