//! Single settled vertical `virtual_rows` ownership resolution, paint-time
//! [`VirtualWindowCertificate`] construction, and `O(1)` live generation/offset verification for
//! GPU pose-only retained scrolling.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::{NodeId, Vec2, snap::grid};

#[doc(hidden)] pub mod auto_pose;

use super::{stick_bottom_blocks_pose_at, stick_bottom_eval_y};
use crate::el::virtual_list::VirtualList;

use crate::present::{
    ArmedPoseLayer, ClipProvenance, OpenRetainedCapture, POSE_MAX_RETAINED_INSTANCES,
    POSE_VIRTUAL_REBASE_LIMIT_PT, PaintedCoverage, PopulatedRange, PoseRejectReason, PresentRect,
    RetainedLayerId, RetainedLayerSpec, VirtualWindowCertificate,
};

/// Synthetic `RetainedLayerId` for an implicitly auto-armed vertical scrollport.
/// Uses bit 62 so it is non-zero and disjoint from user `RetainedLayerId`s and scroll bit 63.
#[inline]
#[doc(hidden)] pub fn auto_retained_layer_id(node_id: NodeId) -> RetainedLayerId {
    RetainedLayerId((node_id.0 & !(1u64 << 63)) | (1u64 << 62))
}
use crate::runtime::RuntimeCore;
use crate::runtime::commit::apply_scratch::VirtualScrollOwner;
use crate::runtime::scroll::touch::TouchScroll;

/// Guard margin (`1e-7` pt: `> 6,000` `f64` ULPs below `2^17` pt while `78,000x` smaller than the
/// `1/128` pt `2x`-DPI `1/64`-px snapping quantum) keeping `O(1)` observer boundaries fail-closed
/// against B-tree sum reassociation without rejecting the current resting offset.
const VISIBLE_BOUND_GUARD_PT: f64 = 1e-7;

/// Returns `true` when `h` on a non-viewport descendant attaches any layout, visibility,
/// intersection, caret, visually-subscribed `drawn_rect_into`, or scroll observer other than
/// `El::on_visible_rows`.
#[inline]
#[doc(hidden)] pub fn has_non_visible_rows_observer(h: &crate::el::Handlers) -> bool {
    h.on_intersection.is_some()
        || h.on_visible.is_some()
        || h.on_drawn_layout.is_some()
        || h.drawn_rect
            .as_ref()
            .is_some_and(|l| l.source.has_active_subscribers())
        || h.reveal_caret.is_some()
        || h.on_scroll_offset.is_some()
        || h.on_scroll_offset_tx.is_some()
        || h.on_at_bottom.is_some()
        || h.on_far_from_bottom.is_some()
        || h.on_near_top.is_some()
        || h.on_scroll_snap.is_some()
        || h.on_fully_visible_rows.is_some()
        || h.on_visible_rows_detail.is_some()
}

/// Returns `true` when `h` on a scroll viewport root attaches an observer that cannot be
/// certified via [`VirtualWindowCertificate`] threshold bounds or quiet `drawn_rect_into` updates.
#[inline]
#[doc(hidden)] pub fn has_blocking_viewport_root_observer(h: &crate::el::Handlers) -> bool {
    h.on_scroll_offset.is_some()
        || h.on_scroll_offset_tx.is_some()
        || h.on_visible_rows.is_some()
        || h.on_fully_visible_rows.is_some()
        || h.on_visible_rows_detail.is_some()
        || h.on_scroll_snap.is_some()
        || h.on_intersection.is_some()
        || h.on_visible.is_some()
        || h.on_drawn_layout.is_some()
        || h.drawn_rect
            .as_ref()
            .is_some_and(|l| l.source.has_active_subscribers())
        || h.reveal_caret.is_some()
}

/// Returns `true` when `cov` satisfies all non-transient static direct-pose invariants (allowing
/// `has_pose_blocking_descendants` only while a structurally eligible virtual list is mid-refill).
#[inline]
#[doc(hidden)] pub fn coverage_allows_refill_arm(cov: &PaintedCoverage, instance_count: usize) -> bool {
    instance_count > 0
        && instance_count <= POSE_MAX_RETAINED_INSTANCES
        && cov.enclosing_layer_depth == 0
        && !cov.has_inner_layers_or_effects
        && cov.clip_provenance == ClipProvenance::ProvenFixedRect
}

