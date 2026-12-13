//! Painted-coverage capture, wheel-to-pose routing (strictly after owner/axis/phase/scroll-chain
//! resolution), and zero-rebuild pose-only stepping for [`crate::present::PresentBridge`].

use rune_motion::{NodeId, Vec2};

use super::fallback::apply_composite_shifts;
use super::virtual_window::coverage_allows_refill_arm;
use crate::present::{
    PosePlan, PoseRejectReason, PoseTelemetry, PresentBridge, PresentRect, PropertyUpdate,
};
use crate::runtime::RuntimeCore;

impl RuntimeCore {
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
    #[inline]
    pub(in crate::runtime) fn route_wheel_to_retained_pose(
        &mut self,
        viewport_id: NodeId,
        new_offset: Vec2,
        residual_delta: Vec2,
        moved: bool,
    ) -> bool {
        self.route_wheel_to_retained_pose_checked(viewport_id, new_offset, residual_delta, moved)
            .is_ok()
    }

    pub(super) fn route_wheel_to_retained_pose_checked(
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
        let Some(armed) = bridge.armed_pose_layer().copied() else {
            if !bridge.contents.iter().any(|c| c.root_node == viewport_id)
                && !self.node_declares_retained_layer(viewport_id)
            {
                return Err(PoseRejectReason::NoArmedLayer);
            }
            let can_lazy_arm = !self.has_continuous_pose_blocker_for(Some(viewport_id))
                && bridge.contents.len() == 1
                && bridge.contents[0].root_node == viewport_id
                && self.viewport_allows_lazy_pose_arm(viewport_id, new_offset, &bridge.contents[0]);
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                if can_lazy_arm {
                    bridge.request_lazy_pose_arm();
                }
                bridge.record_pose_rejection(PoseRejectReason::NoArmedLayer);
            }
            return Err(PoseRejectReason::NoArmedLayer);
        };

