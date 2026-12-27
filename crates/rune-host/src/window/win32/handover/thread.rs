//! The background GPU thread: the device, renderer, visual and swap chain it makes, its
//! priority and the drift it counts on the hand-over frame.

#[cfg(target_os = "windows")]
use super::*;

/// Runs the GPU thread at normal priority (`RAISE_AFTER`).
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn raise_priority(thread: &std::thread::JoinHandle<()>) {
    use std::os::windows::io::AsRawHandle;
    use rune_win32::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_NORMAL};
    // SAFETY: the GPU thread's own handle, open as long as `thread` is.
    unsafe { SetThreadPriority(thread.as_raw_handle(), THREAD_PRIORITY_NORMAL) };
}

/// Whether this process has shown a frame from a handed-over GPU (`frame.first.gpu`).
#[cfg(target_os = "windows")]
#[doc(hidden)] pub static FIRST_GPU: AtomicBool = AtomicBool::new(false);

/// Creates a plain HWND `wgpu::Surface` from a raw Win32 `hwnd` on a `DxgiFromHwnd` instance.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn create_hwnd_surface(instance: &rune_gpu::Instance, hwnd: isize) -> Result<rune_gpu::Surface<'static>, String> {
    let hwnd = std::num::NonZeroIsize::new(hwnd).ok_or_else(|| "window handle is null".to_owned())?;
    let raw_window_handle = winit::raw_window_handle::RawWindowHandle::Win32(
        winit::raw_window_handle::Win32WindowHandle::new(hwnd),
    );
    let raw_display_handle = winit::raw_window_handle::RawDisplayHandle::Windows(
        winit::raw_window_handle::WindowsDisplayHandle::new(),
    );
    // SAFETY: `hwnd` is a live window of this process, and `Win` drops its `wgpu::Surface` before
    // dropping the native `winit::window::Window`.
    unsafe {
        instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(raw_display_handle),
            raw_window_handle,
        })
    }
    .map_err(|e| e.to_string())
}

/// On the GPU thread: the device (the one `warm_gpu` made, if it did), the renderer, the
/// uncommitted DirectComposition visual (when DirectComposition is active) and a swap chain
/// configured for `size`.
#[cfg(target_os = "windows")]
enum SetupOutcome {
    Ready(Box<(rune_gpu::SurfaceConfiguration, Renderer)>),
    SoftwareDeferred,
    RetrySoftwareOnHwnd,
}