impl PaintRetainedVirtualWindowCoreExt for RuntimeCore {
    /// Normalizes a retained layer's `ScrollConfig` against the owning real scroll viewport:
    /// - Resolves `PopulatedRange::default()` (`0..0`) to `[0, st.max + viewport]` along active
    ///   scroll axes so consumers never have to guess document lengths.
    /// - Keeps a single vertical `virtual_rows` scrollport's `0..max_y` synchronized with live
    ///   `ScrollState::max + base_bounds.h` across `CommitKind::Remount` passes that do not
    ///   re-run `view()`, while actual `PoseOnly` admission remains bounded strictly by
    ///   `PaintedCoverage` and [`VirtualWindowCertificate`].
    fn effective_retained_scroll_spec(
        &self,
        viewport_idx: usize,
        root_node: NodeId,
        base_bounds: PresentRect,
        mut spec: RetainedLayerSpec,
    ) -> RetainedLayerSpec {
        let (Some(sc), Some(st), Some(node)) =
            (spec.scroll.as_mut(), self.scroll.scrolls.get(&root_node), self.tree.nodes.get(viewport_idx))
        else { return spec };
        if node.scroll.is_none() { return spec; }
        let is_default_pop = sc.populated == PopulatedRange::default();
        let is_single_vlist = matches!(self.structural_virtual_list_for_viewport(viewport_idx), Ok(Some(_)));
        let live_max_y = (st.max.max(0.0) + f64::from(base_bounds.h.max(0.0))) as f32;
        if is_default_pop {
            let max_x = if node.scroll_axes.x() { (st.x.max.max(0.0) + f64::from(base_bounds.w.max(0.0))) as f32 } else { 0.0 };
            sc.populated = PopulatedRange::new(0.0, max_x, 0.0, if node.scroll_axes.y() { live_max_y } else { 0.0 });
        } else if is_single_vlist && sc.populated.min_y <= 0.0 && sc.populated.max_x <= sc.populated.min_x {
            sc.populated = PopulatedRange::vertical(0.0, live_max_y);
        }
        spec
    }

    /// Predicts the exact drawn `(x, y)` scroll offset that `finish_node_paint` is about to bake
    /// for `node_index` during the current `build()` pass (before `st.drawn` / `st.drawn_x` have
    /// been overwritten from the previous frame).
    fn preview_scroll_offset_for_open(
        &self,
        node_index: usize,
        root_node: NodeId,
        scale: f32,
        spec: &RetainedLayerSpec,
    ) -> Vec2 {
        let Some(st) = self.scroll.scrolls.get(&root_node) else {
            return spec.scroll.map_or(Vec2::ZERO, |sc| sc.initial_offset);
        };
        let Some(node) = self.tree.nodes.get(node_index) else {
            return self.baked_scroll_offset_for_capture(root_node, spec);
        };
        if node.scroll.is_none() {
            return self.baked_scroll_offset_for_capture(root_node, spec);
        }
        let exact_f64 = st.offset + f64::from(st.slack.height());
        let (drawn_y, _) = st.drawn.draw(exact_f64, st.offset, st.pinned(), scale);
        let drawn_x = if node.scroll_axes.x() {
            grid(st.x.shift() as f32, scale)
        } else {
            0.0
        };
        Vec2::new(drawn_x, drawn_y as f32)
    }

    /// Checks structural ownership and 1D vertical indexed non-nested/non-pinned/non-rebased
    /// invariants for scroll viewport `viewport_idx`.
    ///
    /// Returns:
    /// - `Ok(None)` when `viewport_idx` owns zero virtual lists or `virtual_items`.
    /// - `Ok(Some((list_idx, v)))` when `viewport_idx` owns exactly one structurally eligible
    ///   vertical indexed `virtual_rows` list.
    /// - `Err(())` fail-closed when `viewport_idx` owns multiple, nested, 2D, horizontal, eager,
    ///   pinned-tail, rebased, sticky-header, focused, or selection-pinned virtual lists.
    fn structural_virtual_list_for_viewport(
        &self,
        viewport_idx: usize,
    ) -> Result<Option<(usize, &VirtualList)>, ()> {
        self.structural_virtual_list_for_viewport_at(viewport_idx, None)
    }

