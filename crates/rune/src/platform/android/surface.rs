//! Shared Android `ANativeWindow` swapchain and `Gpu` device reused across every page in the
//! activity's [`PageStack`](super::stack::PageStack), avoiding swapchain detach/reattach churn
//! when pages push or pop.

#![allow(unsafe_code)]

#[cfg(target_os = "android")]
use std::ffi::c_void;
#[cfg(target_os = "android")]
use std::sync::Arc;
#[cfg(target_os = "android")]
use std::sync::atomic::{AtomicU64, Ordering};

use crate::frame::host_step::Acquire;
use crate::platform::embed_frame::{EmbedSurfaceEvent, EmbedSurfaceHealth};
#[cfg(target_os = "android")]
use crate::render::{Gpu, Renderer};
#[cfg(target_os = "android")]
use crate::runtime::RuntimeCore;
use crate::window::Missed;

#[cfg(any(target_os = "android", test))]
pub(crate) mod choreographer;
#[cfg(target_os = "android")]
pub(crate) use choreographer::{ChoreographerTarget, choreographer_target_from_mono_ns};
#[cfg(any(all(target_os = "android", feature = "cpu-boot"), test))]
pub(crate) mod cpu;
#[cfg(target_os = "android")]
mod draw;
#[cfg(any(target_os = "android", test))]
mod present;
#[cfg(any(target_os = "android", test))]
pub(crate) mod telemetry;
#[cfg(target_os = "android")]
pub(crate) use telemetry::AndroidGpuTelemetry;

/// Emits a log line and degraded GPU diagnostic when Android falls back to another backend.
#[cfg(any(target_os = "android", test))]
pub(crate) fn report_android_backend_fallback(backend: rune_gpu::Backends, prior_errors: &str) {
    let message = format!("android GPU surface using {backend:?} after prior backend failure ({prior_errors})");
    rune_core::eprintln_lossy!("rune: {message}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::GpuAdapterFallback,
        None,
        &message,
    );
}

/// Probes Android `ANativeWindow` surface creation, GPU acquisition, and swapchain configuration
/// one single-backend `wgpu::Instance` at a time (`VULKAN`, then `GL`), carrying any `errors` from
/// a previously failed cached/attached GPU. Failed surfaces, GPUs, and instances are dropped before
/// probing the next backend so `ANativeWindow` is disconnected before EGL runs.
pub(crate) fn select_android_gpu_and_surface_with_prior<I, S, G, C>(
    mut errors: Vec<String>,
    backends: &[rune_gpu::Backends],
    mut get_instance: impl FnMut(rune_gpu::Backends) -> I,
    mut make_surface: impl FnMut(&I, rune_gpu::Backends) -> Result<S, String>,
    mut make_gpu: impl FnMut(&I, &S, rune_gpu::Backends) -> Result<(G, rune_gpu::Backend, bool), String>,
    mut configure_surface: impl FnMut(&G, &S, rune_gpu::Backends) -> Result<C, String>,
) -> Result<(G, S, C), String> {
    for &backend in backends {
        if backend.bits().count_ones() != 1 {
            errors.push(format!("{backend:?}: expected a single backend mask"));
            continue;
        }
        let instance = get_instance(backend);
        let surface = match make_surface(&instance, backend) {
            Ok(surface) => surface,
            Err(error) => { drop(instance); errors.push(format!("{backend:?}: {error}")); continue; }
        };
        let (gpu, actual_backend, supported) = match make_gpu(&instance, &surface, backend) {
            Ok(found) => found,
            Err(error) => { drop(surface); drop(instance); errors.push(format!("{backend:?}: {error}")); continue; }
        };
        if !crate::gpu::backend::single_backend_matches(actual_backend, backend) {
            drop(gpu); drop(surface); drop(instance);
            errors.push(format!("{backend:?}: adapter backend {actual_backend:?} does not match surface backend {backend:?}"));
            continue;
        }
        if !supported {
            drop(gpu); drop(surface); drop(instance);
            errors.push(format!("{backend:?}: adapter backend {actual_backend:?} does not support ANativeWindow surface"));
            continue;
        }
        match configure_surface(&gpu, &surface, backend) {
            Ok(configured) => {
                #[cfg(target_os = "android")]
                if !errors.is_empty() { report_android_backend_fallback(backend, &errors.join("; ")); }
                return Ok((gpu, surface, configured));
            }
            Err(error) => {
                // Drop `surface` first so Vulkan tears down `VkSurfaceKHR` and disconnects
                // `ANativeWindow` while `gpu` and `instance` are live, then drop `gpu`/`instance`.
                drop(surface); drop(gpu); drop(instance);
                errors.push(format!("{backend:?}: {error}"));
            }
        }
    }
    if errors.is_empty() {
        Err("no Android GPU backends configured".to_owned())
    } else {
        Err(format!("no usable Android GPU surface backend ({})", errors.join("; ")))
    }
}

