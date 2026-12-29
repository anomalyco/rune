//! Creating the native window: its attributes, frame, surface and GPU, accessibility adapter
//! and platform pieces, and the first frame it comes on screen with.

use std::sync::{Arc, Weak, atomic::Ordering};

use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

use super::Host;
use crate::window::DriverBridge;
use crate::render::{Gpu, Renderer, SurfaceSetupError, format_window_setup_error};
#[cfg(target_os = "windows")]
use crate::window::chrome;
use crate::window::chrome::{frame_chrome, place_chrome};
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
use crate::window::chrome::float_on_open;
#[cfg(target_os = "macos")]
use crate::window::chrome::{mac, sync_chrome_core, uses_drag_regions};
use crate::window::handle::native_window_number;
use crate::window::state::{FirstFrame, apply_create_plan, create_visible};
#[cfg(target_os = "macos")]
use crate::window::surface::LaunchDrawables;
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use crate::window::surface::native;
#[cfg(target_os = "windows")]
use crate::window::surface::win;
#[cfg(target_os = "windows")]
use crate::window::surface::configure;
use crate::render::loss_latch::TerminalLoss;
use crate::window::surface::{
    Backoff, BackoffEvent, HiddenPace, LoopFrame, Native, Redraw, SurfaceParams, SurfaceRetries, SurfaceStep,
    SURFACE_TRIES, TimerFrame, Win, alpha_pass, build_renderer, configure_surface, drawable_size, max_surface_dim,
    effective_srgb_blend_for_config, rebuild_renderer_core,
};
#[cfg(target_os = "windows")]
use crate::window::win32::{covered_draw::CoveredDraw, cpu_frame, handover};
use crate::window::{WakeEvent, sync_screen_origin_core};


#[doc(hidden)] pub mod a11y;
mod first_frame;
#[doc(hidden)] pub mod gpu;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod mac_post_frame;
#[doc(hidden)] pub mod plan;
#[doc(hidden)] pub mod recovery;
#[doc(hidden)] pub mod surface;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use gpu::{DcompHandoverPlan, dcomp_handover_plan};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use plan::{macos_defers_initial_show, x11_defers_initial_show};
#[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_arch = "wasm32"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use surface::alpha_mode;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use mac_post_frame::{
    MacPostFrameChores, MacPostFrameEffect, MacPostFrameEvent, step_mac_post_frame_chores,
};
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use recovery::{HandoverStatus, handle_rebind_commit_failure};
#[doc(hidden)] pub use recovery::{
    RecoveryGate, TerminalSurfaceRetry, charge_terminal_surface_retry, recovery_gate,
};
#[allow(unused_imports)] // named in `Host::reattach` and handover paths
#[doc(hidden)] pub use surface::{
    ReattachError, apply_reattach_failure_render_tier, evict_stale_gpu_pool, install_gpu,
};
#[doc(hidden)] pub use surface::set_window_alpha;

