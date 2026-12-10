//! Startup GPU prewarm and process-wide policy setters (`prewarm_gpu`,
//! `set_gpu_experimental_features`, `set_gpu_memory_policy`, `set_gpu_limits`,
//! `set_gpu_power_preference`, `set_pipeline_cache`).

use super::super::prewarm;

/// Starts the GPU device and Rune's render pipeline on a thread, so they're ready when the first
/// window opens instead of being made after AppKit starts, which is most of a first launch after
/// an install or update (when Metal compiles the shaders). Call it first thing in `main`; Rune's
/// run functions call it too, but only once they start the event loop.
///
/// A window or overlay opened at launch picks the result up, waiting for the thread if it's still working;
/// if none opens, it's dropped. Calling again does nothing. Only on macOS, where any Metal adapter
/// presents to any window; elsewhere the window's surface decides the adapter, and this does
/// nothing.
///
/// It starts on the backend the app draws with when nothing chose one: Rune's native Metal
/// backend with the `metal-backend` feature (on by default), wgpu without it. An app that opts
/// out with `GpuBackend::Wgpu` should call `prewarm_gpu_on(GpuBackend::Wgpu)` instead, so the
/// thread starts on wgpu rather than on the native backend and starting over.
pub fn prewarm_gpu() {
    prewarm::start();
}

/// Chooses `backend` (as `App::gpu_backend` does), then starts `prewarm_gpu`'s thread on it, so an
/// app that picks a backend other than the default never prewarms on the default and restarts.
/// `App::gpu_backend` with the same backend afterwards changes nothing. On iOS it only chooses: call
/// it before the first `embed::LayerHost` (and `embed::prewarm`). Elsewhere, or without
/// `metal-backend`, it is `prewarm_gpu`.
pub fn prewarm_gpu_on(backend: crate::GpuBackend) {
    choose_then_start(backend, choose_gpu_backend, prewarm::start);
}

/// `choose` before `start`: a thread started first would run on the old backend.
pub(in crate::render) fn choose_then_start(
    backend: crate::GpuBackend,
    choose: impl FnOnce(crate::GpuBackend),
    start: impl FnOnce(),
) {
    choose(backend);
    start();
}

/// Makes GPUs from now on with `backend`, process-wide, and restarts a `prewarm_gpu` thread
/// running on the old backend.
pub(crate) fn choose_gpu_backend(backend: crate::GpuBackend) {
    let changed = crate::gpu::backend::choose(backend);
    #[cfg(all(target_os = "macos", feature = "metal-backend"))]
    if changed {
        prewarm::restart();
    }
    #[cfg(not(all(target_os = "macos", feature = "metal-backend")))]
    let _ = changed;
}

/// Sets the startup GPU suballocation policy for wgpu devices created from now on, process-wide.
///
/// Call this before [`prewarm_gpu`], [`crate::warm_gpu`], [`crate::warm_gpu_cache`], or
/// [`crate::App::run`] (or use [`crate::App::gpu_memory_policy`]). When the effective policy
/// changes while a prewarmed or parked GPU is already in flight or waiting, that cached device
/// is restarted (macOS) or discarded (Windows/Linux) so the next window or overlay creates its
/// device under the new policy.
///
/// Honored by wgpu's D3D12 (Windows) and Vulkan (Linux) suballocators; ignored by Rune's native
/// Metal backend, wgpu's Metal backend, and browser backends (WebGPU and WebGL2). Does not
/// affect devices that are already live. In [`crate::GpuMemoryPolicy::Manual`], `block_size`
/// bounds suballocator block sizes rather than resource sizes: larger textures and buffers
/// still succeed via dedicated allocations.
///
/// # Example
///
/// ```no_run
/// rune::set_gpu_memory_policy(rune::GpuMemoryPolicy::Manual {
///     block_size: (4 * 1024 * 1024)..(4 * 1024 * 1024),
/// });
/// ```
pub fn set_gpu_memory_policy(policy: crate::GpuMemoryPolicy) {
    apply_gpu_memory_policy(policy, crate::gpu::memory::choose, invalidate_prewarm_for_policy);
}

/// Updates the policy before invalidating any prewarmed or parked GPU so a restarted thread
/// always reads the new policy.
pub(in crate::render) fn apply_gpu_memory_policy(
    policy: crate::GpuMemoryPolicy,
    choose: impl FnOnce(crate::GpuMemoryPolicy) -> bool,
    invalidate: impl FnOnce(),
) {
    if choose(policy) {
        invalidate();
    }
}