#[cfg(test)]
pub(crate) fn select_android_gpu_and_surface_configured<I, S, G, C>(
    backends: &[rune_gpu::Backends],
    get_instance: impl FnMut(rune_gpu::Backends) -> I,
    make_surface: impl FnMut(&I, rune_gpu::Backends) -> Result<S, String>,
    make_gpu: impl FnMut(&I, &S, rune_gpu::Backends) -> Result<(G, rune_gpu::Backend, bool), String>,
    configure_surface: impl FnMut(&G, &S, rune_gpu::Backends) -> Result<C, String>,
) -> Result<(G, S, C), String> {
    select_android_gpu_and_surface_with_prior(
        Vec::new(),
        backends,
        get_instance,
        make_surface,
        make_gpu,
        configure_surface,
    )
}

#[cfg(test)]
pub(crate) fn select_android_gpu_and_surface<I, S, G>(
    backends: &[rune_gpu::Backends],
    get_instance: impl FnMut(rune_gpu::Backends) -> I,
    make_surface: impl FnMut(&I, rune_gpu::Backends) -> Result<S, String>,
    make_gpu: impl FnMut(&I, &S, rune_gpu::Backends) -> Result<(G, rune_gpu::Backend, bool), String>,
) -> Result<(G, S), String> {
    select_android_gpu_and_surface_configured(
        backends,
        get_instance,
        make_surface,
        make_gpu,
        |_, _, _| Ok(()),
    )
    .map(|(gpu, surface, ())| (gpu, surface))
}

/// Single swapchain acquisition outcome translated from `wgpu::CurrentSurfaceTexture`.
pub(super) enum AcquireOutcome<T> {
    Ready(T),
    OutdatedOrLost,
    Other,
}

/// Guards swapchain acquisition against a lost GPU device and missing surface, retrying once
/// through `reconfigure` on `Outdated`/`Lost` only while the GPU remains healthy.
pub(super) fn acquire_guarded<T>(
    mut gpu_lost: impl FnMut() -> bool,
    has_surface: bool,
    mut get_texture: impl FnMut() -> AcquireOutcome<T>,
    mut reconfigure: impl FnMut() -> Result<(), String>,
) -> Acquire<T> {
    if gpu_lost() || !has_surface {
        return Acquire::Missed(Missed::Unconfigured);
    }
    let mut retries = 1u8;
    loop {
        match get_texture() {
            AcquireOutcome::Ready(frame) => return Acquire::Ready(frame),
            AcquireOutcome::OutdatedOrLost => {
                if gpu_lost() {
                    return Acquire::Missed(Missed::Unconfigured);
                }
                if let Err(error) = reconfigure() {
                    let msg = format!("android surface refused reconfiguration: {error}");
                    rune_core::eprintln_lossy!("rune: {msg}");
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                        rune_core::diagnostic::DiagnosticSeverity::Error,
                        rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                        None,
                        &msg,
                    );
                    return Acquire::Missed(Missed::Unconfigured);
                }
                if retries == 0 {
                    return Acquire::Missed(Missed::Outdated);
                }
                retries -= 1;
            }
            AcquireOutcome::Other => return Acquire::Missed(Missed::Timeout),
        }
    }
}

/// Configures a candidate surface size before committing it into `config`, so a rejected resize
/// preserves the last valid dimensions and does not reset `surface_health` from `GaveUp` back
/// to `Ready`.
pub(super) fn apply_resize_config(
    config: &mut rune_gpu::SurfaceConfiguration,
    surface_health: &mut EmbedSurfaceHealth,
    size: (u32, u32),
    configure: impl FnOnce(&rune_gpu::SurfaceConfiguration) -> Result<(), String>,
) -> Result<(), String> {
    if config.width == size.0 && config.height == size.1 {
        surface_health.step(EmbedSurfaceEvent::Resized);
        return Ok(());
    }
    let mut candidate = config.clone();
    candidate.width = size.0;
    candidate.height = size.1;
    configure(&candidate)?;
    *config = candidate;
    surface_health.step(EmbedSurfaceEvent::Resized);
    Ok(())
}

