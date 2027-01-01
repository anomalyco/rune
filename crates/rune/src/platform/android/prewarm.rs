//! Background GPU and default-format `Renderer` prewarm state machine for Android
//! (`platform::embed::prewarm()`).
//!
//! `App::run` and `run_windows` start [`crate::platform::embed::prewarm`] automatically inside
//! `nativeInit` (after `dirs::capture_from_view` captures Android's app directories and unless
//! skipped by `CpuFirst::Only` / `RUNE_CPU_FIRST=only` or `App::with_gpu`), and apps may still
//! call it earlier ahead of `surfaceCreated` (mirroring Apple's `embed::prewarm()`). A single
//! background worker creates a surfaceless shared `Gpu` (reusing `ANDROID_SHARED_GPU` if the UI
//! thread already created one) and builds the default `Rgba8Unorm`
//! [`WarmRenderer`](crate::render::warmup::WarmRenderer).

mod slot;
pub(crate) use slot::PrewarmSlot;

/// Default render target format on Android (`Rgba8UnormSrgb` swapchain with default
/// `srgb_blend = true` -> `Rgba8Unorm` blend target).
pub(crate) const DEFAULT_FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba8Unorm;

/// Resolves the effective [`crate::PrewarmEffects`] for an Android renderer attached to an adapter.
///
/// - Software CPU adapters (`DeviceType::Cpu`, e.g. SwiftShader) always skip speculative effect
///   prewarming (`PrewarmEffects::NONE`), matching desktop `host_prewarm_effects`.
/// - Apps that explicitly configured `App::prewarm_effects` / `WindowSpec::prewarm_effects`
///   (including explicit opt-out via `false` / `PrewarmEffects::NONE`) keep their explicit choice
///   on non-CPU adapters.
/// - On Android hardware Vulkan (`Backend::Vulkan`, non-`Cpu`) when the app did not explicitly
///   configure `prewarm_effects`, defaults to `PrewarmEffects::ALL` so primary layer effects warm
///   off-thread after Frame 1 while opt-in `PrewarmEffects::SECONDARY` pipelines (`Affine`,
///   `Mask`, `ScrollFadeBlur`) stay lazy until first use to keep steady-state memory lower.
/// - GLES fallback (`Backend::Gl`) preserves `requested` to avoid single-context EGL contention.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const fn resolve_android_prewarm_effects(
    requested: crate::PrewarmEffects,
    explicit: bool,
    backend: rune_gpu::Backend,
    device_type: rune_gpu::DeviceType,
) -> crate::PrewarmEffects {
    if matches!(device_type, rune_gpu::DeviceType::Cpu) {
        return crate::PrewarmEffects::NONE;
    }
    if explicit || !requested.is_empty() {
        return requested;
    }
    if matches!(backend, rune_gpu::Backend::Vulkan) {
        crate::PrewarmEffects::ALL
    } else {
        requested
    }
}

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

/// Union of [`crate::Compositor::features`] requested across an initial Android window slice.
pub(crate) fn specs_compositor_features(
    specs: &[crate::windows::AnyWindowSpec],
) -> rune_gpu::Features {
    specs
        .iter()
        .fold(rune_gpu::Features::empty(), |acc, spec| acc | spec.compositor_features())
}

/// Keeps `cached` when it is lost (so device-loss recovery picks the retry backend slice) or when
/// it already enables the requested features; otherwise drops `cached` and runs `discard_cached` so
/// the caller re-probes the full backend list (starting with Vulkan) with the new feature set.
#[cfg(any(target_os = "android", test))]
pub(crate) fn keep_cached_for_features<G>(
    cached: Option<(G, CachedGpuOrigin)>,
    is_lost: impl FnOnce(&G) -> bool,
    serves_features: impl FnOnce(&G) -> bool,
    discard_cached: impl FnOnce(),
) -> Option<(G, CachedGpuOrigin)> {
    let (gpu, origin) = cached?;
    if !is_lost(&gpu) && !serves_features(&gpu) {
        drop(gpu);
        discard_cached();
        None
    } else {
        Some((gpu, origin))
    }
}

