//! macOS `Host` lifecycle wiring for the exclusive revocable Metal `PoseOnly` presentation lease.

use std::sync::Arc;

use super::{LeaseDrainBatch, PoseLeaseCore, apply_lease_drain_records};
use crate::present::PresentBridge;
#[cfg(all(feature = "metal-backend", not(feature = "test-gpu-noop")))]
use super::{LeaseAcquireResult, LeaseGateInputs, available_lease_permits, can_grant_lease};
#[cfg(all(feature = "metal-backend", not(feature = "test-gpu-noop")))]
use crate::present::{
    PoseFastPathEffect, PoseFastPathEvent, PoseFastPathState, PoseFrameInput, PoseTelemetry,
    step_pose_fast_path,
};

#[cfg(all(feature = "metal-backend", not(feature = "test-gpu-noop")))]
#[doc(hidden)] pub struct MetalLeaseResources {
    surface: rune_gpu::MetalSurfaceLease,
    encoder: rune_render_core::pose::PoseLeaseEncoder,
    present_log: Arc<crate::frame::present_time::metal::Log>,
}

#[cfg(all(feature = "metal-backend", not(feature = "test-gpu-noop")))]
#[doc(hidden)] pub type LiveResources = MetalLeaseResources;

#[cfg(any(not(feature = "metal-backend"), feature = "test-gpu-noop"))]
#[doc(hidden)] pub type LiveResources = ();

/// Live lease handle stored on macOS [`crate::window::host::Host`].
#[doc(hidden)] pub struct ActiveMetalPoseLease {
    #[doc(hidden)] pub core: Arc<PoseLeaseCore<LiveResources>>,
}

