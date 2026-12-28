//! Startup GPU prewarm and process-wide policy setters (`prewarm_gpu`,
//! `set_gpu_experimental_features`, `set_gpu_memory_policy`, `set_gpu_limits`,
//! `set_gpu_adapter_selector`, `clear_gpu_adapter_selector`, `gpu_adapters`,
//! `set_gpu_power_preference`, `set_pipeline_cache`).

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod adapter;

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
/// It starts on the default Apple backend: Rune's direct native `Metal` backend when
/// `metal-backend` is on (`default` enables it; `default-features = false` leaves it off so
/// Apple GPU apps must enable `metal-backend`, and `wgpu-metal-fallback` is only a deprecated
/// no-op alias after retiring `wgpu`). Call `prewarm_gpu_on` to pick a backend up front.
pub fn prewarm_gpu() {
    prewarm::start();
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn prewarm_gpu_for(mode: crate::CpuFirst) {
    prewarm::start_for(mode);
}

/// Chooses `backend` (as `App::gpu_backend` does), then starts `prewarm_gpu`'s thread on it, so an
/// app that picks a backend other than the default never prewarms on the default and restarts.
/// `App::gpu_backend` with the same backend afterwards changes nothing. On iOS it only chooses
/// (`Metal` is the default when `metal-backend` is on without the deprecated
/// `wgpu-metal-fallback` alias): call before `embed::LayerHost`. Elsewhere, it is `prewarm_gpu`.
pub fn prewarm_gpu_on(backend: crate::GpuBackend) {
    choose_then_start(backend, choose_gpu_backend, prewarm::start);
}

/// Whether speculative macOS startup prewarm (`prewarm_gpu` / `prewarm::start_for`) should skip
/// spawning a background GPU thread because the process will open on `CpuPainter`
/// (`CpuFirst::Only`, `RUNE_CPU_FIRST=only`, or no Metal device under `CpuFirst::Auto` +
/// `Policy::Automatic`). Never invokes `has_metal_device` when the resolved mode is
/// `CpuFirst::Only`, `CpuFirst::Off`, or when `Policy::Pinned` is active.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn should_skip_macos_prewarm(
    mode: crate::window::CpuFirst,
    cpu_first_env: Option<&str>,
    policy: crate::gpu::fallback::Policy,
    has_metal_device: impl FnOnce() -> bool,
) -> bool {
    mode.resolve(cpu_first_env)
        .macos_opens_on_cpu_lazy(policy, false, has_metal_device)
}

/// `choose` before `start`: a thread started first would run on the old backend.
#[doc(hidden)] pub fn choose_then_start(
    backend: crate::GpuBackend,
    choose: impl FnOnce(crate::GpuBackend),
    start: impl FnOnce(),
) {
    choose(backend);
    start();
}

/// Makes GPUs from now on with `backend`, process-wide, and restarts a `prewarm_gpu` thread
/// running on the old backend.
#[doc(hidden)] pub fn choose_gpu_backend(backend: crate::GpuBackend) {
    let changed = crate::gpu::backend::choose(backend);
    #[cfg(all(target_os = "macos", feature = "metal-backend"))]
    if changed {
        prewarm::restart();
    }
    #[cfg(not(all(target_os = "macos", feature = "metal-backend")))]
    let _ = changed;
}

/// Sets the startup GPU memory suballocation policy for devices created from now on, process-wide.
///
/// Call this before [`prewarm_gpu`], [`crate::warm_gpu`], [`crate::warm_gpu_cache`], or
/// [`crate::App::run`] (or use [`crate::App::gpu_memory_policy`]). When the effective policy
/// changes while a prewarmed or parked GPU is already in flight or waiting, that cached device
/// is restarted (macOS) or discarded (Windows/Linux) so the next window or overlay creates its
/// device under the new policy. Does not affect devices that are already live.
///
/// None of Rune's current GPU backends read `DeviceDescriptor::memory_hints`, so this currently
/// has no effect on allocator block sizes: DX12 (Windows) uses fixed `4 MiB` placed `DEFAULT`
/// heaps, Vulkan (Linux/Android) uses fixed `4 MiB` TLSF slabs under `256 KiB` with dedicated
/// allocations at or above `256 KiB`, and Metal, WebGPU, WebGL2, and Noop ignore it. See
/// [`crate::GpuMemoryPolicy`] for full per-backend details.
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
#[doc(hidden)] pub fn apply_gpu_memory_policy(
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
pub fn set_gpu_limits(modify: impl Fn(&rune_gpu::Limits, &mut rune_gpu::Limits) + Send + Sync + 'static) {
    apply_gpu_limits(modify, crate::gpu::limits::set, invalidate_prewarm_for_policy);
}

