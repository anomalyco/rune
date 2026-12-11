//! CPU-first GPU acquisition, hand-over from the CPU canvas to WebGPU/WebGL2, and device/context
//! loss and restore recovery.

use std::{sync::atomic::Ordering, time::Duration};
use winit::{event_loop::ActiveEventLoop, platform::web::WindowExtWebSys};
use crate::time::Instant;
use super::{
    Browser, Start, Wake, after,
    gpu::{self, Draw, Loss},
    health, pipelines, recovery::CpuCanvasFallback, web_math, yield_turn,
};

impl Browser {
    /// Installs `webglcontextlost` / `webglcontextrestored` listeners on the page's canvas once
    /// WebGL2 has attached to it. Lives on `Browser` so restore events still arrive after a lost
    /// `GpuSide` has been dropped.
    pub(super) fn ensure_webgl_watch(&mut self) {
        if self.webgl_watch.is_some() { return; }
        let Some(canvas) = self.window.as_ref().and_then(|w| w.canvas()) else { return };
        let (lost, restored_lost, restored_ok, proxy_lost, proxy_restored) = (
            self.lost.clone(),
            self.webgl_restored.clone(),
            self.webgl_restored.clone(),
            self.proxy.clone(),
            self.proxy.clone(),
        );
        self.webgl_watch = Some(health::WebglWatch::new(
            &canvas,
            web_math::webgl_prevent_default(self.gpu_loss_policy),
            move |why| {
                restored_lost.set(false);
                *lost.borrow_mut() = Some(Loss::WebGl(why));
                proxy_lost.send_event(Wake::App).ok();
            },
            move || {
                restored_ok.set(true);
                proxy_restored.send_event(Wake::App).ok();
            },
        ));
    }

