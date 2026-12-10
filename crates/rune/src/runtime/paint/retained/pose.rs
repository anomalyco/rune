//! Painted-coverage capture, wheel-to-pose routing (strictly after owner/axis/phase/scroll-chain
//! resolution), and zero-rebuild pose-only stepping for [`crate::present::PresentBridge`].

use rune_motion::{NodeId, Vec2};
use rune_paint::{Instance, Kind};

use crate::present::{
    ClipProvenance, OpenRetainedCapture, PaintedCoverage, PopulatedRange, PosePlan,
    PoseRejectReason, PoseTelemetry, PresentRect, PropertyUpdate, slice_has_layers_or_effects,
};
use crate::runtime::RuntimeCore;

/// Tolerance (logical points) when intersecting captured `cull_rect_px` against `PopulatedRange`.
const CULL_LOCAL_EPS_PT: f32 = 1e-2;

impl RuntimeCore {
    /// Computes expanded device-pixel cull bounds covering either the scrollable `PopulatedRange`
    /// around `base_bounds` or open `NO_CLIP` (so off-screen drawers capture cleanly).
    pub(super) fn compute_capture_cull_px(
        spec: &crate::present::RetainedLayerSpec,
        base_bounds: PresentRect,
        baked_offset: Vec2,
        scale: f32,
    ) -> [f32; 4] {
        let Some(sc) = spec.scroll else {
            return rune_paint::NO_CLIP;
        };
        let ox = base_bounds.x - baked_offset.x;
        let oy = base_bounds.y - baked_offset.y;
        let margin = 64.0 * scale;
        [
            (ox + sc.populated.min_x) * scale - margin,
            (oy + sc.populated.min_y) * scale - margin,
            (ox + sc.populated.max_x.max(sc.populated.min_x + base_bounds.w)) * scale + margin,
            (oy + sc.populated.max_y.max(sc.populated.min_y + base_bounds.h)) * scale + margin,
        ]
    }

    /// Computes exact [`PaintedCoverage`] for a freshly captured retained slice `drained`,
    /// narrowing the painted interval strictly away from any descendant node culled during paint
    /// (`!self.paint.seen[j]`) so mounted-but-culled rows are never treated as painted coverage.
    pub(super) fn compute_painted_coverage(
        &self,
        cap: &OpenRetainedCapture,
        base_scroll_offset: Vec2,
        drained: &[Instance],
    ) -> PaintedCoverage {
        let s = cap.dpi_scale;
        let has_inner_layers_or_effects = slice_has_layers_or_effects(drained);
        let mut clip_provenance = ClipProvenance::ProvenFixedRect;

        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        for inst in drained {
            if matches!(inst.kind(), Some(Kind::LayerEnd)) {
                continue;
            }
            if inst.fade != [0; 4] {
                clip_provenance = ClipProvenance::AmbiguousOuterClip;
            }
            let x0 = inst.rect[0] / s - cap.base_bounds.x + base_scroll_offset.x;
            let y0 = inst.rect[1] / s - cap.base_bounds.y + base_scroll_offset.y;
            let x1 = (inst.rect[0] + inst.rect[2]) / s - cap.base_bounds.x + base_scroll_offset.x;
            let y1 = (inst.rect[1] + inst.rect[3]) / s - cap.base_bounds.y + base_scroll_offset.y;
            if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                min_x = min_x.min(x0);
                min_y = min_y.min(y0);
                max_x = max_x.max(x1);
                max_y = max_y.max(y1);
            }
        }

        let painted_bounds = if min_x <= max_x && min_y <= max_y {
            PresentRect::from_edges(min_x, min_y, max_x, max_y)
        } else {
            PresentRect::ZERO
        };

