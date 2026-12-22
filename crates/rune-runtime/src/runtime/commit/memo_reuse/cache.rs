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
pub(super) fn map_cap_bytes<K, V>(m: &HashMap<K, V>) -> usize {
    m.capacity()
        .saturating_mul(std::mem::size_of::<(K, V)>().saturating_add(1))
}

#[inline]
pub(super) fn set_cap_bytes<T>(s: &HashSet<T>) -> usize {
    s.capacity()
        .saturating_mul(std::mem::size_of::<T>().saturating_add(1))
}

/// One window's flattened-subtree index, parked detached subtrees, and reusable commit scratch.
///
/// Paired with [`crate::memo::MemoCache`] on `CommitState` so `crate::memo` carries no dependency
/// on `crate::runtime::memo_reuse`.
#[doc(hidden)] pub struct MemoReuseCache {
    #[doc(hidden)] pub flattened: HashMap<u64, FlattenedMemo>,
    #[doc(hidden)] pub flattened_lists: HashMap<u64, FlattenedMemo>,
    #[doc(hidden)] pub flattened_siblings: HashMap<SiblingSpanKey, FlattenedSiblingSpan>,
    #[doc(hidden)] pub parked: ParkedSubtrees,
    #[doc(hidden)] pub park_staging: Vec<ParkedFlatSubtree>,
    #[doc(hidden)] pub park_staging_commit: Option<u64>,
    #[doc(hidden)] pub park_scratch: parked::snapshot::ParkStageScratch,
    #[doc(hidden)] pub committed_text_epoch: u64,
    #[doc(hidden)] pub pending_scratch: Vec<PendingFlat>,
    #[doc(hidden)] pub split_scratch: Vec<bool>,
    #[doc(hidden)] pub remount_spine: Vec<bool>,
    #[doc(hidden)] pub remount_clean_scrollport: Option<CleanScrollport>,
    #[doc(hidden)] pub windowed_scratch: HashMap<String, crate::runtime::commit::measure::Window>,
    #[doc(hidden)] pub kept_lists_scratch: Vec<(String, Vec<bool>)>,
    pub(in crate::runtime::commit) host_shader_reads_epoch: Option<crate::runtime::commit::measure::scratch::ScratchEpoch>,
    #[doc(hidden)] pub path_scratch: String,
    pub(crate) defer_patch_undo: Vec<crate::runtime::commit::flatten::plain_reuse::DeferredTextUndo>,
    #[doc(hidden)] pub defer_patch_gen: u64,
    #[doc(hidden)] pub defer_flag_gen: u64,
    live_ids_scratch: HashSet<u64>,
    pub(crate) scroll_overflow_gen: Option<(u64, u64)>,
    /// Separate lease on `rune.runtime.memo.live` for reuse map and scratch capacities.
    tables_gauge: procwatch::Lease,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_reused_nodes: usize,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub remount_last_interior_visited: usize,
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
            split_scratch: Vec::new(),
            remount_spine: Vec::new(),
            remount_clean_scrollport: None,
            windowed_scratch: HashMap::default(),
            kept_lists_scratch: Vec::new(),
            host_shader_reads_epoch: None,
            path_scratch: String::new(),
            defer_patch_undo: Vec::new(),
            defer_patch_gen: 0,
            defer_flag_gen: 0,
            live_ids_scratch: HashSet::default(),
            scroll_overflow_gen: None,
            tables_gauge: procwatch::Lease::empty(crate::memo::live_gauge()),
            #[cfg(any(test, feature = "test-helpers"))]
            last_reused_nodes: 0,
            #[cfg(any(test, feature = "test-helpers"))]
            remount_last_interior_visited: 0,
        }
    }
}

impl MemoReuseCache {
    /// Checks out cleared per-measurement virtual-windowing scratch buffers.
    #[inline]
    pub(crate) fn take_measure_scratch(
        &mut self,
    ) -> (
        HashMap<String, crate::runtime::commit::measure::Window>,
        Vec<(String, Vec<bool>)>,
    ) {
        let mut windowed = std::mem::take(&mut self.windowed_scratch);
        windowed.clear();
        let mut kept_lists = std::mem::take(&mut self.kept_lists_scratch);
        kept_lists.clear();
        self.sync_tables_gauge();
        (windowed, kept_lists)
    }

