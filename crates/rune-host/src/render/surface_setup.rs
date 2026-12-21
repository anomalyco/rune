//! Surface-configuring GPU acquisition with adapter fallback (`rune_gpu::fallback`).
//!
//! Picks (or takes a prewarmed) GPU, creates a surface, and runs the caller's configuration/setup
//! closure on it. When device creation, surface configuration, or last-resort shader compilation
//! fails with a fallback-eligible `rune_gpu::fallback::Failure`, drops the failed surface and
//! device, creates a fresh surface, and walks remaining adapters (other hardware first,
//! software/WARP last; a named adapter is never replaced).

use super::Gpu;
#[cfg(not(target_arch = "wasm32"))]
use super::{Renderer, gpu_events, prewarm};

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod fallback;

/// Failure from configuring or setting up a surface on a candidate GPU (`Gpu::for_surface_setup`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct SurfaceSetupError {
    pub kind: rune_gpu::fallback::Failure,
    pub message: String,
}

/// Failure from hardware-aware surface setup (`Gpu::for_surface_setup_with_requirement`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SurfaceSetupFailure {
    /// `hardware_only` was requested (under `Policy::Automatic`) and only software adapters
    /// qualified; rejected before `request_device` and shader compilation.
    NoHardwareAdapter(String),
    /// Surface or adapter setup failed for another reason.
    Error(SurfaceSetupError),
}

