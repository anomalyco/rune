//! Bounded WebGPU device-loss recovery and GPU fallback notifications (`App::on_gpu_fallback`
//! and the bubbling `runegpufallback` DOM `CustomEvent`).

use std::sync::{Arc, atomic::Ordering};
use rune_window::{event_loop::ActiveEventLoop, platform::web::WindowExtWebSys, window::Window};
use crate::time::Instant;
use super::{
    Browser, Running, Start, Wake, after, error_with_options,
    gpu::{self, CpuFallbackOutcome, Draw},
    health, input, pipelines, web_math,
};

/// Result of [`Browser::fall_back_to_cpu_canvas`].
pub(super) enum CpuCanvasFallback {
    /// Detached the GPU side, transitioned to `Draw::Cpu`, restored CPU text/image atlases and
    /// `RendererKind::Cpu`, hid the GPU canvas, and requested a redraw when a window was given.
    Switched,
    /// Already in `Draw::Cpu` and updated its reason in place (no GPU side to tear down).
    UpdatedReason,
    /// Could not create a replacement `CpuCanvas` under the GPU canvas (caller handles fatal exit).
    NoCpuCanvas,
    /// No running app or `WebDrawMode::step` left the current draw state unchanged.
    Unchanged,
}

impl Running {
    /// Cancels active input, IME, pointer, pointer lock, popup menu, file dialog, touch-hold,
    /// and scheduled a11y mirror timers when `GpuLossPolicy::Terminal` latches, matching native
    /// `Host::enter_terminal_gpu_loss` while keeping the page/canvas alive in the DOM.
    pub(super) fn teardown_terminal_input(&mut self, window: Option<&Arc<Window>>) {
        let rt = self.app.rt_mut();
        crate::input::host_events::hide_reset(rt, &mut self.input.mods, &mut self.input.control_click);
        rt.cancel_timer_frame();
        rt.refuse_file_dialog("the GPU device was lost");
        rt.refuse_share("the GPU device was lost");
        rt.refuse_auth_session("the GPU device was lost");
        rt.refuse_user_presence();
        rt.refuse_payment("the GPU device was lost");
        let _ = rt.pointer_lock_lost();
        input::cancel_ime(&self.input.handle);
        input::hide_menu(&self.input.handle);
        input::exit_pointer_lock(&self.input.handle);
        input::cancel_touch_hold_confirm(&self.input.handle);
        input::cancel_a11y(&self.input.handle);
        self.input.mirror.invalidate();
        self.app.with_driver(&mut |rt, app| rt.cancel_popups(app));
        if let Some(window) = window {
            self.cursor.apply(window, crate::el::Cursor::Default, false);
        }
    }
}

impl Browser {
    /// Tears down the active GPU side and switches `Running::draw` to `Draw::Cpu`, restoring CPU
    /// text/image atlases via `window::cpu_takes_atlases_back` and switching `RuntimeCore` back to
    /// `RendererKind::Cpu`. Releases the `self.running` borrow before returning so callers can
    /// safely emit fallback notifications or end the event loop.
    #[inline]
    pub(super) fn fall_back_to_cpu_canvas(
        &mut self,
        window: Option<&Arc<Window>>,
        make_event: impl Fn(bool) -> web_math::draw_mode::WebDrawEvent,
        warn: Option<&str>,
        mark: Option<&'static str>,
    ) -> CpuCanvasFallback {
        self.fall_back_to_cpu_canvas_dyn(window, &make_event, warn, mark)
    }

