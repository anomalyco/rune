//! Async pipeline preparation on the web:
//! - WebGPU (`pipelines.js`): Pass 1 diverts `createRenderPipeline` to `createRenderPipelineAsync`
//!   under `without_pipeline_cache` (so stand-in pipelines never enter `DevicePipelineCache`) and
//!   drops the discovery scaffold immediately before awaiting. Pass 2 replays the exact
//!   `GPUShaderModule`s, layouts, and async-compiled `GPURenderPipeline`s into
//!   `DevicePipelineCache` via `Renderer::try_new` and drops the warmup scaffold immediately, so
//!   the real renderer (and shared-device islands) hit `DevicePipelineCache` with zero duplicate
//!   WGSL->MSL compilation on Safari/WebKit and zero duplicate throwaway renderer retention.
//! - WebGL2 (`KHR_parallel_shader_compile`): enables deferred linking on `wgpu_hal::gles::Device`,
//!   constructs the real `Renderer` once (because `wgpu-hal::gles` keys `program_cache` on
//!   monotonic `ShaderId`), turns deferred linking back off, polls `COMPLETION_STATUS_KHR` across
//!   browser turns through `gl_links::GlLinkState`, and hands the verified `Renderer` to `gpu_side`.

use wasm_bindgen::prelude::*;
use crate::render::Renderer;

#[wasm_bindgen(module = "/src/platform/web/pipelines.js")]
extern "C" {
    #[wasm_bindgen(js_name = compilesAsync)]
    fn compiles_async() -> bool;
    #[wasm_bindgen(js_name = canDivert)]
    fn can_divert(device: &JsValue) -> bool;
    fn divert(device: &JsValue) -> JsValue;
    fn settle(diverted: &JsValue) -> js_sys::Promise;
    #[wasm_bindgen(js_name = beginReplay)]
    fn begin_replay(diverted: &JsValue, pipelines: &JsValue) -> bool;
    #[wasm_bindgen(js_name = replayMissed)]
    fn replay_missed(diverted: &JsValue) -> bool;
    #[wasm_bindgen(js_name = endReplay)]
    fn end_replay(diverted: &JsValue);
}

/// Marker returned by [`warm`] once async pipelines have been installed into
/// `DevicePipelineCache`. Holds no duplicate `Renderer` or JS pipeline array: the compiled
/// `wgpu::RenderPipeline`s and `GPUShaderModule`s live in `DevicePipelineCache` until the
/// `wgpu::Device` is dropped or lost.
pub(super) struct Warmed;

struct HookGuard<'a> {
    diverted: &'a JsValue,
    active: bool,
}

impl Drop for HookGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            end_replay(self.diverted);
        }
    }
}

/// Whether this browser's WebGPU compiles pipelines asynchronously, so asking for the GPU early
/// doesn't hold the page's frames.
pub(super) fn browser_compiles_async() -> bool { compiles_async() }

/// Resolves the render target format `gpu_side` will use for `surface` directly from
/// `surface.get_capabilities(&gpu.adapter)`, requiring no measured canvas size so
/// `Start::GpuFirst` pages and newly spawned islands can warm pipelines before `start_app`.
pub(super) fn surface_render_format(
    gpu: &crate::render::Gpu,
    surface: &wgpu::Surface<'static>,
    srgb_blend: bool,
) -> Option<wgpu::TextureFormat> {
    let caps = surface.get_capabilities(&gpu.adapter);
    let preferred = *caps.formats.first()?;
    let backend = gpu.adapter.get_info().backend;
    Some(super::web_math::select_surface_formats(preferred, &caps.formats, backend, srgb_blend).render)
}

