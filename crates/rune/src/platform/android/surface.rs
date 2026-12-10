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

#[cfg(target_os = "android")]
use crate::compose::{Compositor, Frame};
#[cfg(target_os = "android")]
use crate::frame::clock::FrameClock;
#[cfg(target_os = "android")]
use crate::frame::host_step;
use crate::frame::host_step::Acquire;
#[cfg(target_os = "android")]
use crate::platform::embed::EmbedFrame;
#[cfg(target_os = "android")]
use crate::platform::embed_frame::{self, EmbedDamage, EmbedDamageTarget, EmbedSurface};
use crate::platform::embed_frame::{EmbedSurfaceEvent, EmbedSurfaceHealth};
#[cfg(target_os = "android")]
use crate::render::{Gpu, Renderer};
#[cfg(target_os = "android")]
use crate::runtime::{AppDriver, Runtime, RuntimeCore};
#[cfg(any(target_os = "android", test))]
use std::time::Duration;

#[cfg(any(target_os = "android", test))]
use crate::time::Instant;
use crate::window::Missed;

/// Emits a log line and degraded GPU diagnostic when Android falls back to another backend.
#[cfg(any(target_os = "android", test))]
pub(crate) fn report_android_backend_fallback(backend: wgpu::Backends, prior_errors: &str) {
    let message = format!("android GPU surface using {backend:?} after prior backend failure ({prior_errors})");
    eprintln!("rune: {message}");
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
    backends: &[wgpu::Backends],
    mut get_instance: impl FnMut(wgpu::Backends) -> I,
    mut make_surface: impl FnMut(&I, wgpu::Backends) -> Result<S, String>,
    mut make_gpu: impl FnMut(&I, &S, wgpu::Backends) -> Result<(G, wgpu::Backend, bool), String>,
    mut configure_surface: impl FnMut(&G, &S, wgpu::Backends) -> Result<C, String>,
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
    backends: &[wgpu::Backends],
    get_instance: impl FnMut(wgpu::Backends) -> I,
    make_surface: impl FnMut(&I, wgpu::Backends) -> Result<S, String>,
    make_gpu: impl FnMut(&I, &S, wgpu::Backends) -> Result<(G, wgpu::Backend, bool), String>,
    configure_surface: impl FnMut(&G, &S, wgpu::Backends) -> Result<C, String>,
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
    backends: &[wgpu::Backends],
    get_instance: impl FnMut(wgpu::Backends) -> I,
    make_surface: impl FnMut(&I, wgpu::Backends) -> Result<S, String>,
    make_gpu: impl FnMut(&I, &S, wgpu::Backends) -> Result<(G, wgpu::Backend, bool), String>,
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
                    eprintln!("rune: android surface refused reconfiguration: {error}");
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
    config: &mut wgpu::SurfaceConfiguration,
    surface_health: &mut EmbedSurfaceHealth,
    size: (u32, u32),
    configure: impl FnOnce(&wgpu::SurfaceConfiguration) -> Result<(), String>,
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

/// Upper bound on Choreographer callback lag (`System.nanoTime() - frameTimeNanos`) accepted
/// when anchoring the frame clock to the vsync edge; older values fall back to `now`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(super) const MAX_CHOREOGRAPHER_LAG_NANOS: i64 = 100_000_000;
/// Upper bound on negative lag (future target timestamp) accepted from Choreographer.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(super) const MAX_CHOREOGRAPHER_LEAD_NANOS: i64 = 50_000_000;

/// Whether an Android frame may hand `encoder.finish()`, `queue.submit()`, and `queue.present()`
/// off to the dedicated `PresentWorker` thread so the UI/Choreographer thread never stalls behind
/// a blocking `vkQueuePresentKHR` call.
///
/// Restricted to Vulkan (where `wgpu::Queue` submit/present is thread-safe by spec), plain
/// submissions without pending native-video waits, and healthy devices; GLES stays inline to
/// avoid thread-bound EGL context contention.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(super) fn can_offload_present(
    backend: wgpu::Backend,
    submits_plainly: bool,
    gpu_lost: bool,
) -> bool {
    backend == wgpu::Backend::Vulkan && submits_plainly && !gpu_lost
}

