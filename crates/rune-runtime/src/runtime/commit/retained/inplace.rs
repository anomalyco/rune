//! Same-size, topology-preserving in-place [`RetainedRegion`](crate::RetainedRegion) splice fast
//! path backed by [`LayoutEngine::begin_partial_commit`].
//!
//! When a single dirty `RetainedRegion` keeps its exact pre-order `(parent, key, in_flow)`
//! topology and no exterior layout/animation/focus dependency is active, this path flattens only
//! the `K` dirty interior nodes into a reusable staging buffer (`MemoReuseCache::retained_scratch`)
//! under `CommitPhase::PartialFlattening`, swaps them into `self.nodes[start..end]` without
//! allocating or moving the `N - K` untouched exterior nodes, and runs subtree-only layout.
//! Any pre-check miss skips straight into the existing full-buffer splice loop with zero
//! fallback count; any post-flatten blocker or bounds/font/focus failure rolls back cleanly.

use crate::memo::retained::RetainedFallbackReason;

use super::bounds::{SubtreeMode, subtree_solve_mode};
use super::eligibility::{arr_close, path_eq_or_under, rect_close};
use super::solve::{
    external_deps_touch_range, layout_in_place_interior_text, mark_plans_dirty_to_root,
    place_spliced_subtree, solve_retained_plan_layout, style_has_height_dep,
};
use super::*;

/// Owned old-interior slice held on [`Measured`] while `TreeState::nodes[start..end]` already
/// carries the freshly spliced same-size interior.
#[doc(hidden)]
pub struct InPlaceRetainedPatch {
    #[doc(hidden)]
    pub container_idx: usize,
    #[doc(hidden)]
    pub start: usize,
    #[doc(hidden)]
    pub end: usize,
    #[doc(hidden)]
    pub total_len: usize,
    #[doc(hidden)]
    pub old_interior: Vec<Node>, #[doc(hidden)] pub old_interior_origins: Vec<[f32; 2]>,
    #[doc(hidden)]
    pub inner_reused_start: usize,
    #[doc(hidden)]
    pub inner_reused_end: usize,
}

/// Compact metadata forwarded from `RuntimeCore::apply` to `RuntimeCore::finalize_apply` once
/// `old_interior` has been swapped into `self.tree.nodes`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct InPlaceApplyInfo {
    #[doc(hidden)]
    pub container_idx: usize,
    #[doc(hidden)]
    pub start: usize,
    #[doc(hidden)]
    pub end: usize,
    #[doc(hidden)]
    pub total_len: usize,
    #[doc(hidden)]
    pub inner_reused_start: usize,
    #[doc(hidden)]
    pub inner_reused_end: usize,
}

pub(super) struct InPlaceReady {
    pub(super) patch: InPlaceRetainedPatch,
    pub(super) pending: Vec<memo_reuse::PendingFlat>,
    pub(super) reused: Vec<memo_reuse::ReusedSpan>,
}

pub(super) enum InPlaceAttempt {
    /// Pre-check declined before consuming `plan.child` or starting a partial commit.
    Skip,
    /// In-place splice, subtree layout, placement, and interior text layout succeeded.
    Ready(InPlaceReady),
    /// Post-flatten blocker, bounds change, focus loss, or font-epoch bump (rolled back).
    Fallback(RetainedFallbackReason),
}

#[derive(Clone, Copy)]
struct InPlaceTopoCtx<'a> {
    old_nodes: &'a [Node],
    flattened: &'a HashMap<u64, memo_reuse::FlattenedMemo>,
    start: usize,
    end: usize,
    check_fixed: bool,
    host_cb: bool,
    check_auto_height: bool,
    parent_height_definite: bool,
}

