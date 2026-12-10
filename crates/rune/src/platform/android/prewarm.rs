//! Background GPU and default-format `Renderer` prewarm state machine for Android
//! (`platform::embed::prewarm()`).
//!
//! `App::run` and `run_windows` start [`crate::platform::embed::prewarm`] automatically inside
//! `nativeInit` (after `capture_cache_dir_from_view` captures Android's cache directory and unless
//! skipped by `CpuFirst::Only` / `RUNE_CPU_FIRST=only` or `App::with_gpu`), and apps may still
//! call it earlier ahead of `surfaceCreated` (mirroring Apple's `embed::prewarm()`). A single
//! background worker creates a surfaceless shared `Gpu` (reusing `ANDROID_SHARED_GPU` if the UI
//! thread already created one) and builds the default `Rgba8Unorm`
//! [`WarmRenderer`](crate::render::warmup::WarmRenderer).
//!
//! - **Idempotent:** repeated calls to `begin_start` / `prewarm()` hit a lock-free atomic fast
//!   path and spawn at most one worker.
//! - **Zero deadlock:** [`PrewarmSlot`] never holds its mutex across GPU/renderer creation or
//!   while dropping `G`/`R` values, so wgpu drop callbacks cannot invert locks.
//! - **Panic-safe:** the worker catches unwinds and carries an RAII drop guard that transitions
//!   in-flight stages out of `Building` and wakes every waiter on the `Condvar`.
//! - **Coalescing without wrong-format stalls:** `take_renderer` waits for an in-flight worker
//!   only when `target_format == DEFAULT_FORMAT` and the `Gpu` identity matches; any format or
//!   device mismatch cancels immediately without blocking and drops the late result when done.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

/// Default render target format on Android (`Rgba8UnormSrgb` swapchain with default
/// `srgb_blend = true` -> `Rgba8Unorm` blend target).
pub(crate) const DEFAULT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Whether Android `App::run` should start `embed::prewarm()` before `surfaceCreated`.
pub(crate) fn should_auto_prewarm(
    cpu_first: crate::CpuFirst,
    env_cpu_first: Option<&str>,
    has_gpu: bool,
) -> bool {
    cpu_first.resolve(env_cpu_first).mobile_auto_prewarm(has_gpu)
}

/// Whether Android `run_windows` should start `embed::prewarm()` for `specs`.
///
/// Returns `true` when at least one initial window permits automatic GPU prewarm (not
/// `CpuFirst::Only` after `RUNE_CPU_FIRST` override and without a caller-supplied `App::with_gpu`).
pub(crate) fn should_auto_prewarm_specs(
    specs: &[crate::windows::AnyWindowSpec],
    env_cpu_first: Option<&str>,
) -> bool {
    specs.iter().any(|spec| spec.wants_mobile_prewarm(env_cpu_first))
}

enum GpuStage {
    Idle,
    Building,
    Ready,
    Failed,
}

enum RendererStage<G, R> {
    Idle,
    Building { format: wgpu::TextureFormat, gpu: G },
    Ready { format: wgpu::TextureFormat, gpu: G, renderer: R },
    Done,
}

struct PrewarmState<G, R> {
    gpu: GpuStage,
    renderer: RendererStage<G, R>,
    cancelled: bool,
}

/// Thread-safe, one-shot two-stage prewarm slot (`Gpu` -> `WarmRenderer`).
pub(crate) struct PrewarmSlot<G, R> {
    started: AtomicBool,
    state: Mutex<PrewarmState<G, R>>,
    cvar: Condvar,
}

impl<G, R> PrewarmSlot<G, R> {
    pub(crate) const fn new() -> Self {
        Self {
            started: AtomicBool::new(false),
            state: Mutex::new(PrewarmState {
                gpu: GpuStage::Idle,
                renderer: RendererStage::Idle,
                cancelled: false,
            }),
            cvar: Condvar::new(),
        }
    }

