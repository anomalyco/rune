//! Making the window's GPU and surface: the device it takes or makes, its configure, and the
//! renderer built for it.

use super::*;
#[cfg(target_os = "windows")]
use crate::platform::win32::dcomp_handover::Handover;

/// The device, surface and configured swap chain a window draws with.
#[doc(hidden)] pub struct GpuParts {
    #[doc(hidden)] pub gpu: Arc<Gpu>,
    #[doc(hidden)] pub surface: rune_gpu::Surface<'static>,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub configured: (rune_gpu::SurfaceConfiguration, LaunchDrawables, Renderer),
    #[cfg(not(target_os = "macos"))]
    #[doc(hidden)] pub configured: (rune_gpu::SurfaceConfiguration, (), Renderer),
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub dcomp_handover: Option<Handover>,
}

/// Whether `Host::create_gpu` creates a Rune-owned DirectComposition `Handover` on Windows and
/// which of the HWND's two target slots (`topmost = false` or `topmost = true`) it claims.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DcompHandoverPlan {
    /// Let wgpu create its own surface directly on the HWND.
    None,
    /// Create a Rune-owned DirectComposition `Handover` in the requested `topmost` target slot.
    Create { topmost: bool },
}

/// Pure DirectComposition handover target decision for `Host::create_gpu`.
///
/// Transparent windows with `WindowsWindowOptions::composition_topmost(true)` claim the
/// `topmost = true` slot so callers own `topmost = false` exclusively; opaque windows ignore
/// `composition_topmost`. Non-`DxgiFromVisual` swap chains never create a `Handover`.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub const fn dcomp_handover_plan(
    transparent: bool,
    launcher: bool,
    resize_sync_enabled: bool,
    composition_topmost: bool,
    windows_system_material_feature: bool,
    swapchain_kind: rune_gpu::Dx12SwapchainKind,
) -> DcompHandoverPlan {
    if !matches!(swapchain_kind, rune_gpu::Dx12SwapchainKind::DxgiFromVisual) {
        return DcompHandoverPlan::None;
    }
    if transparent && composition_topmost {
        return DcompHandoverPlan::Create { topmost: true };
    }
    if (resize_sync_enabled && !transparent && !launcher)
        || (windows_system_material_feature && transparent)
    {
        return DcompHandoverPlan::Create { topmost: false };
    }
    DcompHandoverPlan::None
}

/// Whether an initial opaque Windows `create_gpu` surface that opened a Rune-owned `Handover`
/// should drop it and rebuild on a plain HWND swap chain (`DxgiFromHwnd`) when automatic
/// selection resolves to DX12 WARP.
///
/// Never changes transparency, adapter pinning (`Policy::Pinned`), `GpuLossPolicy::Terminal`, or
/// an explicit `WGPU_DX12_PRESENTATION_SYSTEM=visual` override.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub fn should_fallback_create_to_warp_hwnd(
    transparent: bool,
    terminal_policy: bool,
    has_handover: bool,
    policy: crate::gpu::fallback::Policy,
    env_swapchain: Option<rune_gpu::Dx12SwapchainKind>,
    info: &rune_gpu::AdapterInfo,
) -> bool {
    !transparent
        && !terminal_policy
        && has_handover
        && matches!(policy, crate::gpu::fallback::Policy::Automatic)
        && rune_gpu::present_policy::warp_handover_prefers_hwnd(env_swapchain)
        && rune_gpu::present_policy::is_dx12_warp(info)
}