/// Converts a Choreographer `System.nanoTime() - frameTimeNanos` offset into an `Instant`
/// anchored to `now`, returning `None` when `lag_nanos` is zero or outside sane vsync bounds.
#[cfg(any(target_os = "android", test))]
pub(crate) fn frame_target_from_lag_nanos(now: Instant, lag_nanos: i64) -> Option<Instant> {
    if lag_nanos == 0 {
        return None;
    }
    if lag_nanos > 0 && lag_nanos <= MAX_CHOREOGRAPHER_LAG_NANOS {
        return now.checked_sub(Duration::from_nanos(lag_nanos as u64));
    }
    if lag_nanos < 0 && lag_nanos >= -MAX_CHOREOGRAPHER_LEAD_NANOS {
        return now.checked_add(Duration::from_nanos((-lag_nanos) as u64));
    }
    None
}

/// The swapchain composite alpha mode and resulting runtime transparency for an Android surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SurfaceAlpha {
    pub mode: wgpu::CompositeAlphaMode,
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
    default_mode: wgpu::CompositeAlphaMode,
    translucent: Option<wgpu::CompositeAlphaMode>,
    backend: wgpu::Backend,
    transparent: bool,
) -> SurfaceAlpha {
    if !transparent {
        return SurfaceAlpha { mode: default_mode, transparent: false };
    }
    if let Some(mode) = translucent {
        return SurfaceAlpha { mode, transparent: true };
    }
    if backend == wgpu::Backend::Gl {
        return SurfaceAlpha { mode: default_mode, transparent: true };
    }
    SurfaceAlpha { mode: default_mode, transparent: false }
}

/// Configures a candidate `alpha_mode` before committing it into `config`, preserving the prior
/// alpha mode if the swapchain refuses reconfiguration.
pub(super) fn apply_alpha_config(
    config: &mut wgpu::SurfaceConfiguration,
    alpha: SurfaceAlpha,
    configure: impl FnOnce(&wgpu::SurfaceConfiguration) -> Result<(), String>,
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

#[cfg(target_os = "android")]
struct AttachedSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
}

#[cfg(target_os = "android")]
struct PreparedPageFrame {
    frame: wgpu::SurfaceTexture,
    target: wgpu::TextureView,
    encoder: wgpu::CommandEncoder,
    size: (u32, u32),
    format: wgpu::TextureFormat,
}

/// One shared Android `ANativeWindow` swapchain and `Gpu` device reused across every page in the
/// activity's page stack.
#[cfg(target_os = "android")]
pub(crate) struct AndroidSurface {
    /// Dedicated finish/submit/present thread for Vulkan frames; declared first so `Drop` drains
    /// any in-flight `queue.present(frame)` before `surface` or `gpu` drops.
    present: Option<crate::frame::present_worker::PresentWorker>,
    gpu: Arc<Gpu>,
    is_vulkan: bool,
    surface: Option<AttachedSurface>,
    alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    surface_srgb_blend: bool,
    requested_transparent: bool,
    effective_transparent: bool,
    generation: u64,
    gpu_generation: u64,
    has_presented: bool,
    suspended: bool,
    surface_health: EmbedSurfaceHealth,
    last_submit_nanos: Arc<AtomicU64>,
    last_wait_present_nanos: u64,
}