/// Probes Android surfaceless GPU creation one single-backend `wgpu::Instance` at a time in
/// `backends` order (`VULKAN`, then `GL`), rejecting non-single-backend masks and adapter backend
/// mismatches.
pub(crate) fn select_android_prewarm_gpu<I, G>(
    backends: &[rune_gpu::Backends],
    mut get_instance: impl FnMut(rune_gpu::Backends) -> I,
    mut make_gpu: impl FnMut(&I, rune_gpu::Backends) -> Result<(G, rune_gpu::Backend), String>,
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

/// Attaches and configures a surface on a caller-supplied (`App::with_gpu`) GPU without touching
/// the shared prewarm cache or silently falling back to a different device/queue on failure.
#[cfg(any(target_os = "android", test))]
pub(crate) fn acquire_explicit_android_gpu_and_surface_configured<G, S, C>(
    gpu: G,
    is_lost: impl FnOnce(&G) -> bool,
    create_surface: impl FnOnce(&G) -> Result<S, String>,
    is_surface_supported: impl FnOnce(&G, &S) -> bool,
    adapter_label: impl FnOnce(&G) -> (String, rune_gpu::Backend),
    install_surface_error_policy: impl FnOnce(&G),
    configure_surface: impl FnOnce(&G, &S) -> Result<C, String>,
) -> Result<AcquiredAndroidSurface<G, S, C>, String> {
    if is_lost(&gpu) {
        return Err("the provided GPU device was lost before the window opened".to_owned());
    }
    let surface = create_surface(&gpu)
        .map_err(|e| format!("the provided GPU instance could not create a window surface: {e}"))?;
    if !is_surface_supported(&gpu, &surface) {
        let (name, backend) = adapter_label(&gpu);
        return Err(format!(
            "the provided GPU adapter ({name}, {backend:?}) cannot present to this window surface"
        ));
    }
    install_surface_error_policy(&gpu);
    let configured = configure_surface(&gpu, &surface)?;
    Ok(AcquiredAndroidSurface { gpu, surface, configured, replaced_gpu: false })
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
    backends: &[rune_gpu::Backends],
    current_backend: rune_gpu::Backend,
    device_was_already_lost: bool,
    has_presented: bool,
) -> &[rune_gpu::Backends] {
    let mask = rune_gpu::Backends::from(current_backend);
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
    backends: &[rune_gpu::Backends],
    backend_of: impl Fn(&G) -> rune_gpu::Backend,
    is_lost: impl Fn(&G) -> bool,
    mut make_surface_for_gpu: impl FnMut(&G) -> Result<S, String>,
    is_surface_supported: impl Fn(&G, &S) -> bool,
    mut discard_cached: impl FnMut(),
    get_instance: impl FnMut(rune_gpu::Backends) -> I,
    make_surface: impl FnMut(&I, rune_gpu::Backends) -> Result<S, String>,
    make_gpu: impl FnMut(&I, &S, rune_gpu::Backends) -> Result<(G, rune_gpu::Backend, bool), String>,
    mut configure_surface: impl FnMut(&G, &S) -> Result<C, String>,
    mut store_verified: impl FnMut(&G),
) -> Result<AcquiredAndroidSurface<G, S, C>, String> {
    let mut probe_backends: &[rune_gpu::Backends] = backends;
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

    fn existing_gpu(features: rune_gpu::Features) -> Option<Arc<Gpu>> {
        let slot = ANDROID_SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref()
            .filter(|c| {
                !c.gpu.is_lost()
                    && crate::render::translucency::serves_features(&c.gpu, features)
            })
            .map(|c| Arc::clone(&c.gpu))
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

    fn install_or_adopt_gpu(gpu: Arc<Gpu>, features: rune_gpu::Features) -> Arc<Gpu> {
        let prev = {
            let mut slot = ANDROID_SHARED_GPU.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = slot.as_ref().filter(|c| {
                !c.gpu.is_lost()
                    && crate::render::translucency::serves_features(&c.gpu, features)
            }) {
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
        features: rune_gpu::Features,
        mut configure_surface: impl FnMut(&Gpu, &rune_gpu::Surface<'static>) -> Result<C, String>,
    ) -> Result<AcquiredAndroidSurface<Arc<Gpu>, rune_gpu::Surface<'static>, C>, String> {
        let cached = super::keep_cached_for_features(
            cached,
            |gpu| gpu.is_lost(),
            |gpu| crate::render::translucency::serves_features(gpu, features),
            || {
                if let Some(ptr) = cached_ptr {
                    invalidate_gpu_ptr(ptr);
                }
            },
        );
        let cached_ptr = cached.as_ref().map(|(g, _)| Arc::as_ptr(g) as usize);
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
                    features,
                    transparent,
                )?;
                let actual_backend = gpu.adapter.get_info().backend;
                let supported = gpu.adapter.is_surface_supported(surface);
                Ok((Arc::new(gpu), actual_backend, supported))
            },
            |gpu, surface| {
                if rune_gpu::needs_runtime_wgsl_compiler(&gpu.device) {
                    crate::gpu::register_wgsl_compiler();
                }
                configure_surface(gpu, surface)
            },
            store_verified_gpu,
        )
    }

    /// # Safety
    /// `native_window` must be a valid `ANativeWindow*` outliving the returned surface.
    #[allow(unsafe_code)]
    unsafe fn run_acquire_explicit<C>(
        gpu: Arc<Gpu>,
        native_window: *mut c_void,
        mut configure_surface: impl FnMut(&Gpu, &rune_gpu::Surface<'static>) -> Result<C, String>,
    ) -> Result<AcquiredAndroidSurface<Arc<Gpu>, rune_gpu::Surface<'static>, C>, String> {
        super::acquire_explicit_android_gpu_and_surface_configured(
            gpu,
            |g| g.is_lost(),
            |g| {
                // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
                unsafe { crate::platform::embed::create_android_surface(&g.instance, native_window) }
            },
            |g, surface| g.adapter.is_surface_supported(surface),
            |g| {
                let info = g.adapter.get_info();
                (info.name, info.backend)
            },
            |g| g.install_surface_error_policy(),
            |g, surface| {
                if rune_gpu::needs_runtime_wgsl_compiler(&g.device) {
                    crate::gpu::register_wgsl_compiler();
                }
                configure_surface(g, surface)
            },
        )
    }

    /// Uses `initial_gpu` verbatim when supplied (via `App::with_gpu`), reporting loss or surface
    /// incompatibility without fallback; otherwise acquires or creates the process-wide Android
    /// `Gpu` (enabling whichever of `features` the adapter supports), attaches a surface for
    /// `native_window`, and runs `configure_surface` inside the backend probe so a Vulkan
    /// swapchain configuration failure tears down Vulkan cleanly and falls back to GLES.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow*` outliving the returned surface.
    #[allow(unsafe_code)]
    pub(crate) unsafe fn gpu_and_surface_configured<C>(
        native_window: *mut c_void,
        transparent: bool,
        features: rune_gpu::Features,
        initial_gpu: Option<Arc<Gpu>>,
        configure_surface: impl FnMut(&Gpu, &rune_gpu::Surface<'static>) -> Result<C, String>,
    ) -> Result<AcquiredAndroidSurface<Arc<Gpu>, rune_gpu::Surface<'static>, C>, String> {
        if native_window.is_null() {
            return Err("null ANativeWindow pointer".to_owned());
        }
        if let Some(gpu) = initial_gpu {
            // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
            return unsafe { run_acquire_explicit(gpu, native_window, configure_surface) };
        }
        SLOT.wait_gpu();
        let cached = take_cached_snapshot();
        let cached_ptr = cached.as_ref().map(|(g, _)| Arc::as_ptr(g) as usize);
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
        unsafe { run_acquire(cached, cached_ptr, native_window, transparent, features, configure_surface) }
    }

    /// Reattaches a fresh `ANativeWindow*` onto `current_gpu`. When `explicit_gpu` is `true`
    /// (from `App::with_gpu`), never replaces `current_gpu` and reports loss or incompatibility
    /// directly; otherwise recreates/recovers when `current_gpu` lacks `features`, is lost, or
    /// refuses swapchain configuration.
    ///
    /// # Safety
    /// `native_window` must be a valid `ANativeWindow*` outliving the returned surface.
    #[allow(unsafe_code)]
    pub(crate) unsafe fn reattach_gpu_and_surface_configured<C>(
        current_gpu: &Arc<Gpu>,
        explicit_gpu: bool,
        has_presented: bool,
        native_window: *mut c_void,
        transparent: bool,
        features: rune_gpu::Features,
        configure_surface: impl FnMut(&Gpu, &rune_gpu::Surface<'static>) -> Result<C, String>,
    ) -> Result<AcquiredAndroidSurface<Arc<Gpu>, rune_gpu::Surface<'static>, C>, String> {
        if native_window.is_null() {
            return Err("null ANativeWindow pointer".to_owned());
        }
        if explicit_gpu {
            // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
            return unsafe {
                run_acquire_explicit(Arc::clone(current_gpu), native_window, configure_surface)
            };
        }
        let cached_ptr = Some(Arc::as_ptr(current_gpu) as usize);
        let cached = Some((
            Arc::clone(current_gpu),
            CachedGpuOrigin::SurfaceVerified { has_presented },
        ));
        // SAFETY: caller guarantees `native_window` is a valid `ANativeWindow*`.
        unsafe { run_acquire(cached, cached_ptr, native_window, transparent, features, configure_surface) }
    }

    /// Starts the one-shot background prewarm worker for Android `embed::prewarm()`.
    pub(crate) fn start() {
        start_with_features(rune_gpu::Features::empty());
    }

    /// Starts the one-shot background prewarm worker requesting `features` on the prewarmed GPU.
    pub(crate) fn start_with_features(features: rune_gpu::Features) {
        if !SLOT.begin_start() {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("rune-embed-prewarm".into())
            .spawn(move || {
                SLOT.run_worker(
                    || {
                        if let Some(gpu) = existing_gpu(features) {
                            return Some(gpu);
                        }
                        let gpu = select_android_prewarm_gpu(
                            &crate::gpu::backend::ANDROID_SURFACE_BACKENDS,
                            Gpu::wgpu_instance_for,
                            |instance, _| {
                                let gpu = Gpu::try_for_display(
                                    instance.clone(),
                                    features,
                                )?;
                                let backend = gpu.adapter.get_info().backend;
                                Ok((Arc::new(gpu), backend))
                            },
                        )?;
                        Some(install_or_adopt_gpu(gpu, features))
                    },
                    |gpu, format| {
                        if gpu.is_lost() {
                            return None;
                        }
                        if rune_gpu::needs_runtime_wgsl_compiler(&gpu.device) {
                            crate::gpu::register_wgsl_compiler();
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
        target_format: rune_gpu::TextureFormat,
    ) -> Option<Renderer> {
        SLOT.take_renderer(|warm_gpu| Arc::ptr_eq(warm_gpu, gpu), target_format, gpu.is_lost())
            .map(Renderer::from_warm)
    }

    pub(crate) fn invalidate_gpu(gpu: &Arc<Gpu>) {
        invalidate_gpu_ptr(Arc::as_ptr(gpu) as usize);
    }
}

#[cfg(target_os = "android")]
pub(crate) use android_runtime::{
    gpu_and_surface_configured, invalidate_gpu, reattach_gpu_and_surface_configured, start,
    start_with_features, take_renderer,
};
