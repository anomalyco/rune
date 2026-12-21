//! Snapshotting eligible unmounted flattened memo/list/sibling spans into `Arc<ParkedFlatCore>`
//! before `LayoutEngine::finish_flatten` clears outgoing Taffy slots.

#![forbid(unsafe_code)]

mod cold;

use crate::el::virtual_list::VirtualList;

use super::check::{
    attach_taffy_children, is_descendant_path, scope_eq, under_mounted_virtual_list,
    validate_flat_slice, virtual_has_offscreen_focus_or_pin,
};
use super::*;

#[inline]
pub(super) fn should_clear_parked_cache(node: &Node) -> bool {
    !attach_taffy_children(node)
        || node.text_spec().is_some_and(super::super::super::inline::has_auto_line_widgets)
}

#[cold] #[inline(never)]
fn release_park_staging(staging: &mut Vec<ParkedFlatSubtree>, taffy: &mut LayoutEngine) {
    for entry in staging.drain(..) {
        taffy.release_staged_park_slots(entry.id_slot_pairs());
    }
}

#[cold] #[inline(never)]
fn live_core_virtuals_match(
    core: &ParkedFlatCore, flat_start: usize, slice: &[Node], old_nodes: &[Node],
    taffy: &LayoutEngine, virtuals: &HashMap<String, VirtualList>,
) -> bool {
    let has_nested = core.virtuals.iter().any(|vm| vm.nested.is_some());
    let mut vlist_ks: Vec<usize> =
        if has_nested { Vec::with_capacity(core.virtuals.len()) } else { Vec::new() };
    let mut scan_k = 0usize;
    for (vi, vm) in core.virtuals.iter().enumerate() {
        let Some(v) = virtuals.get(vm.path.as_ref()) else { return false; };
        if !v.indexed
            || v.mounted.as_ref() != Some(&vm.mounted)
            || !v.mounted_indices().map(|i| v.keys[i].as_str()).eq(vm.mounted_keys.iter().map(AsRef::as_ref))
            || v.measured_env() != Some(vm.measured_env)
            || v.has_unhydrated_prefix()
            || vm.deferred_row_range != v.has_deferred_overscan_fill().then(|| v.mounted_row_range())
            || v.reveal_selected.is_some()
            || v.scroll_path.as_str() != vm.scroll_path.as_ref()
            || v.top.to_bits() != vm.top.to_bits()
            || v.horizontal != vm.horizontal
            || v.grid_cols != vm.grid_cols
            || !scope_eq(&v.selection.scope, &vm.selection_scope)
            || virtual_has_offscreen_focus_or_pin(v)
            || !vm.row_reads.hold()
            || !v.row_reads.hold()
            || vm.deps_gen != cold::virtual_deps_gen(v)
        {
            return false;
        }
        if has_nested {
            let Some(rel) = slice[scan_k..].iter().position(|n| n.virtual_list()) else {
                return false;
            };
            let k = scan_k + rel;
            scan_k = k + 1;
            if slice[k].path.as_str() != vm.path.as_ref() { return false; }
            if let Some(nm) = vm.nested.as_deref() {
                let Some(outer_idx) = core.virtuals[..vi]
                    .iter()
                    .position(|o| is_descendant_path(vm.path.as_ref(), o.path.as_ref()))
                else {
                    return false;
                };
                let outer = &core.virtuals[outer_idx];
                let nested_ctx = cold::NestedMetaCtx {
                    old_nodes, taffy, virtuals,
                    outer_scroll_path: outer.scroll_path.as_ref(),
                    outer_horizontal: outer.horizontal,
                };
                let Some(live_nm) = cold::capture_nested_meta(
                    flat_start, k, vlist_ks[outer_idx], v, &nested_ctx,
                ) else {
                    return false;
                };
                if !nm.matches(&live_nm) { return false; }
            }
            vlist_ks.push(k);
        }
    }
    true
}

