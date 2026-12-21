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

/// Cached index of [`MemoReuseCache::flattened`] keys overlapping one same-size in-place
/// `RetainedRegion` slice, letting repeated splices update only interior entries instead of
/// scanning every exterior memo in the window.
struct InPlaceMemoIndex {
    nodes_gen: u64,
    container_idx: usize,
    end: usize,
    flattened_len: usize,
    flattened_lists_len: usize,
    flattened_siblings_len: usize,
    interior_memos: Vec<u64>,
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
    #[doc(hidden)] pub origins_scratch: Vec<[f32; 2]>,
    #[doc(hidden)] pub overrides_scratch: HashMap<NodeId, MRect>,
    #[doc(hidden)] pub retained_origins_scratch: Vec<[f32; 2]>,
    #[doc(hidden)] pub windowed_scratch: HashMap<String, crate::runtime::commit::measure::Window>,
    #[doc(hidden)] pub kept_lists_scratch: Vec<(String, Vec<bool>)>,
    pub(in crate::runtime::commit) host_shader_reads_epoch: Option<crate::runtime::commit::measure::scratch::ScratchEpoch>,
    #[doc(hidden)] pub path_scratch: String,
    pub(crate) defer_patch_undo: Vec<crate::runtime::commit::flatten::plain_reuse::DeferredTextUndo>,
    #[doc(hidden)] pub defer_patch_gen: u64,
    #[doc(hidden)] pub defer_flag_gen: u64,
    live_ids_scratch: HashSet<u64>,
    in_place_memo_index: Option<InPlaceMemoIndex>,
    pub(crate) scroll_overflow_gen: Option<(u64, u64)>,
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
    #[doc(hidden)] pub in_place_memo_index_hits: u64,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub in_place_scroll_overflow_skips: u64,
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
            origins_scratch: Vec::new(),
            overrides_scratch: HashMap::default(),
            retained_origins_scratch: Vec::new(),
            windowed_scratch: HashMap::default(),
            kept_lists_scratch: Vec::new(),
            host_shader_reads_epoch: None,
            path_scratch: String::new(),
            defer_patch_undo: Vec::new(),
            defer_patch_gen: 0,
            defer_flag_gen: 0,
            live_ids_scratch: HashSet::default(),
            in_place_memo_index: None,
            scroll_overflow_gen: None,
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
            in_place_memo_index_hits: 0,
            #[cfg(any(test, feature = "test-helpers"))]
            in_place_scroll_overflow_skips: 0,
            #[cfg(any(test, feature = "test-helpers"))]
            last_skip_spans_len: 0,
        }
    }
}

impl MemoReuseCache {
    /// Checks out cleared per-measurement geometry and virtual-windowing scratch buffers.
    #[inline]
    pub(crate) fn take_measure_scratch(
        &mut self,
    ) -> (
        Vec<[f32; 2]>,
        HashMap<NodeId, MRect>,
        HashMap<String, crate::runtime::commit::measure::Window>,
        Vec<(String, Vec<bool>)>,
    ) {
        let mut origins = std::mem::take(&mut self.origins_scratch);
        origins.clear();
        let mut overrides = std::mem::take(&mut self.overrides_scratch);
        overrides.clear();
        let mut windowed = std::mem::take(&mut self.windowed_scratch);
        windowed.clear();
        let mut kept_lists = std::mem::take(&mut self.kept_lists_scratch);
        kept_lists.clear();
        self.sync_tables_gauge();
        (origins, overrides, windowed, kept_lists)
    }

    /// Checks out a cleared in-place retained-origins staging buffer and updates `tables_gauge`.
    #[inline]
    pub(crate) fn take_retained_origins_scratch(&mut self) -> Vec<[f32; 2]> {
        let mut origins = std::mem::take(&mut self.retained_origins_scratch);
        origins.clear();
        self.sync_tables_gauge();
        origins
    }

