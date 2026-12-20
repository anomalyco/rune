//! Subtree-bounded layout solving, placement, and text layout for isolated
//! [`RetainedRegion`](crate::RetainedRegion) splices.

use super::bounds::{SubtreeMode, subtree_solve_mode};
use super::eligibility::{arr_close, close};
use super::*;

#[inline]
fn box_layout_close(a: BoxLayout, b: BoxLayout) -> bool {
    close(a.x, b.x)
        && close(a.y, b.y)
        && close(a.w, b.w)
        && close(a.h, b.h)
        && arr_close(a.inset, b.inset)
}

#[inline]
fn box_layout_bit_exact(a: BoxLayout, b: BoxLayout) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.w.to_bits() == b.w.to_bits()
        && a.h.to_bits() == b.h.to_bits()
        && a.inset.map(f32::to_bits) == b.inset.map(f32::to_bits)
}

fn pinned_both_style(orig: &CompactStyle, bl: BoxLayout) -> CompactStyle {
    let mut pinned = orig.clone();
    pinned.set_size(Size { width: Dimension::length(bl.w), height: Dimension::length(bl.h) });
    pinned.set_min_width(LengthPercentageAuto::AUTO);
    pinned.set_min_height(LengthPercentageAuto::AUTO);
    pinned.set_max_width(LengthPercentageAuto::AUTO);
    pinned.set_max_height(LengthPercentageAuto::AUTO);
    pinned.set_margin_x(0.0);
    pinned.set_margin_y(0.0);
    if pinned.position().is_out_of_flow() {
        pinned.set_position(Position::Relative);
    }
    pinned.set_inset(Rect::auto());
    pinned
}

fn pinned_width_auto_height_style(orig: &CompactStyle, bl: BoxLayout) -> CompactStyle {
    let mut probe = orig.clone();
    probe.set_width(Dimension::length(bl.w));
    probe.set_height(Dimension::AUTO);
    probe.set_min_width(LengthPercentageAuto::AUTO);
    probe.set_max_width(LengthPercentageAuto::AUTO);
    probe.set_margin_x(0.0);
    probe.set_margin_y(0.0);
    probe.set_inset(Rect::auto());
    probe
}

#[inline]
pub(super) fn style_has_height_dep(st: &CompactStyle) -> bool {
    let (sz, mn, mx, ins, gap) = (st.size(), st.min_size(), st.max_size(), st.inset(), st.gap());
    let size_dep = |raw: CompactLength| {
        raw.uses_percentage()
            || raw.is_stretch()
            || raw.tag() == CompactLength::FIT_CONTENT_KEYWORD_TAG
    };
    size_dep(sz.height.into_raw())
        || size_dep(mn.height.into_raw())
        || size_dep(mx.height.into_raw())
        || size_dep(st.flex_basis().into_raw())
        || gap.height.into_raw().uses_percentage()
        || ins.top.into_raw().uses_percentage()
        || ins.bottom.into_raw().uses_percentage()
        || st.aspect_ratio().is_some()
}

/// Scans a spliced host's interior `(start + 1)..end`, returning `(has_unsupported, has_height_dep)`.
fn interior_subtree_flags(
    taffy: &LayoutEngine,
    nodes: &[Node],
    start: usize,
    end: usize,
    host_cb: bool,
    check_auto_height: bool,
) -> (bool, bool) {
    let mut has_height_dep = false;
    for node in &nodes[(start + 1)..end] {
        let st = taffy.style(node.taffy);
        if !host_cb && st.position() == Position::Fixed {
            return (true, true);
        }
        if !check_auto_height {
            continue;
        }
        if matches!(st.flex_direction(), FlexDirection::Column | FlexDirection::ColumnReverse)
            && st.flex_wrap() != FlexWrap::NoWrap
        {
            return (true, true);
        }
        if !has_height_dep {
            has_height_dep = style_has_height_dep(st);
        }
    }
    (false, has_height_dep)
}

