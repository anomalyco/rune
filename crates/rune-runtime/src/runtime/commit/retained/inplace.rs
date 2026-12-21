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

use super::apply::{
    SpliceChildSpec, SpliceFlattenBufs, recycle_pending_reused, reset_container_node,
    strip_node_overrides,
};
use super::bounds::{SubtreeMode, subtree_solve_mode};
use super::eligibility::{arr_close, rect_close};
use super::solve::{
    layout_in_place_interior_text, mark_plans_dirty_to_root, place_spliced_subtree,
    solve_retained_plan_layout,
};
use super::topology::{InPlaceTopoCtx, el_matches_inplace_topology};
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
    #[inline(never)]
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
        let mut scratch = std::mem::take(&mut self.memo_reuse.retained_scratch);
        scratch.clear();
        scratch.reserve(1 + body_len);
        let mut container_copy = Node::clone_moved(&self.nodes[container_idx]);
        reset_container_node(&mut container_copy, None);
        scratch.push(container_copy);

        let mut pending = std::mem::take(&mut self.memo_reuse.pending_scratch);
        pending.clear();
        let mut inner_reused = std::mem::take(&mut self.memo_reuse.reused_scratch);
        inner_reused.clear();
        let mut path_buf = std::mem::take(&mut self.memo_reuse.path_scratch);

        taffy.begin_partial_commit(self.nodes[container_idx..end].iter().map(|n| n.taffy));
        let dirty = self.flatten_splice_child(
            &mut plans[0],
            SpliceChildSpec {
                parent_in_buf: 0,
                taffy_node_idx: container_idx as u32,
                old_cursor: start,
                old_present_len: end,
                allow_memo_reuse: true,
                scale,
            },
            &mut SpliceFlattenBufs {
                taffy,
                nodes: &mut scratch,
                path_buf: &mut path_buf,
                pending: &mut pending,
                reused: &mut inner_reused,
            },
        );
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
            return self.abort_partial_inplace(
                taffy,
                None,
                InPlaceScratchBufs { scratch, pending, reused: inner_reused },
                RetainedFallbackReason::UnsupportedSubtree,
            );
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
            return self.abort_partial_inplace(
                taffy,
                Some((start, end)),
                InPlaceScratchBufs { scratch, pending, reused: inner_reused },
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
            return self.rollback_after_partial_finish(
                taffy,
                plans,
                InPlaceRollback {
                    start,
                    end,
                    bufs: InPlaceScratchBufs { scratch, pending, reused: inner_reused },
                    saved_origins: None,
                },
                reason,
            );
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

        if self.reset_next_overrides_from_prev() {
            strip_node_overrides(&mut self.next_overrides, &scratch[1..]);
        }
        let mut old_interior_origins = self.memo_reuse.take_retained_origins_scratch();
        old_interior_origins.extend_from_slice(&self.prev_origins[start..end]);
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
            return self.rollback_after_partial_finish(
                taffy,
                plans,
                InPlaceRollback {
                    start,
                    end,
                    bufs: InPlaceScratchBufs { scratch, pending, reused: inner_reused },
                    saved_origins: Some(old_interior_origins),
                },
                RetainedFallbackReason::EnvironmentChanged,
            );
        }
        self.node_index
            .set_last_solve_meta(computed, bumped_reused_epoch);

        let (old_g, new_g) = (types::NodeGeom::prev(taffy, self.prev_overrides, self.exiting_boxes, self.hidden_boxes, self.prev_origins), types::NodeGeom::curr(taffy, &self.next_overrides, self.exiting_boxes, &[], self.prev_origins));
        let focus_ok = self.focused_controls_survived(plans, self.nodes, new_g);
        let c_parent = scratch[0].parent().map(|p| &self.nodes[p]);
        let bounds_ok = rect_close(old_g.local_with_parent(&scratch[0], c_parent), new_g.local(self.nodes, container_idx))
            && arr_close(old_g.target_of(&scratch[0], self.prev_origins[container_idx]), new_g.target(self.nodes, container_idx));
        if !focus_ok || !bounds_ok {
            let reason = if !focus_ok {
                RetainedFallbackReason::FocusOrIme
            } else {
                RetainedFallbackReason::LayoutBoundsChanged
            };
            return self.rollback_after_partial_finish(
                taffy,
                plans,
                InPlaceRollback {
                    start,
                    end,
                    bufs: InPlaceScratchBufs { scratch, pending, reused: inner_reused },
                    saved_origins: Some(old_interior_origins),
                },
                reason,
            );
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

struct InPlaceScratchBufs {
    scratch: Vec<Node>,
    pending: Vec<memo_reuse::PendingFlat>,
    reused: Vec<memo_reuse::ReusedSpan>,
}

struct InPlaceRollback {
    start: usize,
    end: usize,
    bufs: InPlaceScratchBufs,
    saved_origins: Option<Vec<[f32; 2]>>,
}

#[inline]
fn recycle_inplace_scratch(
    memo_reuse: &mut memo_reuse::MemoReuseCache,
    mut bufs: InPlaceScratchBufs,
) {
    bufs.scratch.clear();
    memo_reuse.retained_scratch = bufs.scratch;
    recycle_pending_reused(memo_reuse, bufs.pending, bufs.reused);
}

impl Measurement<'_> {
    #[cold]
    #[inline(never)]
    fn abort_partial_inplace(
        &mut self,
        taffy: &mut LayoutEngine,
        swap_range: Option<(usize, usize)>,
        mut bufs: InPlaceScratchBufs,
        reason: RetainedFallbackReason,
    ) -> InPlaceAttempt {
        if let Some((start, end)) = swap_range {
            self.nodes[start..end].swap_with_slice(&mut bufs.scratch[1..]);
        }
        self.restore_moved_splice_nodes(taffy, &mut bufs.scratch, &bufs.reused);
        taffy.abort_partial_commit();
        recycle_inplace_scratch(self.memo_reuse, bufs);
        InPlaceAttempt::Fallback(reason)
    }

    #[cold]
    #[inline(never)]
    fn rollback_after_partial_finish(
        &mut self,
        taffy: &mut LayoutEngine,
        plans: &[SplicePlan],
        mut rb: InPlaceRollback,
        reason: RetainedFallbackReason,
    ) -> InPlaceAttempt {
        mark_plans_dirty_to_root(taffy, self.nodes, plans, true);
        self.nodes[rb.start..rb.end].swap_with_slice(&mut rb.bufs.scratch[1..]);
        if let Some(saved) = rb.saved_origins.as_deref() {
            self.prev_origins[rb.start..rb.end].copy_from_slice(saved);
        }
        self.restore_moved_splice_nodes(taffy, &mut rb.bufs.scratch, &rb.bufs.reused);
        self.next_overrides.clear();
        recycle_inplace_scratch(self.memo_reuse, rb.bufs);
        if let Some(saved) = rb.saved_origins {
            self.memo_reuse.recycle_geom_scratch(saved, HashMap::default(), true);
        }
        InPlaceAttempt::Fallback(reason)
    }
}
