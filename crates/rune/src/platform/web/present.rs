//! Strictly lazy web host integration for [`crate::present::PresentBridge`] (`InlinePresenter`)
//! and the 16-byte GPU pose-only retained scroll fast path across WebGPU and WebGL2.
//!
//! When a page or island has zero opt-in retained layers (`rt.paint.present.is_none()`), every
//! entry point returns on one null check with zero allocations, zero extra GPU buffers, and zero
//! frame-time cost.

use rune_runtime_paint::paint_ext::PaintRetainedLatchCoreExt as _;
use super::{
    Running,
    gpu::Draw,
    web_math::present::{WebPoseArmGate, can_attempt_web_pose_arm},
};
use crate::present::{FrameId, PosePlan, PoseRejectReason};
use crate::render::pose::StagedPoseOp;
use crate::time::Instant;

impl Running {
    /// Synchronizes the canvas surface's configure generation with the lazy `InlinePresenter`
    /// without CPU-splicing instances.
    #[inline]
    pub(super) fn sync_retained_present_meta(&mut self) {
        if !self.app.rt().paint.has_presenter() {
            return;
        }
        let swap_gen = self.draw.gpu().map(super::gpu::GpuSide::surface_generation);
        if let Some(sg) = swap_gen
            && let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut()
        {
            bridge.sync_surface_swap_gen(sg);
        }
    }

    /// Synchronizes surface generation and any fresher `PresentedFrame` right before GPU resource
    /// upload and damage planning.
    #[inline]
    pub(super) fn sync_retained_present_before_render(&mut self) {
        if !self.app.rt().paint.has_presenter() {
            return;
        }
        self.sync_retained_present_meta();
        let _ = self.app.rt_mut().sync_retained_present_for_upload();
    }

    /// Executes one zero-rebuild pose-only runtime step on a web `Draw::Gpu` canvas, latching
    /// exactly one `PresentedFrame` and returning its validated [`PosePlan`].
    pub(super) fn try_step_retained_pose_only(
        &mut self,
        now: Instant,
    ) -> Result<PosePlan, PoseRejectReason> {
        self.sync_retained_present_meta();
        let compositor_draws_own = self.app.compositor_draws_own();
        let armed_meta = self
            .app
            .rt()
            .paint
            .present
            .as_deref()
            .and_then(|b| b.armed_pose_layer().map(|a| (a.layer_id, a.content_key)));
        let Draw::Gpu(side) = &self.draw else {
            return Err(PoseRejectReason::SurfaceOrDeviceLost);
        };
        let sz = (side.config.width, side.config.height);
        let target_size = [sz.0, sz.1];
        let checking_gpu = side.renderer.checking_gpu();
        let gpu_lost = side.gpu.is_lost();
        let gpu_ok = sz.0 > 0
            && sz.1 > 0
            && armed_meta.is_some_and(|(lid, ck)| side.renderer.can_preflight_pose(lid, ck, sz));
        let (atlas_epoch, binding_epoch) = side.renderer.pose_epochs();
        if gpu_lost {
            self.app
                .rt_mut()
                .invalidate_armed_pose_from_host(PoseRejectReason::SurfaceOrDeviceLost);
            return Err(PoseRejectReason::SurfaceOrDeviceLost);
        }
        if compositor_draws_own || checking_gpu {
            self.app
                .rt_mut()
                .invalidate_armed_pose_from_host(PoseRejectReason::CompositorOrEffectPass);
            return Err(PoseRejectReason::CompositorOrEffectPass);
        }
        if !gpu_ok {
            self.app
                .rt_mut()
                .invalidate_armed_pose_from_host(PoseRejectReason::AtlasOrBindingChanged);
            return Err(PoseRejectReason::AtlasOrBindingChanged);
        }
        let gap = now
            .saturating_duration_since(self.clock.last())
            .as_secs_f64();
        let dt_s = crate::frame::clock::split(gap, true).total();
        self.app.rt_mut().step_retained_pose_only_with_coast(
            dt_s,
            target_size,
            atlas_epoch,
            binding_epoch,
        )
    }

