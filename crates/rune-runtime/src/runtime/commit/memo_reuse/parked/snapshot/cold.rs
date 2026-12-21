//! Cold-path parked-snapshot construction and `memo_owned` seeding helpers outlined from [`super`].
//!
//! Keeps deep node cloning, text/table stripping, nested `virtual_rows` metadata capture, and
//! backing-byte accounting out of line so [`super::stage_unmounted_for_park`] stays compact.

#![forbid(unsafe_code)]

use crate::el::virtual_list::{VirtualList, norm_f32_bits};

use super::super::check::{estimate_nodes_backing_bytes, is_descendant_path};
use super::super::data::ParkedNestedMeta;
use super::*;

pub(super) struct NestedMetaCtx<'a> {
    pub(super) old_nodes: &'a [Node],
    pub(super) taffy: &'a LayoutEngine,
    pub(super) virtuals: &'a HashMap<String, VirtualList>,
    pub(super) outer_scroll_path: &'a str,
    pub(super) outer_horizontal: bool,
}

pub(super) struct BuildCtx<'a> {
    pub(super) old_nodes: &'a [Node],
    pub(super) tables: &'a types::NodeTables,
    pub(super) virtuals: &'a HashMap<String, VirtualList>,
    pub(super) outgoing_epoch: u64,
}

#[inline]
pub(super) fn virtual_deps_gen(v: &VirtualList) -> Option<u64> {
    v.selection.pins.source()
        .and_then(|s| s.rebuild())
        .and_then(|r| r.deps.as_ref())
        .map(crate::memo::deferred::Deferred::generation)
}