/// Prepares a WARP software adapter on a plain HWND swap chain (`DxgiFromHwnd`), skipping
/// DirectComposition on opaque Windows handovers when legacy non-D3D12 WDDM drivers fall back to
/// WARP (`Ref anomalyco/opencode-rune#1963`).
#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
fn prepare_warp_hwnd(
    hwnd: isize,
    size: (u32, u32),
    srgb: bool,
    wide_color: bool,
    wide_color_blend: crate::WideColorBlend,
    vsync: bool,
    present_mode: Option<rune_gpu::PresentMode>,
    frame_latency: u32,
    features: rune_gpu::Features,
    latest: &Mutex<super::WarmInstances>,
) -> PrepareOutcome {
    let hwnd_instance = Gpu::wgpu_dx12_hwnd_instance();
    let make_surface = |instance: &rune_gpu::Instance| create_hwnd_surface(instance, hwnd);
    let setup_surface = |gpu: &Gpu, surface: &rune_gpu::Surface<'_>, prewarmed: Option<Renderer>| -> Result<(rune_gpu::SurfaceConfiguration, Renderer), SurfaceSetupError> {
        let size = drawable_size(None, size, max_surface_dim(Some(gpu)));
        let (config, _translucent) = surface_config_with_present_mode(surface, &gpu.adapter, size, srgb, false, wide_color, wide_color_blend, vsync, present_mode, frame_latency)
            .ok_or_else(|| SurfaceSetupError::unsupported("the GPU can't present to this window"))?;
        configure_checked(surface, gpu, &config).map_err(|error| SurfaceSetupError::from_configure("", error))?;
        let effective_srgb = effective_srgb_blend_for_config(&config, srgb);
        let target_format = crate::window::blend_target(config.format, effective_srgb);
        let mut renderer = match prewarmed {
            Some(mut renderer) => {
                renderer.try_set_format(&gpu.device, target_format).map_err(SurfaceSetupError::from_shader)?;
                renderer
            }
            None => Renderer::try_new_classified(&gpu.device, target_format).map_err(SurfaceSetupError::from_shader)?,
        };
        renderer.attach_gpu(gpu);
        Ok((config, renderer))
    };
    let reused = crate::render::live_surface_gpu().and_then(|gpu| {
        if !rune_gpu::present_policy::is_dx12_warp(&gpu.adapter.get_info())
            || !gpu.shares_dx12_instance(&hwnd_instance)
        {
            return None;
        }
        let surface = make_surface(&gpu.instance).ok()?;
        if !crate::render::translucency::serves(&gpu, &surface, features, false) {
            return None;
        }
        match setup_surface(&gpu, &surface, None) {
            Ok((config, renderer)) => Some((gpu, surface, config, renderer)),
            Err(_) => None,
        }
    });
    let (gpu, surface, config, mut renderer) = match reused {
        Some(res) => res,
        None => match Gpu::for_surface_setup_software_on(hwnd_instance, features, make_surface, setup_surface)
            .map_err(format_window_setup_error)
        {
            Ok((gpu, surface, (config, renderer))) => (Arc::new(gpu), surface, config, renderer),
            Err(error) => return PrepareOutcome::Failed(error),
        },
    };
    let effective_srgb = effective_srgb_blend_for_config(&config, srgb);
    let target_format = crate::window::blend_target(config.format, effective_srgb);
    let warmed = std::mem::take(&mut *latest.lock().unwrap_or_else(|e| e.into_inner()));
    warm_frame_prepared(&gpu, &mut renderer, target_format, effective_srgb, (config.width, config.height), &warmed);
    crate::marks::mark("gpu.window.warmed");
    PrepareOutcome::Ready(Box::new(Prepared { gpu, renderer, surface, config, handover: None }))
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code, clippy::too_many_arguments)]
#[doc(hidden)] pub fn prepare(hwnd: isize, size: (u32, u32), srgb: bool, wide_color: bool, wide_color_blend: crate::WideColorBlend, vsync: bool, present_mode: Option<rune_gpu::PresentMode>, frame_latency: u32, features: rune_gpu::Features, latest: &Mutex<super::WarmInstances>, defer_software: bool, direct_warp_hwnd: bool) -> PrepareOutcome {
    let swapchain_kind = Gpu::dx12_swapchain_kind();
    let env_override = rune_gpu::Dx12SwapchainKind::from_env();
    let policy = crate::gpu::pick::env_policy();
    let hardware_only = should_pick_hardware_only(defer_software, policy);
    let prefer_warp_hwnd = should_prefer_warp_hwnd_handover(policy, env_override);
    if should_start_warp_hwnd_directly(direct_warp_hwnd, swapchain_kind, policy, env_override) {
        return prepare_warp_hwnd(hwnd, size, srgb, wide_color, wide_color_blend, vsync, present_mode, frame_latency, features, latest);
    }
    let mut dcomp_fallback_error = None;
    let handover = match swapchain_kind {
        rune_gpu::Dx12SwapchainKind::DxgiFromHwnd => None,
        rune_gpu::Dx12SwapchainKind::DxgiFromVisual => match Handover::new(hwnd).map_err(with_wine_hwnd_hint) {
            Ok(h) => Some(h),
            Err(error) => {
                if should_fallback_dcomp_failure_to_hwnd(policy, env_override) {
                    dcomp_fallback_error = Some(error);
                    None
                } else {
                    return PrepareOutcome::Failed(error);
                }
            }
        },
    };
    let make_surface = |instance: &rune_gpu::Instance| match &handover {
        Some(handover) => {
            // SAFETY: the visual stays alive while the surface does: the surface takes its own
            // reference to it, and the window keeps the `Handover` as long as it keeps the surface.
            unsafe { instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::CompositionVisual(handover.visual())) }
                .map_err(|e| e.to_string())
        }
        None => create_hwnd_surface(instance, hwnd),
    };
    let setup_surface = |gpu: &Gpu, surface: &rune_gpu::Surface<'_>, prewarmed: Option<Renderer>| -> Result<SetupOutcome, SurfaceSetupError> {
        let info = gpu.adapter.get_info();
        // Belt-and-suspenders: if an automatic idle handover on a non-D3D12 virtual adapter
        // fell through to a software GPU (WARP), stop before configuring any swap chain or
        // compiling shaders.
        if should_defer_prepared_adapter(defer_software, info.device_type) {
            return Ok(SetupOutcome::SoftwareDeferred);
        }
        // When an automatic opaque handover resolves to WARP without an explicit `visual` override,
        // drop the uncommitted DirectComposition target and configure a plain HWND swap chain.
        if should_retry_warp_on_hwnd(handover.is_some(), prefer_warp_hwnd, &info) {
            return Ok(SetupOutcome::RetrySoftwareOnHwnd);
        }
        let size = drawable_size(None, size, max_surface_dim(Some(gpu)));
        let (mut config, translucent) = surface_config_with_present_mode(surface, &gpu.adapter, size, srgb, false, wide_color, wide_color_blend, vsync, present_mode, frame_latency)
            .ok_or_else(|| SurfaceSetupError::unsupported("the GPU can't present to this window"))?;
        if handover.is_some()
            && let Some(mode) = vrr_alpha_mode(info.vendor, translucent)
        {
            config.alpha_mode = mode;
        }
        configure_checked(surface, gpu, &config).map_err(|error| SurfaceSetupError::from_configure("", error))?;
        let effective_srgb = effective_srgb_blend_for_config(&config, srgb);
        let target_format = crate::window::blend_target(config.format, effective_srgb);
        let mut renderer = match prewarmed {
            Some(mut renderer) => {
                renderer.try_set_format(&gpu.device, target_format).map_err(SurfaceSetupError::from_shader)?;
                renderer
            }
            None => Renderer::try_new_classified(&gpu.device, target_format).map_err(SurfaceSetupError::from_shader)?,
        };
        renderer.attach_gpu(gpu);
        Ok(SetupOutcome::Ready(Box::new((config, renderer))))
    };
    // Reuse the active shared surface GPU when compatible instead of creating a duplicate D3D12
    // device on secondary windows or windows handing over while an overlay/peer window is live.
    // Skip reuse after a DirectComposition failure because a live `DxgiFromVisual` GPU cannot
    // create a plain HWND DX12 swap chain.
    let reused = if dcomp_fallback_error.is_some() {
        None
    } else {
        crate::render::live_surface_gpu().and_then(|gpu| {
            if should_defer_prepared_adapter(defer_software, gpu.adapter.get_info().device_type) {
                return None;
            }
            let surface = make_surface(&gpu.instance).ok()?;
            if !crate::render::translucency::serves(&gpu, &surface, features, false) {
                return None;
            }
            match setup_surface(&gpu, &surface, None) {
                Ok(outcome) => Some((gpu, surface, outcome)),
                Err(_) => None,
            }
        })
    };
    let (gpu, surface, outcome) = match reused {
        Some(res) => res,
        None => {
            let setup_result = match dcomp_fallback_error {
                Some(dcomp_error) => Gpu::for_surface_setup_on_with_requirement(
                    Gpu::wgpu_dx12_hwnd_instance(), features, false, hardware_only, make_surface, setup_surface,
                )
                .map_err(|err| prepare_setup_error(defer_software, err, |e| format!("{dcomp_error}; plain HWND fallback failed: {}", e.message))),
                None => Gpu::for_surface_setup_with_requirement(features, false, hardware_only, make_surface, setup_surface)
                    .map_err(|err| prepare_setup_error(defer_software, err, format_window_setup_error)),
            };
            match setup_result {
                Ok((gpu, surface, outcome)) => (Arc::new(gpu), surface, outcome),
                Err(outcome) => return outcome,
            }
        }
    };
    let (config, mut renderer) = match outcome {
        SetupOutcome::Ready(ready) => *ready,
        SetupOutcome::SoftwareDeferred => {
            drop((surface, gpu, handover));
            return PrepareOutcome::SoftwareDeferred;
        }
        SetupOutcome::RetrySoftwareOnHwnd => {
            drop((surface, gpu, handover));
            return prepare_warp_hwnd(hwnd, size, srgb, wide_color, wide_color_blend, vsync, present_mode, frame_latency, features, latest);
        }
    };
    let effective_srgb = effective_srgb_blend_for_config(&config, srgb);
    let target_format = crate::window::blend_target(config.format, effective_srgb);
    let warmed = std::mem::take(&mut *latest.lock().unwrap_or_else(|e| e.into_inner()));
    warm_frame_prepared(&gpu, &mut renderer, target_format, effective_srgb, (config.width, config.height), &warmed);
    crate::marks::mark("gpu.window.warmed");
    PrepareOutcome::Ready(Box::new(Prepared { gpu, renderer, surface, config, handover }))
}

