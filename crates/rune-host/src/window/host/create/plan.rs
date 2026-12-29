//! The window's creation plan: its attributes, size, visibility, frame and opening mode.

use super::*;

/// What the window is created with, and what the rest of creation still needs from it.
#[doc(hidden)] pub struct WindowPlan {
    #[doc(hidden)] pub attrs: winit::window::WindowAttributes,
    /// The size the attributes asked for, which only macOS reads again (its nonactivating panel).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub launcher: bool,
    #[doc(hidden)] pub visible: bool,
    #[doc(hidden)] pub effective_theme: Option<winit::window::Theme>,
    #[doc(hidden)] pub chrome: crate::app::Chrome,
    #[doc(hidden)] pub focus: bool,
    #[cfg(any(target_os = "windows", target_os = "macos", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    #[doc(hidden)] pub open_as: crate::windows::OpenAs,
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub defer_show: bool,
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    #[doc(hidden)] pub x11_defer_show: bool,
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub own_frame: bool,
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub forced_native_frame: bool,
    #[doc(hidden)] pub center_on_create: bool,
}

/// Whether macOS defers ordering a newly created ordinary window front (and its initial
/// maximized/full-screen transition) until after `MacWindowOptions::restorable_state`, explicit
/// native tabbing properties, `collection_behavior`, window level (`level` / `always_on_top`),
/// `click_through` hit-testing, and `transient_for` child-window attachment are applied.
/// Non-activating panels already create winit's backing window hidden and order their `NSPanel`
/// front separately.
#[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub const fn macos_defers_initial_show(
    nonactivating_panel: bool,
    has_restorable_state: bool,
    has_tabbing_config: bool,
    has_collection_behavior: bool,
    has_level: bool,
    always_on_top: bool,
    click_through: bool,
    has_transient_parent: bool,
) -> bool {
    !nonactivating_panel
        && (has_restorable_state
            || has_tabbing_config
            || has_collection_behavior
            || has_level
            || always_on_top
            || click_through
            || has_transient_parent)
}

/// Validates and records a configured [`TransientParent`](crate::TransientParent) on targets
/// outside Linux/BSD (macOS supports [`TransientParent::Window`]; other targets report
/// [`TransientOutcome::Unsupported`]).
#[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub fn resolve_non_unix_transient(
    window: &Window,
    handle: &crate::WindowHandle,
    parent: Option<&crate::TransientParent>,
) -> Option<crate::TransientOutcome> {
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::transient::configure(window, handle, parent)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, handle);
        parent.map(|_| crate::TransientOutcome::Unsupported)
    }
}

/// Whether X11 defers mapping a newly created window until pre-map hints (`WM_TRANSIENT_FOR`,
/// `_NET_WM_STATE_MODAL`, or `_NET_WM_STATE_SKIP_TASKBAR`) have been committed and synced on the
/// X server. Applies on every creation (including recreations after hide, close, or GPU release).
#[cfg_attr(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn x11_defers_initial_show(
    wayland: bool,
    has_transient_parent: bool,
    skip_taskbar: bool,
) -> bool {
    !wayland && (has_transient_parent || skip_taskbar)
}