    /// Returns displaced `root_origins` / `local_overrides` buffers for reuse on the next commit.
    #[inline]
    pub(crate) fn recycle_geom_scratch(
        &mut self,
        mut origins: Vec<[f32; 2]>,
        mut overrides: HashMap<NodeId, MRect>,
        in_place_origins: bool,
    ) {
        if origins.capacity() == 0 && overrides.capacity() == 0 {
            return;
        }
        origins.clear();
        if in_place_origins {
            if origins.capacity() > 4096 {
                origins.shrink_to(4096);
            }
            if origins.capacity() > self.retained_origins_scratch.capacity() {
                self.retained_origins_scratch = origins;
            }
        } else if origins.capacity() > self.origins_scratch.capacity() {
            self.origins_scratch = origins;
        }
        overrides.clear();
        if overrides.capacity() > self.overrides_scratch.capacity() {
            self.overrides_scratch = overrides;
        }
        self.sync_tables_gauge();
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
        self.origins_scratch = Vec::new();
        self.overrides_scratch = HashMap::default();
        self.retained_origins_scratch = Vec::new();
        self.windowed_scratch = HashMap::default();
        self.kept_lists_scratch = Vec::new();
        self.host_shader_reads_epoch = None;
        self.path_scratch = String::new();
        if crate::runtime::commit::flatten::plain_reuse::commit_deferred_text_patches(&mut self.defer_patch_undo) {
            self.defer_patch_gen = self.defer_patch_gen.wrapping_add(1);
        }
        self.defer_patch_undo = Vec::new();
        self.live_ids_scratch = HashSet::default();
        self.in_place_memo_index = None;
        self.scroll_overflow_gen = None;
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
            .saturating_add(vec_cap_bytes(&self.origins_scratch))
            .saturating_add(map_cap_bytes(&self.overrides_scratch))
            .saturating_add(vec_cap_bytes(&self.retained_origins_scratch))
            .saturating_add(map_cap_bytes(&self.windowed_scratch))
            .saturating_add(vec_cap_bytes(&self.kept_lists_scratch))
            .saturating_add(self.path_scratch.capacity())
            .saturating_add(vec_cap_bytes(&self.defer_patch_undo))
            .saturating_add(set_cap_bytes(&self.live_ids_scratch))
            .saturating_add(
                self.in_place_memo_index
                    .as_ref()
                    .map_or(0, |idx| vec_cap_bytes(&idx.interior_memos)),
            )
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
        let prev_fl = self.flattened.len();
        let prev_fls = self.flattened_siblings.len();
        for &id in dead {
            self.flattened.remove(&id);
        }
        if !self.flattened_siblings.is_empty() {
            self.flattened_siblings.retain(|k, _| !dead.contains(&k.built_id));
        }
        if let Some(idx) = self.in_place_memo_index.as_mut() {
            if idx.flattened_len == prev_fl && idx.flattened_siblings_len == prev_fls {
                if !idx.interior_memos.is_empty() {
                    idx.interior_memos.retain(|id| !dead.contains(id));
                }
                idx.flattened_len = self.flattened.len();
                idx.flattened_siblings_len = self.flattened_siblings.len();
            } else {
                self.in_place_memo_index = None;
            }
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
        self.in_place_memo_index = None;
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
        self.in_place_memo_index = None;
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

    /// Advances cached in-place generation stamps across an identity-only `nodes_gen` bump from
    /// `RuntimeCore::measurement` (`advance_measure_nodes_gen`), leaving stale stamps untouched
    /// and advancing `scroll_overflow_gen` only when `live_layout_gen` also matches.
    #[inline]
    pub(crate) fn on_identity_nodes_gen(
        &mut self,
        before_gen: u64,
        after_gen: u64,
        live_layout_gen: Option<u64>,
    ) {
        if let Some(idx) = self.in_place_memo_index.as_mut()
            && idx.nodes_gen == before_gen
        {
            idx.nodes_gen = after_gen;
        }
        if let Some(live_gen) = live_layout_gen
            && self.scroll_overflow_gen == Some((before_gen, live_gen))
        {
            self.scroll_overflow_gen = Some((after_gen, live_gen));
        }
    }

    /// Commits flattened memo spans for a same-size in-place `RetainedRegion` splice where
    /// `[0..start)` and `[end..present_len)` kept their indices and `frozen_texts` is empty.
    /// When the cached [`InPlaceMemoIndex`] matches `(prev_nodes_gen, container_idx, end)` and
    /// map lengths, only entries overlapping `start..end` are checked and inserted, avoiding an
    /// `O(M)` scan over untouched exterior memos.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_in_place_flattened(
        &mut self,
        nodes: &[Node],
        present_len: usize,
        prev_nodes_gen: u64,
        cur_nodes_gen: u64,
        container_idx: usize,
        start: usize,
        end: usize,
        pending: Option<Vec<PendingFlat>>,
        mut reused: Vec<ReusedSpan>,
    ) {
        let cache_hit = self.in_place_memo_index.as_ref().is_some_and(|idx| {
            idx.nodes_gen == prev_nodes_gen
                && idx.container_idx == container_idx
                && idx.end == end
                && idx.flattened_len == self.flattened.len()
                && idx.flattened_lists_len == self.flattened_lists.len()
                && idx.flattened_siblings_len == self.flattened_siblings.len()
        });
        if cache_hit && let Some(mut pending) = pending {
            if crate::runtime::commit::flatten::plain_reuse::commit_deferred_text_patches(
                &mut self.defer_patch_undo,
            ) {
                self.defer_patch_gen = self.defer_patch_gen.wrapping_add(1);
            }
            self.parked.clear_pending_targets();
            #[cfg(any(test, feature = "test-helpers"))]
            {
                self.in_place_memo_index_hits = self.in_place_memo_index_hits.saturating_add(1);
                self.last_reused_spans = reused.len();
                self.last_reused_nodes = reused
                    .iter()
                    .map(|s| {
                        nodes
                            .get(s.new_start..s.new_start + s.len)
                            .map_or(0, |slice| slice.iter().filter(|n| !n.rebuilt()).count())
                    })
                    .sum();
            }
            let Some(mut idx) = self.in_place_memo_index.take() else {
                unreachable!("in_place_memo_index verified present");
            };
            if reused.iter().any(|s| s.len == 0) {
                reused.retain(|s| s.len > 0);
            }
            if !reused
                .windows(2)
                .all(|w| w[0].old_start + w[0].len <= w[1].old_start)
            {
                rune_core::sort::small_sort_unstable_by(&mut reused, |a, b| {
                    a.old_start < b.old_start
                });
            }
            let present_nodes = &nodes[..present_len.min(nodes.len())];
            idx.interior_memos.retain(|id| {
                let keep = self.flattened.get(id).is_some_and(|flat| {
                    let pos = reused.partition_point(|s| s.old_start <= flat.start);
                    if pos == 0 {
                        return false;
                    }
                    let span = &reused[pos - 1];
                    let flat_end = flat.start.saturating_add(flat.len);
                    if !span.same_path
                        || span.new_start != span.old_start
                        || flat_end > span.old_start.saturating_add(span.len)
                        || flat_end > present_nodes.len()
                    {
                        return false;
                    }
                    !(flat_end < present_nodes.len()
                        && present_nodes[flat_end]
                            .parent()
                            .is_some_and(|p| p >= flat.start))
                });
                if !keep {
                    self.flattened.remove(id);
                }
                keep
            });
            let mut keep_index = true;
            for p in pending.drain(..) {
                if p.len == 0 || p.start + p.len > present_len {
                    continue;
                }
                let slice = &nodes[p.start..p.start + p.len];
                let flat = FlattenedMemo {
                    start: p.start,
                    len: p.len,
                    root_id: slice[0].id,
                    last_id: slice[p.len - 1].id,
                    inherited: p.inherited,
                    hover_within: p.hover_within,
                    flags: FlattenedMemo::slice_flags(slice),
                };
                self.parked.note_pending_target(p.target);
                match p.target {
                    FlatTarget::Memo(id) => {
                        let prev = self.flattened.insert(id, flat);
                        if p.start >= start && p.start + p.len <= end {
                            if prev.is_none() || !idx.interior_memos.contains(&id) {
                                idx.interior_memos.push(id);
                            }
                        } else {
                            keep_index = false;
                        }
                    }
                    FlatTarget::List(id) => {
                        self.flattened_lists.insert(id, flat);
                        keep_index = false;
                    }
                    FlatTarget::Sibling(key) => {
                        self.flattened_siblings.insert(key, flat);
                        keep_index = false;
                    }
                }
            }
            if keep_index {
                idx.nodes_gen = cur_nodes_gen;
                idx.flattened_len = self.flattened.len();
                idx.flattened_lists_len = self.flattened_lists.len();
                idx.flattened_siblings_len = self.flattened_siblings.len();
                #[cfg(debug_assertions)]
                {
                    let overlaps = |f: &FlattenedMemo| {
                        f.start < end && f.start.saturating_add(f.len) > container_idx
                    };
                    debug_assert!(!self.flattened_lists.values().any(overlaps));
                    debug_assert!(!self.flattened_siblings.values().any(overlaps));
                    for (&id, f) in &self.flattened {
                        if overlaps(f) {
                            debug_assert!(f.start >= start && f.start + f.len <= end);
                            debug_assert!(idx.interior_memos.contains(&id));
                        }
                    }
                }
                self.in_place_memo_index = Some(idx);
            }
            reused.clear();
            self.pending_scratch = pending;
            self.reused_scratch = reused;
            return;
        }
        self.in_place_memo_index = None;
        self.commit_flattened_with_frozen(nodes, present_len, pending, reused, None);
        if self.flattened.is_empty()
            && self.flattened_lists.is_empty()
            && self.flattened_siblings.is_empty()
        {
            return;
        }
        let overlaps = |f: &FlattenedMemo| {
            f.start < end && f.start.saturating_add(f.len) > container_idx
        };
        if self.flattened_lists.values().any(overlaps)
            || self.flattened_siblings.values().any(overlaps)
        {
            return;
        }
        let mut interior_memos = Vec::new();
        for (&id, f) in &self.flattened {
            if overlaps(f) {
                if f.start < start || f.start.saturating_add(f.len) > end {
                    return;
                }
                interior_memos.push(id);
            }
        }
        self.in_place_memo_index = Some(InPlaceMemoIndex {
            nodes_gen: cur_nodes_gen,
            container_idx,
            end,
            flattened_len: self.flattened.len(),
            flattened_lists_len: self.flattened_lists.len(),
            flattened_siblings_len: self.flattened_siblings.len(),
            interior_memos,
        });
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
        clear_vec(&mut self.origins_scratch, 64);
        self.overrides_scratch.clear();
        shrink_map(&mut self.overrides_scratch, 16);
        clear_vec(&mut self.retained_origins_scratch, 32);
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
        self.in_place_memo_index = None;
        self.park_scratch.shrink_sparse();
        self.sync_tables_gauge();
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod cache_tests;
