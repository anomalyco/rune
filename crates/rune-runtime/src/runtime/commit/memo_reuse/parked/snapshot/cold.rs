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
    pub(super) old: types::OldTreeView<'a>,
    pub(super) taffy: &'a LayoutEngine,
    pub(super) virtuals: &'a HashMap<String, VirtualList>,
    pub(super) outer_scroll_path: &'a str,
    pub(super) outer_horizontal: bool,
}

pub(super) struct BuildCtx<'a> {
    pub(super) old: types::OldTreeView<'a>,
    pub(super) tables: &'a types::NodeTables,
    pub(super) virtuals: &'a HashMap<String, VirtualList>,
    pub(super) outgoing_epoch: u64,
}

#[inline]
pub(super) fn virtual_deps_gen(v: &VirtualList) -> Option<u64> {
    v.selection
        .pins
        .source()
        .and_then(|s| s.rebuild())
        .and_then(|r| r.deps.as_ref())
        .map(crate::memo::deferred::Deferred::generation)
}

fn check_nested_entry(
    old: &types::OldTreeView<'_>,
    flattened_siblings: &HashMap<SiblingSpanKey, FlattenedSiblingSpan>,
    entry: &SpanEntry,
    outer_target: FlatTarget,
    slots: &[types::NodeSlot],
    slot_to_k: &HashMap<types::NodeSlot, u32>,
) -> Option<NestedFlat> {
    if entry.target == outer_target || entry.node_count == 0 {
        return None;
    }
    let k0 = *slot_to_k.get(&entry.first_root)? as usize;
    let end = k0.checked_add(entry.node_count)?;
    if end > slots.len() {
        return None;
    }
    let in_range = |slot: types::NodeSlot, lo: usize, hi: usize| -> bool {
        slot_to_k
            .get(&slot)
            .is_some_and(|&pk| (pk as usize) >= lo && (pk as usize) < hi)
    };
    match entry.target {
        FlatTarget::Memo(_) | FlatTarget::List(_) => {
            for &s in &slots[k0 + 1..end] {
                if !in_range(old.old_parent_of(s)?, k0, end) {
                    return None;
                }
            }
        }
        FlatTarget::Sibling(sk) => {
            let sib = flattened_siblings.get(&sk)?;
            if sib.roots.is_empty() || sib.roots.len() != sib.root_ids.len() {
                return None;
            }
            let sib_parent = old.old_parent_of(slots[k0])?;
            let mut root_idx = 0usize;
            for (offset, &s) in slots[k0..end].iter().enumerate() {
                let p = old.old_parent_of(s)?;
                if p == sib_parent {
                    if sib.roots.get(root_idx).copied() != Some(s) {
                        return None;
                    }
                    root_idx += 1;
                } else if !in_range(p, k0, k0 + offset) {
                    return None;
                }
            }
            if root_idx != sib.roots.len() {
                return None;
            }
        }
    }
    if end < slots.len()
        && old.old_parent_of(slots[end]).is_some_and(|p| in_range(p, k0, end))
    {
        return None;
    }
    Some(NestedFlat {
        target: entry.target,
        offset: k0 as u32,
        len: entry.node_count as u32,
        inherited: entry.inherited,
        hover_within: entry.hover_within,
    })
}

#[cold] #[inline(never)]
pub(super) fn collect_nested_spans(
    old: &types::OldTreeView<'_>,
    flattened_siblings: &HashMap<SiblingSpanKey, FlattenedSiblingSpan>,
    all_spans: &[SpanEntry],
    spans_by_root: &[(types::NodeSlot, u32)],
    outer_key: ParkedKey,
    slots: &[types::NodeSlot],
    slot_to_k: &HashMap<types::NodeSlot, u32>,
) -> Box<[NestedFlat]> {
    let outer_target = outer_key.flat_target();
    let mut nested = Vec::new();
    if all_spans.len() <= slots.len() {
        for entry in all_spans {
            if let Some(nf) =
                check_nested_entry(old, flattened_siblings, entry, outer_target, slots, slot_to_k)
            {
                nested.push(nf);
            }
        }
    } else {
        for &s in slots {
            let mut pos = spans_by_root.partition_point(|&(r, _)| r < s);
            while let Some(&(r, idx)) = spans_by_root.get(pos) {
                if r != s {
                    break;
                }
                if let Some(nf) = check_nested_entry(
                    old, flattened_siblings, &all_spans[idx as usize], outer_target, slots, slot_to_k,
                ) {
                    nested.push(nf);
                }
                pos += 1;
            }
        }
    }
    nested.into_boxed_slice()
}

