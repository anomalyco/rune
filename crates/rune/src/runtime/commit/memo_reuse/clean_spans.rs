//! Clean-span filtering for `RuntimeCore::apply` across reused memo slices.
//!
//! Identifies maximal contiguous sub-runs inside `same_path` [`ReusedSpan`]s whose per-node
//! `apply` diff is a guaranteed no-op, plus outside-span visitors over `old_nodes`.

#![forbid(unsafe_code)]

use super::*;

/// A contiguous sub-range of `nodes` (`new_start .. new_start + len`, from `old_start`) whose
/// per-node `apply` diff is a guaranteed no-op.
#[derive(Clone, Copy)]
pub(crate) struct CleanApplySpan {
    pub(in crate::runtime) new_start: usize,
    pub(in crate::runtime) old_start: usize,
    pub(in crate::runtime) len: usize,
}

pub(in crate::runtime) fn is_in_clean_spans(spans: &[CleanApplySpan], i: usize) -> bool {
    let idx = spans.partition_point(|s| s.new_start <= i);
    idx > 0 && {
        let s = &spans[idx - 1];
        i < s.new_start + s.len
    }
}

fn any_outside_sorted_spans(
    old_len: usize,
    spans: impl IntoIterator<Item = (usize, usize)>,
    mut f: impl FnMut(usize) -> bool,
) -> bool {
    let mut cur = 0usize;
    for (start, end) in spans {
        if (cur..start).any(&mut f) {
            return true;
        }
        cur = cur.max(end);
    }
    (cur..old_len).any(f)
}

/// Visits every index in `0..old_len` outside matching [`ReusedSpan`]s, stopping early if `f`
/// returns `true`. When `only_moved` is true, skips only spans where every old slot is a
/// `Node::moved_stub`; otherwise skips every `same_path` span. Fast-paths ordered spans with
/// zero allocation; falls back to sorting into `spans_scratch` only when spans arrive out of
/// `old_start` order.
pub(in crate::runtime) fn any_outside_old_spans(
    old_len: usize,
    new_len: usize,
    reused: &[ReusedSpan],
    only_moved: bool,
    spans_scratch: &mut Vec<(usize, usize)>,
    f: impl FnMut(usize) -> bool,
) -> bool {
    if old_len == 0 {
        return false;
    }
    let active = |s: &ReusedSpan| -> bool {
        let ok = if only_moved { s.moved } else { s.same_path };
        ok && s.len > 0
            && s.old_start.checked_add(s.len).is_some_and(|e| e <= old_len)
            && s.new_start.checked_add(s.len).is_some_and(|e| e <= new_len)
    };
    let mut prev_end = 0usize;
    let mut ordered = true;
    let mut any_span = false;
    for s in reused {
        if !active(s) {
            continue;
        }
        any_span = true;
        if s.old_start < prev_end {
            ordered = false;
            break;
        }
        prev_end = s.old_start + s.len;
    }
    if !any_span {
        return any_outside_sorted_spans(old_len, std::iter::empty(), f);
    }
    let active_ranges = reused
        .iter()
        .filter(|s| active(s))
        .map(|s| (s.old_start, s.old_start + s.len));
    if ordered {
        return any_outside_sorted_spans(old_len, active_ranges, f);
    }
    spans_scratch.clear();
    spans_scratch.extend(active_ranges);
    rune_core::sort::small_sort_unstable_by(spans_scratch, |a, b| a.0 < b.0);
    any_outside_sorted_spans(old_len, spans_scratch.iter().copied(), f)
}

/// Visits every index in `0..old_len` outside matching [`ReusedSpan`]s.
#[inline]
pub(in crate::runtime) fn for_each_outside_old_spans(
    old_len: usize,
    new_len: usize,
    reused: &[ReusedSpan],
    only_moved: bool,
    spans_scratch: &mut Vec<(usize, usize)>,
    mut f: impl FnMut(usize),
) {
    any_outside_old_spans(old_len, new_len, reused, only_moved, spans_scratch, |oi| {
        f(oi);
        false
    });
}