fn el_matches_inplace_topology(
    ctx: &InPlaceTopoCtx<'_>,
    el: &El,
    expected_parent: usize,
    child_idx: usize,
    cursor: &mut usize,
) -> bool {
    if *cursor >= ctx.end {
        return false;
    }
    let me = *cursor;
    let old = &ctx.old_nodes[me];
    let el_in_flow = !matches!(el.style.position(), Position::Absolute | Position::Fixed)
        && el.style.display() != Display::None;
    if old.parent() != Some(expected_parent)
        || el.key.as_deref() != old.key.as_deref()
        || el_in_flow != old.in_flow()
        || old.has_table_overflow()
        || old
            .cold
            .get()
            .and_then(|c| c.focus.get())
            .is_some_and(|f| f.return_to.is_some())
        || !memo_reuse::path_matches(
            old.path.as_str(),
            ctx.old_nodes[expected_parent].path.as_str(),
            el.key.as_deref(),
            child_idx,
        )
    {
        return false;
    }
    // `CommitPhase::PartialFlattening` does not support `rekey_and_reuse_batch`. Any committed
    // flattened memo overlapping `start..end` must stay anchored at `me` (whose path matched
    // above) so `try_reuse_memo` takes `same_path` reuse rather than rebasing; strictly exterior
    // spans remain mounted in `LayoutEngine` and are rejected by `taffy.can_reuse`.
    if let Some(built) = el.memo_built()
        && let Some(flat) = ctx.flattened.get(&built.id)
        && flat.start < ctx.end
        && flat.start.saturating_add(flat.len) > ctx.start
        && (flat.start != me || flat.start.saturating_add(flat.len) > ctx.end)
    {
        return false;
    }
    if let Some(c) = el.cold.get()
        && (c.a11y.secure
            || c.time_scale != 1.0
            || c.focus.get().is_some_and(|f| f.return_to.is_some()))
    {
        return false;
    }
    if let Some(r) = el.cold.rare_get()
        && (r.on_path.is_some()
            || r.retained.is_some()
            || r.portal.is_some()
            || r.above.is_some()
            || r.aspect_fit != 0.0
            || r.matched.is_some()
            || r.looping.is_some()
            || r.growth.is_some()
            || r.span_y_of.is_some()
            || r.virtual_estimate.is_some()
            || r.virtual_rows.is_some()
            || r.virtual_items.is_some())
    {
        return false;
    }
    if el.vis.cold.rare_get().is_some_and(|vr| vr.hold_landing) {
        return false;
    }
    if el.text.as_ref().is_some_and(|t| {
        t.redacted
            || t.reveal >= 0.0
            || t.cold.trailing_last_line.is_some()
            || inline::has_auto_line_widgets(t)
    }) {
        return false;
    }
    if ctx.check_fixed && !ctx.host_cb && el.style.position() == Position::Fixed {
        return false;
    }
    if ctx.check_auto_height {
        if matches!(
            el.style.flex_direction(),
            FlexDirection::Column | FlexDirection::ColumnReverse
        ) && el.style.flex_wrap() != FlexWrap::NoWrap
        {
            return false;
        }
        if !ctx.parent_height_definite && style_has_height_dep(&el.style) {
            return false;
        }
    }
    *cursor += 1;
    let mut shared_len = 0usize;
    if let Some(shared) = el.memo_children() {
        if shared.has_retained
            || shared.has_portal
            || shared.has_overlay_target
            || shared.has_virtual
        {
            return false;
        }
        shared_len = shared.children.len();
        for (idx, child) in shared.children.iter().enumerate() {
            if !el_matches_inplace_topology(ctx, child, me, idx, cursor) {
                return false;
            }
        }
    }
    for (idx, child) in el.children.iter().enumerate() {
        if !el_matches_inplace_topology(ctx, child, me, shared_len + idx, cursor) {
            return false;
        }
    }
    true
}

/// Restores an uncommitted [`InPlaceRetainedPatch`] back into `old_nodes[start..end]` and dirties
/// the host container up to root `0` so the subsequent retry pass re-measures cleanly.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn restore_in_place_patch(
    old_nodes: &mut [Node], old_origins: &mut [[f32; 2]],
    prev_overrides: &HashMap<NodeId, MRect>,
    new_overrides: &HashMap<NodeId, MRect>,
    exiting_boxes: &HashMap<NodeId, rune_layout::BoxLayout>,
    hidden_boxes: &[(NodeId, rune_layout::BoxLayout)],
    patch: &mut InPlaceRetainedPatch,
    memo_reused: &[memo_reuse::ReusedSpan],
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    layout: &mut LayoutEngine,
) {
    let cid = patch.container_idx;
    if cid < old_nodes.len() {
        layout.mark_dirty_and_ancestors(
            old_nodes[cid].taffy,
            std::iter::successors(old_nodes[cid].parent(), |&p| old_nodes[p].parent())
                .map(|p| old_nodes[p].taffy),
        );
    }
    old_nodes[patch.start..patch.end].swap_with_slice(&mut patch.old_interior); old_origins[patch.start..patch.end].copy_from_slice(&patch.old_interior_origins); patch.old_interior_origins.clear();
    let inner = &memo_reused[patch.inner_reused_start..patch.inner_reused_end];
    if !inner.is_empty() {
        let adjusted: Vec<memo_reuse::ReusedSpan> = inner
            .iter()
            .map(|s| memo_reuse::ReusedSpan {
                new_start: s.new_start - patch.start,
                ..*s
            })
            .collect();
        memo_reuse::restore_moved_nodes(
            old_nodes,
            &mut patch.old_interior,
            types::NodeGeom::prev(layout, prev_overrides, exiting_boxes, hidden_boxes, old_origins),
            types::NodeGeom::with_overrides(layout, new_overrides),
            &adjusted,
            departing_glides,
        );
    } else {
        departing_glides.clear();
    }
    patch.old_interior.clear();
}

