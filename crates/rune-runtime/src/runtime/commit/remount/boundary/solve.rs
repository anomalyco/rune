//! Subtree Taffy execution, interior in-place placement & text walk, and fail-closed post-checks
//! for `LayoutBoundary` virtual remounts.

use crate::el::{Flow, Pin};

use super::text_spans::{
    bit_get, bit_set, first_present_child_slot, next_preorder_within_present,
    populate_solve_bitsets, take_remount_solve_scratch,
};
use super::*;
use super::{EmitBoundary, RemountBoundaryBlocker, RemountBoundaryEnv, validate_interior_subtree};

#[inline(always)]
fn boxes_clean_since_apply(taffy: &LayoutEngine) -> bool { taffy.boxes_clean_since_apply() }

#[inline(always)]
fn is_box_written(taffy: &LayoutEngine, slot: rune_layout::SlotId) -> bool { taffy.is_box_written(slot) }

#[inline]
#[doc(hidden)] pub fn box_layout_bit_exact(a: BoxLayout, b: BoxLayout) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
        && a.inset.map(f32::to_bits) == b.inset.map(f32::to_bits)
}

/// Unconditionally clears Taffy layout caches on `boundary_idx` and every ancestor up to the root.
#[doc(hidden)] pub fn dirty_boundary_ancestors_to_root(
    taffy: &mut LayoutEngine,
    tree: &types::TreeState,
    boundary_idx: usize,
) {
    let mut cur = Some(boundary_idx);
    let mut steps = 0usize;
    let limit = tree.slot_cap();
    while let Some(idx) = cur {
        if !tree.is_present(idx) {
            break;
        }
        let n = tree.node(idx);
        taffy.mark_dirty_and_ancestors(n.taffy, std::iter::empty());
        steps += 1;
        if steps > limit {
            break;
        }
        cur = n.parent();
    }
}

fn style_ready_for_subtree(st: &CompactStyle, bl: BoxLayout) -> bool {
    let w = st.size().width.into_raw();
    let h = st.size().height.into_raw();
    if w.tag() != CompactLength::LENGTH_TAG
        || w.value().to_bits() != bl.w.to_bits()
        || h.tag() != CompactLength::LENGTH_TAG
        || h.value().to_bits() != bl.h.to_bits()
    {
        return false;
    }
    let m = CoreStyle::margin(st);
    let zero_margin = [m.left, m.right, m.top, m.bottom].into_iter().all(|d| {
        let r = d.into_raw();
        r.tag() == CompactLength::LENGTH_TAG && r.value() == 0.0
    });
    if !zero_margin {
        return false;
    }
    if st.position().is_out_of_flow() {
        let ins = st.inset();
        if (super::is_fixed_lpa(ins.left) && super::is_fixed_lpa(ins.right))
            || (super::is_fixed_lpa(ins.top) && super::is_fixed_lpa(ins.bottom))
        {
            return false;
        }
    }
    true
}

fn pinned_subtree_style(orig: &CompactStyle, bl: BoxLayout) -> CompactStyle {
    let mut pinned = orig.clone();
    pinned.set_size(Size {
        width: Dimension::length(bl.w),
        height: Dimension::length(bl.h),
    });
    pinned.set_min_width(LengthPercentageAuto::AUTO);
    pinned.set_min_height(LengthPercentageAuto::AUTO);
    pinned.set_max_width(LengthPercentageAuto::AUTO);
    pinned.set_max_height(LengthPercentageAuto::AUTO);
    pinned.set_margin_x(0.0);
    pinned.set_margin_y(0.0);
    if pinned.position().is_out_of_flow() {
        pinned.set_position(Position::Relative);
        pinned.set_inset(Rect::auto());
    }
    pinned
}