/// Whether a Linux transparent window on X11 should skip a software Vulkan adapter and fall back
/// to `CpuPainter` because the X server lacks the `DRI3` extension.
///
/// On X11 displays without DRI3 (such as `xorgxrdp`), Mesa's software Vulkan driver (`llvmpipe`)
/// can succeed at surface and swapchain setup while presenting a solid black window (for example
/// on Mesa 22.3.6). Hardware Vulkan adapters (such as NVIDIA's proprietary driver, which presents
/// without DRI3), X11 servers with DRI3 (or where DRI3 could not be queried), Wayland windows,
/// opaque windows, `CpuFirst::Off`, `Policy::Pinned` (`WGPU_ADAPTER_NAME`), terminal GPU loss
/// policy, and builds without `cpu-boot` are unaffected.
///
/// `x11_has_dri3` is called lazily only after every cheaper guard and the software-Vulkan check
/// succeed, so hardware Vulkan, opaque, and Wayland windows never query the X server.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "linux")))]
#[doc(hidden)] pub fn should_fallback_x11_software_vulkan_to_cpu(
    cpu_boot_enabled: bool,
    terminal_policy: bool,
    mode: crate::window::CpuFirst,
    can_open_cpu: bool,
    wayland: bool,
    transparent: bool,
    policy: crate::gpu::fallback::Policy,
    info: &rune_gpu::AdapterInfo,
    x11_has_dri3: impl FnOnce() -> Option<bool>,
) -> bool {
    cpu_boot_enabled
        && !terminal_policy
        && !wayland
        && mode.transparent_gpu_fallback(
            can_open_cpu,
            transparent,
            policy,
            crate::gpu::fallback::Failure::SurfaceUnsupported,
        )
        && info.backend == rune_gpu::Backend::Vulkan
        && crate::gpu::pick::is_software_info(info)
        && x11_has_dri3() == Some(false)
}

/// Resolves the [`crate::gpu::fallback::Failure`] passed to `CpuFirst::transparent_gpu_fallback`
/// after Linux surface setup fails.
///
/// When an earlier hardware adapter failed with a post-pick error (such as `SurfaceRefused`) and
/// the fallback chain then skipped software Vulkan because X11 lacks DRI3, the window would have
/// settled on software Vulkan, so treat the outcome as `SurfaceUnsupported` unless a later attempt
/// stopped on `OutOfMemory` or `DeviceLost`.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "linux")))]
#[doc(hidden)] pub const fn x11_software_vulkan_fallback_kind(
    err_kind: crate::gpu::fallback::Failure,
    rejected_x11_software_vulkan: bool,
) -> crate::gpu::fallback::Failure {
    use crate::gpu::fallback::Failure;
    if rejected_x11_software_vulkan
        && !matches!(err_kind, Failure::OutOfMemory | Failure::DeviceLost)
    {
        Failure::SurfaceUnsupported
    } else {
        err_kind
    }
}

/// The stage a window is created at, from `Host::try_create`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CreateStage {
    #[doc(hidden)] pub built: bool,
    #[doc(hidden)] pub visible: bool,
    /// Windows hands a window over from the CPU renderer unless it is a launcher.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[doc(hidden)] pub launcher: bool,
    /// Linux: whether this window opened with Rune's own frame (`titlebar::linux::choose`).
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub own_frame: bool,
    /// Linux: whether `RUNE_LINUX_FRAME=0` forced native decorations at creation.
    #[cfg(target_os = "linux")]
    #[doc(hidden)] pub forced_native_frame: bool,
}