#[inline(never)]
fn live_core_matches(
    core: &ParkedFlatCore, key: ParkedKey, flat: &FlattenedMemo, old_nodes: &[Node],
    taffy: &LayoutEngine, virtuals: &HashMap<String, VirtualList>, outgoing_epoch: u64,
) -> bool {
    let Some(end) = flat.start.checked_add(flat.len) else { return false; };
    if core.root_id != flat.root_id
        || core.nodes.len() != flat.len
        || core.inherited != flat.inherited
        || core.hover_within != flat.hover_within
        || core.text_epoch != outgoing_epoch
        || core.scale_bits != flat.inherited.scale_bits
        || flat.start == 0
        || end > old_nodes.len()
    {
        return false;
    }
    let slice = &old_nodes[flat.start..end];
    if slice[0].id != flat.root_id || slice[flat.len - 1].id != flat.last_id { return false; }
    let Some(old_parent) = slice[0].parent() else { return false; };
    if old_parent >= flat.start { return false; }
    let is_sibling = matches!(key, ParkedKey::Sibling(_));

    for (k, old) in slice.iter().enumerate() {
        let pnode = &core.nodes[k];
        if old.is_moved_stub()
            || old.is_secure()
            || old.in_secure()
            || old.id != pnode.id
            || old.epoch != pnode.epoch
            || old.path != pnode.path
            || (old.has_text() && old.text_epoch() != outgoing_epoch)
            || !taffy.can_reuse(old.id.0, old.taffy)
        {
            return false;
        }
        let expected_parent = match old.parent() {
            Some(p) if p == old_parent && (k == 0 || is_sibling) => None,
            Some(p) if p >= flat.start && p < flat.start + k => Some(p - flat.start),
            _ => return false,
        };
        if expected_parent != pnode.parent() { return false; }
        if core.has_pixel_aspect
            && !old.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
                old.vis.pixels.as_ref()
                    .is_some_and(|p| super::super::super::flatten::pixel_ratio(p) == r)
            })
        {
            return false;
        }
    }

    core.virtuals.is_empty()
        || live_core_virtuals_match(core, flat.start, slice, old_nodes, taffy, virtuals)
}

struct SortedSpan {
    start: usize,
    len: usize,
    target: FlatTarget,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
}

/// Reusable scratch buffers owned by [`MemoReuseCache`] for [`stage_unmounted_for_park`].
///
/// Cleared on every return via `ClearScratchOnDrop` while retaining backing capacity across tab
/// switches; `MemoReuseCache::trim_unused` shrinks sparse tables back to small floors and
/// `MemoReuseCache::{clear_parked, clear}` drops them completely.
#[derive(Default)]
#[doc(hidden)] pub struct ParkStageScratch {
    pending_keys: HashSet<ParkedKey>,
    candidates: Vec<(ParkedKey, usize, usize)>,
    all_spans: Vec<SortedSpan>,
    wanted_ids: HashSet<u64>,
    memo_owned: HashSet<usize>,
    local_seen: HashSet<usize>,
    probe_seen: HashSet<usize>,
}

impl ParkStageScratch {
    #[inline]
    fn is_all_empty(&self) -> bool {
        self.pending_keys.is_empty()
            && self.candidates.is_empty()
            && self.all_spans.is_empty()
            && self.wanted_ids.is_empty()
            && self.memo_owned.is_empty()
            && self.local_seen.is_empty()
            && self.probe_seen.is_empty()
    }

    #[inline]
    fn clear_non_empty(&mut self) {
        if !self.is_all_empty() {
            self.clear_non_empty_cold();
        }
    }

    #[cold] #[inline(never)]
    fn clear_non_empty_cold(&mut self) {
        if !self.pending_keys.is_empty() { self.pending_keys.clear(); }
        self.candidates.clear();
        self.all_spans.clear();
        if !self.wanted_ids.is_empty() { self.wanted_ids.clear(); }
        if !self.memo_owned.is_empty() { self.memo_owned.clear(); }
        if !self.local_seen.is_empty() { self.local_seen.clear(); }
        if !self.probe_seen.is_empty() { self.probe_seen.clear(); }
    }

    #[inline]
    #[doc(hidden)] pub fn capacity_bytes(&self) -> usize {
        use super::super::cache::{set_cap_bytes, vec_cap_bytes};
        set_cap_bytes(&self.pending_keys)
            .saturating_add(vec_cap_bytes(&self.candidates))
            .saturating_add(vec_cap_bytes(&self.all_spans))
            .saturating_add(set_cap_bytes(&self.wanted_ids))
            .saturating_add(set_cap_bytes(&self.memo_owned))
            .saturating_add(set_cap_bytes(&self.local_seen))
            .saturating_add(set_cap_bytes(&self.probe_seen))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool { self.is_all_empty() }