/// Customizes the `wgpu::Limits` requested for GPU devices created from now on, process-wide.
///
/// `modify(adapter, limits)` receives the adapter's limits and a mutable copy of Rune's baseline
/// limits. Results are clamped to `[runes_own, adapter]` and feature-gated limits (such as
/// `max_immediate_size`) remain disabled unless their feature is enabled, so raising limits
/// cannot fail device creation or drop Rune's own minimums. Call before [`prewarm_gpu`],
/// [`crate::warm_gpu`], [`crate::warm_gpu_cache`], or [`crate::App::run`] (or use
/// [`crate::App::gpu_limits`]); any prewarmed or parked GPU is restarted (macOS) or discarded
/// (Windows/Linux). Live devices keep their existing limits; devices recreated after loss use
/// the new modifier.
///
/// ```no_run
/// rune::set_gpu_limits(|adapter, limits| {
///     limits.max_texture_array_layers = adapter.max_texture_array_layers;
/// });
/// ```
pub fn set_gpu_limits(modify: impl Fn(&wgpu::Limits, &mut wgpu::Limits) + Send + Sync + 'static) {
    apply_gpu_limits(modify, crate::gpu::limits::set, invalidate_prewarm_for_policy);
}

/// Installs the modifier before invalidating any prewarmed or parked GPU so a restarted thread
/// always reads the new modifier.
pub(in crate::render) fn apply_gpu_limits<F>(
    modify: F,
    install: impl FnOnce(F),
    invalidate: impl FnOnce(),
) {
    install(modify);
    invalidate();
}

/// Sets the preferred GPU power class (`wgpu::PowerPreference`) for adapters chosen from now on,
/// process-wide.
///
/// Call this before [`prewarm_gpu`], [`crate::warm_gpu`], [`crate::warm_gpu_cache`], or
/// [`crate::App::run`] (or use [`crate::App::gpu_power_preference`]). When the preference
/// changes while a prewarmed or parked GPU is already in flight or waiting, that cached device
/// is restarted (macOS) or discarded (Windows/Linux) so the next window or overlay picks its
/// adapter under the new preference.
///
/// On native targets, an explicit preference (`HighPerformance` or `LowPower`) applies after
/// `WGPU_ADAPTER_NAME` and `WGPU_POWER_PREF` (so users can still override it via environment
/// variables) and before the Wayland compositor's device, the primary display's GPU, and the
/// default `LowPower` fallback. Unlike `WGPU_ADAPTER_NAME` and `WGPU_POWER_PREF`, a translucent
/// window may still move to a GPU that composites alpha and automatic fallback stays enabled.
/// Passing [`wgpu::PowerPreference::None`] restores Rune's default automatic selection (leaving
/// the choice to the browser on the web). Live devices keep their existing adapter; devices
/// recreated after loss follow the active preference.
///
/// # Example
///
/// ```no_run
/// rune::set_gpu_power_preference(rune::wgpu::PowerPreference::HighPerformance);
/// ```
pub fn set_gpu_power_preference(preference: wgpu::PowerPreference) {
    apply_gpu_power_preference(
        preference,
        crate::gpu::power::choose,
        invalidate_prewarm_for_policy,
    );
}

/// Updates the power preference before invalidating any prewarmed or parked GPU so a restarted
/// thread always reads the new preference.
pub(in crate::render) fn apply_gpu_power_preference(
    preference: wgpu::PowerPreference,
    choose: impl FnOnce(wgpu::PowerPreference) -> bool,
    invalidate: impl FnOnce(),
) {
    if choose(preference) {
        invalidate();
    }
}

fn invalidate_prewarm_for_policy() {
    #[cfg(target_os = "macos")]
    prewarm::restart();
    #[cfg(not(target_os = "macos"))]
    prewarm::discard();
}

/// Drops what `prewarm_gpu` made if no window took it.
pub(crate) fn discard_prewarm() {
    #[cfg(not(test))]
    prewarm::discard();
}

/// Non-blocking early cancellation called when the event loop starts exiting so in-flight GPU
/// warm-up skips follow-up shader/frame/done work while windows tear down.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn cancel_prewarm() {
    prewarm::cancel();
}

/// Cancels any in-flight GPU warm-up and waits up to `SHUTDOWN_TIMEOUT` for its worker
/// threads to exit before process teardown.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn shutdown_prewarm() -> super::super::warm_machine::ShutdownOutcome {
    prewarm::shutdown(super::super::warm_machine::SHUTDOWN_TIMEOUT)
}