#[cfg(target_os = "android")]
impl AndroidSurface {
    /// Creates the shared GPU/surface wrapper from an `ANativeWindow *`.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow *` outliving the attached surface until
    /// [`Self::detach_surface`] or drop.
    pub(crate) unsafe fn from_native_window(
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        srgb_blend: bool,
        transparent: bool,
    ) -> Result<(Self, (f32, f32), f32), String> {
        // SAFETY: caller upholds `from_native_window`'s safety contract.
        let acquired = unsafe {
            super::prewarm::gpu_and_surface_configured(native_window, transparent, |gpu, surface| {
                Self::configure_surface_on(gpu, surface, viewport, scale, srgb_blend, transparent)
            })
        }?;
        let (config, alpha, effective_transparent, size, scale) = acquired.configured;
        if transparent && !effective_transparent {
            eprintln!("rune: android surface transparency is unavailable on this GPU adapter; using an opaque surface");
        }
        let is_vulkan = acquired.gpu.adapter.get_info().backend == wgpu::Backend::Vulkan;
        let surface = Self {
            present: None,
            gpu: acquired.gpu,
            is_vulkan,
            surface: Some(AttachedSurface { surface: acquired.surface, config }),
            alpha,
            surface_srgb_blend: srgb_blend,
            requested_transparent: transparent,
            effective_transparent,
            generation: 1,
            gpu_generation: 1,
            has_presented: false,
            suspended: viewport.0 <= 0.0 || viewport.1 <= 0.0,
            surface_health: EmbedSurfaceHealth::default(),
            last_submit_nanos: Arc::new(AtomicU64::new(0)),
            last_wait_present_nanos: 0,
        };
        Ok((surface, size, scale))
    }