/// Solves a single spliced `RetainedRegion` host via `compute_subtree_layout`, returning the
/// number of solver-computed nodes or `None` on a mid-pass font-epoch bump or box change.
pub(super) fn solve_retained_plan_layout(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    tables: &types::NodeTables,
    nodes: &[Node],
    plan: &SplicePlan,
    text_epoch: u64,
    scale: f32,
) -> Option<usize> {
    let mode = subtree_solve_mode(taffy, nodes, plan.new_idx);
    let container_taffy = nodes[plan.new_idx].taffy;
    let old_bl = taffy.box_layout(container_taffy);
    let sub_room = Size {
        width: AvailableSpace::Definite(old_bl.w),
        height: AvailableSpace::Definite(old_bl.h),
    };
    let run_sub = |taffy: &mut LayoutEngine, text: &mut TextSystem, room| {
        let _layout_time =
            crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Layout);
        text_layout::compute_subtree_layout_with_trailing(
            taffy,
            container_taffy,
            room,
            nodes,
            tables,
            text,
            scale,
            &[],
        );
    };
    let mut computed = 0usize;
    match mode {
        SubtreeMode::None => return None,
        SubtreeMode::ExactFixed => {
            run_sub(taffy, text, sub_room);
            computed += taffy.last_computed_nodes();
            if text.text_epoch() != text_epoch
                || !box_layout_close(old_bl, taffy.box_layout(container_taffy))
            {
                return None;
            }
        }
        SubtreeMode::PinBoth => {
            let host_cb = taffy.style(container_taffy).contain().establishes_containing_block();
            if interior_subtree_flags(taffy, nodes, plan.new_idx, plan.new_subtree_end, host_cb, false).0 {
                return None;
            }
            let orig = taffy.style(container_taffy).clone();
            let pinned = pinned_both_style(&orig, old_bl);
            taffy.set_style_and_mark_ancestors(container_taffy, pinned, std::iter::empty());
            run_sub(taffy, text, sub_room);
            computed += taffy.last_computed_nodes();
            let new_bl = taffy.box_layout(container_taffy);
            taffy.restore_style_after_subtree(container_taffy, orig);
            if text.text_epoch() != text_epoch || !box_layout_bit_exact(old_bl, new_bl) {
                return None;
            }
        }
        SubtreeMode::PinWidthAutoHeight { parent_height_definite } => {
            let host_cb = taffy.style(container_taffy).contain().establishes_containing_block();
            let (has_unsupported, has_height_dep) = interior_subtree_flags(
                taffy,
                nodes,
                plan.new_idx,
                plan.new_subtree_end,
                host_cb,
                true,
            );
            if has_unsupported || (has_height_dep && !parent_height_definite) {
                return None;
            }
            let orig = taffy.style(container_taffy).clone();
            let mut probe = pinned_width_auto_height_style(&orig, old_bl);
            let first = if has_height_dep { probe.clone() } else { std::mem::take(&mut probe) };
            taffy.set_style_and_mark_ancestors(container_taffy, first, std::iter::empty());
            let auto_room = Size {
                width: AvailableSpace::Definite(old_bl.w),
                height: AvailableSpace::MaxContent,
            };
            run_sub(taffy, text, auto_room);
            computed += taffy.last_computed_nodes();
            let mut ok = text.text_epoch() == text_epoch
                && box_layout_bit_exact(old_bl, taffy.box_layout(container_taffy));
            if ok && has_height_dep {
                probe.set_height(Dimension::length(old_bl.h));
                probe.set_min_height(LengthPercentageAuto::AUTO);
                probe.set_max_height(LengthPercentageAuto::AUTO);
                taffy.set_style_and_mark_ancestors(container_taffy, probe, std::iter::empty());
                run_sub(taffy, text, sub_room);
                computed += taffy.last_computed_nodes();
                ok = text.text_epoch() == text_epoch
                    && box_layout_bit_exact(old_bl, taffy.box_layout(container_taffy));
            }
            taffy.restore_style_after_subtree(container_taffy, orig);
            if !ok {
                return None;
            }
        }
    }
    Some(computed)
}

#[doc(hidden)] pub fn has_definite_size(style: &CompactStyle) -> bool {
    let sz = style.size();
    let is_len = |d: Dimension| !d.is_auto() && d.maybe_resolve(None).is_some();
    is_len(sz.width) && is_len(sz.height)
}

/// Returns whether spliced `RetainedRegion` container `nodes[idx]` is an independent layout
/// boundary (strictly fixed-size, parent-determined definite on both axes, or parent-determined
/// width with `Auto` height verified optimistically) whose interior can be solved strictly via
/// [`LayoutEngine::compute_subtree_layout`] without dirtying ancestors up to root `0`.
#[doc(hidden)] pub fn is_independent_subtree_container(
    taffy: &LayoutEngine,
    nodes: &[Node],
    idx: usize,
) -> bool {
    subtree_solve_mode(taffy, nodes, idx) != SubtreeMode::None
}