    /// Transitions the slot from `Idle` to `Building` once. Subsequent calls return `false`
    /// via a lock-free atomic check so repeat `embed::prewarm()` calls are near-free.
    pub(crate) fn begin_start(&self) -> bool {
        if self.started.load(Ordering::Acquire) {
            return false;
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(s.gpu, GpuStage::Idle) || s.cancelled {
            self.started.store(true, Ordering::Release);
            return false;
        }
        s.gpu = GpuStage::Building;
        self.started.store(true, Ordering::Release);
        true
    }

    /// Marks the slot failed if spawning the prewarm background thread itself fails.
    pub(crate) fn spawn_failed(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(s.gpu, GpuStage::Building) {
            s.gpu = GpuStage::Failed;
        }
        s.renderer = RendererStage::Done;
        self.cvar.notify_all();
    }

    /// Executes the two-stage background build with panic safety and zero locks held during
    /// creation or drops.
    pub(crate) fn run_worker(
        &self,
        build_gpu: impl FnOnce() -> Option<G>,
        build_renderer: impl FnOnce(&G, wgpu::TextureFormat) -> Option<R>,
    ) where
        G: Clone,
    {
        struct WorkerGuard<'a, G, R> {
            slot: &'a PrewarmSlot<G, R>,
            finished: bool,
        }
        impl<G, R> Drop for WorkerGuard<'_, G, R> {
            fn drop(&mut self) {
                if self.finished {
                    return;
                }
                let dropped_renderer = {
                    let mut s = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
                    if matches!(s.gpu, GpuStage::Building) {
                        s.gpu = GpuStage::Failed;
                    }
                    let prev = std::mem::replace(&mut s.renderer, RendererStage::Done);
                    self.slot.cvar.notify_all();
                    prev
                };
                drop(dropped_renderer);
            }
        }

        let mut guard = WorkerGuard { slot: self, finished: false };

        let gpu = std::panic::catch_unwind(std::panic::AssertUnwindSafe(build_gpu))
            .ok()
            .flatten();
        let Some(gpu) = gpu else {
            return;
        };