    /// Like [`Self::structural_virtual_list_for_viewport`], evaluating `stick_bottom` distance and
    /// offset bounds against `target_offset_y` when provided — or [`stick_bottom_eval_y`] when
    /// `sc.stick_bottom` is set (so Notch 1 UP's `WheelEase` target is evaluated before `st.offset`
    /// clears `st.max - AT_BOTTOM`, failing closed on `ends_at_end()` and non-finite targets).
    fn structural_virtual_list_for_viewport_at(
        &self,
        viewport_idx: usize,
        target_offset_y: Option<f32>,
    ) -> Result<Option<(usize, &VirtualList)>, ()> {
        let Some(scroll_node) = self.tree.nodes.get(viewport_idx) else { return Err(()) };
        if scroll_node.hidden() || self.subtree_exiting(viewport_idx) || scroll_node.virtual_list() || scroll_node.virtual_items() {
            return Err(());
        }
        let viewport_id = scroll_node.id;
        let Some(owner) = self.commit.virtual_scroll_owner(viewport_id) else { return Ok(None) };
        let VirtualScrollOwner::Single { list_id, ref list_path } = *owner else { return Err(()) };
        let Some(sc) = scroll_node.scroll else { return Err(()) };
        if scroll_node.scroll_axes != crate::el::ScrollAxes::Y || scroll_node.scroll_snap.is_some() { return Err(()); }
        let Some(st) = self.scroll.scrolls.get(&viewport_id) else { return Err(()) };
        let explicit_y = target_offset_y.map(f64::from);
        let eval_y = match explicit_y {
            Some(y) => y,
            None if sc.stick_bottom => {
                let Some(y) = stick_bottom_eval_y(st) else { return Err(()) };
                y
            }
            None => st.offset,
        };
        let live_held = if st.pinned() || st.laid().is_some() {
            st.held
        } else if let Some(p) = self.scene.presented(viewport_id) {
            self.bottom_offset(viewport_idx, p.rect.edges()[3])
                .is_some_and(|b| (eval_y - b).abs() < 0.5)
        } else {
            st.held
        };
        if st.pinned()
            || (sc.stick_bottom && stick_bottom_blocks_pose_at(st, explicit_y))
            || live_held
            || st.slack.height() != 0.0
            || st.laid().is_some()
            || st.glide().is_some()
            || st.coast() != 0.0
            || st.x.carried()
            || st.x.offset != 0.0
            || st.x.max != 0.0
            || !eval_y.is_finite()
            || !st.offset.is_finite()
            || !st.max.is_finite()
            || st.offset < -1e-3
            || st.offset > st.max + 1e-3
            || eval_y < -1e-3
            || eval_y > st.max + 1e-3
            || st.offset >= POSE_VIRTUAL_REBASE_LIMIT_PT
            || eval_y >= POSE_VIRTUAL_REBASE_LIMIT_PT
        {
            return Err(());
        }
        if matches!(
            self.pointer.touch_scroll(),
            Some(TouchScroll::Coasting { id, .. }) if id == viewport_id
        ) {
            return Err(());
        }

        let Some(&list_idx) = self.tree.node_index.get(&list_id) else { return Err(()) };
        if list_idx <= viewport_idx || !self.is_descendant_of(list_idx, viewport_idx) { return Err(()); }
        let mut anc = self.tree.nodes[list_idx].parent();
        while let Some(p) = anc {
            if p == viewport_idx { break; }
            let pn = &self.tree.nodes[p];
            if pn.scroll.is_some() || pn.virtual_list() || pn.virtual_items() { return Err(()); }
            anc = pn.parent();
        }
        if anc != Some(viewport_idx) { return Err(()); }

        let list_node = &self.tree.nodes[list_idx];
        let lp = list_path.as_ref();
        if list_node.id != list_id
            || list_node.path.as_str() != lp
            || list_node.hidden()
            || self.subtree_exiting(list_idx)
            || !list_node.virtual_list()
            || list_node.virtual_items()
            || list_node.scroll.is_some()
            || list_node.flow() != crate::el::Flow::Ltr
        {
            return Err(());
        }
        if let Some(h) = list_node.handlers.get()
            && has_non_visible_rows_observer(h)
        {
            return Err(());
        }

        let Some(v) = self.commit.virtuals.get(lp) else {
            return Err(());
        };
        if v.scroll_path != scroll_node.path.as_str()
            || !v.indexed
            || v.horizontal
            || v.nested
            || v.passed()
            || v.layout_origin != 0.0
            || f64::from(v.pad_start()) + v.before_f64 >= 16_777_216.0
            // Out-of-window `pinned_headers` are admitted when bounded and mounted as Clamped|Pushed.
            || !self.virtual_pinned_headers_pose_ok(viewport_idx, list_idx, lp, st, v, eval_y, explicit_y.is_some() || (eval_y - st.offset).abs() > 1e-6)
            || v.focused_row.is_some()
            || !v.selection.pins.rows().is_empty()
            || !v.selection.pins.texts().is_empty()
            || v.reveal_selected.is_some()
        {
            return Err(());
        }
        if self
            .kbd
            .focus
            .path()
            .is_some_and(|f| f == lp || f.strip_prefix(lp).is_some_and(|r| r.starts_with('/')))
        {
            return Err(());
        }
        if (!self.commit.virtual_inputs.is_empty()
            && self
                .commit
                .virtual_inputs
                .keys()
                .any(|k| k == lp || k.strip_prefix(lp).is_some_and(|r| r.starts_with('/'))))
            || self
                .commit
                .virtual_focus
                .as_deref()
                .is_some_and(|vf| vf.path == lp || vf.path.strip_prefix(lp).is_some_and(|r| r.starts_with('/')))
        {
            return Err(());
        }
        Ok(Some((list_idx, v)))
    }