/// Marks spliced `RetainedRegion` containers and their ancestors dirty up to root `0`, used
/// when falling back to full root-down `Measurement::solve`.
#[doc(hidden)] pub fn mark_plans_dirty_to_root(
    taffy: &mut LayoutEngine,
    nodes: &[Node],
    plans: &[SplicePlan],
    all_plans: bool,
) {
    for plan in plans {
        if all_plans || plan.dirty {
            let idx = plan.new_idx;
            taffy.mark_dirty_and_ancestors(
                nodes[idx].taffy,
                std::iter::successors(nodes[idx].parent(), |&p| nodes[p].parent())
                    .map(|p| nodes[p].taffy),
            );
        }
    }
}

impl Measurement<'_> {
    /// Attempts to solve and place only the spliced definite-size `RetainedRegion` containers via
    /// [`LayoutEngine::compute_subtree_layout`] without dirtying or traversing ancestors above
    /// them. Returns `false` on a mid-pass font-epoch bump or unexpected container box shift so
    /// the caller falls back cleanly to full root `self.solve`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn try_solve_retained_subtrees(
        &mut self,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        nodes: &mut [Node],
        plans: &[SplicePlan],
        reused: &[memo_reuse::ReusedSpan],
        scan: &UntouchedScan,
        text_epoch: u64,
    ) -> bool {
        let scale = self.env.scale;
        let any_dirty = plans.iter().any(|p| p.dirty);
        let mut total_computed = 0usize;
        for (idx, plan) in plans.iter().enumerate() {
            if !plan.dirty && (any_dirty || idx > 0) {
                continue;
            }
            let Some(computed) =
                solve_retained_plan_layout(taffy, text, self.tables, nodes, plan, text_epoch, scale)
            else {
                return false;
            };
            total_computed += computed;
        }
        self.stats.layout_nodes = total_computed;

        self.sync_node_index_after_splice(nodes, plans, reused);
        #[cfg(debug_assertions)]
        for plan in plans {
            let old = &self.nodes[plan.old_idx];
            let cur = &nodes[plan.new_idx];
            let (old_g, cur_g) = (self.prev_geom(taffy), self.curr_geom(taffy));
            let (ol, cl) = (old_g.local(self.nodes, plan.old_idx), cur_g.local(nodes, plan.new_idx));
            debug_assert_eq!(
                [cl.x.to_bits(), cl.y.to_bits(), cl.w.to_bits(), cl.h.to_bits()],
                [ol.x.to_bits(), ol.y.to_bits(), ol.w.to_bits(), ol.h.to_bits()],
                "spliced container local must remain preserved",
            );
            debug_assert_eq!(
                cur_g.target(nodes, plan.new_idx).map(f32::to_bits),
                old_g.target(self.nodes, plan.old_idx).map(f32::to_bits),
                "spliced container target must remain preserved",
            );
            debug_assert!(
                types::inset_bits_eq(cur_g.inset(cur), old_g.inset(old)),
                "spliced container inset must remain preserved",
            );
        }
        for plan in plans {
            place_spliced_subtree(taffy, nodes, &mut self.next_overrides, &mut self.next_origins, plan.new_idx, plan.new_subtree_end);
        }
        let mut bumped_reused_epoch = false;
        let mut plan_span_idx = 0usize;
        for plan in plans {
            for i in (plan.new_idx + 1)..plan.new_subtree_end {
                if nodes[i].deferred_offscreen() {
                    continue;
                }
                while plan_span_idx < reused.len()
                    && reused[plan_span_idx].new_start + reused[plan_span_idx].len <= i
                {
                    plan_span_idx += 1;
                }
                let reused_span = reused
                    .get(plan_span_idx)
                    .filter(|s| i >= s.new_start && i < s.new_start + s.len);
                let mut is_reused = false;
                let mut reflow_relaid = false;
                if let Some(span) = reused_span
                    && let Some(old) = self.nodes.get(span.old_start + (i - span.new_start))
                {
                    let Some(spec) = nodes[i].text_spec() else {
                        continue;
                    };
                    is_reused = true;
                    let reflow = self
                        .reflow_widths
                        .filter(|m| !m.is_empty())
                        .and_then(|m| m.get(&old.id).copied());
                    reflow_relaid = reflow.is_some();
                    let (old_g, cur_g) = (self.prev_geom(taffy), self.curr_geom(taffy));
                    let ins = cur_g.inset(&nodes[i]);
                    let w = (taffy.box_layout(nodes[i].taffy).w - ins[0] - ins[2]).max(0.0);
                    let epoch_stale = nodes[i].text_epoch() != text.text_epoch();
                    let keep = if spec.cold.live.is_some() {
                        text_layout::can_keep_live_text_layout(
                            &nodes[i], spec, old, old_g, w, epoch_stale, reflow,
                        )
                    } else {
                        span.same_path
                            && text_layout::can_keep_reused_text_layout(
                                &nodes[i], spec, old, old_g, cur_g, w, scale, epoch_stale, reflow,
                            )
                    };
                    if keep {
                        let has_inline = text_layout::needs_inline_placement(spec);
                        if has_inline {
                            inline::place_inline_children_with_glides(
                                taffy,
                                text,
                                nodes,
                                self.tables,
                                &mut self.next_overrides, &mut self.next_origins,
                                i,
                                scale,
                                self.departing_glides,
                            );
                        }
                        continue;
                    }
                }
                let bumped = layout_spliced_node_text(
                    taffy,
                    text,
                    nodes,
                    self.tables,
                    &mut self.next_overrides, &mut self.next_origins,
                    self.departing_glides,
                    i,
                    is_reused,
                    reflow_relaid,
                    scale,
                );
                bumped_reused_epoch |= is_reused && bumped;
            }
        }
        let mut span_idx = 0usize;
        for &new_idx in &scan.relayout_text {
            while span_idx < reused.len() && reused[span_idx].new_start + reused[span_idx].len <= new_idx {
                span_idx += 1;
            }
            let reflow = self
                .reflow_widths
                .filter(|m| !m.is_empty())
                .and_then(|m| m.get(&nodes[new_idx].id).copied());
            let reused_old = reused
                .get(span_idx)
                .filter(|s| s.same_path && new_idx >= s.new_start && new_idx < s.new_start + s.len)
                .and_then(|s| self.nodes.get(s.old_start + (new_idx - s.new_start)));
            let keep = reused_old.and_then(|old| {
                let spec = nodes[new_idx].text_spec()?;
                if nodes[new_idx].input.is_none() || spec.cold.live.is_some() { return None; }
                let (old_g, cur_g) = (self.prev_geom(taffy), self.curr_geom(taffy));
                let ins = cur_g.inset(&nodes[new_idx]);
                let w = (taffy.box_layout(nodes[new_idx].taffy).w - ins[0] - ins[2]).max(0.0);
                let epoch_stale = nodes[new_idx].text_epoch() != text.text_epoch();
                text_layout::can_keep_reused_text_layout(
                    &nodes[new_idx], spec, old, old_g, cur_g, w, scale, epoch_stale, reflow,
                )
                .then(|| text_layout::needs_inline_placement(spec))
            });
            if let Some(has_inline) = keep {
                if has_inline {
                    inline::place_inline_children_with_glides(taffy, text, nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, new_idx, scale, self.departing_glides);
                }
                continue;
            }
            bumped_reused_epoch |= layout_spliced_node_text(taffy, text, nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, self.departing_glides, new_idx, true, reflow.is_some(), scale);
        }
        if let Some(rw) = self.reflow_widths.filter(|m| !m.is_empty()) {
            for (&id, r) in rw {
                if let Some(&i) = self.node_index.get(&id)
                    && (r.live || r.width != self.curr_geom(taffy).w(&nodes[i]))
                    && !plans.iter().any(|p| i > p.new_idx && i < p.new_subtree_end)
                    && !scan.relayout_text.contains(&i)
                {
                    bumped_reused_epoch |= layout_spliced_node_text(taffy, text, nodes, self.tables, &mut self.next_overrides, &mut self.next_origins, self.departing_glides, i, true, true, scale);
                }
            }
        }
        if text.text_epoch() != text_epoch {
            self.node_index.rebuild(0);
            return false;
        }
        self.node_index.set_last_solve_meta(total_computed, bumped_reused_epoch);
        true
    }

    /// Synchronizes `self.node_index` after a retained splice without rebuilding the entire table
    /// on the common path:
    /// 1. Reuses the existing index untouched when lengths and all `NodeId`s match in place.
    /// 2. Otherwise, when synchronized and the direct-mapped `slots` table still fits, removes
    ///    every replaced old plan interior first (so an id re-emitted in the same or a later plan
    ///    is never deleted after insertion), then updates only spliced interiors and exterior runs
    ///    whose indices shifted (`new_subtree_end != subtree_end`).
    /// 3. Falls back to a full `rebuild` when unsynchronized or crossing a capacity band.
    fn sync_node_index_after_splice(
        &mut self,
        nodes: &mut [Node],
        plans: &[SplicePlan],
        reused: &[memo_reuse::ReusedSpan],
    ) {
        fn intern_id(
            path: &str,
            path_ids: &mut HashMap<types::NodePath, NodeId>,
            next_id: &mut u64,
        ) -> NodeId {
            if let Some(&id) = path_ids.get(path) {
                return id;
            }
            let id = NodeId(*next_id);
            *next_id += 1;
            path_ids.insert(types::NodePath::from(path), id);
            id
        }

        fn resolve_id(
            n: &mut Node,
            path_ids: &mut HashMap<types::NodePath, NodeId>,
            next_id: &mut u64,
        ) -> NodeId {
            if n.id != NodeId(0) {
                debug_assert_eq!(path_ids.get(n.path.as_str()).copied(), Some(n.id));
                n.id
            } else {
                let id = intern_id(n.path.as_str(), path_ids, next_id);
                n.id = id;
                id
            }
        }

        let (node_index, old_nodes, path_ids, next_id) =
            (&mut *self.node_index, &*self.nodes, &mut *self.path_ids, &mut *self.next_id);
        if node_index.reuse_if_same_ids(old_nodes, nodes, reused, |path| {
            intern_id(path, path_ids, next_id)
        }) {
            return;
        }
        if node_index.is_synced_len(old_nodes.len())
            && node_index.fits_len(nodes.len())
            && plans.first().is_some_and(|p| p.old_idx == p.new_idx)
        {
            for plan in plans {
                for old in &old_nodes[(plan.old_idx + 1)..plan.subtree_end] {
                    node_index.remove(&old.id);
                }
            }
            let mut cur_new = plans[0].new_idx;
            let mut shifted = false;
            for plan in plans {
                if shifted {
                    for (offset, n) in nodes[cur_new..plan.new_idx].iter_mut().enumerate() {
                        let id = resolve_id(n, path_ids, next_id);
                        node_index.insert(id, cur_new + offset);
                    }
                    let id = resolve_id(&mut nodes[plan.new_idx], path_ids, next_id);
                    node_index.insert(id, plan.new_idx);
                } else {
                    debug_assert_eq!(plan.new_idx, plan.old_idx);
                    debug_assert_eq!(nodes[plan.new_idx].id, old_nodes[plan.old_idx].id);
                }
                let body_start = plan.new_idx + 1;
                for (offset, n) in nodes[body_start..plan.new_subtree_end].iter_mut().enumerate() {
                    let id = resolve_id(n, path_ids, next_id);
                    node_index.insert(id, body_start + offset);
                }
                cur_new = plan.new_subtree_end;
                shifted = plan.new_subtree_end != plan.subtree_end;
            }
            if shifted {
                for (offset, n) in nodes[cur_new..].iter_mut().enumerate() {
                    let id = resolve_id(n, path_ids, next_id);
                    node_index.insert(id, cur_new + offset);
                }
            }
            #[cfg(debug_assertions)]
            {
                for (i, n) in nodes.iter().enumerate() {
                    debug_assert!(
                        n.id != NodeId(0) && node_index.get(&n.id).copied() == Some(i),
                        "incremental node_index mismatch at node {i} (id={:?})",
                        n.id,
                    );
                }
                debug_assert_eq!(node_index.len(), nodes.len(), "incremental node_index len mismatch");
            }
            return;
        }
        node_index.rebuild(nodes.len());
        for (i, n) in nodes.iter_mut().enumerate() {
            let id = resolve_id(n, path_ids, next_id);
            node_index.insert(id, i);
        }
    }
}