        let proceed = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.cancelled {
                s.gpu = GpuStage::Failed;
                s.renderer = RendererStage::Done;
                self.cvar.notify_all();
                false
            } else {
                s.gpu = GpuStage::Ready;
                s.renderer = RendererStage::Building {
                    format: DEFAULT_FORMAT,
                    gpu: gpu.clone(),
                };
                self.cvar.notify_all();
                true
            }
        };
        if !proceed {
            guard.finished = true;
            drop(gpu);
            return;
        }

        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            build_renderer(&gpu, DEFAULT_FORMAT)
        }))
        .ok()
        .flatten();

        let (dropped_prev, dropped_built, dropped_gpu) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let prev = std::mem::replace(&mut s.renderer, RendererStage::Done);
            let out = if !s.cancelled
                && matches!(prev, RendererStage::Building { .. })
                && let Some(renderer) = built
            {
                s.renderer = RendererStage::Ready {
                    format: DEFAULT_FORMAT,
                    gpu,
                    renderer,
                };
                (prev, None, None)
            } else {
                (prev, built, Some(gpu))
            };
            self.cvar.notify_all();
            out
        };
        guard.finished = true;
        drop(dropped_prev);
        drop(dropped_built);
        drop(dropped_gpu);
    }

    /// Blocks only while the background worker is still building the surfaceless `Gpu`.
    /// Returns immediately when prewarm was never started, already published a `Gpu`, or failed.
    pub(crate) fn wait_gpu(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while matches!(s.gpu, GpuStage::Building) && !s.cancelled {
            s = self.cvar.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Consumes the prewarmed renderer if it belongs to the same `Gpu` and matches
    /// `target_format`, discarding cleanly otherwise.
    ///
    /// Waits for an in-flight prewarm ONLY when `target_format == DEFAULT_FORMAT` and the target
    /// `Gpu` matches (avoiding duplicate parallel compilation of the same shader). Mismatches
    /// cancel and return `None` immediately without blocking.
    pub(crate) fn take_renderer(
        &self,
        same_gpu: impl Fn(&G) -> bool,
        target_format: wgpu::TextureFormat,
        gpu_lost: bool,
    ) -> Option<R> {
        if gpu_lost {
            self.discard();
            return None;
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match &s.renderer {
                RendererStage::Ready { .. } => {
                    let prev = std::mem::replace(&mut s.renderer, RendererStage::Done);
                    drop(s);
                    let RendererStage::Ready { format, gpu, renderer } = prev else {
                        unreachable!();
                    };
                    let matched = format == target_format && same_gpu(&gpu);
                    drop(gpu);
                    return matched.then_some(renderer);
                }
                RendererStage::Building { format, gpu } => {
                    if *format == target_format && same_gpu(gpu) {
                        s = self.cvar.wait(s).unwrap_or_else(|e| e.into_inner());
                    } else {
                        s.cancelled = true;
                        self.started.store(true, Ordering::Release);
                        let prev = std::mem::replace(&mut s.renderer, RendererStage::Done);
                        self.cvar.notify_all();
                        drop(s);
                        drop(prev);
                        return None;
                    }
                }
                RendererStage::Idle => {
                    if matches!(s.gpu, GpuStage::Building) && !s.cancelled {
                        if target_format == DEFAULT_FORMAT {
                            s = self.cvar.wait(s).unwrap_or_else(|e| e.into_inner());
                        } else {
                            s.cancelled = true;
                            self.started.store(true, Ordering::Release);
                            s.renderer = RendererStage::Done;
                            self.cvar.notify_all();
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                RendererStage::Done => return None,
            }
        }
    }

    /// Cancels any in-flight prewarm and drops any retained `Gpu` / `WarmRenderer` handles
    /// outside the mutex.
    pub(crate) fn discard(&self) {
        let dropped_renderer = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.cancelled = true;
            self.started.store(true, Ordering::Release);
            if matches!(s.gpu, GpuStage::Ready) {
                s.gpu = GpuStage::Failed;
            }
            let renderer = std::mem::replace(&mut s.renderer, RendererStage::Done);
            self.cvar.notify_all();
            renderer
        };
        drop(dropped_renderer);
    }
}

/// Probes Android surfaceless GPU creation one single-backend `wgpu::Instance` at a time in
/// `backends` order (`VULKAN`, then `GL`), rejecting non-single-backend masks and adapter backend
/// mismatches.
pub(crate) fn select_android_prewarm_gpu<I, G>(
    backends: &[wgpu::Backends],
    mut get_instance: impl FnMut(wgpu::Backends) -> I,
    mut make_gpu: impl FnMut(&I, wgpu::Backends) -> Result<(G, wgpu::Backend), String>,
) -> Option<G> {
    for &backend in backends {
        if backend.bits().count_ones() != 1 {
            continue;
        }
        let instance = get_instance(backend);
        match make_gpu(&instance, backend) {
            Ok((gpu, actual_backend)) => {
                if crate::gpu::backend::single_backend_matches(actual_backend, backend) {
                    return Some(gpu);
                }
                drop(gpu);
                drop(instance);
            }
            Err(_) => {
                drop(instance);
            }
        }
    }
    None
}

/// Provenance of a cached or currently attached Android `Gpu` before attaching a surface.
#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CachedGpuOrigin {
    /// Created surfaceless by background prewarm (`surface_verified == false`).
    SurfacelessPrewarm,
    /// Previously configured a surface, with `has_presented` indicating whether a frame ever
    /// reached the screen on this GPU.
    SurfaceVerified { has_presented: bool },
}

/// Result of [`acquire_android_gpu_and_surface_configured`].
#[cfg(any(target_os = "android", test))]
pub(crate) struct AcquiredAndroidSurface<G, S, C> {
    pub(crate) gpu: G,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) surface: S,
    pub(crate) configured: C,
    /// `true` when `gpu` was freshly created (no cached GPU, or the cached/attached GPU failed
    /// and was replaced via backend fallback or device-loss recovery).
    pub(crate) replaced_gpu: bool,
}

/// Returns the remaining backend probe slice to try after attaching or configuring an Android
/// `ANativeWindow` fails on `current_backend`.
///
/// - When `device_was_already_lost` and `has_presented` are both `true`, retries from
///   `current_backend` onward so a previously working Vulkan device that hit a background driver
///   reset recovers on Vulkan first while still falling back to GLES if swapchain configuration
///   fails.
/// - Otherwise (`!device_was_already_lost`, where `configure` itself failed or lost the device, or
///   `!has_presented`, where no frame ever reached the screen on `current_backend`), skips
///   `current_backend` and probes only the remaining fallback backends (e.g. `[GL]`).
#[cfg(any(target_os = "android", test))]
pub(crate) fn android_attach_recovery_backends(
    backends: &[wgpu::Backends],
    current_backend: wgpu::Backend,
    device_was_already_lost: bool,
    has_presented: bool,
) -> &[wgpu::Backends] {
    let mask = wgpu::Backends::from(current_backend);
    let Some(idx) = backends.iter().position(|&b| b == mask) else {
        return &[];
    };
    if device_was_already_lost && has_presented {
        &backends[idx..]
    } else {
        &backends[idx + 1..]
    }
}

/// Attempts to attach and configure an Android `ANativeWindow` surface using an optional cached
/// or currently attached `Gpu` first, falling back through `backends` (`[VULKAN, GL]`) when the
/// GPU is lost, rejects the surface, or fails `configure_surface` (such as Vulkan
/// `vkCreateSwapchainKHR` OOM losing the device before a frame is presented or on surface
/// recreate).
///
/// Guarantees:
/// - `store_verified` is called only after `configure_surface` succeeds (never before).
/// - On any failure of the cached GPU, the failed surface is dropped first, then the local GPU
///   handle, then `discard_cached` runs (evicting the shared cache and prewarm slot) before any
///   fallback backend instance or surface is created.
#[cfg(any(target_os = "android", test))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn acquire_android_gpu_and_surface_configured<I, S, G, C>(
    cached: Option<(G, CachedGpuOrigin)>,
    backends: &[wgpu::Backends],
    backend_of: impl Fn(&G) -> wgpu::Backend,
    is_lost: impl Fn(&G) -> bool,
    mut make_surface_for_gpu: impl FnMut(&G) -> Result<S, String>,
    is_surface_supported: impl Fn(&G, &S) -> bool,
    mut discard_cached: impl FnMut(),
    get_instance: impl FnMut(wgpu::Backends) -> I,
    make_surface: impl FnMut(&I, wgpu::Backends) -> Result<S, String>,
    make_gpu: impl FnMut(&I, &S, wgpu::Backends) -> Result<(G, wgpu::Backend, bool), String>,
    mut configure_surface: impl FnMut(&G, &S) -> Result<C, String>,
    mut store_verified: impl FnMut(&G),
) -> Result<AcquiredAndroidSurface<G, S, C>, String> {
    let mut probe_backends: &[wgpu::Backends] = backends;
    let mut prior_errors: Vec<String> = Vec::new();

    if let Some((gpu, origin)) = cached {
        let cached_backend = backend_of(&gpu);
        let has_presented = matches!(origin, CachedGpuOrigin::SurfaceVerified { has_presented: true });
        if is_lost(&gpu) {
            drop(gpu);
            discard_cached();
            let recovery = android_attach_recovery_backends(backends, cached_backend, true, has_presented);
            let err = format!("{cached_backend:?}: cached GPU device was lost");
            if recovery.is_empty() {
                return Err(err);
            }
            probe_backends = recovery;
            prior_errors.push(err);
        } else {
            match make_surface_for_gpu(&gpu) {
                Ok(surface) if is_surface_supported(&gpu, &surface) => {
                    match configure_surface(&gpu, &surface) {
                        Ok(configured) => {
                            store_verified(&gpu);
                            return Ok(AcquiredAndroidSurface {
                                gpu,
                                surface,
                                configured,
                                replaced_gpu: false,
                            });
                        }
                        Err(err) => {
                            drop(surface);
                            drop(gpu);
                            discard_cached();
                            let recovery = android_attach_recovery_backends(
                                backends,
                                cached_backend,
                                false,
                                has_presented,
                            );
                            if recovery.is_empty() {
                                return Err(err);
                            }
                            probe_backends = recovery;
                            prior_errors.push(format!("{cached_backend:?}: {err}"));
                        }
                    }
                }
                Ok(surface) => {
                    drop(surface);
                    drop(gpu);
                    discard_cached();
                    let err = format!(
                        "cached Android GPU adapter ({cached_backend:?}) does not support ANativeWindow surface"
                    );
                    match origin {
                        CachedGpuOrigin::SurfacelessPrewarm => {
                            // Surfaceless prewarmed adapter did not support this surface; probe
                            // the full backend list with the live surface so another adapter on
                            // the same backend (or the next backend) can be selected.
                            prior_errors.push(err);
                        }
                        CachedGpuOrigin::SurfaceVerified { has_presented } => {
                            let recovery = android_attach_recovery_backends(
                                backends,
                                cached_backend,
                                false,
                                has_presented,
                            );
                            if recovery.is_empty() {
                                return Err(err);
                            }
                            probe_backends = recovery;
                            prior_errors.push(err);
                        }
                    }
                }
                Err(err) => {
                    drop(gpu);
                    discard_cached();
                    let recovery = android_attach_recovery_backends(
                        backends,
                        cached_backend,
                        false,
                        has_presented,
                    );
                    if recovery.is_empty() {
                        return Err(err);
                    }
                    probe_backends = recovery;
                    prior_errors.push(format!("{cached_backend:?}: {err}"));
                }
            }
        }
    }

    let (gpu, surface, configured) = super::surface::select_android_gpu_and_surface_with_prior(
        prior_errors,
        probe_backends,
        get_instance,
        make_surface,
        make_gpu,
        |gpu, surface, _| configure_surface(gpu, surface),
    )?;
    store_verified(&gpu);
    Ok(AcquiredAndroidSurface { gpu, surface, configured, replaced_gpu: true })
}