/// Android `RuneView` paces every commit on `Choreographer.FrameCallback`, so prefer
/// `PresentMode::Mailbox` when advertised by the Vulkan swapchain (falling back to
/// `AutoVsync` otherwise) instead of stacking a redundant FIFO barrier on top of Choreographer.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(super) const ANDROID_FRAME_CALLBACK_PACED: bool = true;

/// Whether an Android frame may hand `encoder.finish()`, `queue.submit()`, and `queue.present()`
/// off to the dedicated `PresentWorker` thread so the UI/Choreographer thread never stalls behind
/// a blocking `vkQueuePresentKHR` call.
///
/// Restricted to Vulkan (where `wgpu::Queue` submit/present is thread-safe by spec), plain
/// submissions without pending native-video waits, healthy devices, and `!sync_env_forced`
/// (`RUNE_SYNC_PRESENT=1` opt-out); GLES stays inline to avoid thread-bound EGL context contention.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn can_offload_present_with(
    backend: rune_gpu::Backend,
    submits_plainly: bool,
    gpu_lost: bool,
    sync_env_forced: bool,
) -> bool {
    !sync_env_forced && backend == rune_gpu::Backend::Vulkan && submits_plainly && !gpu_lost
}

#[cfg(test)]
pub(super) fn can_offload_present(
    backend: rune_gpu::Backend,
    submits_plainly: bool,
    gpu_lost: bool,
) -> bool {
    can_offload_present_with(backend, submits_plainly, gpu_lost, false)
}

/// Whether the current surface frame may offload submit/present to `PresentWorker`.
///
/// The first frame on every newly attached `ANativeWindow` (`surface_presented == false`) submits
/// and presents synchronously on the UI thread so slow software Vulkan devices hand frame 1 to
/// SurfaceFlinger before `on_ready` fires and before background `warm_effects()` shader compiles
/// contend for the device. Steady-state frames (`surface_presented == true`) keep offloading
/// unless `RUNE_SYNC_PRESENT=1` forces inline submit/present on Android (matching Windows).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn can_offload_surface_present(
    backend: rune_gpu::Backend,
    submits_plainly: bool,
    gpu_lost: bool,
    surface_presented: bool,
) -> bool {
    let sync_env_forced = {
        #[cfg(target_os = "android")]
        { crate::frame::present_worker::sync_present_forced() }
        #[cfg(not(target_os = "android"))]
        { false }
    };
    surface_presented
        && can_offload_present_with(backend, submits_plainly, gpu_lost, sync_env_forced)
}

/// Whether an Android page frame should step `Runtime` before calling `get_current_texture()`
/// and skip swapchain acquisition + presentation when the stepped frame produced zero visual
/// change. Enabled once the attached `ANativeWindow` has presented at least one frame and no
/// custom compositor is actively drawing outside the UI instance stream.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(super) const fn can_skip_unchanged_before_acquire(surface_presented: bool, compositor_active: bool, gpu_lost: bool) -> bool {
    surface_presented && !compositor_active && !gpu_lost
}

/// Hardened post-step unchanged-frame predicate for Android's pre-acquire path.
///
/// Requires a presented, healthy surface with no active compositor, zero active animation
/// (`!step_animating`), zero pending/just-completed async element shaders, zero stale runtime /
/// pull-video / uncomposited-retained / busy-retained / dirty-shape / compositor-marker state,
/// and a full `Presented::unchanged_surface` match (128-bit packed instance digest plus atlas,
/// image, native-surface, shader, mask, blur, shadow, backdrop, and capture checks).
///
/// Note: `ACTION_DOWN` and sub-slop `ACTION_MOVE` hold `any_button_down() == true`, which
/// bypasses `try_skip_idle_build` and advances `paint_count` even when `rt.instances` is
/// bit-identical; `Presented::unchanged_surface` re-hashes `rt.instances` whenever
/// `(build_gen, paint_count, loop_steps, len)` changes so real repaints never skip while
/// visually identical touch-down / sub-slop frames do.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn android_frame_is_unchanged(
    surface_presented: bool, compositor_active: bool, gpu_lost: bool, step_animating: bool,
    async_pipelines_pending: bool, shader_statuses_changed: bool,
    presented: Option<&crate::window::Presented>, rt: &crate::runtime::RuntimeCore,
    config: &rune_gpu::SurfaceConfiguration, surface: crate::window::PresentedSurface,
) -> bool {
    can_skip_unchanged_before_acquire(surface_presented, compositor_active, gpu_lost)
        && !step_animating
        && !async_pipelines_pending
        && !shader_statuses_changed
        && !rt.stale()
        && !rt.has_pull_video_surface()
        && !rt.has_dirty_versioned_shape()
        && !rt.paint.has_compositor_markers()
        && presented.is_some_and(|p| p.unchanged_surface(rt, config, surface, step_animating, None))
}

