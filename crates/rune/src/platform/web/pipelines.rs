//! Async pipeline preparation on the web:
//! - WebGPU (`pipelines.js`): two-phase core-first handover.
//!   - Phase 1 (blocks handover): Pass 1 diverts `createRenderPipeline` to `createRenderPipelineAsync`
//!     under `without_pipeline_cache` for ONLY core `Renderer::try_new` + `CompactGlyphGpu` and
//!     unhooks `device` synchronously before awaiting. Pass 2 replays the exact `GPUShaderModule`s,
//!     layouts, and async-compiled `GPURenderPipeline`s into the live `Renderer` (populating
//!     `DevicePipelineCache`), spawns Phase 2 for any requested optional effects, and immediately
//!     hands the `Renderer` over to `ReadyGpu`.
//!   - Phase 2 (detached post-handover): runs Pass-1 diversion over a lightweight
//!     `WebEffectWarmContext` per requested effect group inside per-group error scopes, unhooks
//!     `device` synchronously before awaiting, and settles/replays each group independently via
//!     `settleRange` into `DevicePipelineCache` without constructing a second `Renderer` or
//!     overwriting entries already built by Frame 1.
//! - WebGL2 (`KHR_parallel_shader_compile`): enables deferred linking on `wgpu_hal::gles::Device`,
//!   constructs the real `Renderer` once (because `wgpu-hal::gles` keys `program_cache` on
//!   monotonic `ShaderId`), turns deferred linking back off, polls `COMPLETION_STATUS_KHR` across
//!   browser turns through `gl_links::GlLinkState`, and hands the verified `Renderer` to `gpu_side`.

use std::sync::atomic::Ordering;
use wasm_bindgen::prelude::*;
use rune_render::effect_warm::WebEffectWarmContext;
use crate::render::{PrewarmEffects, Renderer};

#[wasm_bindgen(module = "/src/platform/web/pipelines.js")]
extern "C" {
    #[wasm_bindgen(js_name = compilesAsync)]
    fn compiles_async() -> bool;
    #[wasm_bindgen(js_name = canDivert)]
    fn can_divert(device: &JsValue) -> bool;
    fn divert(device: &JsValue) -> JsValue;
    #[wasm_bindgen(js_name = entriesCount)]
    fn entries_count(diverted: &JsValue) -> u32;
    #[wasm_bindgen(js_name = pushGroupScope)]
    fn push_group_scope(device: &JsValue) -> bool;
    #[wasm_bindgen(js_name = popGroupScope)]
    fn pop_group_scope(diverted: &JsValue, pushed: bool) -> i32;
    #[wasm_bindgen(js_name = settleGroupScopes)]
    fn settle_group_scopes(diverted: &JsValue) -> js_sys::Promise;
    #[wasm_bindgen(js_name = groupScopeOk)]
    fn group_scope_ok(scopes: &JsValue, index: i32) -> bool;
    fn settle(diverted: &JsValue) -> js_sys::Promise;
    #[wasm_bindgen(js_name = settleRange)]
    fn settle_range(diverted: &JsValue, start: u32, end: u32, scope_index: i32) -> js_sys::Promise;
    #[wasm_bindgen(js_name = rangeReady)]
    fn range_ready(diverted: &JsValue, pipelines: &JsValue, start: u32, end: u32) -> bool;
    #[wasm_bindgen(js_name = beginPartialReplay)]
    fn begin_partial_replay(diverted: &JsValue, pipelines: &JsValue, required: u32) -> bool;
    #[wasm_bindgen(js_name = beginRangeReplay)]
    fn begin_range_replay(diverted: &JsValue, pipelines: &JsValue, start: u32, end: u32) -> bool;
    #[wasm_bindgen(js_name = pauseReplay)]
    fn pause_replay(diverted: &JsValue);
    #[wasm_bindgen(js_name = replayMissed)]
    fn replay_missed(diverted: &JsValue) -> bool;
    #[wasm_bindgen(js_name = endReplay)]
    fn end_replay(diverted: &JsValue);
}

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
    surface: &rune_gpu::Surface<'static>,
    srgb_blend: bool,
) -> Option<rune_gpu::TextureFormat> {
    let caps = surface.get_capabilities(&gpu.adapter);
    let default_format = *caps.formats.first()?;
    let backend = gpu.adapter.get_info().backend;
    let preferred = super::web_math::resolve_preferred_surface_format(
        default_format,
        &caps.formats,
        backend,
        gpu.web_canvas_profile(),
    );
    Some(super::web_math::select_surface_formats(preferred, &caps.formats, backend, srgb_blend).render)
}

