//! WebGL2 context-loss watching, device/shader loss handling, terminal GPU-loss latch, and
//! WebGL2 context restore scheduling for [`Browser`].

use crate::platform::web::app::WebAppExt as _;
use rune_window::{event_loop::ActiveEventLoop, platform::web::WindowExtWebSys};

#[cfg(feature = "webgl")]
use super::{DeliverGpu, deliver_gpu};
#[cfg(feature = "webgl")]
use super::super::gpu;
use super::super::{
    Browser, Start, Wake,
    gpu::Loss,
    health,
    recovery::CpuCanvasFallback,
    web_math,
};

impl Browser {
    /// Installs `webglcontextlost` / `webglcontextrestored` listeners on the page's canvas once
    /// WebGL2 has attached to it. Lives on `Browser` so restore events still arrive after a lost
    /// `GpuSide` has been dropped.
    pub(in crate::platform::web) fn ensure_webgl_watch(&mut self) {
        if self.webgl_watch.is_some() {
            return;
        }
        let Some(canvas) = self.window.as_ref().and_then(|w| w.html_canvas()) else {
            return;
        };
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
    pub(in crate::platform::web) fn lost_device(&mut self, event_loop: &ActiveEventLoop) -> bool {
        self.islands.drain_lost_devices(&mut self.shared_webgpu);
        if self.islands.should_exit_loop() {
            event_loop.exit();
            return true;
        }
        let mut loss = self.lost.borrow_mut().take();
        if loss.is_none()
            && self
                .webgl_watch
                .as_ref()
                .is_some_and(health::WebglWatch::is_lost)
            && self
                .running
                .borrow()
                .as_ref()
                .is_some_and(|r| r.draw.gpu().is_some_and(|s| s.backend == rune_gpu::Backend::Gl))
        {
            loss = Some(Loss::WebGl("WebGL2 context lost".into()));
        }
        let Some(loss) = loss else { return false };
        let Some(window) = self.window.clone() else {
            return false;
        };
        if let Loss::SwapchainError(why) = loss {
            return self.handle_swapchain_error(event_loop, &window, &why);
        }
        let why = loss.reason();
        let window_key = self
            .running
            .borrow()
            .as_ref()
            .map(|r| r.window_key.clone());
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
        match web_math::loss_action_for_policy(
            self.gpu_loss_policy,
            true,
            self.start == Start::GpuFirst,
            self.embedded,
            self.document,
        ) {
            web_math::LossAction::TerminalLatch => {
                self.enter_terminal_gpu_loss(why.to_owned());
                let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::DeviceLost, why);
                return false;
            }
            web_math::LossAction::Fatal => {
                let message = format!(
                    "The GPU device was lost ({why}). Reload the page to draw again."
                );
                self.fail_gpu_fatal(
                    event_loop,
                    crate::GpuFallbackStage::DeviceLost,
                    why,
                    &message,
                );
                return true;
            }
            web_math::LossAction::PauseForRestore => {
                let mut running = self.running.borrow_mut();
                let Some(r) = &mut *running else {
                    return false;
                };
                let Some(side) =
                    r.draw
                        .pause_for_restore(web_math::draw_mode::WebDrawEvent::WebGlLostPause)
                else {
                    return false;
                };
                r.last_presented = None;
                self.webgl_restoring = false;
                web_sys::console::warn_1(
                    &format!("rune: the WebGL2 context was lost ({why}); waiting for restore")
                        .into(),
                );
                crate::marks::mark("web.gpu.lost");
                let lost_epoch = side.gpu.device_key().as_u64();
                side.gpu.device.destroy();
                drop(side);
                r.mark_gpu_device_lost(Some(lost_epoch));
                r.note_retained_present_device_lost();
                r.app.release_compositor_gpu();
                r.in_canvas.release_gpu(None);
                let rt = r.app.rt_mut();
                rt.set_render_tier(None);
                rt.images.invalidate();
                rt.reset_shader_statuses();
                return false;
            }
            web_math::LossAction::FallbackToCpu { .. } => {}
        }
        let warn = format!("rune: the GPU device was lost ({why}); the page draws on the CPU");
        match self.fall_back_to_cpu_canvas(
            Some(&window),
            |has_cpu_canvas| {
                web_math::draw_mode::WebDrawEvent::WebGlLostFallback { has_cpu_canvas }
            },
            Some(&warn),
            Some("web.gpu.lost"),
        ) {
            CpuCanvasFallback::Switched => {
                self.webgl_restoring = false;
                false
            }
            CpuCanvasFallback::NoCpuCanvas => {
                let message = format!(
                    "The GPU device was lost ({why}). Reload the page to draw again."
                );
                self.fail_gpu_fatal(
                    event_loop,
                    crate::GpuFallbackStage::DeviceLost,
                    why,
                    &message,
                );
                true
            }
            CpuCanvasFallback::UpdatedReason | CpuCanvasFallback::Unchanged => false,
        }
    }