/// Propagates `scroll_idx`'s updated `first_baseline` up its flex ancestor spine whenever the
/// spine child is the startmost in-flow child of a non-contained `NoWrap` ancestor, keeping cached
/// ancestor baselines bit-exact for both `--tree` inspection and any subsequent rebuild that
/// enables `items_baseline()` on an ancestor.
fn propagate_spine_first_baseline(taffy: &mut LayoutEngine, tree: &types::TreeState, scroll_idx: usize) {
    let mut child_idx = scroll_idx;
    while let Some(parent_idx) = tree.parent_of(child_idx) {
        if !tree.is_present(parent_idx) {
            break;
        }
        let child_taffy = tree.node(child_idx).taffy;
        let parent_taffy = tree.node(parent_idx).taffy;
        let parent_bl = taffy.box_layout(parent_taffy);
        let parent_inner_h = (parent_bl.h - parent_bl.inset[1] - parent_bl.inset[3]).max(0.0);
        let (child_pos, child_ov_y, child_rel_y, child_bl, child_base) = {
            let cst = taffy.style(child_taffy);
            let ins = cst.inset();
            let resolve_rel = |raw: CompactLength| -> Option<f32> {
                if !raw.value().is_finite() {
                    return None;
                }
                match raw.tag() {
                    CompactLength::LENGTH_TAG => Some(raw.value()),
                    CompactLength::PERCENT_TAG => Some(raw.value() * parent_inner_h),
                    _ => None,
                }
            };
            let rel_y = if cst.position() == Position::Relative {
                resolve_rel(ins.top.into_raw())
                    .or_else(|| resolve_rel(ins.bottom.into_raw()).map(|v| -v))
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            (
                cst.position(),
                CoreStyle::overflow(cst).y,
                rel_y,
                taffy.box_layout(child_taffy),
                taffy.first_baseline(child_taffy),
            )
        };
        if child_pos.is_out_of_flow() {
            break;
        }
        let (parent_suppresses, parent_dir, parent_wrap) = {
            let pst = taffy.style(parent_taffy);
            (
                pst.contain().contains(Contain::LAYOUT),
                pst.flex_direction(),
                pst.flex_wrap(),
            )
        };
        if parent_suppresses
            || parent_wrap != FlexWrap::NoWrap
            || !matches!(
                parent_dir,
                FlexDirection::Column | FlexDirection::Row | FlexDirection::RowReverse
            )
            || validation::has_preceding_in_flow_sibling(taffy, tree, parent_idx, child_idx)
        {
            break;
        }
        // Match Taffy 0.15 compute_flexbox_layout: only row flex containers clamp a
        // scroll-container child's first baseline to [0.0, child_bl.h]; column containers
        // propagate child_base.unwrap_or(child_bl.h) unclamped.
        let inner_baseline = {
            let baseline = child_base.unwrap_or(child_bl.h);
            if matches!(parent_dir, FlexDirection::Row | FlexDirection::RowReverse)
                && child_ov_y.is_scroll_container()
            {
                baseline.min(child_bl.h).max(0.0)
            } else {
                baseline
            }
        };
        let baseline_y = if child_rel_y != 0.0 {
            child_bl.y - child_rel_y
        } else {
            child_bl.y
        };
        taffy.set_first_baseline(parent_taffy, Some(baseline_y + inner_baseline));
        child_idx = parent_idx;
    }
}

#[inline]
fn write_origin_if_changed(
    origins: &mut [[f32; 2]],
    undo: &mut types::CommitUndo,
    i: usize,
    next: [f32; 2],
) -> bool {
    let prev = origins[i];
    if prev[0].to_bits() != next[0].to_bits() || prev[1].to_bits() != next[1].to_bits() {
        if undo.saved_valid && i < undo.saved_slot_len {
            undo.record_origin(i, prev);
        }
        origins[i] = next;
        true
    } else {
        false
    }
}

#[inline]
fn place_interior_node(
    taffy: &LayoutEngine,
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    skip_node_undo: &mut [u64],
    i: usize,
) -> bool {
    let (rtl_parent, parent, taffy_slot) = {
        let n = tree.node(i);
        let p = n.parent();
        let rtl = p.is_some_and(|p| tree.node(p).flow() == Flow::Rtl && n.pin() == Pin::Flowing);
        (rtl, p, n.taffy)
    };
    let mut l = taffy.box_layout(taffy_slot);
    if rtl_parent && let Some(p) = parent {
        l.x = types::NodeGeom::with_overrides(taffy, &tree.local_overrides).w(tree.node(p)) - l.x - l.w;
    }
    let target_flags = if rtl_parent {
        types::NodeGeomFlags(types::NodeGeomFlags::RTL_MIRRORED_PARENT)
    } else {
        types::NodeGeomFlags::EMPTY
    };
    let tl = tree.split_layout_mut();
    let n = &mut tl.nodes[i];
    if n.geom_flags != target_flags {
        if undo.saved_valid && i < undo.saved_slot_len && !bit_get(skip_node_undo, i) {
            undo.record_updated_node(i, n.clone());
            bit_set(skip_node_undo, i);
        }
        if n.geom_flags.has_local_override()
            && let Some(prev) = tl.local_overrides.remove(&n.id)
            && undo.saved_valid
        {
            undo.record_override(n.id, Some(prev));
        }
        n.geom_flags = target_flags;
    }
    let [px, py] = parent.map_or([0.0, 0.0], |p| tl.root_origins[p]);
    write_origin_if_changed(tl.root_origins, undo, i, [px + l.x, py + l.y])
}

/// Places `scroll_idx`'s present descendants in pre-order directly on `tree`, skipping geometry
/// writes on untouched slots whose Taffy box was not rewritten and populating `clean_text_bits` so
/// `layout_remount_scrollport_text` skips verified-clean text nodes in O(1).
#[allow(clippy::too_many_arguments)]
fn place_interior_subtree(
    taffy: &LayoutEngine,
    tree: &mut types::TreeState,
    undo: &mut types::CommitUndo,
    dirty_bits: &[u64],
    skip_node_undo: &mut [u64],
    scroll_idx: usize,
    saved_origins_len: usize,
    text_check: Option<(u64, u32)>,
    clean_text_bits: &mut [u64],
    origin_changed_bits: &mut [u64],
    any_clean_text: &mut bool,
) -> usize {
    let boxes_clean = boxes_clean_since_apply(taffy);
    let saved_len = if undo.saved_valid { undo.saved_slot_len } else { saved_origins_len };
    let origin_limit = saved_origins_len.min(saved_len);
    let mut placed_count = 0usize;
    let mut cur = first_present_child_slot(tree.slots_slice(), tree.topo(), scroll_idx);
    while let Some(i) = cur {
        let next = next_preorder_within_present(tree.slots_slice(), tree.topo(), scroll_idx, i);
        let (parent, parent_is_inline, can_fast, is_dirty, prev_flags) = {
            let n = tree.node(i);
            let p = n.parent();
            let (p_rtl, p_inline) = match p {
                Some(pi) => {
                    let pn = tree.node(pi);
                    (
                        pn.flow() == Flow::Rtl,
                        pn.text_spec().is_some_and(text_layout::needs_inline_placement),
                    )
                }
                None => (false, false),
            };
            let is_dirty = bit_get(dirty_bits, i);
            let fast = boxes_clean
                && !is_dirty
                && i < origin_limit
                && n.id != NodeId(0)
                && n.geom_flags == types::NodeGeomFlags::EMPTY
                && !n.deferred_offscreen()
                && !is_box_written(taffy, n.taffy)
                && n.flow() != Flow::Rtl
                && !p_rtl
                && !n.text_spec().is_some_and(text_layout::needs_inline_placement);
            (p, p_inline, fast, is_dirty, n.geom_flags)
        };
        if can_fast {
            if let Some(p) = parent
                && bit_get(origin_changed_bits, p)
            {
                let ol = taffy.box_layout(tree.node(i).taffy);
                let [px, py] = tree.root_origins[p];
                if write_origin_if_changed(&mut tree.root_origins, undo, i, [px + ol.x, py + ol.y]) {
                    bit_set(origin_changed_bits, i);
                }
            }
            if let Some((te, sb)) = text_check {
                let n = tree.node(i);
                if n.cold.text_ref().is_none() {
                    bit_set(clean_text_bits, i);
                } else if !parent_is_inline {
                    let g = types::NodeGeom::with_overrides(taffy, &tree.local_overrides);
                    if let Some(has_text) =
                        super::text_spans::remount_node_text_clean_in_span(n, g, te, sb)
                    {
                        *any_clean_text |= has_text;
                        bit_set(clean_text_bits, i);
                    }
                }
            }
            #[cfg(debug_assertions)]
            {
                let n = tree.node(i);
                let expected = taffy.box_layout(n.taffy);
                let cg = types::NodeGeom::with_overrides(taffy, &tree.local_overrides)
                    .with_origins(&tree.root_origins);
                debug_assert!(
                    types::rect_bits_eq(
                        cg.local_tree(tree, i),
                        MRect::new(expected.x, expected.y, expected.w, expected.h)
                    ),
                    "remount interior clean slot local mismatch at node {i}"
                );
                let [px, py] = parent.map_or([0.0, 0.0], |p| tree.root_origins[p]);
                let ex = px + expected.x;
                let ey = py + expected.y;
                debug_assert_eq!(
                    cg.target_tree(tree, i).map(f32::to_bits),
                    [ex, ey, ex + expected.w, ey + expected.h].map(f32::to_bits),
                    "remount interior clean slot target mismatch at node {i}"
                );
                debug_assert_eq!(
                    cg.inset(n).map(f32::to_bits),
                    expected.inset.map(f32::to_bits),
                    "remount interior clean slot inset mismatch at node {i}"
                );
            }
            cur = next;
            continue;
        }

        if place_interior_node(taffy, tree, undo, skip_node_undo, i) {
            bit_set(origin_changed_bits, i);
        }
        placed_count += 1;
        if let Some((te, sb)) = text_check {
            let n = tree.node(i);
            if n.cold.text_ref().is_none() {
                bit_set(clean_text_bits, i);
            } else if boxes_clean
                && !is_dirty
                && (prev_flags.0 & !types::NodeGeomFlags::RTL_MIRRORED_PARENT) == 0
                && (n.geom_flags.0 & !types::NodeGeomFlags::RTL_MIRRORED_PARENT) == 0
                && !n.deferred_offscreen()
                && !n.text_spec().is_some_and(text_layout::needs_inline_placement)
                && !parent_is_inline
            {
                let cur_g = types::NodeGeom::with_overrides(taffy, &tree.local_overrides);
                let old_g = tree.prev_geom(taffy);
                if cur_g.w(n).to_bits() == old_g.w(n).to_bits()
                    && cur_g.h(n).to_bits() == old_g.h(n).to_bits()
                    && types::inset_bits_eq(cur_g.inset(n), old_g.inset(n))
                    && let Some(has_text) =
                        super::text_spans::remount_node_text_clean_in_span(n, cur_g, te, sb)
                {
                    *any_clean_text |= has_text;
                    bit_set(clean_text_bits, i);
                }
            }
        }
        cur = next;
    }
    placed_count
}

impl Measurement<'_> {
    /// Solves `scroll_idx`'s subtree via `compute_subtree_layout_with_trailing`, leaving exterior
    /// geometry untouched in `self.tree`, and runs interior placement & text layout.
    ///
    /// Returns `Ok((scroll_idx, clean))` when every pre- and post-check holds, or
    /// `Err((blocker, boundary_idx_to_dirty))` so the caller can dirty exterior ancestors and fall
    /// back cleanly to full-root `self.solve`.
    #[doc(hidden)] pub fn try_solve_remount_boundary(
        &mut self,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        emit_boundary: EmitBoundary,
        env: &RemountBoundaryEnv,
    ) -> Result<(usize, memo_reuse::CleanScrollport), (RemountBoundaryBlocker, Option<usize>)> {
        #[cfg(not(any(test, feature = "test-helpers")))]
        let _ = env;
        let scroll_idx = emit_boundary.scroll_idx;
        if let Some(blocker) = emit_boundary.blocker {
            return Err((blocker, Some(scroll_idx)));
        }
        if !self.tree.is_present(scroll_idx) {
            return Err((RemountBoundaryBlocker::Scrollport, None));
        }
        if emit_boundary.plan_indices.is_empty() {
            return Err((RemountBoundaryBlocker::MultiOrItems, Some(scroll_idx)));
        }
        let projected_new_lists: Vec<usize> = emit_boundary
            .projected_plan_positions
            .iter()
            .map(|&pos| emit_boundary.plan_indices[pos])
            .collect();

        let (scroll_id, scroll_taffy) = {
            let sn = self.tree.node(scroll_idx);
            (sn.id, sn.taffy)
        };
        let clean_prev_scroll = scroll_id != NodeId(0)
            && self.commits.checked_sub(1).is_some_and(|prev_commit| {
                self.memo_reuse.remount_clean_scrollport.is_some_and(|s| {
                    s.scroll_id == scroll_id
                        && s.scroll_taffy == scroll_taffy
                        && s.commit == prev_commit
                        && s.scroll_idx == scroll_idx
                })
            });
        let interior_visited = match validate_interior_subtree(
            taffy,
            &*self.tree,
            &self.delta,
            scroll_idx,
            &emit_boundary.plan_indices,
            clean_prev_scroll,
        ) {
            Ok(v) => v,
            Err(blocker) => {
                self.memo_reuse.remount_clean_scrollport = None;
                return Err((blocker, Some(scroll_idx)));
            }
        };
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.memo_reuse.remount_last_interior_visited = interior_visited;
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        let _ = interior_visited;
        if emit_boundary.layout_reads.interior_shadows_deferred_reads(&*self.tree, scroll_idx)
            || emit_boundary.interior_shadows_exterior_above(&*self.tree, scroll_idx)
        {
            return Err((
                RemountBoundaryBlocker::CrossBoundary(CrossBoundarySubreason::ShadowCheck),
                Some(scroll_idx),
            ));
        }
        if let Err(blocker) = super::overlay::validate_exterior_overlay_targets_post_emit(
            taffy,
            &*self.tree,
            &self.delta,
            scroll_idx,
            &emit_boundary.exterior_overlay_targets,
        ) {
            return Err((blocker, Some(scroll_idx)));
        }

        let mut solve_scratch = take_remount_solve_scratch();
        populate_solve_bitsets(&mut solve_scratch, self.tree.slot_cap(), &self.delta, &self.undo);
        let start_text_epoch = emit_boundary.start_text_epoch;
        {
            let tree = &*self.tree;
            for idx in tree.walk_present_from(scroll_idx).skip(1) {
                if bit_get(&solve_scratch.inserted, idx) {
                    continue;
                }
                let n = tree.node(idx);
                if bit_get(&solve_scratch.updated, idx) {
                    let vm_only = self.undo.updated_nodes.iter().find(|(s, _)| *s == idx).map_or_else(
                        || self.undo.commit_flags.iter().any(|&(s, _)| s == idx),
                        |(_, old)| old.id == n.id && types::NodeColdSlot::cold_ptr_eq(&old.cold, &n.cold),
                    );
                    if !vm_only {
                        continue;
                    }
                }
                if n.text().is_some() && n.text_epoch() != start_text_epoch {
                    return Err((RemountBoundaryBlocker::SizingOrEpoch, Some(scroll_idx)));
                }
            }
        }

        let scale = self.env.scale;
        let old_scroll_bl = taffy.box_layout(scroll_taffy);
        let sub_room = Size {
            width: AvailableSpace::Definite(old_scroll_bl.w),
            height: AvailableSpace::Definite(old_scroll_bl.h),
        };
        let newly_pinned_orig = if style_ready_for_subtree(taffy.style(scroll_taffy), old_scroll_bl) {
            taffy.mark_dirty_and_ancestors(scroll_taffy, std::iter::empty());
            None
        } else {
            let orig = taffy.style(scroll_taffy).clone();
            let pinned = pinned_subtree_style(&orig, old_scroll_bl);
            taffy.set_style_and_mark_ancestors(scroll_taffy, pinned, std::iter::empty());
            Some(orig)
        };
        relayout::reset_taffy_visits(taffy);
        {
            let _layout_time =
                crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Layout);
            let tree = &*self.tree;
            text_layout::compute_subtree_layout_with_trailing(
                taffy,
                scroll_taffy,
                sub_room,
                tree.slots_slice(),
                &tree.tables,
                text,
                scale,
                &[],
            );
        }
        #[cfg(any(test, feature = "test-helpers"))]
        if env.inject_mid_pass_epoch_bump {
            let next_lang = crate::text::Language::parse("ja").ok();
            if !text.set_language(next_lang) {
                let _ = text.set_language(crate::text::Language::parse("ko").ok());
            }
        }

        let new_scroll_bl = taffy.box_layout(scroll_taffy);
        // Immediately restore the authored style on `scroll_taffy` (preserving resolved geometry
        // and `first_baseline` while invalidating cached `LayoutInput` keys) so no downstream
        // reader, resize, retained pass, or fallback ever sees the temporary pinned style.
        if let Some(orig) = newly_pinned_orig {
            taffy.restore_style_after_subtree(scroll_taffy, orig);
        }
        if text.text_epoch() != start_text_epoch
            || !box_layout_bit_exact(old_scroll_bl, new_scroll_bl)
        {
            self.record_remount_layout_work(taffy, 0, 0);
            return Err((RemountBoundaryBlocker::PostCheck, Some(scroll_idx)));
        }

        let saved_origins_len = self.tree.root_origins.len();
        self.tree.ensure_origins();
        let text_check = (text.text_epoch() == start_text_epoch
            && self.reflow_widths.is_none_or(|m| m.is_empty()))
            .then_some((start_text_epoch, scale.to_bits()));
        let mut any_clean_text = false;
        let placed_count = {
            let (tree, undo) = (&mut *self.tree, &mut self.undo);
            let ss = &mut *solve_scratch;
            place_interior_subtree(
                taffy,
                tree,
                undo,
                &ss.dirty,
                &mut ss.skip_node_undo,
                scroll_idx,
                saved_origins_len,
                text_check,
                &mut ss.clean_text,
                &mut ss.origin_changed,
                &mut any_clean_text,
            )
        };

        if let Err(blocker) = emit_boundary.layout_reads.check_list_projections(
            &*self.tree,
            self.curr_geom(taffy),
            &projected_new_lists,
            &self.layout_reads,
            &self.layout_seen,
        ) {
            self.record_remount_layout_work(taffy, placed_count, 0);
            return Err((blocker, Some(scroll_idx)));
        }

        let mut any_kept = emit_boundary.any_kept_exterior_text || any_clean_text;
        let mut text_visited = self.layout_remount_scrollport_text(
            taffy,
            text,
            &solve_scratch.clean_text,
            &solve_scratch.inserted,
            scroll_idx,
            start_text_epoch,
            scale,
            &mut any_kept,
        );
        for &i in &emit_boundary.exterior_relayout_text {
            if self.layout_remount_text_at(
                taffy,
                text,
                Some(&solve_scratch.inserted),
                i,
                scale,
                &mut any_kept,
            ) {
                text_visited += 1;
            }
        }
        if let Some(rw) = self.reflow_widths.filter(|m| !m.is_empty()) {
            let exterior_reflows: Vec<usize> = {
                let tree = &*self.tree;
                rw.keys()
                    .filter_map(|id| taffy.mounted_node_index(id.0))
                    .filter(|&i| {
                        tree.is_present(i)
                            && !(i != scroll_idx && tree.contains_descendant(scroll_idx, i))
                            && !emit_boundary.exterior_relayout_text.contains(&i)
                    })
                    .collect()
            };
            for i in exterior_reflows {
                if self.layout_remount_text_at(
                    taffy,
                    text,
                    Some(&solve_scratch.inserted),
                    i,
                    scale,
                    &mut any_kept,
                ) {
                    text_visited += 1;
                }
            }
        }

        self.record_remount_layout_work(taffy, placed_count, text_visited);
        if text.text_epoch() != start_text_epoch {
            return Err((RemountBoundaryBlocker::PostCheck, Some(scroll_idx)));
        }
        super::overlay::validate_exterior_overlay_targets_geometry(
            taffy,
            &*self.tree,
            self.curr_geom(taffy),
            &emit_boundary.exterior_overlay_targets,
        )
        .map_err(|blocker| (blocker, Some(scroll_idx)))?;

        #[cfg(debug_assertions)]
        for &s in &self.delta.inserted {
            if self.tree.is_present(s) {
                let n = self.tree.node(s);
                debug_assert!(n.id != NodeId(0), "inserted remount slot {s} missing NodeId");
                debug_assert_eq!(self.tree.slot_of_id(n.id), Some(s));
            }
        }

        propagate_spine_first_baseline(taffy, &*self.tree, scroll_idx);

        let _ = any_kept;
        let clean = memo_reuse::CleanScrollport {
            scroll_id: self.tree.node(scroll_idx).id,
            scroll_taffy,
            commit: self.commits,
            scroll_idx,
            scroll_end: 0,
        };
        let count = self.tree.present_count();
        self.stats.layout_nodes = count;
        if self.committing {
            self.stats.layout_total_nodes = count;
        }
        Ok((scroll_idx, clean))
    }

    fn record_remount_layout_work(
        &mut self,
        taffy: &LayoutEngine,
        placed_count: usize,
        text_visited: usize,
    ) {
        if self.committing {
            self.stats.layout_solver_visits = self
                .stats
                .layout_solver_visits
                .saturating_add(relayout::taffy_visits(taffy));
            self.stats.layout_placed_nodes =
                self.stats.layout_placed_nodes.saturating_add(placed_count);
            self.stats.layout_text_visited_nodes =
                self.stats.layout_text_visited_nodes.saturating_add(text_visited);
        }
    }
}

#[cfg(any(test, feature = "test-helpers"))]
impl<S: 'static> Runtime<S> {
    /// Enables or disables `LayoutBoundary` subtree solving on `CommitKind::Remount`.
    #[doc(hidden)] pub fn set_remount_layout_boundary(&mut self, enabled: bool) {
        self.core_mut().commit.reuse.force_full_remount_solve = !enabled;
    }

    /// Arms a one-shot synchronous `text_epoch` advance during speculative boundary solving.
    #[doc(hidden)] pub fn arm_remount_mid_pass_epoch_bump(&mut self) {
        self.core_mut().commit.reuse.inject_mid_pass_epoch_bump = true;
    }
}