/// Updates `local`, `target`, and `inset` for spliced descendants of a fixed-size container
/// `start` when no anchored overlays or `span_y_of` nodes exist in the tree.
pub(super) fn place_spliced_subtree(
    taffy: &LayoutEngine,
    nodes: &mut [Node],
    overrides: &mut HashMap<NodeId, MRect>, origins: &mut [[f32; 2]],
    start: usize,
    end: usize,
) {
    use crate::el::{Flow, Pin};

    for i in (start + 1)..end {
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
}

/// Lays out text and inline children for one node on the subtree-layout splice path, matching
/// `relayout::solve`. Returns `true` when this node's (or an inline descendant's) paint epoch was
/// bumped.
#[allow(clippy::too_many_arguments)]
pub(super) fn layout_spliced_node_text(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    tables: &types::NodeTables,
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    i: usize,
    is_reused: bool,
    reflow_relaid: bool,
    scale: f32,
) -> bool {
    let Some(spec) = nodes[i].text_spec() else {
        return false;
    };
    let ins = types::NodeGeom::with_overrides(taffy, overrides).inset(&nodes[i]);
    let w = (taffy.box_layout(nodes[i].taffy).w - ins[0] - ins[2]).max(0.0);
    let prev_text_epoch = nodes[i].text_epoch();
    let had_waiting = matches!(
        nodes[i].text_layout(),
        Some(crate::text::TextLayout::Paragraphs(p)) if p.waiting()
    );
    let prev_para_id = match nodes[i].text_layout() {
        Some(crate::text::TextLayout::Paragraphs(p)) if !p.waiting() => Some(p.id()),
        _ => None,
    };
    let mut epoch_bumped = false;
    let has_inline = text_layout::needs_inline_placement(spec);
    let is_live = spec.cold.live.is_some();
    if is_live {
        if nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some()) {
            relayout::lay_out_live_text_in_place(text, &mut nodes[i], tables, types::NodeGeom::with_overrides(taffy, overrides), scale);
            nodes[i].epoch = crate::runtime::paint::state::next_epoch();
            if has_inline {
                inline::place_inline_children_with_glides(taffy, text, nodes, tables, overrides, origins, i, scale, departing_glides);
                if reflow_relaid {
                    inline::bump_inline_descendant_epochs(nodes, i);
                }
            }
            return true;
        }
        if is_reused {
            nodes[i].epoch = crate::runtime::paint::state::next_epoch();
            epoch_bumped = true;
        }
    } else {
        crate::runtime::motion::tracks::record_departing_glide(departing_glides, &nodes[i]);
        text_layout::release_non_paragraph_layout(&mut nodes[i]);
    }
    relayout::lay_out_text(text, &mut nodes[i], tables, types::NodeGeom::with_overrides(taffy, overrides), w, scale);
    let para_id_changed = (is_reused || prev_para_id.is_some())
        && matches!(
            nodes[i].text_layout(),
            Some(crate::text::TextLayout::Paragraphs(p)) if Some(p.id()) != prev_para_id
        );
    if !epoch_bumped
        && (reflow_relaid
            || had_waiting
            || para_id_changed
            || nodes[i].text_epoch() != prev_text_epoch)
    {
        nodes[i].epoch = crate::runtime::paint::state::next_epoch();
        epoch_bumped = true;
    }
    if has_inline {
        inline::place_inline_children_with_glides(taffy, text, nodes, tables, overrides, origins, i, scale, departing_glides);
        if reflow_relaid {
            inline::bump_inline_descendant_epochs(nodes, i);
            epoch_bumped = true;
        }
    }
    epoch_bumped
}

