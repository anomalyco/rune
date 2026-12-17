//! Runtime-owned flattened-subtree, parked-subtree, and commit-scratch storage paired with
//! [`crate::memo::MemoCache`].

#![forbid(unsafe_code)]

use super::*;

/// Runtime-owned record of the scrollport whose interior subtree passed
/// `validate_interior_subtree` on an accepted committing bounded remount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CleanScrollport {
    pub(crate) scroll_id: rune_motion::NodeId,
    pub(crate) scroll_taffy: rune_layout::SlotId,
    pub(crate) commit: u64,
    pub(crate) scroll_idx: usize,
    pub(crate) scroll_end: usize,
}

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
fn map_cap_bytes<K, V>(m: &HashMap<K, V>) -> usize {
    m.capacity()
        .saturating_mul(std::mem::size_of::<(K, V)>().saturating_add(1))
}

#[inline]
fn set_cap_bytes<T>(s: &HashSet<T>) -> usize {
    s.capacity()
        .saturating_mul(std::mem::size_of::<T>().saturating_add(1))
}

/// One window's flattened-span index, parked detached subtrees, and reusable commit scratch.
///
/// Paired with [`crate::memo::MemoCache`] on `CommitState` so `crate::memo` carries no dependency
/// on `crate::runtime::memo_reuse`.
pub(crate) struct MemoReuseCache {
    pub(crate) flattened: HashMap<u64, FlattenedMemo>,
    pub(crate) flattened_lists: HashMap<u64, FlattenedMemo>,
    pub(crate) flattened_siblings: HashMap<SiblingSpanKey, FlattenedMemo>,
    pub(crate) parked: ParkedSubtrees,
    pub(crate) park_staging: Vec<ParkedFlatSubtree>,
    pub(crate) park_staging_commit: Option<u64>,
    pub(crate) committed_text_epoch: u64,
    pub(crate) pending_scratch: Vec<PendingFlat>,
    pub(crate) reused_scratch: Vec<ReusedSpan>,
    pub(crate) skip_scratch: Vec<CleanApplySpan>,
    pub(crate) split_scratch: Vec<bool>,
    pub(crate) remount_spine: Vec<bool>,
    pub(crate) remount_old_to_new: Vec<u32>,
    pub(crate) remount_clean_scrollport: Option<CleanScrollport>,
    pub(crate) path_scratch: String,
    live_ids_scratch: HashSet<u64>,
    /// Separate lease on `rune.runtime.memo.live` for reuse map and scratch capacities.
    tables_gauge: procwatch::Lease,
    #[cfg(test)]
    pub(crate) last_reused_nodes: usize,
    #[cfg(test)]
    pub(crate) remount_last_interior_visited: usize,
}

impl Default for MemoReuseCache {
    fn default() -> Self {
        Self {
            flattened: HashMap::default(),
            flattened_lists: HashMap::default(),
            flattened_siblings: HashMap::default(),
            parked: ParkedSubtrees::default(),
            park_staging: Vec::new(),
            park_staging_commit: None,
            committed_text_epoch: 0,
            pending_scratch: Vec::new(),
            reused_scratch: Vec::new(),
            skip_scratch: Vec::new(),
            split_scratch: Vec::new(),
            remount_spine: Vec::new(),
            remount_old_to_new: Vec::new(),
            remount_clean_scrollport: None,
            path_scratch: String::new(),
            live_ids_scratch: HashSet::default(),
            tables_gauge: procwatch::Lease::empty(crate::memo::live_gauge()),
            #[cfg(test)]
            last_reused_nodes: 0,
            #[cfg(test)]
            remount_last_interior_visited: 0,
        }
    }
}

impl MemoReuseCache {
    /// Drops all cached flattened spans, parked subtrees, and reusable scratch allocations.
    pub(crate) fn clear(&mut self) {
        self.flattened = HashMap::default();
        self.flattened_lists = HashMap::default();
        self.flattened_siblings = HashMap::default();
        self.parked.clear();
        self.park_staging = Vec::new();
        self.park_staging_commit = None;
        self.pending_scratch = Vec::new();
        self.reused_scratch = Vec::new();
        self.skip_scratch = Vec::new();
        self.split_scratch = Vec::new();
        self.remount_spine = Vec::new();
        self.remount_old_to_new = Vec::new();
        self.path_scratch = String::new();
        self.live_ids_scratch = HashSet::default();
        self.remount_clean_scrollport = None;
        self.sync_tables_gauge();
    }

    /// Flushes all parked flattened subtrees and staged snapshots (called on rest/hide).
    #[inline]
    pub(crate) fn clear_parked(&mut self) {
        self.parked.clear();
        self.park_staging = Vec::new();
        self.park_staging_commit = None;
    }

    /// Whether any parked subtree currently retains a [`crate::Pixels`] handle.
    #[inline]
    pub(crate) fn has_pixels(&self) -> bool {
        self.parked.has_pixels()
    }

    fn table_and_scratch_bytes(&self) -> usize {
        map_cap_bytes(&self.flattened)
            .saturating_add(map_cap_bytes(&self.flattened_lists))
            .saturating_add(map_cap_bytes(&self.flattened_siblings))
            .saturating_add(vec_cap_bytes(&self.pending_scratch))
            .saturating_add(vec_cap_bytes(&self.reused_scratch))
            .saturating_add(vec_cap_bytes(&self.skip_scratch))
            .saturating_add(vec_cap_bytes(&self.split_scratch))
            .saturating_add(vec_cap_bytes(&self.remount_spine))
            .saturating_add(vec_cap_bytes(&self.remount_old_to_new))
            .saturating_add(self.path_scratch.capacity())
            .saturating_add(set_cap_bytes(&self.live_ids_scratch))
            .saturating_add(vec_cap_bytes(&self.park_staging))
    }