#[cfg(not(target_arch = "wasm32"))]
impl SurfaceSetupFailure {
    #[doc(hidden)] pub fn into_error(self) -> SurfaceSetupError {
        match self {
            Self::NoHardwareAdapter(message) => SurfaceSetupError { kind: crate::gpu::fallback::Failure::DeviceCreate, message },
            Self::Error(err) => err,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl From<SurfaceSetupError> for SurfaceSetupFailure {
    fn from(err: SurfaceSetupError) -> Self { Self::Error(err) }
}

impl SurfaceSetupError {
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn unsupported(message: impl Into<String>) -> Self {
        Self::unsupported_inner(message.into())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    fn unsupported_inner(message: String) -> Self {
        Self { kind: rune_gpu::fallback::Failure::SurfaceUnsupported, message }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn device_lost(message: impl Into<String>) -> Self {
        Self::device_lost_inner(message.into())
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    fn device_lost_inner(message: String) -> Self {
        Self { kind: rune_gpu::fallback::Failure::DeviceLost, message }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn from_configure(prefix: &str, error: crate::window::ConfigureError) -> Self {
        let message = if prefix.is_empty() {
            error.message
        } else {
            format!("{prefix}: {}", error.message)
        };
        Self { kind: error.kind.into(), message }
    }

    #[doc(hidden)] pub fn from_shader(error: super::ShaderError) -> Self {
        Self { kind: error.kind.into(), message: error.message }
    }
}

/// Appends the explicit DX12 HWND presentation hint when a DirectComposition failure reaches a
/// window error under Wine or Proton. Never switches presentation automatically, and never probes
/// Wine on the happy path.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn append_wine_hwnd_hint(
    message: String,
    swapchain: rune_gpu::Dx12SwapchainKind,
    under_wine: bool,
) -> String {
    if swapchain == rune_gpu::Dx12SwapchainKind::DxgiFromVisual && under_wine {
        format!(
            "{message}; under Wine/Proton without DirectComposition, set WGPU_DX12_PRESENTATION_SYSTEM=hwnd"
        )
    } else {
        message
    }
}

/// Looks up `wine_get_version` in `ntdll.dll` only on DirectComposition error paths (never at
/// launch) and appends the `WGPU_DX12_PRESENTATION_SYSTEM=hwnd` hint when running under Wine.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn with_wine_hwnd_hint(message: String) -> String {
    let swapchain = Gpu::dx12_swapchain_kind();
    if swapchain != rune_gpu::Dx12SwapchainKind::DxgiFromVisual {
        return message;
    }
    append_wine_hwnd_hint(message, swapchain, crate::platform::win32::running_under_wine())
}

/// Formats a `SurfaceSetupError` for a window error path, appending the Wine HWND hint only when
/// `Surface::configure` was refused on `DxgiFromVisual` under Wine/Proton.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn format_window_setup_error(err: SurfaceSetupError) -> String {
    #[cfg(target_os = "windows")]
    if err.kind == crate::gpu::fallback::Failure::SurfaceRefused {
        return with_wine_hwnd_hint(err.message);
    }
    err.message
}

/// How GPU setup recovers when the initial `wgpu::Instance` has no working adapter.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub enum InstanceFallback {
    /// Linux single-driver Vulkan widened to all installed drivers: keep `tried` so the failed
    /// driver is skipped.
    Widen(rune_gpu::Instance),
    /// Apple native Metal backend could not initialize on this driver (for example, no
    /// `MTLSharedEvent`): switch to wgpu's instance and pick/enumerate fresh without excluding
    /// the same GPU name.
    #[cfg_attr(all(target_vendor = "apple", not(any(test, feature = "test-hooks"))), allow(dead_code))]
    SwitchBackend(rune_gpu::Instance),
}

impl Gpu {
    /// Latches direct Linux Vulkan driver loading as bypassed, logs once for this switch, and
    /// returns the cached unlimited `wgpu::Instance` with all installed drivers.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn widen_to_unlimited_instance(reason: &str) -> rune_gpu::Instance {
        Self::mark_direct_vulkan_bypassed();
        let msg = format!(
            "direct Vulkan driver could not draw this surface ({reason}); retrying with all installed Vulkan drivers"
        );
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Gpu,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::GpuDirectVulkanFallback,
            None,
            &msg,
        );
        Self::wgpu_instance_unlimited()
    }

    /// Latches Rune's native Metal backend unavailable on this host, logs once, and returns the
    /// cached wgpu `wgpu::Instance`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn fallback_from_native_metal(reason: &str) -> rune_gpu::Instance {
        #[cfg(any(test, feature = "test-hooks"))]
        if super::shader_check::refuse_classic() {
            return Self::wgpu_instance();
        }
        crate::gpu::backend::mark_metal_unavailable(reason);
        Self::wgpu_instance()
    }

    /// Whether `kind` permits switching from Rune's native Metal backend to an alternate GPU
    /// backend instance. Always `false` on Apple because `wgpu` is retired (`wgpu-metal-fallback`
    /// is a deprecated no-op alias), so switching would retry the same Metal instance.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub const fn allows_native_metal_backend_switch(
        is_apple: bool,
        can_switch_backend: bool,
        kind: crate::gpu::fallback::Failure,
    ) -> bool {
        use crate::gpu::fallback::Failure;
        !is_apple
            && can_switch_backend
            && matches!(
                kind,
                Failure::DeviceCreate
                    | Failure::SurfaceUnsupported
                    | Failure::SurfaceRefused
                    | Failure::ShaderRejected
            )
    }

    /// Whether exhausting the adapter fallback chain on Apple should latch Rune's native Metal
    /// backend unavailable process-wide.
    ///
    /// Returns `true` only when every enumerated adapter on a native Metal instance failed
    /// `request_device` under an automatic (unpinned, non-terminal) policy. Adapter-selection
    /// failures (such as a missing `WGPU_ADAPTER_NAME` or `GpuLossPolicy::Terminal`), pinned
    /// adapters, and post-device or transient failures never latch.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub const fn should_latch_metal_unavailable(
        is_apple: bool,
        is_native_metal: bool,
        policy: crate::gpu::fallback::Policy,
        exhausted_adapters: bool,
        all_device_create_failed: bool,
        kind: crate::gpu::fallback::Failure,
    ) -> bool {
        use crate::gpu::fallback::{Failure, Policy};
        is_apple
            && is_native_metal
            && matches!(policy, Policy::Automatic)
            && exhausted_adapters
            && all_device_create_failed
            && matches!(kind, Failure::DeviceCreate)
    }

    /// Whether `candidates` is non-empty, every pair of candidates has a distinct
    /// [`crate::gpu::fallback::Candidate::same_adapter`] identity, and every candidate was tried.
    ///
    /// Fails closed when two enumerated adapters share the same `same_adapter` identity (for
    /// example, identical-model Metal GPUs without distinct PCI IDs), because `order_fallbacks`
    /// and `first_candidate` deduplicate by `same_adapter` and cannot prove every device was tried.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn all_distinct_candidates_tried(
        candidates: &[crate::gpu::fallback::Candidate],
        tried: &[crate::gpu::fallback::Candidate],
    ) -> bool {
        !candidates.is_empty()
            && tried.len() == candidates.len()
            && candidates.iter().enumerate().all(|(i, candidate)| {
                !candidates[i + 1..].iter().any(|other| candidate.same_adapter(other))
                    && tried.iter().any(|seen| seen.same_adapter(candidate))
            })
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn next_instance_fallback(
        can_switch_backend: bool,
        can_widen: bool,
        kind: crate::gpu::fallback::Failure,
        reason: &str,
    ) -> Option<InstanceFallback> {
        #[cfg(not(target_vendor = "apple"))]
        if Self::allows_native_metal_backend_switch(false, can_switch_backend, kind) {
            return Some(InstanceFallback::SwitchBackend(Self::fallback_from_native_metal(reason)));
        }
        #[cfg(target_vendor = "apple")]
        let _ = (can_switch_backend, kind);
        if can_widen {
            return Some(InstanceFallback::Widen(Self::widen_to_unlimited_instance(reason)));
        }
        None
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn instance_fallback(
        instance: &rune_gpu::Instance,
    ) -> impl FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback> + use<> {
        Self::instance_fallback_with_policy(instance, true)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn instance_fallback_with_policy(
        instance: &rune_gpu::Instance,
        allow_software_gl: bool,
    ) -> impl FnMut(crate::gpu::fallback::Failure, bool, &str) -> Option<InstanceFallback> + use<> {
        let can_switch = crate::gpu::backend::native_instance(instance);
        let can_widen = Self::is_direct_driver_instance(instance);
        #[cfg(target_os = "linux")]
        let can_switch_gl = !can_widen && crate::gpu::backend::linux_lazy_gl_enabled() && Self::is_cached_vulkan_instance(instance);
        #[cfg(not(target_os = "linux"))]
        let _ = allow_software_gl;
        move |kind, allow_widen, reason| {
            let next = Self::next_instance_fallback(can_switch, can_widen && allow_widen, kind, reason);
            #[cfg(target_os = "linux")]
            return next.or_else(|| Self::linux_gl_instance_fallback(can_switch_gl, allow_widen, allow_software_gl, kind));
            #[cfg(not(target_os = "linux"))]
            next
        }
    }

    /// Picks (or takes a prewarmed) GPU, creates a surface via `make_surface`, and runs `setup`
    /// (typically configuring the surface and building or retargeting the `Renderer`). When a
    /// prewarmed GPU is available, its already-compiled `Renderer` is handed to `setup` so a
    /// matching format does no extra shader work.
    ///
    /// Launch speed: when the prewarmed GPU or first picked adapter succeeds, no other adapters
    /// are enumerated, `make_surface` is called once, and no fallback instance is created.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn for_surface_setup<'w, T>(
        wanted: rune_gpu::Features,
        translucent: bool,
        make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        Self::for_surface_setup_with_latch(None, wanted, translucent, make_surface, setup)
    }

    /// Like [`Self::for_surface_setup`], but honors a `GpuLossPolicy::Terminal` latch: refuses
    /// immediately if already failed, checks the latch again right after `prewarm::take()` (so a
    /// parked warm device that died while waiting trips the owner's latch and never falls back to
    /// creating a replacement device), and disables adapter fallback under `Terminal`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn for_surface_setup_with_latch<'w, T>(
        latch: Option<&std::sync::Arc<super::loss_latch::GpuLossLatch>>,
        wanted: rune_gpu::Features,
        translucent: bool,
        make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        Self::for_surface_setup_with_latch_policy(latch, wanted, translucent, true, make_surface, setup)
    }

    /// Like [`Self::for_surface_setup_with_latch`], also gating Linux lazy software-GL rescue on
    /// `allow_software_gl`.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn take_prewarm_with_latch(
        latch: Option<&std::sync::Arc<super::loss_latch::GpuLossLatch>>,
    ) -> Result<Option<(Gpu, Renderer)>, SurfaceSetupError> {
        if let Some(err) = apple_unavailable_backend_error() {
            return Err(err);
        }
        if let Some(latch) = latch && latch.is_failed() {
            return Err(SurfaceSetupError::device_lost(
                latch.reason().unwrap_or_else(|| "the GPU device was lost".into()),
            ));
        }
        let early = prewarm::take();
        if let Some(latch) = latch && latch.is_failed() {
            drop(early);
            return Err(SurfaceSetupError::device_lost(
                latch.reason().unwrap_or_else(|| "the warmed GPU device was lost".into()),
            ));
        }
        Ok(early)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn for_surface_setup_with_latch_policy<'w, T>(
        latch: Option<&std::sync::Arc<super::loss_latch::GpuLossLatch>>,
        wanted: rune_gpu::Features,
        translucent: bool,
        allow_software_gl: bool,
        make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        let early = Self::take_prewarm_with_latch(latch)?;
        Self::for_surface_setup_from_policy(
            early,
            latch.is_none(),
            wanted,
            translucent,
            allow_software_gl,
            make_surface,
            setup,
        )
    }

    /// Like [`Self::for_surface_setup`], on a caller-supplied `wgpu::Instance` (such as
    /// `Gpu::wgpu_dx12_hwnd_instance` when Windows DirectComposition initialization fails and
    /// handover falls back to a plain HWND swap chain while keeping hardware-first adapter
    /// selection and the normal fallback chain). Never takes a prewarmed GPU from another
    /// instance and never replaces the caller's instance with `Self::instance_for`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn for_surface_setup_with_requirement<'w, T>(
        wanted: rune_gpu::Features, translucent: bool, hardware_only: bool,
        mut make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupFailure> {
        let early = Self::take_prewarm_with_latch(None)?;
        let mut out = None;
        let mut cb = fallback::SurfaceCallbacks { make: &mut make_surface, setup: &mut |gpu, s, e| { out = Some(setup(gpu, s, e)?); Ok(()) } };
        let policy = fallback::SetupPolicy { wanted, translucent, allow_software_gl: true, hardware_only };
        let (gpu, surface) = Self::for_surface_setup_from_policy_dyn(early, true, policy, &mut cb)?;
        Ok((gpu, surface, out.expect("surface setup returned Ok without producing output")))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn for_surface_setup_on_with_requirement<'w, T>(
        instance: rune_gpu::Instance, wanted: rune_gpu::Features, translucent: bool, hardware_only: bool,
        mut make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupFailure> {
        let initial_surface = make_surface(&instance).map_err(|message| SurfaceSetupError {
            kind: crate::gpu::fallback::Failure::SurfaceCreate, message,
        })?;
        let mut out = None;
        let mut cb = fallback::SurfaceCallbacks { make: &mut make_surface, setup: &mut |gpu, s, e| { out = Some(setup(gpu, s, e)?); Ok(()) } };
        let policy = fallback::SetupPolicy { wanted, translucent, allow_software_gl: true, hardware_only };
        let (gpu, surface) = Self::finish_surface_setup_on_dyn(instance, initial_surface, true, false, policy, &mut cb)?;
        Ok((gpu, surface, out.expect("surface setup returned Ok without producing output")))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub fn for_surface_setup_on<'w, T>(
        instance: rune_gpu::Instance, wanted: rune_gpu::Features, translucent: bool,
        make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        Self::for_surface_setup_on_with_requirement(instance, wanted, translucent, false, make_surface, setup)
            .map_err(SurfaceSetupFailure::into_error)
    }

    /// Picks a headless GPU and runs `setup` (typically building a `Renderer`), walking remaining
    /// adapters (other hardware first, software/WARP last) when `setup` fails with a
    /// fallback-eligible failure such as `Failure::ShaderRejected`.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn for_headless_setup<T>(
        wanted: rune_gpu::Features,
        setup: impl FnMut(&Gpu) -> Result<T, SurfaceSetupError>,
    ) -> Result<(std::sync::Arc<Gpu>, T), SurfaceSetupError> {
        Self::for_headless_setup_with_policy(wanted, true, setup)
    }

    /// Like [`Self::for_headless_setup`], gating Linux lazy software-GL rescue on
    /// `allow_software_gl` so callers with a `CpuPainter` fallback reject software GL under
    /// automatic selection while preserving hardware Vulkan, hardware GL, `lavapipe`, and WARP.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn for_headless_setup_with_policy<T>(
        wanted: rune_gpu::Features,
        allow_software_gl: bool,
        mut setup: impl FnMut(&Gpu) -> Result<T, SurfaceSetupError>,
    ) -> Result<(std::sync::Arc<Gpu>, T), SurfaceSetupError> {
        if let Some(err) = apple_unavailable_backend_error() {
            return Err(err);
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if wanted.is_empty() {
            use std::sync::{Arc, Mutex};
            static SHARED_TEST_HEADLESS_GPU: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);
            static SHARED_TEST_HEADLESS_INIT: Mutex<()> = Mutex::new(());
            let compatible = |gpu: &Arc<Gpu>| {
                !gpu.is_lost()
                    && (allow_software_gl
                        || gpu.backend() != rune_gpu::Backend::Gl
                        || !crate::gpu::pick::is_software_info(&gpu.adapter.get_info()))
            };
            let take_cached = || {
                SHARED_TEST_HEADLESS_GPU
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .filter(|gpu| compatible(gpu))
                    .cloned()
            };
            let clear_if_same = |failed: &Arc<Gpu>| {
                let mut slot = SHARED_TEST_HEADLESS_GPU
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if slot.as_ref().is_some_and(|existing| Arc::ptr_eq(existing, failed)) {
                    *slot = None;
                }
            };
            if let Some(gpu) = take_cached() {
                if let Ok(value) = setup(&gpu) {
                    return Ok((gpu, value));
                }
                clear_if_same(&gpu);
            } else {
                let _init_guard = SHARED_TEST_HEADLESS_INIT
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(gpu) = take_cached() {
                    drop(_init_guard);
                    if let Ok(value) = setup(&gpu) {
                        return Ok((gpu, value));
                    }
                    clear_if_same(&gpu);
                } else {
                    let instance = Self::instance_for(wanted);
                    let fallback = Self::instance_fallback_with_policy(&instance, allow_software_gl);
                    let (gpu, (), value) = Self::try_setup_on_with_fallback_inner(
                        instance,
                        (),
                        None,
                        false,
                        wanted,
                        false,
                        allow_software_gl,
                        |_| Ok(()),
                        fallback,
                        |_| None,
                        |gpu, _| setup(gpu),
                    )?;
                    let gpu = Arc::new(gpu);
                    if !gpu.is_lost() {
                        let mut slot = SHARED_TEST_HEADLESS_GPU
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if slot.as_ref().is_none_or(|existing| existing.is_lost()) {
                            *slot = Some(Arc::clone(&gpu));
                        }
                    }
                    return Ok((gpu, value));
                }
            }
        }
        let instance = Self::instance_for(wanted);
        let fallback = Self::instance_fallback_with_policy(&instance, allow_software_gl);
        let (gpu, (), value) = Self::try_setup_on_with_fallback_inner(
            instance,
            (),
            None,
            false,
            wanted,
            false,
            allow_software_gl,
            |_| Ok(()),
            fallback,
            |_| None,
            |gpu, _| setup(gpu),
        )?;
        Ok((std::sync::Arc::new(gpu), value))
    }

    /// Picks a software adapter (`DeviceType::Cpu`, e.g. DX12 WARP on Windows) for repeated
    /// hardware device-loss fallback, creates a surface via `make_surface`, and runs `setup`.
    /// Never uses a prewarmed hardware GPU and never falls back to a hardware adapter.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn for_surface_setup_software_dyn<'w>(
        wanted: rune_gpu::Features,
        make_surface: &mut dyn FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        setup: &mut dyn FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<(), SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>), SurfaceSetupError> {
        if let Some(err) = apple_unavailable_backend_error() {
            return Err(err);
        }
        let instance = Self::instance_for(wanted);
        #[cfg(target_os = "linux")]
        {
            use crate::gpu::fallback::{Failure, Policy};
            let is_direct = Self::is_direct_driver_instance(&instance);
            let mut can_switch_gl = crate::gpu::backend::linux_lazy_gl_enabled()
                && Self::is_cached_vulkan_instance(&instance);
            let mut first_err = match Self::for_surface_setup_software_on_dyn(
                instance,
                wanted,
                make_surface,
                setup,
            ) {
                Ok(ok) => return Ok(ok),
                Err(err) => err,
            };
            let retryable = |kind| {
                matches!(
                    kind,
                    Failure::SurfaceCreate | Failure::DeviceCreate | Failure::SurfaceUnsupported
                )
            };
            if is_direct && Self::env_fallback_policy() == Policy::Automatic && retryable(first_err.kind) {
                let unlimited = Self::widen_to_unlimited_instance(&first_err.message);
                can_switch_gl = crate::gpu::backend::linux_lazy_gl_enabled()
                    && Self::is_cached_vulkan_instance(&unlimited);
                match Self::for_surface_setup_software_on_dyn(
                    unlimited,
                    wanted,
                    make_surface,
                    setup,
                ) {
                    Ok(ok) => return Ok(ok),
                    Err(err) => first_err = err,
                }
            }
            if can_switch_gl && retryable(first_err.kind) {
                let gl = Self::wgpu_instance_for(rune_gpu::Backends::GL);
                return Self::for_surface_setup_software_on_dyn(gl, wanted, make_surface, setup);
            }
            Err(first_err)
        }
        #[cfg(not(target_os = "linux"))]
        Self::for_surface_setup_software_on_dyn(instance, wanted, make_surface, setup)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn for_surface_setup_software_on_dyn<'w>(
        instance: rune_gpu::Instance,
        wanted: rune_gpu::Features,
        make_surface: &mut dyn FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        setup: &mut dyn FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<(), SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>), SurfaceSetupError> {
        use crate::gpu::fallback::Failure;
        let surface = make_surface(&instance)
            .map_err(|message| SurfaceSetupError { kind: Failure::SurfaceCreate, message })?;
        gpu_events::starting();
        let (gpu, surface, ()) = Self::try_software_setup_on(
            instance,
            surface,
            wanted,
            |s| Some(s),
            |gpu, surface| setup(gpu, surface, None),
        )?;
        Self::log_surface_gpu(&gpu);
        Ok((gpu, surface))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn for_surface_setup_software<'w, T>(
        wanted: rune_gpu::Features,
        mut make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        let mut out = None;
        let (gpu, surface) = Self::for_surface_setup_software_dyn(
            wanted,
            &mut make_surface,
            &mut |gpu, surface, early| {
                out = Some(setup(gpu, surface, early)?);
                Ok(())
            },
        )?;
        Ok((gpu, surface, out.expect("software surface setup returned Ok without producing output")))
    }

    /// Like [`Self::for_surface_setup_software`], on a caller-supplied `wgpu::Instance` (such as
    /// `Gpu::wgpu_dx12_hwnd_instance` for Windows WARP plain-HWND swap chains).
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn for_surface_setup_software_on<'w, T>(
        instance: rune_gpu::Instance,
        wanted: rune_gpu::Features,
        mut make_surface: impl FnMut(&rune_gpu::Instance) -> Result<rune_gpu::Surface<'w>, String>,
        mut setup: impl FnMut(&Gpu, &rune_gpu::Surface<'w>, Option<Renderer>) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, rune_gpu::Surface<'w>, T), SurfaceSetupError> {
        let mut out = None;
        let (gpu, surface) = Self::for_surface_setup_software_on_dyn(
            instance,
            wanted,
            &mut make_surface,
            &mut |gpu, surface, early| {
                out = Some(setup(gpu, surface, early)?);
                Ok(())
            },
        )?;
        Ok((gpu, surface, out.expect("software surface setup returned Ok without producing output")))
    }

    /// Parameterized software-adapter setup helper so offscreen GPU tests can verify software
    /// fallback without opening a native window.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn try_software_setup_on<S, T>(
        instance: rune_gpu::Instance,
        surface: S,
        wanted: rune_gpu::Features,
        surface_ref: impl Fn(&S) -> Option<&rune_gpu::Surface<'_>>,
        mut setup: impl FnMut(&Gpu, &S) -> Result<T, SurfaceSetupError>,
    ) -> Result<(Gpu, S, T), SurfaceSetupError> {
        let adapter = Self::pick_software_adapter(&instance, surface_ref(&surface))?;
        let (device, queue) = Self::create_device_serialized(&adapter, wanted)
            .map_err(|message| SurfaceSetupError { kind: crate::gpu::fallback::Failure::DeviceCreate, message })?;
        let draws_surfaces = surface_ref(&surface).is_some();
        let gpu = Gpu::made(instance, adapter, device, queue, draws_surfaces);
        match setup(&gpu, &surface) {
            Ok(value) => {
                #[cfg(feature = "native-surface")]
                crate::native_surface::note_device(&gpu.device, draws_surfaces);
                Ok((gpu, surface, value))
            }
            Err(err) => {
                drop((surface, gpu));
                Err(err)
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn log_surface_gpu(gpu: &Gpu) {
        static GPU_LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *GPU_LOG.get_or_init(|| std::env::var_os("RUNE_GPU_LOG").is_some_and(|v| v != "0")) {
            let label = crate::gpu::backend::describe(&gpu.device);
            match gpu.whole_frames_reason() {
                Some(reason) => eprintln!("rune: a surface draws with {label} (whole frames: {reason})"),
                None => eprintln!("rune: a surface draws with {label}"),
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub fn for_headless_setup<T>(
        _: rune_gpu::Features,
        _: impl FnMut(&Gpu) -> Result<T, SurfaceSetupError>,
    ) -> Result<(std::sync::Arc<Gpu>, T), SurfaceSetupError> {
        Err(SurfaceSetupError {
            kind: rune_gpu::fallback::Failure::DeviceCreate,
            message: "synchronous GPU initialization is unsupported on web; use App::run".into(),
        })
    }

    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub fn for_headless_setup_with_policy<T>(
        wanted: rune_gpu::Features,
        _allow_software_gl: bool,
        setup: impl FnMut(&Gpu) -> Result<T, SurfaceSetupError>,
    ) -> Result<(std::sync::Arc<Gpu>, T), SurfaceSetupError> {
        Self::for_headless_setup(wanted, setup)
    }
}

/// Target-parameterized form of [`apple_unavailable_backend_error`] for cross-platform tests.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn apple_unavailable_backend_error_for(
    is_apple: bool,
    has_metal_backend: bool,
    has_wgpu_metal_fallback: bool,
    metal_enabled: bool,
) -> Option<SurfaceSetupError> {
    if !is_apple {
        return None;
    }
    if !has_metal_backend && !has_wgpu_metal_fallback {
        return Some(SurfaceSetupError {
            kind: rune_gpu::fallback::Failure::DeviceCreate,
            message: "no Apple GPU backend is enabled (enable Rune's `metal-backend` or `wgpu-metal-fallback` feature)".into(),
        });
    }
    if has_metal_backend && !has_wgpu_metal_fallback && !metal_enabled {
        return Some(SurfaceSetupError {
            kind: rune_gpu::fallback::Failure::DeviceCreate,
            message: "GpuBackend::Wgpu requires Rune's `wgpu-metal-fallback` feature on Apple targets".into(),
        });
    }
    None
}

/// Returns an explicit `SurfaceSetupError` when an Apple build has no compiled GPU backend
/// available for the active `GpuBackend` selection (so callers never hit the unavailable-backend
/// panic in `Gpu::instance`).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn apple_unavailable_backend_error() -> Option<SurfaceSetupError> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    let metal_enabled = crate::gpu::metal::enabled();
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    let metal_enabled = false;
    apple_unavailable_backend_error_for(
        cfg!(target_vendor = "apple"),
        cfg!(feature = "metal-backend"),
        cfg!(feature = "wgpu-metal-fallback"),
        metal_enabled,
    )
}

/// Whether `try_setup_on_with_fallback` should drop a stale `wgpu::Instance` (whose DXGI factory
/// reports `IDXGIFactory1::IsCurrent() == FALSE` after a mid-setup driver reinstall or display
/// change) and retry once with a fresh instance before walking stale adapters or giving up.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const fn should_refresh_stale_instance(
    already_refreshed: bool,
    pinned_override: bool,
    kind: crate::gpu::fallback::Failure,
    is_current: bool,
) -> bool {
    !already_refreshed
        && !pinned_override
        && !is_current
        && !matches!(kind, crate::gpu::fallback::Failure::OutOfMemory)
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn report_surface_adapter_fallback(
    first: &rune_gpu::AdapterInfo,
    what: &str,
    first_error: &str,
    chosen: &rune_gpu::AdapterInfo,
) {
    let msg = format!(
        "{} ({:?}) could not draw {what} ({first_error}); falling back to {} ({:?}, {:?})",
        first.name, first.backend, chosen.name, chosen.backend, chosen.device_type,
    );
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::GpuAdapterFallback,
        None,
        &msg,
    );
}