    #[cold] #[inline(never)]
    pub(crate) fn shrink_sparse(&mut self) {
        #[cold] #[inline(never)]
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            v.clear();
            if v.capacity() > floor { v.shrink_to(floor); }
        }
        #[cold] #[inline(never)]
        fn shrink_set<T: Eq + std::hash::Hash>(s: &mut HashSet<T>, floor: usize) {
            if !s.is_empty() { s.clear(); }
            if s.capacity() > crate::runtime::hash_usable_cap(floor) { s.shrink_to(floor); }
        }
        shrink_set(&mut self.pending_keys, 32);
        shrink_vec(&mut self.candidates, 32);
        shrink_vec(&mut self.all_spans, 64);
        shrink_set(&mut self.wanted_ids, 32);
        shrink_set(&mut self.memo_owned, 64);
        shrink_set(&mut self.local_seen, 64);
        shrink_set(&mut self.probe_seen, 16);
    }
}

struct ClearScratchOnDrop<'a>(&'a mut ParkStageScratch);

impl Drop for ClearScratchOnDrop<'_> {
    #[inline]
    fn drop(&mut self) { self.0.clear_non_empty(); }
}

#[cold] #[inline(never)]
fn fill_pending(pending: &[PendingFlat], set: &mut HashSet<ParkedKey>) {
    if set.is_empty() {
        for p in pending {
            set.insert(ParkedKey::from_flat_target(p.target));
        }
    }
}

#[cold] #[inline(never)]
fn retain_retry_staging(
    park_staging: &mut Vec<ParkedFlatSubtree>, pending: &[PendingFlat],
    pending_keys: &mut HashSet<ParkedKey>, taffy: &mut LayoutEngine,
) {
    fill_pending(pending, pending_keys);
    let pending_keys = &*pending_keys;
    park_staging.retain(|entry| {
        let keep = !pending_keys.contains(&entry.core.key)
            && !taffy.is_used_this_commit(entry.core.root_id.0)
            && entry.all_slots_staged_in(taffy);
        if !keep {
            taffy.release_staged_park_slots(entry.id_slot_pairs());
        }
        keep
    });
}

#[cfg(feature = "text-full")]
#[cold] #[inline(never)]
fn promote_slice_layouts(text: &mut crate::text::TextSystem, slice: &[Node]) {
    for old in slice {
        if old.has_text()
            && let Some(laid) = old.text_layout()
        {
            text.promote_layout(laid);
        }
    }
}

#[cfg(not(feature = "text-full"))]
#[inline]
fn promote_slice_layouts(_text: &mut crate::text::TextSystem, _slice: &[Node]) {}

#[cold] #[inline(never)]
fn collect_nested_spans(
    sorted_spans: &[SortedSpan], outer_key: ParkedKey, start: usize, end: usize,
) -> Box<[NestedFlat]> {
    let outer_target = outer_key.flat_target();
    let first = sorted_spans.partition_point(|s| s.start < start);
    let mut nested = Vec::new();
    for s in &sorted_spans[first..] {
        if s.start >= end { break; }
        if s.target != outer_target && s.len > 0 && s.start + s.len <= end {
            nested.push(NestedFlat {
                target: s.target,
                offset: (s.start - start) as u32,
                len: s.len as u32,
                inherited: s.inherited,
                hover_within: s.hover_within,
            });
        }
    }
    nested.into_boxed_slice()
}

struct StageEnv<'a> {
    flattened: &'a HashMap<u64, FlattenedMemo>,
    flattened_lists: &'a HashMap<u64, FlattenedMemo>,
    flattened_siblings: &'a HashMap<SiblingSpanKey, FlattenedMemo>,
    parked: &'a ParkedSubtrees,
    memo: &'a crate::memo::MemoCache,
    old_live: &'a [Node],
    tables: &'a types::NodeTables,
    pending: &'a [PendingFlat],
    virtuals: &'a HashMap<String, VirtualList>,
    outgoing_epoch: u64,
}