    /// Returns `true` when any row recorded in `v.entering` is still mid-entrance or awaiting
    /// initial zero-height growth rather than already landed in `Phase::Present`.
    fn has_unsettled_entering_rows(&self, list_path: &str, v: &VirtualList) -> bool {
        if v.entering.is_empty() {
            return false;
        }
        for key in &v.entering {
            let row_path = crate::runtime::commit::path::node_path(list_path, Some(key), 0);
            let Some(&id) = self.tree.path_ids.get(row_path.as_str()) else {
                continue;
            };
            if self.scene.phase(id) != Some(rune_motion::Phase::Present)
                || self
                    .motion
                    .grows
                    .get(&id)
                    .is_some_and(|g| g.moving() || (g.h <= 1e-4 && g.target > 1e-4))
            {
                return true;
            }
        }
        false
    }

    /// Checks full structural AND settled/idle-fill/idle-growth eligibility for scroll viewport
    /// `viewport_idx` (excluding per-offset `needs_window` / `viewport_uncovered` checks so offset
    /// crossings classify cleanly as [`PoseRejectReason::OutsidePaintedCoverage`]).
    fn eligible_virtual_list_for_viewport(
        &self,
        viewport_idx: usize,
    ) -> Result<Option<(usize, &VirtualList)>, ()> {
        let Some((list_idx, v)) = self.structural_virtual_list_for_viewport(viewport_idx)? else {
            return Ok(None);
        };
        let list_path = self.tree.nodes[list_idx].path.as_str();
        if (self.commit.virtual_fill.is_active()
            && ((!v.indexed && self.virtual_window_changed())
                || (!v.has_deferred_overscan_fill() && self.wants_window(list_path, v))))
            || v.has_stale_extents()
            || v.is_restored_pending()
            || self.has_unsettled_entering_rows(list_path, v)
            || v.mounted.is_none()
        {
            return Err(());
        }
        let rows = v.row_count();
        let cur = v.mounted_row_range();
        if rows == 0
            || cur.start >= cur.end
            || cur.end > rows
            || !v.viewport.is_finite()
            || v.viewport <= 0.0
            || !v.top.is_finite()
            || v.top < 0.0
            || !v.pad_top.is_finite()
            || v.pad_top < 0.0
        {
            return Err(());
        }
        let list_node = &self.tree.nodes[list_idx];
        if let Some(stack) = self.motion.stacks.get(&list_node.id)
            && (stack.moving
                || stack.growing
                || !stack.closing.is_empty()
                || !stack.pending_heights.is_empty()
                || stack.width_hold != crate::runtime::types::WidthHold::Off
                || stack.handoff.row().is_some()
                || !stack.runs.is_empty())
        {
            return Err(());
        }
        if crate::runtime::virtual_list::enclosing_growth::has_unsettled_enclosing_growth_for_cert(
            &self.tree.nodes,
            self.geom(),
            list_idx,
            viewport_idx,
            &self.motion,
        ) {
            return Err(());
        }
        if list_node
            .handlers
            .get()
            .is_some_and(|h| h.on_visible_rows.is_some())
        {
            let lp = &list_node.path;
            if v.reported_visible.is_none()
                || self
                    .frame
                    .queue
                    .iter()
                    .any(|a| matches!(a, crate::runtime::Action::VisibleRows(p, _) if p == lp))
            {
                return Err(());
            }
        }
        Ok(Some((list_idx, v)))
    }