    /// Returns transient `windowed` and `kept_lists` staging buffers after `Measurement` completes.
    #[inline]
    pub(crate) fn recycle_windowed(
        &mut self,
        mut windowed: HashMap<String, crate::runtime::commit::measure::Window>,
        mut kept_lists: Vec<(String, Vec<bool>)>,
    ) {
        if windowed.capacity() == 0 && kept_lists.capacity() == 0 {
            return;
        }
        windowed.clear();
        crate::runtime::rest::shrink_map(&mut windowed, 32);
        if windowed.capacity() > self.windowed_scratch.capacity() {
            self.windowed_scratch = windowed;
        }
        crate::runtime::rest::shrink_clear(&mut kept_lists, 32);
        if kept_lists.capacity() > self.kept_lists_scratch.capacity() {
            self.kept_lists_scratch = kept_lists;
        }
        self.sync_tables_gauge();
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_defer_patches(&self) -> bool {
        !self.defer_patch_undo.is_empty()
    }

    /// Drops all cached flattened subtrees, parked subtrees, and reusable scratch allocations,
    /// releasing any resident detached `LayoutStore` slots owned by `parked` or `park_staging`.
    #[doc(hidden)] pub fn clear(
        &mut self,
        layout: Option<&mut LayoutEngine>,
        tree: Option<&mut types::TreeState>,
        scene: Option<&mut rune_motion::Scene>,
    ) {
        self.flattened = HashMap::default();
        self.flattened_lists = HashMap::default();
        self.flattened_siblings = HashMap::default();
        self.clear_parked(layout, tree, scene);
        self.pending_scratch = Vec::new();
        self.split_scratch = Vec::new();
        self.remount_spine = Vec::new();
        self.windowed_scratch = HashMap::default();
        self.kept_lists_scratch = Vec::new();
        self.host_shader_reads_epoch = None;
        self.path_scratch = String::new();
        if crate::runtime::commit::flatten::plain_reuse::commit_deferred_text_patches(&mut self.defer_patch_undo) {
            self.defer_patch_gen = self.defer_patch_gen.wrapping_add(1);
        }
        self.defer_patch_undo = Vec::new();
        self.live_ids_scratch = HashSet::default();
        self.scroll_overflow_gen = None;
        self.remount_clean_scrollport = None;
        self.sync_tables_gauge();
    }