/// Opts in (or back out) of forwarding wgpu's experimental features (`EXPERIMENTAL_*` flags in
/// [`wgpu::Features::all_experimental_mask`], such as `EXPERIMENTAL_RAY_QUERY` and
/// `EXPERIMENTAL_MESH_SHADER`) when creating GPU devices from now on, process-wide.
///
/// Defaults to [`wgpu::ExperimentalFeatures::disabled`]: without opting in, experimental bits
/// returned from [`crate::Compositor::features`] (or passed to [`crate::render::Gpu::try_with_features`])
/// are stripped from `required_features` so device creation still succeeds without them.
/// Enabling requires passing a token created via `unsafe { wgpu::ExperimentalFeatures::enabled() }`,
/// acknowledging wgpu's experimental feature safety contract (potential UB-containing bugs in
/// experimental APIs). Even when enabled, an experimental feature is only requested when both the
/// compositor asks for it and the adapter advertises it; pair with [`set_gpu_limits`] to raise
/// feature-gated limits (such as `max_blas_primitive_count`).
///
/// Call before [`prewarm_gpu`], [`crate::warm_gpu`], [`crate::warm_gpu_cache`], or
/// [`crate::App::run`] (or use [`crate::App::gpu_experimental_features`]). Changing the enabled
/// state restarts (macOS) or discards (Windows/Linux) any prewarmed or parked GPU; live devices
/// keep their existing features, while devices recreated after loss follow the active token.
///
/// # Example
///
/// ```no_run
/// // SAFETY: Caller accepts wgpu's experimental feature safety contract.
/// rune::set_gpu_experimental_features(unsafe { rune::wgpu::ExperimentalFeatures::enabled() });
/// ```
pub fn set_gpu_experimental_features(features: wgpu::ExperimentalFeatures) {
    apply_gpu_experimental_features(
        features,
        crate::gpu::experimental::choose,
        invalidate_prewarm_for_policy,
    );
}

/// Updates the experimental feature token before invalidating any prewarmed or parked GPU so a
/// restarted thread always reads the new setting.
pub(in crate::render) fn apply_gpu_experimental_features(
    features: wgpu::ExperimentalFeatures,
    choose: impl FnOnce(wgpu::ExperimentalFeatures) -> bool,
    invalidate: impl FnOnce(),
) {
    if choose(features) {
        invalidate();
    }
}

fn invalidate_prewarm_for_pipeline_cache() {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    {
        use super::super::pipelines::vulkan_cache::{EnvOverride, parse_env_override};
        static OVERRIDE: std::sync::OnceLock<EnvOverride> = std::sync::OnceLock::new();
        let env_override = *OVERRIDE.get_or_init(|| {
            parse_env_override(rune_core::env::var("RUNE_PIPELINE_CACHE").as_deref())
        });
        if env_override == EnvOverride::Default {
            invalidate_prewarm_for_policy();
        }
    }
}

/// Enables or opts out of Rune's persistent on-disk Vulkan `wgpu::PipelineCache` for devices
/// created from now on, process-wide.
///
/// Defaults to `true`. On Android and Linux Mesa (RADV/ANV/NVK) and llvmpipe, Rune persists
/// compiled Vulkan pipelines in `vk-*.bin`, drops the `wgpu::PipelineCache` handle after
/// flushing on idle rest (`give_back()`) or park (`clear_for_park()`), and reopens it lazily if
/// another pipeline compiles later. On Linux proprietary NVIDIA (`vendor == 0x10DE`, non-NVK/Mesa),
/// Rune automatically skips opening a `wgpu::PipelineCache` by default because NVIDIA's own shader
/// disk cache already matches warm-start latency without pinning `~12.4 MiB` of resident compiler
/// memory (unless `__GL_SHADER_DISK_CACHE=0` or `RUNE_PIPELINE_CACHE=on`).
///
/// Call with `false` before [`prewarm_gpu`], [`crate::warm_gpu`], [`crate::warm_gpu_cache`],
/// or [`crate::App::run`] (or use [`crate::App::pipeline_cache`]) to disable persistent Vulkan
/// pipeline caching process-wide. Explicit `RUNE_PIPELINE_CACHE=on` / `RUNE_PIPELINE_CACHE=off`
/// overrides this setting. On Android and Linux (when not overridden by `RUNE_PIPELINE_CACHE`),
/// changing the flag discards any prewarmed or parked GPU built under the previous setting; live
/// devices keep their current cache state. Ignored on macOS, Windows, non-Vulkan backends, and
/// the web.
///
/// # Example
///
/// ```no_run
/// rune::set_pipeline_cache(false);
/// ```
pub fn set_pipeline_cache(enabled: bool) {
    apply_pipeline_cache(enabled, rune_render::choose_pipeline_cache, invalidate_prewarm_for_pipeline_cache);
}