/// Installs the modifier before invalidating any prewarmed or parked GPU so a restarted thread
/// always reads the new modifier.
#[doc(hidden)] pub fn apply_gpu_limits<F>(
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
pub fn set_gpu_power_preference(preference: rune_gpu::PowerPreference) {
    apply_gpu_power_preference(
        preference,
        crate::gpu::power::choose,
        invalidate_prewarm_for_policy,
    );
}

/// Updates the power preference before invalidating any prewarmed or parked GPU so a restarted
/// thread always reads the new preference.
#[doc(hidden)] pub fn apply_gpu_power_preference(
    preference: rune_gpu::PowerPreference,
    choose: impl FnOnce(rune_gpu::PowerPreference) -> bool,
    invalidate: impl FnOnce(),
) {
    if choose(preference) {
        invalidate();
    }
}

/// Lists candidate GPU adapters in Rune's evaluation order (`wgpu::AdapterInfo`), matching the
/// indices passed to [`set_gpu_adapter_selector`] and [`crate::App::gpu_adapter`].
///
/// On macOS/iOS when Rune's native Metal backend (`GpuBackend::Metal`) is active, this enumerates
/// Metal devices directly via `MTLCopyAllDevices()`; on other native targets (and macOS under
/// `GpuBackend::Wgpu`), it enumerates adapters from Rune's `wgpu::Instance` (loading all installed
/// Vulkan ICDs on Linux so discrete GPUs remain visible). Returns an empty `Vec` on `wasm32`,
/// where the browser owns adapter discovery.
///
/// # Example
///
/// ```no_run
/// for (index, info) in rune::gpu_adapters().iter().enumerate() {
///     println!("{index}: {} ({:?}, {:?})", info.name, info.backend, info.device_type);
/// }
/// ```
pub fn gpu_adapters() -> Vec<rune_gpu::AdapterInfo> {
    #[cfg(target_arch = "wasm32")]
    {
        Vec::new()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        if crate::gpu::metal::enabled() {
            return crate::gpu::metal::adapter_infos();
        }
        #[cfg(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback")))]
        {
            Vec::new()
        }
        #[cfg(not(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"))))]
        {
            let instance = super::Gpu::wgpu_instance_unlimited();
            let infos = {
                let _serial = super::GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
                crate::gpu::pick::enumerate_adapter_infos(&instance)
            };
            #[cfg(target_os = "linux")]
            if infos.is_empty() && crate::gpu::backend::linux_lazy_gl_enabled() {
                let gl = super::Gpu::wgpu_instance_for(rune_gpu::Backends::GL);
                let _serial = super::GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
                return crate::gpu::pick::enumerate_adapter_infos(&gl);
            }
            infos
        }
    }
}