#[cold] #[inline(never)]
pub(super) fn seed_memo_candidates(
    memo: &crate::memo::MemoCache,
    parked: &ParkedSubtrees,
    bufs: &mut ParkStageBufs,
    taffy: &LayoutEngine,
    ci: usize,
) {
    let first_key = bufs.candidates.get(ci).map(|&(k, _, _)| k);
    for (offset, &(ck, first_root, _)) in bufs.candidates[ci..].iter().enumerate() {
        if bufs.covered_slots.contains(&first_root)
            || (offset > 0 && parked.live_core(ck).is_some())
        {
            continue;
        }
        if let Some(id) = ck.built_id() {
            bufs.wanted_ids.insert(id);
        }
    }
    for s in &bufs.all_spans {
        if bufs.covered_slots.contains(&s.first_root)
            || taffy.is_slot_mounted(SlotId(s.first_root as u32))
        {
            continue;
        }
        let pk = ParkedKey::from_flat_target(s.target);
        if (Some(pk) == first_key || parked.live_core(pk).is_none())
            && let Some(id) = pk.built_id()
        {
            bufs.wanted_ids.insert(id);
        }
    }
    memo.seed_built_rc_addrs(&bufs.wanted_ids, &mut bufs.memo_owned);
}

#[cold] #[inline(never)]
pub(super) fn seed_memo_single(
    memo: &crate::memo::MemoCache,
    bufs: &mut ParkStageBufs,
    key: ParkedKey,
    nested: &[NestedFlat],
) {
    if !bufs.wanted_ids.is_empty() {
        bufs.wanted_ids.clear();
    }
    if let Some(id) = key.built_id() {
        bufs.wanted_ids.insert(id);
    }
    for nf in nested {
        if let Some(id) = ParkedKey::from_flat_target(nf.target).built_id() {
            bufs.wanted_ids.insert(id);
        }
    }
    memo.seed_built_rc_addrs(&bufs.wanted_ids, &mut bufs.memo_owned);
}

