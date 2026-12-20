//! Runtime-owned flattened-subtree, parked-subtree, and commit-scratch storage paired with
//! [`crate::memo::MemoCache`].

#![forbid(unsafe_code)]

use super::*;

/// Runtime-owned record of the scrollport whose interior subtree passed
/// `validate_interior_subtree` on an accepted committing bounded remount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CleanScrollport {
    #[doc(hidden)] pub scroll_id: rune_motion::NodeId,
    #[doc(hidden)] pub scroll_taffy: rune_layout::SlotId,
    #[doc(hidden)] pub commit: u64,
    #[doc(hidden)] pub scroll_idx: usize,
    #[doc(hidden)] pub scroll_end: usize,
}

#[inline]
pub(super) fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
fn map_cap_bytes<K, V>(m: &HashMap<K, V>) -> usize {
    m.capacity()
        .saturating_mul(std::mem::size_of::<(K, V)>().saturating_add(1))
}

#[inline]
pub(super) fn set_cap_bytes<T>(s: &HashSet<T>) -> usize {
    s.capacity()
        .saturating_mul(std::mem::size_of::<T>().saturating_add(1))
}

/// One window's flattened-span index, parked detached subtrees, and reusable commit scratch.
///
/// Paired with [`crate::memo::MemoCache`] on `CommitState` so `crate::memo` carries no dependency
/// on `crate::runtime::memo_reuse`.
#[doc(hidden)] pub struct MemoReuseCache {
    #[doc(hidden)] pub flattened: HashMap<u64, FlattenedMemo>,
    #[doc(hidden)] pub flattened_lists: HashMap<u64, FlattenedMemo>,
    #[doc(hidden)] pub flattened_siblings: HashMap<SiblingSpanKey, FlattenedMemo>,
    #[doc(hidden)] pub parked: ParkedSubtrees,
    #[doc(hidden)] pub park_staging: Vec<ParkedFlatSubtree>,
    #[doc(hidden)] pub park_staging_commit: Option<u64>,
    #[doc(hidden)] pub park_scratch: parked::snapshot::ParkStageScratch,
    #[doc(hidden)] pub committed_text_epoch: u64,
    #[doc(hidden)] pub pending_scratch: Vec<PendingFlat>,
    #[doc(hidden)] pub reused_scratch: Vec<ReusedSpan>,
    #[doc(hidden)] pub retained_scratch: Vec<Node>,
    #[doc(hidden)] pub skip_scratch: Vec<CleanApplySpan>,
    #[doc(hidden)] pub split_scratch: Vec<bool>,
    #[doc(hidden)] pub remount_spine: Vec<bool>,
    #[doc(hidden)] pub remount_old_to_new: Vec<u32>,
    #[doc(hidden)] pub remount_clean_scrollport: Option<CleanScrollport>,
    #[doc(hidden)] pub path_scratch: String,
    pub(crate) defer_patch_undo: Vec<crate::runtime::commit::flatten::plain_reuse::DeferredTextUndo>,
    #[doc(hidden)] pub defer_patch_gen: u64,
    #[doc(hidden)] pub defer_flag_gen: u64,
    live_ids_scratch: HashSet<u64>,
    /// Separate lease on `rune.runtime.memo.live` for reuse map and scratch capacities.
    tables_gauge: procwatch::Lease,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_reused_nodes: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_reused_spans: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub remount_last_interior_visited: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub in_place_retained_splices: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_skip_spans_len: usize,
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
            park_scratch: parked::snapshot::ParkStageScratch::default(),
            committed_text_epoch: 0,
            pending_scratch: Vec::new(),
            reused_scratch: Vec::new(),
            retained_scratch: Vec::new(),
            skip_scratch: Vec::new(),
            split_scratch: Vec::new(),
            remount_spine: Vec::new(),
            remount_old_to_new: Vec::new(),
            remount_clean_scrollport: None,
            path_scratch: String::new(),
            defer_patch_undo: Vec::new(),
            defer_patch_gen: 0,
            defer_flag_gen: 0,
            live_ids_scratch: HashSet::default(),
            tables_gauge: procwatch::Lease::empty(crate::memo::live_gauge()),
            #[cfg(any(test, feature = "test-helpers"))]
            last_reused_nodes: 0,
            #[cfg(any(test, feature = "test-helpers"))]
            last_reused_spans: 0,
            #[cfg(any(test, feature = "test-helpers"))]
            remount_last_interior_visited: 0,
            #[cfg(any(test, feature = "test-helpers"))]
            in_place_retained_splices: 0,
            #[cfg(any(test, feature = "test-helpers"))]
            last_skip_spans_len: 0,
        }
    }
}