/// The swapchain composite alpha mode and resulting runtime transparency for an Android surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SurfaceAlpha {
    pub mode: rune_gpu::CompositeAlphaMode,
    pub transparent: bool,
}

/// Chooses the swapchain `CompositeAlphaMode` and effective `RuntimeCore::transparent` for an
/// Android `ANativeWindow` surface requesting `transparent`.
///
/// - Opaque pages (`transparent == false`) keep `default_mode` (`Auto`, matching prior behavior).
/// - Transparent Vulkan surfaces take the first translucent mode from `translucent`
///   (`PreMultiplied -> PostMultiplied -> Inherit`, matching `render::translucency::mode_of`),
///   falling back to opaque if the driver advertises none.
/// - Transparent GLES surfaces (`wgpu::Backend::Gl`) keep `default_mode` while enabling runtime
///   transparency because `wgpu-hal`'s GLES adapter advertises only `[Opaque]` even though EGL
///   configures an 8-bit alpha buffer (`ALPHA_SIZE = 8`) and SurfaceFlinger composites
///   premultiplied alpha when `SurfaceHolder` uses `PixelFormat.TRANSLUCENT`.
pub(super) fn select_surface_alpha(
    default_mode: rune_gpu::CompositeAlphaMode,
    translucent: Option<rune_gpu::CompositeAlphaMode>,
    backend: rune_gpu::Backend,
    transparent: bool,
) -> SurfaceAlpha {
    if !transparent {
        return SurfaceAlpha { mode: default_mode, transparent: false };
    }
    if let Some(mode) = translucent {
        return SurfaceAlpha { mode, transparent: true };
    }
    if backend == rune_gpu::Backend::Gl {
        return SurfaceAlpha { mode: default_mode, transparent: true };
    }
    SurfaceAlpha { mode: default_mode, transparent: false }
}

/// Configures a candidate `alpha_mode` before committing it into `config`, preserving the prior
/// alpha mode if the swapchain refuses reconfiguration.
pub(super) fn apply_alpha_config(
    config: &mut rune_gpu::SurfaceConfiguration,
    alpha: SurfaceAlpha,
    configure: impl FnOnce(&rune_gpu::SurfaceConfiguration) -> Result<(), String>,
) -> Result<(), String> {
    if config.alpha_mode == alpha.mode {
        return Ok(());
    }
    let mut candidate = config.clone();
    candidate.alpha_mode = alpha.mode;
    configure(&candidate)?;
    *config = candidate;
    Ok(())
}

/// Per-frame timing snapshot drained from [`AndroidSurface`] for ADPF reporting.
#[cfg(target_os = "android")]
pub(crate) struct AndroidFrameTiming {
    pub(crate) wait_present_ns: u64,
    pub(crate) submit_ns: u64,
    pub(crate) armed_gpu_seq: Option<u64>,
    completed_gpu: [(u64, u64); 4],
    completed_gpu_len: usize,
}

#[cfg(target_os = "android")]
impl AndroidFrameTiming {
    #[inline]
    pub(crate) fn completed_gpu(&self) -> &[(u64, u64)] {
        &self.completed_gpu[..self.completed_gpu_len]
    }
}

#[cfg(target_os = "android")]
struct AttachedSurface {
    surface: rune_gpu::Surface<'static>,
    config: rune_gpu::SurfaceConfiguration,
}