#[cold] #[inline(never)]
fn insert_span_built_ids(
    all_spans: &[SortedSpan], key: ParkedKey, start: usize, end: usize, out: &mut HashSet<u64>,
) {
    if let Some(id) = key.built_id() { out.insert(id); }
    let first = all_spans.partition_point(|s| s.start < start);
    for s in &all_spans[first..] {
        if s.start >= end { break; }
        if s.len > 0 && s.start + s.len <= end
            && let Some(id) = ParkedKey::from_flat_target(s.target).built_id()
        {
            out.insert(id);
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn seed_memo_candidates(
    memo: &crate::memo::MemoCache, parked: &ParkedSubtrees,
    scratch: &mut ParkStageScratch, ci: usize, mut scan_end: usize,
) {
    for (offset, &(ck, cs, cl)) in scratch.candidates[ci..].iter().enumerate() {
        let ce = cs + cl;
        if ce <= scan_end || (offset > 0 && parked.live_core(ck).is_some()) { continue; }
        insert_span_built_ids(&scratch.all_spans, ck, cs, ce, &mut scratch.wanted_ids);
        scan_end = ce;
    }
    memo.seed_built_rc_addrs(&scratch.wanted_ids, &mut scratch.memo_owned);
}

#[cold] #[inline(never)]
pub(super) fn seed_memo_single(
    memo: &crate::memo::MemoCache, scratch: &mut ParkStageScratch,
    key: ParkedKey, nested: &[NestedFlat],
) {
    if !scratch.wanted_ids.is_empty() { scratch.wanted_ids.clear(); }
    if let Some(id) = key.built_id() { scratch.wanted_ids.insert(id); }
    for nf in nested {
        if let Some(id) = ParkedKey::from_flat_target(nf.target).built_id() {
            scratch.wanted_ids.insert(id);
        }
    }
    memo.seed_built_rc_addrs(&scratch.wanted_ids, &mut scratch.memo_owned);
}

#[cold] #[inline(never)]
pub(super) fn capture_nested_meta(
    flat_start: usize, k: usize, outer_k: usize, v: &VirtualList, ctx: &NestedMetaCtx<'_>,
) -> Option<ParkedNestedMeta> {
    if !v.nested || v.horizontal != ctx.outer_horizontal || v.is_grid()
        || v.reveal_selected_enabled || v.sticky_headers.is_some() || v.set_pos.is_some()
        || v.row_labels.is_some() || v.eager_set_items.is_some()
        || !v.viewport.is_finite() || v.viewport <= 0.0
        || !v.top.is_finite() || !v.tail.is_finite() || !v.viewport_end_inset.is_finite()
        || v.scroll_path.as_str() != ctx.outer_scroll_path
    {
        return None;
    }
    let layout = ctx.taffy.layout(ctx.old_nodes[flat_start + k].taffy);
    let cross = if v.horizontal { layout.h } else { layout.w };
    if !(cross.is_finite() && cross > 0.0) { return None; }
    let rows = v.selection.pins.source().and_then(|s| s.rebuild()).cloned()?;
    if rows.count != v.keys.len() || rows.deps.is_none() || !rows.is_tracked() { return None; }
    let outer_abs = flat_start + outer_k;
    let (mut child, mut steps, mut passed_outer) = (flat_start + k, 0usize, false);
    let (scroll_spec, scroll_axes, scroll_edges) = loop {
        steps += 1;
        if steps > ctx.old_nodes.len() { return None; }
        let p = ctx.old_nodes[child].parent()?;
        let pn = ctx.old_nodes.get(p)?;
        if pn.is_moved_stub() { return None; }
        let matches_axis = if v.horizontal { pn.scroll_axes.x() } else { pn.scroll_axes.y() };
        if !passed_outer {
            if pn.virtual_list() {
                let row_key = ctx.old_nodes[child].key.as_deref()?;
                let pv = ctx.virtuals.get(pn.path.as_str())?;
                if !pv.shown.contains(row_key)
                    || !pv.index_of(row_key).is_some_and(|i| pv.is_mounted(i))
                    || !pv.selection.pins.source().and_then(|s| s.rebuild()).is_some_and(|r| r.is_tracked())
                {
                    return None;
                }
            }
            if p == outer_abs {
                passed_outer = true;
                if let Some(spec) = pn.scroll && matches_axis {
                    if pn.path.as_str() == ctx.outer_scroll_path && !pn.hidden() {
                        break (spec, pn.scroll_axes, pn.scroll_edges);
                    }
                    return None;
                }
            } else if pn.scroll.is_some() && matches_axis {
                return None;
            }
        } else if pn.path.as_str() == ctx.outer_scroll_path {
            let spec = pn.scroll?;
            if !matches_axis || pn.hidden() { return None; }
            break (spec, pn.scroll_axes, pn.scroll_edges);
        } else if pn.scroll.is_some() && matches_axis {
            return None;
        }
        child = p;
    };
    Some(ParkedNestedMeta {
        rows, viewport_bits: norm_f32_bits(v.viewport),
        viewport_end_inset_bits: norm_f32_bits(v.viewport_end_inset),
        tail: v.tail, passed: v.passed(), committed_cross_bits: norm_f32_bits(cross),
        visible_inset: v.visible_inset, skip_eager_selection: v.selection.skip_eager_selection,
        sole_scroll_child: v.sole_scroll_child, scroll_sticky: scroll_spec.stick_bottom,
        scroll_axes, scroll_no_anchor: scroll_edges.no_anchor,
        scroll_anchor_off_top: scroll_edges.anchor_off_top(),
        scroll_resize_proportion: scroll_edges.resize_proportion,
    })
}

/// Collects the direct child row keys mounted under `slice[list_rel]` in preorder and verifies
/// exact 1-to-1 identity with `v.mounted_indices()`.
#[cold] #[inline(never)]
fn collect_mounted_row_keys(
    slice: &[Node], flat_start: usize, list_rel: usize, v: &VirtualList,
) -> Option<Box<[Box<str>]>> {
    let list_abs = flat_start + list_rel;
    let mut expected = v.mounted_indices();
    let mut keys = Vec::new();
    let mut cur = list_rel + 1;
    while cur < slice.len() && slice[cur].parent().is_some_and(|p| p >= list_abs) {
        if slice[cur].parent() != Some(list_abs) { return None; }
        let row_i = expected.next()?;
        let row_key = slice[cur].key.as_deref()?;
        if row_key != v.keys[row_i].as_str() { return None; }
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

#[cold] #[inline(never)]
fn capture_virtual_meta(
    ctx: &BuildCtx<'_>, flat: &FlattenedMemo, k: usize, taffy: &LayoutEngine,
    parked_virtuals: &[ParkedVirtualMeta], parked_virtual_ks: &[usize],
) -> Option<ParkedVirtualMeta> {
    let slice = &ctx.old_nodes[flat.start..flat.start + flat.len];
    let old = &slice[k];
    let v = ctx.virtuals.get(old.path.as_str())?;
    let mounted = v.mounted.clone()?;
    let deferred_row_range = v.has_deferred_overscan_fill().then(|| v.mounted_row_range());
    let mounted_keys = collect_mounted_row_keys(slice, flat.start, k, v)?;
    let measured_env = v.measured_env()?;
    let nested = parked_virtuals
        .iter()
        .position(|o| is_descendant_path(old.path.as_str(), o.path.as_ref()))
        .and_then(|oi| {
            let outer = &parked_virtuals[oi];
            let nested_ctx = NestedMetaCtx {
                old_nodes: ctx.old_nodes, taffy, virtuals: ctx.virtuals,
                outer_scroll_path: outer.scroll_path.as_ref(), outer_horizontal: outer.horizontal,
            };
            capture_nested_meta(flat.start, k, parked_virtual_ks[oi], v, &nested_ctx).map(Box::new)
        });
    Some(ParkedVirtualMeta {
        path: old.path.as_str().into(), mounted, deferred_row_range, mounted_keys,
        row_reads: v.row_reads.clone(), deps_gen: virtual_deps_gen(v),
        group_path: v.selection.scope.group_path.as_deref().map(Into::into),
        scroll_path: v.scroll_path.as_str().into(), top: v.top, horizontal: v.horizontal,
        grid_cols: v.grid_cols, measured_env, selection_scope: v.selection.scope.clone(), nested,
    })
}

#[cold] #[inline(never)]
pub(super) fn build_parked_subtree(
    ctx: &BuildCtx<'_>, key: ParkedKey, flat: &FlattenedMemo, taffy: &mut LayoutEngine,
    nested_flats: Box<[NestedFlat]>, scratch: &mut ParkStageScratch, max_bytes: usize,
) -> Option<ParkedFlatSubtree> {
    let slice = &ctx.old_nodes[flat.start..flat.start + flat.len];
    let len = flat.len;
    let (mut nodes, mut slots) = (Vec::with_capacity(len), Vec::with_capacity(len));
    let (mut motions, mut hover_withins, mut langs) = (Vec::new(), Vec::new(), Vec::new());
    let (mut parked_virtuals, mut parked_virtual_ks): (Vec<ParkedVirtualMeta>, Vec<usize>) =
        (Vec::new(), Vec::new());
    let (mut has_pixel_aspect, mut has_pixels) = (false, false);

    for (k, old) in slice.iter().enumerate() {
        let rel_parent = match old.parent() {
            Some(p) if p >= flat.start => Some(p - flat.start),
            _ => None,
        };
        slots.push(old.taffy);
        if old.cold.get().and_then(|c| c.pixel_aspect).is_some() { has_pixel_aspect = true; }
        if old.vis.pixels.is_some() { has_pixels = true; }
        if old.virtual_list() {
            let meta = capture_virtual_meta(ctx, flat, k, taffy, &parked_virtuals, &parked_virtual_ks)?;
            parked_virtual_ks.push(k);
            parked_virtuals.push(meta);
        }

        let mut n = old.clone();
        // Preserve `n.id` and `n.epoch` so warm remounts keep `NodeId` invariant (`TextQuads` and
        // `PaintBank` hits, zero `path_ids` churn across tab switches).
        n.taffy = PARKED_TAFFY_SENTINEL;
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
        if n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| !r.live.is_empty())
            && let Some(rare) = n.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some())
        {
            for b in &mut rare.live { b.seen = None; }
        }
        // Drop `TextLayout` handles on park while keeping Taffy `CompactCache` + `TextSpec`'s
        // cached `shape_key`; `stage_unmounted_for_park` promotes staged entries into SLRU once
        // accepted. `0` is a valid initial `shaped_epoch`, so zero `n.epoch` directly for waiting
        // paragraphs or columns/custom layouts to force a fresh epoch on splice.
        if n.has_text() {
            let invalidate_epoch = (n.layout_released() && n.text_spec().is_some_and(|s| s.by_line))
                || matches!(n.text_layout(), Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting())
                || matches!(
                    n.text_layout(),
                    Some(crate::text::TextLayout::Columns(_) | crate::text::TextLayout::Custom(_))
                );
            n.set_text_layout(None);
            if invalidate_epoch { n.epoch = 0; }
        }
        if n.motion_idx >= 2 && n.motion_idx != types::NodeTables::OVERFLOW {
            motions.push((k as u32, ctx.tables.node_motion(&n)));
            n.motion_idx = types::NodeTables::DEFAULT_MOTION;
        }
        if n.hover_within_idx >= 1 && n.hover_within_idx != types::NodeTables::OVERFLOW {
            if let Some(hw) = ctx.tables.node_hover_within(&n) { hover_withins.push((k as u32, hw)); }
            n.hover_within_idx = types::NodeTables::NO_HOVER_WITHIN;
        }
        if n.lang_idx >= 1 && n.lang_idx != types::NodeTables::OVERFLOW {
            if let Some(lang) = ctx.tables.node_lang(&n) { langs.push((k as u32, lang)); }
            n.lang_idx = types::NodeTables::NO_LANG;
        }
        nodes.push(n);
    }

    let virtuals_bytes: usize = parked_virtuals.iter().map(ParkedVirtualMeta::estimated_bytes).sum();
    let slots_bytes = len.saturating_mul(size_of::<SlotId>());
    let estimated_bytes = size_of::<ParkedFlatCore>()
        .saturating_add(estimate_nodes_backing_bytes(
            &nodes, &scratch.memo_owned, &mut scratch.local_seen, &mut scratch.probe_seen,
        ))
        .saturating_add(nodes.len().saturating_mul(size_of::<Node>()))
        .saturating_add(motions.len().saturating_mul(size_of::<(u32, Spring)>()))
        .saturating_add(hover_withins.len().saturating_mul(size_of::<(u32, (Anim, Anim))>()))
        .saturating_add(langs.len().saturating_mul(size_of::<(u32, crate::text::Language)>()))
        .saturating_add(nested_flats.len().saturating_mul(size_of::<NestedFlat>()))
        .saturating_add(virtuals_bytes);
    if estimated_bytes.saturating_add(slots_bytes) > max_bytes { return None; }

    let slots = slots.into_boxed_slice();
    taffy.stage_park_slots(
        &slots,
        |k| nodes[k].parent().is_none(),
        |k| super::should_clear_parked_cache(&slice[k]),
    );
    #[allow(clippy::arc_with_non_send_sync)]
    let core = Arc::new(ParkedFlatCore {
        key, root_id: flat.root_id, inherited: flat.inherited, hover_within: flat.hover_within,
        text_epoch: ctx.outgoing_epoch, scale_bits: flat.inherited.scale_bits,
        has_pixel_aspect, has_pixels,
        nodes: nodes.into_boxed_slice(), motions: motions.into_boxed_slice(),
        hover_withins: hover_withins.into_boxed_slice(), langs: langs.into_boxed_slice(),
        nested_flats, virtuals: Arc::from(parked_virtuals), estimated_bytes,
    });
    Some(ParkedFlatSubtree::new_pending(core, slots))
}