        let now_s = self.present_clock_s();
        if armed.root_node != viewport_id {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                bridge.clear_lazy_pose_arm();
                let _ = bridge.invalidate_pose(
                    PoseRejectReason::ScrollChainHandoff,
                    Some(new_offset),
                    residual_delta,
                );
            }
            return Err(PoseRejectReason::ScrollChainHandoff);
        }

        if let Err(reason) = self.verify_armed_virtual_window_live(&armed, Some(scroll_f64)) {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                if reason == PoseRejectReason::OutsidePaintedCoverage {
                    bridge.request_same_gesture_rearm();
                } else {
                    bridge.clear_lazy_pose_arm();
                }
                let auth =
                    (reason == PoseRejectReason::OutsidePaintedCoverage).then_some(new_offset);
                let _ = bridge.invalidate_pose(reason, auth, residual_delta);
            }
            return Err(reason);
        }

        // Preserve scrollbar, stick-bottom, virtual-list, scroll-snap, and scroll notification
        // semantics: if the viewport needs UI/chrome updates on scroll, take the full path cleanly.
        if !self.viewport_allows_pose_only_scroll(viewport_id) {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                bridge.clear_lazy_pose_arm();
                let _ = bridge.invalidate_pose(
                    PoseRejectReason::UnsupportedSubtree,
                    Some(new_offset),
                    residual_delta,
                );
            }
            return Err(PoseRejectReason::UnsupportedSubtree);
        }

        // Verify the target scroll offset stays wholly inside painted coverage.
        if !armed
            .painted_coverage
            .covers_scroll_offset(new_offset, armed.base_bounds.size())
        {
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                bridge.record_pose_wheel_frame();
                bridge.request_same_gesture_rearm();
                let _ = bridge.invalidate_pose(
                    PoseRejectReason::OutsidePaintedCoverage,
                    Some(new_offset),
                    residual_delta,
                );
            }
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

    /// Records a wheel-handler, modifier, cancellation, or notched-glide rejection when an armed
    /// retained pose layer exists so telemetry accounts for every wheel frame.
    #[inline]
    pub(in crate::runtime) fn note_wheel_rejected_for_pose(&mut self, reason: PoseRejectReason) {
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

    /// Schedules a trailing full-frame hover refresh (and passive HUD shape flush when any
    /// passive versioned shape was deferred across `PoseOnly`) when a pose-only scroll burst ends.
    pub(in crate::runtime) fn finish_retained_pose_wheel_burst(&mut self) {
        let needs_hover = self.paint.present.as_deref_mut().is_some_and(|b| {
            b.set_pending_pose_wheel(false);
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
    pub(super) fn viewport_allows_lazy_pose_arm(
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
            && (chrome.snapshot_vertical_native(self.now_clock()).is_none()
                || self.scroll_chrome_animating(viewport_idx))
        {
            return false;
        }
        true
    }

    /// Returns `true` when `viewport_id` declares a `.retained_layer(...)` (even if currently
    /// in pass-through rather than present in `bridge.contents`).
    #[inline]
    pub(super) fn node_declares_retained_layer(&self, viewport_id: NodeId) -> bool {
        self.tree
            .node_index
            .get(&viewport_id)
            .and_then(|&vi| self.tree.nodes.get(vi))
            .and_then(|n| n.cold.get())
            .and_then(|c| c.retained_layer.as_deref())
            .is_some()
    }

    /// Returns `true` when viewport `viewport_id` has no unsupported virtual list, stick-bottom,
    /// scroll-snap, or scroll-observer callbacks requiring a full UI pass.
    pub(super) fn viewport_allows_pose_only_scroll(&self, viewport_id: NodeId) -> bool {
        let Some(&i) = self.tree.node_index.get(&viewport_id) else {
            return false;
        };
        self.viewport_root_observers_clean(i, None)
            && self.eligible_virtual_list_for_viewport(i).is_ok()
    }

    /// Checks whether the runtime has zero unrelated pending work so a `PoseOnly` frame may run
    /// without swallowing commits, input, live updates, effects, native surfaces, or overlays.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn can_pose_only_frame(&self) -> Result<(), PoseRejectReason> {
        self.can_pose_only_frame_with_options(false, false)
    }

    /// Like [`Self::can_pose_only_frame`], also admitting a single armed touch-coasting fling
    /// (`TouchScroll::Coasting` with `AnimSource::SCROLL` only) for hosts stepping coast via
    /// [`Self::step_retained_pose_only_with_coast`].
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn can_pose_only_frame_with_touch_coast(&self) -> Result<(), PoseRejectReason> {
        self.can_pose_only_frame_with_options(true, false)
    }

    pub(super) fn can_pose_only_frame_with_options(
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
        let bridge_ready = bridge.can_take_pose_only_frame();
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
        if !bridge_ready && !coast_pose && !wheel_pose {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        if let Some(armed) = bridge.armed_pose_layer() {
            self.verify_armed_virtual_window_live(armed, None)?;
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
            || !self.pose_chrome_effect_rects_clear(None)
            || !self.paint.backdrop_filters.is_empty()
            || !self.paint.materials.is_empty()
            || !self.images.dirty_images().is_none()
        {
            return Err(PoseRejectReason::CompositorOrEffectPass);
        }
        if self.animating && !bridge.is_animating() && !coast_pose && !wheel_pose {
            let sources = self.motion.anim_sources();
            let only_exempt_paced = sources != 0
                && self.paced_loops_exempt_for_pose_frame(now_clock)
                && (sources & !super::wheel_pose::PACED_LOOP_ANIM_SOURCES) == 0;
            if !only_exempt_paced {
                return Err(PoseRejectReason::UnrelatedDirtyOrCommit);
            }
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
        self.step_retained_pose_only_with_dt(None, target_size_px, atlas_epoch, binding_epoch)
    }

    pub(super) fn step_retained_pose_only_with_dt(
        &mut self,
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
        let wheel_step = if step_wheel {
            self.advance_wheel_ease_for_pose(explicit_dt_s)?
        } else {
            None
        };
        if let Some(armed) = self
            .paint
            .present
            .as_deref()
            .and_then(PresentBridge::armed_pose_layer)
            .copied()
            && let Err(reason) = self.verify_armed_virtual_window_live(&armed, None)
        {
            if let Some(ws) = wheel_step {
                self.rollback_wheel_ease_pose(ws.rollback, reason, true, true);
                return Err(reason);
            }
            if let Some(bridge) = self.paint.present.as_deref_mut() {
                if reason == PoseRejectReason::OutsidePaintedCoverage {
                    bridge.request_same_gesture_rearm();
                } else {
                    bridge.clear_lazy_pose_arm();
                }
                let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
            }
            return Err(reason);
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
        self.paint.present = Some(bridge);
        match res {
            Ok(plan) => {
                if let Some(rewind) = self.motion.rewind() {
                    rewind.mark_needs_resync();
                }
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

    #[inline]
    pub(super) fn has_post_composite_overlays(&self) -> bool {
        !self.motion.flights().is_empty()
            || !self.motion.flying.is_empty()
            || crate::app_drag::peek_global().is_some()
    }

    /// Advances presenter motion after `step_motion` without rebuilding `view()` or re-running
    /// `build()` when `idle_paint` skipped the full paint pass (unless a text flight or in-app
    /// drag preview must paint above the composed stream).
    pub(in crate::runtime) fn step_retained_present_after_motion(&mut self) -> bool {
        let Some(mut bridge) = self.paint.present.take() else {
            return false;
        };
        let already_built = bridge.take_built_this_frame();
        if !already_built && bridge.has_active_layers() {
            let now_s = if self.wall_start.is_none() {
                self.clock
            } else {
                bridge.wall_now_s()
            };
            if let Some(frame) = bridge.sample_or_latest(now_s)
                && Some(frame.frame_id) != bridge.last_composited_frame_id()
            {
                if self.has_post_composite_overlays()
                    || !self.paint.host_dot_cycles.is_empty()
                    || !self.paint.layer_drop_shadows.is_empty()
                    || self.paint.pixel_snap.easing()
                {
                    self.paint.present = Some(bridge);
                    self.build();
                    return self
                        .paint
                        .present
                        .as_deref()
                        .is_some_and(PresentBridge::is_animating);
                }
                let prev_fp = bridge.shifts.fingerprint();
                if bridge.recomposite_from_base(
                    &frame,
                    &mut self.instances,
                    &mut self.marks,
                    &mut self.hit.overlay_hits,
                    self.track_marks,
                ) {
                    apply_composite_shifts(
                        &bridge,
                        &mut self.surfaces,
                        &mut self.paint.element_shaders,
                        &mut self.paint.layer_masks,
                    );
                    self.paint.keep.cycles.bump_paint();
                    self.paint.fast.invalidate_upload_prefix();
                    if bridge.shifts.fingerprint() != prev_fp {
                        self.paint.keep.cycles.mark_retained_conflict();
                    }
                    self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
                    let pos = self.pointer.pos;
                    self.paint.present = Some(bridge);
                    self.sync_captured_drawn_rects_for_frame(&frame, None);
                    if let Some((x, y)) = pos {
                        self.refresh_hover_for_build(x, y);
                    }
                    return self
                        .paint
                        .present
                        .as_deref()
                        .is_some_and(PresentBridge::is_animating);
                }
                self.paint.present = Some(bridge);
                self.paint.keep.off_once = true;
                self.build();
                return self
                    .paint
                    .present
                    .as_deref()
                    .is_some_and(PresentBridge::is_animating);
            }
        }
        let animating = bridge.is_animating();
        self.paint.present = Some(bridge);
        animating
    }

    /// Re-composites the latest `PresentedFrame` straight into `self.instances` when the native
    /// host pulls a fresher background frame right before GPU upload.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn sync_retained_present_for_upload(&mut self) -> bool {
        if self.has_post_composite_overlays()
            || self.commit.relayout
            || self.paint.pixel_snap.easing()
        {
            return false;
        }
        let Some(mut bridge) = self.paint.present.take() else {
            return false;
        };
        let now_s = if self.wall_start.is_none() {
            self.clock
        } else {
            bridge.wall_now_s()
        };
        if bridge.has_active_layers()
            && let Some(frame) = bridge.sample_or_latest(now_s)
            && Some(frame.frame_id) != bridge.last_composited_frame_id()
        {
            if (!self.paint.host_dot_cycles.is_empty() || !self.paint.layer_drop_shadows.is_empty())
                && self.tree.built
                && self.tree.built_matches()
            {
                self.paint.present = Some(bridge);
                self.build();
                return true;
            }
            let prev_fp = bridge.shifts.fingerprint();
            if bridge.recomposite_from_base(
                &frame,
                &mut self.instances,
                &mut self.marks,
                &mut self.hit.overlay_hits,
                self.track_marks,
            ) {
                apply_composite_shifts(
                    &bridge,
                    &mut self.surfaces,
                    &mut self.paint.element_shaders,
                    &mut self.paint.layer_masks,
                );
                self.paint.keep.cycles.bump_paint();
                self.paint.fast.invalidate_upload_prefix();
                if bridge.shifts.fingerprint() != prev_fp {
                    self.paint.keep.cycles.mark_retained_conflict();
                }
                self.tree.hit_geom_gen = self.tree.hit_geom_gen.wrapping_add(1);
                self.paint.present = Some(bridge);
                self.sync_captured_drawn_rects_for_frame(&frame, None);
                return true;
            }
            if self.tree.built && self.tree.built_matches() {
                self.paint.present = Some(bridge);
                self.paint.keep.off_once = true;
                self.build();
                return true;
            }
        }
        self.paint.present = Some(bridge);
        false
    }

    /// Whether the window has live retained layers and therefore requests platform scanout
    /// confirmation (`false` with zero cost on ordinary windows).
    #[cfg(any(
        test,
        target_os = "windows",
        all(unix, not(target_os = "ios"), not(target_os = "android"))
    ))]
    #[inline]
    pub(crate) fn wants_present_feedback(&self) -> bool {
        self.paint.has_active_retained_layers()
    }

    /// Whether any submitted retained frame is still awaiting a platform scanout timestamp.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_pending_present_confirmations(&self) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(PresentBridge::has_pending_confirmations)
    }

    /// Whether any eligible retained layer is currently live.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_active_retained_layers(&self) -> bool {
        self.paint.has_active_retained_layers()
    }

    /// Whether retained presentation is currently animating, dirty/uncomposited, mid-capture, or manually driven.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_busy_retained_layers(&self) -> bool {
        self.paint.has_busy_retained_layers() || self.wheel_ease_pose_active()
    }

    /// Whether a newer `PresentedFrame` has not yet been composited into `self.instances`.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn has_uncomposited_retained_frame(&self) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(PresentBridge::has_uncomposited_frame)
    }

    /// Whether the lazy presenter still has active spring motion, scroll momentum, or an active
    /// `PoseOnly` `WheelEase` glide.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn retained_present_animating(&self) -> bool {
        self.paint
            .present
            .as_deref()
            .is_some_and(PresentBridge::is_animating)
            || self.wheel_ease_pose_active()
    }

    /// Next host wake deadline requested by `InlinePresenter`, or `None` when unused/idle.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn retained_present_wake_deadline(&self) -> Option<crate::time::Instant> {
        self.paint
            .present
            .as_deref()
            .and_then(PresentBridge::next_wake_deadline)
    }
}