/// Installs a process-wide GPU adapter selector evaluated when choosing adapters from now on.
///
/// `select(adapters)` receives candidate [`wgpu::AdapterInfo`] entries in the same order as
/// [`gpu_adapters`] and returns the index of the adapter to use, or `None` to fall back to Rune's
/// automatic selection. Evaluated right after `WGPU_ADAPTER_NAME` (so user environment overrides
/// always win) and ahead of `WGPU_POWER_PREF` and [`set_gpu_power_preference`]. If the returned
/// index is `None`, out of bounds (for example an unplugged eGPU), or incompatible with the target
/// surface or Wayland compositor (`zwp_linux_dmabuf_v1` v6+ accepts any advertised `sampling`
/// tranche device; v5 and older require the compositor's main device), Rune falls back to
/// automatic selection without failing, logging and emitting `DiagnosticCode::GpuAdapterFallback`
/// with the rejection reason and effective adapter for any rejected non-`None` index.
///
/// Call before [`prewarm_gpu`], [`crate::warm_gpu`], [`crate::warm_gpu_cache`], or
/// [`crate::App::run`] (or use [`crate::App::gpu_adapter`]); any prewarmed or parked GPU is
/// restarted (macOS) or discarded (Windows/Linux). Live devices keep their existing adapter until
/// recreated. Ignored on `wasm32`.
///
/// # Example
///
/// ```no_run
/// rune::set_gpu_adapter_selector(|adapters| {
///     adapters.iter().position(|info| info.device_type == rune::wgpu::DeviceType::DiscreteGpu)
/// });
/// ```
pub fn set_gpu_adapter_selector(
    select: impl Fn(&[rune_gpu::AdapterInfo]) -> Option<usize> + Send + Sync + 'static,
) {
    apply_gpu_adapter_selector(select, crate::gpu::selector::set, invalidate_prewarm_for_policy);
}

/// Installs the selector before invalidating any prewarmed or parked GPU so a restarted thread
/// always reads the new selector.
#[doc(hidden)] pub fn apply_gpu_adapter_selector<F>(
    select: F,
    install: impl FnOnce(F),
    invalidate: impl FnOnce(),
) {
    install(select);
    invalidate();
}

/// Clears any process-wide GPU adapter selector installed via [`set_gpu_adapter_selector`] or
/// [`crate::App::gpu_adapter`], restoring Rune's default automatic selection.
///
/// When a selector was active, restarts (macOS) or discards (Windows/Linux) any prewarmed or
/// parked GPU so subsequent devices pick adapters under the default policy.
pub fn clear_gpu_adapter_selector() {
    apply_clear_gpu_adapter_selector(crate::gpu::selector::clear, invalidate_prewarm_for_policy);
}

/// Clears the selector before invalidating any prewarmed or parked GPU, skipping invalidation when
/// no selector was installed.
#[doc(hidden)] pub fn apply_clear_gpu_adapter_selector(
    clear: impl FnOnce() -> bool,
    invalidate: impl FnOnce(),
) {
    if clear() {
        invalidate();
    }
}

fn invalidate_prewarm_for_policy() {
    crate::gpu::selector::bump_policy_epoch();
    #[cfg(target_os = "macos")]
    prewarm::restart();
    #[cfg(not(target_os = "macos"))]
    prewarm::discard();
}

/// Drops what `prewarm_gpu` made if no window took it.
#[doc(hidden)] pub fn discard_prewarm() {
    #[cfg(not(any(test, feature = "test-hooks")))]
    prewarm::discard();
}

/// Non-blocking early cancellation called when the event loop starts exiting so in-flight GPU
/// warm-up skips follow-up shader/frame/done work while windows tear down.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn cancel_prewarm() {
    prewarm::cancel();
}

/// Cancels any in-flight GPU warm-up and waits up to `SHUTDOWN_TIMEOUT` for its worker
/// threads to exit before process teardown.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn shutdown_prewarm() -> super::super::warm_machine::ShutdownOutcome {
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
pub fn set_gpu_experimental_features(features: rune_gpu::ExperimentalFeatures) {
    apply_gpu_experimental_features(
        features,
        crate::gpu::experimental::choose,
        invalidate_prewarm_for_policy,
    );
}

/// Updates the experimental feature token before invalidating any prewarmed or parked GPU so a
/// restarted thread always reads the new setting.
#[doc(hidden)] pub fn apply_gpu_experimental_features(
    features: rune_gpu::ExperimentalFeatures,
    choose: impl FnOnce(rune_gpu::ExperimentalFeatures) -> bool,
    invalidate: impl FnOnce(),
) {
    if choose(features) {
        invalidate();
    }
}