/// Runs one optional Pass-1 discovery step inside its own WebGPU error scope so validation, OOM,
/// or internal errors from optional shader modules or layouts stay isolated from the core uber
/// pipeline. Returns `(end_entry_index, scope_index)`.
fn discover_optional_group(diverted: &JsValue, device_js: &JsValue, build: impl FnOnce()) -> (u32, i32) {
    struct ScopeGuard<'a> {
        diverted: &'a JsValue,
        pushed: bool,
    }
    impl Drop for ScopeGuard<'_> {
        fn drop(&mut self) {
            if self.pushed {
                let _ = pop_group_scope(self.diverted, true);
            }
        }
    }
    let mut guard = ScopeGuard { diverted, pushed: push_group_scope(device_js) };
    build();
    let pushed = guard.pushed;
    guard.pushed = false;
    let scope = pop_group_scope(diverted, pushed);
    (entries_count(diverted), scope)
}

/// Phase 1 (blocks handover): compiles ONLY the renderer's core and `CompactGlyphGpu`
/// (`glyph_compact.wgsl`) WebGPU pipelines asynchronously for `format`, installs the exact
/// compiled `GPUShaderModule`s, layouts, and `wgpu::RenderPipeline`s into `DevicePipelineCache`,
/// spawns detached Phase-2 warming for any requested optional `effects`, and immediately returns
/// the live Pass-2 [`Renderer`] for `ReadyGpu`.
///
/// Returns `None` when async compilation is unsupported, the app is quitting, or any core pipeline
/// failed (leaving `DevicePipelineCache` untouched); a failed `CompactGlyphGpu` group is isolated
/// in its own error scope and transitions `CompactGlyphState` to `Failed` without discarding core.
pub(super) async fn warm(
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
    effects: PrewarmEffects,
    shared: &std::sync::Arc<crate::app::SharedCore>,
) -> Option<Renderer> {
    if shared.quitting.load(Ordering::Acquire) {
        return None;
    }
    let js: &JsValue = device.as_webgpu()?.as_ref();
    if !can_divert(js) { return None; }
    let diverted = divert(js);
    let mut divert_guard = HookGuard { diverted: &diverted, active: true };
    // Pass 1 (diverted): discover every shader module and pipeline descriptor for ONLY core
    // `Renderer::try_new` and `CompactGlyphGpu` while `divert` routes every `createRenderPipeline`
    // to `createRenderPipelineAsync` in parallel and returns a tiny stand-in. Bypass
    // `DevicePipelineCache` during Pass 1 so stand-ins can never enter it.
    let discovered = crate::render::without_pipeline_cache(|| {
        let renderer = Renderer::try_new(device, format)?;
        let core_end = entries_count(&diverted);
        let compact = discover_optional_group(&diverted, js, || {
            renderer.core.prewarm_compact_glyph_pipeline(device);
        });
        Ok::<(Renderer, u32, (u32, i32)), String>((renderer, core_end, compact))
    });
    // Always settle synchronously so temporary hooks on `device` are removed before awaiting.
    let settled = settle(&diverted);
    let settled_scopes = settle_group_scopes(&diverted);
    divert_guard.active = false;
    drop(divert_guard);
    // Drop the discovery scaffold (atlases, buffers, stand-in pipelines) immediately before awaiting.
    let (discovered, core_end, compact) = match discovered {
        Ok(ok) => ok,
        Err(_) => {
            end_replay(&diverted);
            return None;
        }
    };
    drop(discovered);
    let pipelines = match wasm_bindgen_futures::JsFuture::from(settled).await {
        Ok(p) => p,
        Err(_) => {
            end_replay(&diverted);
            return None;
        }
    };
    let scopes = wasm_bindgen_futures::JsFuture::from(settled_scopes).await.unwrap_or(JsValue::UNDEFINED);
    if shared.quitting.load(Ordering::Acquire) {
        end_replay(&diverted);
        return None;
    }
    // Pass 2 (replay): run `Renderer::try_new` plus `CompactGlyphGpu` (when its async pipelines
    // and WebGPU error scope succeeded) with `DevicePipelineCache` enabled while
    // `begin_partial_replay` hands back the exact `GPUShaderModule`s, layouts, and async-compiled
    // `GPURenderPipeline`s from Pass 1.
    if !begin_partial_replay(&diverted, &pipelines, core_end) {
        end_replay(&diverted);
        return None;
    }
    let compact_scope_ok = group_scope_ok(&scopes, compact.1);
    let replay_compact = compact_scope_ok && range_ready(&diverted, &pipelines, core_end, compact.0);
    let compact_attempted = compact.0 > core_end || !compact_scope_ok;
    let replay_guard = HookGuard { diverted: &diverted, active: true };
    let populated = Renderer::try_new(device, format).map(|mut renderer| {
        if replay_compact {
            renderer.core.prewarm_compact_glyph_pipeline(device);
        } else if compact_attempted {
            renderer.core.mark_compact_glyphs_failed();
        }
        renderer
    });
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
    let renderer = populated.ok()?;
    // Phase 2 (detached post-handover background warm): kick off optional effect pipeline compiles
    // in a background microtask so handover and Frame 1 never wait on unused blur/backdrop shaders.
    if !effects.is_empty() && !shared.quitting.load(Ordering::Acquire) {
        let ctx = renderer.core.web_effect_warm_context();
        let bg_device = device.clone();
        let bg_shared = std::sync::Arc::clone(shared);
        wasm_bindgen_futures::spawn_local(async move {
            warm_effects_after_core(bg_device, ctx, effects, bg_shared);
        });
    }
    Some(renderer)
}