/// Compiles the renderer's WebGPU pipelines asynchronously for `format` and installs the exact
/// compiled `GPUShaderModule`s, layouts, and `wgpu::RenderPipeline`s into `DevicePipelineCache`,
/// dropping the temporary warmup scaffold immediately. Returns `None` when async compilation is
/// unsupported or any async pipeline failed (leaving `DevicePipelineCache` untouched).
pub(super) async fn warm(device: &wgpu::Device, format: wgpu::TextureFormat) -> Option<Warmed> {
    let js: &JsValue = device.as_webgpu()?.as_ref();
    if !can_divert(js) { return None; }
    let diverted = divert(js);
    let mut divert_guard = HookGuard { diverted: &diverted, active: true };
    // Pass 1 (diverted): discover every shader module and pipeline descriptor `Renderer::try_new`
    // asks for while `divert` routes `createRenderPipeline` to `createRenderPipelineAsync` and
    // returns a tiny stand-in. Bypass `DevicePipelineCache` during Pass 1 so stand-ins can never
    // enter the cache.
    let discovered = crate::render::without_pipeline_cache(|| Renderer::try_new(device, format));
    // Always settle synchronously so temporary hooks on `device` are removed before awaiting.
    let settled = settle(&diverted);
    divert_guard.active = false;
    drop(divert_guard);
    // Drop the discovery scaffold (atlases, buffers, stand-in pipelines) immediately before awaiting.
    let discovered = discovered.ok()?;
    drop(discovered);
    let pipelines = wasm_bindgen_futures::JsFuture::from(settled).await.ok()?;
    // Pass 2 (replay): run `Renderer::try_new` with `DevicePipelineCache` enabled while
    // `begin_replay` hands back the exact `GPUShaderModule`s, layouts, and async-compiled
    // `GPURenderPipeline`s from Pass 1, then drop the warmup scaffold immediately so only the
    // cached immutable shaders/layouts/pipelines remain in `DevicePipelineCache`.
    if !begin_replay(&diverted, &pipelines) {
        return None;
    }
    let replay_guard = HookGuard { diverted: &diverted, active: true };
    let populated = Renderer::try_new(device, format);
    let missed = replay_missed(&diverted);
    drop(replay_guard);
    if missed {
        drop(populated);
        // Never leave a stand-in or unvalidated pipeline in `DevicePipelineCache`: evict so the
        // real `Renderer::try_new` builds and validates pipelines through error scopes cleanly.
        if let Some(cache) = crate::render::pipelines::cache::for_device(device) {
            cache.evict();
        }
        return None;
    }
    let populated = populated.ok()?;
    drop(populated);
    Some(Warmed)
}

/// Result of preparing a WebGL2 `Renderer` with `KHR_parallel_shader_compile`.
#[cfg(feature = "webgl")]
pub(super) enum WebGlWarm {
    /// Extension unavailable: caller should create the renderer synchronously in `gpu_side`.
    Unsupported,
    /// Deferred links completed and verified; hand this renderer directly into `gpu_side`.
    Ready(Renderer),
    /// Context lost, last-resort shader rejected, or compilation timed out.
    Failed(String),
    /// Page quit while deferred links were polling.
    Aborted,
}

#[cfg(feature = "webgl")]
#[allow(unsafe_code)]
fn supports_parallel_compile(device: &wgpu::Device) -> bool {
    // SAFETY: `as_hal` borrows the underlying GLES HAL device without modifying ownership.
    unsafe {
        device
            .as_hal::<wgpu::hal::api::Gles>()
            .is_some_and(|hal| hal.supports_parallel_shader_compile())
    }
}

#[cfg(feature = "webgl")]
#[allow(unsafe_code)]
fn set_defer_links(device: &wgpu::Device, defer: bool) {
    // SAFETY: toggles the atomic deferred-link flag on the GLES HAL device.
    unsafe {
        if let Some(hal) = device.as_hal::<wgpu::hal::api::Gles>() {
            hal.set_defer_program_links(defer);
        }
    }
}

#[cfg(feature = "webgl")]
#[allow(unsafe_code)]
fn pending_links(device: &wgpu::Device) -> usize {
    // SAFETY: reads the count of pending deferred links without issuing GL queries.
    unsafe {
        device
            .as_hal::<wgpu::hal::api::Gles>()
            .map_or(0, |hal| hal.pending_deferred_links())
    }
}

#[cfg(feature = "webgl")]
#[allow(unsafe_code)]
fn poll_links(device: &wgpu::Device) -> super::super::gl_links::LinkPollOutcome {
    // SAFETY: non-blocking `COMPLETION_STATUS_KHR` poll on the current thread's GLES device.
    let status = unsafe {
        device
            .as_hal::<wgpu::hal::api::Gles>()
            .map(|hal| hal.poll_deferred_links())
            .unwrap_or_default()
    };
    super::super::gl_links::LinkPollOutcome {
        pending: status.pending,
        error: status.error,
        context_lost: status.context_lost,
    }
}

