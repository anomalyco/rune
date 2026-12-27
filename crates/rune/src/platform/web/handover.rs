//! CPU-first GPU acquisition, hand-over from the CPU canvas to WebGPU/WebGL2, and device/context
//! loss and restore recovery.

use std::{future::Future, pin::Pin, sync::atomic::Ordering, time::Duration};
use rune_window::platform::web::WindowExtWebSys;

mod loss;
use crate::time::Instant;
use super::{
    Browser, Start, Wake, after, cpu_canvas,
    gpu::{self, Draw, Loss},
    health, pipelines, recovery::CpuCanvasFallback, web_math, yield_turn,
};

impl Browser {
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
                gpu::gpu_side(
                    ready,
                    gpu::GpuSideConfig {
                        size: r.size,
                        start_covered: web_math::web_surface_covered(
                            !r.shared.is_visible(),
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
            let mut reset_loss = false;
            let mut upgrade_redraw = false;
            let is_gl = match side {
                Err(why) => {
                    web_sys::console::warn_1(&format!("rune: the page draws on the CPU ({why})").into());
                    crate::marks::mark("web.gpu.failed");
                    let stage = r.draw.on_pending_gpu_failed(restoring);
                    if let Some(window) = &self.window && r.sync_surface_scale(window) {
                        r.frame_touch.mark_full();
                        r.app.rt_mut().invalidate();
                        upgrade_redraw = true;
                    }
                    let (native_scale, paint_native) = {
                        let rt = r.app.rt();
                        (rt.env.scale, web_math::cpu_canvas::cpu_effective_native_size(r.size, rt.viewport, rt.env.scale))
                    };
                    let allow_scaled = !(r.app.has_compositor() && r.app.compositor_supports_cpu()) && !r.in_canvas.manager.has_visible();
                    if let Some(cpu) = r.draw.cpu_mut() {
                        cpu.set_cap(web_math::cpu_canvas::CpuBackingCap::Permanent);
                        upgrade_redraw |= web_math::cpu_canvas::cpu_needs_backing_resize(cpu.size(), paint_native, native_scale, cpu.cap().effective(allow_scaled));
                    }
                    let tier = r.draw.cpu_render_tier();
                    upgrade_redraw |= r.app.rt_mut().set_render_tier(tier) | r.in_canvas.set_cpu_render_tier(tier);
                    if r.cpu_blocked_on_gpu && !r.presented {
                        r.frame_touch.mark_full();
                        r.note_covered_dirty();
                        upgrade_redraw = true;
                    }
                    fallback = Some((stage, why, r.window_key.clone()));
                    false
                }
                Ok(side) => {
                    use web_math::draw_mode::{WebDrawEffect, WebDrawEvent};
                    let is_gl = side.backend == rune_gpu::Backend::Gl;
                    let shares_device = self
                        .shared_webgpu
                        .as_ref()
                        .is_some_and(|shared| side.gpu.device == shared.device);
                    r.last_presented = None;
                    let mut mode = r.draw.mode();
                    match mode.step(WebDrawEvent::PendingGpuReady { restoring }).into_iter().next() {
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
                            reset_loss = true;
                            if let Some(window) = &self.window { r.request_redraw(window); }
                        }
                        Some(WebDrawEffect::StartHandover { restored }) => {
                            // The browser compiles the renderer's pipelines in its GPU process, in order: a submit
                            // made after them is answered once they're built.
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
                            let Draw::Cpu { cpu, .. } = std::mem::replace(&mut r.draw, Draw::Moving) else { unreachable!("checked above") };
                            r.draw = Draw::handing_over(cpu, side, Some(barrier));
                            r.gpu_device_lost = false;
                            r.shares_gpu_device = shares_device;
                            r.sync_gpu_panic_state();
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
        if watch_webgl.2 {
            self.request_primary_redraw();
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
                    let super::draw::HandingOver { side, seq, state, baseline_error_gen, .. } = &mut **h;
                    let effects = if side.gpu.error_gen() != *baseline_error_gen {
                        state.step(seq, HandoverEvent::GpuError)
                    } else {
                        let _ = side.renderer.poll_breaker_checks(&side.gpu.device);
                        state.step(seq, HandoverEvent::ChecksSettled {
                            still_checking: side.renderer.checking_gpu(),
                        })
                    };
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
        if gpu_redraw { self.request_primary_redraw(); }
    }

    /// The empty-queue barrier submitted after `Renderer::try_new` resolved.
    pub(super) fn on_handover_built(&mut self) {
        use web_math::handover_machine::HandoverEvent;
        let effects = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else { return };
            let Draw::HandingOver(h) = &mut r.draw else { return };
            let super::draw::HandingOver { side, seq, state, baseline_error_gen, barrier, .. } = &mut **h;
            *barrier = None;
            if side.gpu.error_gen() != *baseline_error_gen {
                state.step(seq, HandoverEvent::GpuError)
            } else {
                let _ = side.renderer.poll_breaker_checks(&side.gpu.device);
                state.step(seq, HandoverEvent::Built { checking_gpu: side.renderer.checking_gpu() })
            }
        };
        self.apply_handover_effects(effects);
    }

    /// The initial empty-queue WebGPU or WebGL2 barrier exhausted `FINISH_LIMIT` without resolving.
    /// Ignores stale wakes from a superseded device, already-completed barriers, or a lost device
    /// (handled by `lost_device`).
    pub(super) fn on_handover_built_timeout(&mut self, device_key: u64) {
        let should_timeout = {
            let running = self.running.borrow();
            matches!(
                running.as_ref().map(|r| &r.draw),
                Some(Draw::HandingOver(h))
                    if h.side.gpu.device_key().as_u64() == device_key
                        && !h.side.gpu.is_lost()
                        && h.barrier.as_ref().is_some_and(|b| !b.is_done())
            )
        };
        if should_timeout {
            self.step_handover(web_math::handover_machine::HandoverEvent::BuildTimeout);
        }
    }

    /// `onSubmittedWorkDone` resolved for the submitted hand-over GPU frame `attempt`.
    pub(super) fn on_handover_done(&mut self, attempt: crate::machine::Attempt) {
        self.step_handover(web_math::handover_machine::HandoverEvent::GpuDone { attempt });
    }

    /// The `FINISH_LIMIT` timeout timer fired for `attempt`. Delegates to
    /// [`Self::poll_handover_timeout`] so WebGL2 still gets one final non-blocking poll before an
    /// elapsed deadline fails hand-over.
    pub(super) fn on_handover_timeout(&mut self, _attempt: crate::machine::Attempt) {
        self.poll_handover_timeout();
    }

    /// Checks whether an in-flight hand-over or flip frame has passed `FINISH_LIMIT`. On WebGL2,
    /// gives the device one final non-blocking poll first once the deadline elapses so a tab whose
    /// `requestAnimationFrame` was paused still completes cleanly if the GPU already finished.
    pub(super) fn poll_handover_timeout(&mut self) {
        let now = Instant::now();
        let polled_done = {
            let running = self.running.borrow();
            match running.as_ref().map(|r| &r.draw) {
                Some(Draw::HandingOver(h)) if web_math::needs_device_poll(h.side.backend) => {
                    h.state.expired_gpu_attempt(now).and_then(|attempt| {
                        let barrier = h.barrier.as_ref()?;
                        // A lost device fails the poll; the barrier then stays unfinished and the
                        // timeout below falls back to the CPU as it would without the poll.
                        h.side.gpu.device.poll(rune_gpu::PollType::Poll).ok();
                        barrier.is_done().then_some(attempt)
                    })
                }
                _ => None,
            }
        };
        if let Some(attempt) = polled_done {
            self.on_handover_done(attempt);
        } else {
            self.step_handover(web_math::handover_machine::HandoverEvent::Tick { now });
        }
    }

    fn step_handover(&mut self, event: web_math::handover_machine::HandoverEvent) {
        let effects = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else { return };
            let Draw::HandingOver(h) = &mut r.draw else { return };
            let super::draw::HandingOver { side, seq, state, baseline_error_gen, .. } = &mut **h;
            if side.gpu.error_gen() != *baseline_error_gen {
                state.step(seq, web_math::handover_machine::HandoverEvent::GpuError)
            } else if matches!(event, web_math::handover_machine::HandoverEvent::GpuDone { .. })
                && side.gpu.is_lost()
            {
                return;
            } else {
                state.step(seq, event)
            }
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
                HandoverEffect::RequestRedraw => self.request_primary_redraw(),
                HandoverEffect::Complete => self.complete_handover(),
                HandoverEffect::FailTimeout => self.fail_handover_timeout(),
                HandoverEffect::FailGpuError => self.fail_handover_gpu_error(),
                HandoverEffect::SyncGpuRenderer
                | HandoverEffect::PrecheckFeatures
                | HandoverEffect::DrawGpuFrame
                | HandoverEffect::DrawFlipFrame
                | HandoverEffect::ArmFinishWait { .. } => {}
            }
        }
    }

    /// Completes CPU-to-GPU hand-over after the flip frame's `onSubmittedWorkDone` resolved with
    /// zero uncaptured GPU errors: reveals the GPU canvas and removes the CPU underlay canvas.
    fn complete_handover(&mut self) {
        let completed = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else { return };
            if r.draw.gpu().is_some_and(|side| side.gpu.is_lost()) {
                return;
            }
            let Some(cpu) = r.draw.complete_handover() else { return };
            if let Some(c) = self.window.as_ref().and_then(|w| w.html_canvas()) {
                c.style().remove_property("opacity").ok();
            }
            cpu.remove();
            r.cpu_blocked_on_gpu = false;
            r.last_presented = None;
            let adapter_info = r.draw.gpu().map(|s| std::sync::Arc::new(s.gpu.adapter.get_info()));
            self.shared.set_gpu_adapter_info(adapter_info.clone());
            super::draw::sync_rt_gpu(r.app.rt_mut(), adapter_info.clone());
            r.in_canvas.sync_handover_gpu(adapter_info);
            if let Some(window) = &self.window {
                let _ = r.sync_surface_scale(window);
            }
            r.app.rt_mut().invalidate();
            crate::marks::mark("web.handover.done");
            true
        };
        if completed {
            self.arm_lose_gpu_harness();
            self.request_primary_redraw();
        }
    }

    /// Arms the optional `globalThis.RUNE_LOSE_GPU_AFTER` harness timer after hand-over completes.
    fn arm_lose_gpu_harness(&self) {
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
        if let Some(r) = self.running.borrow_mut().as_mut()
            && let Some(cpu) = r.draw.cpu_mut()
        {
            cpu.set_cap(web_math::cpu_canvas::CpuBackingCap::Permanent);
        }
        self.request_primary_redraw();
        self.cancel_webgpu_recovery();
        let _ = self.notify_gpu_fallback(
            crate::GpuFallbackStage::HandoverTimeout,
            "GPU hand-over frame timed out",
        );
    }

    /// Destroys the GPU device and falls back to the CPU canvas when an uncaptured GPU error fires
    /// during CPU-to-GPU hand-over (preventing a flip onto a broken or blank swapchain).
    pub(super) fn fail_handover_gpu_error(&mut self) {
        let outcome = self.fall_back_to_cpu_canvas(
            None,
            |_| web_math::draw_mode::WebDrawEvent::HandoverFailed,
            Some("rune: the GPU reported an error during hand-over; the page draws on the CPU"),
            Some("web.handover.failed"),
        );
        if !matches!(outcome, CpuCanvasFallback::Switched) {
            return;
        }
        let window_key = self.running.borrow_mut().as_mut().map(|r| {
            if let Some(cpu) = r.draw.cpu_mut() {
                cpu.set_cap(web_math::cpu_canvas::CpuBackingCap::Permanent);
            }
            if !r.presented {
                r.frame_touch.mark_full();
                r.note_covered_dirty();
            }
            r.window_key.clone()
        });
        self.request_primary_redraw();
        self.cancel_webgpu_recovery();
        let reason = "uncaptured GPU error during hand-over";
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
            window_key.as_deref(),
            format!("the page draws on the CPU ({reason})"),
        );
        let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Init, reason);
    }