/// Updates the pipeline cache flag before invalidating any prewarmed or parked GPU so a
/// recreated device always reads the new setting.
pub(in crate::render) fn apply_pipeline_cache(
    enabled: bool,
    choose: impl FnOnce(bool) -> bool,
    invalidate: impl FnOnce(),
) {
    if choose(enabled) {
        invalidate();
    }
}

/// Re-opens a cleanly drained warm-up slot when a new event loop starts in the same process.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn reopen_prewarm() {
    prewarm::reopen();
}

/// Process-wide cache of native `wgpu::Instance`s keyed by `(backends, display_gen)` and whether
/// the instance is a Linux direct-driver Vulkan instance.
#[cfg(not(target_arch = "wasm32"))]
static MADE_INSTANCES: std::sync::Mutex<Vec<((wgpu::Backends, u64), bool, wgpu::Instance)>> =
    std::sync::Mutex::new(Vec::new());

/// Active Linux `winit` display handle (Wayland or X11) registered for the lifetime of an
/// `EventLoop::run_app` call so `wgpu`'s GLES/EGL backend binds to the windowing display rather
/// than falling back to `EGL_MESA_platform_surfaceless`.
#[cfg(target_os = "linux")]
static LINUX_DISPLAY: std::sync::Mutex<(u64, Option<winit::event_loop::OwnedDisplayHandle>)> =
    std::sync::Mutex::new((0, None));

/// Registers or clears the active Linux windowing display handle for GLES/EGL instance creation,
/// evicting any display-bound cached `wgpu::Instance`s so handles are never retained past exit.
#[cfg(target_os = "linux")]
pub(crate) fn set_linux_display_handle(handle: Option<winit::event_loop::OwnedDisplayHandle>) {
    {
        let mut slot = LINUX_DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
        let next = slot.0.wrapping_add(1);
        slot.0 = if next == 0 { 1 } else { next };
        slot.1 = handle;
    }
    let mut made = MADE_INSTANCES.lock().unwrap_or_else(|e| e.into_inner());
    made.retain(|((_, display_gen), _, _)| *display_gen == 0);
}

#[cfg(target_os = "linux")]
fn linux_display_handle() -> Option<winit::event_loop::OwnedDisplayHandle> {
    LINUX_DISPLAY.lock().unwrap_or_else(|e| e.into_inner()).1.clone()
}

/// Active Linux display-handle generation (`0` before `EventLoop::run_app` registers a Wayland/X11
/// display handle, or during headless work).
#[cfg(target_os = "linux")]
pub(super) fn linux_display_gen() -> u64 {
    let slot = LINUX_DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    if slot.1.is_some() { slot.0 } else { 0 }
}

/// Whether `instance` is one of Rune's cached Linux `Backends::VULKAN`-only instances (excluding
/// caller-supplied/empty test instances and already-switched `Backends::GL` instances).
#[cfg(target_os = "linux")]
pub(super) fn is_cached_vulkan_instance(instance: &wgpu::Instance) -> bool {
    MADE_INSTANCES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|((backends, _), _, cached)| *backends == wgpu::Backends::VULKAN && cached == instance)
}

/// Whether pre-window GL warm-up must be deferred on Linux because no windowing display handle has
/// been registered yet (`display_gen == 0`), avoiding a surfaceless EGL GL device before
/// `EventLoop::run_app` registers its Wayland/X11 display handle.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) const fn defer_linux_gl_warmup(backends: wgpu::Backends, display_gen: u64) -> bool {
    backends.contains(wgpu::Backends::GL) && display_gen == 0
}

/// Whether lazy Linux GL fallback may probe a `Backends::GL` instance: headless work
/// (`!presented`) may use surfaceless EGL, whereas display-bound warm-up (`presented`) waits
/// until `EventLoop::run_app` registers the display handle (`display_gen != 0`).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) const fn allow_linux_lazy_gl_for_display(presented: bool, display_gen: u64) -> bool {
    !presented || display_gen != 0
}