impl Host {
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(unused_variables))]
    #[doc(hidden)] pub fn try_create(&mut self, event_loop: &ActiveEventLoop, token: Option<String>, focus: bool) -> Result<(), String> {
        if self.poll_gpu_loss() {
            return Err(self.terminal_loss.reason().unwrap_or_else(|| "the GPU device was lost".into()));
        }
        // A new surface must build its first view without the previous adapter's tree.
        self.app.rt_mut().a11y_deactivate();
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        self.evict_stale_parked_gpu();
        // A released window reopens at the height its content reached while it was gone.
        crate::marks::mark("window.create");
        let built = self.shown && self.build_for_show();
        let plan = self.window_plan(event_loop, token, focus);
        let attrs = plan.attrs;
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        let window_level = attrs.window_level;
        #[cfg(target_os = "macos")]
        let size = plan.size;
        let launcher = plan.launcher;
        let visible = plan.visible;
        let effective_theme = plan.effective_theme;
        let chrome = plan.chrome;
        #[cfg_attr(not(any(target_os = "macos", target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(unused_variables))]
        let focus = plan.focus;
        #[cfg(any(target_os = "windows", target_os = "macos", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
        let open_as = plan.open_as;
        #[cfg(target_os = "macos")]
        let mac_defer_show = plan.defer_show;
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        let x11_defer_show = plan.x11_defer_show;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let (own_frame, forced_native_frame) = (plan.own_frame, plan.forced_native_frame);
        let center_on_create = plan.center_on_create;
        #[cfg(target_os = "windows")]
        let created = if effective_theme.is_none() {
            crate::platform::win32::dark_mode::with_system_theme_query(|| event_loop.create_window(attrs))
        } else {
            event_loop.create_window(attrs)
        };
        #[cfg(not(target_os = "windows"))]
        let created = event_loop.create_window(attrs);
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut window = Arc::new(created.map_err(|e| e.to_string())?);
        crate::window::displays::track(&window);
        self.applied_theme = effective_theme;
        crate::marks::mark("window.native");
        // Before first show or CPU paint so no capture sees a frame and no taskbar button flashes.
        #[cfg(target_os = "windows")]
        crate::platform::win32::configure_window(&window, &self.windows_window, self.exclude_from_capture);
        #[cfg(target_os = "windows")]
        crate::platform::win32::follow_suggested_rect(&window);
        #[cfg(target_os = "windows")]
        self.register_resize_sync(&window);
        #[cfg(target_os = "windows")]
        crate::platform::win32::press_point::install(&window);
        #[cfg(target_os = "windows")]
        crate::platform::win32::touch_input::install(&window);
        #[cfg(target_os = "windows")]
        {
            let handle = self.native_handle.clone();
            crate::platform::win32::wm_paste::install(&window, move || {
                handle.send(WakeEvent::Paste);
            });
        }
        #[cfg(target_os = "windows")]
        crate::platform::win32::dark_mode::install_theme_refresh(&window);
        // Before it shows, so the title bar never appears.
        #[cfg(target_os = "windows")]
        let frame = self.titlebar.map(|t| self.app.rt().titlebar_set().over(t))
            .and_then(|t| crate::platform::win32::CustomFrame::install(&window, t.height(), t.has_controls()));
        // Standard OS-decorated windows get a Win32 menu bar; custom-titlebar (`App::titlebar`)
        // and borderless windows keep it unattached so Rune's custom chrome is not clobbered.
        #[cfg(target_os = "macos")]
        self.app.rt_mut().set_has_native_menubar(self.menus.has_native_menubar());
        #[cfg(target_os = "windows")]
        {
            if frame.is_none() && self.titlebar.is_none() && !self.options.borderless {
                self.menus.attach_window(&window);
            } else {
                self.menus.detach_window();
            }
            self.app.rt_mut().set_has_native_menubar(self.menus.has_native_menubar());
        }
        // Linux global menu lives in the desktop panel rather than inside the window frame, so
        // every toplevel window (including custom-titlebar, borderless, and CPU-first) exports.
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            self.menus.attach_window(&window, self.wake.clone());
            self.app.rt_mut().set_has_native_menubar(self.menus.has_native_menubar());
        }
        // While still hidden and after CustomFrame/menu bar adjusted the non-client height, so both GPU
        // and CPU-first windows appear centred on their first frame with no jump.
        #[cfg(target_os = "windows")]
        let (handover_placed, focus) = if crate::platform::win32::handover::apply_incoming_placement(&window) {
            (true, false)
        } else {
            if center_on_create { let (min, _) = self.options.size_limits(self.geometry.min_size); crate::platform::win32::apply_window_frame(&window, None, None, min, true, self.resize_anchor, self.aspect_ratio); }
            (false, focus)
        };
        crate::marks::mark("window.frame_installed");
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        if !cfg!(feature = "cpu-boot") && !self.is_terminal_gpu_policy() {
            let env = crate::env::var("RUNE_CPU_FIRST");
            let _ = crate::window::cpu_first::warn_missing_cpu_boot(
                self.cpu_first,
                "RUNE_CPU_FIRST",
                env.as_deref(),
            );
        }
        #[cfg(target_os = "windows")]
        let cloak = crate::platform::win32::Cloak::default();
        // Its first frame on the CPU renderer, painted before it shows (`cpu_frame`).
        #[cfg(target_os = "windows")]
        let cpu_first = cpu_frame::can_open_on_cpu(cfg!(feature = "cpu-boot"), launcher, self.is_terminal_gpu_policy()) && cpu_frame::opens_on_cpu(self);
        #[cfg(target_os = "windows")]
        if visible && !cpu_first && cfg!(feature = "dx12-backend") {
            // Unfocused (`App::open_inactive` or `WindowsWindowOptions::no_activate`), it never activates.
            let until = crate::time::now() + win::READY_FALLBACK;
            if open_as.full_screens() && !handover_placed { cloak.hold_fullscreen(&window, until, focus); } else if self.recreating_for_transparency || handover_placed { cloak.hold_without_transitions(&window, until, focus); } else { cloak.hold(&window, until, focus); }
            if !crate::platform::win32::handover::show_incoming_underneath(&window) { window.set_visible(true); }
            if !handover_placed { chrome::open_as_on(&window, open_as, self.reopen.full_screen_display.as_ref().and_then(|t| crate::overlay::monitor_at(event_loop, t, None))); }
            if open_as != crate::windows::OpenAs::Normal && !handover_placed { crate::platform::win32::apply_window_styles(&window, &self.windows_window); } else { crate::platform::win32::apply_window_skip_taskbar(&window, &self.windows_window); }
        }
        crate::marks::mark("window.framed");
        // On Windows, with no screen reader running, UI Automation's adapter (~7,500 us) waits for
        // the loop's first idle turn after Frame 1 (`a11y_after_frame`). Linux always defers
        // AT-SPI's D-Bus thread and session bus connection past Frame 1. On macOS, when no system
        // assistive client (VoiceOver / Switch Control / app-level AX) is active, the adapter
        // waits until right after `flush_launch_transaction()` on the same startup turn.
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        let a11y_disabled = crate::a11y::env_a11y_disabled();
        #[cfg(target_os = "windows")]
        let a11y_start = a11y::initial_a11y_start(!a11y_disabled && crate::platform::win32::screen_reader(), a11y_disabled);
        #[cfg(target_os = "linux")]
        let a11y_start = a11y::initial_a11y_start(false, a11y_disabled);
        #[cfg(target_os = "macos")]
        let a11y_start = a11y::initial_a11y_start(!a11y_disabled && crate::a11y_host::macos_assistive_client_active(), a11y_disabled);
        #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
        #[cfg_attr(target_os = "linux", allow(unused_mut))]
        let mut a11y = if !a11y_disabled && a11y_start == native::A11yStart::Made { self.a11y_adapter(&window) } else { None };
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        #[allow(unused_mut)]
        let mut a11y = self.a11y_adapter(&window);
        #[cfg(target_os = "macos")]
        crate::overlay::runtime_hooks::shell_presenters::native_menu_adopt_standard_view();
        // Apply launch-time restorable state once on initial native creation so later recreations
        // after hide/release do not snap the window back to a stale Space.
        #[cfg(target_os = "macos")]
        let initial_restorable_state = self.macos_window.restorable_state.take();
        #[cfg(target_os = "macos")]
        if let Some(behavior) = self.native_handle.collection_behavior_override() {
            self.macos_window.collection_behavior = behavior;
        }
        #[cfg(target_os = "macos")]
        let mut mac_opts = self
            .macos_window
            .with_portable_exclude(self.exclude_from_capture)
            .with_runtime_document(
                self.app.rt().host.represented_file.current(),
                self.app.rt().host.document_edited.current(),
            );
        #[cfg(target_os = "macos")]
        {
            mac_opts.restorable_state = initial_restorable_state;
        }
        let click_through = self.native_handle.resolve_click_through(self.options.click_through);
        self.options.click_through = click_through;
        #[cfg(target_os = "macos")]
        let mut panel = if mac_opts.nonactivating_panel {
            Some(crate::platform::macos::Panel::adopt_window(&window, size, &mac_opts, self.wide_color, click_through).ok_or("could not create nonactivating panel")?)
        } else { None };
        #[cfg(target_os = "macos")]
        if let Some(panel) = &panel {
            if self.color_scheme != crate::ColorScheme::System {
                panel.set_color_scheme(self.color_scheme);
            }
        } else {
            if let Some(bytes) = mac_opts.restorable_state.as_deref() {
                crate::platform::macos::restorable_state::restore(&window, bytes);
            }
            crate::platform::macos::configure_window(&window, &mac_opts, self.wide_color);
        }
        let mut applied_click_through = false;
        if click_through {
            match window.set_cursor_hittest(false) {
                Ok(()) => applied_click_through = true,
                Err(error) => self.report_click_through_unavailable(&error),
            }
            #[cfg(target_os = "windows")]
            crate::platform::win32::apply_window_styles(&window, &self.windows_window);
        }
        self.native_handle.mark_click_through_committed(applied_click_through);
        #[cfg(target_os = "macos")]
        if panel.is_none() && mac_defer_show {
            // Match winit's `create_window` order: zoom before ordering front when not full
            // screen (avoiding a visible zoom animation), set full screen, order front onto
            // the restored Space, then apply deferred maximize for full-screen exit.
            let maximize_first = open_as.maximizes() && !open_as.full_screens();
            if maximize_first {
                window.set_maximized(true);
            }
            if open_as.full_screens() {
                window.set_fullscreen(Some(winit::window::Fullscreen::Borderless(self.reopen.full_screen_display.as_ref().and_then(|t| crate::overlay::monitor_at(event_loop, t, None)))));
            }
            if visible {
                crate::platform::macos::transient::order_front_initial(&window, &self.native_handle, self.transient.parent.as_ref(), focus);
            }
            if open_as.maximizes() && !maximize_first {
                window.set_maximized(true);
            }
        }
        #[cfg(target_os = "macos")]
        {
            let rt = self.app.rt_mut();
            rt.host.represented_file.mark_applied();
            rt.host.document_edited.mark_applied();
            rt.host.standard_undo_state.mark_applied();
            let win_undo = rt.host.standard_undo_state.current().and_then(Option::as_ref);
            crate::platform::macos::document::sync_standard_undo_state(&window, None, win_undo);
        }
        window.set_ime_allowed(false);
        self.ime.clear();
        self.app.rt_mut().edit.ime_reset = true;
        #[cfg(target_os = "macos")]
        if uses_drag_regions(chrome, self.options.borderless, false) {
            mac::own_window_dragging(&window);
        }
        #[cfg(target_os = "macos")]
        if let Some(t) = self.titlebar.map(|t| self.app.rt().titlebar_set().over(t)) {
            crate::platform::macos::traffic_lights::set_hidden(&window, !t.has_controls());
        }
        self.app.rt_mut().set_titlebar_inset(place_chrome(&window, chrome));
        // If `fit_content_height` refines the height on the first real commit (e.g. at real DPI
        // or with titlebar inset), carry `center: true` on that first fit request so the window
        // stays centred instead of keeping the pre-fit top edge.
        self.app.rt_mut().host.fit.set_center_on_first_fit(center_on_create && !self.wayland);
        self.app
            .rt_mut()
            .set_system_double_click_interval(crate::platform::preferences::double_click_interval());
        #[cfg(target_os = "macos")]
        self.app.rt_mut().set_native_help(true);
        #[cfg(windows)]
        {
            let rt = self.app.rt_mut();
            // A tooltip control's initial delay is the double-click time.
            rt.help_delay = rt.double_click_interval;
        }
        #[cfg(target_os = "windows")]
        if cpu_first { return self.open_on_cpu(event_loop, window, a11y, a11y_start, frame, cloak, visible, focus, open_as, built); }
        // Linux: its first frame on the CPU renderer too, sent before any GPU is made
        // (`linux::cpu_frame`); a display that takes no CPU frames gives the window back.
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if !self.wayland && self.aspect_ratio.is_some() {
            crate::platform::x11::aspect_ratio::set_aspect_ratio(&window, self.aspect_ratio);
        }
        // Linux/BSD: apply transient-parent and modal hints before the first Wayland buffer
        // commit or before mapping the deferred hidden X11 window.
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let (wayland_transient, transient_outcome) = if let Some(parent) = self.transient.parent.as_ref() {
            if self.wayland {
                let (guard, outcome) = crate::platform::wayland::transient::attach(&window, parent, self.transient.is_modal());
                if let (Some(g), Some(cb)) = (guard.as_ref(), self.transient.on_parent_lost.clone()) {
                    g.on_parent_lost(move || (cb.0)());
                }
                (guard, Some(outcome))
            } else {
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                let outcome = crate::platform::x11::transient::apply(&window, parent, self.transient.is_modal());
                #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
                let outcome = crate::TransientOutcome::Unsupported;
                (None, Some(outcome))
            }
        } else {
            (None, None)
        };
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let transient_outcome = plan::resolve_non_unix_transient(&window, &self.native_handle, self.transient.parent.as_ref());
        self.native_handle.set_transient_outcome(transient_outcome);
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if !self.wayland
            && (self.linux_window.skip_taskbar
                || (x11_defer_show && window_level != winit::window::WindowLevel::Normal))
        {
            crate::platform::x11::skip_taskbar::apply_before_map(
                &window,
                self.linux_window.skip_taskbar.then_some(true),
                window_level,
            );
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        let x11_pending_show = if x11_defer_show && visible && self.recreating_for_transparency && !self.wayland {
            Some(crate::window::surface::native::X11PendingShow {
                open_as,
                window_level,
                focus,
                deadline: crate::time::now() + crate::window::surface::win::READY_FALLBACK,
            })
        } else {
            if x11_defer_show && visible {
                window.set_visible(true);
                if window_level != winit::window::WindowLevel::Normal {
                    window.set_window_level(window_level);
                }
                let maximize_first = open_as.maximizes() && !open_as.full_screens();
                if maximize_first {
                    window.set_maximized(true);
                }
                if open_as.full_screens() {
                    window.set_fullscreen(Some(winit::window::Fullscreen::Borderless(self.reopen.full_screen_display.as_ref().and_then(|t| crate::overlay::monitor_at(event_loop, t, None)))));
                }
                if open_as.maximizes() && !maximize_first {
                    window.set_maximized(true);
                }
            }
            None
        };
        #[cfg(target_os = "macos")]
        if cfg!(feature = "cpu-boot") && !self.is_terminal_gpu_policy() && crate::window::macos::opens_on_cpu(self) {
            match self.open_on_cpu(
                event_loop,
                window,
                a11y,
                panel,
                crate::window::macos::OpenStage { built, visible, launcher, focus, a11y_start },
            ) {
                Ok(()) => return Ok(()),
                Err((w, a, p)) => {
                    window = w;
                    a11y = a;
                    panel = p;
                }
            }
        }
        #[cfg(target_os = "linux")]
        let (window, mut a11y, mut wayland_transient) = if cfg!(feature = "cpu-boot") && crate::window::CpuFirst::linux_can_open_on_cpu(visible || self.first_present.is_held(), self.wayland) && !self.is_terminal_gpu_policy() && crate::window::linux::cpu_frame::opens_on_cpu(self) {
            match self.open_on_cpu(event_loop, window, a11y, wayland_transient, crate::window::linux::cpu_frame::CpuOpen { built, visible, own_frame, forced_native_frame }) {
                Ok(()) => {
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                    if let (Some(pending), Some(w)) = (x11_pending_show, self.win.as_ref()) {
                        w.native.x11_pending_show.set(Some(pending));
                    }
                    return Ok(());
                }
                Err(back) => back,
            }
        } else { (window, a11y, wayland_transient) };
        let srgb_blend = self.app.rt().srgb_blend();
        #[cfg(target_os = "linux")]
        let gpu_parts = match self.create_gpu(event_loop, &window, &mut a11y, &mut wayland_transient, gpu::CreateStage { built, visible, launcher, own_frame, forced_native_frame }, srgb_blend) {
            Ok(parts) => parts,
            Err(err) => {
                #[cfg(feature = "dbus")]
                {
                    self.menus.detach_window();
                    self.app.rt_mut().set_has_native_menubar(false);
                }
                return Err(err);
            }
        };
        #[cfg(all(target_os = "macos", feature = "cpu-boot"))]
        let had_gpu = self.gpu.is_some() || self.initial_gpu.is_some();
        #[cfg(target_os = "macos")]
        let gpu_parts = match self.create_gpu(event_loop, &window, &mut a11y, gpu::CreateStage { built, visible, launcher }, srgb_blend) {
            Ok(parts) => parts,
            Err(err) => {
                #[cfg(feature = "cpu-boot")]
                if !self.is_terminal_gpu_policy()
                    && self.effective_cpu_first().macos_opens_on_cpu(
                        crate::gpu::pick::env_policy(),
                        had_gpu,
                        false,
                    )
                    && self.open_on_cpu(
                        event_loop,
                        window,
                        a11y,
                        panel,
                        crate::window::macos::OpenStage { built, visible, launcher, focus, a11y_start },
                    ).is_ok()
                {
                    let msg = format!("GPU setup failed for this window ({err}); using the CPU renderer");
                    eprintln!("rune: {msg}");
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                        rune_core::diagnostic::DiagnosticSeverity::Degraded,
                        rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
                        Some(self.native_handle.key()),
                        &msg,
                    );
                    return Ok(());
                }
                return Err(err);
            }
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let gpu_parts = self.create_gpu(event_loop, &window, &mut a11y, gpu::CreateStage { built, visible, launcher }, srgb_blend)?;
        let Some(parts) = gpu_parts else {
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            if let (Some(pending), Some(w)) = (x11_pending_show, self.win.as_ref()) {
                w.native.x11_pending_show.set(Some(pending));
            }
            return Ok(());
        };
        #[cfg(target_os = "windows")]
        let dcomp_handover = parts.dcomp_handover;
        self.meter.configured();
        let (gpu, surface, configured) = (parts.gpu, parts.surface, parts.configured);
        #[cfg(target_os = "macos")]
        let (config, launch_drawables, renderer) = configured;
        #[cfg(not(target_os = "macos"))]
        let (config, (), renderer) = configured;
        let actual_transparent = self.options.transparent && config.alpha_mode != rune_gpu::CompositeAlphaMode::Opaque;
        if self.options.transparent && !actual_transparent {
            let key = self.native_handle.key();
            eprintln!("transparency unavailable for {key}; using an opaque window");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceTransparencyUnavailable,
                Some(key),
                "transparency unavailable; using an opaque window",
            );
        }
        self.app.rt_mut().set_transparent(actual_transparent);
        let effective_srgb_blend = effective_srgb_blend_for_config(&config, srgb_blend);
        if effective_srgb_blend != srgb_blend {
            self.app.rt_mut().set_srgb_blend(effective_srgb_blend);
        }
        let target_format = crate::window::blend_target(config.format, effective_srgb_blend);
        install_gpu(&mut self.gpu, &self.terminal_loss, &mut self.recover_wake, visible, gpu, renderer);
        self.reset_minimized_gpu(); self.reset_hidden_surface();
        let (gpu, renderer) = self.gpu.as_mut().unwrap();
        rebuild_renderer_core(&gpu.device, renderer, target_format, self.app.rt_mut());
        #[cfg(target_os = "macos")]
        crate::platform::macos::pin_contents(&surface, self.macos_window.color_space, crate::window::wide_color_space_of(&config), self.resize_anchor);
        #[cfg(target_os = "macos")]
        crate::platform::macos::window_shape::apply_corners(&window, &self.macos_window, self.options.transparent, self.options.borderless);
        // Metal's PostMultiplied mode only makes CAMetalLayer non-opaque; Core Animation
        // still composites premultiplied pixels. Other backends follow wgpu's straight-alpha contract.
        let alpha = alpha_pass(gpu, self.options.transparent, &config, target_format);
        let scale = window.scale_factor() as f32;
        {
            let rt = self.app.rt_mut();
            let dark = crate::platform::preferences::window_dark(&window, self.args.theme.as_deref());
            rt.set_system_dark(dark);
            #[cfg(target_os = "macos")]
            rt.set_system_accent(crate::platform::accent::current_for_scheme(self.color_scheme, dark));
            rt.set_viewport((config.width as f32 / scale, config.height as f32 / scale), scale);
            if (self.shown || launcher) && !built {
                // Reopening paints the settled state in the first frame (guarantee 8).
                rt.settle_reveal();
            }
        }
        self.shown = true;
        if visible { self.life.show(); }
        self.idle = true;
        self.app.set_live_visible(visible);
        #[cfg(target_os = "windows")]
        self.native_handle.set_win32_hwnd(&window);
        *crate::sync::lock_unpoisoned(&self.native_handle.native.window) = Arc::downgrade(&window);
        self.native_handle.clear_vanish_snapshot();
        self.native_handle.set_shown(visible);
        #[cfg(target_os = "macos")]
        let miniaturize_observer = self
            .native_handle
            .attach_macos_minimized(&window, panel.is_some());
        #[cfg(target_os = "linux")]
        if let Some(app_id) = self.app_id.as_deref() {
            crate::window::shell_hooks::taskbar_register_window_app_id(u64::from(window.id()), app_id);
        }
        self.native_handle.native.number.store(native_window_number(&window).unwrap_or(0), Ordering::Release);
        self.native_handle.native.concealed.store(false, Ordering::Release);
        #[cfg(target_os = "macos")]
        let resamples = crate::platform::macos::window_shape::resamples(&window, self.options.transparent);
        #[cfg(target_os = "macos")]
        let surface_vsync = crate::window::surface::present_mode_implies_vsync(config.present_mode);
        #[cfg(target_os = "macos")]
        let attach_launch_hook = crate::window::surface::should_attach_launch_hook(
            self.present_log.is_some() || resamples || surface_vsync,
            visible,
            panel.is_some(),
            crate::marks::on_display_recorded(),
        );
        #[cfg(target_os = "macos")]
        let hook_log = self.present_log.clone()
            .or_else(|| (resamples || surface_vsync || attach_launch_hook).then(|| Arc::new(crate::frame::present_time::metal::Log::untraced())));
        #[cfg(target_os = "macos")]
        let present = hook_log.clone().and_then(|log| crate::frame::present_time::metal::LayerHook::attach(&surface, log));
        #[cfg(target_os = "macos")]
        let shadow = hook_log.clone().filter(|_| resamples && present.is_some())
            .and_then(|log| crate::platform::macos::window_shape::Shadow::new(&window, log, visible || launcher));
        #[cfg(target_os = "macos")]
        if self.args.trace.is_some() && present.is_none() { eprintln!("rune: trace: this surface reports no present times"); }
        #[cfg(target_os = "macos")]
        let fn_key = if self.app.rt().modifier_keys() { crate::input::fn_key::FnKey::new(&window) } else { None };
        #[cfg(target_os = "macos")]
        let media_keys = if self.app.rt().media_keys() {
            let handle = self.native_handle.clone();
            crate::input::media_keys::MediaKeys::new(&window, Arc::new(move || handle.send(WakeEvent::App)))
        } else {
            None
        };
        #[cfg(target_os = "macos")]
        let full_screen = mac::FullScreenWatch::new(&window);
        #[cfg(target_os = "macos")]
        let prime = if visible && panel.is_none() { native::Prime::launching() } else { native::Prime::Steady };
        #[cfg(target_os = "macos")]
        let materials = crate::window::shell_hooks::MacosMaterials::new();
        #[cfg(target_os = "macos")]
        let native_views = {
            let nv = crate::window::shell_hooks::MacosNativeViews::new(materials.present_flag());
            let handle = self.native_handle.clone();
            nv.set_wake(std::rc::Rc::new(move || handle.send(WakeEvent::App)));
            nv
        };
        #[cfg(target_os = "macos")]
        let dot_cycles = crate::platform::macos::dot_cycle::DotCycleLayers::new(materials.present_flag());
        #[cfg(target_os = "macos")]
        let carets = crate::platform::macos::caret::CaretLayers::new(materials.present_flag());
        #[cfg(target_os = "macos")]
        let slot_wake = {
            let handle = self.native_handle.clone();
            let mut wake = crate::window::surface::MetalSlotWake::new(Arc::new(move |ticket| {
                handle.send(move |slot| WakeEvent::FrameSlot(slot, ticket));
            }));
            wake.attach_surface(&surface);
            wake
        };
        #[cfg(target_os = "macos")]
        let native = Native {
            // A window whose first frame is drawn here, at once (`prime`), gets its display link
            // after that frame. `RUNE_PACING_BEFORE_FRAME` keeps the old order.
            pacing: if prime.presumes() && std::env::var_os("RUNE_PACING_BEFORE_FRAME").is_none() { None } else { crate::platform::display_link::DisplayLink::new(&window, self.frame_wake.clone()).map(|p| self.pacing_config.apply(p)) },
            present,
            present_log: hook_log,
            shadow,
            aspect_ratio: crate::platform::macos::AspectRatio::new(&window, self.aspect_ratio),
            attention: Default::default(),
            background_color: Default::default(),
            panel,
            transient_parent: self.native_handle.transient_parent_weak(),
            materials,
            native_views,
            dot_cycles,
            carets,
            momentum_pace: Default::default(),
            help: Default::default(), cursor_sync: Default::default(),
            same_app_blur: crate::platform::macos::app_active::SameAppBlur::new(self.wake.clone()),
            full_screen,
            edr_observer: None,
            fn_key,
            media_keys,
            prime,
            launch_display: crate::window::surface::LaunchDisplay::Settled,
            launch_drawables,
            demote_expose: crate::window::surface::launch_drawables::DemoteExpose::Idle,
            hidden_drawable: crate::window::HiddenDrawable::Full,
            hidden_drawable_drain: Default::default(),
            system_cover_shrink_at: None,
            copy_src: crate::window::MetalCopySrc::FramebufferOnly,
            metal_alpha: crate::window::MetalAlpha::Opaque,
            slot_wake,
            mode: crate::window::macos::SurfaceMode::Gpu,
            a11y_start,
            _spot: crate::platform::macos::traffic_lights::Spot::new(&window),
            _drop: None,
            _miniaturize: miniaturize_observer,
        };
        // Making the GPU and surface took part of the cloak's wait; the frame gets all of it.
        #[cfg(target_os = "windows")]
        cloak.extend(crate::time::now() + win::READY_FALLBACK);
        #[cfg(target_os = "windows")]
        let native = {
            let mode = match dcomp_handover {
                Some(handover) => handover::SurfaceMode::Rebinding { handover },
                None => handover::SurfaceMode::Gpu,
            };
            let last_maximized = window.is_maximized();
            #[cfg(feature = "media")]
            let mut video_layers = crate::window::win32::video_layer::VideoLayers::default();
            #[cfg(feature = "media")]
            video_layers.hold_premultiplied(handover::hold_premultiplied(
                self.options.transparent,
                gpu.adapter.get_info().vendor,
                config.alpha_mode,
            ));
            let native_views = {
                let nv = crate::window::shell_hooks::WindowsNativeViews::default();
                let handle = self.native_handle.clone();
                nv.set_wake(std::rc::Rc::new(move || handle.send(WakeEvent::App)));
                nv
            };
            let slot = {
                let handle = self.native_handle.clone();
                crate::window::win32::slot::Slot::with_wake(Arc::new(move |ticket| {
                    handle.send(move |slot| WakeEvent::FrameSlot(slot, ticket));
                }))
            };
            let window_hz = window
                .current_monitor()
                .and_then(|m| m.refresh_rate_millihertz())
                .map(|mhz| mhz as f64 / 1000.0);
            let monitor = crate::platform::win32::vblank_clock::monitor_key_for_window(&window);
            let compositor_pace = crate::window::win32::compositor_pace::CompositorPace::for_surface(
                Some(self.frame_wake.clone()),
                config.present_mode,
                gpu.backend(),
                window_hz,
                monitor,
            );
            Native {
                cloak,
                frame,
                compositor_pace,
                slot,
                mode,
                a11y_start,
                last_maximized,
                #[cfg(feature = "media")]
                video_layers,
                native_views,
                tooltip: crate::platform::win32::tooltip::HelpTooltip::with_owner_excluded(
                    self.windows_window.effective_exclude_from_capture(self.exclude_from_capture).unwrap_or(false),
                ),
                ..Default::default()
            }
        };
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let native = {
            let native_views = {
                let mut nv = crate::window::shell_hooks::LinuxNativeViews::default();
                nv.set_owned_display(event_loop.owned_display_handle());
                let handle = self.native_handle.clone();
                nv.set_wake(std::rc::Rc::new(move || handle.send(WakeEvent::App)));
                nv
            };
            Native {
                native_views,
                wayland_present: (self.wayland && self.frame_presented.wanted())
                    .then(|| crate::platform::wayland::presentation::SurfacePresentation::for_window(&window))
                    .flatten(),
                wayland_present_probed: self.frame_presented.wanted(),
                wayland_transient,
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                x11_drag_window: (!self.wayland)
                    .then(|| crate::platform::x11::drag_source::WindowGuard::register(&window))
                    .flatten(),
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                x11_pending_show: std::cell::Cell::new(x11_pending_show.map(|mut pending| {
                    pending.deadline = crate::time::now() + crate::window::surface::win::READY_FALLBACK;
                    pending
                })),
                float_on_open: float_on_open::State::new(self.float_on_open),
                own_frame,
                forced_native_frame,
                #[cfg(target_os = "linux")]
                a11y_start,
                ..Default::default()
            }
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
        let native = Native::default();
        let gpu_info = self.gpu.as_ref().map(|(gpu, _)| Arc::new(gpu.adapter.get_info()));
        let gpu_tier = gpu_info.as_deref().map(crate::render::render_tier_for_adapter);
        let initial_mode = if gpu_info.as_deref().is_some_and(|info| info.device_type == rune_gpu::DeviceType::Cpu) {
            crate::gpu::fallback::GpuMode::Software
        } else {
            crate::gpu::fallback::GpuMode::Hardware
        };
        self.win = Some(Win {
            a11y,
            native,
            first_frame: FirstFrame::opened(crate::time::now()),
            surface: Some(surface),
            config,
            surface_ok: true,
            swap_generation: crate::window::surface::configure::next_generation(),
            surface_retries: SurfaceRetries::for_mode(initial_mode),
            window,
            backoff: Backoff::default(),
            hidden_pace: HiddenPace::default(),
            cursor: crate::cursor::os::OsCursor::new(),
            pointer_grab: Default::default(),
            alpha,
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
        if launcher { self.win.as_mut().unwrap().first_frame.prepare(crate::time::now()); }
        self.app.rt_mut().set_renderer_kind(crate::RendererKind::Gpu);
        if let Some((gpu, _)) = &self.gpu {
            self.app
                .rt_mut()
                .images
                .set_gpu_device_key(Some(gpu.device_key().as_u64()));
        }
        self.app.rt_mut().set_render_tier(gpu_tier);
        self.sync_gpu_adapter_info(gpu_info);
        #[cfg(target_os = "linux")]
        self.apply_window_color_scheme();
        self.sync_window_backdrop(false);
        #[cfg(target_os = "macos")]
        self.sync_macos_window_background();
        self.sync_subpixel_order();
        self.sync_keep_awake(); self.sync_shortcuts_inhibit_visibility();
        self.sync_window_opacity_on_create();
        self.apply_placement(event_loop);
        #[cfg(target_os = "macos")]
        if visible { self.sync_macos_panel_input(); }
        #[cfg(target_os = "macos")]
        if visible && let Some(w) = &mut self.win && w.native.panel.is_some() { w.show(focus); }
        if !self.announce_created(true) {
            #[cfg(target_os = "macos")]
            self.finish_macos_post_frame_setup();
            return Ok(());
        }
        self.first_frame_after_create(event_loop, visible, launcher);
        Ok(())
    }
}