impl RuntimeCore {
    /// Checks `O(1)` and `O(|dirty| + |sparse|)` preconditions proving that exterior nodes outside
    /// `region_id` require zero layout, text, `apply`, or `unseen` work on this commit.
    #[doc(hidden)]
    pub fn can_splice_retained_in_place(
        &self,
        tx: &Tx,
        region_id: u64,
        prev_above_fit: &[(usize, CompactStyle)],
    ) -> bool {
        let prev_len = self.tree.nodes.len();
        if prev_len == 0
            || self.commit.commits == 0
            || self.commit.memo.present_len != prev_len
            || !self.tree.node_index.is_synced_len(prev_len)
            || self.commit.text_epoch != self.text.text_epoch()
            || self.commit.layout.needs_children_compact()
            || self.commit.layout.has_any_box_written()
            || self.tree.has_secure_nodes
            || self.tree.has_pixel_aspect
            || self.tree.has_portal
            || self.commit.retained.has_non_reusable_global
            || self.commit.retained.has_redacted
            || !prev_above_fit.is_empty()
            || self.commit.apply_scratch.has_revealed
            || !self.motion.reflow_widths.is_empty()
            || !self.motion.flying.is_empty()
            || !self.motion.retreating_shadows.is_empty()
            || self.motion.has_matched()
            || self.motion.launches().pending()
            || !self.motion.stacks.is_empty()
            || self.motion.time_scaled()
            || !self.commit.virtuals.is_empty()
            || !self.commit.virtual_inputs.is_empty() || self.commit.virtual_focus.is_some()
            || !self.commit.eager_scroll_cull.viewports().is_empty()
            || !self.commit.layout_seen.reads.is_empty()
            || !self.edit.selectable.frozen_texts.is_empty()
            || self.kbd.focus_owed.is_some()
            || self.kbd.pending_focus_step.is_some()
            || (self.kbd.focus.path().is_none() && self.kbd.focus.handoff())
            || self.edit.link_focus_reported().is_some()
            || self.edit.link_focus().is_some()
            || self.scene.tracing()
            || tx.relayout
            || tx.window_step
            || self.scene.store().reduced_motion() != self.reduced_motion
            || self.host.resize_anchor != self.host.committed_resize_anchor
            || tx
                .cold()
                .and_then(|c| c.resize_anchor)
                .is_some_and(|a| a != self.host.committed_resize_anchor)
            || self.commit.apply_scratch.last_apply_scene_gen != Some(self.scene.presence_gen())
        {
            return false;
        }
        let prev_summary = &self.commit.apply_scratch.prev_summary;
        if !prev_summary.matches(
            self.tree.nodes_gen(),
            prev_len,
            prev_len,
            self.tree.nodes.as_ptr() as usize,
        ) || !prev_summary.growth.is_empty()
            || !prev_summary.time_scale.is_empty()
            || !prev_summary.matched_or_loop.is_empty()
            || !prev_summary.virtual_list.is_empty()
            || !prev_summary.revealed.is_empty()
            || prev_summary.flags.has_non_preorder()
        {
            return false;
        }
        let Some(entry) = self.commit.retained.mounted.get(&region_id) else {
            return false;
        };
        let Some(&node_id) = self.tree.path_ids.get(entry.path.as_str()) else {
            return false;
        };
        let Some(&old_idx) = self.tree.node_index.get(&node_id) else {
            return false;
        };
        if old_idx == 0 || old_idx >= prev_len {
            return false;
        }
        let container = &self.tree.nodes[old_idx];
        if container.has_table_overflow()
            || container.group_fade()
            || container
                .cold
                .get()
                .and_then(|c| c.focus.get())
                .is_some_and(|f| f.return_to.is_some())
        {
            return false;
        }
        let start = old_idx + 1;
        let mut end = start;
        while end < prev_len && self.tree.nodes[end].parent().is_some_and(|p| p >= old_idx) {
            end += 1;
        }
        if end == start {
            return false;
        }
        if !self.commit.virtual_items.is_empty() {
            let focused = self.kbd.focus.path();
            if self.commit.virtual_items.iter().any(|(path, c)| {
                if path_eq_or_under(path, &entry.path) || path_eq_or_under(&entry.path, path) {
                    return true;
                }
                let node_idx = self
                    .tree
                    .id_of_path(path)
                    .and_then(|id| self.tree.index_of_id(id))
                    .filter(|&i| {
                        let n = &self.tree.nodes[i];
                        n.path == path.as_str() && n.virtual_items()
                    });
                if node_idx.is_some_and(|i| {
                    i < start && crate::runtime::anchor::in_subtree(&self.tree.nodes, old_idx, i)
                }) {
                    return true;
                }
                !node_idx.is_some_and(|i| self.tree.nodes[i].hidden())
                    && c.wants_window(path, focused)
            }) {
                return false;
            }
        }
        let flags = &prev_summary.flags;
        if self.tree.has_above
            || !flags.above_overlays.is_empty()
            || !flags.above_backdrops.is_empty()
            || !flags.span_y_nodes.is_empty()
        {
            let dep_indices = || {
                flags
                    .above_overlays
                    .iter()
                    .chain(&flags.above_backdrops)
                    .chain(&flags.span_y_nodes)
                    .copied()
            };
            if dep_indices().any(|i| i >= old_idx && i < end)
                || external_deps_touch_range(dep_indices(), &self.tree.nodes, start..end)
            {
                return false;
            }
        }
        if !prev_summary.hold_landing.is_empty()
            && (prev_summary.hold_landing.iter().any(|&i| i >= old_idx && i < end)
                || (!tx.commit.snaps()
                    && !self.reduced_motion
                    && apply::scan::any_landing_hold_changing(
                        &self.tree.nodes,
                        self.tree.geom(&self.commit.layout),
                        &self.scene,
                        prev_summary,
                        true,
                        false,
                    )))
        {
            return false;
        }
        if !prev_summary.reveal_text.iter().all(|&ri| {
            (ri < old_idx || ri >= end)
                && self.tree.nodes[ri].text().is_none_or(|t| {
                    t.reveal < 0.0
                        || self.motion.reveal_caught_up_content(
                            self.tree.nodes[ri].id,
                            t.display_str(self.tree.nodes[ri].input.as_deref()),
                        )
                })
        }) {
            return false;
        }
        let in_body = |id: NodeId| {
            self.tree
                .node_index
                .get(&id)
                .is_some_and(|&i| i >= start && i < end)
        };
        if !self.scene.store().active().all(|(id, _)| in_body(id)) {
            return false;
        }
        if !self
            .commit
            .apply_scratch
            .entering_ids
            .iter()
            .all(|&id| self.scene.phase(id) == Some(PresencePhase::Present) || in_body(id))
        {
            return false;
        }
        let committed_epoch = self.commit.text_epoch;
        for &ii in &prev_summary.flags.inputs {
            if ii >= start && ii < end {
                continue;
            }
            let n = &self.tree.nodes[ii];
            if !n.deferred_offscreen()
                && (n.text_layout().is_none() || n.text_epoch() != committed_epoch)
            {
                return false;
            }
        }
        if !tx.commit.snaps()
            && self.tree.built
            && self.paint.seen().len() == prev_len
            && self.paint.inh_scratch.len() == prev_len
        {
            let seen = self.paint.seen();
            for o in start..end {
                if self.paint.inh_scratch[o].opacity < 1.0 / 512.0 {
                    return false;
                }
                if seen[o] {
                    continue;
                }
                let mut e = o + 1;
                while e < end && self.tree.nodes[e].parent().is_some_and(|p| p >= o) {
                    e += 1;
                }
                if !seen.any_in_range(o, e) {
                    return false;
                }
            }
        }
        true
    }