fn invalidate_prewarm_for_pipeline_cache() {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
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
/// overrides this setting. On Android, Linux, macOS, and Windows (when not overridden by
/// `RUNE_PIPELINE_CACHE`), changing the flag restarts or discards any prewarmed or parked GPU
/// built under the previous setting; live devices keep their current cache state. Ignored on
/// backends without `wgpu::Features::PIPELINE_CACHE` (such as WARP) and the web.
///
/// On desktop targets (Linux, macOS, Windows), set `RUNE_PIPELINE_CACHE_DIR` to an absolute path
/// to override the cache directory (for example, to ship a prebuilt cache in an appliance image),
/// and set `RUNE_PIPELINE_CACHE_APP_ID` to a stable non-empty identifier to decouple the cache key
/// from the canonicalized executable path. Cache files remain keyed on adapter/driver IDs,
/// `pipeline_cache_uuid`, pointer width, crate version, and shader fingerprints. On Raspberry Pi 4
/// / CM4 (`V3D 4.x`), Rune starts on the `Classic` shader and skips eager background pinned
/// Vulkan pipeline builds; set `V3D_DEBUG=opt_compile_time` when generating a cold Mesa V3DV cache
/// and ship `MESA_SHADER_CACHE_DIR` alongside `RUNE_PIPELINE_CACHE_DIR`.
///
/// # Example
///
/// ```no_run
/// rune::set_pipeline_cache(false);
/// ```
pub fn set_pipeline_cache(enabled: bool) {
    apply_pipeline_cache(enabled, rune_render_core::choose_pipeline_cache, invalidate_prewarm_for_pipeline_cache);
}

/// Updates the pipeline cache flag before invalidating any prewarmed or parked GPU so a
/// recreated device always reads the new setting.
#[doc(hidden)] pub fn apply_pipeline_cache(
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
#[doc(hidden)] pub fn reopen_prewarm() {
    #[cfg(all(target_os = "windows", feature = "accessibility"))]
    crate::a11y_host::register_screen_reader_probe(crate::platform::win32::screen_reader);
    prewarm::reopen();
}

/// Process-wide cache of native `wgpu::Instance`s keyed by `(backends, display_gen)` and whether
/// the instance is a Linux direct-driver Vulkan instance.
///
/// Lock invariant: never held across `wgpu::Instance::new` or across dropping a replaced,
/// redundant, or evicted `wgpu::Instance`, so `wgpu-hal` `log::*` callbacks never execute under
/// this mutex.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
static MADE_INSTANCES: std::sync::Mutex<Vec<((rune_gpu::Backends, u64), bool, rune_gpu::Instance)>> =
    std::sync::Mutex::new(Vec::new());

/// Process-wide cache of Windows DX12 `DxgiFromHwnd` `wgpu::Instance`s used when automatic
/// `Cpu -> Gpu` handover (or opaque `Software` reattach) lands on WARP.
///
/// Lock invariant: never held across `wgpu::Instance::new` or across dropping a replaced/redundant
/// `wgpu::Instance`, and `Gpu::wgpu_dx12_hwnd_instance` never holds `GPU_INIT`, so `wgpu-hal`
/// `log::*` callbacks and diagnostic hooks can never deadlock on re-entry.
#[cfg(target_os = "windows")]
static MADE_DX12_HWND_INSTANCES: std::sync::Mutex<Vec<(rune_gpu::Backends, bool, rune_gpu::Instance)>> =
    std::sync::Mutex::new(Vec::new());

/// Active Linux `winit` display handle (Wayland or X11) registered for the lifetime of an
/// `EventLoop::run_app` call so `wgpu`'s GLES/EGL backend binds to the windowing display rather
/// than falling back to `EGL_MESA_platform_surfaceless`.
#[cfg(target_os = "linux")]
static LINUX_DISPLAY: std::sync::Mutex<(u64, Option<winit::event_loop::OwnedDisplayHandle>)> =
    std::sync::Mutex::new((0, None));