impl crate::window::host::Host {
    #[inline]
    #[doc(hidden)] pub fn has_active_metal_pose_lease(&self) -> bool {
        rune_core::render_used::retained_layer_used()
            && self
                .metal_pose_lease
                .as_ref()
                .is_some_and(|l| !l.core.is_revoked())
    }

    #[inline]
    #[doc(hidden)] pub fn has_metal_pose_lease_or_undrained(&self) -> bool {
        rune_core::render_used::retained_layer_used() && self.metal_pose_lease.is_some()
    }

    #[inline]
    #[doc(hidden)] pub fn can_skip_host_draw_for_metal_pose_lease(&self) -> bool {
        if !self.has_active_metal_pose_lease() {
            return false;
        }
        let rt = self.app.rt();
        !rt.stale()
            && !rt.live_pending()
            && !rt.text.async_fallbacks_ready()
            && !rt.has_pending_input()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !rt.has_pending_after_presented()
            && !self.window_motion_moving()
            && !self.window_motion_pending()
            && !self.opacity_moving()
            && !self.app.compositor_animating()
    }

    #[inline]
    #[doc(hidden)] pub fn host_in_flight_present_pending(&self) -> usize {
        let a = self.frame_presented.pending_len();
        if !rune_core::render_used::retained_layer_used() {
            return a;
        }
        let b = self
            .app
            .rt()
            .paint
            .present
            .as_deref()
            .map_or(0, PresentBridge::pending_present_count);
        a.max(b)
    }

    #[inline]
    #[doc(hidden)] pub fn sync_metal_surface_host_occluded(&self, occluded: bool) {
        if let Some(surface) = self.win.as_ref().and_then(|w| w.surface.as_ref()) {
            let _ = crate::gpu::set_metal_surface_occluded(surface, occluded);
        }
    }

    #[inline]
    #[cfg_attr(
        any(not(feature = "metal-backend"), feature = "test-gpu-noop"),
        allow(unused_variables)
    )]
    #[doc(hidden)] pub fn maybe_grant_metal_pose_lease(
        &mut self,
        corners: f32,
        transactional: bool,
        live_resize: bool,
    ) -> bool {
        #[cfg(any(not(feature = "metal-backend"), feature = "test-gpu-noop"))]
        {
            false
        }
        #[cfg(all(feature = "metal-backend", not(feature = "test-gpu-noop")))]
        {
            if !rune_core::render_used::retained_layer_used() {
                return false;
            }
            self.maybe_grant_metal_pose_lease_cold(corners, transactional, live_resize)
        }
    }

    #[cfg(all(feature = "metal-backend", not(feature = "test-gpu-noop")))]
    #[cold]
    #[inline(never)]
    fn maybe_grant_metal_pose_lease_cold(
        &mut self,
        corners: f32,
        transactional: bool,
        live_resize: bool,
    ) -> bool {
        {
            if self.metal_pose_lease.is_some() {
                return true;
            }
            if let Some(l) = self.win.as_mut()
                && self.life.shown()
                && !self.life.covered()
                && self.app.rt().paint.present.as_deref().is_some_and(|b| {
                    b.single_layer_wants_independent_present() && b.is_animating()
                })
            {
                l.ensure_after_presented_hook();
            }
            let rt = self.app.rt();
            let bridge = rt.paint.present.as_deref();
            let Some(l) = self.win.as_ref() else { return false };
            let Some((gpu, renderer)) = self.gpu.as_ref() else { return false };
            let native_overlays = l.native.materials.native()
                || l.native.materials.requires_sync()
                || l.native.shadow.is_some()
                || rt.paint.has_materials()
                || !rt.paint.host_dot_cycles().is_empty()
                || !rt.paint.host_carets().is_empty();
            let gate = LeaseGateInputs {
                single_layer_independent: bridge
                    .is_some_and(PresentBridge::single_layer_wants_independent_present),
                is_threaded: bridge.is_some_and(PresentBridge::is_threaded),
                layer_count: bridge.map_or(0, |b| b.contents.len()),
                is_animating: bridge.is_some_and(PresentBridge::is_animating),
                has_armed_pose: bridge.and_then(PresentBridge::armed_pose_layer).is_some(),
                renderer_pose_armed: renderer.is_pose_armed(),
                has_frame_drawn_hook: self.app.has_frame_drawn_hook(),
                has_stage_or_obs_hook: self.observability.wants_stages(),
                is_tracing: self.is_tracing(),
                virtual_clock: self.virtual_clock_enabled(),
                has_alpha: l.alpha.is_some(),
                transparent: self.options.transparent,
                hidden: !self.life.shown(),
                covered: self.life.covered(),
                minimized: l.minimized(),
                occluded: l.natively_occluded(),
                live_resize: live_resize || crate::platform::macos::in_live_resize(&l.window),
                transactional: transactional || l.native.materials.presents_with_transaction(),
                compositor_draws_own: self.app.compositor_draws_own(),
                has_pending_captures: rt.has_pending_frame_captures()
                    || rt.has_pending_subtree_captures(),
                has_corners: corners > 0.0,
                has_native_overlays: native_overlays,
                presumes_shown: l.native.prime.presumes(),
                cpu_draws: l.native.mode.cpu_draws(),
                gpu_lost: gpu.is_lost(),
                surface_ok: l.surface_ok
                    && l.surface.is_some()
                    && l.config.width > 0
                    && l.config.height > 0
                    && l.swap_generation() != 0,
                native_metal: crate::gpu::native(&gpu.queue),
                has_present_hook: l.native.present.is_some() && l.native.present_log.is_some(),
                has_pending_ui_work: rt.stale()
                    || rt.live_pending()
                    || rt.has_pending_input()
                    || self.frame_hold.is_holding()
                    || self.window_motion_moving()
                    || self.window_motion_pending()
                    || self.opacity_moving(),
            };
            if !can_grant_lease(&gate) {
                return false;
            }
            let Some(bridge) = bridge else { return false };
            let Some(armed) = bridge.armed_pose_layer().cloned() else { return false };
            if armed.scroll_chrome.is_some() {
                return false;
            }
            let size = (l.config.width, l.config.height);
            let target_size_px = [size.0, size.1];
            let (atlas_epoch, binding_epoch) = renderer.pose_epochs();
            let initial_frame = bridge
                .last_composited_frame_id()
                .and_then(|fid| bridge.frame(fid))
                .or_else(|| bridge.latest_frame());
            let Some(initial_frame) = initial_frame else { return false };
            if initial_frame.layers.len() != 1 {
                return false;
            }
            let sample = initial_frame.layers[0];
            let mut probe = PoseFastPathState::Armed(armed.clone());
            let mut probe_telem = PoseTelemetry::default();
            let initial_plan = match step_pose_fast_path(
                &mut probe,
                PoseFastPathEvent::BeginPose(PoseFrameInput {
                    frame_id: initial_frame.frame_id,
                    scene_gen: initial_frame.scene_gen,
                    surface_gen: initial_frame.surface_gen,
                    device_gen: initial_frame.device_gen,
                    viewport: initial_frame.viewport,
                    dpi_scale: initial_frame.dpi_scale,
                    target_size_px,
                    atlas_epoch,
                    binding_epoch,
                    sample,
                }),
                &mut probe_telem,
            ) {
                PoseFastPathEffect::DrawPose(plan) if plan.chrome_count == 0 => plan,
                _ => return false,
            };
            let clear = rt.clear_color_for([size.0 as f32, size.1 as f32]);
            let Some(encoder) = renderer.core.build_pose_lease_encoder(
                &gpu.device,
                &gpu.queue,
                l.config.format,
                clear,
            ) else {
                return false;
            };
            let Some(surface) = l.surface.as_ref() else { return false };
            let Some(present_log) = l.native.present_log.clone() else { return false };
            let _ = crate::gpu::set_metal_surface_occluded(surface, false);
            let _ = crate::gpu::set_metal_surface_off_main_lease(surface, true);
            present_log.set_after_presented_active(true);
            present_log.set_callback_watch(true);
            let surface_lease = surface.lease();
            let swap_gen = l.swap_generation();
            let permits = available_lease_permits(self.host_in_flight_present_pending());
            let core = Arc::new(PoseLeaseCore::new(
                swap_gen,
                armed,
                target_size_px,
                atlas_epoch,
                binding_epoch,
                initial_plan.projection,
                initial_plan.scissor_px,
                sample.snapped_translation,
                initial_frame.frame_id,
                permits,
                MetalLeaseResources {
                    surface: surface_lease,
                    encoder,
                    present_log,
                },
            ));
            let worker_core = Arc::clone(&core);
            let hook: rune_present::bridge::BridgeFrameHook = Arc::new(move |frame| {
                worker_core.on_frame(
                    frame,
                    crate::time::now,
                    |res| match res.surface.get_current_texture() {
                        rune_gpu::CurrentSurfaceTexture::Success(tex)
                        | rune_gpu::CurrentSurfaceTexture::Suboptimal(tex) => {
                            let seq = res.present_log.acquired();
                            LeaseAcquireResult::Ready((tex, seq))
                        }
                        rune_gpu::CurrentSurfaceTexture::Timeout => LeaseAcquireResult::Timeout,
                        rune_gpu::CurrentSurfaceTexture::Occluded
                        | rune_gpu::CurrentSurfaceTexture::Outdated
                        | rune_gpu::CurrentSurfaceTexture::Lost
                        | rune_gpu::CurrentSurfaceTexture::Validation => {
                            LeaseAcquireResult::Revoke
                        }
                    },
                    |res, tex, plan| res.encoder.encode_to_texture(&tex.texture, plan),
                    |res, tex| res.surface.present(tex),
                )
            });
            if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
                bridge.set_host_supports_present_feedback(true);
                bridge.clear_wake_pending();
                bridge.set_frame_hook(Some(hook));
                self.metal_pose_lease = Some(ActiveMetalPoseLease { core });
                true
            } else {
                drop(core.revoke());
                if let Some(surface) = self.win.as_ref().and_then(|w| w.surface.as_ref()) {
                    let _ = crate::gpu::set_metal_surface_off_main_lease(surface, false);
                }
                false
            }
        }
    }

    /// Drains buffered lease records and emits `on_frame_encoded` strictly before
    /// `frame_presented.drain_with` delivers `on_frame_presented`. Returns `(worker_revoked,
    /// worker_settled)` for [`Self::finish_metal_pose_lease_drain`].
    #[inline]
    #[doc(hidden)] pub fn drain_metal_pose_lease_records(&mut self) -> (bool, bool) {
        if !rune_core::render_used::retained_layer_used() {
            return (false, false);
        }
        self.drain_metal_pose_lease_records_cold()
    }

    #[cold]
    #[inline(never)]
    fn drain_metal_pose_lease_records_cold(&mut self) -> (bool, bool) {
        let Some(core) = self.metal_pose_lease.as_ref().map(|l| Arc::clone(&l.core)) else {
            return (false, false);
        };
        // Clear the coalesced wake flag before draining so any worker push arriving after
        // `drain_into` releases `inner` posts a fresh host wake instead of coalescing into none.
        if let Some(b) = self.app.rt_mut().paint.present.as_deref_mut() {
            b.clear_wake_pending();
        }
        let mut batch = LeaseDrainBatch::default();
        core.drain_into(&mut batch);
        if !batch.records.is_empty()
            || batch.discarded_range.is_some()
            || batch.last_drawn.is_some()
        {
            apply_lease_drain_records(
                &mut batch,
                &mut self.frame_reports,
                &mut self.frame_presented,
                self.app.rt_mut().paint.present.as_deref_mut(),
            );
        }
        (batch.worker_revoked, batch.worker_settled)
    }

    /// Replenishes worker permits after `frame_presented` drains, or revokes the lease when the
    /// worker settled, hit a surface/plan rejection, or `swap_generation` changed.
    #[inline]
    #[doc(hidden)] pub fn finish_metal_pose_lease_drain(
        &mut self,
        flags: (bool, bool),
    ) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        self.finish_metal_pose_lease_drain_cold(flags);
    }

    #[cold]
    #[inline(never)]
    fn finish_metal_pose_lease_drain_cold(
        &mut self,
        (worker_revoked, worker_settled): (bool, bool),
    ) {
        let Some(swap_gen) = self.metal_pose_lease.as_ref().map(|l| l.core.swap_generation) else {
            return;
        };
        let gen_changed = self
            .win
            .as_ref()
            .is_none_or(|w| w.swap_generation() != swap_gen);
        if worker_revoked || worker_settled || gen_changed {
            self.revoke_metal_pose_lease();
            if self.life.shown()
                && self.life.uncovered()
                && !self.life.finished()
                && let Some(w) = self.win.as_ref()
            {
                w.request_redraw();
            }
            return;
        }
        let host_pending = self.host_in_flight_present_pending();
        if let Some(lease) = self.metal_pose_lease.as_ref() {
            lease.core.set_reserved_for_host_pending(host_pending);
        }
    }

    #[cold]
    #[inline(never)]
    fn revoke_inner(&mut self, emit_reports: bool) {
        let Some(lease) = self.metal_pose_lease.take() else {
            return;
        };
        lease.core.mark_revoked();
        if let Some(bridge) = self.app.rt_mut().paint.present.as_deref_mut() {
            bridge.set_frame_hook(None);
        }
        drop(lease.core.revoke());
        if let Some(surface) = self.win.as_ref().and_then(|w| w.surface.as_ref()) {
            let _ = crate::gpu::set_metal_surface_off_main_lease(surface, false);
        }
        if emit_reports {
            if let Some(b) = self.app.rt_mut().paint.present.as_deref_mut() {
                b.clear_wake_pending();
            }
            let mut batch = LeaseDrainBatch::default();
            lease.core.drain_into(&mut batch);
            if !batch.records.is_empty()
                || batch.discarded_range.is_some()
                || batch.last_drawn.is_some()
            {
                apply_lease_drain_records(
                    &mut batch,
                    &mut self.frame_reports,
                    &mut self.frame_presented,
                    self.app.rt_mut().paint.present.as_deref_mut(),
                );
            }
        }
    }

    /// Revokes the active lease, waits for any in-flight worker acquire/encode/present, drops
    /// leased GPU/surface handles, and emits any remaining buffered encoded records in order.
    #[inline]
    #[doc(hidden)] pub fn revoke_metal_pose_lease(&mut self) {
        if rune_core::render_used::retained_layer_used() {
            self.revoke_inner(true);
        }
    }

    /// Like [`Self::revoke_metal_pose_lease`], skipping user callbacks during `Host::drop` / teardown.
    #[inline]
    #[doc(hidden)] pub fn revoke_metal_pose_lease_for_drop(&mut self) {
        if rune_core::render_used::retained_layer_used() {
            self.revoke_inner(false);
        }
    }
}