    /// Handles a post-configure WebGPU `getCurrentTexture()` error caught in an error scope
    /// (for example a live-resize Vulkan/Dawn GOB-alignment failure). Fails hand-over closed,
    /// latches terminal mode, ends fatal GPU-first/inline/document pages, or falls back a
    /// full-window `CpuFirst` page to `CpuCanvas` without destroying `shared_webgpu` when the
    /// primary canvas shares its device. Returns true when the app ended.
    pub(in crate::platform::web) fn handle_swapchain_error(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: &std::sync::Arc<rune_window::window::Window>,
        why: &str,
    ) -> bool {
        self.cancel_webgpu_recovery();
        if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
            let message = format!("The WebGPU canvas swapchain failed ({why}).");
            self.enter_terminal_gpu_loss_with_device_policy(message, false);
            let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Init, why);
            return false;
        }
        let is_handing_over = self
            .running
            .borrow()
            .as_ref()
            .is_some_and(|r| r.draw.mode() == web_math::draw_mode::WebDrawMode::HandingOver);
        if is_handing_over {
            self.fail_handover_gpu_error();
            return false;
        }
        if self.start == Start::GpuFirst || self.embedded || self.document {
            let message = format!("The WebGPU canvas swapchain failed ({why}).");
            self.fail_swapchain_fatal(event_loop, crate::GpuFallbackStage::Init, why, &message);
            return event_loop.exiting() || self.window.is_none();
        }
        let warn = format!(
            "rune: the WebGPU canvas swapchain failed ({why}); the page draws on the CPU"
        );
        match self.fall_back_to_cpu_canvas(
            Some(window),
            |has_cpu_canvas| {
                web_math::draw_mode::WebDrawEvent::SwapchainFailedFallback { has_cpu_canvas }
            },
            Some(&warn),
            Some("web.gpu.failed"),
        ) {
            CpuCanvasFallback::Switched => {
                let window_key = self
                    .running
                    .borrow()
                    .as_ref()
                    .map(|r| r.window_key.clone());
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
                    window_key.as_deref(),
                    format!("the page draws on the CPU ({why})"),
                );
                let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Init, why);
                false
            }
            CpuCanvasFallback::NoCpuCanvas => {
                let message = format!("The WebGPU canvas swapchain failed ({why}).");
                self.fail_swapchain_fatal(event_loop, crate::GpuFallbackStage::Init, why, &message);
                event_loop.exiting() || self.window.is_none()
            }
            CpuCanvasFallback::UpdatedReason | CpuCanvasFallback::Unchanged => false,
        }
    }

    /// Handles an async browser WebGPU error-scope rejection of the primary uber shader or
    /// pipeline (`Renderer::poll_uber_check`). On a GPU-first page, records `window_error`, shows
    /// the error on the page and ends the app so it never stays blank; on a CPU-first page, stays
    /// on or falls back to the CPU 2D canvas. Returns true when the app ended.
    pub(in crate::platform::web) fn failed_shader(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let why = {
            let mut running = self.running.borrow_mut();
            let Some(r) = &mut *running else {
                return false;
            };
            r.draw
                .gpu_mut()
                .and_then(|side| side.renderer.poll_uber_check())
        };
        let Some(why) = why else { return false };
        self.cancel_webgpu_recovery();
        if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
            self.enter_terminal_gpu_loss(format!("The GPU rejected Rune's shader ({why})."));
            let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Shader, &why);
            return false;
        }
        let Some(window) = self.window.clone() else {
            return false;
        };
        if self.start == Start::GpuFirst || self.embedded || self.document {
            let message = format!("The GPU rejected Rune's shader ({why}).");
            self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::Shader, &why, &message);
            return true;
        }
        let warn = format!(
            "rune: the GPU rejected the renderer shader ({why}); the page draws on the CPU"
        );
        match self.fall_back_to_cpu_canvas(
            Some(&window),
            |has_cpu_canvas| {
                web_math::draw_mode::WebDrawEvent::ShaderFailedFallback { has_cpu_canvas }
            },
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

    /// Enters `GpuLossPolicy::Terminal` latched state on web: keeps the page and canvas alive in
    /// the DOM (never calling `self.end(event_loop)`), drops `GpuSide` and calls
    /// `release_compositor_gpu()`, refuses CPU fallback and WebGL2 restore, records the first
    /// reason in `SharedCore::window_error`, and wakes `AppSpec::poll` once.
    pub(in crate::platform::web) fn enter_terminal_gpu_loss(&mut self, reason: String) {
        self.enter_terminal_gpu_loss_with_device_policy(reason, true);
    }

    fn enter_terminal_gpu_loss_with_device_policy(
        &mut self,
        reason: String,
        destroy_shared_device: bool,
    ) {
        // Its one effect, `Latch`, is the rest of this function; a page already latched does none of it.
        if self
            .terminal
            .step(web_math::gpu_recovery::WebTerminalEvent::Enter)
            .is_empty()
        {
            return;
        }
        self.cancel_webgpu_recovery();
        let bounded = crate::render::loss_latch::truncate_reason(
            &reason,
            crate::render::loss_latch::GpuFailureKind::DeviceLost,
        );
        self.webgl_restored.set(false);
        self.webgl_restoring = false;
        self.shared.set_window_error(Some(bounded));
        crate::marks::mark("web.gpu.lost");
        let window = self.window.clone();
        if let Some(r) = &mut *self.running.borrow_mut() {
            r.last_presented = None;
            r.shutdown_retained_present();
            let lost_epoch = r.draw.gpu().map(|s| s.gpu.device_key().as_u64());
            let destroy_device = destroy_shared_device || r.owns_gpu_device;
            r.draw.enter_terminal_failed(destroy_device);
            r.mark_gpu_device_lost(lost_epoch);
            r.app.release_compositor_gpu();
            r.in_canvas.release_gpu(None);
            let rt = r.app.rt_mut();
            rt.set_render_tier(None);
            rt.reset_shader_statuses();
            r.app.cancel_frame_captures(crate::CaptureError::DeviceLost);
            r.app.cancel_after_presented();
            r.teardown_terminal_input(window.as_ref());
        }
        self.proxy.send_event(Wake::App).ok();
    }

    /// Handles `Wake::App` while `terminal` is latched: runs `AppSpec::poll` once without
    /// redrawing, applies non-GPU requests (page title, clipboard, quit), and stays idle.
    pub(in crate::platform::web) fn drain_terminal_wake(&mut self, event_loop: &ActiveEventLoop) {
        let requests = self.shared.take_window();
        if let Some(scheme) = requests.color_scheme {
            crate::window::set_app_color_scheme_state(scheme);
        }
        if let Some(after) = requests.quit {
            let end_now = self.running.borrow_mut().as_mut().is_none_or(|r| r.take_programmatic_quit(after));
            if end_now {
                self.end(event_loop);
                return;
            }
        }
        if let Some(consent) = requests.quit_consent
            && self.running.borrow_mut().as_mut().is_some_and(|r| r.apply_handle_quit_consent(consent))
        {
            self.end(event_loop);
            return;
        }
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let should_end = if let Some(r) = &mut *self.running.borrow_mut() {
            let _ = r.app.drain_updates();
            for effect in self
                .terminal
                .step(web_math::gpu_recovery::WebTerminalEvent::AppWake)
            {
                match effect {
                    web_math::gpu_recovery::WebTerminalEffect::PollHidden => {
                        let _ = r.app.poll_hidden();
                    }
                    web_math::gpu_recovery::WebTerminalEffect::Latch => {}
                }
            }
            r.commit_requests(window);
            r.take_quit_or_consent()
        } else {
            false
        };
        if should_end {
            self.end(event_loop);
        }
    }

    /// Rebuilds the WebGL2 `GpuSide` after `webglcontextrestored` fires on the canvas.
    pub(in crate::platform::web) fn maybe_restore_webgl(&mut self) {
        if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal || self.terminal.failed() {
            self.webgl_restored.set(false);
            return;
        }
        if !self.webgl_restored.get() || self.webgl_restoring {
            return;
        }
        if self
            .webgl_watch
            .as_ref()
            .is_some_and(health::WebglWatch::is_lost)
        {
            return;
        }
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
        let Some(canvas) = self.window.as_ref().and_then(|w| w.html_canvas()) else {
            return;
        };
        self.webgl_restored.set(false);
        #[cfg(feature = "webgl")]
        {
            self.webgl_restoring = true;
            let reject_software = web_math::gpu_recovery::reject_software_adapters(self.start);
            let prewarm_effects = self.prewarm_effects;
            let (pending, proxy, shared) = (
                self.pending.clone(),
                self.proxy.clone(),
                self.shared.clone(),
            );
            rune_core::web_promise::spawn_local(async move {
                let result =
                    gpu::try_webgl2(&canvas, features, &shared.quitting, reject_software).await;
                deliver_gpu(DeliverGpu {
                    result, canvas_now, srgb_blend, prewarm_effects,
                    pending, proxy, shared, mark_answered: false,
                }).await;
            });
        }
        #[cfg(not(feature = "webgl"))]
        let _ = (canvas, features, canvas_now, srgb_blend);
    }
}