/// Registers or clears the active Linux windowing display handle for GLES/EGL instance creation,
/// evicting any display-bound cached `wgpu::Instance`s so handles are never retained past exit.
///
/// Evicted `wgpu::Instance`s are moved out of `MADE_INSTANCES` and dropped strictly after the
/// cache mutex is released so `wgpu-hal` `log::*` callbacks never run under the lock.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn set_linux_display_handle(handle: Option<winit::event_loop::OwnedDisplayHandle>) {
    let prev_handle = {
        let mut slot = LINUX_DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
        let next = slot.0.wrapping_add(1);
        slot.0 = if next == 0 { 1 } else { next };
        std::mem::replace(&mut slot.1, handle)
    };
    let evicted = {
        let mut made = MADE_INSTANCES.lock().unwrap_or_else(|e| e.into_inner());
        let mut evicted = Vec::new();
        let mut i = 0;
        while i < made.len() {
            if made[i].0.1 != 0 {
                evicted.push(made.remove(i));
            } else {
                i += 1;
            }
        }
        evicted
    };
    drop(evicted);
    drop(prev_handle);
}

#[cfg(target_os = "linux")]
fn linux_display_handle() -> Option<winit::event_loop::OwnedDisplayHandle> {
    LINUX_DISPLAY.lock().unwrap_or_else(|e| e.into_inner()).1.clone()
}

/// Active Linux display-handle generation (`0` before `EventLoop::run_app` registers a Wayland/X11
/// display handle, or during headless work).
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn linux_display_gen() -> u64 {
    let slot = LINUX_DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    if slot.1.is_some() { slot.0 } else { 0 }
}

/// Monotonic epoch incremented on every [`set_linux_display_handle`] transition (both registration
/// and teardown), preventing stale cache inserts even across a `0 -> N -> 0` transition while
/// `wgpu::Instance::new` was in flight.
#[cfg(target_os = "linux")]
fn linux_display_epoch() -> u64 {
    LINUX_DISPLAY.lock().unwrap_or_else(|e| e.into_inner()).0
}

/// Atomically snapshots `(display_gen, epoch)` from `LINUX_DISPLAY` so the cache key's
/// `display_gen` and the insertion-time `expected_gen` validation come from the same state.
#[cfg(target_os = "linux")]
fn linux_display_state() -> (u64, u64) {
    let slot = LINUX_DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    let display_gen = if slot.1.is_some() { slot.0 } else { 0 };
    (display_gen, slot.0)
}

/// Whether `instance` is one of Rune's cached Linux `Backends::VULKAN`-only instances (excluding
/// caller-supplied/empty test instances and already-switched `Backends::GL` instances).
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn is_cached_vulkan_instance(instance: &rune_gpu::Instance) -> bool {
    MADE_INSTANCES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|((backends, _), _, cached)| *backends == rune_gpu::Backends::VULKAN && cached == instance)
}

/// Whether pre-window GL warm-up must be deferred on Linux because no windowing display handle has
/// been registered yet (`display_gen == 0`), avoiding a surfaceless EGL GL device before
/// `EventLoop::run_app` registers its Wayland/X11 display handle.
#[cfg_attr(not(any(target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn defer_linux_gl_warmup(backends: rune_gpu::Backends, display_gen: u64) -> bool {
    backends.contains(rune_gpu::Backends::GL) && display_gen == 0
}

/// Whether lazy Linux GL fallback may probe a `Backends::GL` instance: headless work
/// (`!presented`) may use surfaceless EGL, whereas display-bound warm-up (`presented`) waits
/// until `EventLoop::run_app` registers the display handle (`display_gen != 0`).
#[cfg_attr(not(any(target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn allow_linux_lazy_gl_for_display(presented: bool, display_gen: u64) -> bool {
    !presented || display_gen != 0
}

/// Builds the base `wgpu::InstanceDescriptor`, attaching the active Linux display handle when
/// `backends` includes `Backends::GL` so Wayland and X11 EGL surfaces configure cleanly.
#[cfg_attr(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn base_instance_descriptor(backends: rune_gpu::Backends) -> rune_gpu::InstanceDescriptor {
    #[cfg(target_os = "linux")]
    if backends.contains(rune_gpu::Backends::GL)
        && let Some(display) = linux_display_handle()
    {
        return rune_gpu::InstanceDescriptor::new_with_display_handle(Box::new(display));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = backends;
    rune_gpu::InstanceDescriptor::new_without_display_handle()
}

