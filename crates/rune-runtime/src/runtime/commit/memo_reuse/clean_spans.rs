//! Clean-span filtering for `RuntimeCore::apply` across reused memo slices.
//!
//! Identifies maximal contiguous sub-runs inside `same_path` [`ReusedSpan`]s whose per-node
//! `apply` diff is a guaranteed no-op, plus outside-span visitors over `old_nodes`.

#![forbid(unsafe_code)]

use super::*;

/// A contiguous sub-range of `nodes` (`new_start .. new_start + len`, from `old_start`) whose
/// per-node `apply` diff is a guaranteed no-op.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CleanApplySpan {
    #[doc(hidden)] pub new_start: usize,
    #[doc(hidden)] pub old_start: usize,
    #[doc(hidden)] pub len: usize,
}

mod outside;

#[doc(hidden)] pub use outside::{any_outside_old_spans, for_each_outside_old_spans};
use outside::{
    CLEAN_DIRTY_SCRATCH, SparseFlags, SparseSets, cursor_hits, push_clean_span,
    sparse_slice_for_span,
};

#[doc(hidden)] pub fn is_in_clean_spans(spans: &[CleanApplySpan], i: usize) -> bool {
    let idx = spans.partition_point(|s| s.new_start <= i);
    idx > 0 && {
        let s = &spans[idx - 1];
        i < s.new_start + s.len
    }
}

struct CleanInput<'a> {
    tree: &'a types::TreeState,
    scene: &'a Scene,
    motion: &'a tracks::MotionState,
    flying: &'a super::super::apply::flying::FlyingIndex,
    live_rows: &'a HashMap<NodeId, row_reorder::LiveRow>,
    summary: Option<&'a super::super::apply::scan::TreeScanSummary>,
    entering_ids: &'a HashSet<NodeId>,
    assume_old_present: bool,
    prev_present_len: usize,
    eager_culls: &'a [super::super::eager_scroll_cull::EagerCullViewport],
    nodes: &'a [Node],
    old_geom: types::NodeGeom<'a>,
    new_geom: types::NodeGeom<'a>,
    reused: &'a [ReusedSpan],
    reorder_jump: &'a dyn Fn(usize) -> f32,
}

#[derive(Clone, Copy)]
struct ActiveFlags {
    any_animating: bool,
    has_entering: bool,
    has_live_rows: bool,
    has_retreating: bool,
    has_flights: bool,
    has_aspect_snap: bool,
}

struct CleanCtx<'a> {
    tree: &'a types::TreeState,
    scene: &'a Scene,
    motion: &'a tracks::MotionState,
    live_rows: &'a HashMap<NodeId, row_reorder::LiveRow>,
    entering_ids: &'a HashSet<NodeId>,
    flying: &'a super::super::apply::flying::FlyingIndex,
    nodes: &'a [Node],
    old_geom: types::NodeGeom<'a>,
    new_geom: types::NodeGeom<'a>,
    same_layout_clean: bool,
    any_box_written: bool,
    old_has_retired: bool,
    may_have_deferred: bool,
    any_animating: bool,
    has_live_rows: bool,
    has_retreating: bool,
    has_aspect_snap: bool,
    assume_present: bool,
    probe_entering: bool,
    span_has_matched_or_loop: bool,
    span_has_reveal_text: bool,
}

#[inline(always)]
fn old_local_non_deferred(
    old_geom: types::NodeGeom<'_>,
    old_nodes: &[Node],
    oi: usize,
    old_n: &Node,
    old_has_retired: bool,
    prev_cursor: &mut Option<rune_layout::PrevBoxesCursor<'_>>,
) -> MRect {
    debug_assert!(!old_n.deferred_offscreen());
    if old_n.geom_flags.0 == 0
        && let Some(cur) = prev_cursor.as_mut()
    {
        debug_assert!(old_geom.prev);
        let b = if !old_geom.layout.is_box_written(old_n.taffy) {
            old_geom.layout.try_box_layout(old_n.taffy)
        } else if old_has_retired
            && let Some(rb) = old_geom.layout.retired_box(old_n.id.0)
        {
            rb
        } else {
            cur.prev_box_layout_written(old_n.taffy)
        };
        return MRect::new(b.x, b.y, b.w, b.h);
    }
    old_geom.local(old_nodes, oi)
}

