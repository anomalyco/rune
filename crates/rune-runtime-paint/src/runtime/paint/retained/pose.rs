//! Painted-coverage capture, wheel-to-pose routing (strictly after owner/axis/phase/scroll-chain
//! resolution), and zero-rebuild pose-only stepping for [`crate::present::PresentBridge`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::{NodeId, Vec2};

use super::fallback::apply_composite_shifts;
use super::passthrough::LazyArmViewport;
use super::virtual_window::coverage_allows_refill_arm;
use crate::present::{
    PosePlan, PoseRejectReason, PoseTelemetry, PresentBridge, PresentRect, PropertyUpdate,
};
use crate::runtime::RuntimeCore;

impl PaintRetainedPoseCoreExt for RuntimeCore {
    /// Routes a resolved wheel scroll on viewport `viewport_id` into the armed retained pose fast
    /// path strictly AFTER owner, axis, phase, modifier, cancellation, and scroll-chain resolution.
    ///
    /// Returns `true` when the delta was admitted into the presenter for a pose-only GPU frame, or
    /// `false` when declined (with exact [`PoseRejectReason`] recorded in [`PoseTelemetry`]).
    #[cold]
    #[inline(never)]
    fn route_wheel_to_retained_pose_checked(
        &mut self,
        viewport_id: NodeId,
        new_offset: Vec2,
        residual_delta: Vec2,
        moved: bool,
    ) -> Result<(Vec2, Vec2), PoseRejectReason> {
        let Some(bridge) = self.paint.present.as_deref() else {
            return Err(PoseRejectReason::NoArmedLayer);
        };
        if !bridge.has_active_layers() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        let scroll_f64 = self
            .scroll
            .scrolls
            .get(&viewport_id)
            .map_or((f64::from(new_offset.x), f64::from(new_offset.y)), |s| {
                (s.x.offset, s.offset)
            });
        let Some(armed) = bridge.armed_pose_layer().cloned() else {
            if !bridge.contents.iter().any(|c| c.root_node == viewport_id)
                && !self.node_declares_retained_layer(viewport_id)
            {
                return Err(PoseRejectReason::NoArmedLayer);
            }
            let can_lazy_arm = !self.has_continuous_pose_blocker_for(Some(viewport_id))
                && bridge.contents.len() == 1
                && bridge.contents[0].root_node == viewport_id
                && self.viewport_allows_lazy_pose_arm(viewport_id, new_offset, &bridge.contents[0]);
            let sub = self.classify_unarmed_pose_subreason(viewport_id, can_lazy_arm);
            if can_lazy_arm {
                self.note_lazy_pose_arm_viewport(Some(viewport_id));
            }
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                if can_lazy_arm {
                    bridge.request_lazy_pose_arm();
                }
                bridge.record_pose_no_armed_rejection(sub);
            }
            return Err(PoseRejectReason::NoArmedLayer);
        };

        let now_s = self.present_clock_s();
        if armed.root_node != viewport_id {
            self.invalidate_pose_on_route(
                PoseRejectReason::ScrollChainHandoff,
                Some(new_offset),
                residual_delta,
                false,
            );
            return Err(PoseRejectReason::ScrollChainHandoff);
        }

        if let Err(reason) = self.verify_armed_virtual_window_live_for_slide(&armed, Some(scroll_f64)) {
            let coverage = reason == PoseRejectReason::OutsidePaintedCoverage;
            self.invalidate_pose_on_route(
                reason,
                coverage.then_some(new_offset),
                residual_delta,
                coverage,
            );
            return Err(reason);
        }

        // Preserve scrollbar, stick-bottom, virtual-list, scroll-snap, and scroll notification
        // semantics: if the viewport needs UI/chrome updates on scroll, take the full path cleanly.
        if !self.viewport_allows_pose_only_scroll(viewport_id) {
            self.invalidate_pose_on_route(
                PoseRejectReason::UnsupportedSubtree,
                Some(new_offset),
                residual_delta,
                false,
            );
            return Err(PoseRejectReason::UnsupportedSubtree);
        }