/// Builds the base `wgpu::InstanceDescriptor`, attaching the active Linux display handle when
/// `backends` includes `Backends::GL` so Wayland and X11 EGL surfaces configure cleanly.
pub(super) fn base_instance_descriptor(backends: wgpu::Backends) -> wgpu::InstanceDescriptor {
    #[cfg(target_os = "linux")]
    if backends.contains(wgpu::Backends::GL)
        && let Some(display) = linux_display_handle()
    {
        return wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = backends;
    wgpu::InstanceDescriptor::new_without_display_handle()
}

/// Looks up or creates a cached native `wgpu::Instance`, scoping Linux GL-capable instances to
/// the active display handle generation so Vulkan-only and lazy GL instances never collide,
/// windowed apps bind to Wayland/X11 EGL, and headless work uses surfaceless EGL.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn cached_wgpu_instance(
    backends: wgpu::Backends,
    unlimited_vulkan: bool,
    create: impl FnOnce() -> (wgpu::Instance, bool),
) -> wgpu::Instance {
    #[cfg(target_os = "linux")]
    let display_gen = if backends.contains(wgpu::Backends::GL) { linux_display_gen() } else { 0 };
    #[cfg(not(target_os = "linux"))]
    let display_gen = 0u64;
    let mut made = MADE_INSTANCES.lock().unwrap_or_else(|e| e.into_inner());
    crate::gpu::health::cached_instance(
        &mut made,
        (backends, display_gen),
        unlimited_vulkan,
        crate::gpu::health::instance_is_current,
        create,
    )
}

impl super::Gpu {
    /// Whether pre-window `warm_gpu` on Linux should defer until `EventLoop::run_app` registers
    /// the windowing display handle (avoids creating a surfaceless EGL GL device).
    #[cfg(target_os = "linux")]
    pub(crate) fn defer_linux_gl_warmup() -> bool {
        defer_linux_gl_warmup(Self::active_backends(), linux_display_gen())
    }

    /// Whether pre-display warm-up on Linux deferred lazy GL fallback because no windowing
    /// display handle is registered yet (`display_gen == 0`).
    #[cfg(target_os = "linux")]
    pub(crate) fn linux_pre_display_gl_deferred() -> bool {
        linux_display_gen() == 0 && crate::gpu::backend::linux_lazy_gl_enabled()
    }

    /// Whether a pre-display warmed software Vulkan device (`lavapipe`) should be deferred until
    /// `EventLoop::run_app` registers the display handle so hardware GL/GLES is not preempted.
    #[cfg(target_os = "linux")]
    pub(crate) fn defer_linux_software_warmup(gpu: &super::Gpu) -> bool {
        Self::linux_pre_display_gl_deferred()
            && crate::gpu::fallback::is_software_adapter(&gpu.adapter.get_info())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn is_cached_vulkan_instance(instance: &wgpu::Instance) -> bool {
        is_cached_vulkan_instance(instance)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn allow_linux_gl_for_pick(instance: &wgpu::Instance, presented: bool) -> bool {
        crate::gpu::backend::linux_lazy_gl_enabled()
            && is_cached_vulkan_instance(instance)
            && allow_linux_lazy_gl_for_display(presented, linux_display_gen())
    }

    /// Runs `pick_quiet` on `instance`, lazily probing a cached `Backends::GL` instance on Linux
    /// only when no usable hardware Vulkan adapter is found (never loading `libEGL` on healthy
    /// Vulkan machines, and skipping GL during pre-display warm-up when `display_gen == 0`).
    /// Caller must hold `GPU_INIT`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn pick_quiet_with_linux_gl_locked(
        instance: &mut wgpu::Instance,
        surface: Option<&wgpu::Surface<'_>>,
        presented: bool,
    ) -> Result<crate::gpu::pick::Pick, String> {
        let primary = crate::gpu::pick::pick_quiet(instance, surface, presented);
        #[cfg(target_os = "linux")]
        {
            let allow_gl = surface.is_none() && Self::allow_linux_gl_for_pick(instance, presented);
            let mut gl_inst = None;
            let choice = crate::gpu::fallback::pick_with_lazy_gl(
                primary,
                allow_gl,
                |p| p.policy() == crate::gpu::fallback::Policy::Pinned,
                |p| crate::gpu::fallback::is_software_adapter(&p.adapter.get_info()),
                || {
                    let gl = Self::wgpu_instance_on(wgpu::Backends::GL, false);
                    let picked = crate::gpu::pick::pick_quiet(&gl, None, presented)?;
                    gl_inst = Some(gl);
                    Ok(picked)
                },
            )?;
            return Ok(match choice {
                crate::gpu::fallback::LazyGlChoice::Primary(pick) => pick,
                crate::gpu::fallback::LazyGlChoice::Gl(pick) => {
                    *instance = gl_inst.expect("lazy GL pick must record its instance");
                    pick
                }
            });
        }
        #[cfg(not(target_os = "linux"))]
        primary
    }

    /// Lazily switches `instance` to `Backends::GL` after all Vulkan adapters failed device
    /// creation in `try_picked_once_locked`. Caller must hold `GPU_INIT`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn try_linux_gl_fallback_locked(
        instance: &mut wgpu::Instance,
        tried_gl: &mut bool,
        tried: &mut Vec<crate::gpu::fallback::Candidate>,
        allow_fallback: bool,
        presented: bool,
    ) -> bool {
        #[cfg(target_os = "linux")]
        {
            if !allow_fallback || *tried_gl || !Self::allow_linux_gl_for_pick(instance, presented) {
                return false;
            }
            *tried_gl = true;
            tried.clear();
            *instance = Self::wgpu_instance_on(wgpu::Backends::GL, false);
            true
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (instance, tried_gl, tried, allow_fallback, presented);
            false
        }
    }