    /// The browser lost the GPU device or WebGL2 context. Under `GpuLossPolicy::Recover`, WebGPU
    /// loss triggers bounded re-acquisition (`WebGpuRecovery`), mirroring WebGL2 restore (falling
    /// back to CPU on full-window `CpuFirst` pages or pausing in `Draw::ContextLost` on `GpuFirst`
    /// / inline / document pages). WebGL2 context loss falls back to the CPU canvas on full-window
    /// pages or pauses inline/document pages without exiting, so a later `webglcontextrestored`
    /// brings WebGL2 back. True when the app ended.
    pub(super) fn lost_device(&mut self, event_loop: &ActiveEventLoop) -> bool {
        self.islands.drain_lost_devices(&mut self.shared_webgpu);
        let mut loss = self.lost.borrow_mut().take();
        if loss.is_none()
            && self.webgl_watch.as_ref().is_some_and(health::WebglWatch::is_lost)
            && self.running.borrow().as_ref().is_some_and(|r| r.draw.gpu().is_some_and(|s| s.backend == wgpu::Backend::Gl))
        {
            loss = Some(Loss::WebGl("WebGL2 context lost".into()));
        }
        let Some(loss) = loss else { return false };
        let Some(window) = self.window.clone() else { return false };
        let why = loss.reason();
        let window_key = self.running.borrow().as_ref().map(|r| r.window_key.clone());
        loss.emit_diagnostic(window_key.as_deref());
        if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
            self.enter_terminal_gpu_loss(why.to_owned());
            let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::DeviceLost, why);
            return false;
        }
        if !loss.is_webgl() {
            self.shared_webgpu = None;
            return self.handle_webgpu_loss(event_loop, why);
        }
        match web_math::loss_action_for_policy(self.gpu_loss_policy, true, self.start == Start::GpuFirst, self.embedded, self.document) {
            web_math::LossAction::TerminalLatch => {
                self.enter_terminal_gpu_loss(why.to_owned());
                let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::DeviceLost, why);
                return false;
            }
            web_math::LossAction::Fatal => {
                let message = format!("The GPU device was lost ({why}). Reload the page to draw again.");
                self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::DeviceLost, why, &message);
                return true;
            }
            web_math::LossAction::PauseForRestore => {
                let mut running = self.running.borrow_mut();
                let Some(r) = &mut *running else { return false };
                let Some(side) = r.draw.pause_for_restore(web_math::draw_mode::WebDrawEvent::WebGlLostPause) else {
                    return false;
                };
                r.last_presented = None;
                self.webgl_restoring = false;
                web_sys::console::warn_1(&format!("rune: the WebGL2 context was lost ({why}); waiting for restore").into());
                crate::marks::mark("web.gpu.lost");
                side.gpu.device.destroy();
                drop(side);
                r.note_retained_present_device_lost();
                r.app.release_compositor_gpu();
                r.in_canvas.release_gpu();
                r.app.rt_mut().reset_shader_statuses();
                return false;
            }
            web_math::LossAction::FallbackToCpu { .. } => {}
        }
        let warn = format!("rune: the GPU device was lost ({why}); the page draws on the CPU");
        match self.fall_back_to_cpu_canvas(
            Some(&window),
            |has_cpu_canvas| web_math::draw_mode::WebDrawEvent::WebGlLostFallback { has_cpu_canvas },
            Some(&warn),
            Some("web.gpu.lost"),
        ) {
            CpuCanvasFallback::Switched => {
                self.webgl_restoring = false;
                false
            }
            CpuCanvasFallback::NoCpuCanvas => {
                let message = format!("The GPU device was lost ({why}). Reload the page to draw again.");
                self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::DeviceLost, why, &message);
                true
            }
            CpuCanvasFallback::UpdatedReason | CpuCanvasFallback::Unchanged => false,
        }
    }

    /// Handles an async browser WebGPU error-scope rejection of the primary uber shader or
    /// pipeline (`Renderer::poll_uber_check`). On a GPU-first page, records `window_error`, shows
    /// the error on the page and ends the app so it never stays blank; on a CPU-first page, stays
    /// on or falls back to the CPU 2D canvas. Returns true when the app ended.
    pub(super) fn failed_shader(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let why = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else { return false };
            r.draw.gpu_mut().and_then(|side| side.renderer.poll_uber_check())
        };
        let Some(why) = why else { return false };
        self.cancel_webgpu_recovery();
        if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
            self.enter_terminal_gpu_loss(format!("The GPU rejected Rune's shader ({why})."));
            let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Shader, &why);
            return false;
        }
        let Some(window) = self.window.clone() else { return false };
        if self.start == Start::GpuFirst || self.embedded || self.document {
            let message = format!("The GPU rejected Rune's shader ({why}).");
            self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::Shader, &why, &message);
            return true;
        }
        let warn = format!("rune: the GPU rejected the renderer shader ({why}); the page draws on the CPU");
        match self.fall_back_to_cpu_canvas(
            Some(&window),
            |has_cpu_canvas| web_math::draw_mode::WebDrawEvent::ShaderFailedFallback { has_cpu_canvas },
            Some(&warn),
            Some("web.gpu.failed"),
        ) {
            CpuCanvasFallback::Switched => {
                let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Shader, &why);
                false
            }
            CpuCanvasFallback::NoCpuCanvas => {
                let message = format!("The GPU rejected Rune's shader ({why}).");
                self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::Shader, &why, &message);
                true
            }
            CpuCanvasFallback::UpdatedReason | CpuCanvasFallback::Unchanged => false,
        }
    }

    /// Rebuilds the WebGL2 `GpuSide` after `webglcontextrestored` fires on the canvas.
    /// Enters `GpuLossPolicy::Terminal` latched state on web: keeps the page and canvas alive in
    /// the DOM (never calling `self.end(event_loop)`), drops `GpuSide` and calls
    /// `release_compositor_gpu()`, refuses CPU fallback and WebGL2 restore, records the first
    /// reason in `SharedCore::window_error`, and wakes `AppSpec::poll` once.
    pub(super) fn enter_terminal_gpu_loss(&mut self, reason: String) {
        // Its one effect, `Latch`, is the rest of this function; a page already latched does none of it.
        if self.terminal.step(web_math::gpu_recovery::WebTerminalEvent::Enter).is_empty() {
            return;
        }
        self.cancel_webgpu_recovery();
        let bounded = crate::render::loss_latch::truncate_reason(&reason, crate::render::loss_latch::GpuFailureKind::DeviceLost);
        self.webgl_restored.set(false);
        self.webgl_restoring = false;
        self.shared.set_window_error(Some(bounded));
        crate::marks::mark("web.gpu.lost");
        let window = self.window.clone();
        if let Some(r) = &mut *self.running.borrow_mut() {
            r.last_presented = None;
            r.shutdown_retained_present();
            r.draw.enter_terminal_failed();
            r.app.release_compositor_gpu();
            r.in_canvas.release_gpu();
            r.app.rt_mut().reset_shader_statuses();
            r.app.cancel_frame_captures(crate::CaptureError::DeviceLost);
    r.app.cancel_after_presented();
            r.teardown_terminal_input(window.as_ref());
        }
        self.proxy.send_event(Wake::App).ok();
    }

    /// Handles `Wake::App` while `terminal` is latched: runs `AppSpec::poll` once without
    /// redrawing, applies non-GPU requests (page title, clipboard, quit), and stays idle.
    pub(super) fn drain_terminal_wake(&mut self, event_loop: &ActiveEventLoop) {
        let requests = self.shared.take_window();
        if let Some(scheme) = requests.color_scheme {
            crate::window::set_app_color_scheme_state(scheme);
        }
        if requests.quit.is_some() {
            self.end(event_loop);
            return;
        }
        let Some(window) = self.window.as_ref() else { return };
        let should_end = if let Some(r) = &mut *self.running.borrow_mut() {
            let _ = r.app.drain_updates();
            for effect in self.terminal.step(web_math::gpu_recovery::WebTerminalEvent::AppWake) {
                match effect {
                    web_math::gpu_recovery::WebTerminalEffect::PollHidden => { let _ = r.app.poll_hidden(); }
                    web_math::gpu_recovery::WebTerminalEffect::Latch => {}
                }
            }
            r.commit_requests(window);
            r.app.rt_mut().shell_request.take().is_some()
        } else {
            false
        };
        if should_end {
            self.end(event_loop);
        }
    }

    pub(super) fn maybe_restore_webgl(&mut self) {
        if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal || self.terminal.failed() {
            self.webgl_restored.set(false);
            return;
        }
        if !self.webgl_restored.get() || self.webgl_restoring { return; }
        if self.webgl_watch.as_ref().is_some_and(health::WebglWatch::is_lost) { return; }
        let (features, canvas_now, srgb_blend) = {
            let running = self.running.borrow();
            let Some(r) = &*running else { return };
            if !r.draw.mode().can_restore_webgl() {
                self.webgl_restored.set(false);
                return;
            }
            let srgb = r.app.rt().srgb_blend();
            (r.app.compositor_features(), Some((r.size, srgb)), srgb)
        };
        let Some(canvas) = self.window.as_ref().and_then(|w| w.canvas()) else { return };
        self.webgl_restored.set(false);
        #[cfg(feature = "webgl")]
        {
            self.webgl_restoring = true;
            let reject_software = web_math::gpu_recovery::reject_software_adapters(self.start);
            let (pending, proxy, shared) = (self.pending.clone(), self.proxy.clone(), self.shared.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let result = gpu::try_webgl2(&canvas, features, &shared.quitting, reject_software).await;
                deliver_gpu(result, canvas_now, srgb_blend, pending, proxy, shared, false).await;
            });
        }
        #[cfg(not(feature = "webgl"))]
        let _ = (canvas, features, canvas_now, srgb_blend);
    }

    /// The GPU answered while the page draws on the CPU (initial CPU-first hand-over) or after
    /// `webglcontextrestored`: its side is made and either handed over from the CPU canvas or
    /// installed directly for inline/document pages waiting in `Draw::ContextLost`.
    pub(super) fn gpu_came(&mut self) {
        let mut fallback = None;
        let watch_webgl = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else { return };
            let can_take = web_math::cpu_canvas::can_take_pending_gpu(
                r.presented,
                r.cpu_blocked_on_gpu,
                self.start,
                r.draw.mode(),
                self.webgl_restoring,
            );
            if !can_take { return; }
            let Some(made) = self.pending.borrow_mut().take() else { return };
            let restoring = std::mem::take(&mut self.webgl_restoring);
            if !restoring && self.start.is_cpu_first() {
                let (seq, startup) = &mut self.gpu_startup;
                let _ = startup.step(seq, web_math::GpuStartupEvent::WebGpuSucceeded);
            }
            let side = made.and_then(|ready| {
                gpu::gpu_side(ready, r.size, r.app.rt_mut(), self.transparent, self.gpu_loss_policy, self.lost.clone(), self.proxy.clone())
            });
            let mut reset_loss = false;
            let mut upgrade_redraw = false;
            let is_gl = match side {
                Err(why) => {
                    web_sys::console::warn_1(&format!("rune: the page draws on the CPU ({why})").into());
                    crate::marks::mark("web.gpu.failed");
                    let stage = r.draw.on_pending_gpu_failed(restoring);
                    if let Some(cpu) = r.draw.cpu_mut() {
                        cpu.set_boot_cap(false);
                        upgrade_redraw = web_math::cpu_canvas::cpu_needs_dpr_upgrade_redraw(cpu.size(), r.size);
                    }
                    fallback = Some((stage, why, r.window_key.clone()));
                    false
                }
                Ok(side) => {
                    use web_math::draw_mode::{WebDrawEffect, WebDrawEvent};
                    let is_gl = side.backend == wgpu::Backend::Gl;
                    r.last_presented = None;
                    let mut mode = r.draw.mode();
                    match mode.step(WebDrawEvent::PendingGpuReady { restoring }).into_iter().next() {
                        Some(WebDrawEffect::InstallGpu) => {
                            r.draw = Draw::Gpu(side);
                            let rt = r.app.rt_mut();
                            rt.set_renderer_kind(crate::RendererKind::Gpu);
                            rt.invalidate();
                            crate::marks::mark("web.gpu.restored");
                            reset_loss = true;
                            if let Some(window) = &self.window { window.request_redraw(); }
                        }
                        Some(WebDrawEffect::StartHandover { restored }) => {
                            // The browser compiles the renderer's pipelines in its GPU process, in order: a submit
                            // made after them is answered once they're built.
                            side.gpu.queue.submit([]);
                            let barrier = gpu::when_done(&side, &self.proxy, Wake::HandoverBuilt);
                            {
                                let rt = r.app.rt_mut();
                                rt.text.atlas.resident_caches.clear();
                                rt.invalidate();
                            }
                            let Draw::Cpu { cpu, .. } = std::mem::replace(&mut r.draw, Draw::Moving) else { unreachable!("checked above") };
                            r.draw = Draw::handing_over(cpu, side, Some(barrier));
                            if restored {
                                crate::marks::mark("web.gpu.restored");
                                reset_loss = true;
                            }
                            crate::marks::mark("web.gpu.ready");
                        }
                        _ => {
                            side.gpu.device.destroy();
                            drop(side);
                        }
                    }
                    is_gl
                }
            };
            (is_gl, reset_loss, upgrade_redraw)
        };
        if watch_webgl.1 {
            rune_core::diagnostic::reset_code(rune_core::diagnostic::DiagnosticCode::GpuDeviceLost);
        }
        if watch_webgl.2 && let Some(window) = &self.window {
            window.request_redraw();
        }
        if let Some((stage, why, window_key)) = fallback {
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
                Some(window_key.as_str()),
                format!("the page draws on the CPU ({why})"),
            );
            let _ = self.notify_gpu_fallback(stage, &why);
        } else if watch_webgl.0 {
            self.ensure_webgl_watch();
        }
    }

    /// An async browser error-scope check (`uber_check` or a lazy feature breaker) resolved.
    /// Advances any answered feature breakers without encoding a GPU frame, then either advances
    /// `Draw::HandingOver` or requests one redraw for `Draw::Gpu` once all checks have cleared.
    pub(super) fn on_gpu_check(&mut self) {
        use web_math::handover_machine::{HandoverEvent, should_redraw_after_gpu_check};
        let (handover_effects, gpu_redraw) = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else { return };
            match &mut r.draw {
                Draw::HandingOver(h) => {
                    let super::draw::HandingOver { side, seq, state, .. } = &mut **h;
                    let _ = side.renderer.poll_breaker_checks(&side.gpu.device);
                    let effects = state.step(seq, HandoverEvent::ChecksSettled {
                        still_checking: side.renderer.checking_gpu(),
                    });
                    (effects, false)
                }
                Draw::Gpu(side) => {
                    let settled = side.renderer.poll_breaker_checks(&side.gpu.device)
                        | r.in_canvas.poll_gpu_checks(&side.gpu);
                    let shaders_changed = crate::frame::host_step::flush_element_shader_statuses(
                        &mut side.renderer,
                        &side.gpu,
                        r.app.rt_mut(),
                    );
                    if shaders_changed {
                        r.frame_touch.mark_full();
                    }
                    let redraw = shaders_changed
                        || should_redraw_after_gpu_check(
                            side.renderer.checking_gpu(),
                            settled,
                            r.last_presented.is_some(),
                        );
                    (crate::machine::Effects::none(), redraw)
                }
                _ => (crate::machine::Effects::none(), false),
            }
        };
        self.apply_handover_effects(handover_effects);
        if gpu_redraw && let Some(window) = &self.window { window.request_redraw(); }
    }

    /// The empty-queue barrier submitted after `Renderer::try_new` resolved.
    pub(super) fn on_handover_built(&mut self) {
        use web_math::handover_machine::HandoverEvent;
        let effects = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else { return };
            let Draw::HandingOver(h) = &mut r.draw else { return };
            let super::draw::HandingOver { side, seq, state, barrier, .. } = &mut **h;
            *barrier = None;
            let _ = side.renderer.poll_breaker_checks(&side.gpu.device);
            state.step(seq, HandoverEvent::Built { checking_gpu: side.renderer.checking_gpu() })
        };
        self.apply_handover_effects(effects);
    }

    /// `onSubmittedWorkDone` resolved for the submitted hand-over GPU frame `attempt`.
    pub(super) fn on_handover_done(&mut self, attempt: crate::machine::Attempt) {
        self.step_handover(web_math::handover_machine::HandoverEvent::GpuDone { attempt });
    }

    /// The `FINISH_LIMIT` timeout timer fired for `attempt`. On WebGL2, gives the device one
    /// final non-blocking poll first so a tab that was hidden (pausing rAF) still completes
    /// cleanly if the GPU already finished.
    pub(super) fn on_handover_timeout(&mut self, attempt: crate::machine::Attempt) {
        let polled_done = {
            let running = self.running.borrow();
            match running.as_ref().map(|r| &r.draw) {
                Some(Draw::HandingOver(h))
                    if h.state.waiting_for_gpu() && web_math::needs_device_poll(h.side.backend) =>
                {
                    if let Some(barrier) = h.barrier.as_ref() {
                        // A lost device fails the poll; the barrier then stays unfinished and the
                        // timeout below falls back to the CPU as it would without the poll.
                        h.side.gpu.device.poll(wgpu::PollType::Poll).ok();
                        barrier.is_done()
                    } else {
                        false
                    }
                }
                _ => false,
            }
        };
        if polled_done {
            self.on_handover_done(attempt);
        } else {
            self.poll_handover_timeout();
        }
    }

    /// Checks whether a hand-over frame in `WaitingDone` has passed `FINISH_LIMIT`.
    pub(super) fn poll_handover_timeout(&mut self) {
        self.step_handover(web_math::handover_machine::HandoverEvent::Tick { now: Instant::now() });
    }

    fn step_handover(&mut self, event: web_math::handover_machine::HandoverEvent) {
        let effects = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else { return };
            let Draw::HandingOver(h) = &mut r.draw else { return };
            let super::draw::HandingOver { seq, state, .. } = &mut **h;
            state.step(seq, event)
        };
        self.apply_handover_effects(effects);
    }

    fn apply_handover_effects(
        &mut self,
        effects: crate::machine::Effects<web_math::handover_machine::HandoverEffect>,
    ) {
        use web_math::handover_machine::HandoverEffect;
        for effect in effects {
            match effect {
                HandoverEffect::RequestRedraw => {
                    if let Some(window) = &self.window { window.request_redraw(); }
                }
                HandoverEffect::FailTimeout => self.fail_handover_timeout(),
                HandoverEffect::SyncGpuRenderer
                | HandoverEffect::PrecheckFeatures
                | HandoverEffect::DrawGpuFrame
                | HandoverEffect::DrawFlipFrame
                | HandoverEffect::ArmFinishWait { .. }
                | HandoverEffect::Complete => {}
            }
        }
    }

    /// Arms the optional `globalThis.RUNE_LOSE_GPU_AFTER` harness timer after hand-over completes.
    pub(super) fn arm_lose_gpu_harness(&self) {
        if let Some(ms) = js_sys::Reflect::get(&js_sys::global(), &"RUNE_LOSE_GPU_AFTER".into()).ok().and_then(|v| v.as_f64()) {
            let (lost, proxy) = (self.lost.clone(), self.proxy.clone());
            after(Duration::from_millis(ms as u64), move || {
                *lost.borrow_mut() = Some(Loss::WebGpu("RUNE_LOSE_GPU_AFTER".into()));
                proxy.send_event(Wake::App).ok();
            });
        }
    }

    /// Destroys the timed-out GPU device and falls back to the CPU canvas after `FINISH_LIMIT`.
    fn fail_handover_timeout(&mut self) {
        let outcome = self.fall_back_to_cpu_canvas(
            None,
            |_| web_math::draw_mode::WebDrawEvent::HandoverTimedOut,
            Some("rune: the GPU didn't finish its first frame; the page draws on the CPU"),
            Some("web.handover.failed"),
        );
        if !matches!(outcome, CpuCanvasFallback::Switched) {
            return;
        }
        let upgrade_redraw = self.running.borrow_mut().as_mut().is_some_and(|r| {
            r.draw.cpu_mut().is_some_and(|cpu| {
                cpu.set_boot_cap(false);
                web_math::cpu_canvas::cpu_needs_dpr_upgrade_redraw(cpu.size(), r.size)
            })
        });
        if upgrade_redraw && let Some(window) = &self.window {
            window.request_redraw();
        }
        self.cancel_webgpu_recovery();
        let _ = self.notify_gpu_fallback(
            crate::GpuFallbackStage::HandoverTimeout,
            "GPU hand-over frame timed out",
        );
    }

    fn requested_features(&self) -> wgpu::Features {
        match &self.app {
            Some(app) => app.compositor_features,
            None => self.running.borrow().as_ref().map_or(wgpu::Features::empty(), |r| r.app.compositor_features()),
        }
    }

    /// Asks the browser for the GPU immediately (`Start::GpuFirst`), once.
    pub(super) fn ask_gpu(&mut self) {
        if self.gpu_startup.1 != web_math::GpuStartup::Idle || self.start != Start::GpuFirst { return; }
        let Some(canvas) = self.window.as_ref().and_then(|w| w.canvas()) else { return };
        self.gpu_startup.1 = web_math::GpuStartup::Done;
        crate::marks::mark("web.gpu.asked");
        let features = self.requested_features();
        let canvas_now = self.running.borrow().as_ref().map(|r| (r.size, r.app.rt().srgb_blend()));
        let srgb_blend = canvas_now
            .map(|(_, s)| s)
            .or_else(|| self.app.as_ref().map(|a| a.srgb_blend))
            .unwrap_or(true);
        let reject_software = web_math::gpu_recovery::reject_software_adapters(self.start);
        let (pending, proxy, shared) = (self.pending.clone(), self.proxy.clone(), self.shared.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let result = gpu::gpu(canvas, features, &shared.quitting, reject_software).await;
            deliver_gpu(result, canvas_now, srgb_blend, pending, proxy, shared, true).await;
        });
    }

    /// Canvas is ready on a `CpuFirst` page: when WebGPU compiles pipelines asynchronously, kick
    /// off the async WebGPU probe now in parallel with pre-Frame-0 font fetch/decode.
    pub(super) fn on_cpu_first_canvas_ready(&mut self) {
        let effects = {
            let (seq, startup) = &mut self.gpu_startup;
            startup.step(seq, web_math::GpuStartupEvent::CanvasReady {
                has_navigator_gpu: health::has_navigator_gpu(),
                compiles_async: pipelines::browser_compiles_async(),
                webgl_enabled: cfg!(feature = "webgl"),
            })
        };
        self.run_gpu_startup_effects(effects);
    }

    /// First CPU frame presented on a `CpuFirst` page: arms the GPU startup state machine.
    pub(super) fn on_first_cpu_frame(&mut self, at: Instant) {
        let effects = {
            let (seq, startup) = &mut self.gpu_startup;
            startup.step(seq, web_math::GpuStartupEvent::FirstPresented {
                at,
                has_navigator_gpu: health::has_navigator_gpu(),
                compiles_async: pipelines::browser_compiles_async(),
                webgl_enabled: cfg!(feature = "webgl"),
            })
        };
        self.run_gpu_startup_effects(effects);
    }

    /// A non-ambient CPU frame drew: resets the quiet window if synchronous GPU setup is waiting.
    pub(super) fn on_cpu_frame_drawn(&mut self, at: Instant) {
        let (seq, startup) = &mut self.gpu_startup;
        let _ = startup.step(seq, web_math::GpuStartupEvent::FrameDrawn { at });
    }

    /// A frame hit a non-degradable `NeedsGpu` error on the CPU canvas: start or escalate GPU
    /// acquisition immediately on the next macrotask instead of waiting for frame 1 or quiet.
    pub(super) fn on_cpu_needs_gpu(&mut self, at: Instant) {
        let effects = {
            let (seq, startup) = &mut self.gpu_startup;
            startup.step(seq, web_math::GpuStartupEvent::NeedsGpu {
                at,
                has_navigator_gpu: health::has_navigator_gpu(),
                webgl_enabled: cfg!(feature = "webgl"),
            })
        };
        self.run_gpu_startup_effects(effects);
    }

    /// A scheduled CPU-first GPU startup timer fired.
    pub(super) fn gpu_startup_due(&mut self, attempt: crate::machine::Attempt) {
        if !self.start.is_cpu_first() { return; }
        let effects = {
            let (seq, startup) = &mut self.gpu_startup;
            startup.step(seq, web_math::GpuStartupEvent::CheckDue { attempt, now: Instant::now() })
        };
        self.run_gpu_startup_effects(effects);
    }

    /// The CPU-first WebGPU probe failed; defer WebGL2 fallback until quiet, or stay on CPU.
    pub(super) fn webgpu_probe_failed(&mut self) {
        if !self.start.is_cpu_first() { return; }
        let effects = {
            let (seq, startup) = &mut self.gpu_startup;
            startup.step(seq, web_math::GpuStartupEvent::WebGpuFailed { now: Instant::now() })
        };
        self.run_gpu_startup_effects(effects);
    }

    fn run_gpu_startup_effects(&mut self, effects: crate::machine::Effects<web_math::GpuStartupEffect>) {
        for effect in effects {
            match effect {
                web_math::GpuStartupEffect::ScheduleCheck { attempt, delay } => {
                    let proxy = self.proxy.clone();
                    after(delay, move || { proxy.send_event(Wake::StartGpu(attempt)).ok(); });
                }
                web_math::GpuStartupEffect::AskWebGpu => self.ask_webgpu(),
                web_math::GpuStartupEffect::AskWebGl2 => {
                    #[cfg(feature = "webgl")]
                    self.ask_webgl2();
                    #[cfg(not(feature = "webgl"))]
                    self.fail_no_backend();
                }
                web_math::GpuStartupEffect::FailNoBackend => self.fail_no_backend(),
            }
        }
    }

    /// Probes WebGPU only on a CPU-first page. On failure, signals `Wake::WebGpuFailed` so any
    /// synchronous WebGL2 fallback still waits for a quiet window instead of running immediately.
    fn ask_webgpu(&mut self) {
        let Some(canvas) = self.window.as_ref().and_then(|w| w.canvas()) else { return };
        crate::marks::mark("web.gpu.asked");
        let features = self.requested_features();
        let canvas_now = self.running.borrow().as_ref().map(|r| (r.size, r.app.rt().srgb_blend()));
        let srgb_blend = canvas_now
            .map(|(_, s)| s)
            .or_else(|| self.app.as_ref().map(|a| a.srgb_blend))
            .unwrap_or(true);
        let reject_software = web_math::gpu_recovery::reject_software_adapters(self.start);
        let (pending, webgpu_err, proxy, shared) = (
            self.pending.clone(),
            self.webgpu_err.clone(),
            self.proxy.clone(),
            self.shared.clone(),
        );
        wasm_bindgen_futures::spawn_local(async move {
            match gpu::try_webgpu(&canvas, features, reject_software).await {
                Ok(pair) => deliver_gpu(Ok(pair), canvas_now, srgb_blend, pending, proxy, shared, true).await,
                Err(err) => {
                    if shared.quitting.load(Ordering::Acquire) { return; }
                    *webgpu_err.borrow_mut() = Some(err);
                    proxy.send_event(Wake::WebGpuFailed).ok();
                }
            }
        });
    }

    /// Starts WebGL2 setup on a CPU-first page after the quiet window, yielding between setup
    /// stages (`try_webgl2`) and before `Wake::Ready` so `gpu_side` (`Renderer::new`) runs in its
    /// own browser task.
    #[cfg(feature = "webgl")]
    fn ask_webgl2(&mut self) {
        let Some(canvas) = self.window.as_ref().and_then(|w| w.canvas()) else { return };
        if self.webgpu_err.borrow().is_none() {
            crate::marks::mark("web.gpu.asked");
        }
        let features = self.requested_features();
        let canvas_now = self.running.borrow().as_ref().map(|r| (r.size, r.app.rt().srgb_blend()));
        let srgb_blend = canvas_now.map_or(true, |(_, s)| s);
        let reject_software = web_math::gpu_recovery::reject_software_adapters(self.start);
        let (pending, webgpu_err, proxy, shared) = (
            self.pending.clone(),
            self.webgpu_err.clone(),
            self.proxy.clone(),
            self.shared.clone(),
        );
        wasm_bindgen_futures::spawn_local(async move {
            let result = match gpu::try_webgl2(&canvas, features, &shared.quitting, reject_software).await {
                Ok(pair) => Ok(pair),
                Err(gl_err) => {
                    let prev = webgpu_err.borrow_mut().take();
                    let webgpu = prev.as_deref().unwrap_or("navigator.gpu unavailable");
                    Err(format!("WebGPU ({webgpu}) and WebGL2 ({gl_err}) unavailable"))
                }
            };
            deliver_gpu(result, canvas_now, srgb_blend, pending, proxy, shared, true).await;
        });
    }

    /// Reports that no GPU backend is available on a CPU-first page so it stays on the CPU.
    fn fail_no_backend(&mut self) {
        let prev = self.webgpu_err.borrow_mut().take();
        if prev.is_none() {
            crate::marks::mark("web.gpu.asked");
        }
        crate::marks::mark("web.gpu.answered");
        let why = prev.as_deref().unwrap_or("navigator.gpu unavailable");
        *self.pending.borrow_mut() = Some(Err(format!(
            "WebGPU adapter unavailable (HTTPS and WebGPU are required): {why}"
        )));
        self.gpu_came();
    }
}

