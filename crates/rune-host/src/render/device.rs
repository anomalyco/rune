//! GPU instance, adapter and device creation, prewarming, and allocation reporting.

use std::sync::atomic::{AtomicBool, Ordering};

#[doc(hidden)] pub mod policy;
#[doc(hidden)] pub mod request;

pub use policy::{
    clear_gpu_adapter_selector, gpu_adapters, prewarm_gpu, prewarm_gpu_on,
    set_gpu_adapter_selector, set_gpu_experimental_features, set_gpu_limits,
    set_gpu_memory_policy, set_gpu_power_preference, set_pipeline_cache,
};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use policy::{cancel_prewarm, prewarm_gpu_for, reopen_prewarm, shutdown_prewarm};
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(unused_imports))]
#[doc(hidden)] pub use policy::should_skip_macos_prewarm;
#[cfg(target_os = "linux")]
#[doc(hidden)] pub use policy::set_linux_display_handle;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use policy::apply_pipeline_cache;
#[doc(hidden)] pub use policy::{choose_gpu_backend, discard_prewarm};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use policy::{
    apply_clear_gpu_adapter_selector, apply_gpu_adapter_selector, apply_gpu_limits,
    apply_gpu_memory_policy, apply_gpu_power_preference, choose_then_start,
};

pub struct Gpu {
    pub instance: rune_gpu::Instance,
    pub adapter: rune_gpu::Adapter,
    /// Per-device cache guard for immutable built-in shaders and pipelines. Declared before
    /// `device` so dropping the last `Gpu` for a device evicts cached GPU handles before
    /// `device` drops, while keeping `Gpu` destructurable without `impl Drop for Gpu`.
    #[doc(hidden)] pub pipelines: super::pipelines::cache::DevicePipelineGuard,
    /// Per-device off-UI-thread image texture upload worker guard. Declared ahead of `device` so
    /// dropping `Gpu` unregisters the worker, evicts resident image handles, and joins every
    /// active upload task strictly before `wgpu::Device` drops (#6107).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub image_uploader: rune_render_core::ImageUploadGuard,
    pub device: rune_gpu::Device,
    pub queue: rune_gpu::Queue,
    /// Cached adapter backend so per-frame checks avoid `adapter.get_info()` heap allocations.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub backend: rune_gpu::Backend,
    /// Cached adapter PCI vendor ID so per-frame and trim checks avoid `adapter.get_info()` heap allocations.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub vendor: u32,
    /// Static reason when this adapter forces whole frames (no partial damage / `Present1` rects).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub whole_frames_reason: Option<&'static str>,
    /// Whether fixed-scale text glides may evaluate per-pixel Windfoil outlines on this adapter.
    #[doc(hidden)] pub outline_gliding: bool,
    /// Shared device-lost and uncaptured-error callback state (`gpu_loss`).
    #[doc(hidden)] pub callbacks: super::gpu_loss::GpuCallbacks,
    /// D3D12 removes a device before wgpu hears of it (`Gpu::is_lost`).
    #[doc(hidden)] pub removal: rune_gpu::health::Removal,
    /// The device and queue `Frame::gpu_handle` lends; this holds the only strong reference.
    #[doc(hidden)] pub lease: std::sync::Arc<crate::compose::Lease>,
    /// Process-unique key for this GPU's device (`Frame::device_key`), shared by attached renderers.
    #[doc(hidden)] pub device_key: crate::compose::DeviceKey,
    /// Monotonic policy epoch active when this device was created (`crate::gpu::selector::policy_epoch`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub policy_epoch: u64,
}

/// Latched process-wide once a Linux direct-driver Vulkan instance fails to serve a device or
/// surface and Rune widens to an unlimited instance with all installed drivers.
static DIRECT_VULKAN_BYPASSED: AtomicBool = AtomicBool::new(false);

/// The most views and buffers a device binds at once (`Limits::max_non_sampler_bindings`).
/// D3D12 sizes its shader-visible heap from it and can't grow it: each layer target holds 14 slots
/// on Classic or 16 on Windfoil (2 bind groups, 7–8 each including DX12's hidden
/// `sampler_index_buffer` SRV per bind group with samplers), so 1,280 Windfoil targets need 20,480
/// slots and 1,024 retained + 512 spare need 24,576; 32,768 (1 MiB at 32 B/slot) clears both with
/// headroom (callers needing more can opt up to 65,536 via `App::gpu_limits` / `set_gpu_limits`).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const MAX_VIEWS: u32 = 32_768;

