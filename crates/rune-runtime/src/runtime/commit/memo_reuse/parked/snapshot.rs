//! Snapshotting eligible unmounted flattened memo/list/sibling spans into `Arc<ParkedFlatCore>`
//! before `LayoutEngine::finish_flatten` clears outgoing Taffy slots.

#![forbid(unsafe_code)]

use super::check::{
    attach_taffy_children, estimate_nodes_backing_bytes, rect_bits_eq, scope_eq,
    under_mounted_virtual_list, validate_flat_slice, virtual_has_offscreen_focus_or_pin,
};
use super::*;

#[inline]
fn snapshot_slot_layout(
    taffy: &mut LayoutEngine,
    slot: SlotId,
    allow_cache: bool,
) -> rune_layout::ParkedSlotLayout {
    let mut snap = taffy.snapshot_parked_slot(slot);
    if !allow_cache {
        snap.cache = rune_layout::CompactCache::new();
    }
    snap
}

#[inline]
fn slot_matches_warm(
    taffy: &LayoutEngine,
    slot: SlotId,
    expected: &rune_layout::ParkedSlotLayout,
) -> bool {
    let bl = taffy.box_layout(slot);
    let rect_ok = bl.x.to_bits() == expected.box_rect[0].to_bits()
        && bl.y.to_bits() == expected.box_rect[1].to_bits()
        && bl.w.to_bits() == expected.box_rect[2].to_bits()
        && bl.h.to_bits() == expected.box_rect[3].to_bits();
    let inset_ok = bl.inset.map(f32::to_bits) == expected.inset.map(f32::to_bits);
    let cache_ok = expected.cache.is_empty() || taffy.has_cached_layout(slot);
    rect_ok && inset_ok && cache_ok
}

