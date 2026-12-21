//! Subtree Taffy execution, exterior span geometry carry, interior placement & text walk, and
//! fail-closed post-checks for `LayoutBoundary` virtual remounts.

use crate::el::{Flow, Pin};

use super::*;
use super::{EmitBoundary, RemountBoundaryBlocker, RemountBoundaryEnv, validate_interior_subtree};

#[inline(always)]
fn boxes_clean_since_apply(taffy: &LayoutEngine) -> bool { taffy.boxes_clean_since_apply() }

#[inline(always)]
fn is_box_written(taffy: &LayoutEngine, slot: rune_layout::SlotId) -> bool { taffy.is_box_written(slot) }

#[cfg(debug_assertions)]
#[inline]
fn rect_bits_eq(a: MRect, b: MRect) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
}

#[inline]
#[doc(hidden)] pub fn box_layout_bit_exact(a: BoxLayout, b: BoxLayout) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
        && a.inset.map(f32::to_bits) == b.inset.map(f32::to_bits)
}

/// Unconditionally clears Taffy layout caches on `boundary_idx` and every ancestor up to root `0`.
#[doc(hidden)] pub fn dirty_boundary_ancestors_to_root(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    boundary_idx: usize,
) {
    let mut cur = Some(boundary_idx);
    let mut steps = 0usize;
    while let Some(idx) = cur {
        let Some(n) = nodes.get(idx) else { break };
        taffy.mark_dirty_and_ancestors(n.taffy, std::iter::empty());
        steps += 1;
        if steps > nodes.len() {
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

/// Propagates `new_scroll_idx`'s updated `first_baseline` up its flex ancestor spine whenever
/// the spine child is the startmost in-flow child of a non-contained `NoWrap` ancestor, keeping
/// cached ancestor baselines bit-exact for both `--tree` inspection and any subsequent rebuild
/// that enables `items_baseline()` on an ancestor.
fn propagate_spine_first_baseline(taffy: &mut LayoutEngine, nodes: &[Node], new_scroll_idx: usize) {
    let mut child_idx = new_scroll_idx;
    while let Some(parent_idx) = nodes[child_idx].parent() {
        let child_taffy = nodes[child_idx].taffy;
        let parent_taffy = nodes[parent_idx].taffy;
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
            || validation::has_preceding_in_flow_sibling(taffy, nodes, parent_idx, child_idx)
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
fn place_interior_node(
    taffy: &LayoutEngine,
    nodes: &mut [Node],
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    i: usize,
) {
    let mut l = taffy.box_layout(nodes[i].taffy);
    let rtl_parent = nodes[i]
        .parent()
        .is_some_and(|p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing);
    if rtl_parent && let Some(p) = nodes[i].parent() {
        l.x = types::NodeGeom::with_overrides(taffy, overrides).w(&nodes[p]) - l.x - l.w;
    }
    types::set_placed_geom(overrides, &mut nodes[i], rtl_parent);
    let [px, py] = nodes[i].parent().map_or([0.0, 0.0], |p| origins[p]);
    origins[i] = [px + l.x, py + l.y];
}

/// Places `(start + 1)..end`, copying clean reused interior spans verbatim without per-node
/// `box_layout` or `NodeTables` inset updates and collecting `(span_start, span_end, has_text)`
/// clean reused text spans in the same single walk so scrollport text layout skips them in O(1).
#[allow(clippy::too_many_arguments)]
fn place_interior_subtree(
    taffy: &LayoutEngine,
    old_nodes: &[Node],
    nodes: &mut [Node],
    prev_overrides: &HashMap<NodeId, MRect>,
    old_geom: types::NodeGeom<'_>,
    next_overrides: &mut HashMap<NodeId, MRect>,
    old_origins: &[[f32; 2]],
    next_origins: &mut [[f32; 2]],
    reused: &[memo_reuse::ReusedSpan],
    start: usize,
    end: usize,
    text_check: Option<(u64, u32)>,
    clean_text_spans: &mut Vec<(usize, usize, bool)>,
) -> usize {
    let can_fast_span = boxes_clean_since_apply(taffy);
    clean_text_spans.clear();
    let mut cur_clean: Option<(usize, usize, bool)> = None;
    let mut span_idx = 0usize;
    let mut placed_count = 0usize;
    let mut i = start + 1;
    while i < end {
        place_interior_node(taffy, nodes, next_overrides, next_origins, i);
        placed_count += 1;
        while span_idx < reused.len()
            && reused[span_idx].new_start + reused[span_idx].len <= i
        {
            span_idx += 1;
        }
        if can_fast_span
            && let Some(span) = reused.get(span_idx)
            && span.new_start == i
            && span.same_path
            && span.len > 1
            && span.old_start + span.len <= old_nodes.len()
            && span.new_start + span.len <= end
            && nodes[i].flow() != Flow::Rtl
            && { let (w, h) = types::NodeGeom::with_overrides(taffy, next_overrides).size(&nodes[i]); w > 0.0 && h > 0.0 }
            && !nodes[i]
                .text_spec()
                .is_some_and(text_layout::needs_inline_placement)
        {
            let old_root = &old_nodes[span.old_start];
            let new_g = types::NodeGeom::with_overrides(taffy, next_overrides).with_origins(next_origins);
            let (nw, nh) = new_g.size(&nodes[i]);
            let (ow, oh) = old_geom.size(old_root);
            let root_sized_same = nodes[i].id != NodeId(0)
                && nodes[i].id == old_root.id
                && nodes[i].taffy == old_root.taffy
                && nw.to_bits() == ow.to_bits()
                && nh.to_bits() == oh.to_bits()
                && types::inset_bits_eq(new_g.inset(&nodes[i]), old_geom.inset(old_root));
            if root_sized_same {
                let same_target =
                    new_g.target(nodes, i).map(f32::to_bits) == old_geom.target(old_nodes, span.old_start).map(f32::to_bits);
                let root_parent_inline = nodes[i].parent().is_some_and(|p| {
                    nodes[p].text_spec().is_some_and(text_layout::needs_inline_placement)
                });
                let root_text_clean = text_check.filter(|_| !root_parent_inline).and_then(|(te, sb)| {
                    super::text_spans::remount_node_text_clean_in_span(&nodes[i], old_root, types::NodeGeom::with_overrides(taffy, next_overrides), te, sb)
                });
                let mut interior_text_clean = text_check.is_some();
                let mut interior_has_text = false;
                let span_root = i;
                let mut k = 1usize;
                while k < span.len {
                    let ni = span_root + k;
                    let oi = span.old_start + k;
                    let old = &old_nodes[oi];
                    let n = &nodes[ni];
                    let parent = n.parent();
                    let can_copy = n.id != NodeId(0)
                        && n.id == old.id
                        && n.taffy == old.taffy
                        && !is_box_written(taffy, n.taffy)
                        && n.flow() != Flow::Rtl
                        && parent.is_some_and(|p| {
                            p >= span_root && p < ni && nodes[p].flow() != Flow::Rtl
                        })
                        && !n
                            .text_spec()
                            .is_some_and(text_layout::needs_inline_placement);
                    if !can_copy {
                        break;
                    }
                    let p = parent.unwrap();
                    types::copy_geom_from(next_overrides, prev_overrides, &mut nodes[ni], old);
                    if same_target {
                        next_origins[ni] = old_origins[oi];
                    } else {
                        let ol = old_geom.local(old_nodes, oi);
                        next_origins[ni] = [next_origins[p][0] + ol.x, next_origins[p][1] + ol.y];
                    }
                    if interior_text_clean
                        && let Some((te, sb)) = text_check
                    {
                        match super::text_spans::remount_node_text_clean_in_span(&nodes[ni], old, types::NodeGeom::with_overrides(taffy, next_overrides), te, sb) {
                            Some(has_text) => interior_has_text |= has_text,
                            None => interior_text_clean = false,
                        }
                    }
                    #[cfg(debug_assertions)]
                    {
                        let expected = taffy.box_layout(nodes[ni].taffy);
                        debug_assert!(
                            rect_bits_eq(
                                types::NodeGeom::with_overrides(taffy, next_overrides).local(nodes, ni),
                                MRect::new(expected.x, expected.y, expected.w, expected.h)
                            ),
                            "remount interior reused span local mismatch at node {ni}"
                        );
                        let ex = next_origins[p][0] + expected.x;
                        let ey = next_origins[p][1] + expected.y;
                        let expected_target = [ex, ey, ex + expected.w, ey + expected.h];
                        debug_assert_eq!(
                            types::NodeGeom::with_overrides(taffy, next_overrides).with_origins(next_origins).target(nodes, ni).map(f32::to_bits),
                            expected_target.map(f32::to_bits),
                            "remount interior reused span target mismatch at node {ni}"
                        );
                        debug_assert_eq!(
                            types::NodeGeom::with_overrides(taffy, next_overrides).inset(&nodes[ni]).map(f32::to_bits),
                            expected.inset.map(f32::to_bits),
                            "remount interior reused span inset mismatch at node {ni}"
                        );
                    }
                    k += 1;
                }
                let push_range = if interior_text_clean && k > 1 {
                    match root_text_clean {
                        Some(rh) => Some((span_root, span_root + k, rh || interior_has_text)),
                        None => Some((span_root + 1, span_root + k, interior_has_text)),
                    }
                } else {
                    root_text_clean.map(|rh| (span_root, span_root + 1, rh))
                };
                if let Some((cs, ce, has_text)) = push_range {
                    if let Some((rs, re, rh)) = cur_clean.take() {
                        if re == cs {
                            cur_clean = Some((rs, ce, rh || has_text));
                        } else {
                            clean_text_spans.push((rs, re, rh));
                            cur_clean = Some((cs, ce, has_text));
                        }
                    } else {
                        cur_clean = Some((cs, ce, has_text));
                    }
                } else if let Some(run) = cur_clean.take() {
                    clean_text_spans.push(run);
                }
                i = span_root + k;
                continue;
            }
        }
        let node_clean = text_check.and_then(|(te, sb)| {
            let n = &nodes[i];
            if n.cold.text_ref().is_none() {
                return Some(false);
            }
            let span = reused.get(span_idx)?;
            if !span.same_path || i < span.new_start || i >= span.new_start + span.len {
                return None;
            }
            let old = old_nodes.get(span.old_start + (i - span.new_start))?;
            let new_g = types::NodeGeom::with_overrides(taffy, next_overrides);
            if new_g.w(n).to_bits() != old_geom.w(old).to_bits()
                || new_g.h(n).to_bits() != old_geom.h(old).to_bits()
                || !types::inset_bits_eq(new_g.inset(n), old_geom.inset(old))
                || n.text_spec().is_some_and(text_layout::needs_inline_placement)
                || n.parent().is_some_and(|p| nodes[p].text_spec().is_some_and(text_layout::needs_inline_placement))
            {
                return None;
            }
            super::text_spans::remount_node_text_clean_in_span(n, old, new_g, te, sb)
        });
        match (cur_clean, node_clean) {
            (Some((rs, re, rh)), Some(ht)) if re == i => cur_clean = Some((rs, i + 1, rh || ht)),
            (Some(run), Some(ht)) => {
                clean_text_spans.push(run);
                cur_clean = Some((i, i + 1, ht));
            }
            (None, Some(ht)) => cur_clean = Some((i, i + 1, ht)),
            (Some(run), None) => {
                clean_text_spans.push(run);
                cur_clean = None;
            }
            (None, None) => {}
        }
        i += 1;
    }
    if let Some(run) = cur_clean {
        clean_text_spans.push(run);
    }
    placed_count
}

impl Measurement<'_> {
    /// Solves `new_scroll_idx..new_scroll_end` via `compute_subtree_layout`, carries exterior
    /// geometry verbatim across reused spans, and runs interior placement & text layout.
    ///
    /// Returns `Ok(new_scroll_idx)` when every pre- and post-check holds, or
    /// `Err((blocker, boundary_idx_to_dirty))` before publishing any index/scroll mutations so the
    /// caller can dirty exterior ancestors and fall back cleanly to full-root `self.solve`.
    #[doc(hidden)] pub fn try_solve_remount_boundary(
        &mut self,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        nodes: &mut [Node],
        reused: &[memo_reuse::ReusedSpan],
        emit_boundary: EmitBoundary,
        env: &RemountBoundaryEnv,
    ) -> Result<(usize, memo_reuse::CleanScrollport), (RemountBoundaryBlocker, Option<usize>)> {
        #[cfg(not(any(test, feature = "test-helpers")))]
        let _ = env;
        let new_scroll_idx = emit_boundary.new_scroll_idx;
        if let Some(blocker) = emit_boundary.blocker {
            return Err((blocker, new_scroll_idx));
        }
        let Some(new_scroll_idx) = new_scroll_idx else {
            return Err((RemountBoundaryBlocker::Scrollport, None));
        };
        if emit_boundary.new_plan_indices.is_empty()
            || emit_boundary.new_plan_indices.iter().any(Option::is_none)
        {
            return Err((RemountBoundaryBlocker::MultiOrItems, Some(new_scroll_idx)));
        }
        let new_plan_indices: Vec<usize> = emit_boundary
            .new_plan_indices
            .iter()
            .flatten()
            .copied()
            .collect();
        let projected_new_lists: Vec<usize> = emit_boundary
            .projected_plan_positions
            .iter()
            .map(|&pos| new_plan_indices[pos])
            .collect();
        let mut new_scroll_end = new_scroll_idx + 1;
        while new_scroll_end < nodes.len()
            && nodes[new_scroll_end]
                .parent()
                .is_some_and(|p| p >= new_scroll_idx)
        {
            new_scroll_end += 1;
        }
        let scroll_id = nodes[new_scroll_idx].id;
        let scroll_taffy = nodes[new_scroll_idx].taffy;
        let clean_prev_range = (scroll_id != NodeId(0))
            .then(|| {
                self.commits.checked_sub(1).and_then(|prev_commit| {
                    self.memo_reuse.remount_clean_scrollport.and_then(|s| {
                        (s.scroll_id == scroll_id
                            && s.scroll_taffy == scroll_taffy
                            && s.commit == prev_commit
                            && s.scroll_idx == emit_boundary.old_scroll_idx
                            && s.scroll_end == emit_boundary.old_scroll_end)
                            .then_some((s.scroll_idx, s.scroll_end))
                    })
                })
            })
            .flatten();
        let interior_visited = match validate_interior_subtree(
            taffy,
            nodes,
            new_scroll_idx,
            new_scroll_end,
            &new_plan_indices,
            reused,
            clean_prev_range,
        ) {
            Ok(v) => v,
            Err(blocker) => {
                self.memo_reuse.remount_clean_scrollport = None;
                return Err((blocker, Some(new_scroll_idx)));
            }
        };
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.memo_reuse.remount_last_interior_visited = interior_visited;
        }
        #[cfg(not(any(test, feature = "test-helpers")))]
        let _ = interior_visited;
        if emit_boundary.layout_reads.interior_shadows_deferred_reads(
            nodes,
            new_scroll_idx,
            new_scroll_end,
        ) || emit_boundary.interior_shadows_exterior_above(
            nodes,
            new_scroll_idx,
            new_scroll_end,
        ) {
            return Err((
                RemountBoundaryBlocker::CrossBoundary(CrossBoundarySubreason::ShadowCheck),
                Some(new_scroll_idx),
            ));
        }
        if let Err(blocker) = super::overlay::validate_exterior_overlay_targets_post_emit(
            taffy,
            nodes,
            reused,
            self.path_ids,
            new_scroll_idx,
            new_scroll_end,
            &emit_boundary.exterior_overlay_targets,
        ) {
            return Err((blocker, Some(new_scroll_idx)));
        }

        let start_text_epoch = emit_boundary.start_text_epoch;
        for span in reused {
            let start = span.new_start.max(new_scroll_idx + 1);
            let end = (span.new_start + span.len).min(new_scroll_end);
            if start < end {
                for n in &nodes[start..end] {
                    if n.text().is_some() && n.text_epoch() != start_text_epoch {
                        return Err((RemountBoundaryBlocker::SizingOrEpoch, Some(new_scroll_idx)));
                    }
                }
            }
        }

        let scale = self.env.scale;
        let scroll_taffy = nodes[new_scroll_idx].taffy;
        let old_scroll_bl = taffy.box_layout(scroll_taffy);
        let sub_room = Size {
            width: AvailableSpace::Definite(old_scroll_bl.w),
            height: AvailableSpace::Definite(old_scroll_bl.h),
        };
        let newly_pinned_orig = if style_ready_for_subtree(taffy.style(scroll_taffy), old_scroll_bl)
        {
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
            text_layout::compute_subtree_layout_with_trailing(
                taffy,
                scroll_taffy,
                sub_room,
                nodes,
                self.tables,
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
            return Err((RemountBoundaryBlocker::PostCheck, Some(new_scroll_idx)));
        }

        self.next_overrides.clear();
        self.next_origins.clear();
        self.next_origins.resize(nodes.len(), [0.0; 2]);
        for span in reused {
            let span_end = span.new_start + span.len;
            if span_end <= new_scroll_idx + 1 || span.new_start >= new_scroll_end {
                self.next_origins[span.new_start..span_end]
                    .copy_from_slice(&self.prev_origins[span.old_start..span.old_start + span.len]);
                for k in 0..span.len {
                    let old = &self.nodes[span.old_start + k];
                    let n = &mut nodes[span.new_start + k];
                    types::copy_geom_from(&mut self.next_overrides, self.prev_overrides, n, old);
                }
            }
        }
        let text_check = (text.text_epoch() == start_text_epoch
            && self.reflow_widths.is_none_or(|m| m.is_empty()))
            .then_some((start_text_epoch, scale.to_bits()));
        let old_geom = types::NodeGeom::prev(taffy, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins);
        let mut clean_text_spans = text_layout::scratch::take_sorted_spans();
        let placed_count = place_interior_subtree(
            taffy,
            self.nodes,
            nodes,
            self.prev_overrides,
            old_geom,
            &mut self.next_overrides,
            self.prev_origins,
            &mut self.next_origins,
            reused,
            new_scroll_idx,
            new_scroll_end,
            text_check,
            &mut clean_text_spans,
        );

        if let Err(blocker) = emit_boundary.layout_reads.check_list_projections(
            nodes,
            self.curr_geom(taffy),
            &projected_new_lists,
            &self.layout_reads,
            &self.layout_seen,
        ) {
            self.record_remount_layout_work(taffy, placed_count, 0);
            return Err((blocker, Some(new_scroll_idx)));
        }

        let mut any_kept = emit_boundary.any_kept_exterior_text;
        let mut text_visited = self.layout_remount_scrollport_text(
            taffy,
            text,
            nodes,
            reused,
            &clean_text_spans,
            new_scroll_idx,
            new_scroll_end,
            start_text_epoch,
            scale,
            &mut any_kept,
        );
        let mut ext_span_idx = 0usize;
        for &i in &emit_boundary.exterior_relayout_text {
            if self.layout_remount_text_at(
                taffy,
                text,
                nodes,
                reused,
                &mut ext_span_idx,
                i,
                scale,
                &mut any_kept,
            ) {
                text_visited += 1;
            }
        }
        if let Some(rw) = self.reflow_widths.filter(|m| !m.is_empty()) {
            let exterior_reflows: Vec<usize> = rw
                .keys()
                .filter_map(|id| taffy.mounted_node_index(id.0))
                .filter(|&i| {
                    !(i > new_scroll_idx && i < new_scroll_end)
                        && !emit_boundary.exterior_relayout_text.contains(&i)
                })
                .collect();
            for i in exterior_reflows {
                let mut rw_span_idx = 0usize;
                if self.layout_remount_text_at(
                    taffy,
                    text,
                    nodes,
                    reused,
                    &mut rw_span_idx,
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
            return Err((RemountBoundaryBlocker::PostCheck, Some(new_scroll_idx)));
        }
        super::overlay::validate_exterior_overlay_targets_geometry(
            taffy,
            nodes,
            self.curr_geom(taffy),
            &emit_boundary.exterior_overlay_targets,
        )
        .map_err(|blocker| (blocker, Some(new_scroll_idx)))?;

        self.node_index.rebuild(nodes.len());
        for (i, n) in nodes.iter_mut().enumerate() {
            let id = if n.id != NodeId(0) {
                debug_assert_eq!(self.path_ids.get(n.path.as_str()).copied(), Some(n.id));
                n.id
            } else {
                self.node_id(&n.path)
            };
            n.id = id;
            self.node_index.insert(id, i);
        }

        propagate_spine_first_baseline(taffy, nodes, new_scroll_idx);

        let _ = any_kept;
        let clean = memo_reuse::CleanScrollport {
            scroll_id: nodes[new_scroll_idx].id,
            scroll_taffy,
            commit: self.commits,
            scroll_idx: new_scroll_idx,
            scroll_end: new_scroll_end,
        };
        self.stats.layout_nodes = nodes.len();
        if self.committing {
            self.stats.layout_total_nodes = nodes.len();
        }
        Ok((new_scroll_idx, clean))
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
            self.stats.layout_text_visited_nodes = self
                .stats
                .layout_text_visited_nodes
                .saturating_add(text_visited);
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