/// One shared Android `ANativeWindow` swapchain and `Gpu` device reused across every page in the
/// activity's page stack.
#[cfg(target_os = "android")]
pub(crate) struct AndroidSurface {
    /// Dedicated finish/submit/present thread for Vulkan frames; declared first so `Drop` drains
    /// any in-flight `queue.present(frame)` before `surface` or `gpu` drops.
    present: Option<crate::frame::present_worker::PresentWorker>,
    gpu: Arc<Gpu>,
    explicit_gpu: bool,
    is_vulkan: bool,
    surface: Option<AttachedSurface>,
    alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    surface_srgb_blend: bool,
    requested_transparent: bool,
    effective_transparent: bool,
    generation: u64,
    gpu_generation: u64,
    has_presented: bool,
    surface_presented: bool,
    presented: Option<crate::window::Presented>,
    active_page_slot: Option<usize>,
    last_frame_skipped_unchanged: bool,
    wants_gpu_timing: bool,
    gpu_timer_seq: u64,
    last_armed_gpu_seq: Option<u64>,
    completed_gpu_samples: [(u64, u64); 4],
    completed_gpu_len: usize,
    suspended: bool,
    surface_health: EmbedSurfaceHealth,
    last_submit_nanos: Arc<AtomicU64>,
    last_wait_present_nanos: u64,
    in_flight_present: Option<telemetry::PresentWorkerOrigin>,
    display_timing: Option<telemetry::SharedDisplayTimingHandle>,
}