/// Lays out text and inline children for an in-place spliced interior `start..end`, comparing
/// reused spans (whose `new_start` is 1-based relative to the staging buffer) against
/// `old_interior` (`0..(end - start)`). Returns `true` if any reused node's epoch was bumped.
#[allow(clippy::too_many_arguments)]
pub(super) fn layout_in_place_interior_text(
    taffy: &mut LayoutEngine,
    text: &mut TextSystem,
    nodes: &mut [Node],
    old_interior: &[Node],
    tables: &types::NodeTables,
    prev_overrides: &HashMap<NodeId, MRect>,
    exiting_boxes: &HashMap<NodeId, rune_layout::BoxLayout>,
    hidden_boxes: &[(NodeId, rune_layout::BoxLayout)],
    overrides: &mut HashMap<NodeId, MRect>,
    origins: &mut [[f32; 2]],
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    start: usize,
    end: usize,
    inner_reused: &[memo_reuse::ReusedSpan],
    scale: f32,
) -> bool {
    let mut bumped_reused_epoch = false;
    let mut span_idx = 0usize;
    for i in start..end {
        if nodes[i].deferred_offscreen() {
            continue;
        }
        let local_i = 1 + (i - start);
        while span_idx < inner_reused.len()
            && inner_reused[span_idx].new_start + inner_reused[span_idx].len <= local_i
        {
            span_idx += 1;
        }
        let reused_span = inner_reused
            .get(span_idx)
            .filter(|s| local_i >= s.new_start && local_i < s.new_start + s.len);
        let mut is_reused = false;
        if let Some(span) = reused_span
            && let Some(old_off) = (span.old_start + (local_i - span.new_start)).checked_sub(start)
            && let Some(old) = old_interior.get(old_off)
        {
            let Some(spec) = nodes[i].text_spec() else {
                continue;
            };
            is_reused = true;
            let old_g = types::NodeGeom::prev(taffy, prev_overrides, exiting_boxes, hidden_boxes, &[]);
            let cur_g = types::NodeGeom::with_overrides(taffy, overrides);
            let ins = cur_g.inset(&nodes[i]);
            let w = (taffy.box_layout(nodes[i].taffy).w - ins[0] - ins[2]).max(0.0);
            let epoch_stale = nodes[i].text_epoch() != text.text_epoch();
            let keep = if spec.cold.live.is_some() {
                text_layout::can_keep_live_text_layout(&nodes[i], spec, old, old_g, w, epoch_stale, None)
            } else {
                span.same_path
                    && text_layout::can_keep_reused_text_layout(
                        &nodes[i],
                        spec,
                        old,
                        old_g,
                        cur_g,
                        w,
                        scale,
                        epoch_stale,
                        None,
                    )
            };
            if keep {
                if text_layout::needs_inline_placement(spec) {
                    inline::place_inline_children_with_glides(
                        taffy,
                        text,
                        nodes,
                        tables,
                        overrides, origins,
                        i,
                        scale,
                        departing_glides,
                    );
                }
                continue;
            }
        }
        let bumped = layout_spliced_node_text(
            taffy,
            text,
            nodes,
            tables,
            overrides,
            origins,
            departing_glides,
            i,
            is_reused,
            false,
            scale,
        );
        bumped_reused_epoch |= is_reused && bumped;
    }
    bumped_reused_epoch
}

