//! Snapshotting eligible unmounted flattened memo/list/sibling spans into `Arc<ParkedFlatCore>`
//! before `LayoutEngine::finish_flatten` clears outgoing Taffy slots.

#![forbid(unsafe_code)]

use super::check::{
    attach_taffy_children, estimate_nodes_backing_bytes, is_descendant_path, scope_eq,
    under_mounted_virtual_list, validate_flat_slice, virtual_has_offscreen_focus_or_pin,
};
use super::data::ParkedNestedMeta;
use super::*;

#[inline]
pub(super) fn should_clear_parked_cache(node: &Node) -> bool {
    !attach_taffy_children(node)
        || node
            .text_spec()
            .is_some_and(super::super::super::inline::has_auto_line_widgets)
}

#[inline]
fn release_park_staging(staging: &mut Vec<ParkedFlatSubtree>, taffy: &mut LayoutEngine) {
    for entry in staging.drain(..) {
        taffy.release_staged_park_slots(entry.id_slot_pairs());
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_nested_meta(
    flat_start: usize,
    k: usize,
    outer_k: usize,
    old_nodes: &[Node],
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    v: &crate::el::virtual_list::VirtualList,
    outer_scroll_path: &str,
    outer_horizontal: bool,
) -> Option<ParkedNestedMeta> {
    use crate::el::virtual_list::norm_f32_bits;
    if !v.nested
        || v.horizontal != outer_horizontal
        || v.is_grid()
        || v.reveal_selected_enabled
        || v.sticky_headers.is_some()
        || v.set_pos.is_some()
        || v.row_labels.is_some()
        || v.eager_set_items.is_some()
        || !v.viewport.is_finite()
        || v.viewport <= 0.0
        || !v.top.is_finite()
        || !v.tail.is_finite()
        || !v.viewport_end_inset.is_finite()
        || v.scroll_path.as_str() != outer_scroll_path
    {
        return None;
    }
    let layout = taffy.layout(old_nodes[flat_start + k].taffy);
    let cross = if v.horizontal { layout.h } else { layout.w };
    if !(cross.is_finite() && cross > 0.0) {
        return None;
    }
    let rows = v.selection.pins.source().and_then(|s| s.rebuild()).cloned()?;
    if rows.count != v.keys.len() || rows.deps.is_none() || !rows.is_tracked() {
        return None;
    }
    let outer_abs = flat_start + outer_k;
    let mut child = flat_start + k;
    let mut steps = 0usize;
    let mut passed_outer = false;
    let (scroll_spec, scroll_axes, scroll_edges) = loop {
        steps += 1;
        if steps > old_nodes.len() {
            return None;
        }
        let p = old_nodes[child].parent()?;
        let pn = old_nodes.get(p)?;
        if pn.is_moved_stub() {
            return None;
        }
        let matches_axis = if v.horizontal { pn.scroll_axes.x() } else { pn.scroll_axes.y() };
        if !passed_outer {
            if pn.virtual_list() {
                let row_key = old_nodes[child].key.as_deref()?;
                let pv = virtuals.get(pn.path.as_str())?;
                if !pv.shown.contains(row_key)
                    || !pv.index_of(row_key).is_some_and(|i| pv.is_mounted(i))
                    || !pv
                        .selection
                        .pins
                        .source()
                        .and_then(|s| s.rebuild())
                        .is_some_and(|r| r.is_tracked())
                {
                    return None;
                }
            }
            if p == outer_abs {
                passed_outer = true;
                if let Some(spec) = pn.scroll
                    && matches_axis
                {
                    if pn.path.as_str() == outer_scroll_path && !pn.hidden() {
                        break (spec, pn.scroll_axes, pn.scroll_edges);
                    }
                    return None;
                }
            } else if pn.scroll.is_some() && matches_axis {
                return None;
            }
        } else if pn.path.as_str() == outer_scroll_path {
            let spec = pn.scroll?;
            if !matches_axis || pn.hidden() {
                return None;
            }
            break (spec, pn.scroll_axes, pn.scroll_edges);
        } else if pn.scroll.is_some() && matches_axis {
            return None;
        }
        child = p;
    };
    Some(ParkedNestedMeta {
        rows,
        viewport_bits: norm_f32_bits(v.viewport),
        viewport_end_inset_bits: norm_f32_bits(v.viewport_end_inset),
        tail: v.tail,
        passed: v.passed(),
        committed_cross_bits: norm_f32_bits(cross),
        visible_inset: v.visible_inset,
        skip_eager_selection: v.selection.skip_eager_selection,
        sole_scroll_child: v.sole_scroll_child,
        scroll_sticky: scroll_spec.stick_bottom,
        scroll_axes,
        scroll_no_anchor: scroll_edges.no_anchor,
        scroll_anchor_off_top: scroll_edges.anchor_off_top(),
        scroll_resize_proportion: scroll_edges.resize_proportion,
    })
}

fn live_core_matches(
    core: &ParkedFlatCore,
    key: ParkedKey,
    flat: &FlattenedMemo,
    old_nodes: &[Node],
    taffy: &LayoutEngine,
    virtuals: &HashMap<String, crate::el::virtual_list::VirtualList>,
    outgoing_epoch: u64,
) -> bool {
    let Some(end) = flat.start.checked_add(flat.len) else {
        return false;
    };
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
    if slice[0].id != flat.root_id || slice[flat.len - 1].id != flat.last_id {
        return false;
    }
    let Some(old_parent) = slice[0].parent() else {
        return false;
    };
    if old_parent >= flat.start {
        return false;
    }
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
        if expected_parent != pnode.parent() {
            return false;
        }
        if core.has_pixel_aspect
            && !old.cold.get().and_then(|c| c.pixel_aspect).is_none_or(|r| {
                old.vis
                    .pixels
                    .as_ref()
                    .is_some_and(|p| super::super::super::flatten::pixel_ratio(p) == r)
            })
        {
            return false;
        }
    }

    let has_nested = core.virtuals.iter().any(|vm| vm.nested.is_some());
    let mut vlist_ks: Vec<usize> = if has_nested {
        Vec::with_capacity(core.virtuals.len())
    } else {
        Vec::new()
    };
    let mut scan_k = 0usize;
    for (vi, vm) in core.virtuals.iter().enumerate() {
        let Some(v) = virtuals.get(vm.path.as_ref()) else {
            return false;
        };
        if !v.indexed
            || v.mounted.as_ref() != Some(&vm.mounted)
            || !v
                .mounted_indices()
                .map(|i| v.keys[i].as_str())
                .eq(vm.mounted_keys.iter().map(AsRef::as_ref))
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
            || vm.deps_gen
                != v.selection
                    .pins
                    .source()
                    .and_then(|s| s.rebuild())
                    .and_then(|r| r.deps.as_ref())
                    .map(crate::memo::deferred::Deferred::generation)
        {
            return false;
        }
        if has_nested {
            let Some(rel) = slice[scan_k..].iter().position(|n| n.virtual_list()) else {
                return false;
            };
            let k = scan_k + rel;
            scan_k = k + 1;
            if slice[k].path.as_str() != vm.path.as_ref() {
                return false;
            }
            if let Some(nm) = vm.nested.as_deref() {
                let Some(outer_idx) = core.virtuals[..vi]
                    .iter()
                    .position(|o| is_descendant_path(vm.path.as_ref(), o.path.as_ref()))
                else {
                    return false;
                };
                let outer = &core.virtuals[outer_idx];
                let Some(live_nm) = capture_nested_meta(
                    flat.start,
                    k,
                    vlist_ks[outer_idx],
                    old_nodes,
                    taffy,
                    virtuals,
                    v,
                    outer.scroll_path.as_ref(),
                    outer.horizontal,
                ) else {
                    return false;
                };
                if !nm.matches(&live_nm) {
                    return false;
                }
            }
            vlist_ks.push(k);
        }
    }

    true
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
    fn clear_non_empty(&mut self) {
        if !self.pending_keys.is_empty() {
            self.pending_keys.clear();
        }
        self.candidates.clear();
        self.all_spans.clear();
        if !self.wanted_ids.is_empty() {
            self.wanted_ids.clear();
        }
        if !self.memo_owned.is_empty() {
            self.memo_owned.clear();
        }
        if !self.local_seen.is_empty() {
            self.local_seen.clear();
        }
        if !self.probe_seen.is_empty() {
            self.probe_seen.clear();
        }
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
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.pending_keys.is_empty()
            && self.candidates.is_empty()
            && self.all_spans.is_empty()
            && self.wanted_ids.is_empty()
            && self.memo_owned.is_empty()
            && self.local_seen.is_empty()
            && self.probe_seen.is_empty()
    }

    pub(crate) fn shrink_sparse(&mut self) {
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            v.clear();
            if v.capacity() > floor {
                v.shrink_to(floor);
            }
        }
        fn shrink_set<T: Eq + std::hash::Hash>(s: &mut HashSet<T>, floor: usize) {
            if !s.is_empty() {
                s.clear();
            }
            if s.capacity() > crate::runtime::hash_usable_cap(floor) {
                s.shrink_to(floor);
            }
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
    fn drop(&mut self) {
        self.0.clear_non_empty();
    }
}

#[inline]
fn insert_span_built_ids(
    all_spans: &[SortedSpan],
    key: ParkedKey,
    start: usize,
    end: usize,
    out: &mut HashSet<u64>,
) {
    if let Some(id) = key.built_id() {
        out.insert(id);
    }
    let first = all_spans.partition_point(|s| s.start < start);
    for s in &all_spans[first..] {
        if s.start >= end {
            break;
        }
        if s.len > 0
            && s.start + s.len <= end
            && let Some(id) = ParkedKey::from_flat_target(s.target).built_id()
        {
            out.insert(id);
        }
    }
}

#[cfg(feature = "text-full")]
#[inline]
fn promote_slice_layouts(text: &mut crate::text::TextSystem, slice: &[Node]) {
    for old in slice {
        if old.has_text()
            && let Some(laid) = old.text_layout()
        {
            text.promote_layout(laid);
        }
    }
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
    let mut slots = Vec::with_capacity(len);
    let mut motions = Vec::new();
    let mut hover_withins = Vec::new();
    let mut langs = Vec::new();
    let mut parked_virtuals: Vec<ParkedVirtualMeta> = Vec::new();
    let mut parked_virtual_ks: Vec<usize> = Vec::new();
    let mut has_pixel_aspect = false;
    let mut has_pixels = false;

    for (k, old) in slice.iter().enumerate() {
        let rel_parent = match old.parent() {
            Some(p) if p >= flat.start => Some(p - flat.start),
            _ => None,
        };
        slots.push(old.taffy);

        if old.cold.get().and_then(|c| c.pixel_aspect).is_some() {
            has_pixel_aspect = true;
        }
        if old.vis.pixels.is_some() {
            has_pixels = true;
        }
        if old.virtual_list() {
            let v = virtuals.get(old.path.as_str())?;
            let mounted = v.mounted.clone()?;
            let deferred_row_range =
                v.has_deferred_overscan_fill().then(|| v.mounted_row_range());
            let mounted_keys = collect_mounted_row_keys(slice, flat.start, k, v)?;
            let measured_env = v.measured_env()?;
            let nested = parked_virtuals
                .iter()
                .position(|o| is_descendant_path(old.path.as_str(), o.path.as_ref()))
                .and_then(|oi| {
                    let outer = &parked_virtuals[oi];
                    capture_nested_meta(
                        flat.start,
                        k,
                        parked_virtual_ks[oi],
                        old_nodes,
                        taffy,
                        virtuals,
                        v,
                        outer.scroll_path.as_ref(),
                        outer.horizontal,
                    )
                    .map(Box::new)
                });
            parked_virtual_ks.push(k);
            parked_virtuals.push(ParkedVirtualMeta {
                path: old.path.as_str().into(),
                mounted,
                deferred_row_range,
                mounted_keys,
                row_reads: v.row_reads.clone(),
                deps_gen: v
                    .selection
                    .pins
                    .source()
                    .and_then(|s| s.rebuild())
                    .and_then(|r| r.deps.as_ref())
                    .map(crate::memo::deferred::Deferred::generation),
                group_path: v.selection.scope.group_path.as_deref().map(Into::into),
                scroll_path: v.scroll_path.as_str().into(),
                top: v.top,
                horizontal: v.horizontal,
                grid_cols: v.grid_cols,
                measured_env,
                selection_scope: v.selection.scope.clone(),
                nested,
            });
        }

        let mut n = old.clone();
        // Preserve `n.id = old.id` so warm remounts keep `NodeId` invariant (`TextQuads` hits and
        // zero `path_ids` churn across tab switches).
        n.taffy = PARKED_TAFFY_SENTINEL;
        // Preserve `n.epoch = old.epoch` so `PaintBank` can match a remounted node on its
        // first warm switch back without collapsing entries onto sentinel epoch `0`.
        n.geom_flags = types::NodeGeomFlags::ZERO;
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
        // `stage_unmounted_for_park` promotes staged entries into the protected SLRU segment once
        // the subtree is accepted so single-hit tab layouts survive past `PROB_MAX_AGE_COMMITS`.
        if n.has_text() {
            // `0` is a valid initial `TextSystem::shaped_epoch`, so invalidate `n.epoch` directly
            // when dropping a waiting paragraph (or columns/custom layout) rather than zeroing
            // `text_epoch`, guaranteeing `splice_parked_nodes` allocates a fresh epoch.
            let invalidate_epoch = (n.layout_released()
                && n.text_spec().is_some_and(|s| s.by_line))
                || matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting())
                || matches!(
                    n.text_layout(),
                    Some(crate::text::TextLayout::Columns(_) | crate::text::TextLayout::Custom(_))
                );
            n.set_text_layout(None);
            if invalidate_epoch {
                n.epoch = 0;
            }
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

    let virtuals_bytes: usize =
        parked_virtuals.iter().map(ParkedVirtualMeta::estimated_bytes).sum();
    let slots_bytes = len.saturating_mul(size_of::<SlotId>());
    let estimated_bytes = size_of::<ParkedFlatCore>()
        .saturating_add(estimate_nodes_backing_bytes(&nodes, memo_owned, local_seen, probe_seen))
        .saturating_add(nodes.len().saturating_mul(size_of::<Node>()))
        .saturating_add(motions.len().saturating_mul(size_of::<(u32, Spring)>()))
        .saturating_add(hover_withins.len().saturating_mul(size_of::<(u32, (Anim, Anim))>()))
        .saturating_add(langs.len().saturating_mul(size_of::<(u32, crate::text::Language)>()))
        .saturating_add(nested_flats.len().saturating_mul(size_of::<NestedFlat>()))
        .saturating_add(virtuals_bytes);
    if estimated_bytes.saturating_add(slots_bytes) > max_bytes {
        return None;
    }

    let slots = slots.into_boxed_slice();
    taffy.stage_park_slots(
        &slots,
        |k| nodes[k].parent().is_none(),
        |k| should_clear_parked_cache(&slice[k]),
    );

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
        motions: motions.into_boxed_slice(),
        hover_withins: hover_withins.into_boxed_slice(),
        langs: langs.into_boxed_slice(),
        nested_flats,
        virtuals: Arc::from(parked_virtuals),
        estimated_bytes,
    });
    Some(ParkedFlatSubtree::new_pending(core, slots))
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
    #[cfg(not(feature = "text-full"))]
    let _ = text;

    let same_commit_retry = memo_reuse.park_staging_commit == Some(commit_seq);
    let outgoing_epoch = memo_reuse.committed_text_epoch;
    if outgoing_epoch != incoming_text_epoch {
        release_park_staging(&mut memo_reuse.park_staging, taffy);
        memo_reuse.park_staging_commit = Some(commit_seq);
        return;
    }
    if !same_commit_retry {
        release_park_staging(&mut memo_reuse.park_staging, taffy);
        memo_reuse.park_staging_commit = Some(commit_seq);
    }

    let flattened = &memo_reuse.flattened;
    let flattened_lists = &memo_reuse.flattened_lists;
    let flattened_siblings = &memo_reuse.flattened_siblings;
    let parked = &memo_reuse.parked;
    let park_staging = &mut memo_reuse.park_staging;
    let mut scratch_guard = ClearScratchOnDrop(&mut memo_reuse.park_scratch);
    let scratch = &mut *scratch_guard.0;
    scratch.clear_non_empty();

    let fill_pending = |set: &mut HashSet<ParkedKey>| {
        if set.is_empty() {
            for p in pending {
                set.insert(ParkedKey::from_flat_target(p.target));
            }
        }
    };
    if same_commit_retry && !park_staging.is_empty() {
        fill_pending(&mut scratch.pending_keys);
        let pending_keys = &scratch.pending_keys;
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
        if eligible(flat) {
            scratch.candidates.push((ParkedKey::List(id), flat.start, flat.len));
        }
    }
    for (&key, flat) in flattened_siblings {
        if eligible(flat) {
            scratch.candidates.push((ParkedKey::Sibling(key), flat.start, flat.len));
        }
    }
    if scratch.candidates.is_empty() {
        return;
    }

    fill_pending(&mut scratch.pending_keys);
    let pending_keys = &scratch.pending_keys;
    scratch.candidates.retain(|&(key, _, _)| {
        !pending_keys.contains(&key) && !park_staging.iter().any(|e| e.core.key == key)
    });
    if scratch.candidates.is_empty() {
        return;
    }

    // Build one sorted span index for O(M log M) nested-span lookup.
    scratch
        .all_spans
        .reserve(flattened.len() + flattened_lists.len() + flattened_siblings.len());
    let mut push_span = |target: FlatTarget, nf: &FlattenedMemo| {
        if nf.len > 0 {
            scratch.all_spans.push(SortedSpan {
                start: nf.start,
                len: nf.len,
                target,
                inherited: nf.inherited,
                hover_within: nf.hover_within,
            });
        }
    };
    for (&id, nf) in flattened { push_span(FlatTarget::Memo(id), nf); }
    for (&id, nf) in flattened_lists { push_span(FlatTarget::List(id), nf); }
    for (&k, nf) in flattened_siblings { push_span(FlatTarget::Sibling(k), nf); }
    rune_core::sort::small_sort_unstable_by(&mut scratch.all_spans, |a, b| (a.start, b.len) < (b.start, a.len));
    rune_core::sort::small_sort_unstable_by(&mut scratch.candidates, |a, b| {
        a.1 < b.1 || (a.1 == b.1 && a.2 > b.2)
    });

    let max_bytes = parked.byte_budget();
    let mut staged_nodes: usize = park_staging.iter().map(|e| e.core.nodes.len()).sum();
    let mut staged_bytes: usize = park_staging
        .iter()
        .map(|e| {
            e.core
                .estimated_bytes
                .saturating_add(e.slots.len().saturating_mul(size_of::<SlotId>()))
        })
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
        if end <= max_covered_end {
            continue;
        }
        let Some(flat) = (match key {
            ParkedKey::Memo(id) => flattened.get(&id),
            ParkedKey::List(id) => flattened_lists.get(&id),
            ParkedKey::Sibling(k) => flattened_siblings.get(&k),
        }) else {
            continue;
        };
        let mut had_live_core = false;
        if let Some(core) = parked.live_core(key) {
            had_live_core = true;
            let slots_bytes = core.nodes.len().saturating_mul(size_of::<SlotId>());
            if core.estimated_bytes.saturating_add(slots_bytes)
                <= max_bytes.saturating_sub(staged_bytes)
                && live_core_matches(core, key, flat, old_live, taffy, virtuals, outgoing_epoch)
            {
                #[cfg(any(test, feature = "test-helpers"))]
                parked.core_reuses.set(parked.core_reuses.get() + 1);
                let slice = &old_live[start..end];
                let slots: Box<[SlotId]> = slice.iter().map(|n| n.taffy).collect();
                taffy.stage_park_slots(
                    &slots,
                    |k| core.nodes[k].parent().is_none(),
                    |k| should_clear_parked_cache(&slice[k]),
                );
                #[cfg(feature = "text-full")]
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
        if !validate_flat_slice(key, flat, old_live, taffy, virtuals, outgoing_epoch) {
            continue;
        }
        let nested = collect_nested_spans(&scratch.all_spans, key, start, end);
        // Seed `memo_owned` strictly from candidate `Built`s (and nested memo/sibling spans) in
        // one `MemoCache` pass on the first `live_core` miss, keeping accounting conservative for
        // unrelated memos without traversing the entire `MemoCache`.
        if !memo.is_empty() {
            if !memo_seeded {
                memo_seeded = true;
                let mut scan_end = max_covered_end;
                for (offset, &(ck, cs, cl)) in scratch.candidates[ci..].iter().enumerate() {
                    let ce = cs + cl;
                    if ce <= scan_end {
                        continue;
                    }
                    if offset > 0 && parked.live_core(ck).is_some() {
                        continue;
                    }
                    insert_span_built_ids(&scratch.all_spans, ck, cs, ce, &mut scratch.wanted_ids);
                    scan_end = ce;
                }
                memo.seed_built_rc_addrs(&scratch.wanted_ids, &mut scratch.memo_owned);
            } else if had_live_core {
                if !scratch.wanted_ids.is_empty() {
                    scratch.wanted_ids.clear();
                }
                if let Some(id) = key.built_id() {
                    scratch.wanted_ids.insert(id);
                }
                for nf in nested.iter() {
                    if let Some(id) = ParkedKey::from_flat_target(nf.target).built_id() {
                        scratch.wanted_ids.insert(id);
                    }
                }
                memo.seed_built_rc_addrs(&scratch.wanted_ids, &mut scratch.memo_owned);
            }
        }
        if let Some(parked_entry) = build_parked_subtree(
            key,
            flat,
            old_live,
            tables,
            taffy,
            virtuals,
            outgoing_epoch,
            nested,
            &scratch.memo_owned,
            &mut scratch.local_seen,
            &mut scratch.probe_seen,
            max_bytes.saturating_sub(staged_bytes),
        ) {
            #[cfg(feature = "text-full")]
            promote_slice_layouts(text, &old_live[start..end]);
            staged_nodes += parked_entry.core.nodes.len();
            staged_bytes = staged_bytes
                .saturating_add(parked_entry.core.estimated_bytes)
                .saturating_add(parked_entry.slots.len().saturating_mul(size_of::<SlotId>()));
            max_covered_end = max_covered_end.max(end);
            park_staging.push(parked_entry);
        }
    }
}