    /// Builds and self-verifies a [`VirtualWindowCertificate`] at capture close when `cap` is a
    /// scroll viewport owning a single settled vertical indexed `virtual_rows` list.
    ///
    /// Fail-closed: if `cap` owns any virtual list or `virtual_items` container that fails any
    /// structural, settlement, coverage, or remount-boundary invariant at `base_scroll_offset`,
    /// sets `painted_coverage.has_pose_blocking_descendants = true` and returns `None`.
    fn build_virtual_window_certificate(
        &self,
        cap: &OpenRetainedCapture,
        base_scroll_offset: Vec2,
        painted_coverage: &mut PaintedCoverage,
    ) -> Option<VirtualWindowCertificate> {
        macro_rules! block_cert {
            () => {{
                painted_coverage.has_pose_blocking_descendants = true;
                return None;
            }};
        }
        let (list_idx, v) = match self.eligible_virtual_list_for_viewport(cap.node_index) {
            Ok(None) => return None,
            Ok(Some(pair)) => pair,
            Err(()) => block_cert!(),
        };
        let Some(st) = self.scroll.scrolls.get(&cap.root_node) else { block_cert!() };
        let (arm_list_offset, arm_pinned) = v.at(st.offset, st.pinned());
        let (baked_list_offset, _) = v.at(f64::from(base_scroll_offset.y), false);
        let deferred_fill = v.has_deferred_overscan_fill();
        if arm_pinned
            || v.viewport_uncovered(arm_list_offset, false)
            || v.viewport_uncovered(baked_list_offset, false)
            || (!deferred_fill
                && (v.needs_mounted_window(arm_list_offset, false)
                    || v.needs_mounted_window(baked_list_offset, false)))
        {
            block_cert!();
        }

        let (rows, logical_rows, cur, pad, vp, max_list_offset) = (
            v.row_count(),
            v.logical_row_count(),
            v.mounted_row_range(),
            v.pad_start_f64(),
            f64::from(v.viewport),
            v.camera_max_offset(),
        );
        let has_vis_obs = self.tree.nodes[list_idx].handlers.get().is_some_and(|h| h.on_visible_rows.is_some());
        // `observed_visible_*` compares row indices against `0..total_rows`, whereas `virtual_grid`
        // reports item ranges (`0..keys.len()`); fail closed only when a grid attaches `on_visible_rows`.
        if has_vis_obs && v.is_grid() { block_cert!(); }

        let (obs_start, obs_end, vis_off_min, vis_off_max_excl, vis_bot_min_excl, vis_bot_max_incl) =
            if has_vis_obs {
                let Some(reported) = v.reported_visible.as_ref() else { block_cert!() };
                if v.visible_range(arm_list_offset, false) != *reported
                    || v.visible_range(baked_list_offset, false) != *reported
                {
                    block_cert!();
                }
                let (s, e) = (reported.start, reported.end);
                let (arm_cl, baked_cl) = (arm_list_offset.clamp(0.0, max_list_offset), baked_list_offset.clamp(0.0, max_list_offset));
                let (min_cl, max_cl) = (arm_cl.min(baked_cl), arm_cl.max(baked_cl));
                let off_min = if s > 0 { (pad + v.row_end(s) + VISIBLE_BOUND_GUARD_PT).min(min_cl) } else { f64::NEG_INFINITY };
                let off_max_excl = if s < rows {
                    let lim = pad + v.row_end(s + 1) - VISIBLE_BOUND_GUARD_PT;
                    if max_cl < lim { lim } else { block_cert!() }
                } else { f64::INFINITY };
                let bot_min_excl = if e > s {
                    let lim = pad + v.prefix(e - 1) + VISIBLE_BOUND_GUARD_PT;
                    if min_cl + vp > lim { lim } else { block_cert!() }
                } else { f64::NEG_INFINITY };
                let bot_max_incl = if e < logical_rows { (pad + v.prefix(e) - VISIBLE_BOUND_GUARD_PT).max(max_cl + vp) } else { f64::INFINITY };
                (s, e, off_min, off_max_excl, bot_min_excl, bot_max_incl)
            } else {
                (0, 0, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY)
            };

        if painted_coverage.has_pose_blocking_descendants {
            return None;
        }
        let tb = painted_coverage.threshold_bounds;

        let Some((pinned_headers, pinned_headers_len)) = super::stationary::pack_pinned_headers(v.pinned_headers.as_slice()) else { block_cert!() };
        let mounted_row_bounds: std::sync::Arc<[(f64, f64)]> = (cur.start..cur.end).map(|r| (pad + v.prefix(r), pad + v.row_end(r + 1))).collect();
        let win_vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        let subtree_digest = self.scrollport_scoped_digest(cap.node_index, list_idx);
        let cert = VirtualWindowCertificate {
            owner_node: cap.root_node,
            list_node: self.tree.nodes[list_idx].id,
            commit_gen: self.commit.commit_gen(),
            nodes_gen: subtree_digest,
            keys_gen: v.keys_gen(),
            layout_gen: v.layout_gen(),
            extents_gen: v.extents_gen(),
            total_rows: logical_rows,
            mounted_start: cur.start,
            mounted_end: cur.end,
            content_origin: cap.base_bounds.origin(),
            viewport: win_vp,
            dpi_scale: cap.dpi_scale,
            list_top_pt: v.top,
            list_pad_top_pt: pad,
            list_viewport_pt: vp,
            scroll_max_y_pt: st.max,
            max_list_offset_pt: max_list_offset,
            edge_pt: if deferred_fill { 0.0 } else { vp * f64::from(v.edge_vp()) },
            mounted_start_end_pt: pad + v.row_end(cur.start),
            mounted_end_start_pt: pad + v.prefix(cur.end),
            painted_interval: painted_coverage.painted_interval,
            has_visible_rows_observer: has_vis_obs,
            observed_visible_start: obs_start,
            observed_visible_end: obs_end,
            visible_offset_min_pt: vis_off_min,
            visible_offset_max_excl_pt: vis_off_max_excl,
            visible_bottom_min_excl_pt: vis_bot_min_excl,
            visible_bottom_max_incl_pt: vis_bot_max_incl,
            offset_min_pt: tb.min_pt,
            offset_max_pt: tb.max_pt,
            offset_min_inclusive: tb.min_inclusive,
            offset_max_inclusive: tb.max_inclusive,
            mounted_row_bounds,
            pinned_headers_len,
            pinned_headers,
        };

        let vp_size = cap.base_bounds.size();
        if !cert.validate_static(cap.root_node, win_vp, cap.dpi_scale)
            || !cert.admits_scroll_offset(st.x.offset, st.offset, vp_size)
            || !cert.admits_visual_scroll_offset(
                f64::from(base_scroll_offset.x),
                f64::from(base_scroll_offset.y),
                vp_size,
            )
        {
            painted_coverage.has_pose_blocking_descendants = true;
            return None;
        }
        Some(cert)
    }