fn try_reuse_live_core(
    parked: &ParkedSubtrees,
    key: ParkedKey,
    flat: &FlattenedMemo,
    old_nodes: &[Node],
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    outgoing_epoch: u64,
) -> Option<Arc<ParkedFlatCore>> {
    let core = parked.live_core(key)?;
    let end = flat.start.checked_add(flat.len)?;
    if core.root_id != flat.root_id
        || core.nodes.len() != flat.len
        || core.inherited != flat.inherited
        || core.hover_within != flat.hover_within
        || core.text_epoch != outgoing_epoch
        || core.scale_bits != flat.inherited.scale_bits
        || flat.start == 0
        || end > old_nodes.len()
    {
        return None;
    }
    let slice = &old_nodes[flat.start..end];
    if slice[0].id != flat.root_id || slice[flat.len - 1].id != flat.last_id {
        return None;
    }
    let old_parent = slice[0].parent()?;
    if old_parent >= flat.start {
        return None;
    }
    let is_sibling = matches!(key, ParkedKey::Sibling(_));
    let snap = core.layout_snap.as_ref()?;

    for (k, old) in slice.iter().enumerate() {
        let pnode = &core.nodes[k];
        if old.is_moved_stub()
            || old.is_secure()
            || old.in_secure()
            || old.id != pnode.id
            || old.path != pnode.path
            || (old.has_text() && old.text_epoch() != outgoing_epoch)
            || !taffy.can_reuse(old.id.0, old.taffy)
        {
            return None;
        }
        let expected_parent = match old.parent() {
            Some(p) if p == old_parent && (k == 0 || is_sibling) => None,
            Some(p) if p >= flat.start && p < flat.start + k => Some(p - flat.start),
            _ => return None,
        };
        if expected_parent != pnode.parent() {
            return None;
        }
        if core.has_pixel_aspect
            && !old.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
                old.vis
                    .pixels
                    .as_ref()
                    .is_some_and(|p| super::super::super::flatten::pixel_ratio(p) == r)
            })
        {
            return None;
        }
        if !rect_bits_eq(old.local, snap.locals[k])
            || !slot_matches_warm(taffy, old.taffy, &snap.slots[k])
        {
            return None;
        }
    }

    for vm in core.virtuals.iter() {
        let v = virtuals.get(vm.path.as_ref())?;
        if !v.indexed
            || v.mounted.as_ref() != Some(&vm.mounted)
            || !v
                .mounted_indices()
                .map(|i| v.keys[i].as_str())
                .eq(vm.mounted_keys.iter().map(AsRef::as_ref))
            || v.measured_env() != Some(vm.measured_env)
            || v.has_deferred_overscan_fill()
            || v.reveal_selected.is_some()
            || v.scroll_path.as_str() != vm.scroll_path.as_ref()
            || v.horizontal != vm.horizontal
            || v.grid_cols != vm.grid_cols
            || !scope_eq(&v.selection.scope, &vm.selection_scope)
            || virtual_has_offscreen_focus_or_pin(v)
            || !vm.row_reads.hold()
            || !v.row_reads.hold()
        {
            return None;
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    parked.core_reuses.set(parked.core_reuses.get() + 1);
    Some(Arc::clone(core))
}

struct SortedSpan {
    start: usize,
    len: usize,
    target: FlatTarget,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
}

fn collect_nested_spans(
    sorted_spans: &[SortedSpan],
    outer_key: ParkedKey,
    start: usize,
    end: usize,
) -> Box<[NestedFlat]> {
    let outer_target = outer_key.flat_target();
    let first = sorted_spans.partition_point(|s| s.start < start);
    let mut nested = Vec::new();
    for s in &sorted_spans[first..] {
        if s.start >= end {
            break;
        }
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

/// Collects the direct child row keys mounted under `slice[list_rel]` in preorder and verifies
/// exact 1-to-1 identity with `v.mounted_indices()`.
fn collect_mounted_row_keys(
    slice: &[Node],
    flat_start: usize,
    list_rel: usize,
    v: &crate::el::virtual_list::VirtualList,
) -> Option<Box<[Box<str>]>> {
    let list_abs = flat_start + list_rel;
    let mut expected = v.mounted_indices();
    let mut keys = Vec::new();
    let mut cur = list_rel + 1;
    while cur < slice.len() && slice[cur].parent().is_some_and(|p| p >= list_abs) {
        if slice[cur].parent() != Some(list_abs) {
            return None;
        }
        let row_i = expected.next()?;
        let row_key = slice[cur].key.as_deref()?;
        if row_key != v.keys[row_i].as_str() {
            return None;
        }
        keys.push(row_key.into());
        let cur_abs = flat_start + cur;
        let mut row_end = cur + 1;
        while row_end < slice.len() && slice[row_end].parent().is_some_and(|p| p >= cur_abs) {
            row_end += 1;
        }
        cur = row_end;
    }
    expected.next().is_none().then(|| keys.into_boxed_slice())
}

#[allow(clippy::too_many_arguments)]
fn build_parked_subtree(
    key: ParkedKey,
    flat: &FlattenedMemo,
    old_nodes: &[Node],
    tables: &types::NodeTables,
    taffy: &mut LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    outgoing_epoch: u64,
    nested_flats: Box<[NestedFlat]>,
    memo_owned: &HashSet<usize>,
    local_seen: &mut HashSet<usize>,
    probe_seen: &mut HashSet<usize>,
    max_bytes: usize,
) -> Option<ParkedFlatSubtree> {
    let slice = &old_nodes[flat.start..flat.start + flat.len];
    let len = flat.len;
    let mut nodes = Vec::with_capacity(len);
    let mut styles = Vec::with_capacity(len);
    let mut measures = Vec::new();
    let mut motions = Vec::new();
    let mut hover_withins = Vec::new();
    let mut langs = Vec::new();
    let mut child_counts = vec![0u32; len];
    let mut parked_virtuals: Vec<ParkedVirtualMeta> = Vec::new();
    let mut has_pixel_aspect = false;
    let mut has_pixels = false;

    let mut snap_slots = Vec::with_capacity(len);
    let mut snap_locals = Vec::with_capacity(len);

    for (k, old) in slice.iter().enumerate() {
        let rel_parent = match old.parent() {
            Some(p) if p >= flat.start => Some(p - flat.start),
            _ => None,
        };
        if let Some(rp) = rel_parent
            && attach_taffy_children(&slice[rp])
        {
            child_counts[rp] += 1;
        }
        styles.push(taffy.style(old.taffy).clone());
        if let Some(m) = taffy.measure_hash(old.id.0).flatten() {
            measures.push((k as u32, m));
        }

        {
            let allow_cache = attach_taffy_children(old)
                && !old
                    .text_spec()
                    .is_some_and(super::super::super::inline::has_auto_line_widgets);
            snap_slots.push(snapshot_slot_layout(taffy, old.taffy, allow_cache));
        }
        snap_locals.push(old.local);

        if old.cold.get().and_then(|c| c.pixel_aspect).is_some() {
            has_pixel_aspect = true;
        }
        if old.vis.pixels.is_some() {
            has_pixels = true;
        }
        if old.virtual_list() {
            let v = virtuals.get(old.path.as_str())?;
            let mounted = v.mounted.clone()?;
            let mounted_keys = collect_mounted_row_keys(slice, flat.start, k, v)?;
            let measured_env = v.measured_env()?;
            parked_virtuals.push(ParkedVirtualMeta {
                path: old.path.as_str().into(),
                mounted,
                mounted_keys,
                row_reads: v.row_reads.clone(),
                group_path: v.selection.scope.group_path.as_deref().map(Into::into),
                scroll_path: v.scroll_path.as_str().into(),
                horizontal: v.horizontal,
                grid_cols: v.grid_cols,
                measured_env,
                selection_scope: v.selection.scope.clone(),
            });
        }

        let mut n = old.clone();
        // Preserve `n.id = old.id` so warm remounts keep `NodeId` invariant (`TextQuads` hits and
        // zero `path_ids` churn across tab switches).
        n.taffy = PARKED_TAFFY_SENTINEL;
        n.epoch = 0;
        n.target = [0.0; 4];
        n.local = MRect::ZERO;
        n.clear_inset();
        n.set_parent(rel_parent);
        n.set_scale_track(false);
        n.set_group_fade(false);
        n.set_collapsing(false);
        n.set_virtual_mount(false);
        n.clear_commit_marks();
        n.set_elided(None);
        n.clear_run_layout();
        n.clear_tabular_layout();
        if n.cold
            .get()
            .and_then(|c| c.rare.get())
            .is_some_and(|r| !r.live.is_empty())
            && let Some(rare) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            for b in &mut rare.live {
                b.seen = None;
            }
        }
        // Drop `TextLayout` handles on park while keeping Taffy `CompactCache` + `TextSpec`'s
        // cached `shape_key` so warm splices re-link from `TextSystem::layouts` without pinning `Rc`.
        if n.has_text() {
            n.set_text_layout(None);
            n.set_text_epoch(0);
        }
        if n.motion_idx >= 2 && n.motion_idx != types::NodeTables::OVERFLOW {
            motions.push((k as u32, tables.node_motion(&n)));
            n.motion_idx = types::NodeTables::DEFAULT_MOTION;
        }
        if n.hover_within_idx >= 1 && n.hover_within_idx != types::NodeTables::OVERFLOW {
            if let Some(hw) = tables.node_hover_within(&n) {
                hover_withins.push((k as u32, hw));
            }
            n.hover_within_idx = types::NodeTables::NO_HOVER_WITHIN;
        }
        if n.lang_idx >= 1 && n.lang_idx != types::NodeTables::OVERFLOW {
            if let Some(lang) = tables.node_lang(&n) {
                langs.push((k as u32, lang));
            }
            n.lang_idx = types::NodeTables::NO_LANG;
        }
        nodes.push(n);
    }

    // Preserve Taffy's warm-ancestor invariant: no warm ancestor may sit above an emptied child
    // (otherwise `mark_dirty_and_ancestors` would early-stop before reaching the warm ancestor).
    for k in (0..len).rev() {
        if snap_slots[k].cache.is_empty()
            && let Some(rp) = nodes[k].parent()
        {
            snap_slots[rp].cache = rune_layout::CompactCache::new();
        }
    }

    let layout_snap = Some(ParkedLayoutSnap {
        slots: snap_slots.into_boxed_slice(),
        locals: snap_locals.into_boxed_slice(),
    });

    let mut child_ends = Vec::with_capacity(len);
    let mut offsets = Vec::with_capacity(len);
    let mut total_edges = 0u32;
    for count in child_counts {
        offsets.push(total_edges);
        total_edges += count;
        child_ends.push(total_edges);
    }
    let mut children = vec![0u32; total_edges as usize];
    for (k, n) in nodes.iter().enumerate() {
        if let Some(rp) = n.parent()
            && attach_taffy_children(&slice[rp])
        {
            children[offsets[rp] as usize] = k as u32;
            offsets[rp] += 1;
        }
    }

    let virtuals_bytes: usize =
        parked_virtuals.iter().map(ParkedVirtualMeta::estimated_bytes).sum();
    let snap_bytes = layout_snap.as_ref().map_or(0, ParkedLayoutSnap::estimated_bytes);
    let estimated_bytes = size_of::<ParkedFlatCore>()
        .saturating_add(estimate_nodes_backing_bytes(&nodes, memo_owned, local_seen, probe_seen))
        .saturating_add(
            nodes
                .len()
                .saturating_mul(size_of::<Node>() + size_of::<CompactStyle>() + size_of::<u32>()),
        )
        .saturating_add(snap_bytes)
        .saturating_add(measures.len().saturating_mul(size_of::<(u32, u64)>()))
        .saturating_add(children.len().saturating_mul(size_of::<u32>()))
        .saturating_add(motions.len().saturating_mul(size_of::<(u32, Spring)>()))
        .saturating_add(hover_withins.len().saturating_mul(size_of::<(u32, (Anim, Anim))>()))
        .saturating_add(langs.len().saturating_mul(size_of::<(u32, crate::text::Language)>()))
        .saturating_add(nested_flats.len().saturating_mul(size_of::<NestedFlat>()))
        .saturating_add(virtuals_bytes);
    if estimated_bytes > max_bytes {
        return None;
    }

    #[allow(clippy::arc_with_non_send_sync)]
    let core = Arc::new(ParkedFlatCore {
        key,
        root_id: flat.root_id,
        inherited: flat.inherited,
        hover_within: flat.hover_within,
        text_epoch: outgoing_epoch,
        scale_bits: flat.inherited.scale_bits,
        has_pixel_aspect,
        has_pixels,
        nodes: nodes.into_boxed_slice(),
        styles: styles.into_boxed_slice(),
        layout_snap,
        measures: measures.into_boxed_slice(),
        child_ends: child_ends.into_boxed_slice(),
        children: children.into_boxed_slice(),
        motions: motions.into_boxed_slice(),
        hover_withins: hover_withins.into_boxed_slice(),
        langs: langs.into_boxed_slice(),
        nested_flats,
        virtuals: Arc::from(parked_virtuals),
        estimated_bytes,
    });
    Some(ParkedFlatSubtree::new_pending(core))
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
    pending: &[PendingFlat],
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    incoming_text_epoch: u64,
    commit_seq: u64,
) {
    let same_commit_retry = memo_reuse.park_staging_commit == Some(commit_seq);
    let outgoing_epoch = memo_reuse.committed_text_epoch;
    if outgoing_epoch != incoming_text_epoch {
        memo_reuse.park_staging.clear();
        memo_reuse.park_staging_commit = Some(commit_seq);
        return;
    }
    if !same_commit_retry {
        memo_reuse.park_staging.clear();
        memo_reuse.park_staging_commit = Some(commit_seq);
    }

    let mut pending_keys: HashSet<ParkedKey> = HashSet::default();
    let fill_pending = |set: &mut HashSet<ParkedKey>| {
        if set.is_empty() {
            for p in pending {
                set.insert(match p.target {
                    FlatTarget::Memo(id) => ParkedKey::Memo(id),
                    FlatTarget::List(id) => ParkedKey::List(id),
                    FlatTarget::Sibling(k) => ParkedKey::Sibling(k),
                });
            }
        }
    };
    if same_commit_retry && !memo_reuse.park_staging.is_empty() {
        fill_pending(&mut pending_keys);
        memo_reuse.park_staging.retain(|entry| {
            !pending_keys.contains(&entry.core.key) && !taffy.is_used_this_commit(entry.core.root_id.0)
        });
    }

    let old_present_len = memo.present_len.min(old_nodes.len());
    if old_present_len < MIN_PARK_LEN
        || (memo_reuse.flattened.is_empty()
            && memo_reuse.flattened_lists.is_empty()
            && memo_reuse.flattened_siblings.is_empty())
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
    let mut candidates: Vec<(ParkedKey, usize, usize)> = Vec::new();
    for (&id, flat) in &memo_reuse.flattened {
        if eligible(flat) && !under_mounted_virtual_list(old_live, flat.start, taffy) {
            candidates.push((ParkedKey::Memo(id), flat.start, flat.len));
        }
    }
    for (&id, flat) in &memo_reuse.flattened_lists {
        if eligible(flat) {
            candidates.push((ParkedKey::List(id), flat.start, flat.len));
        }
    }
    for (&key, flat) in &memo_reuse.flattened_siblings {
        if eligible(flat) {
            candidates.push((ParkedKey::Sibling(key), flat.start, flat.len));
        }
    }
    if candidates.is_empty() {
        return;
    }

    fill_pending(&mut pending_keys);
    candidates.retain(|&(key, _, _)| {
        !pending_keys.contains(&key) && !memo_reuse.park_staging.iter().any(|e| e.core.key == key)
    });
    if candidates.is_empty() {
        return;
    }

    // Build one sorted span index for O(M log M) nested-span lookup.
    let mut all_spans = Vec::with_capacity(
        memo_reuse.flattened.len()
            + memo_reuse.flattened_lists.len()
            + memo_reuse.flattened_siblings.len(),
    );
    let mut push_span = |target: FlatTarget, nf: &FlattenedMemo| {
        if nf.len > 0 {
            all_spans.push(SortedSpan {
                start: nf.start,
                len: nf.len,
                target,
                inherited: nf.inherited,
                hover_within: nf.hover_within,
            });
        }
    };
    for (&id, nf) in &memo_reuse.flattened { push_span(FlatTarget::Memo(id), nf); }
    for (&id, nf) in &memo_reuse.flattened_lists { push_span(FlatTarget::List(id), nf); }
    for (&k, nf) in &memo_reuse.flattened_siblings { push_span(FlatTarget::Sibling(k), nf); }
    rune_core::sort::small_sort_unstable_by(&mut all_spans, |a, b| (a.start, b.len) < (b.start, a.len));
    rune_core::sort::small_sort_unstable_by(&mut candidates, |a, b| (a.1, b.2) < (b.1, a.2));

    let max_bytes = memo_reuse.parked.byte_budget();
    let mut staged_nodes: usize = memo_reuse.park_staging.iter().map(|e| e.core.nodes.len()).sum();
    let mut staged_bytes: usize = memo_reuse
        .park_staging
        .iter()
        .map(|e| e.core.estimated_bytes)
        .sum();
    // `candidates` is sorted by ascending `start`, so `end <= max_covered_end` is an O(1) exact
    // containment check against all previously parked spans without an O(M^2) vector scan.
    let mut max_covered_end = 0usize;
    let mut memo_owned: Option<HashSet<usize>> = None;
    let mut local_seen: HashSet<usize> = HashSet::default();
    let mut probe_seen: HashSet<usize> = HashSet::default();

    for (key, start, len) in candidates {
        if memo_reuse.park_staging.len() >= MAX_PARKED_SUBTREES
            || staged_nodes.saturating_add(len) > MAX_PARKED_NODES
            || staged_bytes >= max_bytes
        {
            break;
        }
        let end = start + len;
        if end <= max_covered_end {
            continue;
        }
        let Some(flat) = (match key {
            ParkedKey::Memo(id) => memo_reuse.flattened.get(&id),
            ParkedKey::List(id) => memo_reuse.flattened_lists.get(&id),
            ParkedKey::Sibling(k) => memo_reuse.flattened_siblings.get(&k),
        }) else {
            continue;
        };
        if let Some(reused_core) = try_reuse_live_core(
            &memo_reuse.parked,
            key,
            flat,
            old_live,
            taffy,
            virtuals,
            outgoing_epoch,
        ) && reused_core.estimated_bytes <= max_bytes.saturating_sub(staged_bytes)
        {
            staged_nodes += reused_core.nodes.len();
            staged_bytes = staged_bytes.saturating_add(reused_core.estimated_bytes);
            max_covered_end = max_covered_end.max(end);
            memo_reuse
                .park_staging
                .push(ParkedFlatSubtree::new_pending(reused_core));
            continue;
        }
        // Validate eligibility before allocating nested-span metadata or node clones.
        if !validate_flat_slice(key, flat, old_live, taffy, virtuals, outgoing_epoch) {
            continue;
        }
        let owned = memo_owned.get_or_insert_with(|| {
            let mut set = HashSet::default();
            if !memo.is_empty() {
                memo.seed_owned_rc_addrs(&mut set);
            }
            set
        });
        let nested = collect_nested_spans(&all_spans, key, start, end);
        if let Some(parked) = build_parked_subtree(
            key,
            flat,
            old_live,
            tables,
            taffy,
            virtuals,
            outgoing_epoch,
            nested,
            owned,
            &mut local_seen,
            &mut probe_seen,
            max_bytes.saturating_sub(staged_bytes),
        ) {
            staged_nodes += parked.core.nodes.len();
            staged_bytes = staged_bytes.saturating_add(parked.core.estimated_bytes);
            max_covered_end = max_covered_end.max(end);
            memo_reuse.park_staging.push(parked);
        }
    }
}