    /// Validates and stages a [`PosePlan`] for `prepare_render`. Returns
    /// `(encoded_present_frame_id, pose_only_staged)`.
    ///
    /// When `pose_plan` is `Some` and the GPU renderer confirms its armed layout matches, stages
    /// `StagedPoseOp::PoseOnly(plan)` and returns `pose_only_staged = true`. Otherwise retires
    /// the failed pose ID, disarms the renderer, reconciles the full paint stream, and falls back
    /// cleanly to the standard upload path.
    pub(super) fn prepare_retained_pose_for_render(
        &mut self,
        pose_plan: Option<PosePlan>,
        size: (u32, u32),
    ) -> (Option<FrameId>, bool) {
        let Some(plan) = pose_plan else {
            if let Some(side) = self.draw.gpu_mut() {
                side.renderer.clear_staged_pose();
            }
            self.sync_retained_present_before_render();
            return (self.app.rt().last_composited_present_frame_id(), false);
        };
        let compositor_draws_own = self.app.compositor_draws_own();
        let gpu_ready = !compositor_draws_own
            && size.0 > 0
            && size.1 > 0
            && matches!(
                &self.draw,
                Draw::Gpu(side)
                    if !side.gpu.is_lost()
                        && !side.renderer.checking_gpu()
                        && side.renderer.can_execute_pose_plan(&plan)
            );
        if gpu_ready && let Draw::Gpu(side) = &mut self.draw {
            side.renderer
                .stage_pose_op_if_latched(&side.gpu.device, StagedPoseOp::PoseOnly(plan));
            return (Some(plan.encoded_frame_id), true);
        }
        let reason = if matches!(&self.draw, Draw::Gpu(side) if side.gpu.is_lost()) {
            PoseRejectReason::SurfaceOrDeviceLost
        } else if compositor_draws_own
            || matches!(&self.draw, Draw::Gpu(side) if side.renderer.checking_gpu())
        {
            PoseRejectReason::CompositorOrEffectPass
        } else {
            PoseRejectReason::AtlasOrBindingChanged
        };
        self.retire_failed_retained_frame(plan.encoded_frame_id, true, reason);
        self.app.rt_mut().reconcile_retired_pose_frame();
        self.sync_retained_present_before_render();
        (self.app.rt().last_composited_present_frame_id(), false)
    }

    /// Lazily stages [`StagedPoseOp::ArmAndDraw`] on `side` when an actual wheel/scroll gesture
    /// requested arming on one eligible direct source-over retained layer.
    pub(super) fn maybe_stage_arm_retained_pose_on(
        side: &mut super::gpu::GpuSide,
        rt: &mut crate::runtime::RuntimeCore,
        compositor_draws_own: bool,
        size: (u32, u32),
        has_dirty_images: bool,
        is_loop_frame: bool,
    ) -> bool {
        if side.gpu.is_lost() {
            return false;
        }
        if !can_attempt_web_pose_arm(WebPoseArmGate {
            is_loop_frame,
            has_active_retained: rt.has_active_retained_layers(),
            has_dirty_images,
            compositor_draws_own,
            checking_gpu: side.renderer.checking_gpu(),
            surface_size: size,
            has_surfaces: !rt.surfaces.is_empty(),
            has_element_shaders: !rt.paint.element_shaders().is_empty(),
            has_layer_masks: !rt.paint.layer_masks().is_empty(),
            has_materials: !rt.paint.materials().is_empty(),
            has_continuous_pose_blocker: rt.has_continuous_pose_blocker(),
            has_pending_captures: rt.has_pending_frame_captures(),
            has_pending_input_or_stale: rt.has_pending_input()
                || rt.stale()
                || !rt.retained_scroll_observers_settled(),
        }) {
            return false;
        }
        if !rt.prepare_pose_arm_staging() {
            return false;
        }
        let (atlas_epoch, binding_epoch) = side.renderer.pose_epochs();
        let mut deferred_reason: Option<PoseRejectReason> = None;
        let arm_plan = rt.paint.present.as_deref().and_then(|bridge| {
            if !bridge.wants_lazy_pose_arm() || bridge.already_attempted_arm_for_current_rev() {
                return None;
            }
            let frame = bridge.latest_frame()?;
            let plan = match bridge.plan_arm_single_layer(
                &frame,
                [size.0, size.1],
                atlas_epoch,
                binding_epoch,
            ) {
                Ok((_, plan)) => plan,
                Err(reason) => {
                    deferred_reason = Some(reason);
                    return None;
                }
            };
            if let Some(content) = bridge.contents.first() {
                let z_slot = content.z_slot.min(bridge.base_instances.len());
                if let Err(reason) = crate::compose::precheck_pose_arm_stream_for_scissor(
                    &bridge.base_instances[..z_slot],
                    &content.instances,
                    &bridge.base_instances[z_slot..],
                    Some(plan.scissor_px),
                ) {
                    deferred_reason = Some(reason);
                    return None;
                }
            }
            let rev = bridge.base_stream_rev();
            if side
                .renderer
                .is_armed_for(plan.layer_id, plan.content_key, rev, size)
                && bridge.armed_pose_layer().is_some()
            {
                return None;
            }
            Some((plan, rev))
        });
        let Some((plan, base_stream_rev)) = arm_plan else {
            if let Some(reason) = deferred_reason
                && let Some(bridge) = rt.paint.present.as_deref_mut()
            {
                bridge.record_pose_rejection(reason);
                if matches!(
                    reason,
                    PoseRejectReason::OutsidePaintedCoverage
                        | PoseRejectReason::NoArmedLayer
                        | PoseRejectReason::AtlasOrBindingChanged
                        | PoseRejectReason::GenerationMismatch
                ) {
                    bridge.note_arm_deferred_for_current_rev();
                } else {
                    bridge.note_arm_failed_for_current_rev();
                }
            }
            return false;
        };
        side.renderer.stage_pose_op_if_latched(
            &side.gpu.device,
            StagedPoseOp::ArmAndDraw {
                plan,
                base_stream_rev,
            },
        );
        if let Some(bridge) = rt.paint.present.as_deref_mut() {
            bridge.mark_arm_attempted_for_current_rev();
        }
        true
    }