    /// `O(1)` live verification of an [`ArmedPoseLayer`]'s [`VirtualWindowCertificate`] and
    /// arm-time logical `f64` [`crate::present::ScrollThresholdBounds`] against current runtime
    /// generations, observer report states, virtual-list state, and candidate `f64` + snapped
    /// scroll offsets.
    #[cold]
    #[inline(never)]
    fn verify_armed_virtual_window_live_inner(
        &self,
        armed: &ArmedPoseLayer,
        candidate_scroll: Option<(f64, f64)>,
        allow_visible_slide: bool,
    ) -> Result<(), PoseRejectReason> {
        let (sx, sy) = candidate_scroll.unwrap_or_else(|| {
            self.scroll
                .scrolls
                .get(&armed.root_node)
                .map_or((0.0, 0.0), |s| (s.x.offset, s.offset))
        });
        if let Some(&vi) = self.tree.node_index.get(&armed.root_node)
            && self.tree.nodes[vi].scroll.is_some()
        {
            let Some(st) = self.scroll.scrolls.get(&armed.root_node) else { return Err(PoseRejectReason::GenerationMismatch) };
            if st.laid().is_some() || st.slack.height() != 0.0 || st.slack.moving() { return Err(PoseRejectReason::UnsupportedSubtree); }
            let tb = &armed.painted_coverage.threshold_bounds;
            if st.max.to_bits() != tb.scroll_max_y_pt.to_bits() { return Err(PoseRejectReason::GenerationMismatch); }
            if !tb.admits(sy) || st.pinned() { return Err(PoseRejectReason::OutsidePaintedCoverage); }
            if !self.verify_viewport_observers_reported_at(vi, st, sy.clamp(0.0, st.max)) { return Err(PoseRejectReason::UnsupportedSubtree); }
        }
        let Some(cert) = &armed.virtual_window else {
            return if self.commit.virtual_scroll_owner(armed.root_node).is_some() { Err(PoseRejectReason::UnsupportedSubtree) } else { Ok(()) };
        };
        let Some(&vi) = self.tree.node_index.get(&armed.root_node) else { return Err(PoseRejectReason::GenerationMismatch) };
        let Some(&list_idx) = self.tree.node_index.get(&cert.list_node) else { return Err(PoseRejectReason::GenerationMismatch) };
        let vp_node = &self.tree.nodes[vi];
        let list_node = &self.tree.nodes[list_idx];
        let live_digest = self.scrollport_scoped_digest(vi, list_idx);
        let vpt = self.node_target(vi);
        let target_w = (vpt[2] - vpt[0]).max(0.0);
        let target_h = (vpt[3] - vpt[1]).max(0.0);
        let drawn_ok = self.paint.drawn.get(vi).is_some_and(|d| {
            (d[0] - armed.base_bounds.x).abs() <= 0.5
                && (d[1] - armed.base_bounds.y).abs() <= 0.5
                && (d[2] - armed.base_bounds.w).abs() <= 0.5
                && (d[3] - armed.base_bounds.h).abs() <= 0.5
        });
        if vp_node.id != cert.owner_node
            || list_node.id != cert.list_node
            || live_digest != cert.nodes_gen
            || (target_w - armed.base_bounds.w).abs() > 0.5
            || (target_h - armed.base_bounds.h).abs() > 0.5
            || !drawn_ok
        {
            return Err(PoseRejectReason::GenerationMismatch);
        }
        let lp = list_node.path.as_str();
        let Some(v) = self.commit.virtuals.get(lp) else {
            return Err(PoseRejectReason::GenerationMismatch);
        };
        let live_scroll_max = self
            .scroll
            .scrolls
            .get(&armed.root_node)
            .map(|st| st.max.to_bits());
        if v.keys_gen() != cert.keys_gen
            || v.layout_gen() != cert.layout_gen
            || v.extents_gen() != cert.extents_gen
            || v.logical_row_count() != cert.total_rows
            || v.mounted_row_range() != (cert.mounted_start..cert.mounted_end)
            || v.pinned_headers.as_slice() != cert.pinned_headers()
            || v.top.to_bits() != cert.list_top_pt.to_bits()
            || f64::from(v.viewport).to_bits() != cert.list_viewport_pt.to_bits()
            || v.pad_start_f64().to_bits() != cert.list_pad_top_pt.to_bits()
            || v.camera_max_offset().to_bits() != cert.max_list_offset_pt.to_bits()
            || (if v.has_deferred_overscan_fill() { 0.0 } else { f64::from(v.viewport) * f64::from(v.edge_vp()) }).to_bits() != cert.edge_pt.to_bits()
            || live_scroll_max != Some(cert.scroll_max_y_pt.to_bits())
        {
            return Err(PoseRejectReason::GenerationMismatch);
        }
        if cert.has_visible_rows_observer
            && v.reported_visible.as_ref()
                != Some(&(cert.observed_visible_start..cert.observed_visible_end))
        {
            return Err(PoseRejectReason::GenerationMismatch);
        }
        let win_vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        if !cert.validate_static(armed.root_node, win_vp, self.env.scale) {
            return Err(PoseRejectReason::ViewportOrDpiChanged);
        }

        let vp_size = armed.base_bounds.size();
        let snapped_x = f64::from(grid(sx as f32, armed.dpi_scale));
        let snapped_y = f64::from(grid(sy as f32, armed.dpi_scale));
        if !cert.admits_scroll_offset_with_slide(sx, sy, vp_size, allow_visible_slide)
            || !cert.admits_visual_scroll_offset_with_slide(
                snapped_x,
                snapped_y,
                vp_size,
                allow_visible_slide,
            )
        {
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }
        let sy_cl = sy.clamp(0.0, cert.scroll_max_y_pt);
        let lo = cert.list_offset_at(sy_cl);
        if allow_visible_slide
            && cert.has_visible_rows_observer
            && (!cert.preserves_visible_range_at(lo)
                || !cert.preserves_visible_range_at(
                    cert.list_offset_at(snapped_y.clamp(0.0, cert.scroll_max_y_pt)),
                ))
        {
            let snap_cl = snapped_y.clamp(0.0, cert.scroll_max_y_pt);
            let Some((s, e)) = cert.visible_range_at(sy_cl) else {
                return Err(PoseRejectReason::OutsidePaintedCoverage);
            };
            if !cert.can_slide_visible_range_at(sy_cl)
                || cert.visible_range_at(snap_cl) != Some((s, e))
                || v.visible_range(lo, false) != (s..e)
                || !list_node
                    .handlers
                    .get()
                    .is_some_and(|h| h.on_visible_rows.is_some())
            {
                return Err(PoseRejectReason::OutsidePaintedCoverage);
            }
        }

        if !matches!(self.eligible_virtual_list_for_viewport(vi), Ok(Some((idx, _))) if idx == list_idx)
        {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }

        #[cfg(debug_assertions)]
        {
            let (lo, lp) = v.at(sy_cl, false);
            debug_assert!(
                !lp
                    && (v.has_deferred_overscan_fill() || !v.needs_mounted_window(lo, false))
                    && !v.viewport_uncovered(lo, false),
                "VirtualWindowCertificate admitted unsafe list_offset={lo} at sy={sy}"
            );
            if cert.has_visible_rows_observer && !allow_visible_slide {
                debug_assert_eq!(
                    v.visible_range(lo, false),
                    cert.observed_visible_start..cert.observed_visible_end,
                    "VirtualWindowCertificate admitted changed visible_range at sy={sy}"
                );
            }
        }
        Ok(())
    }