#[cfg(target_os = "android")]
mod android_runtime {
    use std::ffi::c_void;
    use std::sync::{Arc, Mutex};

    use super::{
        AcquiredAndroidSurface, CachedGpuOrigin, PrewarmSlot,
        acquire_android_gpu_and_surface_configured, select_android_prewarm_gpu,
    };
    use crate::render::{Gpu, Renderer, warmup::WarmRenderer};

    struct CachedGpu {
        gpu: Arc<Gpu>,
        surface_verified: bool,
    }

    static ANDROID_SHARED_GPU: Mutex<Option<CachedGpu>> = Mutex::new(None);
    static SLOT: PrewarmSlot<Arc<Gpu>, WarmRenderer> = PrewarmSlot::new();

    fn existing_gpu() -> Option<Arc<Gpu>> {
        let slot = ANDROID_SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().filter(|c| !c.gpu.is_lost()).map(|c| Arc::clone(&c.gpu))
    }

    fn take_cached_snapshot() -> Option<(Arc<Gpu>, CachedGpuOrigin)> {
        let slot = ANDROID_SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().map(|c| {
            let origin = if c.surface_verified {
                CachedGpuOrigin::SurfaceVerified { has_presented: true }
            } else {
                CachedGpuOrigin::SurfacelessPrewarm
            };
            (Arc::clone(&c.gpu), origin)
        })
    }