#[cold] #[inline(never)]
fn stage_candidates(
    env: &StageEnv<'_>, park_staging: &mut Vec<ParkedFlatSubtree>,
    scratch: &mut ParkStageScratch, taffy: &mut LayoutEngine, text: &mut crate::text::TextSystem,
) {
    fill_pending(env.pending, &mut scratch.pending_keys);
    let pending_keys = &scratch.pending_keys;
    scratch.candidates.retain(|&(key, _, _)| {
        !pending_keys.contains(&key) && !park_staging.iter().any(|e| e.core.key == key)
    });
    if scratch.candidates.is_empty() { return; }

    // Build one sorted span index for O(M log M) nested-span lookup.
    scratch
        .all_spans
        .reserve(env.flattened.len() + env.flattened_lists.len() + env.flattened_siblings.len());
    let mut push_span = |target: FlatTarget, nf: &FlattenedMemo| {
        if nf.len > 0 {
            scratch.all_spans.push(SortedSpan {
                start: nf.start, len: nf.len, target,
                inherited: nf.inherited, hover_within: nf.hover_within,
            });
        }
    };
    for (&id, nf) in env.flattened { push_span(FlatTarget::Memo(id), nf); }
    for (&id, nf) in env.flattened_lists { push_span(FlatTarget::List(id), nf); }
    for (&k, nf) in env.flattened_siblings { push_span(FlatTarget::Sibling(k), nf); }
    rune_core::sort::small_sort_unstable_by(&mut scratch.all_spans, |a, b| (a.start, b.len) < (b.start, a.len));
    rune_core::sort::small_sort_unstable_by(&mut scratch.candidates, |a, b| {
        a.1 < b.1 || (a.1 == b.1 && a.2 > b.2)
    });

    let build_ctx = cold::BuildCtx {
        old_nodes: env.old_live, tables: env.tables,
        virtuals: env.virtuals, outgoing_epoch: env.outgoing_epoch,
    };
    let max_bytes = env.parked.byte_budget();
    let mut staged_nodes: usize = park_staging.iter().map(|e| e.core.nodes.len()).sum();
    let mut staged_bytes: usize = park_staging
        .iter()
        .map(|e| e.core.estimated_bytes.saturating_add(e.slots.len().saturating_mul(size_of::<SlotId>())))
        .sum();
    // `candidates` is sorted by ascending `start`, so `end <= max_covered_end` is an O(1) exact
    // containment check against all previously parked spans without an O(M^2) vector scan.
    let mut max_covered_end = 0usize;
    let mut memo_seeded = false;

    for ci in 0..scratch.candidates.len() {
        let (key, start, len) = scratch.candidates[ci];
        if park_staging.len() >= MAX_PARKED_SUBTREES
            || staged_nodes.saturating_add(len) > MAX_PARKED_NODES
            || staged_bytes >= max_bytes
        {
            break;
        }
        let end = start + len;
        if end <= max_covered_end { continue; }
        let Some(flat) = (match key {
            ParkedKey::Memo(id) => env.flattened.get(&id),
            ParkedKey::List(id) => env.flattened_lists.get(&id),
            ParkedKey::Sibling(k) => env.flattened_siblings.get(&k),
        }) else {
            continue;
        };
        let mut had_live_core = false;
        if let Some(core) = env.parked.live_core(key) {
            had_live_core = true;
            let slots_bytes = core.nodes.len().saturating_mul(size_of::<SlotId>());
            if core.estimated_bytes.saturating_add(slots_bytes) <= max_bytes.saturating_sub(staged_bytes)
                && live_core_matches(core, key, flat, env.old_live, taffy, env.virtuals, env.outgoing_epoch)
            {
                #[cfg(any(test, feature = "test-helpers"))]
                env.parked.core_reuses.set(env.parked.core_reuses.get() + 1);
                let slice = &env.old_live[start..end];
                let slots: Box<[SlotId]> = slice.iter().map(|n| n.taffy).collect();
                taffy.stage_park_slots(
                    &slots,
                    |k| core.nodes[k].parent().is_none(),
                    |k| should_clear_parked_cache(&slice[k]),
                );
                promote_slice_layouts(text, slice);
                let reused_core = Arc::clone(core);
                staged_nodes += reused_core.nodes.len();
                staged_bytes = staged_bytes
                    .saturating_add(reused_core.estimated_bytes)
                    .saturating_add(slots_bytes);
                max_covered_end = max_covered_end.max(end);
                park_staging.push(ParkedFlatSubtree::new_pending(reused_core, slots));
                continue;
            }
        }
        // Validate eligibility before allocating nested-span metadata or node clones.
        if !validate_flat_slice(key, flat, env.old_live, taffy, env.virtuals, env.outgoing_epoch) {
            continue;
        }
        let nested = collect_nested_spans(&scratch.all_spans, key, start, end);
        // Seed `memo_owned` strictly from candidate `Built`s (and nested memo/sibling spans) in
        // one `MemoCache` pass on the first `live_core` miss, keeping accounting conservative for
        // unrelated memos without traversing the entire `MemoCache`.
        if !env.memo.is_empty() {
            if !memo_seeded {
                memo_seeded = true;
                cold::seed_memo_candidates(env.memo, env.parked, scratch, ci, max_covered_end);
            } else if had_live_core {
                cold::seed_memo_single(env.memo, scratch, key, &nested);
            }
        }
        if let Some(parked_entry) = cold::build_parked_subtree(
            &build_ctx, key, flat, taffy, nested, scratch, max_bytes.saturating_sub(staged_bytes),
        ) {
            promote_slice_layouts(text, &env.old_live[start..end]);
            staged_nodes += parked_entry.core.nodes.len();
            staged_bytes = staged_bytes
                .saturating_add(parked_entry.core.estimated_bytes)
                .saturating_add(parked_entry.slots.len().saturating_mul(size_of::<SlotId>()));
            max_covered_end = max_covered_end.max(end);
            park_staging.push(parked_entry);
        }
    }
}