#[derive(Clone, Copy)]
enum EffectGroup {
    Isolation,
    PlusLighter,
    BackdropBlur,
    LayerBlur,
    BlurAtlas,
}

fn discover_effect_group(
    diverted: &JsValue,
    device_js: &JsValue,
    groups: &mut Vec<(EffectGroup, u32, u32, i32)>,
    group: EffectGroup,
    build: impl FnOnce(),
) {
    let start = entries_count(diverted);
    let (end, scope) = discover_optional_group(diverted, device_js, build);
    if end > start {
        groups.push((group, start, end, scope));
    }
}

/// Phase 2 (detached post-core background warm): discovers requested optional effect groups over
/// `ctx` inside per-group WebGPU error scopes, unhooks `device` synchronously via `settle` BEFORE
/// awaiting, and spawns one independent task per group so each replays into `DevicePipelineCache`
/// as soon as its own async pipelines and error scope finish (skipping on quit, cache eviction,
/// scope/pipeline failure, or entries already populated by Frame 1).
pub(super) fn warm_effects_after_core(
    device: rune_gpu::Device,
    ctx: WebEffectWarmContext,
    effects: PrewarmEffects,
    shared: std::sync::Arc<crate::app::SharedCore>,
) {
    if effects.is_empty() || shared.quitting.load(Ordering::Acquire) {
        return;
    }
    let Some(cache) = crate::render::pipelines::cache::for_device(&device) else {
        return;
    };
    if cache.is_evicted() {
        return;
    }
    // Skip any group already populated in `DevicePipelineCache` (for example when a shared-device
    // sibling island warms additional effects on top of the primary app's cached set).
    let need_isolation = effects.contains(PrewarmEffects::ISOLATION) && !ctx.is_isolation_cached(&cache);
    let need_plus_lighter =
        effects.contains(PrewarmEffects::PLUS_LIGHTER) && !ctx.is_plus_lighter_cached(&cache);
    let need_backdrop_blur =
        effects.contains(PrewarmEffects::BACKDROP_BLUR) && !ctx.is_backdrop_blur_cached(&cache);
    let need_layer_blur =
        effects.contains(PrewarmEffects::LAYER_BLUR) && !ctx.is_layer_blur_cached(&cache);
    let need_blur_atlas =
        effects.contains(PrewarmEffects::LAYER_BLUR) && !ctx.is_blur_atlas_cached(&cache);
    if !(need_isolation || need_plus_lighter || need_backdrop_blur || need_layer_blur || need_blur_atlas) {
        return;
    }
    let weak_cache = std::rc::Rc::downgrade(&cache);
    drop(cache);

    let Some(js_device) = device.as_webgpu() else {
        return;
    };
    let js: &JsValue = js_device.as_ref();
    if !can_divert(js) {
        return;
    }
    let diverted = divert(js);
    let mut divert_guard = HookGuard { diverted: &diverted, active: true };
    let mut groups: Vec<(EffectGroup, u32, u32, i32)> = Vec::with_capacity(5);
    crate::render::without_pipeline_cache(|| {
        if need_isolation {
            discover_effect_group(&diverted, js, &mut groups, EffectGroup::Isolation, || {
                ctx.prewarm_isolation(&device);
            });
        }
        if need_plus_lighter {
            discover_effect_group(&diverted, js, &mut groups, EffectGroup::PlusLighter, || {
                ctx.prewarm_plus_lighter(&device);
            });
        }
        if need_backdrop_blur {
            discover_effect_group(&diverted, js, &mut groups, EffectGroup::BackdropBlur, || {
                ctx.prewarm_backdrop_blur(&device);
            });
        }
        if need_layer_blur {
            discover_effect_group(&diverted, js, &mut groups, EffectGroup::LayerBlur, || {
                ctx.prewarm_layer_blur(&device);
            });
        }
        if need_blur_atlas {
            discover_effect_group(&diverted, js, &mut groups, EffectGroup::BlurAtlas, || {
                ctx.prewarm_blur_atlas(&device);
            });
        }
    });
    // Always unhook `device` synchronously before awaiting so live frames hit the real
    // `GPUDevice.createRenderPipeline` while optional effect pipelines compile off-thread.
    let _ = settle(&diverted);
    divert_guard.active = false;
    drop(divert_guard);

    if groups.is_empty() {
        end_replay(&diverted);
        return;
    }

    let diverted = std::rc::Rc::new(diverted);
    let ctx = std::rc::Rc::new(ctx);
    let remaining = std::rc::Rc::new(std::cell::Cell::new(groups.len()));
    for (group, start, end, scope) in groups {
        let settled = settle_range(&diverted, start, end, scope);
        let diverted = std::rc::Rc::clone(&diverted);
        let ctx = std::rc::Rc::clone(&ctx);
        let device = device.clone();
        let weak_cache = weak_cache.clone();
        let shared = std::sync::Arc::clone(&shared);
        let remaining = std::rc::Rc::clone(&remaining);
        wasm_bindgen_futures::spawn_local(async move {
            struct CleanupGuard {
                diverted: std::rc::Rc<JsValue>,
                remaining: std::rc::Rc<std::cell::Cell<usize>>,
            }
            impl Drop for CleanupGuard {
                fn drop(&mut self) {
                    let left = self.remaining.get().saturating_sub(1);
                    self.remaining.set(left);
                    if left == 0 {
                        end_replay(&self.diverted);
                    }
                }
            }
            let _cleanup = CleanupGuard {
                diverted: std::rc::Rc::clone(&diverted),
                remaining,
            };
            let Ok(pipelines) = wasm_bindgen_futures::JsFuture::from(settled).await else {
                return;
            };
            if pipelines.is_null() || pipelines.is_undefined() {
                return;
            }
            if shared.quitting.load(Ordering::Acquire) {
                return;
            }
            let Some(cache) = weak_cache.upgrade().filter(|c| !c.is_evicted()) else {
                return;
            };
            if !begin_range_replay(&diverted, &pipelines, start, end) {
                return;
            }
            struct PauseGuard<'a>(&'a JsValue);
            impl Drop for PauseGuard<'_> {
                fn drop(&mut self) {
                    pause_replay(self.0);
                }
            }
            let pause_guard = PauseGuard(&diverted);
            match group {
                EffectGroup::Isolation => ctx.prewarm_isolation(&device),
                EffectGroup::PlusLighter => ctx.prewarm_plus_lighter(&device),
                EffectGroup::BackdropBlur => ctx.prewarm_backdrop_blur(&device),
                EffectGroup::LayerBlur => ctx.prewarm_layer_blur(&device),
                EffectGroup::BlurAtlas => ctx.prewarm_blur_atlas(&device),
            }
            let missed = replay_missed(&diverted);
            drop(pause_guard);
            if missed {
                cache.evict();
            }
        });
    }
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
fn supports_parallel_compile(device: &rune_gpu::Device) -> bool {
    // SAFETY: `as_hal` borrows the underlying GLES HAL device without modifying ownership.
    unsafe {
        device
            .as_hal::<rune_gpu::hal::api::Gles>()
            .is_some_and(|hal| hal.supports_parallel_shader_compile())
    }
}