fn collect_external_dep_keys<'a>(
    external_dep_nodes: impl IntoIterator<Item = usize>,
    nodes: &'a [Node],
    small: &mut [&'a str; 8],
) -> (usize, Option<HashSet<&'a str>>) {
    let mut small_len = 0usize;
    let mut large: Option<HashSet<&'a str>> = None;
    let mut push_key = |k: &'a str| {
        if let Some(set) = large.as_mut() {
            set.insert(k);
        } else if !small[..small_len].contains(&k) {
            if small_len < small.len() {
                small[small_len] = k;
                small_len += 1;
            } else {
                let mut set =
                    HashSet::with_capacity_and_hasher(small.len() * 2, Default::default());
                for &prev in &*small {
                    set.insert(prev);
                }
                set.insert(k);
                large = Some(set);
            }
        }
    };
    for ni in external_dep_nodes {
        let Some(rare) = nodes[ni].cold.get().and_then(|c| c.rare.get()) else {
            continue;
        };
        if let Some(a) = rare.above.as_ref() {
            // `Anchor::key` uses `""` as the no-key sentinel (`anchor_index_in`), whereas
            // `above_boundary` and `span_y_of` are `Option`s and match `Some("")` literally.
            if a.rect.is_none() && !a.key.is_empty() {
                push_key(a.key.as_str());
            }
            if let Some(b) = rare.above_boundary.as_deref() {
                push_key(b);
            }
        }
        if let Some(s) = rare.span_y_of.as_deref() {
            push_key(s);
        }
    }
    (small_len, large)
}

