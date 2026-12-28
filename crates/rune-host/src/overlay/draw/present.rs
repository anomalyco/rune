//! An overlay frame's readiness: its gate, pacing, quiet-timer step and drawable acquire.

use super::*;
use crate::window::DriverBridge;
use crate::frame::host_step::{Acquire, FrameHost, Gate, PostStepCheck, ReacquireReason, RenderPrep, StepInfo};
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
use super::warm::layer_resize_scale;

/// Whether `mode` allows acquiring and presenting a Wayland swapchain image without blocking on
/// an unreturned `wl_surface.frame` callback while the layer surface is covered. `AutoNoVsync`
/// is intentionally excluded because `wgpu` may fall back to FIFO.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))),
    allow(dead_code)
)]
#[inline]
#[doc(hidden)] pub const fn present_mode_commits_without_frame_callback(
    mode: rune_gpu::PresentMode,
) -> bool {
    matches!(mode, rune_gpu::PresentMode::Mailbox | rune_gpu::PresentMode::Immediate)
}

/// Gate decision for a shown overlay's `WaitingCommit` batch while a Wayland layer surface
/// awaits an unreturned `wl_surface.frame` callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CoveredCommitGate {
    Normal,
    CommitPastFrame,
    FailNotCommitted,
}

#[inline]
#[doc(hidden)] pub const fn covered_commit_gate(
    prewarm: bool,
    has_waiting_commit: bool,
    pending_layer: bool,
    wayland_resize_pending: bool,
    awaiting_layer_frame: bool,
    can_commit_past_layer_frame: bool,
) -> CoveredCommitGate {
    if prewarm
        || !has_waiting_commit
        || pending_layer
        || wayland_resize_pending
        || !awaiting_layer_frame
    {
        return CoveredCommitGate::Normal;
    }
    if can_commit_past_layer_frame {
        CoveredCommitGate::CommitPastFrame
    } else {
        CoveredCommitGate::FailNotCommitted
    }
}