#[cold] #[inline(never)]
pub(super) fn capture_nested_meta(
    list_slot: types::NodeSlot,
    outer_slot: types::NodeSlot,
    v: &VirtualList,
    ctx: &NestedMetaCtx<'_>,
) -> Option<ParkedNestedMeta> {
    if !v.nested
        || v.horizontal != ctx.outer_horizontal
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
        || v.scroll_path.as_str() != ctx.outer_scroll_path
    {
        return None;
    }
    let layout = ctx.taffy.layout(SlotId(list_slot as u32));
    let cross = if v.horizontal { layout.h } else { layout.w };
    if !(cross.is_finite() && cross > 0.0) {
        return None;
    }
    let rows = v.selection.pins.source().and_then(|s| s.rebuild()).cloned()?;
    if rows.count != v.keys.len() || rows.deps.is_none() || !rows.is_tracked() {
        return None;
    }
    let limit = ctx.old.saved_slot_len();
    let (mut child, mut steps, mut passed_outer) = (list_slot, 0usize, false);
    let (scroll_spec, scroll_axes, scroll_edges) = loop {
        steps += 1;
        if steps > limit {
            return None;
        }
        let p = ctx.old.old_parent_of(child)?;
        let pn = ctx.old.old_node(p)?;
        let matches_axis = if v.horizontal { pn.scroll_axes.x() } else { pn.scroll_axes.y() };
        if !passed_outer {
            if pn.virtual_list() {
                let row_key = ctx.old.old_node(child)?.key.as_deref()?;
                let pv = ctx.virtuals.get(pn.path.as_str())?;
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
            if p == outer_slot {
                passed_outer = true;
                if let Some(spec) = pn.scroll
                    && matches_axis
                {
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

/// Collects the direct present child row keys mounted under `list_slot` and verifies exact 1-to-1
/// identity with `v.mounted_indices()`.
#[cold] #[inline(never)]
fn collect_mounted_row_keys(
    old: &types::OldTreeView<'_>,
    list_slot: types::NodeSlot,
    v: &VirtualList,
) -> Option<Box<[Box<str>]>> {
    let mut expected = v.mounted_indices();
    let mut keys = Vec::new();
    for c in old.old_children(list_slot) {
        if !old.old_is_present(c) {
            continue;
        }
        let row_i = expected.next()?;
        let row_key = old.old_node(c)?.key.as_deref()?;
        if row_key != v.keys[row_i].as_str() {
            return None;
        }
        keys.push(row_key.into());
    }
    expected.next().is_none().then(|| keys.into_boxed_slice())
}

#[cold] #[inline(never)]
fn capture_virtual_meta(
    ctx: &BuildCtx<'_>,
    list_slot: types::NodeSlot,
    taffy: &LayoutEngine,
    parked_virtuals: &[ParkedVirtualMeta],
    parked_virtual_slots: &[types::NodeSlot],
) -> Option<ParkedVirtualMeta> {
    let old = ctx.old.old_node(list_slot)?;
    let v = ctx.virtuals.get(old.path.as_str())?;
    let mounted = v.mounted.clone()?;
    let deferred_row_range = v.has_deferred_overscan_fill().then(|| v.mounted_row_range());
    let mounted_keys = collect_mounted_row_keys(&ctx.old, list_slot, v)?;
    let measured_env = v.measured_env()?;
    let nested = parked_virtuals
        .iter()
        .position(|o| is_descendant_path(old.path.as_str(), o.path.as_ref()))
        .and_then(|oi| {
            let outer = &parked_virtuals[oi];
            let nested_ctx = NestedMetaCtx {
                old: ctx.old,
                taffy,
                virtuals: ctx.virtuals,
                outer_scroll_path: outer.scroll_path.as_ref(),
                outer_horizontal: outer.horizontal,
            };
            capture_nested_meta(list_slot, parked_virtual_slots[oi], v, &nested_ctx).map(Box::new)
        });
    Some(ParkedVirtualMeta {
        path: old.path.as_str().into(),
        mounted,
        deferred_row_range,
        mounted_keys,
        row_reads: v.row_reads.clone(),
        deps_gen: virtual_deps_gen(v),
        group_path: v.selection.scope.group_path.as_deref().map(Into::into),
        scroll_path: v.scroll_path.as_str().into(),
        top: v.top,
        horizontal: v.horizontal,
        grid_cols: v.grid_cols,
        measured_env,
        selection_scope: v.selection.scope.clone(),
        nested,
    })
}

#[cold] #[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn build_parked_subtree(
    ctx: &BuildCtx<'_>,
    key: ParkedKey,
    root_id: NodeId,
    inherited: InheritedFlatten,
    hover_within: Option<(Anim, Anim)>,
    slot_list: &[types::NodeSlot],
    slot_to_k: &HashMap<types::NodeSlot, u32>,
    taffy: &mut LayoutEngine,
    nested_flats: Box<[NestedFlat]>,
    memo_owned: &HashSet<usize>,
    local_seen: &mut HashSet<usize>,
    probe_seen: &mut HashSet<usize>,
    max_bytes: usize,
) -> Option<ParkedFlatSubtree> {
    let len = slot_list.len();
    let (mut nodes, mut slots) = (Vec::with_capacity(len), Vec::with_capacity(len));
    let (mut motions, mut hover_withins, mut langs) = (Vec::new(), Vec::new(), Vec::new());
    let (mut parked_virtuals, mut parked_virtual_slots): (Vec<ParkedVirtualMeta>, Vec<types::NodeSlot>) =
        (Vec::new(), Vec::new());
    let (mut has_pixel_aspect, mut has_pixels) = (false, false);

    for (k, &s) in slot_list.iter().enumerate() {
        let old = ctx.old.old_node(s)?;
        let rel_parent = old
            .parent()
            .and_then(|p| slot_to_k.get(&p).copied().map(|pk| pk as usize))
            .filter(|&pk| pk < k);
        slots.push(SlotId(s as u32));
        if old.cold.get().and_then(|c| c.pixel_aspect).is_some() {
            has_pixel_aspect = true;
        }
        if old.vis.pixels.is_some() {
            has_pixels = true;
        }
        if old.virtual_list() {
            let meta =
                capture_virtual_meta(ctx, s, taffy, &parked_virtuals, &parked_virtual_slots)?;
            parked_virtual_slots.push(s);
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
            for b in &mut rare.live {
                b.seen = None;
            }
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
            if invalidate_epoch {
                n.epoch = 0;
            }
        }
        if n.motion_idx >= 2 && n.motion_idx != types::NodeTables::OVERFLOW {
            motions.push((k as u32, ctx.tables.node_motion(&n)));
            n.motion_idx = types::NodeTables::DEFAULT_MOTION;
        }
        if n.hover_within_idx >= 1 && n.hover_within_idx != types::NodeTables::OVERFLOW {
            if let Some(hw) = ctx.tables.node_hover_within(&n) {
                hover_withins.push((k as u32, hw));
            }
            n.hover_within_idx = types::NodeTables::NO_HOVER_WITHIN;
        }
        if n.lang_idx >= 1 && n.lang_idx != types::NodeTables::OVERFLOW {
            if let Some(lang) = ctx.tables.node_lang(&n) {
                langs.push((k as u32, lang));
            }
            n.lang_idx = types::NodeTables::NO_LANG;
        }
        nodes.push(n);
    }

    let virtuals_bytes: usize = parked_virtuals
        .iter()
        .map(ParkedVirtualMeta::estimated_bytes)
        .sum();
    let slots_bytes = len.saturating_mul(size_of::<SlotId>());
    let estimated_bytes = size_of::<ParkedFlatCore>()
        .saturating_add(estimate_nodes_backing_bytes(
            &nodes, memo_owned, local_seen, probe_seen,
        ))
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
        |k| super::should_clear_parked_cache(ctx.old.old_node(slot_list[k]).expect("validated slot")),
    );
    #[allow(clippy::arc_with_non_send_sync)]
    let core = Arc::new(ParkedFlatCore {
        key,
        root_id,
        inherited,
        hover_within,
        text_epoch: ctx.outgoing_epoch,
        scale_bits: inherited.scale_bits,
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
