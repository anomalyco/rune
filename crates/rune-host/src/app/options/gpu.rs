//! Process-wide GPU backend, memory, limits, power preference, experimental features, and Vulkan
//! pipeline cache builders on [`App`].

use super::super::*;

impl<S: 'static> App<S> {
    /// Draws with `backend` on macOS. `default` enables `metal-backend` (Rune's direct native Metal
    /// backend); `default-features = false` leaves it off so libraries stay backend-neutral, so
    /// Apple GPU apps must enable `metal-backend`. With `metal-backend` on, macOS and iOS default
    /// to `Metal` (there is no `wgpu` fallback after retiring `wgpu`, `wgpu-hal`, and `naga`;
    /// `wgpu-metal-fallback` is a deprecated no-op alias, and selecting `GpuBackend::Wgpu` is
    /// rejected on Apple targets). `RUNE_GPU_BACKEND=wgpu|metal` overrides it; call
    /// `rune::prewarm_gpu_on` before `prewarm_gpu()` or `LayerHost` on iOS to avoid restarting
    /// prewarm. Does nothing elsewhere.
    pub fn gpu_backend(self, backend: crate::GpuBackend) -> Self {
        crate::render::choose_gpu_backend(backend);
        self
    }

    /// Sets the startup GPU memory suballocation policy ([`crate::GpuMemoryPolicy`]).
    ///
    /// Stored process-wide and forwarded to `DeviceDescriptor::memory_hints` for devices created
    /// from here on; changing the effective policy still restarts or discards any prewarmed or
    /// parked device built under a different policy (call before [`crate::prewarm_gpu`],
    /// [`crate::warm_gpu`], or [`crate::warm_gpu_cache`] to avoid that).
    ///
    /// Vulkan (Linux/Android) reads `memory_hints` for Tier-1 TLSF slabs: `MemoryUsage` (default)
    /// grows each pool from `256 KiB` to `4 MiB`, `Performance` keeps fixed `4 MiB` slabs, and
    /// `Manual` honors the requested range (clamped to `64 KiB..=256 MiB`, `4 KiB`-aligned, mapped
    /// host slabs capped at `4 MiB`). DX12 (Windows) currently uses fixed `4 MiB` placed `DEFAULT`
    /// heaps (with committed allocations for larger/MSAA and host-visible resources), and Metal,
    /// WebGPU, WebGL2, and Noop ignore it. See [`crate::GpuMemoryPolicy`] for details.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, GpuMemoryPolicy, el};
    ///
    /// App::new(AppSpec::new("Low memory", (640.0, 480.0), || (), |_, _| el()))
    ///     .gpu_memory_policy(GpuMemoryPolicy::Manual {
    ///         block_size: (4 * 1024 * 1024)..(4 * 1024 * 1024),
    ///     })
    ///     .run();
    /// ```
    pub fn gpu_memory_policy(self, policy: crate::GpuMemoryPolicy) -> Self {
        crate::render::set_gpu_memory_policy(policy);
        self
    }

    /// Customizes the `wgpu::Limits` requested for GPU devices created from here on, process-wide
    /// (see [`crate::set_gpu_limits`]).
    ///
    /// `modify(adapter, limits)` starts from Rune's baseline limits; results are clamped to
    /// `[runes_own, adapter]` with feature-gated limits guarded by `required_features`. Restarts
    /// or discards any prewarmed or parked device so windows and overlays get the new limits.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("CAD", (640.0, 480.0), || (), |_, _| el()))
    ///     .gpu_limits(|adapter, limits| {
    ///         limits.max_texture_array_layers = adapter.max_texture_array_layers;
    ///     })
    ///     .run();
    /// ```
    pub fn gpu_limits(
        self,
        modify: impl Fn(&rune_gpu::Limits, &mut rune_gpu::Limits) + Send + Sync + 'static,
    ) -> Self {
        crate::render::set_gpu_limits(modify);
        self
    }

    /// Chooses the GPU adapter from Rune's candidate [`wgpu::AdapterInfo`] list for devices
    /// created from now on, process-wide (see [`crate::set_gpu_adapter_selector`] and
    /// [`crate::gpu_adapters`]).
    ///
    /// `select(adapters)` is evaluated after `WGPU_ADAPTER_NAME` (preserving user environment
    /// overrides) and ahead of `WGPU_POWER_PREF` and [`Self::gpu_power_preference`]. Returning
    /// `None`, an out-of-bounds index, or an index incompatible with the target surface or Wayland
    /// compositor (`zwp_linux_dmabuf_v1` v6+ accepts any advertised `sampling` tranche device; v5
    /// and older require the main device) falls back to Rune's automatic selection without failing,
    /// logging and emitting `DiagnosticCode::GpuAdapterFallback` with the rejection reason and
    /// effective adapter for any rejected non-`None` index. Restarts
    /// (macOS) or discards (Windows/Linux) any prewarmed or parked GPU so windows and overlays
    /// pick their adapter through the new selector. Ignored on `wasm32`.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el, wgpu};
    ///
    /// App::new(AppSpec::new("CAD", (640.0, 480.0), || (), |_, _| el()))
    ///     .gpu_adapter(|adapters| {
    ///         adapters.iter().position(|info| info.device_type == wgpu::DeviceType::DiscreteGpu)
    ///     })
    ///     .run();
    /// ```
    pub fn gpu_adapter(
        self,
        select: impl Fn(&[rune_gpu::AdapterInfo]) -> Option<usize> + Send + Sync + 'static,
    ) -> Self {
        crate::render::set_gpu_adapter_selector(select);
        self
    }

    /// Sets the preferred GPU power class (`wgpu::PowerPreference`) for adapters chosen from now
    /// on, process-wide (see [`crate::set_gpu_power_preference`]).
    ///
    /// Without a call (or with [`wgpu::PowerPreference::None`]), Rune keeps its default automatic
    /// selection (compositor device, primary display GPU, then `LowPower` on native; browser
    /// default on the web). Passing [`wgpu::PowerPreference::HighPerformance`] or
    /// [`wgpu::PowerPreference::LowPower`] applies right after `WGPU_ADAPTER_NAME` and
    /// `WGPU_POWER_PREF` so users can still override it, and restarts or discards any prewarmed or
    /// parked device built under a different preference.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el, wgpu};
    ///
    /// App::new(AppSpec::new("CAD", (640.0, 480.0), || (), |_, _| el()))
    ///     .gpu_power_preference(wgpu::PowerPreference::HighPerformance)
    ///     .run();
    /// ```
    pub fn gpu_power_preference(self, preference: rune_gpu::PowerPreference) -> Self {
        crate::render::set_gpu_power_preference(preference);
        self
    }

    /// Opts in (or out) of wgpu experimental features (`EXPERIMENTAL_*`) for devices created from
    /// here on, process-wide (see [`crate::set_gpu_experimental_features`]). Defaults to disabled,
    /// stripping [`wgpu::Features::all_experimental_mask`] so `request_device` never fails; enable
    /// with `unsafe { wgpu::ExperimentalFeatures::enabled() }` (accepting wgpu's safety contract).
    /// ```no_run
    /// use rune::{App, AppSpec, el, wgpu};
    /// // SAFETY: Caller accepts wgpu's experimental feature safety contract.
    /// App::new(AppSpec::new("Ray", (640.0, 480.0), || (), |_, _| el())).gpu_experimental_features(unsafe { wgpu::ExperimentalFeatures::enabled() }).run();
    /// ```
    pub fn gpu_experimental_features(self, features: rune_gpu::ExperimentalFeatures) -> Self {
        crate::render::set_gpu_experimental_features(features);
        self
    }

    /// Enables or opts out of Rune's persistent on-disk Vulkan `wgpu::PipelineCache` for devices
    /// created from here on, process-wide (see [`crate::set_pipeline_cache`]).
    ///
    /// Defaults to `true`: Rune persists Vulkan pipelines on Android and Linux Mesa
    /// (RADV/ANV/NVK) and llvmpipe (releasing the driver `wgpu::PipelineCache` handle after
    /// flushing on idle rest / park and reopening lazily on demand) and automatically skips
    /// proprietary Linux NVIDIA drivers where the driver's own shader disk cache already matches
    /// warm-start latency without pinning `~12.4 MiB` of resident compiler memory.
    ///
    /// Pass `false` to opt out of Rune's persistent Vulkan pipeline cache entirely (for example
    /// in memory-constrained long-running apps that prefer zero disk-cache I/O or driver cache
    /// overhead). Explicit `RUNE_PIPELINE_CACHE=on` or `RUNE_PIPELINE_CACHE=off` always overrides
    /// this setting. On Android and Linux (when not overridden by `RUNE_PIPELINE_CACHE`),
    /// discards any prewarmed or parked GPU built under the previous setting; ignored on macOS,
    /// Windows, non-Vulkan backends, and the web.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Low memory", (640.0, 480.0), || (), |_, _| el()))
    ///     .pipeline_cache(false)
    ///     .run();
    /// ```
    pub fn pipeline_cache(self, enabled: bool) -> Self {
        crate::render::set_pipeline_cache(enabled);
        self
    }

    /// Sets or clears the process-wide GPU texture residency budget for images loaded through
    /// [`crate::ImageCache`] (forwarding to [`crate::ImageCache::set_gpu_budget`]).
    ///
    /// Passing `Some(budget)` retains off-screen image textures in global least-recently-used
    /// order across all caches and windows up to `budget.resident` bytes, demoting older heads to
    /// purgeable (`MTLPurgeableState.volatile` on Metal) up to `budget.volatile` bytes while
    /// keeping `<= 64 px` tails resident on shared fixed-size pages. Passing `None` restores
    /// Rune's default draw-only texture lifetime.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, GpuBudget, el};
    ///
    /// App::new(AppSpec::new("Photos", (960.0, 640.0), || (), |_, _| el()))
    ///     .image_gpu_budget(Some(GpuBudget {
    ///         resident: 48 * 1024 * 1024,
    ///         volatile: 96 * 1024 * 1024,
    ///     }))
    ///     .run();
    /// ```
    pub fn image_gpu_budget(self, budget: Option<crate::GpuBudget>) -> Self {
        crate::ImageCache::set_gpu_budget(budget);
        self
    }
}