impl OverlayFrame<'_> {
    #[doc(hidden)] pub fn reblend_surface(&mut self) -> bool {
        let (Some(live), Some(renderer), Some(gpu)) = (
            self.core.surface.live_mut(),
            self.core.renderer.as_mut(),
            self.core.gpu.as_ref(),
        ) else {
            return false;
        };
        let ok = crate::window::reblend_core(&live.surface, gpu, &mut live.config, renderer, &mut live.alpha, self.app.rt_mut(), &mut self.core.wide_color_depth, Some(&mut self.core.meter));
        if ok && crate::window::is_wide_color_config(&live.config) {
            self.core.wide_color_blend = if self.app.rt().srgb_blend() { crate::WideColorBlend::Srgb } else { crate::WideColorBlend::Linear };
        }
        live.reset_damage();
        #[cfg(target_os = "windows")]
        live.slot.reconfigured(ok);
        #[cfg(target_os = "macos")]
        if ok { let _ = live.hidden_drawable.step(crate::window::HiddenDrawableEvent::Configured); live.hidden_drawable_drain.clear(); }
        ok
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn frame_needs_copy_src(&self) -> bool {
        let Some(live) = self.core.surface.live() else { return false };
        let rt = self.app.rt();
        crate::window::frame_needs_drawable_copy_src(
            &rt.instances,
            (live.config.width, live.config.height),
            self.app.has_compositor(),
            rt.has_pending_frame_captures(),
            live.alpha.is_some(),
        )
    }

    #[cfg(target_os = "macos")]
    fn sync_copy_src_before_acquire(&mut self) -> bool {
        let Some(gpu) = self.core.gpu.as_ref() else { return true };
        let rt = self.app.rt();
        let has_compositor = self.app.has_compositor();
        let Some((live, copy_src)) = self.core.surface.live_and_copy_src_mut() else { return true };
        let size = (live.config.width, live.config.height);
        let has_alpha = live.alpha.is_some();
        match crate::window::sync_metal_copy_src_before_acquire(
            &live.surface,
            gpu,
            &mut live.config,
            copy_src,
            || crate::window::frame_needs_drawable_copy_src(&rt.instances, size, has_compositor, rt.has_pending_frame_captures(), has_alpha),
            Some(&mut self.core.meter),
        ) {
            Ok(true) => {
                live.reset_damage();
                let effects = live.hidden_drawable.step(crate::window::HiddenDrawableEvent::Configured);
                live.hidden_drawable_drain.clear();
                debug_assert!(effects.is_empty());
                true
            }
            Ok(false) => true,
            Err(error) => {
                let msg = format!("could not reconfigure an overlay Metal surface for COPY_SRC: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
                    Some(self.core.name),
                    &msg,
                );
                false
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn needs_copy_src_upgrade(&self) -> bool {
        self.core.gpu.as_ref().is_some_and(|gpu| gpu.backend() == rune_gpu::Backend::Metal)
            && self.core.surface.copy_src().is_some_and(crate::window::MetalCopySrc::needs_post_step_check)
            && self.frame_needs_copy_src()
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn upgrade_copy_src(&mut self) -> bool {
        let (Some((live, copy_src)), Some(gpu)) = (self.core.surface.live_and_copy_src_mut(), self.core.gpu.as_ref()) else {
            return false;
        };
        match crate::window::upgrade_metal_copy_src(&live.surface, gpu, &mut live.config, copy_src, Some(&mut self.core.meter)) {
            Ok(true) => {
                live.reset_damage();
                let effects = live.hidden_drawable.step(crate::window::HiddenDrawableEvent::Configured);
                live.hidden_drawable_drain.clear();
                debug_assert!(effects.is_empty());
                true
            }
            Ok(false) => true,
            Err(error) => {
                let msg = format!("could not upgrade an overlay Metal surface for COPY_SRC: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
                    Some(self.core.name),
                    &msg,
                );
                false
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn record_copy_src_usage(&mut self) {
        self.used_copy_src = self.core.surface.copy_src().is_some_and(crate::window::MetalCopySrc::tracks_presented)
            && self.frame_needs_copy_src();
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn settle_copy_src(&mut self) {
        let used = self.used_copy_src;
        if let Some((_, copy_src)) = self.core.surface.live_and_copy_src_mut()
            && (used || !self.prewarm)
        {
            copy_src.note_presented(used);
        }
    }
}

impl FrameHost for OverlayFrame<'_> {
    type Drawable = rune_gpu::SurfaceTexture;
    type Prepared = PreparedOverlayFrame;

    fn gate(&mut self) -> Gate { gate(self) }

    #[cfg(target_os = "macos")]
    fn work_interval_budget(&self) -> Option<std::time::Duration> {
        if self.prewarm { return None; }
        let now = crate::time::now();
        let period = self.core.surface.live().and_then(|l| l.pacing.as_ref()).map(|p| p.effective_period_at(now));
        Some(crate::frame::work_interval::frame_budget(period, self.target, now))
    }

    fn needs_reblend(&self) -> bool { needs_reblend(self) }

    fn reblend(&mut self) -> bool { reblend(self) }

    fn step_quiet(&mut self) -> StepInfo { step_quiet(self) }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool { is_unchanged(self, info) }

    fn on_unchanged(&mut self, _info: &StepInfo) { on_unchanged(self, _info) }

    fn on_quiet_will_draw(&mut self) { on_quiet_will_draw(self) }

    fn acquire(&mut self) -> Acquire<rune_gpu::SurfaceTexture> { acquire(self) }

    fn step_runtime(&mut self) -> StepInfo { step_runtime(self) }

    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck { work::post_step_check(self, _info) }

    fn prepare_reacquire(&mut self, reason: ReacquireReason, info: &mut StepInfo) -> bool { work::prepare_reacquire(self, reason, info) }

    fn on_drawable_dropped(&mut self) { work::on_drawable_dropped(self) }

    fn on_missed(&mut self, missed: crate::window::Missed, stepped: bool) { work::on_missed(self, missed, stepped) }

    fn sync_after_step(&mut self, info: &mut StepInfo) { work::sync_after_step(self, info) }

    fn prepare_render(&mut self, drawable: rune_gpu::SurfaceTexture, _info: &mut StepInfo) -> RenderPrep<PreparedOverlayFrame> { work::prepare_render(self, drawable, _info) }

    fn render(&mut self, prepared: &mut PreparedOverlayFrame, info: &StepInfo) -> bool { work::render(self, prepared, info) }

    fn submit_and_present(&mut self, prepared: PreparedOverlayFrame, _info: &StepInfo) -> Instant { work::submit_and_present(self, prepared, _info) }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) { present_targets(self) }

    fn settle(&mut self, submitted: Instant, info: &StepInfo) { work::settle(self, submitted, info) }
}

#[inline]
fn gate(overlay: &mut OverlayFrame<'_>) -> Gate {
    if overlay.core.poll_terminal_gpu_loss(overlay.app) { return Gate::Skip; }
    let timer = !overlay.core.quiet.step(frame::QuietEvent::FrameStarts).is_empty();
    overlay.core.poll_pending_layer(overlay.app);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    overlay.core.sync_layer_drop_interest(overlay.app.rt());
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if let Some(Live { backing: Backing::Layer(layer), .. }) = overlay.core.surface.live_mut() {
        let changes = layer.dispatch();
        if let Some(kind) = changes.closed {
            match kind {
                crate::platform::layer_shell_machine::readiness::CloseKind::Closed => {
                    let reason = layer.close_reason().map(str::to_owned);
                    overlay.core.layer_closed(overlay.app, reason.as_deref());
                }
                crate::platform::layer_shell_machine::readiness::CloseKind::OutputGone => {
                    overlay.core.layer_output_gone(overlay.app);
                }
            }
            return Gate::Skip;
        }
        if !changes.frame_done.is_empty() {
            overlay.core.on_layer_frames_done(overlay.app, &changes.frame_done);
            if overlay.core.surface.live().is_none() || !overlay.core.presence.drawing() {
                return Gate::Skip;
            }
        }
        for input in changes.input {
            if overlay.core.surface.live().is_none() { break; }
            overlay.core.surface_input(overlay.app, input);
        }
        if overlay.core.surface.live().is_none() { return Gate::Skip; }
        overlay.core.sync_layer_secure_focus(overlay.app.rt());
        overlay.core.sync_layer_drop_interest(overlay.app.rt());
        if let Some((w, h)) = changes.size {
            overlay.core.apply_live_layer_configure(
                (w, h),
                changes.scale,
                layer_resize_scale(overlay.app.rt()),
                overlay.app.rt().window_viewport(),
            );
        }
        if let Some(scale) = changes.scale {
            if let Some(Live { backing: Backing::Layer(layer), .. }) = overlay.core.surface.live_mut() {
                layer.stage_scale_and_size(overlay.core.at.size, scale);
            }
            if let Some(gpu) = overlay.core.gpu.clone() {
                overlay.core.rescale(overlay.app, &gpu, scale.as_f32());
            }
        }
        if overlay.core.surface.live().is_some_and(|l| l.scale == 0.0) && let Some(gpu) = overlay.core.gpu.clone() {
            // Read before `app` is reborrowed for `rescale`.
            let scale = layer_resize_scale(overlay.app.rt());
            overlay.core.rescale(overlay.app, &gpu, scale);
        }
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    overlay.core.poll_wayland_backdrop(overlay.app.rt_mut());
    overlay.core.poll_after_presented(overlay.app);
    overlay.core.poll_after_committed(overlay.app);
    if !overlay.prewarm && !overlay.core.presence.drawing() { return Gate::Skip; }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    if let Some(Live { backing: Backing::Xwayland(surface), .. }) = overlay.core.surface.live_mut() {
        let input = surface.dispatch();
        for input in input { overlay.core.surface_input(overlay.app, input); }
    }
    overlay.core.apply_input(overlay.app.rt());
    if overlay.core.surface.live().is_none() || overlay.core.renderer.is_none() || overlay.core.gpu.is_none() {
        return Gate::Skip;
    }
    // `sync_occlusion` below reads, once a turn, the panel hosting the surface: the window
    // the acquire would check again.
    #[cfg(target_os = "macos")]
    { overlay.read_occlusion = !overlay.prewarm && overlay.core.panel.is_some(); }
    #[cfg(not(target_os = "macos"))]
    { overlay.read_occlusion = false; }
    // Even an idle overlay looks again on its retry while occluded: the occlusion
    // notification that should uncover it may never come.
    #[cfg(target_os = "macos")]
    if !overlay.prewarm { overlay.core.sync_occlusion(overlay.app); }
    let now = crate::time::now();
    overlay.core.tick_frame_hold(now);
    let wants_draw = overlay.core.dirty
        || overlay.app.rt().has_input_waiting()
        || (!overlay.prewarm && overlay.app.rt().has_pending_after_presented())
        || (!overlay.prewarm && overlay.core.after_committed.has_waiting_commit())
        || !overlay.core.idle;
    let mut bypass_layer_frame = false;
    match overlay.core.poll_staged_frame_wait(overlay.prewarm, wants_draw, now) {
        after_presented::StagedFrameWait::DrawPastFrame => {
            bypass_layer_frame = true;
            #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
            { overlay.covered_commit_bypass = true; }
        }
        after_presented::StagedFrameWait::CommitBufferless => overlay.core.commit_staged_live_layer_geometry_only(),
        after_presented::StagedFrameWait::Inactive | after_presented::StagedFrameWait::Wait(_) => {}
    }
    if !overlay.prewarm && overlay.core.after_committed.has_waiting_commit() {
        if cfg!(target_os = "macos") && overlay.core.presence.occluded() {
            overlay.core.fail_waiting_after_committed(overlay.app);
            if !overlay.core.presence.drawing() { return Gate::Skip; }
        } else {
            match covered_commit_gate(
                overlay.prewarm,
                true,
                overlay.core.has_pending_layer(),
                overlay.core.wayland_resize.is_pending(),
                overlay.core.awaiting_layer_frame(),
                overlay.core.can_commit_past_layer_frame(),
            ) {
                CoveredCommitGate::Normal => {}
                CoveredCommitGate::CommitPastFrame => {
                    bypass_layer_frame = true;
                    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
                    {
                        overlay.covered_commit_bypass = true;
                    }
                }
                CoveredCommitGate::FailNotCommitted => {
                    if overlay.app.rt().has_pending_input() {
                        overlay.core.commit_at(overlay.app, crate::time::now());
                    }
                    overlay.core.fail_waiting_after_committed(overlay.app);
                    overlay.core.meter.skipped();
                    overlay.core.frame_reports.skipped(crate::FrameSkip::Covered);
                    overlay.core.meter.set_pacing(overlay.core.pacing_state(true));
                    return Gate::Skip;
                }
            }
        }
    }
    let waiting_commit = !overlay.prewarm && overlay.core.after_committed.has_waiting_commit();
    let gate = frame::Gate {
        prewarm: overlay.prewarm,
        occluded: cfg!(target_os = "macos") && overlay.core.presence.occluded(),
        awaiting_frame: if bypass_layer_frame {
            false
        } else {
            overlay.core.awaiting_layer_frame() || overlay.core.wayland_resize.is_pending()
        },
        dirty: overlay.core.dirty
            || overlay.app.rt().has_input_waiting()
            || (!overlay.prewarm && overlay.app.rt().has_pending_after_presented())
            || waiting_commit,
        idle: overlay.core.idle,
        retry: overlay.core.backoff.deadline(),
        missed_this_turn: overlay.core.turn_frame.missed(),
        held: overlay.core.frame_hold.is_holding(),
    };
    match frame::turn(gate, crate::time::now) {
        frame::Turn::Occluded { recheck } => {
            if recheck {
                overlay.core.meter.skipped();
                overlay.core.frame_reports.skipped(crate::FrameSkip::Covered);
                overlay.core.missed(overlay.app, crate::window::Missed::Occluded, false, overlay.core.turn_frame.stepped());
            }
            return Gate::Skip;
        }
        frame::Turn::Rest => {
            if !gate.held { overlay.core.commit_staged_live_layer_on_rest(); }
            return Gate::Skip;
        }
        // `wake_due` runs due timers while it backs off.
        frame::Turn::BackedOff => {
            if bypass_layer_frame && overlay.core.staged_layer_deadline.is_none() && overlay.core.has_staged_live_layer_geometry() {
                overlay.core.staged_layer_deadline = gate.retry;
            }
            return Gate::Skip;
        }
        frame::Turn::AwaitingFrame => {
            if overlay.app.rt().has_pending_input() {
                overlay.core.commit_at(overlay.app, crate::time::now());
            }
            overlay.core.meter.skipped();
            overlay.core.frame_reports.skipped(crate::FrameSkip::Timeout);
            overlay.core.meter.set_pacing(overlay.core.pacing_state(true));
            return Gate::Skip;
        }
        frame::Turn::Draw => if !overlay.prewarm { overlay.core.backoff_step(crate::window::BackoffEvent::Lapsed); },
    }
    let urgent = overlay.app.rt_mut().take_urgent_frame();
    // Win11 compositor-clock pacing gates 1 present per vblank tick BEFORE checking `slot`
    // so skipped wakes never touch the swap-chain semaphore, while `slot` bounds GPU queue depth.
    // A lost GPU never signals its waitable object, so clear any wait and let `acquire` drop it.
    #[cfg(target_os = "windows")]
    let (win32_quiet_ok, win32_quiet_deferred) = if let Some(live) = overlay.core.surface.live_mut() {
        if overlay.core.gpu.as_ref().is_some_and(|gpu| gpu.is_lost()) {
            live.compositor_pace.stop();
            live.slot.reset();
            (true, false)
        } else {
            if urgent && !overlay.prewarm {
                live.compositor_pace.admit_once();
            }
            let gate_now = crate::time::now();
            let usable = live.compositor_pace.is_enabled_and_usable();
            let quiet_deferred = timer
                && !overlay.prewarm
                && overlay.core.quiet.presented().is_some()
                && live.compositor_pace.defers_start(gate_now);
            if !overlay.prewarm && !quiet_deferred && usable {
                let hz = live
                    .backing
                    .window()
                    .and_then(|w| w.current_monitor())
                    .and_then(|m| m.refresh_rate_millihertz())
                    .map(|mhz| mhz as f64 / 1000.0);
                let adm = live.compositor_pace.claim_frame(false, gate_now, hz);
                if matches!(
                    adm,
                    rune_present::pacing::compositor_clock::CompositorAdmission::Wait(skip)
                        if skip != rune_present::pacing::compositor_clock::CompositorSkip::Fallback
                ) {
                    return Gate::Skip;
                }
            }
            if overlay.core.slot_wake.is_some()
                && live.slot.take_surface(&live.surface) == Take::Later
            {
                live.compositor_pace.unclaim_frame();
                // The registered wait asks for this frame (`WakeEvent::FrameSlot`): not a miss,
                // and no timer of its own to turn the loop with (`waits_for_slot`).
                return Gate::Skip;
            }
            (!usable || quiet_deferred, quiet_deferred)
        }
    } else {
        (true, false)
    };
    #[cfg(target_os = "macos")]
    { overlay.presume = !overlay.prewarm && overlay.core.prime.presumes(); }
    let (Some(live), Some(renderer)) = (overlay.core.surface.live_mut(), overlay.core.renderer.as_ref()) else {
        return Gate::Skip;
    };
    #[cfg(target_os = "macos")]
    if urgent && !overlay.prewarm && let Some(pacing) = live.pacing.as_mut() { pacing.admit_once(); }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = urgent;
    // Only a timer woke the resting overlay: build the frame first, and take neither a
    // drawable nor a display tick when it draws what's on screen. The link, stopped, would
    // draw it at once anyway (`defers_start`).
    let quiet = overlay.core.quiet.presented().is_some()
        && timer && !overlay.prewarm && !overlay.app.has_compositor()
        && !overlay.app.rt().has_pending_input()
        && !overlay.app.rt().has_pending_after_presented()
        && renderer.srgb_blend() == overlay.app.rt().srgb_blend()
        && !(overlay.core.wide_color_depth != overlay.app.rt().wide_color_depth()
            && crate::window::is_wide_color_config(&live.config));
    #[cfg(target_os = "macos")]
    let quiet = quiet && live.pacing.as_ref().is_none_or(|p| p.defers_start(crate::time::now()));
    #[cfg(target_os = "windows")]
    let quiet = quiet && win32_quiet_ok;
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    let quiet = quiet && !live.materials.native();
    if quiet {
        return Gate::QuietTimer;
    }
    // Claim display pacing before any step when not deferring a quiet timer frame, matching
    // `window/host/draw.rs` so a Wait never discards a frame `quiet_step` already stepped.
    #[cfg(target_os = "macos")]
    {
        let opportunity = if !overlay.prewarm && live.pacing.is_some() {
            let Backing::Window(window) = &live.backing;
            Some(crate::platform::display_link::DisplayLink::next_frame_slot(&mut live.pacing, window, |_| {}))
        } else {
            None
        };
        let Some(target) = frame::claim(opportunity, || live.settle()) else { return Gate::Skip };
        overlay.target = target;
        overlay.paced = live.pacing.as_ref().is_some_and(|p| p.paced());
    }
    #[cfg(target_os = "windows")]
    {
        if win32_quiet_deferred && live.compositor_pace.is_enabled_and_usable() {
            let hz = live
                .backing
                .window()
                .and_then(|w| w.current_monitor())
                .and_then(|m| m.refresh_rate_millihertz())
                .map(|mhz| mhz as f64 / 1000.0);
            live.compositor_pace
                .begin_unpaced_or_resize_frame(crate::time::now(), hz);
        }
        live.settle();
        overlay.paced = live.compositor_pace.paced();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        live.settle();
        overlay.paced = false;
    }
    let first_surface_frame = !live.presented_once;
    #[cfg(target_os = "macos")]
    let native_blocking = overlay.presume || live.materials.native() || live.native_views.requires_sync();
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    let native_blocking = live.materials.native();
    #[cfg(not(any(target_os = "macos", all(target_os = "windows", feature = "windows-system-material"))))]
    let native_blocking = false;
    overlay.only_loops = overlay.core.loop_gate(overlay.app, overlay.prewarm, first_surface_frame, native_blocking).allowed();
    // The present queue's vsync paces redraws where no display link does.
    if !overlay.prewarm { overlay.core.meter.redraw(overlay.paced || !cfg!(target_os = "macos")); }
    #[cfg(target_os = "macos")]
    if overlay.presume { overlay.core.prime.spend(); }
    Gate::Draw
}

#[inline]
fn needs_reblend(overlay: &OverlayFrame<'_>) -> bool {
    let rt = overlay.app.rt();
    let srgb = overlay.core.renderer.as_ref().is_some_and(|r| r.srgb_blend() != rt.srgb_blend());
    let depth = overlay.core.wide_color_depth != rt.wide_color_depth()
        && overlay.core.surface.live().is_some_and(|live| crate::window::is_wide_color_config(&live.config));
    srgb || depth
}


#[inline]
fn reblend(overlay: &mut OverlayFrame<'_>) -> bool { overlay.reblend_surface() }


#[inline]
fn step_quiet(overlay: &mut OverlayFrame<'_>) -> StepInfo {
    let now = crate::time::now();
    overlay.now = Some(now);
    if let (Some(gpu), Some(renderer)) = (overlay.core.gpu.as_ref(), overlay.core.renderer.as_mut())
        && crate::frame::host_step::flush_element_shader_statuses(renderer, gpu, overlay.app.rt_mut())
    {
        overlay.core.dirty = true;
    }
    #[cfg(target_os = "macos")]
    if let Some(live) = overlay.core.surface.live() {
        overlay.app.rt_mut().paint.set_native_materials(live.materials.native());
    }
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    if let Some(live) = overlay.core.surface.live() {
        overlay.app.rt_mut().paint.set_windows_acrylic_materials(live.materials.native());
    }
    let (animating, dt) = crate::runtime::RuntimeCore::with_passive_shape_mode_in(
        overlay,
        |o| o.app.rt_mut(),
        crate::el::PassiveShapeMode::Hold,
        |o| o.app.clock_advance(&mut o.core.clock, now, false),
    );
    StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
}


#[inline]
fn is_unchanged(overlay: &mut OverlayFrame<'_>, info: &StepInfo) -> bool {
    let (Some(live), Some(presented)) = (overlay.core.surface.live(), overlay.core.quiet.presented()) else {
        return false;
    };
    #[cfg(target_os = "macos")]
    let next_tick = {
        let now = overlay.now.unwrap_or_else(crate::time::now);
        live.pacing.as_ref().map(|p| p.tick_after(now))
    };
    #[cfg(target_os = "windows")]
    let next_tick = live
        .compositor_pace
        .next_tick(overlay.now.unwrap_or_else(crate::time::now));
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let next_tick = None;
    presented.unchanged_core(overlay.app.rt(), &live.config, info.animating, next_tick)
}


#[inline]
fn on_unchanged(overlay: &mut OverlayFrame<'_>, _info: &StepInfo) {
    overlay.app.rt_mut().restore_unchanged_upload_prefix();
    #[cfg(target_os = "windows")]
    if let Some(live) = overlay.core.surface.live_mut() {
        live.compositor_pace.unclaim_frame();
    }
    overlay.more = overlay.core.unchanged_frame(overlay.app);
    if !overlay.prewarm {
        overlay.core.frame_reports.unchanged(None);
    }
    if !overlay.prewarm && overlay.core.surface.live().is_some_and(|live| live.presented_once) {
        overlay.core.note_overlay_committed(overlay.app, false, true);
    }
    #[cfg(target_os = "windows")]
    if !overlay.more
        && let Some(live) = overlay.core.surface.live_mut()
    {
        live.compositor_pace.coast_immediate();
    }
}


#[inline]
fn on_quiet_will_draw(overlay: &mut OverlayFrame<'_>) {
    overlay.app.rt_mut().repaint_dirty_versioned_shapes();
    if let Some(live) = overlay.core.surface.live_mut() {
        #[cfg(target_os = "macos")]
        {
            if live.pacing.is_some() {
                let Backing::Window(window) = &live.backing;
                crate::platform::display_link::DisplayLink::start_deferred_slot(&mut live.pacing, window);
            }
            live.settle();
            overlay.paced = live.pacing.as_ref().is_some_and(|p| p.paced());
        }
        #[cfg(target_os = "windows")]
        {
            if live.compositor_pace.is_enabled_and_usable() {
                let hz = live
                    .backing
                    .window()
                    .and_then(|w| w.current_monitor())
                    .and_then(|m| m.refresh_rate_millihertz())
                    .map(|mhz| mhz as f64 / 1000.0);
                live.compositor_pace
                    .begin_unpaced_or_resize_frame(crate::time::now(), hz);
            }
            live.settle();
            overlay.paced = live.compositor_pace.paced();
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            live.settle();
            overlay.paced = false;
        }
    }
    if !overlay.prewarm { overlay.core.meter.redraw(overlay.paced || !cfg!(target_os = "macos")); }
    #[cfg(target_os = "macos")]
    if overlay.presume { overlay.core.prime.spend(); }
}


#[inline]
fn acquire(overlay: &mut OverlayFrame<'_>) -> Acquire<rune_gpu::SurfaceTexture> {
    if overlay.core.poll_terminal_gpu_loss(overlay.app) {
        return Acquire::Missed(crate::window::Missed::Unconfigured);
    }
    #[cfg(target_os = "macos")]
    overlay.core.restore_hidden_drawable();
    let (Some(live), Some(_gpu)) = (overlay.core.surface.live(), overlay.core.gpu.as_ref()) else {
        return Acquire::Missed(crate::window::Missed::Unconfigured);
    };
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if let Backing::Layer(layer) = &live.backing
        && !layer.can_present()
    {
        return Acquire::Missed(crate::window::Missed::Unconfigured);
    }
    if !overlay.prewarm
        && let Some(window) = live.backing.window()
    {
        let minimized = !cfg!(target_os = "macos") && window.is_minimized().unwrap_or(false);
        let inner = window.inner_size();
        if minimized || inner.width == 0 || inner.height == 0 {
            overlay.core.meter.skipped();
            return Acquire::Missed(crate::window::Missed::Occluded);
        }
    }
    #[cfg(target_os = "macos")]
    if !overlay.sync_copy_src_before_acquire() {
        return Acquire::Missed(crate::window::Missed::Unconfigured);
    }
    let (Some(live), Some(gpu)) = (overlay.core.surface.live(), overlay.core.gpu.as_ref()) else {
        return Acquire::Missed(crate::window::Missed::Unconfigured);
    };
    // wgpu checks the panel's occlusion itself before it hands out a drawable.
    #[cfg(target_os = "macos")]
    let _shown = if overlay.presume { crate::platform::macos::PresumeShown::new(&live.surface) } else { None };
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
    let acquired = if overlay.covered_commit_bypass {
        crate::window::acquire_checked_capped(
            &live.surface,
            gpu,
            &live.config,
            true,
            1,
            &mut overlay.core.meter,
            !overlay.read_occlusion,
            Duration::ZERO,
        )
    } else {
        crate::window::acquire_checked(
            &live.surface,
            gpu,
            &live.config,
            true,
            if overlay.prewarm { 2 } else { 1 },
            &mut overlay.core.meter,
            !overlay.read_occlusion,
        )
    };
    #[cfg(not(all(unix, not(target_vendor = "apple"), not(target_os = "android"))))]
    let acquired = crate::window::acquire_checked(
        &live.surface,
        gpu,
        &live.config,
        true,
        if overlay.prewarm { 2 } else { 1 },
        &mut overlay.core.meter,
        !overlay.read_occlusion,
    );
    match acquired {
        Ok(frame) => {
            overlay.core.note_frame_texture_acquired();
            Acquire::Ready(frame)
        }
        Err(missed) => Acquire::Missed(missed),
    }
}


#[inline]
fn step_runtime(overlay: &mut OverlayFrame<'_>) -> StepInfo {
    overlay.core.flush_placement(overlay.app);
    let now = crate::time::now();
    overlay.now = Some(now);
    #[cfg(not(target_os = "macos"))]
    let frame_time = now;
    #[cfg(target_os = "macos")]
    let frame_time = overlay.target.unwrap_or(now);
    #[cfg(target_os = "macos")]
    if let Some(live) = overlay.core.surface.live() {
        overlay.app.rt_mut().paint.set_native_materials(live.materials.native());
    }
    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    if let Some(live) = overlay.core.surface.live() {
        overlay.app.rt_mut().paint.set_windows_acrylic_materials(live.materials.native());
    }
    if let (Some(gpu), Some(renderer)) = (overlay.core.gpu.as_ref(), overlay.core.renderer.as_mut())
        && crate::frame::host_step::flush_element_shader_statuses(renderer, gpu, overlay.app.rt_mut())
    {
        overlay.only_loops = false;
        overlay.core.dirty = true;
    }
    let stepped = frame::step_runtime_core(
        overlay.app,
        &mut overlay.core.clock,
        frame_time,
        overlay.prewarm,
        overlay.core.runtime_idle,
        overlay.core.dirty,
        overlay.only_loops,
    );
    overlay.looped = stepped.looped;
    let (animating, dt) = (stepped.animating, stepped.dt);
    let _ = overlay.app.rt_mut().take_urgent_frame();
    let _ = overlay.app.rt_mut().take_hold_frame();
    overlay.core.reset_frame_hold();
    #[cfg(target_os = "macos")]
    let presents_at = overlay.target;
    #[cfg(not(target_os = "macos"))]
    let presents_at = None;
    StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at }
}


#[inline]
fn present_targets<'a>(overlay: &'a mut OverlayFrame<'_>) -> (Option<&'a mut FrameClock>, &'a mut RuntimeCore) {
    (Some(&mut overlay.core.clock), overlay.app.rt_mut())
}