impl CommitState {
    /// Returns `Some(new_local)` when `ni` (from `oi`) is an unpinned offscreen
    /// `DEFERRED_OFFSCREEN` row root whose `(x, y, h)` stayed bit-identical while only width
    /// changed; `materialize_row_in_place` lands the exact `Scene` frame when it enters view.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn deferred_offscreen_width_only_row(
        offscreen_run: Option<(usize, usize)>,
        ctx: &CleanCtx<'_>,
        prev_cursor: &mut Option<rune_layout::PrevBoxesCursor<'_>>,
        ni: usize,
        oi: usize,
        cached_new_local: Option<MRect>,
    ) -> Option<MRect> {
        let (rs, re) = offscreen_run?;
        if ni < rs || ni >= re {
            return None;
        }
        let (new_n, old_n) = (&ctx.nodes[ni], &ctx.tree.nodes[oi]);
        if ((new_n.flags.0 | old_n.flags.0) & types::NodeFlags::DEFERRED_OFFSCREEN) != 0
            || new_n.id != old_n.id
            || !ctx
                .nodes
                .get(ni + 1)
                .is_some_and(|c| c.parent() == Some(ni) && c.deferred_offscreen())
            || !ctx
                .tree
                .nodes
                .get(oi + 1)
                .is_some_and(|c| c.parent() == Some(oi) && c.deferred_offscreen())
        {
            return None;
        }
        let nl = cached_new_local.unwrap_or_else(|| ctx.new_geom.local(ctx.nodes, ni));
        let ol = old_local_non_deferred(
            ctx.old_geom,
            &ctx.tree.nodes,
            oi,
            old_n,
            ctx.old_has_retired,
            prev_cursor,
        );
        (nl.x.to_bits() == ol.x.to_bits()
            && nl.y.to_bits() == ol.y.to_bits()
            && nl.h.to_bits() == ol.h.to_bits())
        .then_some(nl)
    }

    /// Verifies a deferred width-only row root is not animating `prop::FRAME` and matches
    /// `(x, y, h)` in `Scene`; skips probing only when known `Present` and absent from sparse sets.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn deferred_row_frame_ok(
        &self,
        ctx: &CleanCtx<'_>,
        parent: Option<usize>,
        id: NodeId,
        local: MRect,
        clean_no_scene_probe: bool,
    ) -> bool {
        let matches = || {
            let rect = parent.map_or(local, |p| self.growth_scene_rect(ctx.nodes, p, local));
            !ctx.scene.store().is_animating(id, prop::FRAME)
                && ctx
                    .scene
                    .get(id, prop::FRAME)
                    .is_some_and(|r| r.x == rect.x && r.y == rect.y && r.h == rect.h)
        };
        if clean_no_scene_probe {
            debug_assert!(matches());
            true
        } else {
            matches()
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn node_clean_for_apply(
        ctx: &CleanCtx<'_>,
        prev_cursor: &mut Option<rune_layout::PrevBoxesCursor<'_>>,
        ni: usize,
        oi: usize,
        allow_width_diff: bool,
    ) -> bool {
        let (new_n, old_n) = (&ctx.nodes[ni], &ctx.tree.nodes[oi]);
        let (nf, of) = (new_n.flags.0, old_n.flags.0);
        if new_n.id != old_n.id
            || (((nf ^ of)
                & (types::NodeFlags::HIDDEN | types::NodeFlags::DEFERRED_OFFSCREEN))
                | (of & types::NodeFlags::GROUP_FADE))
                != 0
            || new_n.vis_flags.ride_trailing()
        {
            return false;
        }
        if !allow_width_diff && (nf & types::NodeFlags::DEFERRED_OFFSCREEN) == 0 {
            if ctx.same_layout_clean
                && new_n.taffy == old_n.taffy
                && (new_n.geom_flags.0 | old_n.geom_flags.0) == 0
            {
                if ctx.any_box_written && ctx.old_geom.layout.is_box_written(new_n.taffy) {
                    let old_rect = if let Some(cur) = prev_cursor.as_mut() {
                        let b = if ctx.old_has_retired
                            && let Some(rb) = ctx.old_geom.layout.retired_box(old_n.id.0)
                        {
                            rb
                        } else {
                            cur.prev_box_layout_written(new_n.taffy)
                        };
                        MRect::new(b.x, b.y, b.w, b.h)
                    } else {
                        ctx.old_geom.local(&ctx.tree.nodes, oi)
                    };
                    let nb = ctx.new_geom.layout.try_box_layout(new_n.taffy);
                    if MRect::new(nb.x, nb.y, nb.w, nb.h) != old_rect {
                        return false;
                    }
                } else {
                    debug_assert!(
                        ctx.new_geom.local(ctx.nodes, ni)
                            == ctx.old_geom.local(&ctx.tree.nodes, oi)
                    );
                }
            } else if ctx.new_geom.local(ctx.nodes, ni)
                != old_local_non_deferred(
                    ctx.old_geom,
                    &ctx.tree.nodes,
                    oi,
                    old_n,
                    ctx.old_has_retired,
                    prev_cursor,
                )
            {
                return false;
            }
        }
        // A deferred-offscreen row root may have deferred its width update in `Scene` while
        // offscreen; if its children wake up (even inside an ancestor `ReusedSpan` where this
        // row root is not a top-level `is_sib_root`), never skip it so `apply` lands its exact
        // `Scene` frame (`layout_instant = true`).
        if ctx.may_have_deferred
            && !allow_width_diff
            && (nf & types::NodeFlags::DEFERRED_OFFSCREEN) == 0
        {
            if ctx
                .tree
                .nodes
                .get(oi + 1)
                .is_some_and(|c| c.deferred_offscreen() && c.parent() == Some(oi))
                && !ctx
                    .nodes
                    .get(ni + 1)
                    .is_some_and(|c| c.deferred_offscreen() && c.parent() == Some(ni))
            {
                return false;
            }
        } else {
            debug_assert!(
                (nf & types::NodeFlags::DEFERRED_OFFSCREEN) != 0
                    || !ctx
                        .tree
                        .nodes
                        .get(oi + 1)
                        .is_some_and(|c| c.deferred_offscreen() && c.parent() == Some(oi))
                    || ctx
                        .nodes
                        .get(ni + 1)
                        .is_some_and(|c| c.deferred_offscreen() && c.parent() == Some(ni))
            );
        }
        let is_present = if ctx.assume_present {
            let ok = !ctx.probe_entering || !ctx.entering_ids.contains(&new_n.id);
            debug_assert_eq!(ctx.scene.phase(new_n.id) == Some(PresencePhase::Present), ok);
            ok
        } else {
            ctx.scene.phase(new_n.id) == Some(PresencePhase::Present)
        };
        is_present
            && (!ctx.any_animating || !ctx.scene.store().is_node_animating(new_n.id))
            && (!ctx.span_has_matched_or_loop
                || new_n
                    .cold
                    .get()
                    .is_none_or(|c| c.matched.is_none() && c.looping.is_none()))
            && (!ctx.has_live_rows || !ctx.live_rows.contains_key(&new_n.id))
            && !ctx.flying.contains(new_n.id)
            && (!ctx.has_retreating || !ctx.motion.has_retreating_shadows(new_n.id))
            && (!ctx.has_aspect_snap || !ctx.tree.aspect_snap.contains(&new_n.id))
            && (!ctx.span_has_reveal_text
                || new_n.text().is_none_or(|t| {
                    t.reveal < 0.0
                        || ctx.motion.reveal_caught_up_content(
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

    fn first_child_snaps_moved(&self, scene: &Scene, nodes: &[Node], new_geom: types::NodeGeom<'_>, i: usize) -> bool {
        let n = &nodes[i];
        if n.in_row() != RowLayout::Snaps
            || i == 0
            || n.parent() != Some(i - 1)
            || n.has_live_rect()
        {
            return false;
        }
        scene.get(n.id, prop::FRAME) != Some(self.growth_scene_rect(nodes, i - 1, new_geom.local(nodes, i)))
    }

    /// Fills `out` with maximal contiguous clean sub-runs inside reused memo slices that can
    /// skip `apply`'s per-node diff loop.
    #[cfg(any(test, feature = "test-helpers"))]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn clean_apply_spans(
        &self,
        tree: &types::TreeState,
        scene: &Scene,
        motion: &tracks::MotionState,
        live_rows: &HashMap<NodeId, row_reorder::LiveRow>,
        nodes: &[Node],
        new_geom: types::NodeGeom<'_>,
        reused: &[ReusedSpan],
        can_skip: bool,
        reorder_jump: impl Fn(usize) -> f32,
        out: &mut Vec<CleanApplySpan>,
    ) {
        let empty_entering = HashSet::default();
        let flying = super::super::apply::flying::FlyingIndex::new(&motion.flying);
        self.clean_apply_spans_with_summary(
            tree, scene, motion, &flying, live_rows, None, &empty_entering, false, 0, &[],
            nodes, tree.prev_geom(&self.layout), new_geom, reused, can_skip, reorder_jump, out,
        );
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn clean_apply_spans_with_summary(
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
        old_geom: types::NodeGeom<'_>,
        new_geom: types::NodeGeom<'_>,
        reused: &[ReusedSpan],
        can_skip: bool,
        reorder_jump: impl Fn(usize) -> f32,
        out: &mut Vec<CleanApplySpan>,
    ) {
        out.clear();
        if !can_skip || reused.is_empty() {
            return;
        }
        let input = CleanInput {
            tree, scene, motion, flying, live_rows, summary, entering_ids, assume_old_present,
            prev_present_len, eager_culls, nodes, old_geom, new_geom, reused,
            reorder_jump: &reorder_jump,
        };
        self.clean_apply_spans_inner(&input, out);
    }

    #[inline(never)]
    fn clean_apply_spans_inner(&self, input: &CleanInput<'_>, out: &mut Vec<CleanApplySpan>) {
        let (tree, scene, motion) = (input.tree, input.scene, input.motion);
        out.reserve(input.reused.len());
        let active_len = scene.store().active_len();
        let active = ActiveFlags {
            any_animating: active_len > 0,
            has_entering: !input.entering_ids.is_empty(),
            has_live_rows: !input.live_rows.is_empty(),
            has_retreating: !motion.retreating_shadows.is_empty(),
            has_flights: !input.flying.is_empty(),
            has_aspect_snap: !tree.aspect_snap.is_empty(),
        };
        // When the dynamic/animating sets are small relative to the tree and `tree.node_index`
        // describes `nodes` (`summary.is_some()`), hoist their sorted `new_idx` values once so
        // `for k in 1..span.len` skips per-node `is_node_animating` and map probes.
        let has_summary = input.summary.is_some();
        let sparse_limit = input.nodes.len() / 8;
        let dirty_count = active_len
            + input.live_rows.len()
            + motion.retreating_shadows.len()
            + tree.aspect_snap.len();
        let flags = SparseFlags {
            dirty: has_summary && dirty_count > 0 && dirty_count < sparse_limit,
            entering: has_summary
                && input.assume_old_present
                && active.has_entering
                && input.entering_ids.len() < sparse_limit,
            flying: has_summary && active.has_flights && motion.flying.len() < sparse_limit,
            any_animating: active.any_animating,
        };
        if flags.dirty || flags.entering || flags.flying {
            CLEAN_DIRTY_SCRATCH.with(|cell| {
                let mut sc = cell.borrow_mut();
                sc.populate(input, flags);
                self.clean_apply_spans_loop(input, sc.sets(flags), active, out);
                sc.reset();
            });
        } else {
            self.clean_apply_spans_loop(input, SparseSets::default(), active, out);
        }
    }

    #[inline(never)]
    fn clean_apply_spans_loop(
        &self,
        input: &CleanInput<'_>,
        sparse: SparseSets<'_>,
        active: ActiveFlags,
        out: &mut Vec<CleanApplySpan>,
    ) {
        let CleanInput {
            tree, scene, motion, flying, live_rows, summary, entering_ids, assume_old_present,
            prev_present_len, eager_culls, nodes, old_geom, new_geom, reused, reorder_jump,
        } = *input;
        let ActiveFlags {
            any_animating, has_entering, has_live_rows, has_retreating, has_flights, has_aspect_snap,
        } = active;
        let (sparse_dirty, sparse_entering, sparse_flying) = (sparse.dirty, sparse.entering, sparse.flying);
        let probe_dirty = sparse_dirty.is_none();
        let has_culls = !eager_culls.is_empty();
        let same_layout = std::ptr::eq(old_geom.layout, new_geom.layout);
        let old_boxes_clean = old_geom.layout.boxes_clean_since_apply();
        let old_any_box_written = old_boxes_clean && old_geom.layout.has_any_box_written();
        let same_layout_clean = same_layout && !new_geom.prev && old_boxes_clean;
        let old_has_retired = old_geom.prev && old_geom.layout.has_retired_boxes();
        let mut prev_cursor =
            (old_geom.prev && old_any_box_written).then(|| old_geom.layout.prev_boxes_cursor());
        let mut ctx = CleanCtx {
            tree,
            scene,
            motion,
            live_rows,
            entering_ids,
            flying,
            nodes,
            old_geom,
            new_geom,
            same_layout_clean,
            any_box_written: same_layout_clean && old_any_box_written,
            old_has_retired,
            may_have_deferred: has_culls
                || self.eager_scroll_cull.viewports().iter().any(|v| v.has_deferred),
            any_animating: probe_dirty && any_animating,
            has_live_rows: probe_dirty && has_live_rows,
            has_retreating: probe_dirty && has_retreating,
            has_aspect_snap: probe_dirty && has_aspect_snap,
            assume_present: false,
            probe_entering: false,
            span_has_matched_or_loop: false,
            span_has_reveal_text: false,
        };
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
            let (mut dirty_cur, span_dirty_slice) =
                sparse_slice_for_span(sparse_dirty, span.new_start, span_end);
            let use_ent = sparse_entering.filter(|_| span_assume_present);
            let (mut entering_cur, span_entering_slice) =
                sparse_slice_for_span(use_ent, span.new_start, span_end);
            let span_probe_entering = use_ent.is_none() && has_entering;
            ctx.assume_present = span_assume_present;
            ctx.probe_entering = span_probe_entering;
            ctx.span_has_matched_or_loop =
                summary.is_none_or(|s| s.has_any_in_matched_or_loop(span.new_start, span_end));
            ctx.span_has_reveal_text =
                summary.is_none_or(|s| s.has_any_in_reveal_text(span.new_start, span_end));
            let clean_no_scene_probe =
                span_assume_present && (!any_animating || !probe_dirty) && !span_probe_entering;
            let span_parent = r_new.parent();
            let old_span_parent = r_old.parent();
            let parent_top_clean = r_new.in_row() != RowLayout::Snaps
                || span_parent.is_none_or(|p| {
                    nodes.get(p + 1).is_none_or(|first_sib| {
                        first_sib.has_live_rect()
                            || scene.get(first_sib.id, prop::FRAME)
                                == Some(self.growth_scene_rect(nodes, p, new_geom.local(nodes, p + 1)))
                    })
                });
            let root_parent_same =
                span_parent.map(|p| nodes[p].id) == old_span_parent.map(|p| tree.nodes[p].id);
            let parent_replaced_view = !self.virtuals.is_empty()
                && span_parent
                    .filter(|&p| nodes[p].virtual_list())
                    .and_then(|p| self.virtuals.get(nodes[p].path.as_str()))
                    .is_some_and(crate::el::virtual_list::VirtualList::replaced_view);
            let span_sib_meta_ok = !parent_replaced_view && parent_top_clean && root_parent_same;
            #[cfg(debug_assertions)]
            let assert_sparse = |ni: usize| {
                let id = nodes[ni].id;
                if let Some(d) = sparse_dirty {
                    let expected = (any_animating && scene.store().is_node_animating(id))
                        || (has_live_rows && live_rows.contains_key(&id))
                        || (has_retreating && motion.has_retreating_shadows(id))
                        || (has_aspect_snap && tree.aspect_snap.contains(&id));
                    debug_assert_eq!(d.binary_search(&ni).is_ok(), expected);
                }
                if let Some(e) = sparse_entering
                    && span_assume_present
                {
                    debug_assert_eq!(e.binary_search(&ni).is_ok(), entering_ids.contains(&id));
                }
            };
            #[cfg(debug_assertions)]
            assert_sparse(span.new_start);
            let root_sparse_dirty = (!span_dirty_slice.is_empty()
                && cursor_hits(span_dirty_slice, &mut dirty_cur, span.new_start))
                || (!span_entering_slice.is_empty()
                    && cursor_hits(span_entering_slice, &mut entering_cur, span.new_start));
            let (root_deferred_width_only, root_resting) = if !root_sparse_dirty && span_sib_meta_ok
            {
                if has_culls
                    && offscreen_run
                        .is_none_or(|(rs, re)| span.new_start < rs || span.new_start >= re)
                {
                    offscreen_run = eager_culls
                        .iter()
                        .find_map(|c| c.unpinned_offscreen_run_at(nodes, span.new_start));
                }
                let r_local = new_geom.local(nodes, span.new_start);
                let deferred = Self::deferred_offscreen_width_only_row(
                    offscreen_run,
                    &ctx,
                    &mut prev_cursor,
                    span.new_start,
                    span.old_start,
                    Some(r_local),
                )
                .is_some();
                let resting = if deferred {
                    self.deferred_row_frame_ok(
                        &ctx,
                        span_parent,
                        r_new.id,
                        r_local,
                        clean_no_scene_probe,
                    )
                } else {
                    let scene_rect =
                        span_parent.map_or(r_local, |p| self.growth_scene_rect(nodes, p, r_local));
                    scene.is_resting_at(r_new.id, scene_rect)
                };
                (deferred, resting)
            } else {
                (false, false)
            };
            let root_clean = root_resting
                && Self::node_clean_for_apply(
                    &ctx,
                    &mut prev_cursor,
                    span.new_start,
                    span.old_start,
                    root_deferred_width_only,
                )
                && (self.virtuals.is_empty()
                    || !r_new.virtual_list()
                    || !self.virtuals.contains_key(r_new.path.as_str()))
                && (motion.stacks.is_empty() || reorder_jump(span.new_start) == 0.0);
            // While any matched flight is active, avoid skipping ancestors of a flying node so
            // `slid[parent] -> slid[child]` propagation in `apply` stays intact.
            if has_flights {
                if !root_clean {
                    continue;
                }
                let span_has_flying = match sparse_flying {
                    Some(f) => {
                        let lo = f.partition_point(|&i| i <= span.new_start);
                        let hit = lo < f.len() && f[lo] < span_end;
                        debug_assert_eq!(
                            hit,
                            (1..span.len).any(|k| flying.contains(nodes[span.new_start + k].id))
                        );
                        hit
                    }
                    None => (1..span.len).any(|k| flying.contains(nodes[span.new_start + k].id)),
                };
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
                #[cfg(debug_assertions)]
                assert_sparse(ni);
                let node_sparse_dirty = (!span_dirty_slice.is_empty()
                    && cursor_hits(span_dirty_slice, &mut dirty_cur, ni))
                    || (!span_entering_slice.is_empty()
                        && cursor_hits(span_entering_slice, &mut entering_cur, ni));
                let node_clean = if node_sparse_dirty {
                    false
                } else if nodes[ni].parent() == span_parent {
                    // Coalesced multi-sibling spans have additional top-level sibling roots sharing
                    // `span_parent`; validate them with the same resting/replaced_view root guards.
                    if span_sib_meta_ok && tree.nodes[oi].parent() == old_span_parent {
                        if has_culls && offscreen_run.is_none_or(|(rs, re)| ni < rs || ni >= re) {
                            offscreen_run = eager_culls
                                .iter()
                                .find_map(|c| c.unpinned_offscreen_run_at(nodes, ni));
                        }
                        let deferred_nl = Self::deferred_offscreen_width_only_row(
                            offscreen_run,
                            &ctx,
                            &mut prev_cursor,
                            ni,
                            oi,
                            None,
                        );
                        (self.virtuals.is_empty()
                            || !nodes[ni].virtual_list()
                            || !self.virtuals.contains_key(nodes[ni].path.as_str()))
                            && if let Some(nl) = deferred_nl {
                                self.deferred_row_frame_ok(
                                    &ctx,
                                    span_parent,
                                    nodes[ni].id,
                                    nl,
                                    clean_no_scene_probe,
                                )
                            } else {
                                let nl = new_geom.local(nodes, ni);
                                let sib_rect = span_parent
                                    .map_or(nl, |p| self.growth_scene_rect(nodes, p, nl));
                                scene.is_resting_at(nodes[ni].id, sib_rect)
                            }
                            && (motion.stacks.is_empty() || reorder_jump(ni) == 0.0)
                            && Self::node_clean_for_apply(
                                &ctx,
                                &mut prev_cursor,
                                ni,
                                oi,
                                deferred_nl.is_some(),
                            )
                    } else {
                        false
                    }
                } else {
                    Self::node_clean_for_apply(&ctx, &mut prev_cursor, ni, oi, false)
                };
                if node_clean {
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
                    if self.first_child_snaps_moved(scene, nodes, new_geom, ni) {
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