    fn install_or_adopt_gpu(gpu: Arc<Gpu>) -> Arc<Gpu> {
        let prev = {
            let mut slot = ANDROID_SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = slot.as_ref().filter(|c| !c.gpu.is_lost()) {
                return Arc::clone(&existing.gpu);
            }
            slot.replace(CachedGpu { gpu: Arc::clone(&gpu), surface_verified: false })
        };
        drop(prev);
        gpu
    }

    fn store_verified_gpu(gpu: &Arc<Gpu>) {
        let prev = {
            let mut slot = ANDROID_SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = slot.as_mut()
                && Arc::ptr_eq(&existing.gpu, gpu)
            {
                existing.surface_verified = true;
                return;
            }
            slot.replace(CachedGpu { gpu: Arc::clone(gpu), surface_verified: true })
        };
        drop(prev);
    }

    fn invalidate_gpu_ptr(ptr: usize) {
        let removed = {
            let mut slot = ANDROID_SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_some_and(|c| Arc::as_ptr(&c.gpu) as usize == ptr) {
                slot.take()
            } else {
                None
            }
        };
        drop(removed);
        SLOT.discard();
    }

    #[allow(unsafe_code)]
    unsafe fn run_acquire<C>(
        cached: Option<(Arc<Gpu>, CachedGpuOrigin)>,
        cached_ptr: Option<usize>,
        native_window: *mut c_void,
        transparent: bool,
        mut configure_surface: impl FnMut(&Gpu, &wgpu::Surface<'static>) -> Result<C, String>,
    ) -> Result<AcquiredAndroidSurface<Arc<Gpu>, wgpu::Surface<'static>, C>, String> {
        acquire_android_gpu_and_surface_configured(
            cached,
            &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
            |gpu| gpu.adapter.get_info().backend,
            |gpu| gpu.is_lost(),
            |gpu| {
                // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
                unsafe { crate::platform::embed::create_android_surface(&gpu.instance, native_window) }
            },
            |gpu, surface| gpu.adapter.is_surface_supported(surface),
            || {
                if let Some(ptr) = cached_ptr {
                    invalidate_gpu_ptr(ptr);
                }
            },
            Gpu::wgpu_instance_for,
            |instance, _| {
                // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
                unsafe { crate::platform::embed::create_android_surface(instance, native_window) }
            },
            |instance, surface, _| {
                let gpu = Gpu::try_with_surface(
                    instance.clone(),
                    surface,
                    wgpu::Features::empty(),
                    transparent,
                )?;
                let actual_backend = gpu.adapter.get_info().backend;
                let supported = gpu.adapter.is_surface_supported(surface);
                Ok((Arc::new(gpu), actual_backend, supported))
            },
            |gpu, surface| configure_surface(gpu, surface),
            store_verified_gpu,
        )
    }