    /// Flushes all parked flattened subtrees and staged snapshots, releasing their detached
    /// `LayoutStore` slots (called on rest/hide/clear).
    #[inline]
    #[doc(hidden)] pub fn clear_parked(
        &mut self,
        mut layout: Option<&mut LayoutEngine>,
        mut tree: Option<&mut types::TreeState>,
        mut scene: Option<&mut rune_motion::Scene>,
    ) {
        self.parked.clear(layout.as_deref_mut(), tree.as_deref_mut(), scene.as_deref_mut());
        if !self.park_staging.is_empty() {
            debug_assert!(
                layout.is_some() && tree.is_some(),
                "MemoReuseCache::clear_parked dropped staged parked slots without LayoutEngine/TreeState"
            );
            if let (Some(taffy), Some(tree)) = (layout.as_deref_mut(), tree.as_deref_mut()) {
                let slot_buf = self.parked.slot_buf_mut();
                for entry in self.park_staging.drain(..) {
                    parked::release_staged_entry(&entry, taffy, tree, slot_buf);
                }
                slot_buf.clear();
                slot_buf.shrink_to_fit();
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

    /// Remaps every cached `NodeSlot` across `flattened`, `flattened_lists`, `flattened_siblings`,
    /// committed parked subtrees, and staged parked snapshots after `LayoutStore` compaction,
    /// dropping any live entry whose root(s) map out of bounds or to `u32::MAX`.
    #[doc(hidden)] pub fn remap_all_slots(&mut self, table: &[u32]) {
        let remap_memo = |map: &mut HashMap<u64, FlattenedMemo>| {
            map.retain(|_, flat| {
                if let Some(&new_s) = table.get(flat.root_slot)
                    && new_s != u32::MAX
                {
                    flat.root_slot = new_s as types::NodeSlot;
                    true
                } else {
                    false
                }
            });
        };
        remap_memo(&mut self.flattened);
        remap_memo(&mut self.flattened_lists);
        self.flattened_siblings.retain(|_, span| {
            if span.roots.is_empty() {
                return false;
            }
            for r in span.roots.iter_mut() {
                let Some(&new_s) = table.get(*r) else {
                    return false;
                };
                if new_s == u32::MAX {
                    return false;
                }
                *r = new_s as types::NodeSlot;
            }
            true
        });
        self.remap_parked_slots(table);
    }

    /// Retains only cached flattened entries whose root slot(s) are still present in `tree` with
    /// matching `NodeId`(s).
    #[doc(hidden)] pub fn evict_dead_roots(&mut self, tree: &types::TreeState) {
        self.flattened.retain(|_, flat| {
            tree.is_present(flat.root_slot) && tree.node(flat.root_slot).id == flat.root_id
        });
        self.flattened_lists.retain(|_, flat| {
            tree.is_present(flat.root_slot) && tree.node(flat.root_slot).id == flat.root_id
        });
        self.flattened_siblings.retain(|_, span| {
            !span.roots.is_empty()
                && span.roots.len() == span.root_ids.len()
                && span
                    .roots
                    .iter()
                    .zip(span.root_ids.iter())
                    .all(|(&r, &id)| tree.is_present(r) && tree.node(r).id.0 == id)
        });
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
            .saturating_add(vec_cap_bytes(&self.split_scratch))
            .saturating_add(vec_cap_bytes(&self.remount_spine))
            .saturating_add(map_cap_bytes(&self.windowed_scratch))
            .saturating_add(vec_cap_bytes(&self.kept_lists_scratch))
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
        mut tree: Option<&mut types::TreeState>,
        scene: Option<&mut rune_motion::Scene>,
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
        self.parked.retain_built_ids(
            |id| !dead.contains(&id),
            layout.as_deref_mut(),
            tree.as_deref_mut(),
            scene,
        );
        if !self.park_staging.is_empty() {
            let slot_buf = self.parked.slot_buf_mut();
            self.park_staging.retain(|entry| {
                let keep = entry.built_id().is_none_or(|id| !dead.contains(&id));
                if !keep {
                    debug_assert!(
                        layout.is_some() && tree.is_some(),
                        "evict_built_ids dropped staged parked slots without LayoutEngine/TreeState"
                    );
                    if let (Some(taffy), Some(tree)) = (layout.as_deref_mut(), tree.as_deref_mut()) {
                        parked::release_staged_entry(entry, taffy, tree, slot_buf);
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
        tree: Option<&mut types::TreeState>,
        scene: Option<&mut rune_motion::Scene>,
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
        self.parked.retain_built_ids(|id| live.contains(&id), layout, tree, scene);
        self.live_ids_scratch.clear();
        self.sync_tables_gauge();
    }

    /// Prunes entries referencing memos dropped by [`crate::memo::MemoCache::evict_prefix`] and
    /// drops `flattened_lists` (whose `RowSource::id` keys are not keyed by `Built::id`).
    #[doc(hidden)] pub fn prune_after_prefix_evict(
        &mut self,
        memo: &crate::memo::MemoCache,
        layout: Option<&mut LayoutEngine>,
        tree: Option<&mut types::TreeState>,
        scene: Option<&mut rune_motion::Scene>,
    ) {
        self.prune_against(memo, layout, tree, scene);
        self.flattened_lists.clear();
    }

    /// Expires parked subtrees aged past [`crate::memo::MemoCache::COLD_MAX_AGE_SECS`], prunes
    /// orphaned entries when `pruned` is true, and shrinks sparse reuse tables and scratch buffers.
    #[doc(hidden)] pub fn trim_unused(
        &mut self,
        now_s: f64,
        memo: &crate::memo::MemoCache,
        pruned: bool,
        mut layout: Option<&mut LayoutEngine>,
        mut tree: Option<&mut types::TreeState>,
        mut scene: Option<&mut rune_motion::Scene>,
    ) {
        self.parked.trim_unused(
            now_s,
            crate::memo::MemoCache::COLD_MAX_AGE_SECS,
            layout.as_deref_mut(),
            tree.as_deref_mut(),
            scene.as_deref_mut(),
        );
        if pruned {
            self.prune_against(memo, layout, tree, scene);
        }
        self.shrink_sparse();
    }

    /// Flushes parked subtrees, prunes orphaned entries when `pruned` is true, and shrinks sparse
    /// reuse tables and scratch buffers (called on rest and post-view-close cold trim).
    #[doc(hidden)] pub fn rest(
        &mut self,
        memo: &crate::memo::MemoCache,
        pruned: bool,
        mut layout: Option<&mut LayoutEngine>,
        mut tree: Option<&mut types::TreeState>,
        mut scene: Option<&mut rune_motion::Scene>,
    ) {
        self.clear_parked(layout.as_deref_mut(), tree.as_deref_mut(), scene.as_deref_mut());
        if pruned {
            self.prune_against(memo, layout, tree, scene);
        }
        self.shrink_sparse();
    }

    /// Advances cached generation stamps across an identity-only `nodes_gen` bump from
    /// `RuntimeCore::measurement` (`advance_measure_nodes_gen`), advancing `scroll_overflow_gen`
    /// only when `live_layout_gen` also matches.
    #[inline]
    pub(crate) fn on_identity_nodes_gen(
        &mut self,
        before_gen: u64,
        after_gen: u64,
        live_layout_gen: Option<u64>,
    ) {
        if let Some(live_gen) = live_layout_gen
            && self.scroll_overflow_gen == Some((before_gen, live_gen))
        {
            self.scroll_overflow_gen = Some((after_gen, live_gen));
        }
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
        clear_vec(&mut self.split_scratch, 64);
        clear_vec(&mut self.remount_spine, 64);
        self.windowed_scratch.clear();
        shrink_map(&mut self.windowed_scratch, 8);
        clear_vec(&mut self.kept_lists_scratch, 8);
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

#[cfg(test)]
#[path = "cache_tests.rs"]
mod cache_tests;