/// On a worker: maps the GPU frame's copy, counts the pixels that differ from the CPU's buffer
/// (`cpu_boot::drift` logs one line and keeps `last_drift`), and frees both.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn count_drift(gpu: Arc<Gpu>, readback: Readback, mut dib: Dib) {
    let spawned = std::thread::Builder::new().name("rune-drift".into()).spawn(move || {
        let slice = readback.buffer.slice(..);
        slice.map_async(rune_gpu::MapMode::Read, |_| {});
        if rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).is_err() { return; }
        let dib_size = dib.size();
        let stride = dib.stride();
        let Ok(gpu_px) = slice.get_mapped_range() else { return };
        measure_handover_drift(dib.bytes(), dib_size, stride, &gpu_px, readback.size, readback.row as usize);
    });
    if let Err(error) = spawned { eprintln!("rune: could not count the hand-over's drift: {error}"); }
}

/// `crate::warm_gpu_cache` on Windows: a window that is never shown, the GPU thread's own
/// `prepare` on it with no frame to draw, and the pinned pipelines waited for.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn warm_gpu_cache() -> Result<(), String> {
    use rune_win32::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
    if let Some(err) = crate::render::surface_setup::windows_unavailable_backend_error() {
        return Err(err.message);
    }
    // `"STATIC\0"` as UTF-16, a `static` so it needs no allocation and outlives the call.
    static CLASS: [u16; 7] = [b'S' as u16, b'T' as u16, b'A' as u16, b'T' as u16, b'I' as u16, b'C' as u16, 0];
    let class = &CLASS;
    // SAFETY: a window of the system's own class with no parent, menu or data; never shown.
    let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), std::ptr::null(), WS_POPUP, 0, 0, 1280, 800, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
    if hwnd.is_null() { return Err("no window could be made to warm the GPU on".into()); }
    // What a window's hand-over makes: the device, the frame and fill pipelines for its swap
    // chain's format, then (started by the warm frame's prepare) the pinned ones.
    let made = run_prepare_guarded(|| prepare(hwnd as isize, (1280, 800), true, false, crate::WideColorBlend::Linear, true, None, FRAME_LATENCY, rune_gpu::Features::empty(), &Mutex::new(WarmInstances::default()), false, false));
    let result = match made {
        PrepareOutcome::Ready(mut prepared) => {
            crate::render::warmup::warm_and_flush_pipelines(
                &prepared.gpu,
                &mut prepared.renderer,
                std::time::Duration::from_secs(2),
            );
            Ok(())
        }
        PrepareOutcome::SoftwareDeferred => Ok(()),
        PrepareOutcome::Failed(error) => Err(error),
    };
    // SAFETY: the window made above, on this thread; the surface on it is gone with `prepared`.
    unsafe { DestroyWindow(hwnd) };
    result
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn lower_priority() {
    use rune_win32::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    // SAFETY: this thread's pseudo-handle.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}