/// Whether Android explicitly opted into `wgpu::InstanceFlags::DEBUG` via `WGPU_DEBUG` (truthy /
/// `"1"` / `"true"`, matching pinned `wgpu-types` where `"0"` disables and non-empty non-falsy
/// values enable) or `WGPU_INSTANCE_FLAGS` (case-insensitive token match for `"DEBUG"`).
#[cfg_attr(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
fn android_debug_opt_in(
    wgpu_debug: Option<&str>,
    wgpu_instance_flags: Option<&str>,
) -> bool {
    let debug_env = wgpu_debug.is_some_and(|raw| {
        let trimmed = raw.trim();
        !trimmed.is_empty()
            && trimmed != "0"
            && !trimmed.eq_ignore_ascii_case("false")
            && !trimmed.eq_ignore_ascii_case("off")
            && !trimmed.eq_ignore_ascii_case("no")
    });
    let flags_env = wgpu_instance_flags.is_some_and(|raw| {
        raw.split(|c: char| matches!(c, ',' | '|' | ';' | '+' | ':') || c.is_ascii_whitespace())
            .any(|token| token.eq_ignore_ascii_case("DEBUG"))
    });
    debug_env || flags_env
}

/// Resolves the `wgpu::InstanceFlags` for a new Rune instance from wgpu's build-config default.
///
/// Always strips `VALIDATION_INDIRECT_CALL` (Rune issues no indirect draws or dispatches) and sets
/// `ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER` when `allow_noncompliant` is true. Desktop and Web
/// targets keep their build-config `InstanceFlags` unchanged without reading environment
/// overrides.
///
/// On Android, strips `DEBUG` by default so debug APKs do not enable `VK_EXT_debug_utils` and
/// invoke `vkSetDebugUtilsObjectNameEXT` on every labelled resource, which triggers `SIGSEGV`
/// inside Android Vulkan drivers and shims that advertise the extension without an initialized
/// object-name table (#6788). `VALIDATION` is kept untouched, and Android developers can still
/// opt back into `DEBUG` by setting `WGPU_DEBUG` (e.g. `1` / `true`) or naming `DEBUG` in
/// `WGPU_INSTANCE_FLAGS`.
#[cfg_attr(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn resolve_instance_flags(
    mut flags: rune_gpu::InstanceFlags,
    is_android: bool,
    allow_noncompliant: bool,
    wgpu_debug: Option<&str>,
    wgpu_instance_flags: Option<&str>,
) -> rune_gpu::InstanceFlags {
    flags.remove(rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL);
    if is_android {
        if android_debug_opt_in(wgpu_debug, wgpu_instance_flags) {
            flags.insert(rune_gpu::InstanceFlags::DEBUG);
        } else {
            flags.remove(rune_gpu::InstanceFlags::DEBUG);
        }
    }
    if allow_noncompliant {
        flags.insert(rune_gpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER);
    }
    flags
}

/// Looks up or creates a cached native `wgpu::Instance`, scoping Linux GL-capable instances to
/// the active display handle generation so Vulkan-only and lazy GL instances never collide,
/// windowed apps bind to Wayland/X11 EGL, and headless work uses surfaceless EGL.
///
/// Releases `MADE_INSTANCES` before invoking `create` (and before dropping any retired instance)
/// so `wgpu-hal` `log::*` hooks triggered during `wgpu::Instance::new` never run under the cache
/// lock.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn cached_wgpu_instance(
    backends: rune_gpu::Backends,
    unlimited_vulkan: bool,
    create: impl FnOnce() -> (rune_gpu::Instance, bool),
) -> rune_gpu::Instance {
    #[cfg(target_os = "linux")]
    let gl_display = backends.contains(rune_gpu::Backends::GL);
    #[cfg(target_os = "linux")]
    let (display_gen, expected_gen) = if gl_display { linux_display_state() } else { (0, 0) };
    #[cfg(not(target_os = "linux"))]
    let (display_gen, expected_gen) = (0u64, 0u64);
    crate::gpu::health::cached_instance_unlocked(
        &MADE_INSTANCES,
        (backends, display_gen),
        unlimited_vulkan,
        crate::gpu::health::instance_is_current,
        expected_gen,
        || {
            #[cfg(target_os = "linux")]
            {
                if gl_display { linux_display_epoch() } else { 0 }
            }
            #[cfg(not(target_os = "linux"))]
            {
                0
            }
        },
        create,
    )
}