    #[inline(never)]
    fn fall_back_to_cpu_canvas_dyn(
        &mut self,
        window: Option<&Arc<Window>>,
        make_event: &dyn Fn(bool) -> web_math::draw_mode::WebDrawEvent,
        warn: Option<&str>,
        mark: Option<&'static str>,
    ) -> CpuCanvasFallback {
        let canvas = window.and_then(|w| w.html_canvas());
        let mut running = self.running.borrow_mut();
        let Some(r) = &mut *running else { return CpuCanvasFallback::Unchanged };
        let mut side = match r.draw.fallback_to_cpu(canvas.as_ref(), self.transparent, make_event) {
            CpuFallbackOutcome::Switched { side, clear_last_presented } => {
                if clear_last_presented { r.last_presented = None; }
                if let Some(cpu) = r.draw.cpu_mut() {
                    cpu.set_cap(web_math::cpu_canvas::CpuBackingCap::Permanent);
                    cpu.set_wake(&self.proxy);
                }
                side
            }
            CpuFallbackOutcome::NoCpuCanvas => return CpuCanvasFallback::NoCpuCanvas,
            CpuFallbackOutcome::UpdatedReason => {
                let tier = r.draw.cpu_render_tier();
                let tier_changed = r.app.rt_mut().set_render_tier(tier) | r.in_canvas.set_cpu_render_tier(tier);
                let scale_changed = window.or(self.window.as_ref()).is_some_and(|w| r.sync_surface_scale(w));
                if scale_changed {
                    r.frame_touch.mark_full();
                    r.app.rt_mut().invalidate();
                }
                let (native_scale, paint_native) = {
                    let rt = r.app.rt();
                    (rt.env.scale, web_math::cpu_canvas::cpu_effective_native_size(r.size, rt.viewport, rt.env.scale))
                };
                let allow_scaled = !(r.app.has_compositor() && r.app.compositor_supports_cpu()) && !r.in_canvas.manager.has_visible();
                let upgrade = r.draw.cpu_mut().is_some_and(|cpu| {
                    cpu.set_cap(web_math::cpu_canvas::CpuBackingCap::Permanent);
                    web_math::cpu_canvas::cpu_needs_backing_resize(cpu.size(), paint_native, native_scale, cpu.cap().effective(allow_scaled))
                });
                let blocked = r.cpu_blocked_on_gpu && !r.presented;
                if blocked {
                    r.frame_touch.mark_full();
                    r.note_covered_dirty();
                }
                if (upgrade || tier_changed || blocked || scale_changed) && let Some(w) = window.or(self.window.as_ref()) {
                    r.request_redraw(w);
                }
                return CpuCanvasFallback::UpdatedReason;
            }
            CpuFallbackOutcome::Unchanged => return CpuCanvasFallback::Unchanged,
        };
        if let Some(msg) = warn {
            web_sys::console::warn_1(&msg.into());
        }
        if let Some(mark) = mark {
            crate::marks::mark(mark);
        }
        let matches_shared = side.backend == rune_gpu::Backend::BrowserWebGpu
            && self
                .shared_webgpu
                .as_ref()
                .is_some_and(|shared| side.gpu.device == shared.device);
        let shared_alive = !r.owns_gpu_device && matches_shared;
        let lost_epoch = side.gpu.device_key().as_u64();
        let _ = gpu::unconfigure_surface(&mut side);
        if !shared_alive {
            if matches_shared {
                self.shared_webgpu = None;
            }
            side.gpu.device.destroy();
        }
        drop(side);
        r.mark_gpu_device_lost(Some(lost_epoch));
        r.sync_gpu_panic_state();
        r.app.release_compositor_gpu();
        let tier = r.draw.cpu_render_tier();
        r.in_canvas.release_gpu(tier);
        let rt = r.app.rt_mut();
        rt.transparent = self.transparent;
        self.shared.set_gpu_adapter_info(None);
        crate::window::cpu_takes_atlases_back(rt);
        super::draw::sync_rt_cpu(rt, tier);
        rt.reset_shader_statuses();
        if let Some(w) = window.or(self.window.as_ref()) {
            let _ = r.sync_surface_scale(w);
        }
        if let Some(c) = &canvas { c.style().set_property("opacity", "0").ok(); }
        if let Some(w) = window { r.request_redraw(w); }
        CpuCanvasFallback::Switched
    }

    /// Delivers a permanent GPU fallback notification to both the DOM (bubbling, cancelable
    /// `runegpufallback` `CustomEvent` on `canvas[data-rune-canvas]`) and any registered
    /// `App::on_gpu_fallback` hook. Returns `true` when a `runegpufallback` listener called
    /// `event.preventDefault()`. Must be called without holding a `RefCell` borrow on
    /// `self.running`.
    pub(super) fn notify_gpu_fallback(&mut self, stage: crate::GpuFallbackStage, reason: &str) -> bool {
        let prevented = self.window.as_ref().and_then(|w| w.html_canvas()).is_some_and(|canvas| {
            health::dispatch_gpu_fallback(&canvas, stage.as_str(), reason)
        });
        if let Some(hook) = &mut self.on_gpu_fallback {
            let fallback = crate::GpuFallback::new(stage, reason);
            hook(&fallback);
        }
        prevented
    }