    /// Returns `true` when `AnimSource::VIRTUAL_FILL` is solely due to the armed scrollport's
    /// own deferred offscreen overscan hydration (no `virtual_items` and no other virtual list
    /// waiting for a fill frame), allowing active in-certificate `PoseOnly` scrolling to continue
    /// until the viewport approaches its mounted boundary or scroll stops.
    fn armed_scrollport_sole_virtual_fill(&self) -> bool {
        if !self.commit.virtual_items.is_empty() {
            return false;
        }
        let Some(cert) = self
            .paint
            .present
            .as_deref()
            .and_then(|b| b.armed_pose_layer())
            .and_then(|a| a.virtual_window.as_ref())
        else {
            return false;
        };
        let Some(&list_idx) = self.tree.node_index.get(&cert.list_node) else {
            return false;
        };
        let armed_path = self.tree.nodes[list_idx].path.as_str();
        let Some(armed_v) = self.commit.virtuals.get(armed_path) else {
            return false;
        };
        if !armed_v.indexed || !armed_v.has_deferred_overscan_fill() {
            return false;
        }
        self.commit.virtuals.iter().all(|(path, v)| {
            path == armed_path || !v.indexed || !self.wants_window(path, v)
        })
    }

    /// Returns `true` when an armed `PoseOnly` layer has already presented its latest pose with
    /// zero pending scroll/motion/commit/input/wake work, so an untouched coasting display tick
    /// can skip without disarming `PoseOnly` or triggering a redundant full `PaintKeep` redraw.
    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn armed_pose_idle_unchanged_impl(&self) -> bool {
        let Some(bridge) = self.paint.present.as_deref() else { return false };
        if bridge.armed_pose_layer().is_none()
            || bridge.has_pending_pose_wheel()
            || bridge.has_uncomposited_frame()
            || bridge.is_animating()
            || bridge.wants_lazy_pose_arm()
        {
            return false;
        }
        let now = self.now_clock();
        !self.animating
            && !self.needs_commit()
            && !self.stale()
            && !self.has_pending_input()
            && !self.keys_queued()
            && !self.drag_ends_pending()
            && !self.live_pending()
            && !self.any_wheel_ease_active()
            && !self.touch_coast_animating()
            && !self.has_active_scroll_coast()
            && !self.has_pending_frame_captures()
            && !self.has_pending_subtree_captures()
            && !self.has_pending_after_presented()
            && self.host.window_frame.is_none()
            && self.host.window_opacity.is_none()
            && self.frame.next_wake_deadline(self.clock).is_none_or(|due| due > now)
            && self.non_frame_poll_wake_deadline().is_none_or(|due| due > now)
            && self.motion.loop_wake().is_none_or(|w| w.0 > now)
            && !self.edit.caret_blink.is_pulsing()
            && (self.paint.caret_offloaded() || self.edit.caret_blink.due().is_none_or(|(_, due)| due > now))
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedVirtualWindowCoreExt {
    fn effective_retained_scroll_spec(&self, viewport_idx: usize, root_node: NodeId, base_bounds: PresentRect, spec: RetainedLayerSpec) -> RetainedLayerSpec;
    fn preview_scroll_offset_for_open(&self, node_index: usize, root_node: NodeId, scale: f32, spec: &RetainedLayerSpec) -> Vec2;
    fn structural_virtual_list_for_viewport(&self, viewport_idx: usize) -> Result<Option<(usize, &VirtualList)>, ()>;
    fn structural_virtual_list_for_viewport_at(&self, viewport_idx: usize, target_offset_y: Option<f32>) -> Result<Option<(usize, &VirtualList)>, ()>;
    fn has_unsettled_entering_rows(&self, list_path: &str, v: &VirtualList) -> bool;
    fn eligible_virtual_list_for_viewport(&self, viewport_idx: usize) -> Result<Option<(usize, &VirtualList)>, ()>;
    fn build_virtual_window_certificate(&self, cap: &OpenRetainedCapture, base_scroll_offset: Vec2, painted_coverage: &mut PaintedCoverage) -> Option<VirtualWindowCertificate>;
    fn verify_armed_virtual_window_live_inner(&self, armed: &ArmedPoseLayer, candidate_scroll: Option<(f64, f64)>, allow_visible_slide: bool) -> Result<(), PoseRejectReason>;
    fn armed_scrollport_sole_virtual_fill(&self) -> bool;
    fn armed_pose_idle_unchanged_impl(&self) -> bool;
}