#[cfg(feature = "webgl")]
#[allow(unsafe_code)]
fn set_defer_links(device: &rune_gpu::Device, defer: bool) {
    // SAFETY: toggles the atomic deferred-link flag on the GLES HAL device.
    unsafe {
        if let Some(hal) = device.as_hal::<rune_gpu::hal::api::Gles>() {
            hal.set_defer_program_links(defer);
        }
    }
}

#[cfg(feature = "webgl")]
#[allow(unsafe_code)]
fn pending_links(device: &rune_gpu::Device) -> usize {
    // SAFETY: reads the count of pending deferred links without issuing GL queries.
    unsafe {
        device
            .as_hal::<rune_gpu::hal::api::Gles>()
            .map_or(0, |hal| hal.pending_deferred_links())
    }
}

#[cfg(feature = "webgl")]
#[allow(unsafe_code)]
fn poll_links(device: &rune_gpu::Device) -> super::super::gl_links::LinkPollOutcome {
    // SAFETY: non-blocking `COMPLETION_STATUS_KHR` poll on the current thread's GLES device.
    let status = unsafe {
        device
            .as_hal::<rune_gpu::hal::api::Gles>()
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
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
    classic: bool,
) -> Result<(Renderer, usize), String> {
    struct DeferGuard<'a>(&'a rune_gpu::Device);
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
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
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