        let mut interval = if let Some(sc) = cap.spec.scroll {
            let mut pop = sc.populated;
            // Intersect with the capture cull bounds converted to content-local coordinates so
            // rows outside `cull_rect_px` can never be claimed as painted.
            if cap.cull_rect_px[0].abs() < 1e6 {
                let cx0 = cap.cull_rect_px[0] / s - cap.base_bounds.x + base_scroll_offset.x;
                pop.min_x = pop.min_x.max(cx0 - CULL_LOCAL_EPS_PT);
            }
            if cap.cull_rect_px[1].abs() < 1e6 {
                let cy0 = cap.cull_rect_px[1] / s - cap.base_bounds.y + base_scroll_offset.y;
                pop.min_y = pop.min_y.max(cy0 - CULL_LOCAL_EPS_PT);
            }
            if cap.cull_rect_px[2].abs() < 1e6 {
                let cx1 = cap.cull_rect_px[2] / s - cap.base_bounds.x + base_scroll_offset.x;
                pop.max_x = pop.max_x.min(cx1 + CULL_LOCAL_EPS_PT);
            }
            if cap.cull_rect_px[3].abs() < 1e6 {
                let cy1 = cap.cull_rect_px[3] / s - cap.base_bounds.y + base_scroll_offset.y;
                pop.max_y = pop.max_y.min(cy1 + CULL_LOCAL_EPS_PT);
            }
            PopulatedRange::new(pop.min_x, pop.max_x, pop.min_y, pop.max_y)
        } else {
            PopulatedRange::new(
                painted_bounds.x,
                painted_bounds.right(),
                painted_bounds.y,
                painted_bounds.bottom(),
            )
        };

        // Check every descendant node for paint culling (`!seen[j]`); narrow the painted interval
        // strictly away from any culled non-empty descendant so scrolling never reveals blank rows.
        let mut culled_any = false;
        let vis_top = base_scroll_offset.y;
        let vis_bottom = base_scroll_offset.y + cap.base_bounds.h;
        let vis_left = base_scroll_offset.x;
        let vis_right = base_scroll_offset.x + cap.base_bounds.w;
        let n_nodes = self.tree.nodes.len();
        for j in (cap.node_index + 1)..n_nodes {
            if !self.is_descendant_of(j, cap.node_index) {
                break;
            }
            if self.paint.seen.get(j).copied().unwrap_or(false) {
                continue;
            }
            let Some(&d) = self.paint.drawn.get(j) else {
                continue;
            };
            if d[2] <= 0.0 || d[3] <= 0.0 {
                continue;
            }
            culled_any = true;
            let lx0 = d[0] - cap.base_bounds.x + base_scroll_offset.x;
            let ly0 = d[1] - cap.base_bounds.y + base_scroll_offset.y;
            let lx1 = lx0 + d[2];
            let ly1 = ly0 + d[3];
            if ly0 >= vis_top && ly0 < interval.max_y {
                interval.max_y = ly0.max(interval.min_y);
            } else if ly1 <= vis_bottom && ly1 > interval.min_y {
                interval.min_y = ly1.min(interval.max_y);
            }
            if lx0 >= vis_left && lx0 < interval.max_x {
                interval.max_x = lx0.max(interval.min_x);
            } else if lx1 <= vis_right && lx1 > interval.min_x {
                interval.min_x = lx1.min(interval.max_x);
            }
        }

