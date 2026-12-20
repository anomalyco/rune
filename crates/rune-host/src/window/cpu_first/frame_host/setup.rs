//! Install a newly opened CPU window and synchronize its geometry and focus.

use super::*;

/// Parameters for [`install_cpu_win`].
#[doc(hidden)] pub struct CpuWinInit {
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub usage: rune_gpu::TextureUsages,
    #[doc(hidden)] pub has_alpha: bool,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub settle_reveal: bool,
    #[doc(hidden)] pub launcher: bool,
    #[doc(hidden)] pub render_tier: Option<crate::RenderTier>,
}

/// Initializes runtime/host CPU-first state and installs `host.win` for a newly opened window.
#[doc(hidden)] pub fn install_cpu_win(
    host: &mut Host,
    window: Arc<Window>,
    a11y: Option<crate::a11y_host::Adapter>,
    native: Native,
    init: CpuWinInit,
) {
    {
        let rt = host.app.rt_mut();
        let dark = crate::platform::preferences::window_dark(&window, host.args.theme.as_deref());
        rt.set_system_dark(dark);
        #[cfg(target_os = "macos")]
        rt.set_system_accent(crate::platform::accent::current_for_scheme(host.color_scheme, dark));
        let (w, h) = (
            init.size.0 as f32 / init.scale,
            init.size.1 as f32 / init.scale,
        );
        rt.set_viewport((w, h), init.scale);
        rt.set_renderer_kind(crate::RendererKind::Cpu);
        rt.set_render_tier(init.render_tier);
        rt.set_gpu_adapter_info(None);
        clear_stale_resident_caches(rt);
        if init.settle_reveal {
            rt.settle_reveal();
        }
    }
    host.shown = true;
    if init.visible {
        host.life.show();
    }
    host.idle = true;
    host.app.set_live_visible(init.visible);
    *crate::sync::lock_unpoisoned(&host.native_handle.native.window) = Arc::downgrade(&window);
    host.native_handle.set_shown(init.visible);
    #[cfg(target_os = "windows")]
    host.native_handle.set_win32_hwnd(&window);
    #[cfg(target_os = "linux")]
    if let Some(app_id) = host.app_id.as_deref() {
        crate::window::shell_hooks::taskbar_register_window_app_id(u64::from(window.id()), app_id);
    }
    let nh = &host.native_handle.native;
    nh.number.store(
        native_window_number(&window).unwrap_or(0),
        Ordering::Release,
    );
    nh.concealed.store(false, Ordering::Release);
    let alpha_mode = if init.has_alpha {
        rune_gpu::CompositeAlphaMode::PreMultiplied
    } else {
        rune_gpu::CompositeAlphaMode::Opaque
    };
    let config = rune_gpu::SurfaceConfiguration {
        usage: init.usage,
        format: rune_gpu::TextureFormat::Bgra8Unorm,
        width: init.size.0,
        height: init.size.1,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: FRAME_LATENCY,
        alpha_mode,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut first_frame = FirstFrame::opened(crate::time::now());
    if init.launcher {
        first_frame.prepare(crate::time::now());
    }
    host.win = Some(Win {
        a11y,
        native,
        first_frame,
        surface: None,
        config,
        surface_ok: true,
        swap_generation: 0,
        surface_retries: SurfaceRetries::default(),
        window,
        backoff: Backoff::default(),
        hidden_pace: HiddenPace::default(),
        cursor: crate::cursor::os::OsCursor::new(),
        pointer_grab: Default::default(),
        alpha: None,
        corners: None,
        timer_frame: TimerFrame::default(),
        loop_frame: LoopFrame::default(),
        damage: Default::default(),
        presented: None,
        #[cfg(target_os = "windows")]
        covered_draw: CoveredDraw::Current,
        redraw: std::cell::Cell::new(Redraw::Idle),
        display_hz: std::cell::Cell::default(),
    });
}

/// Syncs inner size, viewport, screen origin, and initial focus/frame-cap after `announce_created`
/// on Windows and Linux CPU-first windows.
#[cfg(any(target_os = "windows", target_os = "linux"))]
#[doc(hidden)] pub fn sync_cpu_win_after_create(host: &mut Host, notify_focus: bool) {
    if let Some(w) = host.win.as_mut() {
        let size = w.window.inner_size();
        let scale = w.window.scale_factor() as f32;
        let rt = host.app.rt_mut();
        if size.width > 0 && size.height > 0 {
            w.resize_surface(None, size, &mut host.meter);
            let (cw, ch) = (w.config.width as f32, w.config.height as f32);
            rt.set_viewport((cw / scale, ch / scale), scale);
        }
        sync_screen_origin_core(rt, &w.window);
        let focused = w.window.has_focus();
        host.pacing_config.focused = focused;
        w.set_frame_cap(host.pacing_config.frame_cap());
        if notify_focus && focused {
            host.app.window_focus(true);
        }
    }
}