#[inline]
fn any_node_matches_dep_keys(
    slice: &[Node],
    small: &[&str],
    large: Option<&HashSet<&str>>,
) -> bool {
    if small.is_empty() && large.is_none() {
        return false;
    }
    slice.iter().any(|n| {
        let Some(k) = n.key.as_deref() else {
            return false;
        };
        match large {
            Some(set) => set.contains(k),
            None => small.iter().any(|&s| s == k),
        }
    })
}

/// Returns whether any `above` (target or boundary) or `span_y_of` node in `external_dep_nodes`
/// references a key present in `nodes[range]`.
pub(super) fn external_deps_touch_range(
    external_dep_nodes: impl IntoIterator<Item = usize>,
    nodes: &[Node],
    range: std::ops::Range<usize>,
) -> bool {
    let mut small = [""; 8];
    let (small_len, large) = collect_external_dep_keys(external_dep_nodes, nodes, &mut small);
    any_node_matches_dep_keys(&nodes[range], &small[..small_len], large.as_ref())
}

/// Returns whether any deferred strictly-exterior `above` (target or boundary) or `span_y_of`
/// node references a key present in any dirty plan's old or new interior, requiring full root
/// layout placement instead of subtree-only solving.
#[doc(hidden)] pub fn external_deps_touch_plans<'a>(
    external_dep_nodes: &[usize],
    old_nodes: &[Node],
    nodes: &'a [Node],
    plans: &[SplicePlan],
) -> bool {
    let mut small = [""; 8];
    let (small_len, large) =
        collect_external_dep_keys(external_dep_nodes.iter().copied(), nodes, &mut small);
    let small = &small[..small_len];
    let large = large.as_ref();
    if small.is_empty() && large.is_none() {
        return false;
    }
    plans.iter().any(|plan| {
        any_node_matches_dep_keys(&old_nodes[(plan.old_idx + 1)..plan.subtree_end], small, large)
            || any_node_matches_dep_keys(
                &nodes[(plan.new_idx + 1)..plan.new_subtree_end],
                small,
                large,
            )
    })
}