    /// Returns a lazy `Backends::GL` `SwitchBackend` fallback for `surface_setup::instance_fallback`
    /// on Linux once Vulkan adapters on an unlimited instance fail.
    #[cfg(target_os = "linux")]
    pub(in crate::render) fn linux_gl_instance_fallback(
        can_switch_gl: bool,
        allow_widen: bool,
        kind: crate::gpu::fallback::Failure,
    ) -> Option<super::super::surface_setup::InstanceFallback> {
        use crate::gpu::fallback::Failure;
        if can_switch_gl
            && allow_widen
            && matches!(
                kind,
                Failure::DeviceCreate
                    | Failure::SurfaceUnsupported
                    | Failure::SurfaceRefused
                    | Failure::ShaderRejected
            )
        {
            Some(super::super::surface_setup::InstanceFallback::SwitchBackend(
                Self::wgpu_instance_for(wgpu::Backends::GL),
            ))
        } else {
            None
        }
    }

    /// Picks the initial adapter for `try_setup_on_with_fallback`. On Linux, keeps the default
    /// `Backends::VULKAN`-only probe untouched whenever a usable hardware Vulkan adapter exists
    /// (zero `libEGL` init), and lazily creates a `Backends::GL` instance only when no hardware
    /// Vulkan adapter is found (recreating a window surface on GL only if GL has a better adapter).
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::render) fn pick_first_adapter_for_setup<S>(
        instance: &mut wgpu::Instance,
        surface: &mut Option<S>,
        tried_linux_gl: &mut bool,
        policy_override: Option<crate::gpu::fallback::Policy>,
        translucent: bool,
        make_surface: &mut impl FnMut(&wgpu::Instance) -> Result<S, String>,
        surface_ref: impl Fn(&S) -> Option<&wgpu::Surface<'_>>,
    ) -> Result<(wgpu::Adapter, crate::gpu::fallback::Policy, Option<String>), super::super::SurfaceSetupError> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (tried_linux_gl, make_surface);
            let surf = surface.as_ref().and_then(&surface_ref);
            Self::pick_first_adapter(instance, surf, policy_override, translucent)
        }
        #[cfg(target_os = "linux")]
        {
            use crate::gpu::fallback::{self, Failure, LazyGlChoice, Policy};
            let surf = surface.as_ref().and_then(&surface_ref);
            let allow_gl = !*tried_linux_gl
                && crate::gpu::backend::linux_lazy_gl_enabled()
                && is_cached_vulkan_instance(instance)
                && !Self::is_direct_driver_instance(instance);
            if !allow_gl {
                return Self::pick_first_adapter(instance, surf, policy_override, translucent);
            }
            let has_surface = surf.is_some();
            let primary = Self::pick_first_adapter_quiet(instance, surf, policy_override, translucent);
            let pinned_by_env = Self::env_fallback_policy() == Policy::Pinned;
            let vk_had_adapter = primary.is_ok();
            let mut switched: Option<(wgpu::Instance, Option<S>)> = None;
            let mut restore_err: Option<super::super::SurfaceSetupError> = None;
            let choice = fallback::pick_with_lazy_gl(
                primary,
                true,
                |_| pinned_by_env,
                |(adapter, _, _)| fallback::is_software_adapter(&adapter.get_info()),
                || {
                    *tried_linux_gl = true;
                    let gl = Self::wgpu_instance_for(wgpu::Backends::GL);
                    let gl_adapters = Self::enumerate_adapters_serialized(&gl);
                    let worth_trying = if vk_had_adapter {
                        gl_adapters.iter().any(|a| !fallback::is_software_adapter(&a.get_info()))
                    } else {
                        !gl_adapters.is_empty()
                    };
                    if !worth_trying {
                        return Err(super::super::SurfaceSetupError {
                            kind: Failure::DeviceCreate,
                            message: "no better GL adapter".into(),
                        });
                    }
                    if !has_surface {
                        let picked = Self::pick_first_adapter_quiet(&gl, None, policy_override, translucent)?;
                        switched = Some((gl, None));
                        return Ok(picked);
                    }
                    drop(surface.take());
                    let gl_surface = match make_surface(&gl) {
                        Ok(s) => s,
                        Err(message) => {
                            if vk_had_adapter
                                && let Err(msg) = make_surface(instance).map(|s| *surface = Some(s))
                            {
                                restore_err = Some(super::super::SurfaceSetupError {
                                    kind: Failure::SurfaceCreate,
                                    message: msg,
                                });
                            }
                            return Err(super::super::SurfaceSetupError {
                                kind: Failure::SurfaceCreate,
                                message,
                            });
                        }
                    };
                    match Self::pick_first_adapter_quiet(&gl, surface_ref(&gl_surface), policy_override, translucent) {
                        Ok(picked) if !vk_had_adapter || !fallback::is_software_adapter(&picked.0.get_info()) => {
                            switched = Some((gl, Some(gl_surface)));
                            Ok(picked)
                        }
                        res => {
                            drop(gl_surface);
                            if vk_had_adapter
                                && let Err(msg) = make_surface(instance).map(|s| *surface = Some(s))
                            {
                                restore_err = Some(super::super::SurfaceSetupError {
                                    kind: Failure::SurfaceCreate,
                                    message: msg,
                                });
                            }
                            Err(res.err().unwrap_or_else(|| super::super::SurfaceSetupError {
                                kind: Failure::DeviceCreate,
                                message: "no hardware GL adapter for surface".into(),
                            }))
                        }
                    }
                },
            );
            if let Some(err) = restore_err {
                return Err(err);
            }
            match choice {
                Ok(LazyGlChoice::Primary(picked)) => Ok(picked),
                Ok(LazyGlChoice::Gl(picked)) => {
                    let (gl, gl_surface) = switched.expect("lazy GL pick must record its instance");
                    *instance = gl;
                    if let Some(s) = gl_surface {
                        *surface = Some(s);
                    }
                    Ok(picked)
                }
                Err(err) => {
                    crate::gpu::pick::report_failure(&err.message);
                    Err(err)
                }
            }
        }
    }

    /// Why this adapter requires whole-frame rendering and presentation (skipping partial-damage
    /// redraws and DX12 `Present1` `pDirtyRects`), or `None` when partial presentation is safe.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn whole_frames_reason(&self) -> Option<&'static str> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.whole_frames_reason
        }
        #[cfg(target_arch = "wasm32")]
        {
            None
        }
    }

    /// Whether this adapter forces whole-frame rendering and presentation.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn forces_whole_frames(&self) -> bool {
        self.whole_frames_reason().is_some()
    }

    /// Cached DX12 `wgpu::Instance` configured with `Dx12SwapchainKind::DxgiFromHwnd`, used on
    /// Windows when automatic `Cpu -> Gpu` handover (or opaque `Software` reattach) lands on WARP.
    #[cfg(target_os = "windows")]
    pub(crate) fn wgpu_dx12_hwnd_instance() -> wgpu::Instance {
        let _serial = super::GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
        static MADE: std::sync::Mutex<Vec<(wgpu::Backends, bool, wgpu::Instance)>> =
            std::sync::Mutex::new(Vec::new());
        let backends = Self::default_backends();
        let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
        crate::gpu::health::cached_instance(
            &mut made,
            backends,
            false,
            crate::gpu::health::instance_is_current,
            || {
                let mut desc = Self::instance_descriptor(backends, false);
                desc.backend_options.dx12.presentation_system =
                    wgpu::Dx12SwapchainKind::DxgiFromHwnd;
                (wgpu::Instance::new(desc), false)
            },
        )
    }

    /// Whether `self.instance` borrows the same DX12 `IDXGIFactory4` instance as `other`.
    #[cfg(target_os = "windows")]
    #[allow(unsafe_code)]
    pub(crate) fn shares_dx12_instance(&self, other: &wgpu::Instance) -> bool {
        use windows::core::Interface;
        // SAFETY: borrows wgpu's DX12 HAL instance only to read its `IDXGIFactory4` pointer.
        let a = unsafe { self.instance.as_hal::<wgpu::hal::api::Dx12>() }.map(|hal| {
            // SAFETY: `hal` is a live DX12 instance borrowed for the duration of this closure.
            unsafe { hal.raw_factory4() }.as_raw()
        });
        // SAFETY: borrows `other`'s DX12 HAL instance only to read its `IDXGIFactory4` pointer.
        let b = unsafe { other.as_hal::<wgpu::hal::api::Dx12>() }.map(|hal| {
            // SAFETY: `hal` is a live DX12 instance borrowed for the duration of this closure.
            unsafe { hal.raw_factory4() }.as_raw()
        });
        matches!((a, b), (Some(pa), Some(pb)) if pa == pb)
    }
}

