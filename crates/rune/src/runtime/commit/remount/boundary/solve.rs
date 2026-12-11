//! Subtree Taffy execution, exterior span geometry carry, interior placement & text walk, and
//! fail-closed post-checks for `LayoutBoundary` virtual remounts.

use crate::el::{Flow, Pin};

use super::*;
use super::{EmitBoundary, RemountBoundaryBlocker, RemountBoundaryEnv, validate_interior_subtree};

#[inline]
pub(super) fn box_layout_bit_exact(a: BoxLayout, b: BoxLayout) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
        && a.inset.map(f32::to_bits) == b.inset.map(f32::to_bits)
}

/// Unconditionally clears Taffy layout caches on `boundary_idx` and every ancestor up to root `0`.
pub(in crate::runtime::commit::remount) fn dirty_boundary_ancestors_to_root(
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

/// Restores authored flex/percent/auto styles of any previously pinned boundary scrollports onto
/// `taffy` and dirties their ancestors up to root `0` before a full-root solve.
pub(in crate::runtime::commit::remount) fn restore_pinned_scrolls_by_id(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    pinned: &[(NodeId, CompactStyle)],
) {
    if pinned.is_empty() {
        return;
    }
    for (pin_id, orig) in pinned {
        if let Some(idx) = nodes.iter().position(|n| n.id == *pin_id) {
            let n = &nodes[idx];
            taffy.set_style_and_mark_ancestors(
                n.taffy,
                orig.clone(),
                std::iter::successors(n.parent(), |&p| nodes[p].parent()).map(|p| nodes[p].taffy),
            );
        }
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
    let m = taffy::style::CoreStyle::margin(st);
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
        pinned.modify_cold(|s| {
            s.position = Position::Relative;
            s.inset = Rect::auto();
        });
    }
    pinned
}

fn place_interior_subtree(
    taffy: &LayoutEngine,
    nodes: &mut [Node],
    tables: &mut types::NodeTables,
    start: usize,
    end: usize,
) {
    for i in (start + 1)..end {
        let mut l = taffy.box_layout(nodes[i].taffy);
        if let Some(p) = nodes[i]
            .parent()
            .filter(|&p| nodes[p].flow() == Flow::Rtl && nodes[i].pin() == Pin::Flowing)
        {
            l.x = nodes[p].local.w - l.x - l.w;
        }
        if nodes[i].flow() == Flow::Rtl {
            l.inset.swap(0, 2);
        }
        nodes[i].local = MRect::new(l.x, l.y, l.w, l.h);
        let (px, py) = nodes[i]
            .parent()
            .map_or((0.0, 0.0), |p| (nodes[p].target[0], nodes[p].target[1]));
        let x = px + l.x;
        let y = py + l.y;
        nodes[i].target = [x, y, x + l.w, y + l.h];
        tables.set_node_inset(&mut nodes[i], l.inset);
    }
}

impl Measurement<'_> {
    /// Solves `new_scroll_idx..new_scroll_end` via `compute_subtree_layout`, carries exterior
    /// geometry verbatim across reused spans, and runs interior placement & text layout.
    ///
    /// Returns `Ok(new_scroll_idx)` when every pre- and post-check holds, or
    /// `Err((blocker, boundary_idx_to_dirty))` before publishing any index/scroll mutations so the
    /// caller can dirty exterior ancestors and fall back cleanly to full-root `self.solve`.
    pub(in crate::runtime::commit::remount) fn try_solve_remount_boundary(
        &mut self,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        nodes: &mut [Node],
        reused: &[memo_reuse::ReusedSpan],
        emit_boundary: EmitBoundary,
        env: &RemountBoundaryEnv,
    ) -> Result<(usize, Vec<(usize, CompactStyle)>), (RemountBoundaryBlocker, Option<usize>)> {
        let new_scroll_idx = emit_boundary.new_scroll_idx;
        if let Some(blocker) = emit_boundary.blocker {
            return Err((blocker, new_scroll_idx));
        }
        let Some(new_scroll_idx) = new_scroll_idx else {
            return Err((RemountBoundaryBlocker::Scrollport, None));
        };
        let Some(new_list_idx) = emit_boundary.new_list_idx else {
            return Err((RemountBoundaryBlocker::MultiOrItems, Some(new_scroll_idx)));
        };
        let mut new_scroll_end = new_scroll_idx + 1;
        while new_scroll_end < nodes.len()
            && nodes[new_scroll_end]
                .parent()
                .is_some_and(|p| p >= new_scroll_idx)
        {
            new_scroll_end += 1;
        }
        if let Err(blocker) =
            validate_interior_subtree(taffy, nodes, new_scroll_idx, new_scroll_end, new_list_idx)
        {
            return Err((blocker, Some(new_scroll_idx)));
        }
        if super::interior_shadows_deferred_reads(
            nodes,
            new_scroll_idx,
            new_scroll_end,
            &emit_boundary.deferred_layout_reads,
        ) {
            return Err((RemountBoundaryBlocker::CrossBoundary, Some(new_scroll_idx)));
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
        let scroll_id = nodes[new_scroll_idx].id;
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
            let orig = env
                .orig_style_for(scroll_id)
                .cloned()
                .unwrap_or_else(|| taffy.style(scroll_taffy).clone());
            let pinned = pinned_subtree_style(&orig, old_scroll_bl);
            taffy.set_style_and_mark_ancestors(scroll_taffy, pinned, std::iter::empty());
            Some(orig)
        };
        relayout::reset_taffy_visits(taffy);
        {
            let _layout_time =
                crate::frame::profile::Scope::new(crate::frame::profile::Phase::Layout);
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
        #[cfg(test)]
        if env.inject_mid_pass_epoch_bump {
            let next_lang = parley::fontique::Language::parse("ja").ok();
            if !text.set_language(next_lang) {
                let _ = text.set_language(parley::fontique::Language::parse("ko").ok());
            }
        }

        let new_scroll_bl = taffy.box_layout(scroll_taffy);
        if text.text_epoch() != start_text_epoch
            || !box_layout_bit_exact(old_scroll_bl, new_scroll_bl)
        {
            if let Some(orig) = newly_pinned_orig {
                taffy.set_style_and_mark_ancestors(scroll_taffy, orig, std::iter::empty());
            }
            if self.committing {
                self.stats.layout_solver_visits = self
                    .stats
                    .layout_solver_visits
                    .saturating_add(relayout::taffy_visits(taffy));
            }
            return Err((RemountBoundaryBlocker::PostCheck, Some(new_scroll_idx)));
        }

        for span in reused {
            let span_end = span.new_start + span.len;
            if span_end <= new_scroll_idx + 1 || span.new_start >= new_scroll_end {
                for k in 0..span.len {
                    let old = &self.nodes[span.old_start + k];
                    let n = &mut nodes[span.new_start + k];
                    n.local = old.local;
                    n.target = old.target;
                    n.copy_inset_from(old);
                }
            }
        }
        place_interior_subtree(taffy, nodes, self.tables, new_scroll_idx, new_scroll_end);
        let placed_count = new_scroll_end.saturating_sub(new_scroll_idx + 1);

        let mut any_kept = emit_boundary.any_kept_exterior_text;
        let mut text_visited = 0usize;
        let mut span_idx = 0usize;
        for i in (new_scroll_idx + 1)..new_scroll_end {
            if self.layout_remount_text_at(
                taffy,
                text,
                nodes,
                reused,
                &mut span_idx,
                i,
                scale,
                &mut any_kept,
            ) {
                text_visited += 1;
            }
        }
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

        if text.text_epoch() != start_text_epoch
            || super::overlay::validate_exterior_overlay_targets_geometry(
                taffy,
                nodes,
                self.tables,
                &emit_boundary.exterior_overlay_targets,
            )
            .is_err()
        {
            if let Some(orig) = newly_pinned_orig {
                taffy.set_style_and_mark_ancestors(scroll_taffy, orig, std::iter::empty());
            }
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
            return Err((RemountBoundaryBlocker::PostCheck, Some(new_scroll_idx)));
        }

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

        let mut out_above_fit = Vec::new();
        for (pin_id, orig) in &env.pinned_scroll_styles {
            if *pin_id == scroll_id {
                if newly_pinned_orig.is_none() {
                    out_above_fit.push((new_scroll_idx, orig.clone()));
                }
            } else if let Some(&idx) = self.node_index.get(pin_id) {
                out_above_fit.push((idx, orig.clone()));
            }
        }
        if let Some(orig) = newly_pinned_orig {
            out_above_fit.push((new_scroll_idx, orig));
        }

        if any_kept && self.committing {
            text.touch_kept_layouts();
        }
        self.stats.layout_nodes = nodes.len();
        if self.committing {
            self.stats.layout_total_nodes = nodes.len();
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
        Ok((new_scroll_idx, out_above_fit))
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_remount_text_at(
        &mut self,
        taffy: &mut LayoutEngine,
        text: &mut TextSystem,
        nodes: &mut [Node],
        reused: &[memo_reuse::ReusedSpan],
        span_idx: &mut usize,
        i: usize,
        scale: f32,
        any_kept: &mut bool,
    ) -> bool {
        let Some(spec) = nodes[i].text_spec() else {
            return false;
        };
        let ins = self.tables.node_inset(&nodes[i]);
        let w = (taffy.box_layout(nodes[i].taffy).w - ins[0] - ins[2]).max(0.0);
        let prev_text_epoch = nodes[i].text_epoch();
        let epoch_stale = prev_text_epoch != text.text_epoch();
        let mut epoch_bumped = false;
        while *span_idx < reused.len() && reused[*span_idx].new_start + reused[*span_idx].len <= i {
            *span_idx += 1;
        }
        let reused_old = reused
            .get(*span_idx)
            .filter(|s| i >= s.new_start && i < s.new_start + s.len)
            .and_then(|s| self.nodes.get(s.old_start + (i - s.new_start)));
        let has_inline = text_layout::needs_inline_placement(spec);
        let is_live = spec.cold.live.is_some();
        let kept_valid = reused_old.is_some_and(|old| {
            if is_live {
                text_layout::can_keep_live_text_layout(
                    &nodes[i],
                    spec,
                    old,
                    self.tables,
                    w,
                    epoch_stale,
                )
            } else {
                text_layout::can_keep_reused_text_layout(
                    &nodes[i],
                    spec,
                    old,
                    self.tables,
                    w,
                    scale,
                    epoch_stale,
                )
            }
        });
        if kept_valid {
            *any_kept = true;
            if has_inline {
                inline::place_inline_children(taffy, text, nodes, self.tables, i, scale);
            }
            return true;
        }
        if is_live {
            if nodes[i]
                .cold
                .get()
                .is_some_and(|c| c.live_text_seen.is_some())
            {
                relayout::lay_out_live_text(text, &mut nodes[i], self.tables, w, scale);
                nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
                if has_inline {
                    inline::place_inline_children(taffy, text, nodes, self.tables, i, scale);
                }
                return true;
            }
            if reused_old.is_some() {
                nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
                epoch_bumped = true;
            }
        } else {
            text_layout::release_non_paragraph_layout(&mut nodes[i]);
        }
        relayout::lay_out_text(text, &mut nodes[i], self.tables, w, scale);
        if !epoch_bumped && nodes[i].text_epoch() != prev_text_epoch {
            nodes[i].epoch = crate::runtime::paint_keep::next_epoch();
        }
        if has_inline {
            inline::place_inline_children(taffy, text, nodes, self.tables, i, scale);
        }
        true
    }
}

#[cfg(test)]
impl<S: 'static> Runtime<S> {
    /// Enables or disables `LayoutBoundary` subtree solving on `CommitKind::Remount` for
    /// independent reference-mode parity testing.
    pub(in crate::runtime) fn set_remount_layout_boundary(&mut self, enabled: bool) {
        self.core_mut().commit.reuse.force_full_remount_solve = !enabled;
    }

    /// Arms a one-shot synchronous `text_epoch` advance during the next speculative
    /// `LayoutBoundary` subtree solve to test fail-closed post-check fallback deterministically.
    pub(in crate::runtime) fn arm_remount_mid_pass_epoch_bump(&mut self) {
        self.core_mut().commit.reuse.inject_mid_pass_epoch_bump = true;
    }
}