/// Serializes Vulkan loader initialization (which crashes when two threads create instances or
/// devices concurrently, seen with parallel GPU tests on lavapipe) and adapter/device creation
/// (`enumerate_adapters`, `request_adapter`, `request_device`, and D3D12 `release_removed_device`).
///
/// Lock invariant: never held across diagnostic hooks, `dx12_compiler::flush_fallback_notice`, or
/// Windows DX12 `wgpu::Instance::new` (`Gpu::wgpu_instance` on Windows and
/// `Gpu::wgpu_dx12_hwnd_instance`), because `wgpu-hal`'s DX12 init invokes `log::*` macros whose
/// subscribers could otherwise re-enter `GPU_INIT` and deadlock.
#[doc(hidden)] pub static GPU_INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Failure returned by [`Gpu::try_for_display_with_requirement`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DisplayDeviceError {
    /// `hardware_only` was requested (with no pinned `WGPU_ADAPTER_NAME` override), and only
    /// software adapters qualified; rejected before `request_device` and shader compilation.
    NoHardwareAdapter(String),
    /// No qualifying GPU adapter was available (missing drivers or zero matching adapters).
    NoAdapter(String),
    /// Adapter or device creation failed for another reason.
    Failed(String),
}

#[cfg(not(target_arch = "wasm32"))]
impl DisplayDeviceError {
    #[doc(hidden)] pub fn into_message(self) -> String {
        match self {
            Self::NoHardwareAdapter(msg) | Self::NoAdapter(msg) | Self::Failed(msg) => msg,
        }
    }
}

/// [`Gpu::new`]'s failure, outlined so the panic formatting stays off its inlined path.
#[cold]
#[inline(never)]
fn gpu_init_panic(error: String) -> ! {
    panic!("{error}")
}

/// Outlined error when a wgpu Metal instance is requested on an Apple build compiled without
/// `wgpu-metal-fallback`.
#[cfg(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback")))]
#[cold]
#[inline(never)]
fn wgpu_metal_fallback_disabled() -> ! {
    #[cfg(feature = "metal-backend")]
    panic!("GpuBackend::Wgpu requires Rune's `wgpu-metal-fallback` feature on Apple targets");
    #[cfg(not(feature = "metal-backend"))]
    panic!("no Apple GPU backend is enabled (enable Rune's `metal-backend` or `wgpu-metal-fallback` feature)")
}

impl Gpu {
    /// Adopts an app-owned wgpu `instance`, `adapter`, `device`, and `queue` after validating
    /// adapter/device consistency and Rune's minimum renderer limits. Installs Rune's device-lost
    /// callback and surface uncaptured-error logger on `device`; pass to [`crate::App::with_gpu`]
    /// or [`crate::WindowSpec::with_gpu`].
    pub fn try_from_wgpu(
        instance: rune_gpu::Instance,
        adapter: rune_gpu::Adapter,
        device: rune_gpu::Device,
        queue: rune_gpu::Queue,
    ) -> Result<Gpu, String> {
        super::gpu_loss::validate_wgpu_device(&adapter, &device)?;
        Ok(Self::made(instance, adapter, device, queue, true))
    }

    /// Panics without a usable adapter or device; windows use `try_new`.
    pub fn new(instance: rune_gpu::Instance, surface: Option<&rune_gpu::Surface<'_>>) -> Gpu {
        Self::try_new(instance, surface).unwrap_or_else(|error| gpu_init_panic(error))
    }

    pub fn try_new(instance: rune_gpu::Instance, surface: Option<&rune_gpu::Surface<'_>>) -> Result<Gpu, String> {
        Self::try_with_features(instance, surface, rune_gpu::Features::empty())
    }