#[cfg(target_os = "android")]
impl AndroidSurface {
    /// Creates the shared GPU/surface wrapper from an `ANativeWindow *`.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow *` outliving the attached surface until
    /// [`Self::detach_surface`] or drop.
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn from_native_window(
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        srgb_blend: bool,
        transparent: bool,
        present_mode: Option<rune_gpu::PresentMode>,
        features: rune_gpu::Features,
        initial_gpu: Option<Arc<Gpu>>,
    ) -> Result<(Self, (f32, f32), f32), String> {
        let explicit_gpu = initial_gpu.is_some();
        // SAFETY: caller upholds `from_native_window`'s safety contract.
        let acquired = unsafe {
            super::prewarm::gpu_and_surface_configured(native_window, transparent, features, initial_gpu, |gpu, surface| {
                Self::configure_surface_on(gpu, surface, viewport, scale, srgb_blend, transparent, present_mode)
            })
        }?;
        let (config, alpha, effective_transparent, size, scale) = acquired.configured;
        if transparent && !effective_transparent {
            let msg = "android surface transparency is unavailable on this GPU adapter; using an opaque surface";
            rune_core::eprintln_lossy!("rune: {msg}");
            rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Degraded, rune_core::diagnostic::DiagnosticCode::SurfaceTransparencyUnavailable, None, msg);
        }
        let is_vulkan = acquired.gpu.adapter.get_info().backend == rune_gpu::Backend::Vulkan;
        let surface = Self {
            present: None,
            gpu: acquired.gpu, explicit_gpu,
            is_vulkan,
            surface: Some(AttachedSurface { surface: acquired.surface, config }),
            alpha,
            surface_srgb_blend: srgb_blend,
            requested_transparent: transparent,
            effective_transparent,
            generation: 1,
            gpu_generation: 1,
            has_presented: false,
            surface_presented: false,
            presented: None,
            active_page_slot: None,
            last_frame_skipped_unchanged: false,
            wants_gpu_timing: false,
            gpu_timer_seq: 0,
            last_armed_gpu_seq: None,
            completed_gpu_samples: [(0, 0); 4],
            completed_gpu_len: 0,
            suspended: viewport.0 <= 0.0 || viewport.1 <= 0.0,
            surface_health: EmbedSurfaceHealth::default(),
            last_submit_nanos: Arc::new(AtomicU64::new(0)),
            last_wait_present_nanos: 0,
            in_flight_present: None,
            display_timing: None,
        };
        Ok((surface, size, scale))
    }

    fn configure_surface_on(
        gpu: &Gpu,
        surface: &rune_gpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
        srgb_blend: bool,
        transparent: bool,
        present_mode: Option<rune_gpu::PresentMode>,
    ) -> Result<(rune_gpu::SurfaceConfiguration, Option<crate::render::surface_alpha::AlphaSurface>, bool, (f32, f32), f32), String> {
        let scale = scale.max(1.0);
        let max_dim = gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let (mut config, translucent) = crate::window::surface_config_with_present_mode(
            surface, &gpu.adapter, (px_w, px_h), srgb_blend, ANDROID_FRAME_CALLBACK_PACED,
            false, crate::WideColorBlend::Linear, true, present_mode, crate::window::FRAME_LATENCY,
        )
        .ok_or_else(|| "Android ANativeWindow has no supported wgpu surface configuration".to_owned())?;
        let alpha = select_surface_alpha(
            config.alpha_mode,
            translucent,
            gpu.adapter.get_info().backend,
            transparent,
        );
        config.alpha_mode = alpha.mode;
        crate::window::configure(surface, gpu, &config)?;
        let target_format = crate::window::blend_target(config.format, srgb_blend);
        let alpha_surface = crate::window::alpha_pass(gpu, alpha.transparent, &config, target_format);
        #[cfg(feature = "native-surface")]
        rune_media_surface::native_surface::note_device(&gpu.device, true);
        let size = (px_w as f32 / scale, px_h as f32 / scale);
        Ok((config, alpha_surface, alpha.transparent, size, scale))
    }

    fn wait_present(&mut self) -> Option<telemetry::PresentWaitRecord> {
        let origin = self.in_flight_present.take();
        let worker = self.present.as_mut().filter(|w| w.is_busy())?;
        let t0 = crate::time::now();
        worker.wait();
        let t1 = crate::time::now();
        let dur = t1.saturating_duration_since(t0);
        let elapsed = dur.as_nanos().min(u64::MAX as u128) as u64;
        self.last_wait_present_nanos = self.last_wait_present_nanos.saturating_add(elapsed);
        Some(telemetry::PresentWaitRecord {
            span: telemetry::span_between(t0, t1),
            origin,
        })
    }

    /// Returns the Vulkan `PresentWorker` thread's Linux TID once spawned, for ADPF session registration.
    pub(crate) fn present_worker_tid(&self) -> Option<i32> {
        self.present.as_ref().and_then(|w| w.android_tid())
    }

    /// Drains the last frame's `wait_present` duration, reads the latest `PresentWorker`
    /// `encoder.finish() + queue.submit()` duration, and returns this frame's armed GPU timestamp
    /// `frame_seq` plus any completed `(frame_seq, gpu_ns)` samples harvested before drawing.
    pub(crate) fn take_frame_timing_nanos(&mut self) -> AndroidFrameTiming {
        let len = std::mem::take(&mut self.completed_gpu_len);
        AndroidFrameTiming {
            wait_present_ns: std::mem::take(&mut self.last_wait_present_nanos),
            submit_ns: self.last_submit_nanos.load(Ordering::Acquire),
            armed_gpu_seq: self.last_armed_gpu_seq.take(),
            completed_gpu: self.completed_gpu_samples,
            completed_gpu_len: len,
        }
    }

    /// Enables or disables lightweight asynchronous GPU timestamp sampling (used when ADPF API 35+
    /// `reportActualWorkDuration2` is available and the adapter supports `TIMESTAMP_QUERY`).
    pub(crate) fn set_wants_gpu_timing(&mut self, enabled: bool) {
        self.wants_gpu_timing = enabled;
    }

    /// Invalidates the cached presented-frame snapshot so the next frame always acquires and draws.
    pub(super) fn invalidate_presented(&mut self) {
        crate::window::Presented::invalidate(&mut self.presented);
    }

    /// Tracks which stacked page slot is drawing onto this shared swapchain, invalidating the
    /// presented-frame snapshot whenever the active page changes.
    pub(crate) fn note_active_page(&mut self, slot: usize) {
        if self.active_page_slot != Some(slot) {
            self.active_page_slot = Some(slot);
            self.invalidate_presented();
        }
    }

    /// Whether the most recent `draw_page` call cleanly skipped swapchain acquisition/present after
    /// verifying zero visual change.
    pub(crate) fn last_frame_skipped_unchanged(&self) -> bool {
        self.last_frame_skipped_unchanged
    }

    /// Reattaches a fresh `ANativeWindow *` after [`Self::detach_surface`].
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow *` outliving the attached surface until
    /// the next [`Self::detach_surface`] or drop.
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn attach_native_window(
        &mut self,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        srgb_blend: bool,
        transparent: bool,
        present_mode: Option<rune_gpu::PresentMode>,
        features: rune_gpu::Features,
    ) -> Result<((f32, f32), f32), String> {
        self.wait_present();
        telemetry::flush_shared_display_timing(&self.display_timing);
        self.surface = None;
        self.alpha = None;
        if self.gpu.is_lost() {
            self.present = None;
        }
        // SAFETY: caller upholds `attach_native_window`'s safety contract.
        let acquired = unsafe {
            super::prewarm::reattach_gpu_and_surface_configured(
                &self.gpu, self.explicit_gpu,
                self.has_presented,
                native_window,
                transparent,
                features,
                |gpu, surface| {
                    Self::configure_surface_on(gpu, surface, viewport, scale, srgb_blend, transparent, present_mode)
                },
            )
        }?;
        let (config, alpha, effective_transparent, size, scale) = acquired.configured;
        if transparent && !effective_transparent {
            let msg = "android surface transparency is unavailable on this GPU adapter; using an opaque surface";
            rune_core::eprintln_lossy!("rune: {msg}");
            rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Degraded, rune_core::diagnostic::DiagnosticCode::SurfaceTransparencyUnavailable, None, msg);
        }
        if acquired.replaced_gpu {
            self.present = None;
            self.gpu = acquired.gpu;
            self.is_vulkan = self.gpu.adapter.get_info().backend == rune_gpu::Backend::Vulkan;
            self.has_presented = false;
            self.gpu_generation = self.gpu_generation.wrapping_add(1).max(1);
        }
        self.surface = Some(AttachedSurface { surface: acquired.surface, config });
        self.alpha = alpha;
        self.surface_srgb_blend = srgb_blend;
        self.requested_transparent = transparent;
        self.effective_transparent = effective_transparent;
        self.generation = self.generation.wrapping_add(1).max(1);
        self.surface_presented = false;
        self.invalidate_presented();
        self.last_armed_gpu_seq = None;
        self.completed_gpu_len = 0;
        self.surface_health.step(EmbedSurfaceEvent::Resized);
        self.suspended = viewport.0 <= 0.0 || viewport.1 <= 0.0;
        Ok((size, scale))
    }

    /// Syncs the attached surface's `alpha_mode` when switching between opaque and transparent
    /// pages on the shared swapchain, returning the effective runtime transparency.
    pub(crate) fn sync_transparent(&mut self, want_transparent: bool, srgb_blend: bool) -> bool {
        if self.requested_transparent == want_transparent {
            return self.effective_transparent;
        }
        self.wait_present();
        let Some(attached) = &mut self.surface else {
            self.requested_transparent = want_transparent;
            self.effective_transparent = want_transparent;
            return self.effective_transparent;
        };
        let Some((next, translucent)) = crate::window::surface_config(
            &attached.surface,
            &self.gpu.adapter,
            (attached.config.width, attached.config.height),
            srgb_blend,
            ANDROID_FRAME_CALLBACK_PACED,
        ) else {
            return self.effective_transparent;
        };
        let alpha = select_surface_alpha(
            next.alpha_mode,
            translucent,
            self.gpu.adapter.get_info().backend,
            want_transparent,
        );
        if want_transparent && !alpha.transparent {
            let msg = "android surface transparency is unavailable on this GPU adapter; using an opaque surface";
            rune_core::eprintln_lossy!("rune: {msg}");
            rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Degraded, rune_core::diagnostic::DiagnosticCode::SurfaceTransparencyUnavailable, None, msg);
        }
        if let Err(error) = apply_alpha_config(&mut attached.config, alpha, |c| crate::window::configure(&attached.surface, &self.gpu, c)) {
            let msg = format!("android surface refused alpha-mode reconfiguration: {error}");
            rune_core::eprintln_lossy!("rune: {msg}");
            rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Surface, rune_core::diagnostic::DiagnosticSeverity::Error, rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed, None, &msg);
            return self.effective_transparent;
        }
        self.requested_transparent = want_transparent;
        self.effective_transparent = alpha.transparent;
        let target_format = crate::window::blend_target(attached.config.format, srgb_blend);
        self.alpha = crate::window::alpha_pass(&self.gpu, alpha.transparent, &attached.config, target_format);
        crate::window::Presented::invalidate(&mut self.presented);
        self.effective_transparent
    }

    pub(crate) fn generation(&self) -> u64 { self.generation }
    pub(crate) fn gpu_generation(&self) -> u64 { self.gpu_generation }
    pub(crate) fn gpu(&self) -> &Gpu { &self.gpu }
    pub(crate) fn gpu_arc(&self) -> &Arc<Gpu> { &self.gpu }
    pub(crate) fn flush_present_for_capture(&mut self) { drop(self.wait_present()); }
    pub(crate) fn invalidate_cached_gpu(&self) { super::prewarm::invalidate_gpu(&self.gpu); }

    /// Re-syncs an existing per-page [`Renderer`] after swapchain reattachment on the same GPU.
    pub(crate) fn sync_renderer(&self, renderer: &mut Renderer, rt: &mut RuntimeCore) {
        if let Some(attached) = &self.surface {
            let srgb_blend = rt.srgb_blend();
            let target_format = crate::window::blend_target(attached.config.format, srgb_blend);
            if renderer.format() == target_format && renderer.srgb_blend() == srgb_blend { return; }
            rt.set_outline_gliding(self.gpu.outline_gliding());
            crate::window::rebuild_renderer_core(&self.gpu.device, renderer, target_format, rt);
        }
    }

    pub(crate) fn detach_surface(&mut self) {
        self.wait_present();
        telemetry::flush_shared_display_timing(&self.display_timing);
        self.surface = None;
        self.alpha = None;
        self.surface_presented = false;
        self.invalidate_presented();
        self.last_armed_gpu_seq = None;
        self.completed_gpu_len = 0;
        self.suspended = true;
    }

    pub(crate) fn resize(&mut self, viewport: (f32, f32), scale: f32) -> Option<((f32, f32), f32)> {
        if viewport.0 <= 0.0 || viewport.1 <= 0.0 {
            self.suspended = true;
            return None;
        }
        let scale = scale.max(1.0);
        let max_dim = self.gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0 * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1 * scale).round() as u32).clamp(1, max_dim);
        self.wait_present();
        let (applied_w, applied_h) = if let Some(attached) = &mut self.surface {
            self.suspended = false;
            if let Err(error) = apply_resize_config(
                &mut attached.config,
                &mut self.surface_health,
                (px_w, px_h),
                |candidate| crate::window::configure(&attached.surface, &self.gpu, candidate),
            ) {
                let msg = format!("android surface refused its new size: {error}");
                rune_core::eprintln_lossy!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    None,
                    &msg,
                );
            }
            if let Some(alpha) = &mut self.alpha {
                alpha.resize(&self.gpu.device, (attached.config.width, attached.config.height));
            }
            crate::window::Presented::invalidate(&mut self.presented);
            (attached.config.width, attached.config.height)
        } else {
            (px_w, px_h)
        };
        Some(((applied_w as f32 / scale, applied_h as f32 / scale), scale))
    }

    /// Creates a per-page [`Renderer`] sharing this surface's [`Gpu`] device.
    pub(crate) fn new_renderer(
        &self,
        rt: &mut RuntimeCore,
        prewarm_effects: crate::PrewarmEffects,
        prewarm_effects_explicit: bool,
        prewarm_shaders: &[crate::ShaderSpec],
    ) -> Result<Renderer, String> {
        let target_format = self.surface.as_ref()
            .map_or(rune_gpu::TextureFormat::Rgba8Unorm, |a| crate::window::blend_target(a.config.format, rt.srgb_blend()));
        let mut renderer = match super::prewarm::take_renderer(&self.gpu, target_format) {
            Some(prewarmed) => prewarmed,
            None => Renderer::try_new(&self.gpu.device, target_format)?,
        };
        renderer.attach_gpu(&self.gpu);
        let info = self.gpu.adapter.get_info();
        renderer.set_frame_wake(rt.live_wake());
        renderer.set_prewarm_effects(super::prewarm::resolve_android_prewarm_effects(
            prewarm_effects,
            prewarm_effects_explicit,
            info.backend,
            info.device_type,
        ));
        renderer.set_prewarm_shaders(prewarm_shaders.iter().cloned());
        rt.set_gpu_adapter_info(Some(std::sync::Arc::new(info)));
        rt.set_outline_gliding(self.gpu.outline_gliding());
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut renderer, target_format, rt);
        Ok(renderer)
    }
}

#[cfg(target_os = "android")]
impl Drop for AndroidSurface {
    fn drop(&mut self) {
        self.present.take();
        telemetry::flush_shared_display_timing(&self.display_timing);
    }
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod tests;