/// With `alloc-sites` (a measuring build), every heap dump also lists what the device holds by kind
/// (`textures <count> <bytes>`, `buffers <count> <bytes>`, views, bind groups, pipelines, command
/// encoders, shader modules, memory allocations) and its suballocator's allocations by label.
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
pub(super) fn report_gpu_allocations(device: wgpu::Device) {
    procwatch::alloc::sites::contribute("gpu", move || {
        // What the device holds, by kind (wgpu's counters: committed resources count here too).
        let c = device.get_internal_counters().hal;
        let mut out = format!(
            "textures {} {}\nbuffers {} {}\nviews {}\nbind_groups {}\npipelines {}\nencoders {}\nshader_modules {}\nallocations {}\n",
            c.textures.read(),
            c.texture_memory.read(),
            c.buffers.read(),
            c.buffer_memory.read(),
            c.texture_views.read(),
            c.bind_groups.read(),
            c.render_pipelines.read(),
            c.command_encoders.read(),
            c.shader_modules.read(),
            c.memory_allocations.read()
        );
        if let Some(r) = device.generate_allocator_report() {
            use std::fmt::Write as _;
            // Formats straight into `out`: no temporary `String` per allocation line.
            writeln!(
                out,
                "gpu {} {} {}",
                r.total_allocated_bytes,
                r.total_reserved_bytes,
                r.blocks.len()
            )
            .ok();
            for a in &r.allocations {
                writeln!(out, "alloc {} {}", a.size, a.name).ok();
            }
        }
        out
    });
}