    /// Handles a fatal error reported by `WebFrameHost`: routes swapchain acquisition failures
    /// through [`Self::handle_swapchain_error`] (falling back to `CpuCanvas` on full-window
    /// `CpuFirst` pages instead of terminating the loop), latches `GpuLossPolicy::Terminal`, and
    /// reports fatal pre-Frame-0 CPU paint failures via [`Self::fail_cpu_pre_present_fatal`].
    pub(super) fn finish_frame_fatal(
        &mut self,
        event_loop: &ActiveEventLoop,
        kind: super::frame::FrameFatalKind,
        msg: String,
        embedded: bool,
        document: bool,
    ) {
        if kind == super::frame::FrameFatalKind::Swapchain
            && let Some(window) = self.window.clone()
        {
            self.handle_swapchain_error(event_loop, &window, &msg);
            return;
        }
        if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
            self.enter_terminal_gpu_loss(msg);
            return;
        }
        if let super::frame::FrameFatalKind::CpuPaint(cpu_reason) = kind {
            self.fail_cpu_pre_present_fatal(event_loop, cpu_reason, &msg);
            return;
        }
        super::error(
            &msg,
            self.window.as_ref().and_then(|w| w.html_canvas()).as_ref(),
            embedded,
            document,
        );
        self.end(event_loop);
    }

    /// Terminates the web app after a fatal GPU failure: restores borrowed page/canvas inline
    /// styles first (keeping `data-rune-canvas` during dispatch so host style edits survive
    /// `exiting`), records `window_error`, dispatches `runegpufallback` + `App::on_gpu_fallback`,
    /// logs `console.error` and mounts `<pre data-rune-error>` only when the host did not handle
    /// the fallback, then ends the event loop.
    pub(super) fn fail_gpu_fatal(
        &mut self,
        event_loop: &ActiveEventLoop,
        stage: crate::GpuFallbackStage,
        reason: &str,
        message: &str,
    ) {
        self.fail_gpu_fatal_inner(event_loop, Some((stage, reason)), message, false);
    }

    /// Fatal handler for per-canvas `Loss::SwapchainError`: when an inline primary canvas shares
    /// its WebGPU device with live independent sibling islands, retires only the failed primary
    /// surface (unconfiguring/dropping it without destroying `shared_webgpu`) instead of tearing
    /// down the entire event loop.
    pub(super) fn fail_swapchain_fatal(
        &mut self,
        event_loop: &ActiveEventLoop,
        stage: crate::GpuFallbackStage,
        reason: &str,
        message: &str,
    ) {
        self.fail_gpu_fatal_inner(event_loop, Some((stage, reason)), message, true);
    }

    /// Fatal handler for an unrecoverable pre-Frame-0 `CpuCanvas::paint` failure. Omits
    /// `runegpufallback` / `App::on_gpu_fallback` (excluded under `CpuFirst::Only`, and already
    /// dispatched when any permanent GPU-failure fallback entered `Draw::Cpu`), and preserves live
    /// sibling islands instead of exiting the shared event loop.
    fn fail_cpu_pre_present_fatal(
        &mut self,
        event_loop: &ActiveEventLoop,
        cpu_reason: web_math::draw_mode::CpuReason,
        message: &str,
    ) {
        let fallback = web_math::cpu_canvas::cpu_fatal_notifies_gpu_fallback(cpu_reason)
            .then_some((crate::GpuFallbackStage::Init, message));
        self.fail_gpu_fatal_inner(event_loop, fallback, message, true);
    }

    fn fail_gpu_fatal_inner(
        &mut self,
        event_loop: &ActiveEventLoop,
        fallback: Option<(crate::GpuFallbackStage, &str)>,
        message: &str,
        preserve_siblings: bool,
    ) {
        let canvas = self.window.as_ref().and_then(|w| w.html_canvas());
        self.borrowed.give_back_styles();
        let canvas_hidden_before = canvas.as_ref().is_some_and(health::canvas_hidden_or_detached);
        self.shared.set_window_error(Some(message.to_owned()));
        let fallback_prevented =
            fallback.is_some_and(|(stage, reason)| self.notify_gpu_fallback(stage, reason));
        let canvas_hidden_after = canvas.as_ref().is_some_and(health::canvas_hidden_or_detached);
        let quitting = self.shared.quitting.load(Ordering::Acquire);
        error_with_options(
            message,
            canvas.as_ref(),
            self.embedded,
            self.document,
            fallback_prevented,
            canvas_hidden_before,
            canvas_hidden_after,
            quitting,
        );
        if preserve_siblings && (self.embedded || !self.islands.is_empty()) {
            self.retire_primary_preserving_islands(event_loop);
        } else {
            self.end(event_loop);
        }
    }

    /// Cancels any in-flight or scheduled WebGPU device-loss recovery and discards any pending
    /// replacement device.
    pub(super) fn cancel_webgpu_recovery(&mut self) {
        let (seq, recovery) = &mut self.webgpu_recovery;
        let _ = recovery.step(seq, web_math::gpu_recovery::WebGpuRecoveryEvent::Cancel);
        let pending = self.pending_webgpu_recovery.borrow_mut().take();
        if let Some((_, Ok(ready))) = pending {
            drop(ready.renderer);
            ready.gpu.device.destroy();
        }
    }

    /// Handles a WebGPU `device.lost` event under `GpuLossPolicy::Recover`: either schedules a
    /// bounded re-acquisition (falling back to CPU on full-window `CpuFirst` or pausing in
    /// `Draw::ContextLost` on `GpuFirst` / inline / document) or handles budget exhaustion.
    /// Returns `true` when the app ended.
    pub(super) fn handle_webgpu_loss(&mut self, event_loop: &ActiveEventLoop, why: &str) -> bool {
        use web_math::gpu_recovery::{WebGpuRecoveryEffect, WebGpuRecoveryEvent};
        let effect = {
            let (seq, recovery) = &mut self.webgpu_recovery;
            recovery
                .step(seq, WebGpuRecoveryEvent::DeviceLost { now: Instant::now(), reason: why.to_owned() })
                .into_iter()
                .next()
        };
        match effect {
            None => false,
            Some(WebGpuRecoveryEffect::GiveUp { reason }) => self.finish_webgpu_exhausted(event_loop, &reason),
            Some(WebGpuRecoveryEffect::ScheduleRetry { attempt, delay }) => {
                let Some(window) = self.window.clone() else { return false };
                let action = web_math::loss_action_for_policy(
                    self.gpu_loss_policy,
                    false,
                    self.start == Start::GpuFirst,
                    self.embedded,
                    self.document,
                );
                match action {
                    web_math::LossAction::PauseForRestore => {
                        let mut running = self.running.borrow_mut();
                        let Some(r) = &mut *running else { return false };
                        let Some(side) = r.draw.pause_for_restore(web_math::draw_mode::WebDrawEvent::WebGpuLostPause) else {
                            return false;
                        };
                        r.last_presented = None;
                        web_sys::console::warn_1(&format!("rune: the WebGPU device was lost ({why}); waiting to re-acquire").into());
                        crate::marks::mark("web.gpu.lost");
                        let lost_epoch = side.gpu.device_key().as_u64();
                        side.gpu.device.destroy();
                        drop(side);
                        r.mark_gpu_device_lost(Some(lost_epoch));
                        r.app.release_compositor_gpu();
                        r.in_canvas.release_gpu(None);
                        let rt = r.app.rt_mut();
                        rt.set_render_tier(None);
                        rt.images.invalidate();
                        rt.reset_shader_statuses();
                    }
                    web_math::LossAction::FallbackToCpu { .. } => {
                        let warn = format!("rune: the WebGPU device was lost ({why}); drawing on CPU while recovering");
                        match self.fall_back_to_cpu_canvas(
                            Some(&window),
                            |has_cpu_canvas| web_math::draw_mode::WebDrawEvent::WebGpuLostFallback { has_cpu_canvas },
                            Some(&warn),
                            Some("web.gpu.lost"),
                        ) {
                            CpuCanvasFallback::Switched => {}
                            CpuCanvasFallback::NoCpuCanvas => {
                                self.cancel_webgpu_recovery();
                                return self.finish_webgpu_exhausted(event_loop, why);
                            }
                            CpuCanvasFallback::UpdatedReason | CpuCanvasFallback::Unchanged => return false,
                        }
                    }
                    web_math::LossAction::TerminalLatch | web_math::LossAction::Fatal => {
                        if self.running.borrow().is_none() { return false; }
                        self.cancel_webgpu_recovery();
                        return self.finish_webgpu_exhausted(event_loop, why);
                    }
                }
                self.schedule_webgpu_retry(attempt, delay);
                false
            }
            Some(WebGpuRecoveryEffect::Acquire { .. }) => false,
        }
    }

    fn schedule_webgpu_retry(&self, attempt: crate::machine::Attempt, delay: std::time::Duration) {
        let proxy = self.proxy.clone();
        after(delay, move || {
            proxy.send_event(Wake::WebGpuRecover(attempt)).ok();
        });
    }

    /// Fires when the scheduled WebGPU device-loss recovery backoff timer expires.
    pub(super) fn on_webgpu_recover_due(&mut self, attempt: crate::machine::Attempt) {
        if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal || self.terminal.failed() {
            return;
        }
        use web_math::gpu_recovery::{WebGpuRecoveryEffect, WebGpuRecoveryEvent};
        let probe = {
            let (seq, recovery) = &mut self.webgpu_recovery;
            match recovery.step(seq, WebGpuRecoveryEvent::RetryDue { attempt }).into_iter().next() {
                Some(WebGpuRecoveryEffect::Acquire { attempt }) => attempt,
                _ => return,
            }
        };
        let Some(window) = self.window.clone() else { return };
        let Some(canvas) = window.html_canvas() else { return };
        let (features, size, srgb_blend) = {
            let running = self.running.borrow();
            let Some(r) = &*running else { return };
            if !r.draw.mode().can_recover_webgpu() {
                return;
            }
            (r.app.compositor_features(), r.size, r.app.rt().srgb_blend())
        };
        let reject_software = web_math::gpu_recovery::reject_software_adapters(self.start);
        let transparent = self.transparent;
        let prewarm_effects = self.prewarm_effects;
        let probe_target = self.webgpu_probe_target(&window, Some(size), srgb_blend);
        let (pending, proxy, shared) = (
            self.pending_webgpu_recovery.clone(),
            self.proxy.clone(),
            self.shared.clone(),
        );
        rune_core::web_promise::spawn_local(async move {
            let result = gpu::try_webgpu(&canvas, features, reject_software, probe_target).await;
            if shared.quitting.load(Ordering::Acquire) {
                if let Ok((gpu, _)) = result { gpu.device.destroy(); }
                return;
            }
            let ready = match result {
                Err(err) => Err(err),
                Ok((gpu, surface)) => {
                    let renderer = if let Some((_, format, _)) = gpu::canvas_config(&gpu, &surface, size, srgb_blend, transparent)
                    {
                        let warmed = pipelines::warm(&gpu.device, format, prewarm_effects, &shared).await;
                        if warmed.is_some() {
                            crate::marks::mark("web.gpu.warmed");
                        }
                        warmed
                    } else {
                        None
                    };
                    Ok(gpu::ReadyGpu { gpu, surface, renderer })
                }
            };
            if shared.quitting.load(Ordering::Acquire) || proxy.send_event(Wake::WebGpuRecovered(probe)).is_err() {
                if let Ok(ready_gpu) = ready {
                    drop(ready_gpu.renderer);
                    ready_gpu.gpu.device.destroy();
                }
                return;
            }
            let prev = pending.borrow_mut().replace((probe, ready));
            if let Some((_, Ok(old))) = prev {
                drop(old.renderer);
                old.gpu.device.destroy();
            }
        });
    }

    /// Completes an async WebGPU recovery probe for `attempt`. Returns `true` when exhausted
    /// recovery terminated a `GpuFirst` / inline / document app.
    pub(super) fn on_webgpu_recovered(
        &mut self,
        event_loop: &ActiveEventLoop,
        attempt: crate::machine::Attempt,
    ) -> bool {
        let Some((got_attempt, made)) = self.pending_webgpu_recovery.borrow_mut().take() else { return false };
        let discard = |res: Result<gpu::ReadyGpu, String>| {
            if let Ok(ready) = res {
                drop(ready.renderer);
                ready.gpu.device.destroy();
            }
        };
        if got_attempt != attempt
            || self.terminal.failed()
            || self.gpu_loss_policy == crate::GpuLossPolicy::Terminal
            || !self.webgpu_recovery.1.is_acquiring(attempt)
        {
            discard(made);
            return false;
        }
        let outcome = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else {
                discard(made);
                return false;
            };
            if !r.draw.mode().can_recover_webgpu() {
                discard(made);
                return false;
            }
            let side = made.and_then(|ready| {
                gpu::gpu_side(
                    ready,
                    gpu::GpuSideConfig {
                        size: r.size,
                        start_covered: web_math::web_surface_covered(
                            r.is_doc_hidden(),
                            r.suspended,
                            r.raf_wake.is_occluded(),
                        ),
                        transparent: self.transparent,
                        policy: self.gpu_loss_policy,
                    },
                    r.app.rt_mut(),
                    self.lost.clone(),
                    self.proxy.clone(),
                )
            });
            match side {
                Ok(side) => {
                    use web_math::draw_mode::{WebDrawEffect, WebDrawEvent};
                    let shares_device = self
                        .shared_webgpu
                        .as_ref()
                        .is_some_and(|shared| side.gpu.device == shared.device);
                    r.last_presented = None;
                    let mut mode = r.draw.mode();
                    match mode.step(WebDrawEvent::WebGpuRecovered).into_iter().next() {
                        Some(WebDrawEffect::InstallGpu) => {
                            let adapter_info = std::sync::Arc::new(side.gpu.adapter.get_info());
                            r.draw = Draw::Gpu(side);
                            r.gpu_device_lost = false;
                            r.shares_gpu_device = shares_device;
                            r.sync_gpu_panic_state();
                            self.shared.set_gpu_adapter_info(Some(adapter_info.clone()));
                            let rt = r.app.rt_mut();
                            super::draw::sync_rt_gpu(rt, Some(adapter_info));
                            rt.text.atlas.resident_caches.clear();
                            rt.invalidate();
                            if let Some(window) = &self.window {
                                let _ = r.sync_surface_scale(window);
                            }
                            crate::marks::mark("web.gpu.restored");
                            if let Some(window) = &self.window { r.request_redraw(window); }
                        }
                        Some(WebDrawEffect::StartHandover { restored }) => {
                            side.gpu.queue.submit([]);
                            let barrier = gpu::when_done_or_timeout(
                                &side,
                                &self.proxy,
                                Wake::HandoverBuilt,
                                Wake::HandoverBuiltTimeout(side.gpu.device_key().as_u64()),
                            );
                            {
                                let rt = r.app.rt_mut();
                                rt.text.atlas.resident_caches.clear();
                                rt.invalidate();
                            }
                            let Draw::Cpu { cpu, .. } = std::mem::replace(&mut r.draw, Draw::Moving) else {
                                unreachable!("checked above")
                            };
                            r.draw = Draw::handing_over(cpu, side, Some(barrier));
                            r.gpu_device_lost = false;
                            r.shares_gpu_device = shares_device;
                            r.sync_gpu_panic_state();
                            if restored { crate::marks::mark("web.gpu.restored"); }
                            crate::marks::mark("web.gpu.ready");
                        }
                        _ => {
                            side.gpu.device.destroy();
                            drop(side);
                        }
                    }
                    Ok(())
                }
                Err(why) => Err(why),
            }
        };
        use web_math::gpu_recovery::{WebGpuRecoveryEffect, WebGpuRecoveryEvent};
        match outcome {
            Ok(()) => {
                let (seq, recovery) = &mut self.webgpu_recovery;
                let _ = recovery.step(seq, WebGpuRecoveryEvent::AcquireSucceeded { attempt });
                rune_core::diagnostic::reset_code(rune_core::diagnostic::DiagnosticCode::GpuDeviceLost);
                false
            }
            Err(why) => {
                let effect = {
                    let (seq, recovery) = &mut self.webgpu_recovery;
                    recovery
                        .step(seq, WebGpuRecoveryEvent::AcquireFailed { attempt, now: Instant::now(), reason: why })
                        .into_iter()
                        .next()
                };
                match effect {
                    Some(WebGpuRecoveryEffect::ScheduleRetry { attempt, delay }) => {
                        self.schedule_webgpu_retry(attempt, delay);
                        false
                    }
                    Some(WebGpuRecoveryEffect::GiveUp { reason }) => {
                        self.finish_webgpu_exhausted(event_loop, &reason)
                    }
                    _ => false,
                }
            }
        }
    }

    /// Finalizes an exhausted WebGPU device-loss recovery budget: terminates `GpuFirst` / inline /
    /// document pages, or pins full-window `CpuFirst` pages to `CpuCanvas`, and emits
    /// `GpuFallbackStage::DeviceLost`. Returns `true` when the app ended.
    fn finish_webgpu_exhausted(&mut self, event_loop: &ActiveEventLoop, reason: &str) -> bool {
        let Some(window) = self.window.clone() else { return false };
        let window_key = self.running.borrow().as_ref().map(|r| r.window_key.clone());
        if web_math::gpu_recovery::webgpu_exhausted_is_fatal(
            self.start == Start::GpuFirst,
            self.embedded,
            self.document,
        ) {
            if let Some(r) = &mut *self.running.borrow_mut() {
                r.last_presented = None;
                if r.draw.release_gpu_on_exhausted_fatal() {
                    r.app.release_compositor_gpu();
                    r.in_canvas.release_gpu(None);
                    let rt = r.app.rt_mut();
                    rt.set_render_tier(None);
                    rt.reset_shader_statuses();
                }
            }
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Gpu,
                rune_core::diagnostic::DiagnosticSeverity::Fatal,
                rune_core::diagnostic::DiagnosticCode::GpuSurfaceGiveUp,
                window_key.as_deref(),
                format!("WebGPU recovery exhausted ({reason})"),
            );
            self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::DeviceLost, reason, &device_lost_message(reason));
            return true;
        }
        let fell_back_to_cpu = match self.fall_back_to_cpu_canvas(
            Some(&window),
            |has_cpu_canvas| web_math::draw_mode::WebDrawEvent::WebGpuExhaustedFallback { has_cpu_canvas },
            None,
            None,
        ) {
            CpuCanvasFallback::Switched | CpuCanvasFallback::UpdatedReason => true,
            CpuCanvasFallback::NoCpuCanvas => false,
            CpuCanvasFallback::Unchanged => {
                if self.running.borrow().is_none() { return false; }
                true
            }
        };
        if !fell_back_to_cpu {
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Gpu,
                rune_core::diagnostic::DiagnosticSeverity::Fatal,
                rune_core::diagnostic::DiagnosticCode::GpuSurfaceGiveUp,
                window_key.as_deref(),
                format!("WebGPU recovery exhausted ({reason})"),
            );
            self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::DeviceLost, reason, &device_lost_message(reason));
            return true;
        }
        let msg = format!("WebGPU recovery exhausted ({reason}); the page draws on the CPU");
        web_sys::console::warn_1(&format!("rune: {msg}").into());
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Gpu,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::GpuSoftwareFallback,
            window_key.as_deref(),
            &msg,
        );
        crate::marks::mark("web.gpu.failed");
        let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::DeviceLost, reason);
        false
    }
}

/// The fatal device-loss page message, outlined so both exhausted-recovery exits share one cold
/// formatter instead of inlining two copies into `finish_webgpu_exhausted`.
#[cold]
#[inline(never)]
fn device_lost_message(reason: &str) -> String {
    format!("The GPU device was lost ({reason}). Reload the page to draw again.")
}