    /// Reconciles focus for an in-place retained [`Measured`] (whose new tree already sits in
    /// `self.tree.nodes`). Returns `true` when focus or input-sync state changed and the caller
    /// must discard `measured` and run a full `measure`.
    #[doc(hidden)]
    pub fn settle_in_place_retained_focus(
        &mut self,
        app: &mut dyn AppDriver,
        patch: &InPlaceRetainedPatch,
    ) -> bool {
        let (start, end) = (patch.start, patch.end);
        if let Some(p) = self.kbd.focus.path() {
            let kept = self
                .tree
                .path_ids
                .get(p)
                .and_then(|id| self.tree.node_index.get(id).copied())
                .filter(|&j| j < self.tree.nodes.len() && self.tree.nodes[j].path.as_str() == p)
                .is_some_and(|j| {
                    let n = &self.tree.nodes[j];
                    self.locally_focusable(n)
                        && n.input
                            .as_ref()
                            .is_none_or(|inp| inp.access.is_none() || inp.edit.focused)
                        && (input::focus::node_sized(&self.tree.nodes, self.geom(), j) || n.input.is_some())
                        && input::focus::node_visible(&self.tree.nodes, j)
                        && !input::focus::ancestor_disabled(&self.tree.nodes, j)
                });
            if !kept {
                return true;
            }
        }
        let mut new_inputs = Vec::new();
        for &ii in self.commit.prev_summary_inputs() {
            if ii < start {
                new_inputs.push(ii);
            }
        }
        for ii in start..end {
            if self.tree.nodes[ii].input.is_some() {
                new_inputs.push(ii);
            }
        }
        for &ii in self.commit.prev_summary_inputs() {
            if ii >= end {
                new_inputs.push(ii);
            }
        }
        for &j in &new_inputs {
            let n = &self.tree.nodes[j];
            if n.input.as_deref().is_some_and(|inp| inp.edit.focused)
                && self.kbd.focus.path() != Some(n.path.as_str())
                && self.locally_focusable(n)
                && !n.hidden()
                && !input::focus::ancestor_disabled(&self.tree.nodes, j)
            {
                return true;
            }
        }
        self.kbd.set_focus_returned(false);
        let next = self.kbd.focus.owned();
        let keyboard = self.kbd.focus.keyboard();
        let was_built = std::mem::replace(&mut self.tree.built, false);
        let saved_modal_scope = self.kbd.modal_scope.take();
        let changed = self.set_focus_entry_with_inputs(
            app,
            next,
            keyboard,
            input::focus_machine::FocusPass::SyncAll { keep_entry: true },
            false,
            Some(&new_inputs),
        );
        let link_activated = self.edit.link_focus().is_some()
            || self.edit.link_focus_reported().is_some()
            || self.focused_index().is_some_and(|i| {
                self.tree.nodes[i].input.is_none()
                    && !self.edit.link_focused(&self.tree.nodes[i])
                    && crate::runtime::selection::links::link_count(&self.tree.nodes[i]) > 0
            });
        self.kbd.modal_scope = saved_modal_scope;
        self.tree.built = was_built;
        if link_activated {
            return true;
        }
        if let Some(dp) = self.edit.input_click.dragging_path() {
            let still_input = self
                .tree
                .path_ids
                .get(dp)
                .and_then(|id| self.tree.node_index.get(id).copied())
                .and_then(|j| self.tree.nodes.get(j))
                .is_some_and(|n| n.path.as_str() == dp && !n.inert() && n.input.is_some());
            if !still_input {
                self.edit.drop_input_drag();
            }
        }
        if !self.pointer.press.is_held() {
            self.kbd
                .focus
                .step(input::focus_machine::FocusEvent::Settled);
        }
        self.kbd.prune_unmounted_focused(
            &self.tree.nodes,
            &new_inputs,
            &self.commit.virtual_inputs,
        );
        let summary_ok = self.commit.summary_ready_for_apply(
            self.tree.nodes_gen(),
            self.tree.nodes.len(),
            self.tree.nodes.len(),
            self.tree.nodes.as_ptr() as usize,
        );
        changed
            || self.kbd.focus_request.is_some()
            || self.commit.apply_scratch.has_revealed
            || self.tree.has_secure_nodes
            || !summary_ok
    }
}