    fn requested_features(&self) -> rune_gpu::Features {
        match &self.app {
            Some(app) => app.compositor_features,
            None => self.running.borrow().as_ref().map_or(rune_gpu::Features::empty(), |r| r.app.compositor_features()),
        }
    }

    pub(super) fn webgpu_probe_target(
        &self,
        window: &rune_window::window::Window,
        known_size: Option<(u32, u32)>,
        srgb_blend: bool,
    ) -> super::surface::ProbeTarget {
        let (spec_size, fit_height) = match &self.app {
            Some(app) => (app.size, app.fit_height),
            None => self.running.borrow().as_ref().map_or(((0.0, 0.0), false), |r| {
                let scale = r.app.rt().window_scale().max(1e-3);
                ((r.size.0 as f32 / scale, r.size.1 as f32 / scale), r.input.fit_height)
            }),
        };
        super::surface::ProbeTarget::from_window(
            window,
            known_size,
            spec_size,
            self.embedded,
            fit_height,
            self.document,
            srgb_blend,
            self.transparent,
        )
    }

    /// Asks the browser for the GPU immediately (`Start::GpuFirst`), once.
    pub(super) fn ask_gpu(&mut self) {
        if self.gpu_startup.1 != web_math::GpuStartup::Idle || self.start != Start::GpuFirst { return; }
        let Some(window) = self.window.clone() else { return };
        let Some(canvas) = window.html_canvas() else { return };
        self.gpu_startup.1 = web_math::GpuStartup::Done;
        crate::marks::mark("web.gpu.asked");
        let features = self.requested_features();
        let (canvas_now, known_size) = {
            let running = self.running.borrow();
            let now = running.as_ref().map(|r| (r.size, r.app.rt().srgb_blend()));
            let known = running.as_ref().and_then(|r| (!r.suspended).then_some(r.size));
            (now, known)
        };
        let srgb_blend = canvas_now
            .map(|(_, s)| s)
            .or_else(|| self.app.as_ref().map(|a| a.srgb_blend))
            .unwrap_or(true);
        let reject_software = web_math::gpu_recovery::reject_software_adapters(self.start);
        let probe_target = self.webgpu_probe_target(&window, known_size, srgb_blend);
        let prewarm_effects = self.prewarm_effects;
        let (pending, proxy, shared) = (self.pending.clone(), self.proxy.clone(), self.shared.clone());
        rune_core::web_promise::spawn_boxed(Box::pin(async move {
            let result = gpu::gpu(canvas, features, &shared.quitting, reject_software, probe_target).await;
            deliver_gpu(DeliverGpu {
                result, canvas_now, srgb_blend, prewarm_effects,
                pending, proxy, shared, mark_answered: true,
            }).await;
        }));
    }