    /// Acquires or creates the process-wide Android `Gpu`, attaches a surface for
    /// `native_window`, and runs `configure_surface` inside the backend probe so a Vulkan
    /// swapchain configuration failure (such as OOM losing the device) tears down Vulkan cleanly
    /// and falls back to GLES.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow*` outliving the returned surface.
    #[allow(unsafe_code)]
    pub(crate) unsafe fn gpu_and_surface_configured<C>(
        native_window: *mut c_void,
        transparent: bool,
        configure_surface: impl FnMut(&Gpu, &wgpu::Surface<'static>) -> Result<C, String>,
    ) -> Result<AcquiredAndroidSurface<Arc<Gpu>, wgpu::Surface<'static>, C>, String> {
        if native_window.is_null() {
            return Err("null ANativeWindow pointer".to_owned());
        }
        SLOT.wait_gpu();
        let cached = take_cached_snapshot();
        let cached_ptr = cached.as_ref().map(|(g, _)| Arc::as_ptr(g) as usize);
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
        unsafe { run_acquire(cached, cached_ptr, native_window, transparent, configure_surface) }
    }

    /// Reattaches a fresh `ANativeWindow*` onto `current_gpu`, recovering or falling back to
    /// GLES when `current_gpu` is lost or refuses swapchain configuration.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow*` outliving the returned surface.
    #[allow(unsafe_code)]
    pub(crate) unsafe fn reattach_gpu_and_surface_configured<C>(
        current_gpu: &Arc<Gpu>,
        has_presented: bool,
        native_window: *mut c_void,
        transparent: bool,
        configure_surface: impl FnMut(&Gpu, &wgpu::Surface<'static>) -> Result<C, String>,
    ) -> Result<AcquiredAndroidSurface<Arc<Gpu>, wgpu::Surface<'static>, C>, String> {
        if native_window.is_null() {
            return Err("null ANativeWindow pointer".to_owned());
        }
        let cached_ptr = Some(Arc::as_ptr(current_gpu) as usize);
        let cached = Some((
            Arc::clone(current_gpu),
            CachedGpuOrigin::SurfaceVerified { has_presented },
        ));
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
        unsafe { run_acquire(cached, cached_ptr, native_window, transparent, configure_surface) }
    }

    /// Starts the one-shot background prewarm worker for Android `embed::prewarm()`.
    pub(crate) fn start() {
        if !SLOT.begin_start() {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("rune-embed-prewarm".into())
            .spawn(move || {
                SLOT.run_worker(
                    || {
                        if let Some(gpu) = existing_gpu() {
                            return Some(gpu);
                        }
                        let gpu = select_android_prewarm_gpu(
                            &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
                            Gpu::wgpu_instance_for,
                            |instance, _| {
                                let gpu = Gpu::try_for_display(
                                    instance.clone(),
                                    wgpu::Features::empty(),
                                )?;
                                let backend = gpu.adapter.get_info().backend;
                                Ok((Arc::new(gpu), backend))
                            },
                        )?;
                        Some(install_or_adopt_gpu(gpu))
                    },
                    |gpu, format| {
                        if gpu.is_lost() {
                            return None;
                        }
                        Renderer::try_new_warm(&gpu.device, format).ok()
                    },
                );
            });
        if spawned.is_err() {
            SLOT.spawn_failed();
        }
    }

    pub(crate) fn take_renderer(
        gpu: &Arc<Gpu>,
        target_format: wgpu::TextureFormat,
    ) -> Option<Renderer> {
        SLOT.take_renderer(|warm_gpu| Arc::ptr_eq(warm_gpu, gpu), target_format, gpu.is_lost())
            .map(Renderer::from_warm)
    }
}

#[cfg(target_os = "android")]
pub(crate) use android_runtime::{
    gpu_and_surface_configured, reattach_gpu_and_surface_configured, start, take_renderer,
};