fn push_clean_span(out: &mut Vec<CleanApplySpan>, new_start: usize, old_start: usize, len: usize) {
    if let Some(last) = out.last_mut()
        && last.new_start + last.len == new_start
        && last.old_start + last.len == old_start
    {
        last.len += len;
    } else {
        out.push(CleanApplySpan {
            new_start,
            old_start,
            len,
        });
    }
}

impl CommitState {
    /// Whether `ni` (mapped from `oi`) is an unpinned offscreen `DEFERRED_OFFSCREEN` row root
    /// whose vertical geometry `(x, y, h)` stayed bit-identical while only width changed.
    /// `materialize_row_in_place` lands the row's exact `Scene` frame when it enters view, so
    /// skipping width-only offscreen row updates keeps `apply` and `PaintKeep` `O(visible)`.
    #[inline]
    fn deferred_offscreen_width_only_row(
        offscreen_run: Option<(usize, usize)>,
        nodes: &[Node],
        old_nodes: &[Node],
        ni: usize,
        oi: usize,
    ) -> bool {
        let Some((rs, re)) = offscreen_run else {
            return false;
        };
        if ni < rs || ni >= re {
            return false;
        }
        let (new_n, old_n) = (&nodes[ni], &old_nodes[oi]);
        !new_n.deferred_offscreen()
            && !old_n.deferred_offscreen()
            && new_n.local.x.to_bits() == old_n.local.x.to_bits()
            && new_n.local.y.to_bits() == old_n.local.y.to_bits()
            && new_n.local.h.to_bits() == old_n.local.h.to_bits()
            && nodes
                .get(ni + 1)
                .is_some_and(|c| c.parent() == Some(ni) && c.deferred_offscreen())
            && old_nodes
                .get(oi + 1)
                .is_some_and(|c| c.parent() == Some(oi) && c.deferred_offscreen())
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn node_clean_for_apply(
        tree: &types::TreeState,
        scene: &Scene,
        motion: &tracks::MotionState,
        live_rows: &HashMap<NodeId, row_reorder::LiveRow>,
        entering_ids: &HashSet<NodeId>,
        nodes: &[Node],
        ni: usize,
        oi: usize,
        allow_width_diff: bool,
        any_animating: bool,
        assume_present: bool,
        has_entering: bool,
        has_live_rows: bool,
        flying: &super::super::apply::flying::FlyingIndex,
        has_aspect_snap: bool,
        span_has_matched_or_loop: bool,
        span_has_reveal_text: bool,
    ) -> bool {
        let (new_n, old_n) = (&nodes[ni], &tree.nodes[oi]);
        if new_n.id != old_n.id
            || (!allow_width_diff && new_n.local != old_n.local)
            || new_n.hidden() != old_n.hidden()
            || new_n.deferred_offscreen() != old_n.deferred_offscreen()
            || old_n.group_fade()
            || new_n.vis_flags.ride_trailing()
        {
            return false;
        }
        // A deferred-offscreen row root may have deferred its width update in `Scene` while
        // offscreen; if its children wake up (even inside an ancestor `ReusedSpan` where this
        // row root is not a top-level `is_sib_root`), never skip it so `apply` lands its exact
        // `Scene` frame (`layout_instant = true`).
        if !old_n.deferred_offscreen()
            && tree
                .nodes
                .get(oi + 1)
                .is_some_and(|c| c.deferred_offscreen() && c.parent() == Some(oi))
            && !nodes
                .get(ni + 1)
                .is_some_and(|c| c.deferred_offscreen() && c.parent() == Some(ni))
        {
            return false;
        }
        let is_present = if assume_present {
            let ok = !has_entering || !entering_ids.contains(&new_n.id);
            debug_assert_eq!(scene.phase(new_n.id) == Some(PresencePhase::Present), ok);
            ok
        } else {
            scene.phase(new_n.id) == Some(PresencePhase::Present)
        };
        is_present
            && (!any_animating || !scene.store().is_node_animating(new_n.id))
            && (!span_has_matched_or_loop
                || new_n
                    .cold
                    .get()
                    .is_none_or(|c| c.matched.is_none() && c.looping.is_none()))
            && (!has_live_rows || !live_rows.contains_key(&new_n.id))
            && !flying.contains(new_n.id)
            && !motion.has_retreating_shadows(new_n.id)
            && (!has_aspect_snap || !tree.aspect_snap.contains(&new_n.id))
            && (!span_has_reveal_text
                || new_n.text().is_none_or(|t| {
                    t.reveal < 0.0
                        || motion.reveal_caught_up_content(
                            new_n.id,
                            t.display_str(new_n.input.as_deref()),
                        )
                }))
    }

    fn growth_scene_rect(&self, nodes: &[Node], parent: usize, mut rect: MRect) -> MRect {
        if !self.virtuals.is_empty()
            && nodes[parent].virtual_list()
            && let Some(v) = self.virtuals.get(nodes[parent].path.as_str())
            && v.uses_growth_rows()
        {
            rect.y = v.scene_y(rect.y);
        }
        rect
    }

    fn first_child_snaps_moved(&self, scene: &Scene, nodes: &[Node], i: usize) -> bool {
        let n = &nodes[i];
        if n.in_row() != RowLayout::Snaps
            || i == 0
            || n.parent() != Some(i - 1)
            || n.has_live_rect()
        {
            return false;
        }
        scene.get(n.id, prop::FRAME) != Some(self.growth_scene_rect(nodes, i - 1, n.local))
    }

    /// Fills `out` with maximal contiguous clean sub-runs inside reused memo slices that can
    /// skip `apply`'s per-node diff loop.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn clean_apply_spans(
        &self,
        tree: &types::TreeState,
        scene: &Scene,
        motion: &tracks::MotionState,
        live_rows: &HashMap<NodeId, row_reorder::LiveRow>,
        nodes: &[Node],
        reused: &[ReusedSpan],
        can_skip: bool,
        reorder_jump: impl Fn(usize) -> f32,
        out: &mut Vec<CleanApplySpan>,
    ) {
        let empty_entering = HashSet::default();
        let flying = super::super::apply::flying::FlyingIndex::new(&motion.flying);
        self.clean_apply_spans_with_summary(
            tree,
            scene,
            motion,
            &flying,
            live_rows,
            None,
            &empty_entering,
            false,
            0,
            &[],
            nodes,
            reused,
            can_skip,
            reorder_jump,
            out,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime::commit) fn clean_apply_spans_with_summary(
        &self,
        tree: &types::TreeState,
        scene: &Scene,
        motion: &tracks::MotionState,
        flying: &super::super::apply::flying::FlyingIndex,
        live_rows: &HashMap<NodeId, row_reorder::LiveRow>,
        summary: Option<&super::super::apply::scan::TreeScanSummary>,
        entering_ids: &HashSet<NodeId>,
        assume_old_present: bool,
        prev_present_len: usize,
        eager_culls: &[super::super::eager_scroll_cull::EagerCullViewport],
        nodes: &[Node],
        reused: &[ReusedSpan],
        can_skip: bool,
        reorder_jump: impl Fn(usize) -> f32,
        out: &mut Vec<CleanApplySpan>,
    ) {
        out.clear();
        if !can_skip || reused.is_empty() {
            return;
        }
        out.reserve(reused.len());
        let any_animating = scene.store().active_len() > 0;
        let has_entering = !entering_ids.is_empty();
        let has_live_rows = !live_rows.is_empty();
        let has_flights = !flying.is_empty();
        let has_aspect_snap = !tree.aspect_snap.is_empty();
        let has_culls = !eager_culls.is_empty();
        let mut offscreen_run: Option<(usize, usize)> = None;
        for span in reused {
            if !span.same_path
                || span.len == 0
                || span.old_start + span.len > tree.nodes.len()
                || span.new_start + span.len > nodes.len()
            {
                continue;
            }
            let (r_new, r_old) = (&nodes[span.new_start], &tree.nodes[span.old_start]);
            let span_assume_present =
                assume_old_present && span.old_start + span.len <= prev_present_len;
            if span_assume_present && r_new.id == r_old.id {
                debug_assert!(
                    scene.contains(r_new.id)
                        && !matches!(scene.phase(r_new.id), Some(PresencePhase::Exiting { .. }))
                );
            } else if !scene.contains(r_new.id)
                || matches!(scene.phase(r_new.id), Some(PresencePhase::Exiting { .. }))
            {
                continue;
            }
            let span_end = span.new_start + span.len;
            let span_has_matched_or_loop =
                summary.is_none_or(|s| s.has_any_in_matched_or_loop(span.new_start, span_end));
            let span_has_reveal_text =
                summary.is_none_or(|s| s.has_any_in_reveal_text(span.new_start, span_end));
            let scene_rect = r_new.parent().map_or(r_new.local, |p| {
                self.growth_scene_rect(nodes, p, r_new.local)
            });
            let parent_top_clean = r_new.in_row() != RowLayout::Snaps
                || r_new.parent().is_none_or(|p| {
                    nodes.get(p + 1).is_none_or(|first_sib| {
                        first_sib.has_live_rect()
                            || scene.get(first_sib.id, prop::FRAME)
                                == Some(self.growth_scene_rect(nodes, p, first_sib.local))
                    })
                });
            let span_parent = r_new.parent();
            let old_span_parent = r_old.parent();
            let root_parent_same =
                span_parent.map(|p| nodes[p].id) == old_span_parent.map(|p| tree.nodes[p].id);
            let parent_replaced_view = !self.virtuals.is_empty()
                && span_parent
                    .filter(|&p| nodes[p].virtual_list())
                    .and_then(|p| self.virtuals.get(nodes[p].path.as_str()))
                    .is_some_and(crate::el::virtual_list::VirtualList::replaced_view);
            if has_culls
                && offscreen_run.is_none_or(|(rs, re)| span.new_start < rs || span.new_start >= re)
            {
                offscreen_run = eager_culls
                    .iter()
                    .find_map(|c| c.unpinned_offscreen_run_at(nodes, span.new_start));
            }
            let root_deferred_width_only = Self::deferred_offscreen_width_only_row(
                offscreen_run,
                nodes,
                &tree.nodes,
                span.new_start,
                span.old_start,
            );
            let root_resting = if root_deferred_width_only {
                if !any_animating && span_assume_present && !has_entering {
                    debug_assert!(scene.get(r_new.id, prop::FRAME).is_some_and(|r| {
                        r.x == scene_rect.x && r.y == scene_rect.y && r.h == scene_rect.h
                    }));
                    true
                } else {
                    !scene.store().is_animating(r_new.id, prop::FRAME)
                        && scene.get(r_new.id, prop::FRAME).is_some_and(|r| {
                            r.x == scene_rect.x && r.y == scene_rect.y && r.h == scene_rect.h
                        })
                }
            } else {
                scene.is_resting_at(r_new.id, scene_rect)
            };
            let root_clean = !parent_replaced_view
                && parent_top_clean
                && root_parent_same
                && Self::node_clean_for_apply(
                    tree,
                    scene,
                    motion,
                    live_rows,
                    entering_ids,
                    nodes,
                    span.new_start,
                    span.old_start,
                    root_deferred_width_only,
                    any_animating,
                    span_assume_present,
                    has_entering,
                    has_live_rows,
                    flying,
                    has_aspect_snap,
                    span_has_matched_or_loop,
                    span_has_reveal_text,
                )
                && (self.virtuals.is_empty()
                    || !r_new.virtual_list()
                    || !self.virtuals.contains_key(r_new.path.as_str()))
                && root_resting
                && (motion.stacks.is_empty() || reorder_jump(span.new_start) == 0.0);
            // While any matched flight is active, avoid skipping ancestors of a flying node so
            // `slid[parent] -> slid[child]` propagation in `apply` stays intact.
            if has_flights {
                if !root_clean {
                    continue;
                }
                let span_has_flying = (1..span.len).any(|k| flying.contains(nodes[span.new_start + k].id));
                if span_has_flying {
                    continue;
                }
            }
            if !root_clean && span.len <= 1 {
                continue;
            }
            let mut run_start = root_clean.then_some(0usize);
            for k in 1..span.len {
                let ni = span.new_start + k;
                let oi = span.old_start + k;
                let is_sib_root = nodes[ni].parent() == span_parent;
                if has_culls
                    && is_sib_root
                    && offscreen_run.is_none_or(|(rs, re)| ni < rs || ni >= re)
                {
                    offscreen_run = eager_culls
                        .iter()
                        .find_map(|c| c.unpinned_offscreen_run_at(nodes, ni));
                }
                let sib_deferred_width_only = is_sib_root
                    && Self::deferred_offscreen_width_only_row(
                        offscreen_run,
                        nodes,
                        &tree.nodes,
                        ni,
                        oi,
                    );
                // Coalesced multi-sibling spans have additional top-level sibling roots sharing
                // `span_parent`; validate them with the same resting/replaced_view root guards.
                let sib_root_ok = if is_sib_root {
                    !parent_replaced_view
                        && parent_top_clean
                        && root_parent_same
                        && tree.nodes[oi].parent() == old_span_parent
                        && (self.virtuals.is_empty()
                            || !nodes[ni].virtual_list()
                            || !self.virtuals.contains_key(nodes[ni].path.as_str()))
                        && {
                            let sib_rect = span_parent.map_or(nodes[ni].local, |p| {
                                self.growth_scene_rect(nodes, p, nodes[ni].local)
                            });
                            if sib_deferred_width_only {
                                if !any_animating && span_assume_present && !has_entering {
                                    debug_assert!(scene.get(nodes[ni].id, prop::FRAME).is_some_and(
                                        |r| r.x == sib_rect.x && r.y == sib_rect.y && r.h == sib_rect.h
                                    ));
                                    true
                                } else {
                                    !scene.store().is_animating(nodes[ni].id, prop::FRAME)
                                        && scene.get(nodes[ni].id, prop::FRAME).is_some_and(|r| {
                                            r.x == sib_rect.x
                                                && r.y == sib_rect.y
                                                && r.h == sib_rect.h
                                        })
                                }
                            } else {
                                scene.is_resting_at(nodes[ni].id, sib_rect)
                            }
                        }
                        && (motion.stacks.is_empty() || reorder_jump(ni) == 0.0)
                } else {
                    true
                };
                if sib_root_ok
                    && Self::node_clean_for_apply(
                        tree,
                        scene,
                        motion,
                        live_rows,
                        entering_ids,
                        nodes,
                        ni,
                        oi,
                        sib_deferred_width_only,
                        any_animating,
                        span_assume_present,
                        has_entering,
                        has_live_rows,
                        flying,
                        has_aspect_snap,
                        span_has_matched_or_loop,
                        span_has_reveal_text,
                    )
                {
                    run_start.get_or_insert(k);
                } else {
                    if let Some(start) = run_start.take() {
                        push_clean_span(
                            out,
                            span.new_start + start,
                            span.old_start + start,
                            k - start,
                        );
                    }
                    // An un-resting first `RowLayout::Snaps` child writes `top_moved[parent]` for
                    // its later siblings; stop skipping the rest of this span so those siblings
                    // run `slide_with_row`.
                    if self.first_child_snaps_moved(scene, nodes, ni) {
                        break;
                    }
                }
            }
            if let Some(start) = run_start {
                push_clean_span(
                    out,
                    span.new_start + start,
                    span.old_start + start,
                    span.len - start,
                );
            }
        }
    }
}