    /// Like `try_new`, also enabling whichever of `wanted` the adapter supports.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn try_with_features(instance: rune_gpu::Instance, surface: Option<&rune_gpu::Surface<'_>>, wanted: rune_gpu::Features) -> Result<Gpu, String> {
        Self::try_picked(instance, surface, wanted, false, false)
    }

    /// Like [`Self::try_with_features`] for an Android `ANativeWindow` surface, preferring a
    /// translucent-capable adapter when `translucent` is requested.
    #[cfg(target_os = "android")]
    #[doc(hidden)] pub fn try_with_surface(
        instance: rune_gpu::Instance,
        surface: &rune_gpu::Surface<'_>,
        wanted: rune_gpu::Features,
        translucent: bool,
    ) -> Result<Gpu, String> {
        Self::try_picked(instance, Some(surface), wanted, translucent, false)
    }

    /// A device for a surface not made yet (`prewarm_gpu`, `warm_gpu`, `embed::LayerHost`):
    /// on the adapter a surface would get, with the surface uncaptured-error policy installed.
    #[cfg(all(not(target_arch = "wasm32"), any(target_vendor = "apple", target_os = "android", test, feature = "test-hooks")))]
    #[doc(hidden)] pub fn try_for_display(instance: rune_gpu::Instance, wanted: rune_gpu::Features) -> Result<Gpu, String> {
        Self::try_for_display_with_requirement(instance, wanted, false)
            .map_err(DisplayDeviceError::into_message)
    }

    /// Like `Self::try_for_display`, rejecting software adapters with
    /// [`DisplayDeviceError::NoHardwareAdapter`] before `request_device` when `hardware_only` is
    /// true (while still honoring pinned `WGPU_ADAPTER_NAME` overrides).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn try_for_display_with_requirement(
        instance: rune_gpu::Instance,
        wanted: rune_gpu::Features,
        hardware_only: bool,
    ) -> Result<Gpu, DisplayDeviceError> {
        Self::try_picked_with_requirement(instance, None, wanted, false, true, hardware_only)
    }

    /// Active DX12 swap-chain presentation system on Windows: DirectComposition (`DxgiFromVisual`)
    /// by default, overridden explicitly by `WGPU_DX12_PRESENTATION_SYSTEM` (`visual` or `hwnd`).
    #[cfg_attr(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub fn dx12_swapchain_kind() -> rune_gpu::Dx12SwapchainKind {
        rune_gpu::Dx12SwapchainKind::DxgiFromVisual.with_env()
    }

    /// Active DX12 shader compiler: full-path `dxcompiler.dll` beside the executable on Windows,
    /// else FXC (returned directly outside Windows without calling `dx12_compiler::pick`).
    #[cfg_attr(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub fn dx12_compiler() -> rune_gpu::Dx12Compiler {
        #[cfg(target_os = "windows")]
        {
            crate::gpu::dx12_compiler::pick()
        }
        #[cfg(not(target_os = "windows"))]
        {
            rune_gpu::Dx12Compiler::Fxc
        }
    }

    /// Whether this process has fallen back from direct Linux Vulkan driver loading to an
    /// unlimited instance with all installed drivers.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    #[doc(hidden)] pub fn direct_vulkan_bypassed() -> bool {
        DIRECT_VULKAN_BYPASSED.load(Ordering::Acquire)
    }

    /// Latches that subsequent Linux Vulkan instances should load all installed drivers instead
    /// of restricting to the compositor's driver via `VK_LUNARG_direct_driver_loading`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn mark_direct_vulkan_bypassed() {
        DIRECT_VULKAN_BYPASSED.store(true, Ordering::Release);
    }

    /// Whether `instance` was created with `VK_LUNARG_direct_driver_loading` (single-driver
    /// exclusive mode on Linux).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn is_direct_driver_instance(instance: &rune_gpu::Instance) -> bool {
        #[cfg(target_os = "linux")]
        {
            super::vulkan_icd::is_direct_driver_instance(instance)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = instance;
            false
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn try_with_features(_: rune_gpu::Instance, _: Option<&rune_gpu::Surface<'_>>, _: rune_gpu::Features) -> Result<Gpu, String> {
        Err("synchronous GPU initialization is unsupported on web; use App::run".into())
    }

    /// Returns a clone of Rune's persistent per-device Vulkan `wgpu::PipelineCache` when
    /// available (Android and Linux desktop Vulkan devices with `wgpu::Features::PIPELINE_CACHE`),
    /// so companion renderers such as `rune-fx` can share it. Call [`Self::note_pipeline_compiled`]
    /// or [`Self::flush_pipeline_cache`] after companion pipelines compile into it.
    pub fn pipeline_cache(&self) -> Option<rune_gpu::PipelineCache> {
        super::pipelines::cache::wgpu_pipeline_cache(&self.device)
    }

    /// Marks this device's persistent `wgpu::PipelineCache` dirty so the next post-present flush
    /// (or [`Self::flush_pipeline_cache`]) persists newly compiled companion pipelines.
    pub fn note_pipeline_compiled(&self) {
        super::pipelines::cache::note_pipeline_compiled(&self.device);
    }

    /// Marks this device's persistent `wgpu::PipelineCache` dirty and schedules an asynchronous
    /// single-flight save (skipped automatically when the serialized payload's BLAKE3 hash matches
    /// the last loaded or saved cache). No-op when pipeline caching is inactive.
    pub fn flush_pipeline_cache(&self) {
        self.note_pipeline_compiled();
        super::pipelines::cache::flush_pipeline_cache_async(&self.device);
    }

    pub fn headless() -> Gpu {
        Self::new(Self::instance(), None)
    }

    /// A headless GPU for tests. Returns `Some(gpu)` whenever a real adapter is available; when
    /// no adapter exists and `RUNE_ALLOW_NO_GPU=1` is set, prints one skip line and returns
    /// `None`. Without `RUNE_ALLOW_NO_GPU=1`, or on any other GPU error, panics like `headless`.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn test_headless() -> Option<Gpu> {
        Self::test_on(Self::instance())
    }

    /// Like `test_headless`, using `instance`.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn test_on(instance: rune_gpu::Instance) -> Option<Gpu> {
        match Self::try_new(instance, None) {
            Ok(gpu) => Some(gpu),
            Err(error) => {
                crate::gpu::skip_test_without_gpu(&error);
                None
            }
        }
    }

    /// Checks whether a real GPU adapter is available for tests that don't construct a `Gpu`
    /// directly (headless runs, `try_setup_on_with_fallback` tests). Returns `true` when an adapter
    /// exists; prints one skip line and returns `false` when none exists and `RUNE_ALLOW_NO_GPU=1`
    /// is set; panics otherwise.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn test_adapter_available() -> bool {
        static PROBE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
        let mut failure = None;
        let res = PROBE.get_or_init(|| {
            let mut instance = Self::instance();
            let app_choice = Self::evaluate_app_selector_unlocked(&instance);
            let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
            Self::pick_quiet_with_linux_gl_locked(&mut instance, None, false, false, app_choice)
                .map(|_| ())
                .map_err(crate::gpu::pick::PickError::into_message)
                .inspect_err(|error| failure = Some(error.clone()))
        });
        if let Some(error) = failure {
            crate::gpu::pick::report_failure(&error);
        }
        match res {
            Ok(()) => true,
            Err(error) => {
                crate::gpu::skip_test_without_gpu(error);
                false
            }
        }
    }

    /// Like `test_headless`, on wgpu's own backends (`Gpu::wgpu_instance`).
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn test_headless_wgpu() -> Option<Gpu> {
        Self::test_on(Self::wgpu_instance())
    }

    /// Like `test_headless`, requesting optional `wanted` features.
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn test_with_features(wanted: rune_gpu::Features) -> Option<Gpu> {
        match Self::try_with_features(Self::instance(), None, wanted) {
            Ok(gpu) => Some(gpu),
            Err(error) => {
                crate::gpu::skip_test_without_gpu(&error);
                None
            }
        }
    }

    /// A GPU on wgpu's noop backend, for non-pixel tests when `test-gpu-noop` is enabled.
    #[cfg(all(any(test, feature = "test-hooks"), feature = "test-gpu-noop"))]
    #[doc(hidden)] pub fn test_noop() -> Gpu {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())).unwrap();
        let (device, queue) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default())).unwrap();
        Gpu::from_device(instance, adapter, device, queue)
    }

    /// A real GPU when available, or wgpu's noop backend on a GPU-less host when both
    /// `RUNE_ALLOW_NO_GPU=1` and `test-gpu-noop` are active. Use only for CPU-side renderer,
    /// planner, or pool bookkeeping tests whose assertions never depend on backend validation,
    /// shader compilation, submission timing, or rendered pixels; use `test_headless` or
    /// `test_headless_wgpu` otherwise. Skips when `RUNE_ALLOW_NO_GPU=1` is set without
    /// `test-gpu-noop`; panics without `RUNE_ALLOW_NO_GPU=1`.
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn test_headless_or_noop() -> Option<Gpu> {
        match Self::try_new(Self::instance(), None) {
            Ok(gpu) => Some(gpu),
            Err(error) => {
                #[cfg(feature = "test-gpu-noop")]
                if crate::gpu::allow_no_gpu_tests() && crate::gpu::is_missing_adapter_error(&error) {
                    return Some(Self::test_noop());
                }
                crate::gpu::skip_test_without_gpu(&error);
                None
            }
        }
    }

    /// Without `VALIDATION_INDIRECT_CALL`: Rune issues no indirect draws or dispatches, and the
    /// validation pipeline wgpu would build for them costs every device a shader compile (about
    /// 40 ms on a Mac's first launch after an install or update). Indirect draws a compositor
    /// records on Rune's device still work; wgpu just doesn't check their argument buffers.
    pub fn instance() -> rune_gpu::Instance {
        #[cfg(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback")))]
        {
            #[cfg(feature = "metal-backend")]
            {
                if !crate::gpu::metal::enabled() {
                    wgpu_metal_fallback_disabled();
                }
                crate::gpu::metal::instance()
            }
            #[cfg(not(feature = "metal-backend"))]
            wgpu_metal_fallback_disabled()
        }
        #[cfg(not(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"))))]
        {
            #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
            if crate::gpu::metal::enabled() { return crate::gpu::metal::instance(); }
            Self::wgpu_instance()
        }
    }

    /// `instance`, or wgpu's when the native Metal backend is only the default and lacks one of
    /// the features a compositor wants (`Compositor::features`).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn instance_for(wanted: rune_gpu::Features) -> rune_gpu::Instance {
        #[cfg(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback")))]
        {
            let _ = wanted;
            Self::instance()
        }
        #[cfg(not(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"))))]
        if crate::gpu::backend::wgpu_for(wanted) { Self::wgpu_instance() } else { Self::instance() }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn current_instance_or(instance: rune_gpu::Instance, wanted: rune_gpu::Features) -> rune_gpu::Instance {
        if crate::gpu::health::instance_is_current(&instance) { instance } else { Self::instance_for(wanted) }
    }

    /// The default wgpu backends for this target: DX12 alone on Windows, all backends elsewhere.
    #[cfg_attr(any(all(target_arch = "wasm32", not(any(test, feature = "test-hooks"))), all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"), not(any(test, feature = "test-hooks")))), allow(dead_code))]
    #[doc(hidden)] pub const fn default_backends() -> rune_gpu::Backends {
        crate::gpu::backend::default_wgpu_backends()
    }

    /// Active wgpu backends honoring `RUNE_GPU_BACKEND=gl` / `gles` on Linux and Android.
    #[doc(hidden)] pub fn active_backends() -> rune_gpu::Backends {
        crate::gpu::backend::active_wgpu_backends()
    }

    /// wgpu's own backends: DX12 alone on Windows (direct composition transparency, avoiding
    /// broken vendor Vulkan ICDs, Hex #662; WARP covers hardware-less hosts), Vulkan-only on Linux
    /// by default so healthy Vulkan hosts never load `libEGL` (with lazy GL fallback or explicit
    /// `RUNE_GPU_BACKEND=gl`), and active backends elsewhere.
    #[doc(hidden)] pub fn wgpu_instance() -> rune_gpu::Instance {
        #[cfg(all(target_vendor = "apple", not(any(feature = "wgpu-metal-fallback", test, feature = "test-hooks"))))]
        {
            wgpu_metal_fallback_disabled()
        }
        #[cfg(not(all(target_vendor = "apple", not(any(feature = "wgpu-metal-fallback", test, feature = "test-hooks")))))]
        {
            #[cfg(target_os = "windows")]
            let instance = {
                // Windows uses DX12 exclusively (`active_backends() == Backends::DX12`), so instance
                // creation never touches Vulkan loaders or D3D12 device-removal serialization. Keep
                // both `GPU_INIT` and `MADE_INSTANCES` unlocked across `wgpu::Instance::new` so
                // `wgpu-hal` `log::*` callbacks and diagnostic hooks never run under internal GPU locks.
                let instance = Self::wgpu_instance_on(Self::active_backends(), false);
                crate::marks::mark("gpu.instance");
                crate::gpu::dx12_compiler::flush_fallback_notice();
                instance
            };
            #[cfg(not(target_os = "windows"))]
            let instance = {
                let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
                Self::wgpu_instance_on(
                    Self::active_backends(),
                    Self::direct_vulkan_bypassed() || crate::gpu::power::preferred().is_some() || crate::gpu::selector::is_set(),
                )
            };
            instance
        }
    }

    /// Cached wgpu instance for a specific backend mask, keyed by `(backends, display_gen)` so
    /// Vulkan and lazy GL instances never collide on Linux or Android.
    #[cfg(any(target_os = "android", target_os = "linux"))]
    #[doc(hidden)] pub fn wgpu_instance_for(backends: rune_gpu::Backends) -> rune_gpu::Instance {
        let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
        Self::wgpu_instance_on(backends, false)
    }

    /// Cached adapter device type (avoids per-frame `adapter.get_info()` String clones).
    #[cfg_attr(
        not(any(test, feature = "test-hooks", all(target_os = "windows", feature = "windows-system-material"))),
        allow(dead_code)
    )]
    #[inline]
    #[doc(hidden)] pub fn device_type(&self) -> rune_gpu::DeviceType {
        self.cached_meta().device_type
    }

    /// Monotonic GPU selection/creation policy epoch active when this device was created.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn policy_epoch(&self) -> u64 { self.policy_epoch }

    /// Cached 2D texture dimension limit (avoids per-frame `device.limits()` struct copies).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn max_texture_dimension_2d(&self) -> u32 {
        self.cached_meta().max_texture_dim_2d
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    fn cached_meta(&self) -> CachedGpuMeta {
        let key = self.device_key.as_u64();
        GPU_META_CACHE.with(|cache| {
            if let Some(meta) = cache.borrow().get(key) {
                return meta;
            }
            let meta = CachedGpuMeta {
                device_type: self.adapter.get_info().device_type,
                max_texture_dim_2d: self.device.limits().max_texture_dimension_2d,
            };
            cache.borrow_mut().insert(key, meta);
            meta
        })
    }

    /// An unlimited wgpu instance with every installed Vulkan driver and GL fallback loaded.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn wgpu_instance_unlimited() -> rune_gpu::Instance {
        #[cfg(target_os = "linux")]
        {
            let _serial = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
            Self::wgpu_instance_on(Self::active_backends(), true)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::wgpu_instance()
        }
    }

    /// One instance per (backends, display-handle, direct-vs-unlimited scope) for the process.
    fn wgpu_instance_on(backends: rune_gpu::Backends, unlimited_vulkan: bool) -> rune_gpu::Instance {
        #[cfg(all(target_vendor = "apple", not(any(feature = "wgpu-metal-fallback", test, feature = "test-hooks"))))]
        {
            let _ = (backends, unlimited_vulkan);
            wgpu_metal_fallback_disabled()
        }
        #[cfg(all(not(target_arch = "wasm32"), not(all(target_vendor = "apple", not(any(feature = "wgpu-metal-fallback", test, feature = "test-hooks"))))))]
        {
            policy::cached_wgpu_instance(backends, unlimited_vulkan, || Self::new_wgpu_instance(backends, unlimited_vulkan))
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = unlimited_vulkan;
            // With `wgpu/webgl`, wgpu's wasm handles are single-threaded (`!Send + !Sync`), so
            // keep the per-backend instance cache in thread-local storage.
            thread_local! {
                static MADE: std::cell::RefCell<Vec<(rune_gpu::Backends, rune_gpu::Instance)>> = const { std::cell::RefCell::new(Vec::new()) };
            }
            MADE.with(|made| {
                let mut made = made.borrow_mut();
                if let Some((_, instance)) = made.iter().find(|(b, _)| *b == backends) {
                    return instance.clone();
                }
                let (instance, _) = Self::new_wgpu_instance(backends, false);
                made.push((backends, instance.clone()));
                instance
            })
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    #[cfg_attr(all(target_vendor = "apple", not(any(feature = "wgpu-metal-fallback", test, feature = "test-hooks"))), allow(dead_code))]
    fn new_wgpu_instance(backends: rune_gpu::Backends, unlimited_vulkan: bool) -> (rune_gpu::Instance, bool) {
        #[cfg(target_os = "linux")]
        {
            let probe = if backends.contains(rune_gpu::Backends::VULKAN) { rune_gpu::Backends::VULKAN } else { backends };
            super::vulkan_icd::create_linux_instance(
                backends,
                unlimited_vulkan || Self::direct_vulkan_bypassed(),
                |allow_noncompliant| Self::instance_descriptor(rune_gpu::Backends::VULKAN, allow_noncompliant),
                || {
                    Self::select_wgpu_instance(
                        |allow_noncompliant| rune_gpu::Instance::new(Self::instance_descriptor(backends, allow_noncompliant)),
                        |instance| !rune_core::task::block_on(instance.enumerate_adapters(probe)).is_empty(),
                    )
                },
            )
        }
        #[cfg(target_os = "windows")]
        {
            let instance = crate::gpu::dx12_compiler::create_with_fxc_fallback(
                Self::dx12_compiler(),
                |compiler| {
                    let mut desc = Self::instance_descriptor(backends, false);
                    desc.backend_options.dx12.shader_compiler = compiler;
                    rune_gpu::Instance::new(desc)
                },
                crate::gpu::dx12_compiler::instance_has_dx12,
                crate::gpu::dx12_compiler::latch_fxc_fallback,
            );
            (instance, false)
        }
        #[cfg(all(target_vendor = "apple", not(any(feature = "wgpu-metal-fallback", test, feature = "test-hooks"))))]
        {
            let _ = (backends, unlimited_vulkan);
            wgpu_metal_fallback_disabled()
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows", all(target_vendor = "apple", not(any(feature = "wgpu-metal-fallback", test, feature = "test-hooks"))))))]
        {
            (rune_gpu::Instance::new(Self::instance_descriptor(backends, false)), false)
        }
    }

    /// Builds a `wgpu::InstanceDescriptor` for `backends`. Strips `VALIDATION_INDIRECT_CALL`
    /// everywhere and strips `DEBUG` by default on Android (unless opted back in via `WGPU_DEBUG`
    /// or `WGPU_INSTANCE_FLAGS`) so Android debug APKs do not enable `VK_EXT_debug_utils` and
    /// crash in drivers' `vkSetDebugUtilsObjectNameEXT` (#6788). Desktop and Web `InstanceFlags`
    /// remain unchanged from wgpu's build-config defaults. When `allow_noncompliant` is true,
    /// `ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER` is set so Vulkan drivers reporting conformance
    /// version `0.0.0.0` (such as Mesa Honeykrisp/Aurora on Apple silicon Linux) are enumerated.
    #[cfg_attr(all(target_vendor = "apple", not(feature = "wgpu-metal-fallback"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub fn instance_descriptor(
        backends: rune_gpu::Backends,
        allow_noncompliant: bool,
    ) -> rune_gpu::InstanceDescriptor {
        let mut descriptor = policy::base_instance_descriptor(backends);
        descriptor.backends = backends;
        #[cfg(target_os = "android")]
        let (wgpu_debug, wgpu_instance_flags) = (
            crate::env::var("WGPU_DEBUG"),
            crate::env::var("WGPU_INSTANCE_FLAGS"),
        );
        #[cfg(not(target_os = "android"))]
        let (wgpu_debug, wgpu_instance_flags): (Option<String>, Option<String>) = (None, None);
        descriptor.flags = policy::resolve_instance_flags(
            descriptor.flags,
            cfg!(target_os = "android"),
            allow_noncompliant,
            wgpu_debug.as_deref(),
            wgpu_instance_flags.as_deref(),
        );
        // An HWND's DXGI swapchain is opaque only; DirectComposition composites alpha on every GPU.
        // Honour `WGPU_DX12_PRESENTATION_SYSTEM` (`hwnd` enables RenderDoc and Wine/Proton).
        descriptor.backend_options.dx12.presentation_system = Self::dx12_swapchain_kind();
        // A window waits for room in its swap chain itself, in the loop rather than in
        // `acquire` (`window::slot`).
        descriptor.backend_options.dx12.latency_waitable_object = rune_gpu::Dx12UseFrameLatencyWaitableObject::DontWait;
        // Shipped `dxcompiler.dll` beside the executable by full path, else FXC (`d3dcompiler_47.dll`).
        descriptor.backend_options.dx12.shader_compiler = Self::dx12_compiler();
        descriptor
    }

    /// Builds a conformant-only instance first and returns it whenever it sees at least one
    /// adapter, so machines with a conformant adapter never expose non-conformant drivers. Only
    /// when the conformant instance finds no adapters at all does it retry with
    /// `ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER` (Apple silicon Linux Asahi/Aurora Honeykrisp).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    #[doc(hidden)] pub fn select_wgpu_instance<I>(
        mut build: impl FnMut(bool) -> I,
        mut has_adapters: impl FnMut(&I) -> bool,
    ) -> I {
        let compliant = build(false);
        if has_adapters(&compliant) {
            return compliant;
        }
        let noncompliant = build(true);
        if has_adapters(&noncompliant) {
            return noncompliant;
        }
        compliant
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CachedGpuMeta {
    #[doc(hidden)] pub device_type: rune_gpu::DeviceType,
    max_texture_dim_2d: u32,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct GpuMetaCache {
    slots: [Option<(u64, CachedGpuMeta)>; 4],
    next_evict: usize,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl GpuMetaCache {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { slots: [None; 4], next_evict: 0 }
    }

    #[inline]
    #[doc(hidden)] pub fn get(&self, key: u64) -> Option<CachedGpuMeta> {
        for slot in &self.slots {
            if let Some((k, meta)) = *slot
                && k == key
            {
                return Some(meta);
            }
        }
        None
    }

    fn insert(&mut self, key: u64, meta: CachedGpuMeta) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.is_none() || matches!(s, Some((k, _)) if *k == key)) {
            *slot = Some((key, meta));
            return;
        }
        let idx = self.next_evict % self.slots.len();
        self.next_evict = self.next_evict.wrapping_add(1);
        self.slots[idx] = Some((key, meta));
    }
}