/// Tracks tree-wide layout blockers and untouched text nodes discovered while moving unchanged
/// nodes during an isolated [`RetainedRegion`](crate::RetainedRegion) splice.
#[doc(hidden)] pub struct UntouchedScan {
    text_epoch: u64,
    scale_bits: u32,
    #[doc(hidden)] pub has_external_dep: bool,
    /// New indices of strictly exterior nodes carrying `above` or `span_y_of`, checked against
    /// dirty plan interiors after flattening so unrelated exterior anchors keep subtree layout.
    #[doc(hidden)] pub external_dep_nodes: Vec<usize>,
    #[doc(hidden)] pub relayout_text: Vec<usize>,
}

impl UntouchedScan {
    #[doc(hidden)] pub fn new(text_epoch: u64, scale_bits: u32) -> Self {
        Self {
            text_epoch,
            scale_bits,
            has_external_dep: false,
            external_dep_nodes: Vec::new(),
            relayout_text: Vec::new(),
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn record(&mut self, n: &Node, new_idx: usize) {
        if self.has_external_dep {
            return;
        }
        let Some(extra) = n.cold.extra() else {
            return;
        };
        let cold = extra.cold.get();
        let rare = cold.and_then(|c| c.rare.get());
        if let Some(r) = rare {
            if r.aspect_fit.is_some() {
                self.has_external_dep = true;
                return;
            }
            if r.above.is_some() || r.span_y_of.is_some() {
                self.external_dep_nodes.push(new_idx);
            }
        }
        if n.deferred_offscreen() {
            return;
        }
        let Some(nt) = extra.text.as_ref() else {
            return;
        };
        if nt.epoch != self.text_epoch {
            self.has_external_dep = true;
            return;
        }
        if nt.layout.is_none() {
            self.relayout_text.push(new_idx);
            return;
        }
        let spec = &*nt.spec;
        let text_rare = spec.cold.get().and_then(|c| c.rare.get());
        if text_rare.is_some_and(|r| r.live.is_some()) {
            return;
        }
        // Inputs defer to `can_keep_reused_text_layout` in `try_solve_retained_subtrees`
        // once `tables`, box width, and `reflow_widths` are available.
        let can_keep = rare.is_none_or(|r| r.input.is_none())
            && !spec.redacted
            && cold.is_none_or(|c| !c.a11y.secure)
            && text_rare.is_none_or(|r| r.advance_in.is_none())
            && spec.shape().is_some_and(|(sb, _)| sb == self.scale_bits);
        if !can_keep {
            self.relayout_text.push(new_idx);
        }
    }
}
