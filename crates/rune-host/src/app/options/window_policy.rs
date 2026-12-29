//! Native window appearance, placement, and platform policy builders on [`App`].

use super::{App, app_setters};

impl<S: 'static> App<S> {
    app_setters! { @set
        /// Configure this window's frame. Overlays retain their own native behaviour.
        chrome(chrome: crate::app::Chrome) => chrome;
        /// Native window policy, also retained by a single-window App.
        macos_window(options: crate::MacWindowOptions) => macos_window;
        /// Win32 native window policy, retained across recreation and ignored on other platforms.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, WindowsWindowOptions, el};
        ///
        /// App::new(AppSpec::new("Panel", (320.0, 200.0), || (), |_, _| el()))
        ///     .windows_window(WindowsWindowOptions::default().no_activate(true).tool_window(true))
        ///     .run();
        /// ```
        windows_window(options: crate::WindowsWindowOptions) => windows_window;
        /// Linux/BSD native window policy, retained across recreation and ignored on other platforms.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, LinuxWindowOptions, el};
        ///
        /// App::new(AppSpec::new("Panel", (320.0, 200.0), || (), |_, _| el()))
        ///     .linux_window(LinuxWindowOptions::default().skip_taskbar(true))
        ///     .run();
        /// ```
        linux_window(options: crate::LinuxWindowOptions) => linux_window;
        /// Requests that the platform keep the display awake while this window is shown (default
        /// `false`). Toggle at runtime with [`Tx::set_keep_awake`](crate::Tx::set_keep_awake) or
        /// [`WindowHandle::set_keep_awake`](crate::WindowHandle::set_keep_awake).
        ///
        /// Held while the window is shown and released cleanly on disable, hide, close, or drop:
        /// macOS uses `IOPMAssertionCreateWithName(kIOPMAssertionTypePreventUserIdleDisplaySleep)`,
        /// Windows uses refcounted `SetThreadExecutionState`, Linux Wayland binds
        /// `zwp_idle_inhibit_manager_v1` on the window's `wl_surface`, Linux X11 uses D-Bus
        /// `org.freedesktop.ScreenSaver` when `dbus` is enabled, iOS toggles refcounted
        /// `UIApplication.idleTimerDisabled` (restoring baseline), and web uses Wake Lock. Fails soft.
        ///
        /// To inhibit **system** sleep without keeping the display lit—or while windows are hidden,
        /// minimized, or closed—use [`KeepAwakeGuard::system`](crate::KeepAwakeGuard::system).
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// App::new(AppSpec::new("Wall", (1280.0, 720.0), || (), |_, _| el()))
        ///     .keep_awake(true)
        ///     .run();
        /// ```
        keep_awake(keep_awake: bool) => keep_awake;
        /// Requests that this focused window receive system keyboard shortcuts instead of the
        /// desktop shell or compositor (default `false`). Toggle at runtime with
        /// [`Tx::set_inhibit_shortcuts`](crate::Tx::set_inhibit_shortcuts) or
        /// [`WindowHandle::set_inhibit_shortcuts`](crate::WindowHandle::set_inhibit_shortcuts),
        /// and observe live state via
        /// [`Cx::shortcuts_inhibit_status`](crate::Cx::shortcuts_inhibit_status).
        ///
        /// Released immediately on blur, hide, minimize, close, drop, or disabling.
        inhibit_shortcuts(inhibit: bool) => inhibit_shortcuts;
        /// Initial mobile system chrome preferences (supported orientations, status bar visibility
        /// and style, home indicator auto-hide, and deferred screen-edge system gestures). Applied
        /// natively on iOS (`UIViewController`); stored as a zero-overhead no-op on desktop and
        /// web. Update at runtime with [`Tx::set_system_chrome`](crate::Tx::set_system_chrome) or
        /// [`WindowHandle::set_system_chrome`](crate::WindowHandle::set_system_chrome).
        system_chrome(chrome: crate::SystemChrome) => system_chrome;
        /// Preferred native light or dark chrome for this window, applied on creation and retained
        /// across native recreation. Defaults to [`ColorScheme::System`](crate::ColorScheme::System).
        ///
        /// On Windows this controls the native titlebar (`DWMWA_USE_IMMERSIVE_DARK_MODE`), on macOS
        /// `NSWindow.appearance`, on Wayland client-side decorations, and on X11
        /// `_GTK_THEME_VARIANT`. Update at runtime with
        /// [`Tx::set_color_scheme`](crate::Tx::set_color_scheme) or
        /// [`WindowHandle::set_color_scheme`](crate::WindowHandle::set_color_scheme), or override
        /// the whole app with [`AppHandle::set_color_scheme`](crate::AppHandle::set_color_scheme).
        /// Ignored on web and headless.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, ColorScheme, el};
        ///
        /// App::new(AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
        ///     .color_scheme(ColorScheme::Dark)
        ///     .run();
        /// ```
        color_scheme(scheme: crate::ColorScheme) => color_scheme;
        /// Opt-in whole-window system backdrop material ([`WindowBackdrop`](crate::WindowBackdrop)),
        /// applied on creation and retained across native window recreation. Defaults to
        /// [`WindowBackdrop::None`](crate::WindowBackdrop::None).
        ///
        /// On Windows 11 Build 22621+ transparent DirectComposition GPU windows
        /// (`WindowOptions::default().transparent(true)`), this applies the documented
        /// `DWMWA_SYSTEMBACKDROP_TYPE` attribute. Views read [`Cx::window_backdrop`](crate::Cx::window_backdrop)
        /// to see whether the OS accepted the backdrop attribute.
        ///
        /// By Microsoft design, Windows draws Mica, Mica Alt, and Desktop Acrylic on regular windows
        /// only while the window is the foreground window and shows its own solid neutral fallback
        /// when unfocused (so a non-activating regular window that never takes focus never shows the
        /// live material, even while `cx.window_backdrop().is_active()` is `true`). Pair `cx.window_backdrop()` with
        /// [`App::on_focus`](Self::on_focus) or [`El::on_window_focus`](crate::El::on_window_focus)
        /// when a view needs to distinguish "backdrop active and focused" from "backdrop active".
        /// Update at runtime with [`Tx::set_window_backdrop`](crate::Tx::set_window_backdrop) or
        /// [`WindowHandle::set_window_backdrop`](crate::WindowHandle::set_window_backdrop).
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, Color, WindowBackdrop, WindowOptions, el};
        ///
        /// struct State { focused: bool }
        ///
        /// let opts = WindowOptions::default().transparent(true);
        /// let spec = AppSpec::new("Notes", (800.0, 600.0), || State { focused: true }, |s, cx| {
        ///     // Check `s.focused` as well if you want a custom fill instead of Windows' flat
        ///     // unfocused fallback while the window is in the background.
        ///     let bg = if cx.window_backdrop().is_active() && s.focused {
        ///         Color::TRANSPARENT
        ///     } else {
        ///         rune::tok::theme(cx.system_dark()).bg
        ///     };
        ///     el().w_full().h_full().fill(bg)
        /// });
        /// App::new(spec)
        ///     .window_options(opts)
        ///     .window_backdrop(WindowBackdrop::Mica)
        ///     .on_focus(|s, focused, _| s.focused = focused)
        ///     .run();
        /// ```
        window_backdrop(backdrop: crate::WindowBackdrop) => window_backdrop;
    }

    app_setters! { @opt
        /// Draw this window's titlebar in the view, `Titlebar::height` points tall, with the
        /// window's own controls over it (see [`crate::Titlebar`]): macOS keeps its traffic lights,
        /// Windows gets caption buttons Rune draws, and `Cx::chrome_insets` says what they take.
        /// Mark the band `.window_drag()`.
        titlebar(titlebar: crate::Titlebar) => titlebar;
        /// Excludes this window from screen captures on Windows (`WDA_EXCLUDEFROMCAPTURE`), macOS
        /// (`NSWindowSharingNone`), and Android (`WindowManager.LayoutParams.FLAG_SECURE` plus
        /// `SurfaceView.setSecure`), applied before the window first shows and reapplied on native
        /// recreation or window attach. On Android, in-activity pages share one `Activity` window, so
        /// capture exclusion stays active while any visible page requests it. `false` explicitly
        /// restores normal capture visibility. Ignored on Linux, iOS, and web.
        ///
        /// When set, this takes precedence over `WindowsWindowOptions::exclude_from_capture` and
        /// `MacWindowOptions::exclude_from_capture`; when unset, those platform options still apply.
        /// Toggle at runtime with [`WindowHandle::set_exclude_from_capture`](crate::WindowHandle::set_exclude_from_capture).
        /// Capture exclusion is native best effort, not a security boundary.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// App::new(AppSpec::new("Private Notes", (480.0, 360.0), || (), |_, _| el()))
        ///     .exclude_from_capture(true)
        ///     .run();
        /// ```
        exclude_from_capture(exclude: bool) => exclude_from_capture;
    }

    app_setters! { @flag
        /// Size the window's height to its content, as SwiftUI's `.windowResizability(.contentSize)`
        /// does: the root lays out at its natural height for the window's width, the window opens
        /// at that height and follows it when the content changes, on the change's spring like
        /// `Tx::resize_window`. Give the root no fixed or `fill` height. Users still set the width.
        fit_content_height => fit_content_height;
        /// Ask a tiling window manager to float the window when it opens, with no window rule.
        /// On Linux the window maps at a fixed size (its minimum equals its maximum), which
        /// sway, Hyprland, niri and i3 float; once its first frame is shown, the window's own
        /// minimum and maximum apply and the user can resize it. Ignored elsewhere.
        float_on_open => float_on_open;
        /// The window's first open shows it without taking focus or activating the app, so the
        /// window the user works in keeps its keys and a press it holds. A later `open` or `focus`
        /// activates it. macOS and Windows; elsewhere the window manager decides.
        open_inactive => open_inactive;
        /// macOS: run as an accessory (menu-bar) app: no Dock icon, no default menu bar, and
        /// launching doesn't activate the app or take focus. The app installs its own menu if it
        /// wants one (`standard_menus` gives it Close, Minimize and Edit), and may change the
        /// activation policy later. No effect on other platforms.
        accessory => accessory;
        /// macOS: add the standard menu items every Mac app has to the menu bar of this process
        /// (hidden for an accessory app, whose key equivalents still work): an Edit menu (Undo ⌘Z,
        /// Redo ⇧⌘Z, Cut, Copy, Paste, Select All) and Window › Minimize ⌘M and Close ⌘W, each
        /// sent to the first responder. AppKit windows in the process (an open panel, an updater)
        /// get their editing and close keys back. In a Rune window every one of these keys still
        /// reaches focused [`El::on_physical_input`](crate::El::on_physical_input) handlers, text
        /// fields, `on_key` and shortcuts first, once, exactly as without the menu; a ⌘W or ⌘M
        /// nothing takes then closes or minimizes a window that has that title-bar button, as a
        /// click on it would (`on_close` and `keep_running` apply). Elements that consume raw keys in
        /// `on_physical_input` (VM consoles, terminals, remote desktops) can check
        /// [`Tx::key_fallback`](crate::Tx::key_fallback) and return `false` when `Some(_)` so
        /// handed-over Close/Minimize keys (including menu clicks and System Settings remaps) still
        /// reach the window. No Quit item.
        /// Existing menus and custom `MenuItem`s are kept; items go into menus of the same title.
        /// Installed once per process when the first window of an app with it starts. With the
        /// default `macos-standard-menus` feature on, regular apps whose bar is still winit's
        /// default get these items automatically; off, call this or configure menus. macOS only.
        standard_menus => standard_menus, super::super::shell_hooks::menu_register;
    }

    app_setters! { @map
        /// Keep this window's content area at `ratio = (width, height)` while the user resizes it
        /// (for example `(9.0, 19.5)` for a portrait device preview), composing with the window's
        /// minimum and maximum content sizes. Retained across native window recreation; update or
        /// clear at runtime with [`Tx::set_window_aspect_ratio`](crate::Tx::set_window_aspect_ratio)
        /// or [`WindowHandle::set_aspect_ratio`](crate::WindowHandle::set_aspect_ratio).
        ///
        /// Enforced during user resizes on macOS (`NSWindow.contentAspectRatio`), Windows
        /// (`WM_SIZING` content-area adjustment), and X11 (`WM_NORMAL_HINTS` `PAspect`); Wayland
        /// exposes no toplevel aspect-ratio protocol for user drags. Programmatic resizes
        /// ([`Tx::resize_window`](crate::Tx::resize_window),
        /// [`WindowHandle::resize`](crate::WindowHandle::resize)) that overflow the screen's usable
        /// area (or `max_size`) also scale their content area down proportionally at this ratio
        /// without shrinking below `min_size`. Ignored on iOS, Android, and the web. Non-positive
        /// or non-finite values clear the constraint.
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// App::new(AppSpec::new("Device", (360.0, 780.0), || (), |_, _| el()))
        ///     .aspect_ratio((9.0, 19.5))
        ///     .run();
        /// ```
        aspect_ratio(ratio: (f32, f32)) => aspect_ratio = crate::window::spec::sanitize_aspect_ratio(Some(ratio));
    }

    /// Portable and platform options for this app's window (transparency, size limits,
    /// resizability, `.macos(...)`, `.windows(...)`, `.linux(...)`, `WindowOptions::launcher_panel()`, ...).
    /// Replaces prior `macos_window` / `windows_window` / `linux_window` settings while preserving prior
    /// `resize_edges` and `transient_for` / `modal` overrides unless `options` sets them
    /// explicitly. `WindowSpec::from_app` starts from them, and `WindowSpec::options` replaces
    /// them. On web
    /// and Android, [`WindowOptions::transparent`](crate::WindowOptions::transparent) makes the
    /// canvas or `RuneView` surface transparent so content behind it shows through; desktop-only
    /// fields (size limits, resizability, placement) are ignored.
    pub fn window_options(mut self, options: crate::WindowOptions) -> Self {
        if let Some(after) = options.apply_to(&mut self.window_options, &mut self.macos_window, &mut self.windows_window, &mut self.linux_window, &mut self.resize_edges, &mut self.transient) {
            self.rest_after = after;
        }
        self.placement.override_from_options(&self.window_options);
        self
    }

    /// Sets the key identifying this app's primary window (defaults to `"main"`).
    ///
    /// Flows to [`Runtime::window_key`](crate::Runtime::window_key),
    /// [`Cx::window_key`](crate::Cx::window_key), [`Tx::window_key`](crate::Tx::window_key),
    /// [`WindowHandle::key`](crate::WindowHandle::key),
    /// [`FrameStageEvent::window`](crate::FrameStageEvent::window),
    /// [`FrameEncoded::window`](crate::FrameEncoded::window),
    /// [`FramePresented::window`](crate::FramePresented::window), and per-window diagnostics.
    /// Useful on web when an app mounts onto a `<canvas id="…">` via [`Self::canvas_id`] and
    /// shares code with sibling [`WebIsland`](crate::WebIsland) canvases keyed by their canvas id.
    ///
    /// Passing an empty or whitespace-only string clears the override and falls back to `"main"`.
    /// When wrapping an `App` in [`WindowSpec::from_app`](crate::WindowSpec::from_app), that
    /// spec's explicit key takes precedence.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Island", (480.0, 320.0), || (), |_, _| el()))
    ///     .canvas_id("island")
    ///     .window_key("island")
    ///     .run();
    /// ```
    pub fn window_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.window_key = (!key.trim().is_empty()).then_some(key);
        let resolved = self.window_key.as_deref().unwrap_or(crate::app::DEFAULT_WINDOW_KEY);
        self.saved_state.rebind_staged_key(resolved);
        self
    }

    /// Override the desktop application id this window reports (Wayland `app_id`, X11 `WM_CLASS`,
    /// and Wayland `xdg_activation_v1` token requests) so compositor window rules can match this
    /// window independently of the process-wide [`crate::set_app_id`].
    ///
    /// Retained across native window recreation (such as Wayland hide/reopen and
    /// [`App::release_gpu_when_closed`]). Passing an empty or whitespace-only string clears the
    /// override so the window falls back to [`crate::set_app_id`]. Ignored on macOS, Windows,
    /// iOS, Android, and the web.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, WindowSpec, el};
    ///
    /// rune::set_app_id("io.example.Main");
    /// let app = App::new(AppSpec::new("Chooser", (640.0, 480.0), || (), |_, _| el()))
    ///     .app_id("io.example.Main.FileChooser");
    /// let _spec = WindowSpec::from_app("chooser", app);
    /// ```
    pub fn app_id(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        self.app_id = crate::windows::normalize_app_id(Some(&id));
        self
    }

    /// Open the window maximized, as a window saved maximized reopens. The size it opens at
    /// stays what restoring it returns to.
    pub fn maximized(mut self, maximized: bool) -> Self {
        self.open_as = self.open_as.maximized(maximized);
        self
    }

    /// Open the window full screen, as a window saved full screen reopens (Electron's
    /// `setFullScreen(true)`): borderless over the display it opens on, on Windows and Linux.
    /// Leaving full screen returns to the frame it opened at, maximized if `maximized` is on too.
    pub fn full_screen(mut self, full_screen: bool) -> Self {
        self.open_as = self.open_as.full_screen(full_screen);
        if !full_screen {
            self.placement.full_screen_display = None;
        }
        self
    }

    /// Open the window full screen on `display`. If `display` is disconnected or unknown when the
    /// window opens, falls back to the primary or compositor-chosen display (matching
    /// [`DisplayTarget`](crate::DisplayTarget)). Leaving full screen returns to the frame it
    /// opened at, maximized if `maximized` is on too.
    pub fn full_screen_on(mut self, display: crate::DisplayTarget) -> Self {
        self.open_as = self.open_as.full_screen(true);
        self.placement.full_screen_display = Some(display);
        self
    }

    /// Sets how a restored window frame (from [`Self::window_placement`] or a recreated hidden
    /// window) is handled when it lies outside the connected displays.
    ///
    /// Defaults to [`OffscreenPlacement::Drop`](crate::OffscreenPlacement::Drop), which drops the
    /// saved position when no connected display shows a grabbable portion of the frame's top strip
    /// and leaves the saved size unchanged. Pass
    /// [`OffscreenPlacement::ClampToNearest`](crate::OffscreenPlacement::ClampToNearest) to pick
    /// the most-overlapping (or nearest) display, shrink an oversized frame proportionally to fit,
    /// and shift the origin inside its work area before the first frame is shown.
    ///
    /// Applies on macOS, Windows, and X11; ignored on Wayland (where compositors own window
    /// positions), web, iOS, and Android.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, OffscreenPlacement, WindowPlacement, el};
    ///
    /// let saved = WindowPlacement {
    ///     position: (2000, 100),
    ///     content_size: (1600, 1000),
    ///     scale: 1.0,
    ///     ..Default::default()
    /// };
    /// App::new(AppSpec::new("Notes", (640.0, 480.0), || (), |_, _| el()))
    ///     .window_placement(saved)
    ///     .offscreen_placement(OffscreenPlacement::ClampToNearest)
    ///     .run();
    /// ```
    pub fn offscreen_placement(mut self, policy: crate::OffscreenPlacement) -> Self {
        self.placement.offscreen_placement = policy;
        self
    }

    /// Opts into Rune's loopback-only live inspector socket (`rune-inspect` v2 JSON-RPC) on
    /// Android and iOS for real-device automation over `adb forward` or `iproxy`.
    ///
    /// Accepts only strict loopback endpoints: `127.0.0.1:<port>`, `[::1]:<port>`, or
    /// `localabstract:<name>` (Android abstract Unix socket). Never listens unless explicitly
    /// configured, and is refused in release builds unless compiled with `rune/tooling` or
    /// `rune/hot`.
    pub fn inspect_socket(mut self, endpoint: impl Into<String>) -> Self {
        self.inspect_socket = Some(endpoint.into());
        self
    }
}