impl Host {
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(unused_variables))]
    #[doc(hidden)] pub fn window_plan(&mut self, event_loop: &ActiveEventLoop, token: Option<String>, focus: bool) -> WindowPlan {
        let size = self.args.size.unwrap_or(self.geometry.size);
        let launcher = self.launcher();
        let wanted_visible = create_visible(launcher, self.started, self.options.visible);
        let visible = wanted_visible && !self.first_present.hold_on_create(wanted_visible, focus && !self.no_activate());
        let effective_theme = self.window_theme();
        #[allow(unused_mut)]
        let mut attrs = self.options.attributes_with_theme(
            self.app.rt().host.window_title.current().unwrap_or(&self.geometry.title),
            size,
            self.geometry.min_size,
            visible,
            effective_theme,
        ).with_active(focus);
        #[cfg(target_os = "macos")]
        if let Some(behavior) = self.native_handle.collection_behavior_override() {
            self.macos_window.collection_behavior = behavior;
        }
        #[cfg(target_os = "macos")]
        let defer_show = macos_defers_initial_show(
            self.macos_window.nonactivating_panel,
            self.macos_window.has_restorable_state(),
            self.macos_window.has_tabbing_config(),
            self.macos_window.collection_behavior.is_some(),
            self.macos_window.level.is_some(),
            self.options.always_on_top,
            self.native_handle.resolve_click_through(self.options.click_through),
            self.transient.has_parent(),
        ) || (!self.macos_window.nonactivating_panel
            && crate::platform::macos::handover::has_pending_placement());
        #[cfg(not(target_os = "macos"))]
        let defer_show = false;
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        let x11_defer_show = x11_defers_initial_show(
            self.wayland,
            self.transient.has_parent(),
            self.linux_window.skip_taskbar,
        ) || (!self.wayland && self.recreating_for_transparency);
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
        let x11_defer_show = false;
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if x11_defer_show {
            attrs = attrs.with_visible(false);
        }
        #[cfg(target_os = "macos")]
        if self.macos_window.nonactivating_panel || defer_show {
            attrs = attrs.with_visible(false).with_active(false);
        }
        let panel = cfg!(target_os = "macos") && self.macos_window.nonactivating_panel;
        let mut plan = self.reopen.create_plan(self.options.resizable, panel);
        let full_screen_monitor = plan
            .open_as
            .full_screens()
            .then(|| self.reopen.full_screen_display.as_ref())
            .flatten()
            .and_then(|target| crate::overlay::monitor_at(event_loop, target, None));
        #[cfg(target_os = "macos")]
        let mac_screens = (self.logical_position.is_none() && self.options.position.is_some())
            .then(crate::platform::macos::screen_bounds);
        #[cfg(target_os = "macos")]
        let mac_screens_ref = mac_screens.as_ref().map(|(s, f)| {
            let fallback = full_screen_monitor.as_ref().map_or(*f, |m| m.scale_factor());
            (s.as_slice(), fallback)
        });
        #[cfg(not(target_os = "macos"))]
        let mac_screens_ref = None;
        attrs = crate::window::placement::apply_initial_position_attrs(
            attrs,
            self.logical_position,
            &self.options,
            mac_screens_ref,
        );
        if !self.wayland && plan.position.is_some() {
            let (displays, fallback_scale) =
                crate::window::placement::event_loop_display_areas(event_loop, self.wayland);
            match self.reopen.offscreen_placement {
                crate::OffscreenPlacement::Drop => {
                    let frame_size =
                        crate::window::placement::size_for_plan(plan.size, attrs.inner_size);
                    plan.position = crate::window::placement::filter_reopen_position(
                        plan.position,
                        frame_size,
                        plan.open_as.full_screens(),
                        cfg!(target_os = "macos"),
                        &displays,
                        fallback_scale,
                    );
                }
                crate::OffscreenPlacement::ClampToNearest => {
                    let (pos, clamped_size) = crate::window::placement::clamp_reopen_frame(
                        plan.position,
                        plan.size,
                        attrs.inner_size,
                        attrs.min_inner_size,
                        self.aspect_ratio,
                        plan.open_as.full_screens(),
                        cfg!(target_os = "macos"),
                        &displays,
                        fallback_scale,
                    );
                    plan.position = pos;
                    plan.size = clamped_size;
                }
            }
        }
        let center_on_create = crate::window::placement::should_center_on_create(
            self.centered,
            self.options.position,
            self.logical_position,
            self.placement.is_some(),
            plan.position,
        );
        #[cfg(any(target_os = "windows", target_os = "macos", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
        let open_as = plan.open_as;
        attrs = apply_create_plan(attrs, plan, cfg!(target_os = "windows") || defer_show || x11_defer_show);
        if attrs.fullscreen.is_some() && self.reopen.full_screen_display.is_some() {
            attrs = attrs.with_fullscreen(Some(winit::window::Fullscreen::Borderless(full_screen_monitor)));
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            attrs = crate::windows::apply_unix_app_id(attrs, self.app_id.as_deref(), crate::app::app_id());
            attrs = crate::platform::app_icon::with_icon(attrs);
            if self.float_on_open { attrs = float_on_open::fixed(attrs, &self.options, size); }
            // `monitor_at(UnderPointer)` selects the monitor under the pointer and falls back to
            // the primary monitor (then `monitors[0]`), whereas winit's X11 scale guess falls back
            // directly to `monitors[0]`. Centring here uses `attrs.inner_size` because X11 WM
            // frame extents are unavailable before `map_window`: exact for borderless windows,
            // approximate by the WM border size for server-decorated windows without a post-map jump.
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            if !self.wayland && center_on_create
                && let Some(monitor) = crate::overlay::monitor_at(event_loop, &crate::DisplayTarget::UnderPointer, None)
            {
                let fallback = ((monitor.position().x, monitor.position().y), (monitor.size().width, monitor.size().height));
                let (work_origin, work_size) = crate::platform::x11::wm_state::work_area(fallback.0, fallback.1).unwrap_or(fallback);
                let (x, y) = crate::window::placement::centered_physical_position(
                    attrs.inner_size,
                    attrs.min_inner_size,
                    attrs.max_inner_size,
                    work_origin,
                    work_size,
                    monitor.scale_factor(),
                );
                attrs = attrs.with_position(winit::dpi::PhysicalPosition::new(x, y));
            }
            if !self.no_activate() && let Some(token) = token {
                let token = winit::window::ActivationToken::from_raw(token);
                attrs = winit::platform::startup_notify::WindowAttributesExtStartupNotify::with_activation_token(attrs, token);
            }
        }
        // Decide per window whether Rune draws the whole Linux window frame (caption buttons and
        // interior resize edges): GNOME Wayland by default, or any Wayland compositor / X11 when
        // `Titlebar::own_frame(true)` or `RUNE_LINUX_FRAME=1` asks for it (`titlebar::linux`).
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let (own_frame, forced_native_frame) = crate::titlebar::linux::choose_frame(event_loop, self.titlebar);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if own_frame { attrs = attrs.with_decorations(false); }
        let chrome = frame_chrome(self.chrome, self.titlebar, self.app.rt().titlebar_set());
        #[cfg(target_os = "macos")]
        let attrs = self.macos_window.apply_attributes(attrs, self.options.borderless, chrome.full_size_content);
        // Windows opens it hidden, then shows it cloaked until its first frame lands
        // (`Cloak`), so it never comes on screen empty. The show doesn't activate it: the cloak
        // does as it lifts, so the text services' start-up follows the frame.
        #[cfg(target_os = "windows")]
        if self.options.transparent && self.transparent_cpu_fallback.is_active() {
            // `WS_EX_NOREDIRECTIONBITMAP` is fixed at `CreateWindowExW` time and blocks GDI
            // `BitBlt`. Clearing it while keeping `transparent = true` lets `rune-window` enable
            // DWM per-pixel alpha via `DwmEnableBlurBehindWindow` for `CpuPainter`'s BGRA DIB.
            attrs = winit::platform::windows::WindowAttributesExtWindows::with_no_redirection_bitmap(attrs, false);
        }
        #[cfg(target_os = "windows")]
        let focus = focus && !self.no_activate();
        #[cfg(target_os = "windows")]
        let attrs = self.windows_window.apply_attributes(crate::platform::app_icon::with_icon(winit::platform::windows::WindowAttributesExtWindows::with_drag_and_drop(attrs.with_visible(false).with_active(false), false)));
        WindowPlan {
            attrs,
            size,
            launcher,
            visible,
            effective_theme,
            chrome,
            focus,
            #[cfg(any(target_os = "windows", target_os = "macos", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
            open_as,
            #[cfg(target_os = "macos")]
            defer_show,
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            x11_defer_show,
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            own_frame,
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            forced_native_frame,
            center_on_create,
        }
    }
}