        PaintedCoverage {
            painted_interval: PopulatedRange::new(
                interval.min_x,
                interval.max_x,
                interval.min_y,
                interval.max_y,
            ),
            painted_bounds,
            culled_any,
            enclosing_layer_depth: cap.layer_depth,
            has_inner_layers_or_effects,
            has_pose_blocking_descendants: cap.has_pose_blocking_descendants,
            clip_provenance,
        }
    }

    /// Returns the baked scroll offset at capture time for node `root_node`: if `root_node` is a
    /// real scroll viewport, uses its live `ScrollState` offset baked into `drained`; otherwise
    /// uses `spec.scroll.initial_offset` (or `Vec2::ZERO`).
    #[inline]
    pub(super) fn baked_scroll_offset_for_capture(
        &self,
        root_node: NodeId,
        spec: &crate::present::RetainedLayerSpec,
    ) -> Vec2 {
        if let Some(st) = self.scroll.scrolls.get(&root_node) {
            // Match the exact drawn scroll pose baked into child instances in `finish.rs:358-389`.
            let y = match st.drawn {
                crate::runtime::PixelHold::Unseen => st.offset as f32,
                _ => st.drawn.y() as f32,
            };
            let x = if st.drawn_x != 0.0 || st.x.offset == 0.0 {
                st.drawn_x
            } else {
                st.x.offset as f32
            };
            Vec2::new(x, y)
        } else {
            spec.scroll.map_or(Vec2::ZERO, |sc| sc.initial_offset)
        }
    }

    /// Routes a resolved wheel scroll on viewport `viewport_id` into the armed retained pose fast
    /// path strictly AFTER owner, axis, phase, modifier, cancellation, and scroll-chain resolution.
    ///
    /// Returns `true` when the delta was admitted into the presenter for a pose-only GPU frame, or
    /// `false` when declined (with exact [`PoseRejectReason`] recorded in [`PoseTelemetry`]).
    pub(in crate::runtime) fn route_wheel_to_retained_pose(
        &mut self,
        viewport_id: NodeId,
        new_offset: Vec2,
        residual_delta: Vec2,
        moved: bool,
    ) -> bool {
        let Some(bridge) = self.paint.present.as_deref() else {
            return false;
        };
        if !bridge.has_active_layers() {
            return false;
        }
        let Some(armed) = bridge.armed_pose_layer().copied() else {
            let can_lazy_arm = bridge.contents.len() == 1
                && bridge.contents[0].root_node == viewport_id
                && bridge.contents[0]
                    .painted_coverage
                    .validate_direct_pose(bridge.contents[0].instances.len())
                    .is_ok()
                && self.viewport_allows_pose_only_scroll(viewport_id);
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                if can_lazy_arm {
                    bridge.request_lazy_pose_arm();
                }
                bridge.record_pose_rejection(PoseRejectReason::NoArmedLayer);
            }
            return false;
        };

        let now_s = self.present_clock_s();
        if armed.root_node != viewport_id {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                let _ = bridge.invalidate_pose(
                    PoseRejectReason::ScrollChainHandoff,
                    Some(new_offset),
                    residual_delta,
                );
            }
            return false;
        }

        // Preserve scrollbar, stick-bottom, virtual-list, scroll-snap, and scroll notification
        // semantics: if the viewport needs UI/chrome updates on scroll, take the full path cleanly.
        if !self.viewport_allows_pose_only_scroll(viewport_id) {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                let _ = bridge.invalidate_pose(
                    PoseRejectReason::UnsupportedSubtree,
                    Some(new_offset),
                    residual_delta,
                );
            }
            return false;
        }

        // Verify the target scroll offset stays wholly inside painted coverage.
        if !armed
            .painted_coverage
            .covers_scroll_offset(new_offset, armed.base_bounds.size())
        {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                let _ = bridge.invalidate_pose(
                    PoseRejectReason::OutsidePaintedCoverage,
                    Some(new_offset),
                    residual_delta,
                );
            }
            return false;
        }

        let Some(bridge) = self.paint.present.as_deref_mut() else {
            return false;
        };
        bridge.record_pose_wheel_frame();
        if !moved {
            bridge.set_pending_pose_wheel(true);
            return true;
        }
        let prev_offset = bridge
            .latest_frame()
            .and_then(|f| f.layer(armed.layer_id).map(|l| l.scroll_offset))
            .unwrap_or(armed.last_scroll_offset);
        let delta = Vec2::new(new_offset.x - prev_offset.x, new_offset.y - prev_offset.y);
        let _ = bridge.send_property(
            PropertyUpdate::ScrollDelta {
                id: armed.layer_id,
                delta,
            },
            now_s,
        );
        bridge.set_pending_pose_wheel(true);
        true
    }

    /// Records a wheel-handler, modifier, cancellation, or notched-glide rejection when an armed
    /// retained pose layer exists so telemetry accounts for every wheel frame.
    #[inline]
    pub(in crate::runtime) fn note_wheel_rejected_for_pose(&mut self, reason: PoseRejectReason) {
        let Some(bridge) = self.paint.present.as_deref_mut() else {
            return;
        };
        if bridge.has_active_layers() {
            bridge.record_pose_wheel_frame();
            let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
        }
    }

    /// Schedules a trailing full-frame hover refresh when a pose-only scroll burst ends.
    pub(in crate::runtime) fn finish_retained_pose_wheel_burst(&mut self) {
        let needs_hover = self.paint.present.as_deref_mut().is_some_and(|b| {
            b.set_pending_pose_wheel(false);
            b.take_pose_burst_hover_refresh()
        });
        if needs_hover {
            self.pointer.hover_dirty = true;
        }
    }

    /// Returns `true` when viewport `viewport_id` has no virtual list, stick-bottom, scroll-snap,
    /// or scroll-observer callbacks requiring a full UI pass (Rune overlay scrollbar thumbs
    /// observe scroll via `on_scroll_offset`, which is rejected here with `UnsupportedSubtree`).
    fn viewport_allows_pose_only_scroll(&self, viewport_id: NodeId) -> bool {
        let Some(&i) = self.tree.node_index.get(&viewport_id) else {
            return false;
        };
        let n = &self.tree.nodes[i];
        if n.virtual_list() || n.scroll_snap.is_some() {
            return false;
        }
        if let Some(sc) = n.scroll
            && sc.stick_bottom
        {
            return false;
        }
        if let Some(h) = n.handlers.get()
            && (h.on_scroll_offset.is_some()
                || h.on_at_bottom.is_some()
                || h.on_far_from_bottom.is_some()
                || h.on_visible_rows.is_some()
                || h.on_scroll_snap.is_some()
                || h.on_intersection.is_some()
                || h.on_visible.is_some()
                || h.on_drawn_layout.is_some()
                || h.drawn_rect.is_some()
                || h.reveal_caret.is_some())
        {
            return false;
        }
        true
    }

    /// Checks whether the runtime has zero unrelated pending work so a `PoseOnly` frame may run
    /// without swallowing commits, input, live updates, effects, native surfaces, or overlays.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn can_pose_only_frame(&self) -> Result<(), PoseRejectReason> {
        let Some(bridge) = self.paint.present.as_deref() else {
            return Err(PoseRejectReason::NoArmedLayer);
        };
        if !bridge.can_take_pose_only_frame() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        if self.pointer.captured()
            || self.pointer.drags_open > 0
            || self.has_active_drag_out()
            || self.text_selection().is_some_and(|(_, r)| !r.is_empty())
        {
            return Err(PoseRejectReason::DragOrResizeActive);
        }
        let now_clock = self.now_clock();
        let timer_or_loop_due = self.caret_blink_eligible()
            || self.motion.loop_wake().is_some_and(|w| w.0 <= now_clock)
            || self
                .poll_wake_deadline()
                .is_some_and(|due| due <= now_clock);
        if self.needs_commit()
            || self.has_pending_input()
            || self.live_pending()
            || self.has_dirty_versioned_shape()
            || self.has_pending_frame_captures()
            || self.has_pending_after_presented()
            || self.has_pending_subtree_captures()
            || timer_or_loop_due
        {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        if self.has_post_composite_overlays() {
            return Err(PoseRejectReason::PostCompositeOverlay);
        }
        if !self.surfaces.is_empty()
            || !self.paint.element_shaders.is_empty()
            || !self.paint.layer_masks.is_empty()
            || !self.paint.materials.is_empty()
            || !self.images.dirty_images().is_none()
        {
            return Err(PoseRejectReason::CompositorOrEffectPass);
        }
        if self.animating && !bridge.is_animating() {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        Ok(())
    }

    /// Executes one zero-rebuild, zero-CPU-splice pose-only runtime step, latching exactly one
    /// [`crate::present::PresentedFrame`] and returning its validated [`PosePlan`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn step_retained_pose_only(
        &mut self,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<PosePlan, PoseRejectReason> {
        let vp = PresentRect::new(0.0, 0.0, self.viewport.0, self.viewport.1);
        let scale = self.env.scale;
        let now_s = self.present_clock_s();
        let Some(mut bridge) = self.paint.present.take() else {
            return Err(PoseRejectReason::NoArmedLayer);
        };
        let res = bridge.try_begin_pose_frame(
            now_s,
            vp,
            scale,
            target_size_px,
            atlas_epoch,
            binding_epoch,
            &mut self.hit.overlay_hits,
        );
        self.paint.present = Some(bridge);
        if res.is_ok() {
            self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
            self.pointer.hover_dirty = true;
        }
        res
    }

    /// Records the exact host/runtime gate rejection reason in telemetry when a pose-eligible
    /// wheel or presenter frame fell back to `FrameDecision::Full` at `WindowFrame::gate`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn record_pose_gate_rejection(
        &mut self,
        wheel_only: bool,
        other_input: bool,
        runtime_pose: Result<(), PoseRejectReason>,
        resize_or_moving: bool,
        comp_or_srgb: bool,
    ) {
        let Some(bridge) = self.paint.present.as_deref_mut() else {
            return;
        };
        if !bridge.can_take_pose_only_frame() && !wheel_only {
            return;
        }
        let reason = match runtime_pose {
            Err(r) if r != PoseRejectReason::NoArmedLayer => r,
            _ if resize_or_moving => PoseRejectReason::DragOrResizeActive,
            _ if comp_or_srgb => PoseRejectReason::CompositorOrEffectPass,
            _ if other_input => PoseRejectReason::UnrelatedDirtyOrCommit,
            Err(r) => r,
            Ok(()) => PoseRejectReason::UnrelatedDirtyOrCommit,
        };
        bridge.record_pose_rejection(reason);
    }

    /// Synchronizes presenter scroll tracks for retained layers rooted on real scroll viewports
    /// whenever a full commit re-captured at a newer `ScrollState` offset (for example right after
    /// scrolling past painted coverage), avoiding any double-shift on the commit frame.
    pub(super) fn sync_viewport_scroll_offsets_after_commit(
        &self,
        bridge: &mut crate::present::PresentBridge,
        frame: &mut std::sync::Arc<crate::present::PresentedFrame>,
        now_s: f64,
    ) {
        let mut updates: Vec<(crate::present::RetainedLayerId, Vec2)> = Vec::new();
        for content in &bridge.contents {
            if !self.scroll.scrolls.contains_key(&content.root_node) {
                continue;
            }
            if let Some(sample) = frame.layer(content.layer_id) {
                let delta = Vec2::new(
                    content.base_scroll_offset.x - sample.scroll_offset.x,
                    content.base_scroll_offset.y - sample.scroll_offset.y,
                );
                if delta.x.abs() > 1e-4 || delta.y.abs() > 1e-4 {
                    updates.push((content.layer_id, delta));
                }
            }
        }
        for (id, delta) in updates {
            if let Some(updated) =
                bridge.send_property(PropertyUpdate::ScrollDelta { id, delta }, now_s)
            {
                *frame = updated;
            }
        }
    }

    /// Returns the last composited or pending [`crate::present::FrameId`] for the lazy presenter.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn last_composited_present_frame_id(&self) -> Option<crate::present::FrameId> {
        self.paint.present.as_deref().and_then(|b| {
            b.pending_pose_plan()
                .map(|p| p.encoded_frame_id)
                .or_else(|| b.last_composited_frame_id())
        })
    }

    /// Returns admission and exact rejection-reason telemetry for GPU pose-only retained scrolling.
    #[inline]
    pub(crate) fn present_pose_telemetry(&self) -> PoseTelemetry {
        self.paint
            .present
            .as_deref()
            .map_or_else(PoseTelemetry::default, |b| b.pose_telemetry())
    }
}