impl super::Gpu {
    /// Why this adapter requires whole-frame rendering and presentation (skipping partial-damage
    /// redraws and DX12 `Present1` `pDirtyRects`), or `None` when partial presentation is safe.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn whole_frames_reason(&self) -> Option<&'static str> {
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
    #[doc(hidden)] pub fn forces_whole_frames(&self) -> bool {
        self.whole_frames_reason().is_some()
    }

    /// Whether fixed-scale text glides may emit per-pixel Windfoil outlines on this adapter.
    #[inline]
    #[doc(hidden)] pub fn outline_gliding(&self) -> bool {
        self.outline_gliding
    }

    /// Cached DX12 `wgpu::Instance` configured with `Dx12SwapchainKind::DxgiFromHwnd`, used on
    /// Windows when automatic `Cpu -> Gpu` handover (or opaque `Software` reattach) lands on WARP.
    ///
    /// Lock invariant: holds neither `GPU_INIT` nor `MADE_DX12_HWND_INSTANCES` across
    /// `create_with_fxc_fallback` / `wgpu::Instance::new`, across dropping a replaced/redundant
    /// instance, or across `flush_fallback_notice`. Windows DX12 instance creation never touches
    /// Vulkan loaders or D3D12 device-removal serialization, and `wgpu-hal` emits `log::*` calls
    /// during DX12 init, so keeping both locks unheld prevents re-entrant `log` subscribers and
    /// diagnostic hooks from deadlocking.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn wgpu_dx12_hwnd_instance() -> rune_gpu::Instance {
        let backends = Self::default_backends();
        let instance = crate::gpu::health::cached_instance_unlocked(
            &MADE_DX12_HWND_INSTANCES,
            backends,
            false,
            crate::gpu::health::instance_is_current,
            0,
            || 0,
            || {
                let instance = crate::gpu::dx12_compiler::create_with_fxc_fallback(
                    Self::dx12_compiler(),
                    |compiler| {
                        let mut desc = Self::instance_descriptor(backends, false);
                        desc.backend_options.dx12.presentation_system =
                            rune_gpu::Dx12SwapchainKind::DxgiFromHwnd;
                        desc.backend_options.dx12.shader_compiler = compiler;
                        rune_gpu::Instance::new(desc)
                    },
                    crate::gpu::dx12_compiler::instance_has_dx12,
                    crate::gpu::dx12_compiler::latch_fxc_fallback,
                );
                (instance, false)
            },
        );
        crate::gpu::dx12_compiler::flush_fallback_notice();
        instance
    }

    /// Whether `self.instance` borrows the same DX12 `IDXGIFactory4` instance as `other`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn shares_dx12_instance(&self, other: &rune_gpu::Instance) -> bool {
        use rune_gpu::win_com::DxWrapper;
        matches!(
            (self.instance.raw_factory(), other.raw_factory()),
            (Some(a), Some(b)) if a.as_raw() == b.as_raw()
        )
    }
}

/// With `alloc-sites` (a measuring build), every heap dump also lists what the device holds by kind
/// (`textures <count> <bytes>`, `buffers <count> <bytes>`, views, bind groups, pipelines, command
/// encoders, shader modules, memory allocations) and its suballocator's allocations by label.
#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
#[doc(hidden)] pub fn report_gpu_allocations(device: rune_gpu::Device) {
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
