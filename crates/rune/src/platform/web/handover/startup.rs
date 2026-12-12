//! WebGPU / WebGL2 initial acquisition, CPU-first startup state-machine dispatch, and async
//! pipeline warming before handover.

use std::sync::atomic::Ordering;
use winit::platform::web::WindowExtWebSys;

use crate::time::Instant;

use super::super::{Browser, Start, Wake, after, gpu, health, pipelines, web_math, yield_turn};

impl Browser {
    fn requested_features(&self) -> wgpu::Features {
        match &self.app {
            Some(app) => app.compositor_features,
            None => self.running.borrow().as_ref().map_or(wgpu::Features::empty(), |r| r.app.compositor_features()),
        }
    }

    /// Asks the browser for the GPU immediately (`Start::GpuFirst`), once.
    pub(in crate::platform::web) fn ask_gpu(&mut self) {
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
    pub(in crate::platform::web) fn on_cpu_first_canvas_ready(&mut self) {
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
    pub(in crate::platform::web) fn on_first_cpu_frame(&mut self, at: Instant) {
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
    pub(in crate::platform::web) fn on_cpu_frame_drawn(&mut self, at: Instant) {
        let (seq, startup) = &mut self.gpu_startup;
        let _ = startup.step(seq, web_math::GpuStartupEvent::FrameDrawn { at });
    }

    /// A frame hit a non-degradable `NeedsGpu` error on the CPU canvas: start or escalate GPU
    /// acquisition immediately on the next macrotask instead of waiting for frame 1 or quiet.
    pub(in crate::platform::web) fn on_cpu_needs_gpu(&mut self, at: Instant) {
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
    pub(in crate::platform::web) fn gpu_startup_due(&mut self, attempt: crate::machine::Attempt) {
        if !self.start.is_cpu_first() { return; }
        let effects = {
            let (seq, startup) = &mut self.gpu_startup;
            startup.step(seq, web_math::GpuStartupEvent::CheckDue { attempt, now: Instant::now() })
        };
        self.run_gpu_startup_effects(effects);
    }

    /// The CPU-first WebGPU probe failed; defer WebGL2 fallback until quiet, or stay on CPU.
    pub(in crate::platform::web) fn webgpu_probe_failed(&mut self) {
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
pub(super) async fn deliver_gpu(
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