    fn configure_surface_on(
        gpu: &Gpu,
        surface: &wgpu::Surface<'static>,
        viewport: (f32, f32),
        scale: f32,
        srgb_blend: bool,
        transparent: bool,
    ) -> Result<
        (
            wgpu::SurfaceConfiguration,
            Option<crate::render::surface_alpha::AlphaSurface>,
            bool,
            (f32, f32),
            f32,
        ),
        String,
    > {
        let scale = scale.max(1.0);
        let max_dim = gpu.device.limits().max_texture_dimension_2d.max(1);
        let px_w = ((viewport.0.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let px_h = ((viewport.1.max(1.0) * scale).round() as u32).clamp(1, max_dim);
        let (mut config, translucent) = crate::window::surface_config(
            surface,
            &gpu.adapter,
            (px_w, px_h),
            srgb_blend,
            ANDROID_FRAME_CALLBACK_PACED,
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
        let size = (px_w as f32 / scale, px_h as f32 / scale);
        Ok((config, alpha_surface, alpha.transparent, size, scale))
    }

    fn wait_present(&mut self) {
        if let Some(worker) = &mut self.present {
            let t0 = crate::time::now();
            worker.wait();
            let elapsed = t0.elapsed().as_nanos().min(u64::MAX as u128) as u64;
            self.last_wait_present_nanos = self.last_wait_present_nanos.saturating_add(elapsed);
        }
    }

    /// Returns the Vulkan `PresentWorker` thread's Linux TID once spawned, for ADPF session registration.
    pub(crate) fn present_worker_tid(&self) -> Option<i32> {
        self.present.as_ref().and_then(|w| w.android_tid())
    }

    /// Drains the last frame's `wait_present` duration and reads the latest `PresentWorker`
    /// `encoder.finish() + queue.submit()` duration in nanoseconds for ADPF reporting.
    pub(crate) fn take_frame_timing_nanos(&mut self) -> (u64, u64) {
        (
            std::mem::replace(&mut self.last_wait_present_nanos, 0),
            self.last_submit_nanos.load(Ordering::Acquire),
        )
    }

    /// Reattaches a fresh `ANativeWindow *` after [`Self::detach_surface`].
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow *` outliving the attached surface until
    /// the next [`Self::detach_surface`] or drop.
    pub(crate) unsafe fn attach_native_window(
        &mut self,
        native_window: *mut c_void,
        viewport: (f32, f32),
        scale: f32,
        srgb_blend: bool,
        transparent: bool,
    ) -> Result<((f32, f32), f32), String> {
        self.wait_present();
        self.surface = None;
        self.alpha = None;
        if self.gpu.is_lost() {
            self.present = None;
        }
        // SAFETY: caller upholds `attach_native_window`'s safety contract.
        let acquired = unsafe {
            super::prewarm::reattach_gpu_and_surface_configured(
                &self.gpu,
                self.has_presented,
                native_window,
                transparent,
                |gpu, surface| {
                    Self::configure_surface_on(gpu, surface, viewport, scale, srgb_blend, transparent)
                },
            )
        }?;
        let (config, alpha, effective_transparent, size, scale) = acquired.configured;
        if transparent && !effective_transparent {
            eprintln!("rune: android surface transparency is unavailable on this GPU adapter; using an opaque surface");
        }
        if acquired.replaced_gpu {
            self.present = None;
            self.gpu = acquired.gpu;
            self.is_vulkan = self.gpu.adapter.get_info().backend == wgpu::Backend::Vulkan;
            self.has_presented = false;
            self.gpu_generation = self.gpu_generation.wrapping_add(1).max(1);
        }
        self.surface = Some(AttachedSurface { surface: acquired.surface, config });
        self.alpha = alpha;
        self.surface_srgb_blend = srgb_blend;
        self.requested_transparent = transparent;
        self.effective_transparent = effective_transparent;
        self.generation = self.generation.wrapping_add(1).max(1);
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
            eprintln!("rune: android surface transparency is unavailable on this GPU adapter; using an opaque surface");
        }
        if let Err(error) = apply_alpha_config(&mut attached.config, alpha, |candidate| {
            crate::window::configure(&attached.surface, &self.gpu, candidate)
        }) {
            eprintln!("rune: android surface refused alpha-mode reconfiguration: {error}");
            return self.effective_transparent;
        }
        self.requested_transparent = want_transparent;
        self.effective_transparent = alpha.transparent;
        let target_format = crate::window::blend_target(attached.config.format, srgb_blend);
        self.alpha = crate::window::alpha_pass(&self.gpu, alpha.transparent, &attached.config, target_format);
        self.effective_transparent
    }

    pub(crate) fn generation(&self) -> u64 { self.generation }
    pub(crate) fn gpu_generation(&self) -> u64 { self.gpu_generation }
    pub(crate) fn is_gpu_lost(&self) -> bool { self.gpu.is_lost() }

    /// Re-syncs an existing per-page [`Renderer`] after swapchain reattachment.
    pub(crate) fn sync_renderer(&self, renderer: &mut Renderer, rt: &mut RuntimeCore) {
        if let Some(attached) = &self.surface {
            let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
            crate::window::rebuild_renderer_core(&self.gpu.device, renderer, target_format, rt);
        }
    }

    pub(crate) fn detach_surface(&mut self) {
        self.wait_present();
        self.surface = None;
        self.alpha = None;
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
                eprintln!("rune: android surface refused its new size: {error}");
            }
            if let Some(alpha) = &mut self.alpha {
                alpha.resize(&self.gpu.device, (attached.config.width, attached.config.height));
            }
            (attached.config.width, attached.config.height)
        } else {
            (px_w, px_h)
        };
        Some(((applied_w as f32 / scale, applied_h as f32 / scale), scale))
    }

    /// Creates a per-page [`Renderer`] sharing this surface's [`Gpu`] device.
    pub(crate) fn new_renderer(&self, rt: &mut RuntimeCore) -> Result<Renderer, String> {
        let target_format = self.surface.as_ref()
            .map_or(wgpu::TextureFormat::Rgba8Unorm, |a| crate::window::blend_target(a.config.format, rt.srgb_blend()));
        let mut renderer = match super::prewarm::take_renderer(&self.gpu, target_format) {
            Some(prewarmed) => prewarmed,
            None => Renderer::try_new(&self.gpu.device, target_format)?,
        };
        renderer.attach_gpu(&self.gpu);
        crate::window::rebuild_renderer_core(&self.gpu.device, &mut renderer, target_format, rt);
        Ok(renderer)
    }

    /// Draws one stacked Android page onto this shared swapchain.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_page<S: 'static>(
        &mut self,
        renderer: &mut Renderer,
        damage: &mut EmbedDamage,
        clock: &mut FrameClock,
        compositor: &mut Option<Box<dyn Compositor<S>>>,
        rt: &mut Runtime<S>,
        target: Option<Instant>,
    ) -> EmbedFrame {
        self.last_wait_present_nanos = 0;
        let mut draw = PageDraw { surface: self, renderer, damage, clock, compositor, rt };
        embed_frame::run_embed_frame_at(&mut draw, target).into()
    }

    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> {
        self.wait_present();
        if self.gpu.is_lost() {
            return Acquire::Missed(Missed::Unconfigured);
        }
        let Some(attached) = &self.surface else {
            return Acquire::Missed(Missed::Unconfigured);
        };
        if attached.config.width == 0 || attached.config.height == 0 {
            return Acquire::Missed(Missed::Occluded);
        }
        let gpu = &self.gpu;
        acquire_guarded(
            || gpu.is_lost(),
            true,
            || match attached.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => {
                    AcquireOutcome::Ready(f)
                }
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    AcquireOutcome::OutdatedOrLost
                }
                _ => AcquireOutcome::Other,
            },
            || crate::window::configure(&attached.surface, gpu, &attached.config),
        )
    }

    fn reblend(&mut self, renderer: &mut Renderer, rt: &mut RuntimeCore) -> bool {
        self.wait_present();
        let Some(attached) = &mut self.surface else {
            return false;
        };
        let ok = crate::window::reblend_core(&attached.surface, &self.gpu, &mut attached.config, renderer, &mut self.alpha, rt, None);
        if ok {
            self.surface_srgb_blend = rt.srgb_blend();
        }
        ok
    }

    fn prepare_draw(
        &self,
        renderer: &mut Renderer,
        damage: &mut EmbedDamage,
        rt: &mut RuntimeCore,
        frame: wgpu::SurfaceTexture,
        has_compositor: bool,
    ) -> PreparedPageFrame {
        let attached = self.surface.as_ref().expect("surface attached when drawable was acquired");
        let target_format = crate::window::blend_target(attached.config.format, rt.srgb_blend());
        let target = frame.texture.create_view(&wgpu::TextureViewDescriptor {
            format: (target_format != attached.config.format).then_some(target_format),
            ..Default::default()
        });
        let size = (attached.config.width, attached.config.height);
        let dmg_target = EmbedDamageTarget::for_surface(&attached.surface, &attached.config, has_compositor, self.alpha.is_some());
        damage.prepare(renderer, &self.gpu, rt, dmg_target);
        let encoder = self.gpu.device.create_command_encoder(&Default::default());
        PreparedPageFrame { frame, target, encoder, size, format: target_format }
    }

    fn submit_and_present(&mut self, renderer: &mut Renderer, prepared: PreparedPageFrame) -> Instant {
        let offload = can_offload_present(
            if self.is_vulkan { wgpu::Backend::Vulkan } else { wgpu::Backend::Noop },
            renderer.submits_plainly(),
            self.gpu.is_lost(),
        );
        if offload && self.present.is_none() {
            self.present = crate::frame::present_worker::PresentWorker::spawn();
        }
        if offload && let Some(worker) = &mut self.present {
            let mut encoder = prepared.encoder;
            renderer.before_submit(&mut encoder);
            renderer.note_plain_submit();
            let queue = self.gpu.queue.clone();
            let frame = prepared.frame;
            let submit_nanos = Arc::clone(&self.last_submit_nanos);
            worker.run(move || {
                let t0 = crate::time::now();
                queue.submit([encoder.finish()]);
                submit_nanos.store(t0.elapsed().as_nanos().min(u64::MAX as u128) as u64, Ordering::Release);
                queue.present(frame);
            });
        } else {
            self.last_submit_nanos.store(0, Ordering::Release);
            renderer.submit(&self.gpu.queue, prepared.encoder);
            self.gpu.queue.present(prepared.frame);
        }
        crate::render::gpu_events::presented();
        if !self.gpu.is_lost() {
            self.has_presented = true;
            renderer.warm_effects(&self.gpu.device);
            crate::render::flush_and_release_pipeline_cache_async(&self.gpu.device);
        }
        crate::time::now()
    }
}

#[cfg(target_os = "android")]
impl Drop for AndroidSurface {
    fn drop(&mut self) {
        self.present.take();
    }
}

#[cfg(target_os = "android")]
struct PageDraw<'a, S: 'static> {
    surface: &'a mut AndroidSurface,
    renderer: &'a mut Renderer,
    damage: &'a mut EmbedDamage,
    clock: &'a mut FrameClock,
    compositor: &'a mut Option<Box<dyn Compositor<S>>>,
    rt: &'a mut Runtime<S>,
}

#[cfg(target_os = "android")]
impl<S: 'static> EmbedSurface for PageDraw<'_, S> {
    type Drawable = wgpu::SurfaceTexture;
    type Prepared = PreparedPageFrame;

    fn suspended(&self) -> bool { self.surface.suspended || self.surface.surface.is_none() }
    fn surface_health_mut(&mut self) -> &mut EmbedSurfaceHealth { &mut self.surface.surface_health }
    fn renderer_srgb_blend(&self) -> bool {
        let want = self.rt.core().srgb_blend();
        if self.renderer.srgb_blend() == want && self.surface.surface_srgb_blend == want {
            want
        } else {
            !want
        }
    }
    fn rt_srgb_blend(&self) -> bool { self.rt.core().srgb_blend() }
    fn reblend(&mut self) -> bool {
        let ok = self.surface.reblend(self.renderer, self.rt.core_mut());
        if ok { self.damage.reset(); }
        ok
    }
    fn acquire(&mut self) -> Acquire<wgpu::SurfaceTexture> { self.surface.acquire() }
    fn prepare(&mut self, drawable: wgpu::SurfaceTexture) -> PreparedPageFrame {
        self.surface.prepare_draw(self.renderer, self.damage, self.rt.core_mut(), drawable, self.compositor.is_some())
    }
    fn compositor_animating(&self) -> bool { self.compositor.as_ref().is_some_and(|c| c.animating()) || self.rt.core().frame.compositor_redraw_requested() }

    fn render(&mut self, prepared: &mut PreparedPageFrame, dt: f64, update_ms: f64) -> bool {
        let render_target = self.surface.alpha.as_ref().map_or(&prepared.target, |a| &a.view);
        let comp_animating = if let Some(comp) = self.compositor {
            self.rt.core_mut().frame.take_compositor_redraw();
            let mut f = Frame {
                device: &self.surface.gpu.device,
                queue: &self.surface.gpu.queue,
                encoder: &mut prepared.encoder,
                target: render_target,
                format: prepared.format,
                size: prepared.size,
                dt,
                update_ms,
                rt: self.rt,
                ui: self.renderer,
            };
            comp.render(&mut f);
            comp.animating() || f.rt.core().frame.compositor_redraw_requested()
        } else {
            let clear = self.rt.core().clear_color();
            host_step::draw_ui(
                self.renderer,
                &self.surface.gpu,
                &mut prepared.encoder,
                render_target,
                self.rt.core_mut(),
                prepared.size,
                clear,
            );
            false
        };
        self.damage.finish(self.renderer);
        if let Some(alpha) = &self.surface.alpha {
            alpha.draw(&mut prepared.encoder, &prepared.target);
        }
        comp_animating
    }

    fn submit_and_present(&mut self, prepared: PreparedPageFrame) -> Instant {
        self.surface.submit_and_present(self.renderer, prepared)
    }

    fn clock_and_rt_mut(&mut self) -> (&mut FrameClock, &mut RuntimeCore) {
        (self.clock, self.rt.core_mut())
    }

    fn with_driver<R>(&mut self, f: impl FnOnce(&mut FrameClock, &mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let (rt, mut app) = self.rt.split_mut();
        f(self.clock, rt, &mut app)
    }

    fn preserve_shell_requests(&self) -> bool { true }
}

#[cfg(test)]
#[path = "surface_tests.rs"]
mod tests;