impl MemoReuseCache {
    #[inline]
    #[doc(hidden)] pub fn has_pending_defer_patches(&self) -> bool {
        !self.defer_patch_undo.is_empty()
    }

    /// Drops all cached flattened spans, parked subtrees, and reusable scratch allocations,
    /// releasing any resident detached `LayoutStore` slots owned by `parked` or `park_staging`.
    #[doc(hidden)] pub fn clear(&mut self, layout: Option<&mut LayoutEngine>) {
        self.flattened = HashMap::default();
        self.flattened_lists = HashMap::default();
        self.flattened_siblings = HashMap::default();
        self.clear_parked(layout);
        self.pending_scratch = Vec::new();
        self.reused_scratch = Vec::new();
        self.retained_scratch = Vec::new();
        self.skip_scratch = Vec::new();
        self.split_scratch = Vec::new();
        self.remount_spine = Vec::new();
        self.remount_old_to_new = Vec::new();
        self.path_scratch = String::new();
        if crate::runtime::commit::flatten::plain_reuse::commit_deferred_text_patches(&mut self.defer_patch_undo) {
            self.defer_patch_gen = self.defer_patch_gen.wrapping_add(1);
        }
        self.defer_patch_undo = Vec::new();
        self.live_ids_scratch = HashSet::default();
        self.remount_clean_scrollport = None;
        self.sync_tables_gauge();
    }

    /// Flushes all parked flattened subtrees and staged snapshots, releasing their detached
    /// `LayoutStore` slots (called on rest/hide/clear).
    #[inline]
    #[doc(hidden)] pub fn clear_parked(&mut self, mut layout: Option<&mut LayoutEngine>) {
        self.parked.clear(layout.as_deref_mut());
        if !self.park_staging.is_empty() {
            debug_assert!(
                layout.is_some(),
                "MemoReuseCache::clear_parked dropped staged parked slots without LayoutEngine"
            );
            if let Some(taffy) = layout.as_deref_mut() {
                for entry in self.park_staging.drain(..) {
                    taffy.release_staged_park_slots(entry.id_slot_pairs());
                }
            }
        }
        self.park_staging = Vec::new();
        self.park_staging_commit = None;
        self.park_scratch = parked::snapshot::ParkStageScratch::default();
    }

    /// Remaps `SlotId`s inside committed and staged parked subtrees after `LayoutStore` compaction.
    #[inline]
    #[doc(hidden)] pub fn remap_parked_slots(&mut self, remap_table: &[u32]) {
        self.parked.remap_slots(remap_table);
        for entry in &mut self.park_staging {
            entry.remap_slots(remap_table);
        }
    }

    /// Whether any parked subtree currently retains a [`crate::Pixels`] handle.
    #[inline]
    #[doc(hidden)] pub fn has_pixels(&self) -> bool {
        self.parked.has_pixels()
    }

    fn table_and_scratch_bytes(&self) -> usize {
        map_cap_bytes(&self.flattened)
            .saturating_add(map_cap_bytes(&self.flattened_lists))
            .saturating_add(map_cap_bytes(&self.flattened_siblings))
            .saturating_add(vec_cap_bytes(&self.pending_scratch))
            .saturating_add(vec_cap_bytes(&self.reused_scratch))
            .saturating_add(vec_cap_bytes(&self.retained_scratch))
            .saturating_add(vec_cap_bytes(&self.skip_scratch))
            .saturating_add(vec_cap_bytes(&self.split_scratch))
            .saturating_add(vec_cap_bytes(&self.remount_spine))
            .saturating_add(vec_cap_bytes(&self.remount_old_to_new))
            .saturating_add(self.path_scratch.capacity())
            .saturating_add(vec_cap_bytes(&self.defer_patch_undo))
            .saturating_add(set_cap_bytes(&self.live_ids_scratch))
            .saturating_add(vec_cap_bytes(&self.park_staging))
            .saturating_add(self.park_scratch.capacity_bytes())
    }

    /// Updates the `rune.runtime.memo.live` lease covering reuse maps and scratch buffers.
    #[inline]
    #[doc(hidden)] pub fn sync_tables_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.tables_gauge.set(self.table_and_scratch_bytes());
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn table_bytes(&self) -> usize {
        self.tables_gauge.bytes()
    }

    /// Drops `flattened`, `flattened_siblings`, `parked`, and `park_staging` entries whose
    /// `Built::id` is in `dead`.
    #[doc(hidden)] pub fn evict_built_ids(
        &mut self,
        dead: &HashSet<u64>,
        mut layout: Option<&mut LayoutEngine>,
    ) {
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
        self.parked.retain_built_ids(|id| !dead.contains(&id), layout.as_deref_mut());
        if !self.park_staging.is_empty() {
            self.park_staging.retain(|entry| {
                let keep = entry.built_id().is_none_or(|id| !dead.contains(&id));
                if !keep {
                    debug_assert!(
                        layout.is_some(),
                        "evict_built_ids dropped staged parked slots without LayoutEngine"
                    );
                    if let Some(taffy) = layout.as_deref_mut() {
                        taffy.release_staged_park_slots(entry.id_slot_pairs());
                    }
                }
                keep
            });
        }
        self.sync_tables_gauge();
    }

    /// Drops `flattened`, `flattened_siblings`, and `parked` entries whose `Built::id` is no longer
    /// present in `memo`, reusing `self.live_ids_scratch` instead of allocating a fresh `HashSet`.
    #[doc(hidden)] pub fn prune_against(
        &mut self,
        memo: &crate::memo::MemoCache,
        layout: Option<&mut LayoutEngine>,
    ) {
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
        self.parked.retain_built_ids(|id| live.contains(&id), layout);
        self.live_ids_scratch.clear();
        self.sync_tables_gauge();
    }

    /// Prunes spans referencing memos dropped by [`crate::memo::MemoCache::evict_prefix`] and
    /// drops `flattened_lists` (whose `RowSource::id` keys are not keyed by `Built::id`).
    #[doc(hidden)] pub fn prune_after_prefix_evict(
        &mut self,
        memo: &crate::memo::MemoCache,
        layout: Option<&mut LayoutEngine>,
    ) {
        self.prune_against(memo, layout);
        self.flattened_lists.clear();
    }

    /// Expires parked subtrees aged past [`crate::memo::MemoCache::COLD_MAX_AGE_SECS`], prunes
    /// orphaned spans when `pruned` is true, and shrinks sparse reuse tables and scratch buffers.
    #[doc(hidden)] pub fn trim_unused(
        &mut self,
        now_s: f64,
        memo: &crate::memo::MemoCache,
        pruned: bool,
        mut layout: Option<&mut LayoutEngine>,
    ) {
        self.parked
            .trim_unused(now_s, crate::memo::MemoCache::COLD_MAX_AGE_SECS, layout.as_deref_mut());
        if pruned {
            self.prune_against(memo, layout);
        }
        self.shrink_sparse();
    }

    /// Flushes parked subtrees, prunes orphaned spans when `pruned` is true, and shrinks sparse
    /// reuse tables and scratch buffers (called on rest and post-view-close cold trim).
    #[doc(hidden)] pub fn rest(
        &mut self,
        memo: &crate::memo::MemoCache,
        pruned: bool,
        mut layout: Option<&mut LayoutEngine>,
    ) {
        self.clear_parked(layout.as_deref_mut());
        if pruned {
            self.prune_against(memo, layout);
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
        clear_vec(&mut self.retained_scratch, 32);
        clear_vec(&mut self.skip_scratch, 32);
        clear_vec(&mut self.split_scratch, 64);
        clear_vec(&mut self.remount_spine, 64);
        clear_vec(&mut self.remount_old_to_new, 64);
        if crate::runtime::commit::flatten::plain_reuse::commit_deferred_text_patches(&mut self.defer_patch_undo) {
            self.defer_patch_gen = self.defer_patch_gen.wrapping_add(1);
        }
        shrink_vec(&mut self.defer_patch_undo, 0);
        shrink_vec(&mut self.park_staging, 16);
        self.path_scratch.clear();
        if self.path_scratch.capacity() > 256 {
            self.path_scratch.shrink_to(256);
        }
        self.live_ids_scratch.clear();
        if self.live_ids_scratch.capacity() > 64 {
            self.live_ids_scratch.shrink_to(64);
        }
        self.park_scratch.shrink_sparse();
        self.sync_tables_gauge();
    }
}