#[cfg(test)]
#[path = "experimental_tests.rs"]
mod experimental_tests;

#[cfg(test)]
mod linux_gl_policy_tests {
    use super::{allow_linux_lazy_gl_for_display, defer_linux_gl_warmup};

    #[test]
    fn linux_gl_warmup_and_lazy_probe_defer_until_display_handle_is_registered() {
        assert!(defer_linux_gl_warmup(wgpu::Backends::GL, 0));
        assert!(!defer_linux_gl_warmup(wgpu::Backends::GL, 1));
        assert!(!defer_linux_gl_warmup(wgpu::Backends::VULKAN, 0));
        assert!(!defer_linux_gl_warmup(wgpu::Backends::VULKAN, 1));

        // Pre-display warm-up (presented = true, display_gen = 0) skips lazy GL fallback;
        // once run_app registers the display handle (display_gen > 0) or for headless work
        // (presented = false), lazy GL fallback is allowed.
        assert!(!allow_linux_lazy_gl_for_display(true, 0));
        assert!(allow_linux_lazy_gl_for_display(true, 1));
        assert!(allow_linux_lazy_gl_for_display(false, 0));
        assert!(allow_linux_lazy_gl_for_display(false, 1));
    }

    #[test]
    fn instance_cache_keys_separate_vulkan_and_gl_across_display_generations() {
        let mut cache: Vec<((wgpu::Backends, u64), bool, &'static str)> = Vec::new();
        let vk = crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::VULKAN, 0), false, |_| true, || ("vk", false));
        let gl_headless = crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::GL, 0), false, |_| true, || ("gl-headless", false));
        let gl_window = crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::GL, 1), false, |_| true, || ("gl-window", false));
        assert_eq!(vk, "vk");
        assert_eq!(gl_headless, "gl-headless");
        assert_eq!(gl_window, "gl-window");
        assert_eq!(cache.len(), 3);
        // Re-querying returns the exact matching entry without colliding.
        assert_eq!(crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::VULKAN, 0), false, |_| true, || panic!("cache hit")), "vk");
        assert_eq!(crate::gpu::health::cached_instance(&mut cache, (wgpu::Backends::GL, 1), false, |_| true, || panic!("cache hit")), "gl-window");
    }
}