#[cfg(feature = "webgl")]
fn build_deferred(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    classic: bool,
) -> Result<(Renderer, usize), String> {
    struct DeferGuard<'a>(&'a wgpu::Device);
    impl Drop for DeferGuard<'_> {
        fn drop(&mut self) {
            set_defer_links(self.0, false);
        }
    }
    set_defer_links(device, true);
    let guard = DeferGuard(device);
    // While deferred linking is active (`KHR_parallel_shader_compile`), `create_render_pipeline`
    // returns before `LINK_STATUS` is checked. Bypass the per-device pipeline cache so unverified
    // Windfoil (or Classic) shaders and pipelines cannot poison it or stay strongly retained after
    // `GlLinkEffect::BuildClassic` drops the rejected Windfoil renderer.
    let built = crate::render::without_pipeline_cache(|| {
        if classic {
            Renderer::try_new_classic(device, format)
        } else {
            Renderer::try_new(device, format)
        }
    });
    drop(guard);
    match built {
        Ok(renderer) => Ok((renderer, pending_links(device))),
        Err(err) => Err(err),
    }
}

/// Compiles and links the real WebGL2 `Renderer` for `format` without blocking the browser main
/// thread when `KHR_parallel_shader_compile` is supported.
#[cfg(feature = "webgl")]
pub(super) async fn warm_webgl2(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    quitting: &std::sync::atomic::AtomicBool,
) -> WebGlWarm {
    use std::sync::atomic::Ordering;
    use crate::platform::gl_links::{GlLinkEffect, GlLinkEvent, GlLinkState, LinkPhase};
    use crate::time::Instant;

    if !supports_parallel_compile(device) {
        return WebGlWarm::Unsupported;
    }
    // Separate shader submission from `request_device` so the browser can paint and handle input.
    super::yield_turn().await;
    if quitting.load(Ordering::Acquire) {
        return WebGlWarm::Aborted;
    }

    let mut seq = crate::machine::Seq::default();
    let mut state = GlLinkState::default();
    let mut renderer: Option<Renderer> = None;

    let first_event = match build_deferred(device, format, false) {
        Ok((built, pending)) => {
            let phase = if built.is_windfoil() {
                LinkPhase::Windfoil
            } else {
                LinkPhase::Classic
            };
            renderer = Some(built);
            GlLinkEvent::Submitted { phase, pending, now: Instant::now() }
        }
        Err(reason) => GlLinkEvent::SubmitFailed {
            phase: LinkPhase::Classic,
            reason,
        },
    };
    let mut effects = state.step(&mut seq, first_event);

    loop {
        let mut next_event = None;
        for effect in effects {
            match effect {
                GlLinkEffect::SchedulePoll { attempt, delay } => {
                    super::sleep_turn(delay).await;
                    if quitting.load(Ordering::Acquire) {
                        next_event = Some(GlLinkEvent::Quit);
                        break;
                    }
                    let outcome = poll_links(device);
                    next_event = Some(GlLinkEvent::PollDue {
                        attempt,
                        now: Instant::now(),
                        outcome,
                    });
                }
                GlLinkEffect::BuildClassic => {
                    let msg = "WebGL2 rejected Windfoil shader; falling back to Classic";
                    web_sys::console::warn_1(&format!("rune: {msg}").into());
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Shader,
                        rune_core::diagnostic::DiagnosticSeverity::Degraded,
                        rune_core::diagnostic::DiagnosticCode::ShaderTextFallback,
                        None,
                        msg,
                    );
                    renderer = None;
                    if quitting.load(Ordering::Acquire) {
                        next_event = Some(GlLinkEvent::Quit);
                        break;
                    }
                    next_event = Some(match build_deferred(device, format, true) {
                        Ok((mut built, pending)) => {
                            // `try_new_classic` starts in `Uber::Classic` (`Support::Untried`);
                            // mark Windfoil `Unavailable` because deferred linking just rejected
                            // it, preventing later frames with `atlas.outlines.has_records()` from
                            // retrying Windfoil or adopting a cached Windfoil pipeline.
                            built.mark_windfoil_unavailable();
                            renderer = Some(built);
                            GlLinkEvent::Submitted {
                                phase: LinkPhase::Classic,
                                pending,
                                now: Instant::now(),
                            }
                        }
                        Err(reason) => GlLinkEvent::SubmitFailed {
                            phase: LinkPhase::Classic,
                            reason,
                        },
                    });
                }
                GlLinkEffect::Deliver => {
                    crate::marks::mark("web.gpu.warmed");
                    return WebGlWarm::Ready(renderer.expect("deferred WebGL2 renderer"));
                }
                GlLinkEffect::Fail(reason) => {
                    drop(renderer);
                    return WebGlWarm::Failed(reason);
                }
                GlLinkEffect::Abort => {
                    drop(renderer);
                    return WebGlWarm::Aborted;
                }
            }
        }
        let Some(event) = next_event else {
            drop(renderer);
            return WebGlWarm::Aborted;
        };
        effects = state.step(&mut seq, event);
    }
}