impl Measurement<'_> {
    pub(super) fn try_splice_retained_inplace(
        &mut self,
        text: &mut TextSystem,
        taffy: &mut LayoutEngine,
        plans: &mut [SplicePlan],
        text_epoch: u64,
        scale: f32,
    ) -> InPlaceAttempt {
        if plans.len() != 1
            || !self.layout_reads.is_empty()
            || self.reflow_widths.is_some_and(|m| !m.is_empty())
            || self.frozen_texts.is_some_and(|m| !m.is_empty())
        {
            return InPlaceAttempt::Skip;
        }
        let container_idx = plans[0].old_idx;
        let start = container_idx + 1;
        let end = plans[0].subtree_end;
        let old_len = self.nodes.len();
        if end <= start || end > old_len || end > self.prev_origins.len() || self.memo.present_len != old_len {
            return InPlaceAttempt::Skip;
        }
        let mode = subtree_solve_mode(taffy, self.nodes, container_idx);
        let (check_fixed, check_auto_height, parent_height_definite) = match mode {
            SubtreeMode::None => return InPlaceAttempt::Skip,
            SubtreeMode::ExactFixed => (false, false, true),
            SubtreeMode::PinBoth => (true, false, true),
            SubtreeMode::PinWidthAutoHeight {
                parent_height_definite,
            } => (true, true, parent_height_definite),
        };
        let container_taffy = self.nodes[container_idx].taffy;
        let host_cb = taffy
            .style(container_taffy)
            .contain()
            .establishes_containing_block();
        let Some(child_ref) = plans[0].child.as_ref() else {
            return InPlaceAttempt::Skip;
        };
        let topo_ctx = InPlaceTopoCtx {
            old_nodes: self.nodes,
            flattened: &self.memo_reuse.flattened,
            start,
            end,
            check_fixed,
            host_cb,
            check_auto_height,
            parent_height_definite,
        };
        let mut cursor = start;
        if !el_matches_inplace_topology(&topo_ctx, child_ref, container_idx, 0, &mut cursor)
            || cursor != end
        {
            return InPlaceAttempt::Skip;
        }

        let body_len = end - start;
        let container_id = self.nodes[container_idx].id;
        let container_motion = self.tables.node_motion(&self.nodes[container_idx]);
        let container_in_row = self.nodes[container_idx].in_row();
        let container_style = taffy.style(container_taffy).clone();
        let parent_row = matches!(
            container_style.flex_direction(),
            FlexDirection::Row | FlexDirection::RowReverse
        );

        let mut scratch = std::mem::take(&mut self.memo_reuse.retained_scratch);
        scratch.clear();
        scratch.reserve(1 + body_len);
        let mut container_copy = Node::clone_moved(&self.nodes[container_idx]);
        container_copy.set_parent(None);
        container_copy.set_scale_track(false);
        container_copy.set_group_fade(false);
        container_copy.set_virtual_mount(false);
        scratch.push(container_copy);

        let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
        pending.clear();
        let mut inner_reused = std::mem::take(&mut self.memo_reuse.reused_scratch);
        inner_reused.clear();
        let mut path_buf = std::mem::take(&mut self.memo_reuse.path_scratch);
        path_buf.clear();
        path_buf.push_str(&scratch[0].path);
        let empty_committed = HashMap::default();

        taffy.begin_partial_commit(self.nodes[container_idx..end].iter().map(|n| n.taffy));
        let (kid_slot, kid_dirty) = {
            let mut memo_ctx = memo_reuse::MemoFlattenCtx {
                old_nodes: &mut *self.nodes,
                old_present_len: end,
                old_node_index: self.node_index,
                old_cursor: start,
                committing: self.committing,
                committed: &self.memo_reuse.flattened,
                committed_lists: &empty_committed,
                committed_siblings: None,
                parked: None,
                retained: None,
                pending,
                reused: inner_reused,
                path_ids: &mut *self.path_ids,
                next_id: &mut *self.next_id,
                tables: &mut *self.tables,
                prev_overrides: Some(self.prev_overrides), hidden_boxes: self.hidden_boxes,
                foreground: self.defaults.foreground,
                live_clock: Some((self.live_clock, self.clock)),
                lands: false,
                missed_virtual_memo: false,
                frozen_texts: self.frozen_texts,
                frozen_applied: 0,
            };
            let child_el = plans[0]
                .child
                .take()
                .expect("every splice plan produced a child element");
            let res = flatten::flatten_with_buf(
                child_el,
                flatten::Place::child(0, 0, container_motion, container_in_row, parent_row),
                &mut flatten::FlattenTarget {
                    path_buf: &mut path_buf,
                    taffy,
                    nodes: &mut scratch,
                    scale,
                    memo_ctx: &mut memo_ctx,
                },
            );
            pending = memo_ctx.pending;
            inner_reused = memo_ctx.reused;
            res
        };
        #[cfg(debug_assertions)]
        for span in &inner_reused {
            debug_assert!(
                span.same_path && span.old_start >= start && span.old_start + span.len <= end,
                "in-place retained splice reused span {}..{} outside {}..{}",
                span.old_start,
                span.old_start + span.len,
                start,
                end,
            );
        }
        path_buf.clear();
        self.memo_reuse.path_scratch = path_buf;

        let child_mark = taffy.begin_children();
        taffy.push_child(kid_slot);
        let (synced_slot, dirty) = taffy.sync_node(
            container_id.0,
            container_idx as u32,
            container_style,
            None,
            false,
            child_mark,
            kid_dirty,
        );
        debug_assert_eq!(synced_slot, container_taffy);
        plans[0].dirty = dirty;
        plans[0].new_idx = container_idx;
        plans[0].new_subtree_end = end;

        let topo_ok = scratch.len() == 1 + body_len
            && (1..scratch.len()).all(|k| {
                let n = &scratch[k];
                let old = &self.nodes[container_idx + k];
                n.id != NodeId(0)
                    && n.id == old.id
                    && n.in_flow() == old.in_flow()
                    && n.parent()
                        .is_some_and(|p| p < k && Some(container_idx + p) == old.parent())
            });
        if !topo_ok {
            memo_reuse::restore_moved_nodes(
                self.nodes,
                &mut scratch,
                types::NodeGeom::prev(taffy, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins),
                types::NodeGeom::with_overrides(taffy, &self.next_overrides),
                &inner_reused,
                self.departing_glides,
            );
            taffy.abort_partial_commit();
            recycle_scratch(self.memo_reuse, scratch, pending, inner_reused);
            return InPlaceAttempt::Fallback(RetainedFallbackReason::UnsupportedSubtree);
        }

        for (k, node) in scratch.iter_mut().enumerate().skip(1) {
            let new_parent = node.parent().map(|p| container_idx + p);
            node.set_parent(new_parent);
            taffy.set_node_idx(node.taffy, (container_idx + k) as u32);
        }
        self.nodes[start..end].swap_with_slice(&mut scratch[1..]);

        let mut can_subtree = true;
        let post_blocker = plans[0].verify_flattened(
            self.nodes,
            self.retained,
            self.defaults.web_focus,
            &mut can_subtree,
        );
        if post_blocker.is_some() || !can_subtree {
            self.nodes[start..end].swap_with_slice(&mut scratch[1..]);
            memo_reuse::restore_moved_nodes(
                self.nodes,
                &mut scratch,
                types::NodeGeom::prev(taffy, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins),
                types::NodeGeom::with_overrides(taffy, &self.next_overrides),
                &inner_reused,
                self.departing_glides,
            );
            taffy.abort_partial_commit();
            recycle_scratch(self.memo_reuse, scratch, pending, inner_reused);
            return InPlaceAttempt::Fallback(
                post_blocker.unwrap_or(RetainedFallbackReason::UnsupportedSubtree),
            );
        }

        taffy.finish_partial_commit();

        let Some(computed) = solve_retained_plan_layout(
            taffy,
            text,
            self.tables,
            self.nodes,
            &plans[0],
            text_epoch,
            scale,
        ) else {
            let reason = if text.text_epoch() != text_epoch {
                RetainedFallbackReason::EnvironmentChanged
            } else {
                RetainedFallbackReason::LayoutBoundsChanged
            };
            rollback_after_partial_finish(
                self.nodes, self.prev_origins, None,
                self.prev_overrides,
                self.exiting_boxes,
                self.hidden_boxes,
                &mut self.next_overrides,
                self.departing_glides,
                self.memo_reuse,
                taffy,
                plans,
                start,
                end,
                scratch,
                pending,
                inner_reused,
            );
            return InPlaceAttempt::Fallback(reason);
        };
        self.stats.layout_nodes = computed;

        #[cfg(debug_assertions)]
        for i in start..end {
            debug_assert_eq!(
                self.node_index.get(&self.nodes[i].id).copied(),
                Some(i),
                "in-place retained node_index mismatch at node {i}",
            );
        }

        self.next_overrides.clear();
        if !self.prev_overrides.is_empty() {
            self.next_overrides.clone_from(self.prev_overrides);
            for old in &scratch[1..] { if old.geom_flags.has_local_override() { self.next_overrides.remove(&old.id); } }
        }
        let mut old_interior_origins = std::mem::take(&mut self.memo_reuse.retained_origins_scratch);
        old_interior_origins.clear(); old_interior_origins.extend_from_slice(&self.prev_origins[start..end]);
        place_spliced_subtree(taffy, self.nodes, &mut self.next_overrides, self.prev_origins, container_idx, end);
        let bumped_reused_epoch = layout_in_place_interior_text(
            taffy,
            text,
            self.nodes,
            &scratch[1..],
            self.tables,
            self.prev_overrides,
            self.exiting_boxes,
            self.hidden_boxes,
            &mut self.next_overrides, self.prev_origins,
            self.departing_glides,
            start,
            end,
            &inner_reused,
            scale,
        );
        if text.text_epoch() != text_epoch {
            rollback_after_partial_finish(
                self.nodes, self.prev_origins, Some(&old_interior_origins),
                self.prev_overrides,
                self.exiting_boxes,
                self.hidden_boxes,
                &mut self.next_overrides,
                self.departing_glides,
                self.memo_reuse,
                taffy,
                plans,
                start,
                end,
                scratch,
                pending,
                inner_reused,
            );
            self.memo_reuse.recycle_geom_scratch(old_interior_origins, HashMap::default(), true); return InPlaceAttempt::Fallback(RetainedFallbackReason::EnvironmentChanged);
        }
        self.node_index
            .set_last_solve_meta(computed, bumped_reused_epoch);

        let (old_g, new_g) = (types::NodeGeom::prev(taffy, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins), types::NodeGeom::curr(taffy, &self.next_overrides, self.exiting_boxes, &[], self.prev_origins));
        let focus_ok = self.focused_controls_survived(plans, self.nodes, new_g);
        let c_parent = scratch[0].parent().map(|p| &self.nodes[p]);
        let bounds_ok = rect_close(old_g.local_with_parent(&scratch[0], c_parent), new_g.local(self.nodes, container_idx))
            && arr_close(old_g.target_of(&scratch[0], self.prev_origins[container_idx]), new_g.target(self.nodes, container_idx));
        if !focus_ok || !bounds_ok {
            rollback_after_partial_finish(
                self.nodes, self.prev_origins, Some(&old_interior_origins),
                self.prev_overrides,
                self.exiting_boxes,
                self.hidden_boxes,
                &mut self.next_overrides,
                self.departing_glides,
                self.memo_reuse,
                taffy,
                plans,
                start,
                end,
                scratch,
                pending,
                inner_reused,
            );
            self.memo_reuse.recycle_geom_scratch(old_interior_origins, HashMap::default(), true); return InPlaceAttempt::Fallback(if !focus_ok {
                RetainedFallbackReason::FocusOrIme
            } else {
                RetainedFallbackReason::LayoutBoundsChanged
            });
        }

        for p in &mut pending {
            p.start += container_idx;
        }
        for span in &mut inner_reused {
            span.new_start += container_idx;
        }
        // Keep `moved: false` on exterior spans because `old_nodes` holds only `old_interior`,
        // not `Node::moved_stub` slots (`clear_old_nodes` contract). `finalize_apply` passes an
        // exterior-only `moved: true` slice to `PaintKeep::note_same_id_topo`.
        inner_reused.insert(
            0,
            memo_reuse::ReusedSpan {
                new_start: 0,
                old_start: 0,
                len: start,
                same_path: true,
                moved: false,
            },
        );
        let inner_reused_start = 1;
        let inner_reused_end = inner_reused.len();
        if end < old_len {
            inner_reused.push(memo_reuse::ReusedSpan {
                new_start: end,
                old_start: end,
                len: old_len - end,
                same_path: true,
                moved: false,
            });
        }
        scratch.remove(0);

        InPlaceAttempt::Ready(InPlaceReady {
            patch: InPlaceRetainedPatch {
                container_idx,
                start,
                end,
                total_len: old_len,
                old_interior: scratch, old_interior_origins,
                inner_reused_start,
                inner_reused_end,
            },
            pending,
            reused: inner_reused,
        })
    }
}

