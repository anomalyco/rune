//! Strictly lazy native window host integration for [`crate::present::PresentBridge`].
//!
//! Connects real swap-chain configure generations, display refresh rate, `FrameEncoded::presents_at()`
//! predicted deadlines, platform scanout confirmations / explicit compositor discards (macOS
//! Metal, Windows DXGI, Linux Wayland), and the 16-byte GPU pose-only fast path into the window's
//! lazy presenter. When a window has zero retained layers (`rt.paint.present.is_none()`), every
//! entry point returns on one null check with zero allocations, zero background threads, zero
//! platform feedback probes, and zero wakes.

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod lease;

use super::Host;
use crate::window::driver_bridge::DriverBridge;
use crate::PresentedOutcome;
use crate::compose::precheck_pose_arm_stream_for_scissor;
use crate::present::{FrameId, PosePlan, PoseRejectReason};
use crate::render::pose::StagedPoseOp;
use crate::time::Instant;

impl Host {
    /// Synchronizes display refresh rate, swap-chain surface generation, and coalesced background
    /// waker without CPU-splicing instances.
    #[inline]
    #[doc(hidden)] pub fn sync_retained_present_meta(&mut self) {
        if !rune_core::render_used::retained_layer_used() || !self.app.rt().paint.has_presenter() {
            return;
        }
        self.sync_retained_present_meta_cold();
    }

    #[cold]
    #[inline(never)]
    fn sync_retained_present_meta_cold(&mut self) {
        let (hz, swap_gen, feedback_capable) = match self.win.as_ref() {
            Some(l) => {
                #[cfg(target_os = "macos")]
                let fb = l.native.present.is_some() && l.native.present_log.is_some();
                #[cfg(not(target_os = "macos"))]
                let fb = self.frame_presented.wanted();
                (
                    super::draw::display_hz(l),
                    l.surface.is_some().then_some(l.swap_generation()),
                    fb,
                )
            }
            None => (None, None, false),
        };
        let wake = self.wake.clone();
        let rt = self.app.rt_mut();
        if let Some(bridge) = rt.paint.present.as_deref_mut() {
            bridge.attach_host_waker(&wake);
            bridge.set_host_supports_present_feedback(feedback_capable);
            if let Some(hz) = hz {
                bridge.set_refresh_hz(hz);
            }
            if let Some(sg) = swap_gen {
                bridge.sync_surface_swap_gen(sg);
            }
        }
    }

    /// Synchronizes display refresh rate, swap-chain surface generation, coalesced background
    /// waker, and any fresher `PresentedFrame` emitted by a background `ThreadedPresenter` right
    /// before GPU resource upload and damage planning.
    #[inline]
    #[doc(hidden)] pub fn sync_retained_present_before_render(&mut self) {
        if !rune_core::render_used::retained_layer_used() || !self.app.rt().paint.has_presenter() {
            return;
        }
        self.sync_retained_present_meta_cold();
        let _ = self.app.rt_mut().sync_retained_present_for_upload();
    }

    /// Executes one zero-rebuild pose-only runtime step on `Host`, latching exactly one
    /// `PresentedFrame` and returning its validated [`PosePlan`].
    #[inline]
    #[doc(hidden)] pub fn try_step_retained_pose_only(
        &mut self,
    ) -> Result<PosePlan, PoseRejectReason> {
        if !rune_core::render_used::retained_layer_used() {
            return Err(PoseRejectReason::NoArmedLayer);
        }
        self.try_step_retained_pose_only_cold()
    }

    #[cold]
    #[inline(never)]
    fn try_step_retained_pose_only_cold(&mut self) -> Result<PosePlan, PoseRejectReason> {
        self.sync_retained_present_meta();
        let compositor_draws_own = self.app.compositor_draws_own();
        let armed_meta = self
            .app
            .rt()
            .paint
            .present
            .as_deref()
            .and_then(|b| b.armed_pose_layer().map(|a| (a.layer_id, a.content_key)));
        let Some((target_size, has_alpha, gpu_ok, (atlas_epoch, binding_epoch))) = self
            .win
            .as_ref()
            .zip(self.gpu.as_ref())
            .map(|(l, (_, renderer))| {
                let sz = (l.config.width, l.config.height);
                let ok = sz.0 > 0
                    && sz.1 > 0
                    && armed_meta.is_some_and(|(lid, ck)| renderer.can_preflight_pose(lid, ck, sz));
                ([sz.0, sz.1], l.has_offscreen_pass(), ok, renderer.pose_epochs())
            })
        else {
            return Err(PoseRejectReason::SurfaceOrDeviceLost);
        };
        if has_alpha || compositor_draws_own {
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
        self.app.driver(|rt, drv| {
            rt.step_retained_pose_only_with_driver(drv, target_size, atlas_epoch, binding_epoch)
        })
    }

    /// Flushes strictly disjoint offscreen image shelf uploads ahead of a `PoseOnly` pass without
    /// disarming `PoseOnly`. Fails closed (retiring `pose_plan` so the frame takes the full commit
    /// path) whenever `dirty_images` may recreate/rebind a bound page texture, overlaps any armed
    /// instance's sampled slot, or changes renderer pose epochs / plan validity during upload.
    #[inline]
    #[doc(hidden)] pub fn flush_disjoint_images_for_pose(
        &mut self,
        pose_plan: &mut Option<PosePlan>,
    ) {
        if !rune_core::render_used::retained_layer_used() || pose_plan.is_none() {
            return;
        }
        self.flush_disjoint_images_for_pose_cold(pose_plan);
    }

    #[cold]
    #[inline(never)]
    fn flush_disjoint_images_for_pose_cold(&mut self, pose_plan: &mut Option<PosePlan>) {
        if self.app.rt().images.dirty_images().is_none() {
            return;
        }
        if !self.app.rt().dirty_images_safe_for_pose_only() {
            if let Some(plan) = pose_plan.take() {
                self.retire_failed_retained_frame(
                    plan.encoded_frame_id,
                    true,
                    PoseRejectReason::CompositorOrEffectPass,
                );
                self.app.rt_mut().reconcile_retired_pose_frame();
            }
            return;
        }
        let Some((gpu, renderer)) = self.gpu.as_mut() else {
            if let Some(plan) = pose_plan.take() {
                self.retire_failed_retained_frame(
                    plan.encoded_frame_id,
                    true,
                    PoseRejectReason::SurfaceOrDeviceLost,
                );
                self.app.rt_mut().reconcile_retired_pose_frame();
            }
            return;
        };
        let epochs_before = renderer.pose_epochs();
        let img_binds_before = renderer.armed_pose_image_binding_hash();
        let rt = self.app.rt_mut();
        renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
        let still_valid = renderer.pose_epochs() == epochs_before
            && renderer.armed_pose_image_binding_hash() == img_binds_before
            && rt.dirty_images_safe_for_pose_only()
            && pose_plan
                .as_ref()
                .is_some_and(|plan| renderer.can_execute_pose_plan(plan));
        if !still_valid && let Some(plan) = pose_plan.take() {
            self.retire_failed_retained_frame(
                plan.encoded_frame_id,
                true,
                PoseRejectReason::AtlasOrBindingChanged,
            );
            self.app.rt_mut().reconcile_retired_pose_frame();
        }
    }

    /// Validates and stages a [`PosePlan`] for `prepare_window_render`. Returns
    /// `(encoded_present_frame_id, pose_only_staged)`.
    ///
    /// When `pose_plan` is `Some` and the GPU renderer confirms its armed layout matches, skips
    /// CPU splicing and returns `pose_only_staged = true`. Otherwise retires the failed pose ID,
    /// disarms the renderer, and falls back to normal host sync so the full upload path draws the
    /// authoritative frame cleanly.
    #[inline]
    #[doc(hidden)] pub fn prepare_retained_pose_for_render(
        &mut self,
        pose_plan: Option<PosePlan>,
        size: (u32, u32),
        has_alpha: bool,
    ) -> (Option<FrameId>, bool) {
        if !rune_core::render_used::retained_layer_used() {
            return (None, false);
        }
        self.prepare_retained_pose_for_render_cold(pose_plan, size, has_alpha)
    }

    #[cold]
    #[inline(never)]
    fn prepare_retained_pose_for_render_cold(
        &mut self,
        pose_plan: Option<PosePlan>,
        size: (u32, u32),
        has_alpha: bool,
    ) -> (Option<FrameId>, bool) {
        let Some(plan) = pose_plan else {
            if let Some((_, renderer)) = self.gpu.as_mut() {
                renderer.clear_staged_pose();
            }
            self.sync_retained_present_before_render();
            return (self.app.rt().last_composited_present_frame_id(), false);
        };
        let compositor_draws_own = self.app.compositor_draws_own();
        let gpu_ready = !has_alpha
            && !compositor_draws_own
            && size.0 > 0
            && size.1 > 0
            && self
                .gpu
                .as_ref()
                .is_some_and(|(_, renderer)| renderer.can_execute_pose_plan(&plan));
        if gpu_ready && let Some((gpu, renderer)) = self.gpu.as_mut() {
            renderer.stage_pose_op_if_latched(&gpu.device, StagedPoseOp::PoseOnly(plan));
            return (Some(plan.encoded_frame_id), true);
        }
        let reason = if has_alpha || compositor_draws_own {
            PoseRejectReason::CompositorOrEffectPass
        } else {
            PoseRejectReason::AtlasOrBindingChanged
        };
        self.retire_failed_retained_frame(plan.encoded_frame_id, true, reason);
        self.app.rt_mut().reconcile_retired_pose_frame();
        self.sync_retained_present_before_render();
        (self.app.rt().last_composited_present_frame_id(), false)
    }

    /// Lazily stages [`StagedPoseOp::ArmAndDraw`] only when an actual wheel/trackpad scroll
    /// gesture requested arming (`bridge.wants_lazy_pose_arm()`) on one eligible direct
    /// source-over retained layer. Non-wheel UI rebuilds (typing, streaming, status ticks) leave
    /// `wants_lazy_pose_arm == false` so partial damage and `LoopOnly` fast paths stay untouched.
    #[inline]
    #[doc(hidden)] pub fn maybe_stage_arm_retained_pose(
        &mut self,
        size: (u32, u32),
        has_alpha: bool,
        has_dirty_images: bool,
        is_loop_frame: bool,
    ) -> bool {
        if !rune_core::render_used::retained_layer_used() {
            return false;
        }
        self.maybe_stage_arm_retained_pose_cold(size, has_alpha, has_dirty_images, is_loop_frame)
    }

    #[cold]
    #[inline(never)]
    fn maybe_stage_arm_retained_pose_cold(
        &mut self,
        size: (u32, u32),
        has_alpha: bool,
        has_dirty_images: bool,
        is_loop_frame: bool,
    ) -> bool {
        if is_loop_frame
            || !self.app.rt().has_active_retained_layers()
            || has_alpha
            || has_dirty_images
            || self.app.compositor_draws_own()
            || size.0 == 0
            || size.1 == 0
        {
            return false;
        }
        let rt = self.app.rt();
        if rt.has_pending_input()
            || rt.stale()
            || !rt.retained_scroll_observers_settled()
            || rt.has_continuous_pose_blocker()
            || rt.has_pending_frame_captures()
        {
            return false;
        }
        if !self.app.rt_mut().prepare_pose_arm_staging() {
            return false;
        }
        let rt = self.app.rt();
        let Some((gpu, renderer)) = self.gpu.as_mut() else {
            return false;
        };
        let (atlas_epoch, binding_epoch) = renderer.pose_epochs();
        let mut deferred_reason: Option<PoseRejectReason> = None;
        let arm_plan = rt.paint.present.as_deref().and_then(|bridge| {
            // Arm lazily on an actual wheel/scroll gesture or when a single opt-in
            // `independent_present` layer is actively animating, at most once per `base_stream_rev`.
            let wants_arm = bridge.wants_lazy_pose_arm()
                || (bridge.single_layer_wants_independent_present() && bridge.is_animating());
            if !wants_arm || bridge.already_attempted_arm_for_current_rev() {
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
                if let Err(reason) = precheck_pose_arm_stream_for_scissor(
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
            if renderer.is_armed_for(plan.layer_id, plan.content_key, rev, size)
                && bridge.armed_pose_layer().is_some()
            {
                return None;
            }
            Some((plan, rev))
        });
        let Some((plan, base_stream_rev)) = arm_plan else {
            if let Some(reason) = deferred_reason
                && let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut()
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
        renderer.stage_pose_op_if_latched(
            &gpu.device,
            StagedPoseOp::ArmAndDraw {
                plan,
                base_stream_rev,
            },
        );
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            bridge.mark_arm_attempted_for_current_rev();
        }
        true
    }

    /// Transitions a successfully submitted pose-only frame (`PosePending -> Armed`) using its
    /// exact prepared `encoded_frame_id`. Queued `Tx::after_presented` callbacks on the frame are
    /// claimed in `settle_window_frame` and delivered through the same drawable confirmation path
    /// (`apply_drawable_after_presented` / `apply_wayland_after_presented` / `NextTurn`) without
    /// vetoing `PoseOnly`.
    #[inline]
    #[doc(hidden)] pub fn note_retained_pose_submit_succeeded(
        &mut self,
        encoded_frame_id: FrameId,
    ) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        let submit = self
            .gpu
            .as_mut()
            .and_then(|(_, renderer)| renderer.take_last_pose_submit());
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
    #[doc(hidden)] pub fn retire_failed_retained_frame(
        &mut self,
        encoded_frame_id: FrameId,
        pose_only: bool,
        reason: PoseRejectReason,
    ) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        self.retire_failed_retained_frame_cold(encoded_frame_id, pose_only, reason);
    }

    #[cold]
    #[inline(never)]
    fn retire_failed_retained_frame_cold(
        &mut self,
        encoded_frame_id: FrameId,
        pose_only: bool,
        reason: PoseRejectReason,
    ) {
        if let Some((_, renderer)) = self.gpu.as_mut() {
            renderer.disarm_pose();
        }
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

    /// Stamps predicted scanout deadline (`FrameEncoded::presents_at()`) and records
    /// `(frame_seq, drawable_seq)` correlation for the exact prepared `present_frame_id`
    /// (never re-querying `latest_frame()` at settle).
    #[inline]
    #[doc(hidden)] pub fn note_retained_frame_encoded_id(
        &mut self,
        present_frame_id: Option<FrameId>,
        frame_seq: Option<u64>,
        drawable_seq: Option<u64>,
        presents_at: Option<Instant>,
    ) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        let Some(frame_id) = present_frame_id else {
            return;
        };
        let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() else {
            return;
        };
        bridge.note_host_frame_encoded_for_id(frame_id, frame_seq, drawable_seq, presents_at);
    }

    /// Applies completed platform scanout / discard outcomes (macOS Metal, Windows DXGI, or
    /// Linux Wayland `wp_presentation_feedback`) to correlated presenter `FrameId`s.
    #[inline]
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android"))
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn apply_retained_present_outcomes(
        &mut self,
        outcomes: &[(u64, PresentedOutcome)],
    ) {
        if !rune_core::render_used::retained_layer_used() || outcomes.is_empty() {
            return;
        }
        let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() else {
            return;
        };
        for &(drawable_seq, outcome) in outcomes {
            let _ = bridge.apply_drawable_outcome(drawable_seq, outcome);
        }
    }

    /// Copies waiting retained drawable sequences for Windows DXGI `GetFrameStatistics` polling.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn collect_waiting_retained_drawables(&self, out: &mut Vec<u64>) {
        out.clear();
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        if let Some(bridge) = self.app.rt().paint.present.as_deref() {
            bridge.extend_waiting_drawables(out);
        }
    }

    /// Clears orphaned in-flight drawable correlations when the surface resets, hides, or DXGI
    /// stops reporting scanout statistics (`DXGI_ERROR_UNSUPPORTED`).
    #[inline]
    #[doc(hidden)] pub fn clear_retained_present_pending(&mut self) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            bridge.clear_pending_confirmations();
        }
    }

    /// Notifies the lazy presenter of graphics device loss so stale-device hit-test frames are
    /// invalidated and an authoritative snapshot is requested upon recovery.
    #[inline]
    #[doc(hidden)] pub fn note_retained_present_device_lost(&mut self) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        if let Some((_, renderer)) = self.gpu.as_mut() {
            renderer.disarm_pose();
        }
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            bridge.notify_device_lost();
        }
    }

    /// Next required wake deadline from `InlinePresenter`, or `None` when unused or settled.
    #[inline]
    #[doc(hidden)] pub fn retained_present_wake_deadline(&self) -> Option<Instant> {
        if !rune_core::render_used::retained_layer_used() {
            return None;
        }
        self.app.rt().retained_present_wake_deadline()
    }

    /// Returns the snapped translation of the single live retained layer for `frame_id`, used to
    /// tag `FrameEncoded::presented_translation` on host-drawn frames (such as the pre-pause frame).
    #[inline]
    #[doc(hidden)] pub fn retained_present_translation(
        &self,
        frame_id: Option<FrameId>,
    ) -> Option<rune_motion::Vec2> {
        if !rune_core::render_used::retained_layer_used() {
            return None;
        }
        let fid = frame_id?;
        let bridge = self.app.rt().paint.present.as_deref()?;
        if bridge.contents.len() != 1 {
            return None;
        }
        let layer_id = bridge.contents[0].layer_id;
        Some(bridge.frame(fid)?.layer(layer_id)?.snapped_translation)
    }

    /// Shuts down and drops any active lazy presenter (joining any native worker thread cleanly).
    #[inline]
    #[doc(hidden)] pub fn shutdown_retained_present(&mut self) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        self.shutdown_retained_present_cold();
    }

    #[cold]
    #[inline(never)]
    fn shutdown_retained_present_cold(&mut self) {
        #[cfg(target_os = "macos")]
        self.revoke_metal_pose_lease_for_drop();
        if let Some((_, renderer)) = self.gpu.as_mut() {
            renderer.disarm_pose();
        }
        if let Some(mut bridge) = self.app.rt_mut().paint.present.take() {
            bridge.shutdown();
        }
    }
}