    /// Updates the `rune.runtime.memo.live` lease covering reuse maps and scratch buffers.
    #[inline]
    pub(in crate::runtime) fn sync_tables_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.tables_gauge.set(self.table_and_scratch_bytes());
        }
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn table_bytes(&self) -> usize {
        self.tables_gauge.bytes()
    }

    /// Drops `flattened`, `flattened_siblings`, `parked`, and `park_staging` entries whose
    /// `Built::id` is in `dead`.
    pub(in crate::runtime) fn evict_built_ids(&mut self, dead: &HashSet<u64>) {
        if dead.is_empty()
            || (self.flattened.is_empty()
                && self.flattened_siblings.is_empty()
                && self.parked.is_empty()
                && self.park_staging.is_empty())
        {
            return;
        }
        for &id in dead {
            self.flattened.remove(&id);
        }
        if !self.flattened_siblings.is_empty() {
            self.flattened_siblings.retain(|k, _| !dead.contains(&k.built_id));
        }
        self.parked.retain_built_ids(|id| !dead.contains(&id));
        if !self.park_staging.is_empty() {
            self.park_staging
                .retain(|entry| entry.built_id().is_none_or(|id| !dead.contains(&id)));
        }
        self.sync_tables_gauge();
    }

    /// Drops `flattened`, `flattened_siblings`, and `parked` entries whose `Built::id` is no longer
    /// present in `memo`, reusing `self.live_ids_scratch` instead of allocating a fresh `HashSet`.
    pub(in crate::runtime) fn prune_against(&mut self, memo: &crate::memo::MemoCache) {
        if self.flattened.is_empty() && self.flattened_siblings.is_empty() && self.parked.is_empty()
        {
            return;
        }
        self.live_ids_scratch.clear();
        memo.for_each_built_id(|id| {
            self.live_ids_scratch.insert(id);
        });
        self.flattened.retain(|id, _| self.live_ids_scratch.contains(id));
        self.flattened_siblings
            .retain(|key, _| self.live_ids_scratch.contains(&key.built_id));
        let live = &self.live_ids_scratch;
        self.parked.retain_built_ids(|id| live.contains(&id));
        self.live_ids_scratch.clear();
        self.sync_tables_gauge();
    }

    /// Prunes spans referencing memos dropped by [`crate::memo::MemoCache::evict_prefix`] and
    /// drops `flattened_lists` (whose `RowSource::id` keys are not keyed by `Built::id`).
    pub(in crate::runtime) fn prune_after_prefix_evict(&mut self, memo: &crate::memo::MemoCache) {
        self.prune_against(memo);
        self.flattened_lists.clear();
    }

    /// Expires parked subtrees aged past [`crate::memo::MemoCache::COLD_MAX_AGE_SECS`], prunes
    /// orphaned spans when `pruned` is true, and shrinks sparse reuse tables and scratch buffers.
    pub(in crate::runtime) fn trim_unused(
        &mut self,
        now_s: f64,
        memo: &crate::memo::MemoCache,
        pruned: bool,
    ) {
        self.parked
            .trim_unused(now_s, crate::memo::MemoCache::COLD_MAX_AGE_SECS);
        if pruned {
            self.prune_against(memo);
        }
        self.shrink_sparse();
    }

    /// Flushes parked subtrees, prunes orphaned spans when `pruned` is true, and shrinks sparse
    /// reuse tables and scratch buffers (called on rest and post-view-close cold trim).
    pub(in crate::runtime) fn rest(&mut self, memo: &crate::memo::MemoCache, pruned: bool) {
        self.clear_parked();
        if pruned {
            self.prune_against(memo);
        }
        self.shrink_sparse();
    }

    fn shrink_sparse(&mut self) {
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            let cap = (v.len().saturating_mul(2)).max(floor);
            if v.capacity() > cap {
                v.shrink_to(cap);
            }
        }
        fn clear_vec<T>(v: &mut Vec<T>, floor: usize) {
            v.clear();
            shrink_vec(v, floor);
        }
        fn shrink_map<K: Eq + std::hash::Hash, V>(m: &mut HashMap<K, V>, floor: usize) {
            let cap = m.len().saturating_add(m.len() / 4).max(floor);
            if m.capacity() > crate::runtime::hash_usable_cap(cap) {
                m.shrink_to(cap);
            }
        }
        shrink_map(&mut self.flattened, 64);
        shrink_map(&mut self.flattened_lists, 32);
        shrink_map(&mut self.flattened_siblings, 32);
        clear_vec(&mut self.pending_scratch, 32);
        clear_vec(&mut self.reused_scratch, 32);
        clear_vec(&mut self.skip_scratch, 32);
        clear_vec(&mut self.split_scratch, 64);
        clear_vec(&mut self.remount_spine, 64);
        clear_vec(&mut self.remount_old_to_new, 64);
        shrink_vec(&mut self.park_staging, 16);
        self.path_scratch.clear();
        if self.path_scratch.capacity() > 256 {
            self.path_scratch.shrink_to(256);
        }
        self.live_ids_scratch.clear();
        if self.live_ids_scratch.capacity() > 64 {
            self.live_ids_scratch.shrink_to(64);
        }
        self.sync_tables_gauge();
    }
}