rune_core::tls::thread_local! {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    static GPU_META_CACHE: std::cell::RefCell<GpuMetaCache> =
        const { std::cell::RefCell::new(GpuMetaCache::new()) };
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn emit_device_fallbacks(pending: Vec<(rune_core::diagnostic::DiagnosticCode, String)>) {
    use rune_core::diagnostic::{DiagnosticSeverity::Degraded, DiagnosticSubsystem::Gpu};
    for (code, message) in pending { rune_core::diagnostic::emit(Gpu, Degraded, code, None, &message); }
}


#[cfg(test)]
mod meta_tests {
    use super::{CachedGpuMeta, GpuMetaCache};

    #[test]
    fn gpu_meta_cache_handles_zero_key_updates_and_bounded_eviction() {
        let mut cache = GpuMetaCache::new();
        let m0 = CachedGpuMeta { device_type: rune_gpu::DeviceType::DiscreteGpu, max_texture_dim_2d: 16_384 };
        let m1 = CachedGpuMeta { device_type: rune_gpu::DeviceType::IntegratedGpu, max_texture_dim_2d: 8_192 };
        assert_eq!(cache.get(0), None);
        cache.insert(0, m0);
        assert_eq!(cache.get(0), Some(m0), "DeviceKey(0) must cache cleanly");
        cache.insert(1, m1);
        cache.insert(2, m0);
        cache.insert(3, m1);
        assert_eq!(cache.get(0), Some(m0));
        assert_eq!(cache.get(3), Some(m1));
        let m4 = CachedGpuMeta { device_type: rune_gpu::DeviceType::Cpu, max_texture_dim_2d: 4_096 };
        cache.insert(4, m4);
        assert_eq!(cache.get(4), Some(m4));
        assert_eq!(cache.get(0), None, "round-robin eviction replaces oldest slot");
    }
}