/// Finishes an async GPU acquisition:
/// - WebGPU: warms pipelines via `createRenderPipelineAsync` when available and hands the live
///   Pass-2 `Renderer` directly into `ReadyGpu` so `gpu_side` skips a 3rd `Renderer::try_new`.
/// - WebGL2: when `KHR_parallel_shader_compile` is supported, builds and links the real `Renderer`
///   once across browser turns via `pipelines::warm_webgl2` and hands it straight into `gpu_side`;
///   otherwise yields a browser macrotask so synchronous `Renderer::try_new` runs in its own task.
async fn deliver_gpu(
    result: Result<(crate::render::Gpu, wgpu::Surface<'static>), String>,
    canvas_now: Option<((u32, u32), bool)>,
    srgb_blend: bool,
    pending: std::rc::Rc<std::cell::RefCell<Option<Result<gpu::ReadyGpu, String>>>>,
    proxy: winit::event_loop::EventLoopProxy<Wake>,
    shared: std::sync::Arc<crate::app::SharedCore>,
    mark_answered: bool,
) {
    if shared.quitting.load(Ordering::Acquire) {
        if let Ok((gpu, _)) = result { gpu.device.destroy(); }
        return;
    }
    if mark_answered { crate::marks::mark("web.gpu.answered"); }
    let ready = match result {
        Err(err) => Err(err),
        Ok((gpu, surface)) => {
            let backend = gpu.adapter.get_info().backend;
            if backend == wgpu::Backend::Gl {
                #[cfg(feature = "webgl")]
                {
                    let size = canvas_now.map_or((1, 1), |(s, _)| s);
                    if let Some((_, format, _)) = gpu::canvas_config(&gpu, &surface, size, srgb_blend, false) {
                        match pipelines::warm_webgl2(&gpu.device, format, &shared.quitting).await {
                            pipelines::WebGlWarm::Ready(renderer) => {
                                Ok(gpu::ReadyGpu { gpu, surface, renderer: Some(renderer) })
                            }
                            pipelines::WebGlWarm::Unsupported => {
                                if web_math::needs_ready_yield(backend) {
                                    yield_turn().await;
                                }
                                Ok(gpu::ReadyGpu { gpu, surface, renderer: None })
                            }
                            pipelines::WebGlWarm::Failed(why) => {
                                gpu.device.destroy();
                                Err(why)
                            }
                            pipelines::WebGlWarm::Aborted => {
                                gpu.device.destroy();
                                return;
                            }
                        }
                    } else {
                        if web_math::needs_ready_yield(backend) {
                            yield_turn().await;
                        }
                        Ok(gpu::ReadyGpu { gpu, surface, renderer: None })
                    }
                }
                #[cfg(not(feature = "webgl"))]
                {
                    let _ = srgb_blend;
                    if web_math::needs_ready_yield(backend) {
                        yield_turn().await;
                    }
                    Ok(gpu::ReadyGpu { gpu, surface, renderer: None })
                }
            } else {
                let srgb = canvas_now.map_or(srgb_blend, |(_, s)| s);
                let renderer = if let Some(format) = pipelines::surface_render_format(&gpu, &surface, srgb) {
                    let warmed = pipelines::warm(&gpu.device, format).await;
                    if warmed.is_some() {
                        crate::marks::mark("web.gpu.warmed");
                    }
                    warmed
                } else {
                    None
                };
                Ok(gpu::ReadyGpu { gpu, surface, renderer })
            }
        }
    };
    // A loop that has closed was quit while the GPU started.
    if shared.quitting.load(Ordering::Acquire) || proxy.send_event(Wake::Ready).is_err() {
        if let Ok(ready_gpu) = ready {
            drop(ready_gpu.renderer);
            ready_gpu.gpu.device.destroy();
        }
        return;
    }
    *pending.borrow_mut() = Some(ready);
}
