//! Topology matching and precondition checks for same-size in-place
//! [`RetainedRegion`](crate::RetainedRegion) splices.

use super::eligibility::path_eq_or_under;
use super::solve::{UntouchedScan, external_deps_touch_range, style_has_height_dep};
use super::*;

#[derive(Clone, Copy)]
pub(super) struct InPlaceTopoCtx<'a> {
    pub(super) old_nodes: &'a [Node],
    pub(super) flattened: &'a HashMap<u64, memo_reuse::FlattenedMemo>,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) check_fixed: bool,
    pub(super) host_cb: bool,
    pub(super) check_auto_height: bool,
    pub(super) parent_height_definite: bool,
}

pub(super) fn el_matches_inplace_topology(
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
                    && crate::runtime::commit::apply::scan::any_landing_hold_changing(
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
}

/// Marks every dirty plan host and its ancestor chain in `on_spine`.
#[inline(never)]
pub(super) fn build_spine_mask(nodes: &[Node], plans: &[SplicePlan], on_spine: &mut Vec<bool>) {
    on_spine.clear();
    on_spine.resize(nodes.len(), false);
    for plan in plans {
        on_spine[plan.old_idx] = true;
        let mut cur = nodes[plan.old_idx].parent();
        while let Some(p) = cur {
            if on_spine[p] {
                break;
            }
            on_spine[p] = true;
            cur = nodes[p].parent();
        }
    }
}

/// Remaps untouched `prev_above_fit` indices through `old_to_new`, returning `false` if any entry
/// fell on the dirty spine or inside a replaced subtree.
#[cold]
#[inline(never)]
pub(super) fn reindex_above_fit(
    prev_above_fit: &[(usize, CompactStyle)],
    on_spine: &[bool],
    old_to_new: &[u32],
    new_len: usize,
) -> (Vec<(usize, CompactStyle)>, bool) {
    if prev_above_fit.is_empty() {
        return (Vec::new(), true);
    }
    let ok = prev_above_fit.iter().all(|(old_i, _)| {
        !on_spine.get(*old_i).copied().unwrap_or(true)
            && old_to_new
                .get(*old_i)
                .is_some_and(|&ni| ni != u32::MAX && (ni as usize) < new_len)
    });
    if !ok {
        return (Vec::new(), false);
    }
    let reindexed = prev_above_fit
        .iter()
        .map(|(old_i, orig)| (old_to_new[*old_i] as usize, orig.clone()))
        .collect();
    (reindexed, true)
}

impl Measurement<'_> {
    /// Checks that every untouched `above(..., fit)` overlay still resolves to its prior placement
    /// and fit box before keeping the subtree-only solve path.
    #[cold]
    #[inline(never)]
    pub(super) fn global_fit_unchanged(
        &self,
        taffy: &LayoutEngine,
        nodes: &[Node],
        scan: &UntouchedScan,
    ) -> bool {
        scan.external_dep_nodes.iter().all(|&ni| {
            let Some(a) = nodes[ni].above.as_ref().filter(|a| a.fit) else {
                return true;
            };
            if nodes[ni].deferred_offscreen() {
                return false;
            }
            let j = anchor::anchor_index(nodes, ni, a);
            let b = anchor::boundary_index(nodes, ni);
            self.above_placement_and_fit_unchanged(nodes, self.curr_geom(taffy), ni, a, j, b)
        })
    }
}