/// Snapshots eligible unmounted flattened memo/list/sibling spans into `memo_reuse.park_staging`
/// before `taffy.finish_flatten()` recycles their outgoing Taffy slots.
///
/// Preserves Pass 1's staged outgoing snapshots across measurement retries of the same commit
/// (`memo_reuse.park_staging_commit == Some(commit_seq)`), filtering out any span that the retry
/// pass mounted while skipping parking altogether when the outgoing committed `text_epoch` already
/// lags `incoming_text_epoch`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn stage_unmounted_for_park(
    memo_reuse: &mut MemoReuseCache,
    memo: &crate::memo::MemoCache,
    old_nodes: &[Node],
    tables: &types::NodeTables,
    taffy: &mut LayoutEngine,
    text: &mut crate::text::TextSystem,
    pending: &[PendingFlat],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    incoming_text_epoch: u64,
    commit_seq: u64,
) {
    let same_commit_retry = memo_reuse.park_staging_commit == Some(commit_seq);
    let outgoing_epoch = memo_reuse.committed_text_epoch;
    let epoch_changed = outgoing_epoch != incoming_text_epoch;
    if epoch_changed || !same_commit_retry {
        if !memo_reuse.park_staging.is_empty() {
            release_park_staging(&mut memo_reuse.park_staging, taffy);
        }
        memo_reuse.park_staging_commit = Some(commit_seq);
        if epoch_changed { return; }
    }

    let flattened = &memo_reuse.flattened;
    let flattened_lists = &memo_reuse.flattened_lists;
    let flattened_siblings = &memo_reuse.flattened_siblings;
    let parked = &memo_reuse.parked;
    let park_staging = &mut memo_reuse.park_staging;
    let mut scratch_guard = ClearScratchOnDrop(&mut memo_reuse.park_scratch);
    let scratch = &mut *scratch_guard.0;
    scratch.clear_non_empty();

    if same_commit_retry && !park_staging.is_empty() {
        retain_retry_staging(park_staging, pending, &mut scratch.pending_keys, taffy);
    }

    let old_present_len = memo.present_len.min(old_nodes.len());
    if old_present_len < MIN_PARK_LEN
        || (flattened.is_empty() && flattened_lists.is_empty() && flattened_siblings.is_empty())
    {
        return;
    }

    let old_live = &old_nodes[..old_present_len];
    let eligible = |flat: &FlattenedMemo| -> bool {
        (MIN_PARK_LEN..=MAX_PARKED_NODES).contains(&flat.len)
            && flat.start > 0
            && flat.start + flat.len <= old_present_len
            && !old_live[flat.start].is_moved_stub()
            && taffy.can_reuse(flat.root_id.0, old_live[flat.start].taffy)
    };
    for (&id, flat) in flattened {
        if eligible(flat) && !under_mounted_virtual_list(old_live, flat.start, taffy) {
            scratch.candidates.push((ParkedKey::Memo(id), flat.start, flat.len));
        }
    }
    for (&id, flat) in flattened_lists {
        if eligible(flat) { scratch.candidates.push((ParkedKey::List(id), flat.start, flat.len)); }
    }
    for (&key, flat) in flattened_siblings {
        if eligible(flat) { scratch.candidates.push((ParkedKey::Sibling(key), flat.start, flat.len)); }
    }
    if scratch.candidates.is_empty() { return; }

    let env = StageEnv {
        flattened, flattened_lists, flattened_siblings, parked, memo,
        old_live, tables, pending, virtuals, outgoing_epoch,
    };
    stage_candidates(&env, park_staging, scratch, taffy, text);
}