impl Host {
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    #[doc(hidden)] pub fn create_gpu(
        &mut self,
        event_loop: &ActiveEventLoop,
        window: &Arc<Window>,
        a11y: &mut Option<crate::a11y_host::Adapter>,
        #[cfg(target_os = "linux")]
        wayland_transient: &mut Option<crate::platform::wayland::transient::TransientGuard>,
        stage: CreateStage,
        srgb_blend: bool,
    ) -> Result<Option<GpuParts>, String> {
        #[cfg(target_os = "windows")]
        if let Some(mut err) = crate::render::surface_setup::windows_unavailable_backend_error() {
            let reason = if !cfg!(feature = "cpu-boot") {
                "the `cpu-boot` feature is disabled"
            } else if self.options.transparent {
                "transparent windows require GPU rendering"
            } else if stage.launcher {
                "hidden launcher windows require GPU rendering"
            } else if self.is_terminal_gpu_policy() {
                "terminal GPU loss policy requires GPU rendering"
            } else if self.effective_cpu_first() == crate::CpuFirst::Off {
                "CPU-first rendering is disabled (`CpuFirst::Off` / `RUNE_CPU_FIRST=off`)"
            } else {
                "this window requires GPU rendering"
            };
            err.message = format!("{}: {reason}", err.message);
            return Err(format_window_setup_error(err));
        }
        crate::marks::mark("gpu.begin");
        #[cfg(target_os = "windows")]
        let CreateStage { built, visible, launcher } = stage;
        #[cfg(target_os = "linux")]
        let CreateStage { built, visible, own_frame, forced_native_frame, .. } = stage;
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        let CreateStage { built, visible, .. } = stage;
        let phys = window.inner_size();
        let wide_color = self.wide_color;
        let wide_color_blend = self.wide_color_blend;
        let wide_color_depth = self.wide_color_depth;
        let vsync = self.vsync;
        let present_mode = self.present_mode;
        let retain_large_damage = self.retain_large_damage;
        let layer_cache_budget = self.layer_cache_budget;
        let prewarm_effects = self.prewarm_effects;
        let prewarm_shaders = self.prewarm_shaders.clone();
        let frame_latency = crate::window::window_frame_latency(self.frame_latency, window);
        let frame_callback_paced = self.wayland;
        let features = self.app.compositor_features();
        let transparent = self.options.transparent;
        // A window with a client-side frame keeps its pixels' alpha for the frame's corner arcs;
        // one under a compositor that draws the decorations itself keeps the surface it always had.
        let client_frame = self.client_frame(window);
        // An externally supplied non-DX12 GPU (e.g. Vulkan on Windows) cannot attach to a
        // DirectComposition visual, so use a plain HWND surface for it.
        #[cfg(target_os = "windows")]
        let dcomp_eligible = self.initial_gpu.as_ref()
            .or(self.gpu.as_ref().map(|(g, _)| g))
            .or(self.parked_gpu.as_ref().map(|(g, _)| g))
            .is_none_or(|g| g.backend() == rune_gpu::Backend::Dx12);
        #[cfg(target_os = "windows")]
        let mut dcomp_handover = match if dcomp_eligible {
            dcomp_handover_plan(
                transparent,
                launcher,
                self.resize_sync_enabled(),
                self.windows_window.composition_topmost,
                cfg!(feature = "windows-system-material"),
                Gpu::dx12_swapchain_kind(),
            )
        } else {
            DcompHandoverPlan::None
        } {
            DcompHandoverPlan::Create { topmost } => crate::platform::win32::hwnd(&window)
                .and_then(|hwnd| {
                    crate::platform::win32::dcomp_handover::Handover::new_with_topmost(
                        hwnd as isize,
                        topmost,
                    )
                    .ok()
                }),
            DcompHandoverPlan::None => None,
        };
        #[cfg(target_os = "windows")]
        let dcomp_visual = dcomp_handover.as_ref().map(|h| h.visual());
        #[allow(unsafe_code)]
        let make_surface = |instance: &rune_gpu::Instance| {
            #[cfg(target_os = "windows")]
            if let Some(visual) = dcomp_visual {
                // SAFETY: `dcomp_handover` lives in `Win::native.mode` as long as this surface.
                return unsafe {
                    instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::CompositionVisual(visual))
                }
                .map_err(|e| e.to_string());
            }
            instance.create_surface(window.clone()).map_err(|e| e.to_string())
        };
        let params = SurfaceParams { srgb_blend, frame_callback_paced, wide_color, wide_color_blend, wide_color_depth, vsync, present_mode, retain_large_damage, layer_cache_budget, frame_latency, prewarm_effects, prewarm_shaders: &prewarm_shaders };
        let setup_surface = |gpu: &Gpu, surface: &rune_gpu::Surface<'_>, prewarmed: Option<Renderer>| -> Result<_, SurfaceSetupError> {
            let initial = drawable_size(None, (phys.width, phys.height), max_surface_dim(Some(gpu)));
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            let mut wl_color = None;
            let (config, launch_drawables) = configure_surface(
                gpu, surface, initial, &params, "the GPU adapter can't present to this window",
                |config, translucent| {
                    #[cfg(target_os = "macos")]
                    let launch_drawables = LaunchDrawables::cap(config);
                    set_window_alpha(config, gpu, transparent, client_frame, translucent);
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
                    { wl_color = crate::window::surface::wayland_color::prepare_surface_color(&window, surface, &gpu.adapter, config); }
                    #[cfg(target_os = "macos")]
                    return Ok(launch_drawables);
                    #[cfg(not(target_os = "macos"))]
                    Ok(())
                },
                || "the window's GPU surface refused its configuration".to_owned(),
            )?;
            let renderer = build_renderer(gpu, &config, prewarmed, &params, true)?;
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            crate::window::surface::wayland_color::finish_surface_color(&window, wl_color);
            Ok((config, launch_drawables, renderer))
        };
        // A device that died while this window was closed draws nothing: release it and any
        // compositor resources on it before making another (D3D12 keeps a removed device alive per
        // adapter until every resource made on it is dropped).
        self.recover_wake.disconnect();
        if self.gpu.as_ref().is_some_and(|(gpu, _)| gpu.is_lost()) {
            let mut lost_epoch = None;
            let old_gpu = self.gpu.take().map(|(gpu, renderer)| {
                lost_epoch = Some(renderer.device_key().as_u64());
                drop(renderer);
                gpu
            });
            self.clear_gpu_residency(lost_epoch);
            evict_stale_gpu_pool(&self.gpu_pool, old_gpu.as_ref());
            self.app.release_compositor_gpu();
            drop(old_gpu);
        }
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        let existing = self.gpu.take().or_else(|| self.take_valid_parked_gpu());
        #[cfg(any(target_os = "macos", target_arch = "wasm32"))]
        let existing = self.gpu.take();
        let (gpu, surface, configured) = match existing {
            Some((gpu, renderer)) => {
                let surface = match make_surface(&gpu.instance) {
                    Ok(surface) => surface,
                    Err(error) => {
                        drop((renderer, gpu));
                        self.app.release_compositor_gpu();
                        return Err(error);
                    }
                };
                match setup_surface(&gpu, &surface, Some(renderer)) {
                    Ok(configured) => (gpu, surface, configured),
                    Err(err) => {
                        use crate::gpu::fallback::Decision;
                        match crate::gpu::fallback::decide(Gpu::env_fallback_policy(), err.kind) {
                            Decision::Stop => {
                                drop((surface, gpu));
                                self.app.release_compositor_gpu();
                                if err.kind == crate::gpu::fallback::Failure::DeviceLost {
                                    *self.gpu_pool.borrow_mut() = Weak::default();
                                }
                                return Err(format_window_setup_error(err));
                            }
                            Decision::MoveOn => {
                                if self.is_terminal_gpu_policy() {
                                    drop((surface, gpu));
                                    self.app.release_compositor_gpu();
                                    *self.gpu_pool.borrow_mut() = Weak::default();
                                    return Err(format_window_setup_error(err));
                                }
                                let instance = Gpu::current_instance_or(gpu.instance.clone(), features);
                                let first_info = gpu.adapter.get_info();
                                let excluded = Gpu::candidate_info(0, &gpu.adapter, Some(&surface));
                                drop((surface, gpu));
                                self.app.release_compositor_gpu();
                                *self.gpu_pool.borrow_mut() = Weak::default();
                                let (gpu, surface, configured) = Gpu::for_surface_setup_excluding(
                                    instance, excluded, first_info, err.kind, err.message, features, transparent, make_surface,
                                    |gpu, surface| setup_surface(gpu, surface, None),
                                ).map_err(format_window_setup_error)?;
                                let gpu = Arc::new(gpu);
                                *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
                                crate::render::surface_gpu(&gpu);
                                (gpu, surface, configured)
                            }
                        }
                    }
                }
            }
            None if self.initial_gpu.is_some() => {
                let gpu = self.initial_gpu.take().unwrap();
                if gpu.is_lost() {
                    return Err("the provided GPU device was lost before the window opened".into());
                }
                let surface = make_surface(&gpu.instance)
                    .map_err(|e| format!("the provided GPU instance could not create a window surface: {e}"))?;
                if !gpu.adapter.is_surface_supported(&surface) {
                    let info = gpu.adapter.get_info();
                    return Err(format!(
                        "the provided GPU adapter ({}, {:?}) cannot present to this window surface",
                        info.name, info.backend,
                    ));
                }
                gpu.install_surface_error_policy();
                let configured = setup_surface(&gpu, &surface, None).map_err(format_window_setup_error)?;
                #[cfg(feature = "native-surface")]
                crate::native_surface::note_device(&gpu.device, true);
                *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
                crate::render::surface_gpu(&gpu);
                (gpu, surface, configured)
            }
            None => {
                #[cfg(target_os = "linux")]
                let can_open_cpu = crate::window::CpuFirst::linux_can_open_on_cpu(
                    visible || self.first_present.is_held(),
                    self.wayland,
                );
                #[cfg(target_os = "linux")]
                let linux_cpu_first = self.effective_cpu_first();
                #[cfg(target_os = "linux")]
                let linux_policy = crate::gpu::pick::env_policy();
                #[cfg(target_os = "linux")]
                let linux_terminal = self.is_terminal_gpu_policy();
                #[cfg(target_os = "linux")]
                let linux_wayland = self.wayland;
                #[cfg(target_os = "linux")]
                let cpu_fallback_eligible = cfg!(feature = "cpu-boot")
                    && !linux_terminal
                    && linux_cpu_first.transparent_gpu_fallback(
                        can_open_cpu,
                        transparent,
                        linux_policy,
                        crate::gpu::fallback::Failure::DeviceCreate,
                    );
                #[cfg(target_os = "linux")]
                let reject_x11_sw_vk = |gpu: &Gpu| {
                    cpu_fallback_eligible
                        && !linux_wayland
                        && should_fallback_x11_software_vulkan_to_cpu(
                            cfg!(feature = "cpu-boot"),
                            linux_terminal,
                            linux_cpu_first,
                            can_open_cpu,
                            linux_wayland,
                            transparent,
                            linux_policy,
                            &gpu.adapter.get_info(),
                            crate::render::vulkan_icd::x11_has_dri3,
                        )
                };
                // A shared device that can't composite this window's translucent pixels gets its own.
                let current_epoch = crate::gpu::selector::policy_epoch();
                let cached_gpu = self.gpu_pool.borrow().upgrade()
                    .filter(|gpu| !gpu.is_lost() && gpu.policy_epoch() == current_epoch)
                    .or_else(|| {
                        crate::render::live_surface_gpu()
                            .filter(|gpu| gpu.policy_epoch() == current_epoch)
                    });
                #[cfg(target_os = "linux")]
                let cached_gpu = cached_gpu.filter(|gpu| !reject_x11_sw_vk(gpu));
                let cached = cached_gpu.and_then(|gpu| {
                    let surface = make_surface(&gpu.instance).ok()?;
                    crate::render::translucency::serves(&gpu, &surface, features, transparent).then_some((gpu, surface))
                });
                if let Some((gpu, surface)) = cached {
                    match setup_surface(&gpu, &surface, None) {
                        Ok(configured) => {
                            *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
                            crate::render::surface_gpu(&gpu);
                            (gpu, surface, configured)
                        }
                        Err(err) => {
                            use crate::gpu::fallback::Decision;
                            match crate::gpu::fallback::decide(Gpu::env_fallback_policy(), err.kind) {
                                Decision::Stop => {
                                    if err.kind == crate::gpu::fallback::Failure::DeviceLost {
                                        *self.gpu_pool.borrow_mut() = Weak::default();
                                    }
                                    return Err(format_window_setup_error(err));
                                }
                                Decision::MoveOn => {
                                    if self.is_terminal_gpu_policy() {
                                        drop((surface, gpu));
                                        *self.gpu_pool.borrow_mut() = Weak::default();
                                        return Err(format_window_setup_error(err));
                                    }
                                    let instance = Gpu::current_instance_or(gpu.instance.clone(), features);
                                    let first_info = gpu.adapter.get_info();
                                    let excluded = Gpu::candidate_info(0, &gpu.adapter, Some(&surface));
                                    drop((surface, gpu));
                                    *self.gpu_pool.borrow_mut() = Weak::default();
                                    let (gpu, surface, configured) = Gpu::for_surface_setup_excluding(
                                        instance, excluded, first_info, err.kind, err.message, features, transparent, make_surface,
                                        |gpu, surface| setup_surface(gpu, surface, None),
                                    ).map_err(format_window_setup_error)?;
                                    let gpu = Arc::new(gpu);
                                    *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
                                    crate::render::surface_gpu(&gpu);
                                    (gpu, surface, configured)
                                }
                            }
                        }
                    }
                } else {
                    #[cfg(target_os = "linux")]
                    let (gpu, surface, configured) = {
                        let allow_software_gl = Gpu::allow_lazy_software_gl(cpu_fallback_eligible);
                        let mut rejected_x11_sw_vk = false;
                        match Gpu::for_surface_setup_with_latch_policy(
                            self.terminal_loss.latch(),
                            features,
                            transparent,
                            allow_software_gl,
                            make_surface,
                            |gpu, surface, prewarmed| {
                                if reject_x11_sw_vk(gpu) {
                                    rejected_x11_sw_vk = true;
                                    return Err(SurfaceSetupError::unsupported(
                                        "software Vulkan on X11 without DRI3 cannot reliably present a transparent window",
                                    ));
                                }
                                setup_surface(gpu, surface, prewarmed)
                            },
                        ) {
                            Ok(ok) => ok,
                            Err(err) => {
                                let fallback_kind = x11_software_vulkan_fallback_kind(
                                    err.kind,
                                    rejected_x11_sw_vk,
                                );
                                if cfg!(feature = "cpu-boot")
                                    && !linux_terminal
                                    && linux_cpu_first.transparent_gpu_fallback(
                                        can_open_cpu,
                                        transparent,
                                        linux_policy,
                                        fallback_kind,
                                    )
                                    && self.open_on_cpu_fallback(event_loop, window.clone(), a11y.take(), wayland_transient.take(), crate::window::linux::cpu_frame::CpuOpen { built, visible, own_frame, forced_native_frame }).is_ok()
                                {
                                    crate::marks::mark("cpu_first.transparent_fallback");
                                    return Ok(None);
                                }
                                return Err(format_window_setup_error(err));
                            }
                        }
                    };
                    #[cfg(target_os = "windows")]
                    let (gpu, surface, configured) = {
                        let policy = Gpu::env_fallback_policy();
                        let env_swapchain = rune_gpu::Dx12SwapchainKind::from_env();
                        let allow_warp_hwnd = !transparent
                            && !self.is_terminal_gpu_policy()
                            && dcomp_handover.is_some()
                            && handover::should_prefer_warp_hwnd_handover(policy, env_swapchain);
                        match Gpu::for_surface_setup_with_latch(
                            self.terminal_loss.latch(), features, transparent, make_surface, &setup_surface,
                        ) {
                            Ok((gpu, surface, configured))
                                if should_fallback_create_to_warp_hwnd(
                                    transparent,
                                    self.is_terminal_gpu_policy(),
                                    dcomp_handover.is_some(),
                                    policy,
                                    env_swapchain,
                                    &gpu.adapter.get_info(),
                                ) =>
                            {
                                // Release surface, renderer, GPU, and the DirectComposition target
                                // in order before creating the plain HWND swap chain so the HWND
                                // never owns two targets.
                                drop((configured, surface, gpu));
                                drop(dcomp_handover.take());
                                Gpu::for_surface_setup_software_on(
                                    Gpu::wgpu_dx12_hwnd_instance(),
                                    features,
                                    |instance| instance.create_surface(window.clone()).map_err(|e| e.to_string()),
                                    &setup_surface,
                                )
                                .map_err(format_window_setup_error)?
                            }
                            Ok(ok) => ok,
                            Err(err) if allow_warp_hwnd => {
                                drop(dcomp_handover.take());
                                match Gpu::for_surface_setup_software_on(
                                    Gpu::wgpu_dx12_hwnd_instance(),
                                    features,
                                    |instance| instance.create_surface(window.clone()).map_err(|e| e.to_string()),
                                    &setup_surface,
                                ) {
                                    Ok(ok) => ok,
                                    Err(_) => return Err(format_window_setup_error(err)),
                                }
                            }
                            Err(err) => return Err(format_window_setup_error(err)),
                        }
                    };
                    #[cfg(target_os = "macos")]
                    let (gpu, surface, configured) = crate::window::macos::with_intel_deferral(
                        self.effective_cpu_first(),
                        || {
                            Gpu::for_surface_setup_with_latch(
                                self.terminal_loss.latch(), features, transparent, make_surface, setup_surface,
                            )
                        },
                    ).map_err(format_window_setup_error)?;
                    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
                    let (gpu, surface, configured) = Gpu::for_surface_setup_with_latch(
                        self.terminal_loss.latch(), features, transparent, make_surface, setup_surface,
                    ).map_err(format_window_setup_error)?;
                    let gpu = Arc::new(gpu);
                    *self.gpu_pool.borrow_mut() = Arc::downgrade(&gpu);
                    crate::render::surface_gpu(&gpu);
                    (gpu, surface, configured)
                }
            }
        };
        Ok(Some(GpuParts {
            gpu,
            surface,
            configured,
            #[cfg(target_os = "windows")]
            dcomp_handover,
        }))
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "gpu_tests.rs"]
mod tests;