#[inline]
fn recycle_scratch(
    memo_reuse: &mut memo_reuse::MemoReuseCache,
    mut scratch: Vec<Node>,
    mut pending: Vec<memo_reuse::PendingFlat>,
    mut reused: Vec<memo_reuse::ReusedSpan>,
) {
    scratch.clear();
    pending.clear();
    reused.clear();
    memo_reuse.retained_scratch = scratch;
    memo_reuse.pending_scratch = pending;
    memo_reuse.reused_scratch = reused;
}

#[allow(clippy::too_many_arguments)]
fn rollback_after_partial_finish(
    nodes: &mut [Node], prev_origins: &mut [[f32; 2]], saved_origins: Option<&[[f32; 2]]>,
    prev_overrides: &HashMap<NodeId, MRect>,
    exiting_boxes: &HashMap<NodeId, rune_layout::BoxLayout>,
    hidden_boxes: &[(NodeId, rune_layout::BoxLayout)],
    next_overrides: &mut HashMap<NodeId, MRect>,
    departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides,
    memo_reuse: &mut memo_reuse::MemoReuseCache,
    taffy: &mut LayoutEngine,
    plans: &[SplicePlan],
    start: usize,
    end: usize,
    mut scratch: Vec<Node>,
    pending: Vec<memo_reuse::PendingFlat>,
    inner_reused: Vec<memo_reuse::ReusedSpan>,
) {
    mark_plans_dirty_to_root(taffy, nodes, plans, true);
    nodes[start..end].swap_with_slice(&mut scratch[1..]); if let Some(saved) = saved_origins { prev_origins[start..end].copy_from_slice(saved); }
    memo_reuse::restore_moved_nodes(
        nodes,
        &mut scratch,
        types::NodeGeom::prev(taffy, prev_overrides, exiting_boxes, hidden_boxes, prev_origins),
        types::NodeGeom::with_overrides(taffy, next_overrides),
        &inner_reused,
        departing_glides,
    );
    next_overrides.clear();
    recycle_scratch(memo_reuse, scratch, pending, inner_reused);
}
