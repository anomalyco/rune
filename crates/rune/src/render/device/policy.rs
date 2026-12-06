//! Startup GPU prewarm and process-wide policy setters (`prewarm_gpu`, `set_gpu_memory_policy`,
//! `set_gpu_limits`, `set_gpu_power_preference`).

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
///     block_size: (4 * 1024 * 1024)..(8 * 1024 * 1024),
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

/// Re-opens a cleanly drained warm-up slot when a new event loop starts in the same process.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn reopen_prewarm() {
    prewarm::reopen();
}