    /// Canvas is ready on a `CpuFirst` page: on desktop when WebGPU compiles pipelines
    /// asynchronously, kick off the async WebGPU probe now in parallel with pre-Frame-0 font
    /// fetch/decode; mobile defers until `on_first_cpu_frame` (or `on_cpu_needs_gpu`).
    pub(super) fn on_cpu_first_canvas_ready(&mut self) {
        let effects = {
            let (seq, startup) = &mut self.gpu_startup;
            startup.step(seq, web_math::GpuStartupEvent::CanvasReady {
                has_navigator_gpu: health::has_navigator_gpu(),
                compiles_async: pipelines::browser_compiles_async(),
                webgl_enabled: cfg!(feature = "webgl"),
                is_mobile: cpu_canvas::is_mobile(),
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
        let Some(window) = self.window.clone() else { return };
        let Some(canvas) = window.html_canvas() else { return };
        crate::marks::mark("web.gpu.asked");
        let features = self.requested_features();
        let (canvas_now, known_size) = {
            let running = self.running.borrow();
            let now = running.as_ref().map(|r| (r.size, r.app.rt().srgb_blend()));
            let known = running.as_ref().and_then(|r| (!r.suspended).then_some(r.size));
            (now, known)
        };
        let srgb_blend = canvas_now
            .map(|(_, s)| s)
            .or_else(|| self.app.as_ref().map(|a| a.srgb_blend))
            .unwrap_or(true);
        let reject_software = web_math::gpu_recovery::reject_software_adapters(self.start);
        let probe_target = self.webgpu_probe_target(&window, known_size, srgb_blend);
        let prewarm_effects = self.prewarm_effects;
        let (pending, webgpu_err, proxy, shared) = (
            self.pending.clone(),
            self.webgpu_err.clone(),
            self.proxy.clone(),
            self.shared.clone(),
        );
        rune_core::web_promise::spawn_boxed(Box::pin(async move {
            match gpu::try_webgpu(&canvas, features, reject_software, probe_target).await {
                Ok(pair) => deliver_gpu(DeliverGpu {
                    result: Ok(pair), canvas_now, srgb_blend, prewarm_effects,
                    pending, proxy, shared, mark_answered: true,
                }).await,
                Err(err) => {
                    if shared.quitting.load(Ordering::Acquire) { return; }
                    *webgpu_err.borrow_mut() = Some(err);
                    proxy.send_event(Wake::WebGpuFailed).ok();
                }
            }
        }));
    }

    /// Starts WebGL2 setup on a CPU-first page after the quiet window, yielding between setup
    /// stages (`try_webgl2`) and before `Wake::Ready` so `gpu_side` (`Renderer::new`) runs in its
    /// own browser task.
    #[cfg(feature = "webgl")]
    fn ask_webgl2(&mut self) {
        let Some(canvas) = self.window.as_ref().and_then(|w| w.html_canvas()) else { return };
        if self.webgpu_err.borrow().is_none() {
            crate::marks::mark("web.gpu.asked");
        }
        let features = self.requested_features();
        let canvas_now = self.running.borrow().as_ref().map(|r| (r.size, r.app.rt().srgb_blend()));
        let srgb_blend = canvas_now.map_or(true, |(_, s)| s);
        let reject_software = web_math::gpu_recovery::reject_software_adapters(self.start);
        let prewarm_effects = self.prewarm_effects;
        let (pending, webgpu_err, proxy, shared) = (
            self.pending.clone(),
            self.webgpu_err.clone(),
            self.proxy.clone(),
            self.shared.clone(),
        );
        rune_core::web_promise::spawn_boxed(Box::pin(async move {
            let result = match gpu::try_webgl2(&canvas, features, &shared.quitting, reject_software).await {
                Ok(pair) => Ok(pair),
                Err(gl_err) => {
                    let prev = webgpu_err.borrow_mut().take();
                    let webgpu = prev.as_deref().unwrap_or("navigator.gpu unavailable");
                    Err(format!("WebGPU ({webgpu}) and WebGL2 ({gl_err}) unavailable"))
                }
            };
            deliver_gpu(DeliverGpu {
                result, canvas_now, srgb_blend, prewarm_effects,
                pending, proxy, shared, mark_answered: true,
            }).await;
        }));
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

/// Inputs packed for [`deliver_gpu`] (owned `'static` `wasm32` task payload).
struct DeliverGpu {
    result: Result<(crate::render::Gpu, rune_gpu::Surface<'static>), String>,
    canvas_now: Option<((u32, u32), bool)>,
    srgb_blend: bool,
    prewarm_effects: crate::PrewarmEffects,
    pending: std::rc::Rc<std::cell::RefCell<Option<Result<gpu::ReadyGpu, String>>>>,
    proxy: rune_window::event_loop::EventLoopProxy<Wake>,
    shared: std::sync::Arc<crate::app::SharedCore>,
    mark_answered: bool,
}

/// Finishes an async GPU acquisition behind a `wasm32`-only `!Send` `Pin<Box<dyn Future>>` so all
/// outer callers share one state machine:
/// - WebGPU: warms pipelines via `createRenderPipelineAsync` when available and hands the live
///   Pass-2 `Renderer` directly into `ReadyGpu` so `gpu_side` skips a 3rd `Renderer::try_new`.
/// - WebGL2: when `KHR_parallel_shader_compile` is supported, builds and links the real `Renderer`
///   once across browser turns via `pipelines::warm_webgl2` and hands it straight into `gpu_side`;
///   otherwise yields a browser macrotask so synchronous `Renderer::try_new` runs in its own task.
#[inline(never)]
fn deliver_gpu(req: DeliverGpu) -> Pin<Box<dyn Future<Output = ()>>> {
    Box::pin(deliver_gpu_inner(req))
}

#[inline(never)]
async fn deliver_gpu_inner(req: DeliverGpu) {
    let DeliverGpu {
        result, canvas_now, srgb_blend, prewarm_effects, pending, proxy, shared, mark_answered,
    } = req;
    if shared.quitting.load(Ordering::Acquire) {
        if let Ok((gpu, _)) = result { gpu.device.destroy(); }
        return;
    }
    if mark_answered { crate::marks::mark("web.gpu.answered"); }
    let ready = match result {
        Err(err) => Err(err),
        Ok((gpu, surface)) => {
            let backend = gpu.adapter.get_info().backend;
            if backend == rune_gpu::Backend::Gl {
                #[cfg(feature = "webgl")]
                {
                    let size = canvas_now.map_or((1, 1), |(s, _)| s);
                    if let Some((_, format, _)) = gpu::canvas_config(&gpu, &surface, size, srgb_blend, false) {
                        match pipelines::warm_webgl2(&gpu.device, format, &shared.quitting).await {
                            pipelines::WebGlWarm::Ready(renderer) => {
                                finish_deliver(
                                    Ok(gpu::ReadyGpu { gpu, surface, renderer: Some(renderer) }),
                                    pending, proxy, shared,
                                );
                                return;
                            }
                            pipelines::WebGlWarm::Unsupported => {}
                            pipelines::WebGlWarm::Failed(why) => {
                                gpu.device.destroy();
                                finish_deliver(Err(why), pending, proxy, shared);
                                return;
                            }
                            pipelines::WebGlWarm::Aborted => {
                                gpu.device.destroy();
                                return;
                            }
                        }
                    }
                }
                #[cfg(not(feature = "webgl"))]
                {
                    let _ = srgb_blend;
                }
                if web_math::needs_ready_yield(backend) {
                    yield_turn().await;
                }
                Ok(gpu::ReadyGpu { gpu, surface, renderer: None })
            } else {
                let srgb = canvas_now.map_or(srgb_blend, |(_, s)| s);
                let renderer = if let Some(format) = pipelines::surface_render_format(&gpu, &surface, srgb) {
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
        }
    };
    finish_deliver(ready, pending, proxy, shared);
}

fn finish_deliver(
    ready: Result<gpu::ReadyGpu, String>,
    pending: std::rc::Rc<std::cell::RefCell<Option<Result<gpu::ReadyGpu, String>>>>,
    proxy: rune_window::event_loop::EventLoopProxy<Wake>,
    shared: std::sync::Arc<crate::app::SharedCore>,
) {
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
