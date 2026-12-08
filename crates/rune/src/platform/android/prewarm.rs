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

#[cfg(target_os = "android")]
mod android_runtime {
    use std::ffi::c_void;
    use std::sync::{Arc, Mutex};

    use super::{PrewarmSlot, select_android_prewarm_gpu};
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

    fn install_or_adopt_gpu(gpu: Arc<Gpu>) -> Arc<Gpu> {
        let mut slot = ANDROID_SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = slot.as_ref().filter(|c| !c.gpu.is_lost()) {
            return Arc::clone(&existing.gpu);
        }
        *slot = Some(CachedGpu { gpu: Arc::clone(&gpu), surface_verified: false });
        gpu
    }

    /// Acquires or creates the process-wide Android `Gpu` and attaches a surface for
    /// `native_window`, reusing a prewarmed surfaceless `Gpu` when it supports the surface and
    /// discarding it cleanly to re-probe with the live surface otherwise.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow*` outliving the returned surface.
    #[allow(unsafe_code)]
    pub(crate) unsafe fn gpu_and_surface(
        native_window: *mut c_void,
        transparent: bool,
    ) -> Result<(Arc<Gpu>, wgpu::Surface<'static>), String> {
        if native_window.is_null() {
            return Err("null ANativeWindow pointer".to_owned());
        }
        SLOT.wait_gpu();
        let mut slot = ANDROID_SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = slot.as_mut() {
            if !cached.surface_verified && cached.gpu.is_lost() {
                drop(slot.take());
                SLOT.discard();
            } else {
                // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
                match unsafe {
                    crate::platform::embed::create_android_surface(&cached.gpu.instance, native_window)
                } {
                    Ok(surface) if cached.gpu.adapter.is_surface_supported(&surface) => {
                        cached.surface_verified = true;
                        return Ok((Arc::clone(&cached.gpu), surface));
                    }
                    Ok(surface) => {
                        let backend = cached.gpu.adapter.get_info().backend;
                        drop(surface);
                        if cached.surface_verified {
                            return Err(format!(
                                "cached Android GPU adapter ({backend:?}) does not support ANativeWindow surface"
                            ));
                        }
                        drop(slot.take());
                        SLOT.discard();
                    }
                    Err(err) => {
                        if cached.surface_verified {
                            return Err(err);
                        }
                        drop(slot.take());
                        SLOT.discard();
                    }
                }
            }
        }
        let (gpu, surface) = crate::platform::android::surface::select_android_gpu_and_surface(
            &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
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
        )?;
        *slot = Some(CachedGpu { gpu: Arc::clone(&gpu), surface_verified: true });
        Ok((gpu, surface))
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
pub(crate) use android_runtime::{gpu_and_surface, start, take_renderer};