        // Verify the target scroll offset stays wholly inside painted coverage.
        if !armed
            .painted_coverage
            .covers_scroll_offset(new_offset, armed.base_bounds.size())
        {
            self.invalidate_pose_on_route(
                PoseRejectReason::OutsidePaintedCoverage,
                Some(new_offset),
                residual_delta,
                true,
            );
            return Err(PoseRejectReason::OutsidePaintedCoverage);
        }

        // Keep the scroll hover-hold wake in sync with `st.hand_moved(now)` so active `PoseOnly`
        // wheel bursts slide the trailing hover-resolve deadline forward instead of expiring the
        // stale deadline from the arming frame 100 ms into a continuous scroll gesture.
        if moved {
            self.sync_retained_scroll_hold_wake();
        }
        let Some(bridge) = self.paint.present.as_deref_mut() else {
            return Err(PoseRejectReason::NoArmedLayer);
        };
        bridge.record_pose_wheel_frame();
        let prev_offset = bridge
            .latest_frame()
            .and_then(|f| f.layer(armed.layer_id).map(|l| l.scroll_offset))
            .unwrap_or(armed.last_scroll_offset);
        if !moved {
            bridge.set_pending_pose_wheel(true);
            return Ok((prev_offset, Vec2::ZERO));
        }
        let delta = Vec2::new(new_offset.x - prev_offset.x, new_offset.y - prev_offset.y);
        let _ = bridge.send_property(
            PropertyUpdate::ScrollDelta {
                id: armed.layer_id,
                delta,
            },
            now_s,
        );
        bridge.set_pending_pose_wheel(true);
        Ok((prev_offset, delta))
    }

    fn invalidate_pose_on_route(
        &mut self,
        reason: PoseRejectReason,
        authoritative_offset: Option<Vec2>,
        residual_delta: Vec2,
        rearm: bool,
    ) {
        let Some(bridge) = self.paint.present.as_deref_mut() else {
            return;
        };
        bridge.record_pose_wheel_frame();
        if rearm {
            bridge.request_same_gesture_rearm();
        } else {
            bridge.clear_lazy_pose_arm();
        }
        let _ = bridge.invalidate_pose(reason, authoritative_offset, residual_delta);
        self.update_retained_hints(|h| {
            h.lazy_arm = match (rearm, h.lazy_arm) {
                (true, LazyArmViewport::Captured { viewport }) => {
                    LazyArmViewport::Requested { viewport }
                }
                (true, other) => other,
                (false, _) => LazyArmViewport::Idle,
            };
        });
    }

    /// Records a wheel-handler, modifier, cancellation, or notched-glide rejection when an armed
    /// retained pose layer exists so telemetry accounts for every wheel frame.
    #[cold] #[inline(never)]
    fn note_wheel_rejected_for_pose_impl(&mut self, reason: PoseRejectReason) {
        let Some(bridge) = self.paint.present.as_deref_mut() else {
            return;
        };
        if bridge.has_active_layers() {
            bridge.record_pose_wheel_frame();
            if reason != PoseRejectReason::OutsidePaintedCoverage {
                bridge.clear_lazy_pose_arm();
            }
            let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
        }
    }

    /// Routes an instant single-viewport vertical programmatic scroll (`Tx::scroll_to_y`) through
    /// `PropertyUpdate::ScrollDelta` when the armed `VirtualWindowCertificate` covers `new_offset`
    /// with no structural view/layout mutations, or lazily requests auto-pose arming when unarmed.
    #[cold] #[inline(never)] fn route_programmatic_scroll_to_retained_pose_impl(
        &mut self,
        viewport_id: NodeId,
        new_offset: Vec2,
        moved: bool,
        no_structural_mutation: bool,
    ) -> bool {
        if let Some(armed) = self.paint.present.as_deref().and_then(PresentBridge::armed_pose_layer).cloned() {
            if !no_structural_mutation {
                let rearm = armed.root_node == viewport_id && !self.needs_commit();
                let reason = if rearm {
                    PoseRejectReason::OutsidePaintedCoverage
                } else {
                    PoseRejectReason::UnrelatedDirtyOrCommit
                };
                self.invalidate_pose_on_route(reason, Some(new_offset), Vec2::ZERO, rearm);
                return false;
            }
            if armed.root_node == viewport_id {
                let Some(cert) = &armed.virtual_window else {
                    self.invalidate_pose_on_route(PoseRejectReason::UnsupportedSubtree, Some(new_offset), Vec2::ZERO, false);
                    return false;
                };
                if cert.commit_gen != self.commit.commit_gen() {
                    self.invalidate_pose_on_route(PoseRejectReason::UnrelatedDirtyOrCommit, Some(new_offset), Vec2::ZERO, false);
                    return false;
                }
            }
            return self.route_wheel_to_retained_pose(viewport_id, new_offset, Vec2::ZERO, moved);
        }
        if !moved || self.needs_commit() {
            return false;
        }
        if self.paint.has_active_retained_layers() {
            return self.route_wheel_to_retained_pose(viewport_id, new_offset, Vec2::ZERO, moved);
        }
        if (!self.tree.has_retained_layer || self.auto_pose_viewport() == Some(viewport_id))
            && let Some(&vi) = self.tree.node_index.get(&viewport_id)
            && self.is_auto_pose_virtual_viewport(vi)
        {
            self.note_lazy_pose_arm_viewport(Some(viewport_id));
            let bridge = self.ensure_present_bridge_inner(false);
            if bridge.consecutive_zero_pose_arms() < PresentBridge::MAX_ZERO_YIELD_REARMS {
                bridge.request_lazy_pose_arm();
            }
        }
        false
    }

    /// Invalidates any armed pose layer when a non-vertical, anchored, or gliding programmatic
    /// scroll request moves a viewport outside the in-certificate `PoseOnly` path.
    #[inline]
    fn invalidate_pose_for_programmatic_scroll(&mut self) {
        if rune_core::render_used::retained_layer_used() && self.paint.present.as_deref().and_then(PresentBridge::armed_pose_layer).is_some() {
            self.invalidate_pose_on_route(PoseRejectReason::UnrelatedDirtyOrCommit, None, Vec2::ZERO, false);
        }
    }

    /// Schedules a trailing full-frame hover refresh (and passive HUD shape flush when any
    /// passive versioned shape was deferred across `PoseOnly`) when a pose-only scroll burst ends.
    #[cold] #[inline(never)] fn finish_retained_pose_wheel_burst_impl(&mut self) {
        let gesture_done = !self.has_active_pose_scroll_gesture();
        let needs_hover = self.paint.present.as_deref_mut().is_some_and(|b| {
            b.set_pending_pose_wheel(false);
            if gesture_done { b.clear_lazy_pose_arm(); }
            b.take_pose_burst_hover_refresh()
        });
        if needs_hover {
            self.pointer.hover_dirty = true;
            if self.has_dirty_versioned_shape() {
                self.commit.dirty = true;
            }
            self.schedule_rewind_resync_at(self.now_clock());
        }
    }

    /// Returns `true` when an unarmed wheel event on `viewport_id` should request lazy pose arming
    /// on the ensuing commit (including when a structurally eligible single vertical `virtual_rows`
    /// list is about to remount/refill around `new_offset`).
    fn viewport_allows_lazy_pose_arm(
        &self,
        viewport_id: NodeId,
        new_offset: Vec2,
        content: &crate::present::RetainedLayerContent,
    ) -> bool {
        let Some(&i) = self.tree.node_index.get(&viewport_id) else {
            return false;
        };
        if !self.viewport_root_observers_clean(i, Some(f64::from(new_offset.y))) {
            return false;
        }
        match self.structural_virtual_list_for_viewport_at(i, Some(new_offset.y)) {
            Ok(None) => {
                coverage_allows_refill_arm(&content.painted_coverage, content.instances.len())
                    && content
                        .painted_coverage
                        .covers_scroll_offset(new_offset, content.base_bounds.size())
            }
            Ok(Some(_)) => {
                coverage_allows_refill_arm(&content.painted_coverage, content.instances.len())
            }
            Err(()) => false,
        }
    }

    fn viewport_root_observers_clean(&self, viewport_idx: usize, target_y: Option<f64>) -> bool {
        let n = &self.tree.nodes[viewport_idx];
        if n.virtual_list() || n.virtual_items() || n.scroll_snap.is_some() {
            return false;
        }
        if let Some(sc) = n.scroll {
            let Some(st) = self.scroll.scrolls.get(&n.id) else {
                return false;
            };
            let eval_y = target_y.unwrap_or(st.offset);
            if st.laid().is_some()
                || (sc.stick_bottom
                    && (st.pinned()
                        || st.slack.height() != 0.0
                        || st.slack.moving()
                        || eval_y >= st.max - crate::runtime::scroll::bottom::AT_BOTTOM))
            {
                return false;
            }
        }
        if let Some(h) = n.handlers.get()
            && super::virtual_window::has_blocking_viewport_root_observer(h)
        {
            return false;
        }
        if let Some(chrome) = n
            .cold
            .get()
            .and_then(|c| c.rare.get())
            .and_then(|r| r.scroll_chrome.as_ref())
            && chrome
                .snapshot_vertical_native(self.now_clock())
                .is_none_or(|snap| self.scroll_chrome_blocking_anim(viewport_idx, snap.overlay))
        {
            return false;
        }
        true
    }

    /// Returns `true` when `viewport_id` declares a `.retained_layer(...)` (even if currently
    /// in pass-through rather than present in `bridge.contents`).
    #[inline]
    fn node_declares_retained_layer(&self, viewport_id: NodeId) -> bool {
        self.tree
            .node_index
            .get(&viewport_id)
            .is_some_and(|&vi| self.node_retained_layer_id(vi).is_some())
    }

    /// Returns `true` when viewport `viewport_id` has no unsupported virtual list, stick-bottom,
    /// scroll-snap, or scroll-observer callbacks requiring a full UI pass.
    #[cold] #[inline(never)] fn viewport_allows_pose_only_scroll_impl(&self, viewport_id: NodeId) -> bool {
        let Some(&i) = self.tree.node_index.get(&viewport_id) else {
            return false;
        };
        self.viewport_root_observers_clean(i, None)
            && self.eligible_virtual_list_for_viewport(i).is_ok()
            && !self
                .scroll
                .scrolls
                .get(&viewport_id)
                .is_some_and(|st| self.commit.eager_scroll_cull.needs_materialize_at(viewport_id, st.offset as f32))
    }

    /// Checks whether the runtime has zero unrelated pending work so a `PoseOnly` frame may run
    /// without swallowing commits, input, live updates, effects, native surfaces, or overlays.
    #[cold] #[inline(never)]
    fn can_pose_only_frame_with_options(
        &self,
        allow_touch_coast: bool,
        ignore_frame_poll_due: bool,
    ) -> Result<(), PoseRejectReason> {
        let Some(bridge) = self.paint.present.as_deref() else {
            return Err(PoseRejectReason::NoArmedLayer);
        };
        if !self.captured_drawn_rects_unsubscribed() {
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        let touch_coasting = self.touch_coast_animating();
        let wheel_easing = !bridge.has_pending_pose_wheel() && self.any_wheel_ease_active();
        let wheel_pose = if wheel_easing {
            if !bridge.has_base_stream() || bridge.contents.len() != 1 {
                return Err(PoseRejectReason::NoArmedLayer);
            }
            let Some(armed) = bridge.armed_pose_layer() else {
                return Err(PoseRejectReason::NoArmedLayer);
            };
            self.can_pose_only_wheel_ease(armed)?
        } else {
            false
        };
        let bridge_ready =
            bridge.can_take_pose_only_frame() && !self.bridge_ready_is_deferred_touch_pan(bridge);
        let coast_pose = if allow_touch_coast && touch_coasting && !wheel_pose && !bridge_ready {
            if !bridge.has_base_stream() || bridge.contents.len() != 1 {
                return Err(PoseRejectReason::NoArmedLayer);
            }
            let Some(armed) = bridge.armed_pose_layer() else {
                return Err(PoseRejectReason::NoArmedLayer);
            };
            self.can_pose_only_touch_coast(armed)?;
            true
        } else {
            false
        };
        if touch_coasting && !coast_pose {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let quiet_present_pose = !bridge_ready && self.has_pending_after_presented()
            && bridge.armed_pose_layer().is_some() && bridge.has_base_stream() && bridge.contents.len() == 1;
        if !bridge_ready && !coast_pose && !wheel_pose && !quiet_present_pose { return Err(PoseRejectReason::NoArmedLayer); }
        if let Some(armed) = bridge.armed_pose_layer() {
            self.verify_armed_virtual_window_live_for_slide(armed, None)?;
        }
        let capture_blocks = if self.touch_pan_active() {
            self.pointer.has_non_pan_capture()
        } else {
            self.pointer.captured()
        };
        if capture_blocks
            || self.pointer.drags_open > 0
            || self.has_active_drag_out()
            || self.text_selection().is_some_and(|(_, r)| !r.is_empty())
        {
            return Err(PoseRejectReason::DragOrResizeActive);
        }
        let now_clock = self.now_clock();
        let caret_blink_due = self.edit.caret_blink.is_pulsing()
            || self
                .edit
                .caret_blink
                .due()
                .is_some_and(|(_, due)| due <= now_clock);
        let frame_poll_due = !ignore_frame_poll_due
            && self
                .frame
                .next_wake_deadline(self.clock)
                .is_some_and(|due| due <= now_clock);
        let other_poll_due = self
            .non_frame_poll_wake_deadline()
            .is_some_and(|due| due <= now_clock);
        let timer_or_loop_due = caret_blink_due
            || self.motion.loop_wake().is_some_and(|w| w.0 <= now_clock)
            || frame_poll_due
            || other_poll_due;
        let retained_range = self.armed_retained_node_range();
        if self.needs_commit()
            || self.has_pending_input()
            || self.live_pending()
            || self.has_dirty_active_or_retained_shape(retained_range)
            || self.has_pending_frame_captures()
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
            || !self.paint.layer_scroll_fade_blurs.is_empty()
            || !self.pose_chrome_effect_rects_clear(None)
            || !self.paint.backdrop_filters.is_empty()
            || !self.paint.effect_backdrops.is_empty()
            || !self.paint.materials.is_empty()
            || !self.dirty_images_safe_for_pose_only()
        {
            return Err(PoseRejectReason::CompositorOrEffectPass);
        }
        if self.armed_chrome_hit_target_missing() {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        let chrome_fade = self.only_armed_chrome_opacity_tracks_active();
        let deferred_fill = (bridge.has_pending_pose_wheel() || wheel_pose || coast_pose)
            && self.armed_scrollport_sole_virtual_fill();
        let allowed = self.pose_frame_allowed_anim_sources(now_clock)
            | if chrome_fade { crate::runtime::AnimSource::TRACKS } else { 0 }
            | if deferred_fill { crate::runtime::AnimSource::VIRTUAL_FILL } else { 0 };
        let sources = self.motion.anim_sources();
        if (sources & !allowed) != 0 {
            return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
        }
        if self.animating && !bridge.is_animating() && !coast_pose && !wheel_pose && !chrome_fade && !deferred_fill {
            let only_exempt_paced = sources != 0 && self.paced_loops_exempt_for_pose_frame(now_clock)
                && (sources & !super::wheel_pose::PACED_LOOP_ANIM_SOURCES) == 0;
            if !only_exempt_paced { return Err(PoseRejectReason::UnrelatedDirtyOrCommit); }
        }
        Ok(())
    }

    /// Executes one zero-rebuild, zero-CPU-splice pose-only runtime step, latching exactly one
    /// [`crate::present::PresentedFrame`] and returning its validated [`PosePlan`].
    #[cold] #[inline(never)]
    fn step_retained_pose_only_with_dt(
        &mut self,
        explicit_dt_s: Option<f64>,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<PosePlan, PoseRejectReason> {
        self.step_retained_pose_only_inner(None, explicit_dt_s, target_size_px, atlas_epoch, binding_epoch)
    }

    fn step_retained_pose_only_inner(
        &mut self,
        app: Option<&mut dyn crate::runtime::AppDriver>,
        explicit_dt_s: Option<f64>,
        target_size_px: [u32; 2],
        atlas_epoch: u64,
        binding_epoch: u64,
    ) -> Result<PosePlan, PoseRejectReason> {
        if !self.captured_drawn_rects_unsubscribed() {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.clear_lazy_pose_arm();
                let _ =
                    bridge.invalidate_pose(PoseRejectReason::UnsupportedSubtree, None, Vec2::ZERO);
            }
            return Err(PoseRejectReason::UnsupportedSubtree);
        }
        let step_wheel = self
            .paint
            .present
            .as_deref()
            .is_some_and(|b| !b.has_pending_pose_wheel())
            && self.any_wheel_ease_active();
        let prev_clock = self.clock;
        let wheel_step = if step_wheel {
            self.advance_wheel_ease_for_pose(explicit_dt_s)?
        } else {
            None
        };
        if let Some(drv) = app
            && let Err((reason, ran)) = self.try_slide_armed_visible_rows_for_pose(drv)
        {
            return Err(self.finish_pose_slide_reject(wheel_step, reason, ran));
        }
        if let Some(armed) = self.paint.present.as_deref().and_then(PresentBridge::armed_pose_layer).cloned()
            && let Err(reason) = self.verify_armed_virtual_window_live(&armed, None)
        {
            return Err(self.finish_pose_slide_reject(wheel_step, reason, false));
        }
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
        let (applied_chrome, latched_frame) = match &res {
            Ok(plan) => (
                bridge.apply_pose_chrome_for_frame(plan.encoded_frame_id),
                bridge.latest_frame(),
            ),
            Err(_) => (None, None),
        };
        let res = res.map(|mut plan| {
            let ev = applied_chrome.as_ref().map(|(_, _, e, _)| e);
            self.step_pose_chrome_opacity(prev_clock, wheel_step.is_some(), explicit_dt_s, ev, &mut plan, &mut bridge);
            plan
        });
        self.paint.present = Some(bridge);
        match res {
            Ok(plan) => {
                self.cancel_timer_frame();
                self.motion.mark_rewind_needs_resync();
                if let Some(ws) = wheel_step {
                    if let Some((id, next_clock)) = ws.deferred_hand {
                        self.note_hand_scroll_frame(id, next_clock);
                    }
                    if ws.landed {
                        if self.has_dirty_versioned_shape() {
                            self.commit.dirty = true;
                        }
                        self.schedule_rewind_resync_at(self.now_clock());
                    }
                } else if !self.touch_coast_animating() {
                    let due = self.now_clock() + super::wheel_pose::DIRECT_WHEEL_REWIND_SETTLE;
                    self.schedule_rewind_resync_at(due);
                }
                if let Some(frame) = latched_frame.as_deref() {
                    self.sync_captured_drawn_rects_for_frame(frame, Some(&plan));
                }
                if let Some((root_node, chrome, eval, changed)) = applied_chrome {
                    self.apply_evaluated_scroll_chrome(root_node, &chrome, &eval, true, changed);
                }
                self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
                self.pointer.hover_dirty = true;
                Ok(plan)
            }
            Err(reason) => {
                if let Some(ws) = wheel_step {
                    // `try_begin_pose_frame` already recorded `reason` and transitioned `pose_state`.
                    self.rollback_wheel_ease_pose(ws.rollback, reason, true, false);
                }
                Err(reason)
            }
        }
    }

    /// Returns the last composited or pending [`crate::present::FrameId`] for the lazy presenter.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn last_composited_present_frame_id(&self) -> Option<crate::present::FrameId> {
        if !rune_core::render_used::retained_layer_used() { return None; }
        self.paint.present.as_deref().and_then(|b| {
            b.pending_pose_plan()
                .map(|p| p.encoded_frame_id)
                .or_else(|| b.last_composited_frame_id())
        })
    }

    /// Returns admission and exact rejection-reason telemetry for GPU pose-only retained scrolling.
    #[inline]
    fn present_pose_telemetry(&self) -> PoseTelemetry {
        if !rune_core::render_used::retained_layer_used() { return PoseTelemetry::default(); }
        self.paint.present.as_deref().map_or_else(PoseTelemetry::default, PresentBridge::pose_telemetry)
    }

    #[inline]
    fn has_post_composite_overlays(&self) -> bool {
        !self.motion.flights().is_empty() || !self.motion.flying.is_empty() || crate::app_drag::peek_global().is_some()
    }

    fn recomposite_retained_frame_into_instances(
        &mut self,
        bridge: &mut PresentBridge,
        frame: &crate::present::PresentedFrame,
    ) -> bool {
        let prev_fp = bridge.shifts.fingerprint();
        if !bridge.recomposite_from_base(
            frame,
            &mut self.instances,
            &mut self.marks,
            &mut self.hit.overlay_hits,
            self.track_marks,
        ) {
            return false;
        }
        apply_composite_shifts(
            bridge,
            &mut self.surfaces,
            &mut self.paint.element_shaders,
            &mut self.paint.layer_masks,
        );
        self.paint.keep.or_insert().cycles.bump_paint();
        if let Some(fast) = self.paint.fast.get_mut() { fast.invalidate_upload_prefix(); }
        if bridge.shifts.fingerprint() != prev_fp {
            self.paint.keep.or_insert().cycles.mark_retained_conflict();
        }
        self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
        true
    }

    /// Advances presenter motion after `step_motion` without rebuilding `view()` or re-running
    /// `build()` when `idle_paint` skipped the full paint pass (unless a text flight or in-app
    /// drag preview must paint above the composed stream).
    #[cold] #[inline(never)] fn step_retained_present_after_motion_impl(&mut self) -> bool {
        let Some(mut bridge) = self.paint.present.take() else {
            return false;
        };
        let already_built = bridge.take_built_this_frame();
        if !already_built && bridge.has_active_layers() {
            let now_s = if self.wall_start.is_none() { self.clock } else { bridge.wall_now_s() };
            if let Some(frame) = bridge.sample_or_latest(now_s)
                && Some(frame.frame_id) != bridge.last_composited_frame_id()
            {
                let needs_build = self.has_post_composite_overlays()
                    || self.paint.has_untracked_recomposite_effects()
                    || self.paint.pixel_snap.get().is_some_and(|snap| snap.easing());
                if !needs_build && self.recomposite_retained_frame_into_instances(&mut bridge, &frame) {
                    let pos = self.pointer.pos;
                    self.paint.present = Some(bridge);
                    self.sync_captured_drawn_rects_for_frame(&frame, None);
                    if let Some((x, y)) = pos { self.refresh_hover_for_build(x, y); }
                } else {
                    self.paint.present = Some(bridge);
                    if !needs_build { self.paint.keep.or_insert().off_once = true; }
                    self.build();
                }
                return self.paint.present.as_deref().is_some_and(PresentBridge::is_animating);
            }
        }
        let animating = bridge.is_animating();
        self.paint.present = Some(bridge);
        animating
    }

    /// Re-composites the latest `PresentedFrame` straight into `self.instances` when the native
    /// host pulls a fresher background frame right before GPU upload.
    #[cold] #[inline(never)] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn sync_retained_present_for_upload_impl(&mut self) -> bool {
        if self.has_post_composite_overlays()
            || self.commit.relayout
            || self.paint.pixel_snap.get().is_some_and(|snap| snap.easing())
        {
            return false;
        }
        let Some(mut bridge) = self.paint.present.take() else { return false };
        let now_s = if self.wall_start.is_none() { self.clock } else { bridge.wall_now_s() };
        if bridge.has_active_layers()
            && let Some(frame) = bridge.sample_or_latest(now_s)
            && Some(frame.frame_id) != bridge.last_composited_frame_id()
        {
            let host_effects = self.paint.has_untracked_recomposite_effects();
            if !host_effects && self.recomposite_retained_frame_into_instances(&mut bridge, &frame) {
                self.paint.present = Some(bridge);
                self.sync_captured_drawn_rects_for_frame(&frame, None);
                return true;
            }
            if self.tree.built && self.tree.built_matches() {
                self.paint.keep.or_insert().retained.preserve_scroll_on_next_commit = true;
                self.paint.present = Some(bridge);
                if !host_effects { self.paint.keep.or_insert().off_once = true; }
                self.build();
                return true;
            }
        }
        self.paint.present = Some(bridge);
        false
    }

    /// Whether the window has live retained layers and requests platform scanout confirmation.
    #[cfg(any(any(test, feature = "test-helpers"), target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    #[inline]
    fn wants_present_feedback(&self) -> bool { self.paint.has_active_retained_layers() }

    /// Whether any submitted retained frame is still awaiting a platform scanout timestamp.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn has_pending_present_confirmations(&self) -> bool { rune_core::render_used::retained_layer_used() && self.paint.present.as_deref().is_some_and(PresentBridge::has_pending_confirmations) }

    /// Whether any eligible retained layer is currently live.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn has_active_retained_layers(&self) -> bool { self.paint.has_active_retained_layers() }

    /// Whether retained presentation is currently animating, dirty/uncomposited, mid-capture, or manually driven.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn has_busy_retained_layers(&self) -> bool {
        rune_core::render_used::retained_layer_used() && (self.paint.has_busy_retained_layers() || self.wheel_ease_pose_active())
    }

    /// Whether a newer `PresentedFrame` has not yet been composited into `self.instances`.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn has_uncomposited_retained_frame(&self) -> bool {
        rune_core::render_used::retained_layer_used() && self.paint.present.as_deref().is_some_and(PresentBridge::has_uncomposited_frame)
    }

    /// Whether the lazy presenter still has active spring motion, scroll momentum, or an active `PoseOnly` `WheelEase` glide.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn retained_present_animating(&self) -> bool {
        rune_core::render_used::retained_layer_used() && (self.paint.present.as_deref().is_some_and(PresentBridge::is_animating) || self.wheel_ease_pose_active() || self.only_armed_chrome_opacity_tracks_active())
    }

    /// Next host wake deadline requested by `InlinePresenter`, or `None` when unused/idle.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn retained_present_wake_deadline(&self) -> Option<crate::time::Instant> {
        if !rune_core::render_used::retained_layer_used() { return None; }
        self.paint.present.as_deref().and_then(PresentBridge::next_wake_deadline)
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintRetainedPoseCoreExt {
    fn route_wheel_to_retained_pose_checked(&mut self, viewport_id: NodeId, new_offset: Vec2, residual_delta: Vec2, moved: bool) -> Result<(Vec2, Vec2), PoseRejectReason>;
    fn invalidate_pose_on_route(&mut self, reason: PoseRejectReason, authoritative_offset: Option<Vec2>, residual_delta: Vec2, rearm: bool);
    fn note_wheel_rejected_for_pose_impl(&mut self, reason: PoseRejectReason);
    fn route_programmatic_scroll_to_retained_pose_impl(&mut self, viewport_id: NodeId, new_offset: Vec2, moved: bool, no_structural_mutation: bool) -> bool;
    fn invalidate_pose_for_programmatic_scroll(&mut self);
    fn finish_retained_pose_wheel_burst_impl(&mut self);
    fn viewport_allows_lazy_pose_arm(&self, viewport_id: NodeId, new_offset: Vec2, content: &crate::present::RetainedLayerContent) -> bool;
    fn viewport_root_observers_clean(&self, viewport_idx: usize, target_y: Option<f64>) -> bool;
    fn node_declares_retained_layer(&self, viewport_id: NodeId) -> bool;
    fn viewport_allows_pose_only_scroll_impl(&self, viewport_id: NodeId) -> bool;
    fn can_pose_only_frame_with_options(&self, allow_touch_coast: bool, ignore_frame_poll_due: bool) -> Result<(), PoseRejectReason>;
    fn step_retained_pose_only_with_dt(&mut self, explicit_dt_s: Option<f64>, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason>;
    fn step_retained_pose_only_inner(&mut self, app: Option<&mut dyn crate::runtime::AppDriver>, explicit_dt_s: Option<f64>, target_size_px: [u32; 2], atlas_epoch: u64, binding_epoch: u64) -> Result<PosePlan, PoseRejectReason>;
    fn last_composited_present_frame_id(&self) -> Option<crate::present::FrameId>;
    fn present_pose_telemetry(&self) -> PoseTelemetry;
    fn has_post_composite_overlays(&self) -> bool;
    fn recomposite_retained_frame_into_instances(&mut self, bridge: &mut PresentBridge, frame: &crate::present::PresentedFrame) -> bool;
    fn step_retained_present_after_motion_impl(&mut self) -> bool;
    fn sync_retained_present_for_upload_impl(&mut self) -> bool;
    #[cfg(any(any(test, feature = "test-helpers"), target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
    fn wants_present_feedback(&self) -> bool;
    fn has_pending_present_confirmations(&self) -> bool;
    fn has_active_retained_layers(&self) -> bool;
    fn has_busy_retained_layers(&self) -> bool;
    fn has_uncomposited_retained_frame(&self) -> bool;
    fn retained_present_animating(&self) -> bool;
    fn retained_present_wake_deadline(&self) -> Option<crate::time::Instant>;
}