    /// Transitions a successfully submitted pose-only frame (`PosePending -> Armed`) using its
    /// exact prepared `encoded_frame_id`.
    #[inline]
    pub(super) fn note_retained_pose_submit_succeeded(&mut self, encoded_frame_id: FrameId) {
        let submit = self
            .draw
            .gpu_mut()
            .and_then(|side| side.renderer.take_last_pose_submit());
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            match submit {
                Some(stats) => {
                    bridge.note_pose_submit_succeeded_with_stats(encoded_frame_id, stats);
                }
                None => bridge.note_pose_submit_succeeded(encoded_frame_id),
            }
        }
    }

    /// Retires an abandoned or failed prepared frame (`encoded_frame_id`) without ever settling it.
    #[inline]
    pub(super) fn retire_failed_retained_frame(
        &mut self,
        encoded_frame_id: FrameId,
        pose_only: bool,
        reason: PoseRejectReason,
    ) {
        self.disarm_gpu_pose();
        let transient_rearm = pose_only
            && matches!(
                reason,
                PoseRejectReason::SubmitFailed | PoseRejectReason::AtlasOrBindingChanged
            );
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            if pose_only {
                bridge.note_pose_submit_failed(encoded_frame_id, reason);
                if transient_rearm {
                    bridge.request_same_gesture_rearm();
                } else {
                    bridge.clear_lazy_pose_arm();
                }
            } else {
                let _ = bridge.mark_discarded(encoded_frame_id);
                bridge.retire_gpu_frame(encoded_frame_id);
            }
        }
        if pose_only {
            self.app.rt_mut().clear_retained_pose_chrome_watch();
        }
    }

    /// Correlates a presented web frame (`frame_seq`) and retires its GPU resource fence while
    /// keeping `FrameStatus::Submitted` (browsers expose no hardware scanout timestamp, matching
    /// `PresentedOutcome::Presented(None)`).
    #[inline]
    pub(super) fn note_retained_frame_presented(
        &mut self,
        present_frame_id: Option<FrameId>,
        frame_seq: Option<u64>,
    ) {
        let Some(frame_id) = present_frame_id else {
            return;
        };
        let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() else {
            return;
        };
        bridge.note_host_frame_encoded_for_id(frame_id, frame_seq, None, None);
        bridge.retire_gpu_frame(frame_id);
    }

    /// Drops any armed GPU pose buffers/bind groups on `GpuSide` without touching `PresentBridge`.
    #[inline]
    pub(super) fn disarm_gpu_pose(&mut self) {
        if let Some(side) = self.draw.gpu_mut() {
            side.renderer.disarm_pose();
        }
    }

    /// Clears pending host frame correlations (for example when hiding a tab) and wakes
    /// `about_to_wait` via `Wake::SyncTimer` so raw DOM hides arm `ControlFlow::WaitUntil`
    /// immediately without mutating app state.
    #[inline]
    pub(super) fn clear_retained_present_pending(&mut self) {
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            bridge.clear_pending_confirmations();
        }
        self.proxy.send_event(super::Wake::SyncTimer).ok();
    }

    /// Invalidates the lazy presenter on WebGPU device loss, WebGL2 context loss, or CPU fallback
    /// so stale-device hit-test frames are cleared and an authoritative snapshot is requested on
    /// recovery.
    #[inline]
    pub(super) fn note_retained_present_device_lost(&mut self) {
        self.disarm_gpu_pose();
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            bridge.notify_device_lost();
        }
    }

    /// Shuts down and drops any active lazy presenter on page close or terminal GPU loss.
    #[inline]
    pub(super) fn shutdown_retained_present(&mut self) {
        self.disarm_gpu_pose();
        if let Some(mut bridge) = self.app.rt_mut().paint.present.take() {
            bridge.shutdown();
        }
    }

    /// Earliest pending wake deadline in seconds since `rt.wall_start`, merging runtime timers,
    /// in-canvas subwindows, and `InlinePresenter` motion/momentum ticks.
    pub(super) fn merged_wake_deadline(&self) -> Option<f64> {
        let rt = self.app.rt();
        let present_deadline = rt.retained_present_wake_deadline().and_then(|due| {
            let start = rt.wall_start?;
            Some(due.saturating_duration_since(start).as_secs_f64())
        });
        [
            rt.wake_deadline(),
            self.in_canvas.earliest_deadline(),
            present_deadline,
        ]
        .into_iter()
        .flatten()
        .min_by(f64::total_cmp)
    }

    /// Evaluates [`super::web_math::present::decide_web_frame_path`] at `WebFrameHost::gate`,
    /// recording exact rejection telemetry whenever an active retained layer falls back to `Full`.
    pub(super) fn evaluate_pose_gate(
        &mut self,
        touch: super::web_math::present::WebFrameTouch,
    ) -> super::web_math::present::WebFrameDecision {
        use super::web_math::present::{
            WebFrameDecision, WebFrameTouch, WebPoseGate, decide_web_frame_path_with_loop,
        };
        let has_active_retained = self.app.rt().has_active_retained_layers();
        let has_busy_retained = self.app.rt().has_busy_retained_layers();
        let (checking_gpu, srgb_matches) = match &self.draw {
            Draw::Gpu(side) => (
                side.renderer.checking_gpu(),
                side.renderer.srgb_blend() == self.app.rt().srgb_blend(),
            ),
            _ => (false, false),
        };
        let runtime_pose = if has_active_retained {
            self.app.rt().can_pose_only_frame_with_touch_coast()
        } else {
            Err(PoseRejectReason::NoArmedLayer)
        };
        let compositor_draws_own = self.app.compositor_draws_own();
        let compositor_animating = self.app.compositor_animating();
        let in_canvas_dirty = self.in_canvas.wants_redraw()
            || self.in_canvas.manager.needs_composite_redraw()
            || self.in_canvas.has_live_pending();
        let has_pending_native_view_focus = self.native_views.has_pending_focus_events();
        let decision = decide_web_frame_path_with_loop(
            WebPoseGate {
                draw: self.draw.kind(),
                touch,
                has_active_retained,
                runtime_allows_pose: runtime_pose.is_ok(),
                checking_gpu,
                compositor_draws_own,
                compositor_animating,
                srgb_matches,
                in_canvas_dirty,
            },
            has_busy_retained,
            has_pending_native_view_focus,
        );
        if has_active_retained && decision != WebFrameDecision::PoseOnly {
            self.app.rt_mut().record_pose_gate_rejection(
                touch.is_scroll_only(),
                touch == WebFrameTouch::Full,
                runtime_pose,
                false,
                compositor_draws_own
                    || compositor_animating
                    || !srgb_matches
                    || checking_gpu
                    || in_canvas_dirty,
            );
        }
        decision
    }

    /// Next required wake deadline from `InlinePresenter`, or `None` when unused or settled.
    #[inline]
    #[allow(dead_code)]
    pub(super) fn retained_present_wake_deadline(&self) -> Option<Instant> {
        self.app.rt().retained_present_wake_deadline()
    }
}
