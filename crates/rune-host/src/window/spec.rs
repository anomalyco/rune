//! Window descriptions shared by the native shell and deterministic headless selection.
use crate::app::{App, AppSpec};

#[doc(hidden)] pub mod display;
mod erased;
#[cfg(test)]
mod erased_tests;
#[doc(hidden)] pub mod limits;
#[doc(hidden)] pub mod options;
#[doc(hidden)] pub mod resize_edges;
#[doc(hidden)] pub mod shared;
#[doc(hidden)] pub mod transient;

pub use display::{Display, OffscreenPlacement, ResizeAnchor, ResizeEdge, RunOptions, WindowPlacement};
pub use erased::{AnyWindowSpec, open_window};
pub use options::{LinuxWindowOptions, MacColorSpace, MacTabbingMode, MacWindowOptions, WindowOptions, WindowsWindowOptions};
pub use resize_edges::ResizeEdges;
pub use shared::{SharedWindowSpec, scene_window};
pub use transient::{TransientOutcome, TransientParent};

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use shared::{downcast_scene_windows, new_shared_window_request};
#[doc(hidden)] pub use shared::take_shared_window_request;
#[doc(hidden)] pub use transient::TransientSpec;
#[cfg(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))))]
#[doc(hidden)] pub use transient::is_valid_wayland_handle;

#[doc(hidden)] pub use display::{OpenAs, PlaceRequest};
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub use display::{macos_appkit_rect_to_top_down_points, macos_safe_area_insets, macos_visible_frame_to_work_area};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use display::native_bounds_for;
#[cfg(any(test, feature = "test-hooks", not(target_arch = "wasm32")))]
#[doc(hidden)] pub use erased::flatten;
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))] #[doc(hidden)] pub use erased::{has_opened, take_opened, validate};
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "json"))), allow(unused_imports))]
#[doc(hidden)] pub use erased::flatten_with_overlays;
#[doc(hidden)] pub use limits::WindowSizeLimits;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use limits::{SizeLimitOp, plan_size_limit_ops};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use options::needs_no_redirection_bitmap;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use options::{apply_unix_app_id, effective_app_id};
#[doc(hidden)] pub use options::{normalize_app_id, normalize_represented_file, sanitize_aspect_ratio};
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use options::{
    LAUNCHER_PANEL_COLLECTION_BEHAVIOR, MAC_COLLECTION_CAN_JOIN_ALL_APPLICATIONS,
    MAC_COLLECTION_CAN_JOIN_ALL_SPACES, MAC_COLLECTION_FULL_SCREEN_AUXILIARY,
    MAC_COLLECTION_IGNORES_CYCLE, MAC_COLLECTION_MOVE_TO_ACTIVE_SPACE, MAC_COLLECTION_STATIONARY,
    OVERLAY_PANEL_COLLECTION_BEHAVIOR, RejoinAction, TabbingEligibility, can_add_tabbed_window,
    rejoin_spaces_action, sanitize_collection_behavior,
};
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub use options::{represented_file_title, represented_path_is_dir};

/// Forward per-window `App<S>` builder methods onto `WindowSpec<S>` so new builders don't drift.
macro_rules! forward_app_builders {
    ($(
        $(#[$meta:meta])*
        $name:ident $(=> $target:ident)? ($($arg:ident : $ty:ty),* $(,)?)
    );* $(;)?) => {
        $(
            $(#[$meta])*
            #[inline]
            pub fn $name(mut self, $($arg: $ty),*) -> Self {
                self.app = forward_app_builders!(@call self.app, $name $(, $target)?, ($($arg),*));
                self
            }
        )*
    };
    (@call $app:expr, $name:ident, ($($arg:ident),*)) => { $app.$name($($arg),*) };
    (@call $app:expr, $_name:ident, $target:ident, ($($arg:ident),*)) => { $app.$target($($arg),*) };
}

/// One independent retained tree and app state. Share Live handles or application services
/// between states; events, focus, animation clocks and redraws remain window-local.
pub struct WindowSpec<S: 'static> {
    pub key: String,
    pub app: App<S>,
    pub options: WindowOptions,
    /// Runs on the event thread after native creation. Not called by headless tooling.
    pub on_created: Option<Box<dyn FnOnce(crate::window::WindowHandle)>>,
}

impl<S: 'static> WindowSpec<S> {
    pub fn new(key: impl Into<String>, app: AppSpec<S>) -> Self {
        Self::from_app(key, App::new(app))
    }
    /// Preserve AppHandle, windowless, keep-running and GPU-release behavior for this window.
    /// Closing a default window removes only it; quitting any app exits the whole event loop.
    /// RunOptions controls factory display discovery and tooling/window selection. App::args
    /// replaces the selected window's arguments (including native/headless mode). Isolate a
    /// host CLI before factory discovery with run_windows_with_args(options, [], factory).
    /// App::accessory is process-level: use run_windows_with(RunOptions, factory) instead.
    /// AppHandle::set_dock_icon remains global.
    pub fn from_app(key: impl Into<String>, mut app: App<S>) -> Self {
        let key = key.into();
        app.saved_state.rebind_staged_key(&key);
        Self { key, options: app.window_options.clone(), app, on_created: None }
    }

    /// Returns any initial saved-state bytes attached to this window (via
    /// [`Self::with_saved_state`] or staged by the platform host for this window's key).
    pub fn initial_saved_state(&self) -> Option<&[u8]> {
        self.app.initial_saved_state()
    }
    forward_app_builders! {
        /// Configure this window's frame, including headless traffic-light placement.
        chrome(chrome: crate::app::Chrome);
        /// This window draws its own titlebar, like `App::titlebar`.
        titlebar(titlebar: crate::Titlebar);
        /// Composite this window's translucent fills, blurs, shadows, images and video in sRGB
        /// (gamma) space instead of linear light, matching CSS and Core Animation. With a
        /// `Compositor`, `Frame::srgb_blend` says which encoding its passes must match.
        srgb_blend(enabled: bool);
        /// This window's font smoothing (`App::font_smoothing`).
        font_smoothing(mode: crate::FontSmoothing);
        /// Whether whole mouse-wheel notches glide rather than jump (`App::wheel_glide`).
        wheel_glide(on: bool);
        /// Easing curve used for whole mouse-wheel notches (`App::wheel_curve`).
        wheel_curve(curve: crate::WheelCurve);
        /// Window points scrolled per mouse-wheel line/notch (`App::wheel_line`).
        wheel_line(points: f32);
        /// Multiplier applied to precise trackpad/touchpad scroll deltas (`App::trackpad_scroll_multiplier`).
        trackpad_scroll_multiplier(multiplier: f32);
        /// Whether phased trackpad gestures synthesize edge rubber-band and release coasting (`App::trackpad_momentum`).
        trackpad_momentum(on: bool);
        /// Maximum number of native `El::system_material` views this window may host at once
        /// (default [`crate::MAX_NATIVE_MATERIALS`], clamped to 64), like
        /// [`App::max_native_materials`].
        max_native_materials(max: usize);
        /// Per-window `(max_bytes, max_entries)` cold memo cap for offscreen `virtual_rows`
        /// entries, like [`App::virtual_row_cold_budget`].
        virtual_row_cold_budget(max_bytes: u64, max_entries: usize);
        /// Cap the wake rate (Hz) used when `El::reveal` word fades are the only active animation
        /// in this window (`0.0`, default = full display rate; `30.0` divides 60 Hz and 120 Hz
        /// displays cleanly), like [`App::reveal_fps`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("chat", AppSpec::new("Chat", (720.0, 540.0), || (), |_, _| el()))
        ///     .reveal_fps(30.0);
        /// let _ = spec;
        /// ```
        reveal_fps(fps: f32);
        /// Mount this window onto an existing `<canvas id="…">` on web, like [`App::canvas_id`].
        /// Ignored on native.
        canvas_id(id: impl Into<String>);
        /// Size this window's height to its content, like `App::fit_content_height`.
        fit_content_height();
        /// Which edge or corner stays fixed when Rune resizes this window, like [`App::resize_anchor`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, ResizeAnchor, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("launcher", AppSpec::new("Launcher", (600.0, 400.0), || (), |_, _| el()))
        ///     .fit_content_height()
        ///     .resize_anchor(ResizeAnchor::Bottom);
        /// let _ = spec;
        /// ```
        resize_anchor(anchor: crate::ResizeAnchor);
        /// Keep this window's content area at `ratio = (width, height)` during user resizes,
        /// like [`App::aspect_ratio`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("device", AppSpec::new("Device", (360.0, 780.0), || (), |_, _| el()))
        ///     .aspect_ratio((9.0, 19.5));
        /// let _ = spec;
        /// ```
        aspect_ratio(ratio: (f32, f32));
        /// Ask a tiling window manager to float this window when it opens, like `App::float_on_open`.
        float_on_open();
        /// Override this window's Wayland `app_id` and X11 `WM_CLASS`, like [`App::app_id`].
        /// Falls back to [`crate::set_app_id`] when unset or blank. Ignored on non-Linux platforms.
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let _spec = WindowSpec::new("chooser", AppSpec::new("Chooser", (640.0, 480.0), || (), |_, _| el()))
        ///     .app_id("io.example.Main.FileChooser");
        /// ```
        app_id(id: impl Into<String>);
        /// Maximum time on Wayland for programmatic close or app quit to wait for a pending
        /// [`WindowHandle::flash(true)`](crate::WindowHandle::flash) request to be processed by
        /// the compositor, like [`App::flash_wait`]. `None` (default) and `Some(Duration::ZERO)`
        /// disable waiting. Ignored off Wayland, headless, and on web.
        flash_wait(wait: Option<std::time::Duration>);
        /// Open this window without taking focus from the window that has it, such as a window a
        /// tab is dragged into while the press stays with its strip. A later `open` or `focus`
        /// activates it.
        inactive => open_inactive();
        /// Open this window maximized, like `App::maximized`.
        maximized(maximized: bool);
        /// Open this window full screen, like `App::full_screen`.
        full_screen(full_screen: bool);
        /// Exclude this window from screen captures on Windows, macOS, and Android, like `App::exclude_from_capture`.
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
        ///     .exclude_from_capture(true);
        /// let _ = spec;
        /// ```
        exclude_from_capture(exclude: bool);
        /// Keep the display awake while this window is shown, like [`App::keep_awake`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("wall", AppSpec::new("Wall", (1280.0, 720.0), || (), |_, _| el()))
        ///     .keep_awake(true);
        /// let _ = spec;
        /// ```
        keep_awake(keep_awake: bool);
        /// Deliver system keyboard shortcuts to this window while focused, like [`App::inhibit_shortcuts`].
        inhibit_shortcuts(inhibit: bool);
        /// Initial mobile system chrome preferences, like [`App::system_chrome`].
        system_chrome(chrome: crate::SystemChrome);
        /// Preferred native light or dark chrome for this window, like [`App::color_scheme`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, ColorScheme, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
        ///     .color_scheme(ColorScheme::Dark);
        /// let _ = spec;
        /// ```
        color_scheme(scheme: crate::ColorScheme);
        /// Opt-in whole-window system backdrop material, like [`App::window_backdrop`].
        /// On Windows 11, DWM draws the material only while the window is the foreground window
        /// and shows its own flat fallback while unfocused (so a non-activating window never shows
        /// the live material even while [`Cx::window_backdrop`](crate::Cx::window_backdrop) is
        /// active); pair with [`Self::on_focus`] if the view needs to distinguish focused state.
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowBackdrop, WindowOptions, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
        ///     .options(WindowOptions::default().transparent(true))
        ///     .window_backdrop(WindowBackdrop::Mica);
        /// let _ = spec;
        /// ```
        window_backdrop(backdrop: crate::WindowBackdrop);
        /// Send `Key::Modifier` presses and releases to this window, like `App::modifier_keys`.
        modifier_keys();
        /// Deliver hardware media transport keys ([`Key::Media`](crate::Key::Media)) to this window, like [`App::media_keys`](crate::App::media_keys).
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("player", AppSpec::new("Player", (480.0, 320.0), || (), |_, _| el()))
        ///     .media_keys();
        /// let _ = spec;
        /// ```
        media_keys();
        /// Installs an opt-in declarative [`Keymap`](crate::Keymap) for this window, like [`App::keymap`](crate::App::keymap).
        keymap(keymap: crate::Keymap);
        /// Tab visits every focusable control in this window, like `App::tab_visits_controls`.
        tab_visits_controls(on: bool);
        /// Release this window's GPU device and renderer when it closes, like `App::release_gpu_when_closed`.
        release_gpu_when_closed();
        /// Release this window's GPU device, renderer, and surface after it stays minimized for
        /// `after`, like [`App::release_gpu_when_minimized`].
        release_gpu_when_minimized(after: std::time::Duration);
        /// Release only this window's surface after it stays hidden or minimized for `after`, like [`App::release_surface_when_hidden`].
        release_surface_when_hidden(after: std::time::Duration);
        /// Sets how this window responds to GPU device loss or uncaptured errors, like
        /// [`App::gpu_loss_policy`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, GpuLossPolicy, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("main", AppSpec::new("Main", (800.0, 600.0), || (), |_, _| el()))
        ///     .gpu_loss_policy(GpuLossPolicy::Terminal);
        /// let _ = spec;
        /// ```
        gpu_loss_policy(policy: crate::GpuLossPolicy);
        /// Configure CPU-first startup and handover for this window, like [`App::cpu_first`].
        /// Requires the default-on `cpu-boot` feature on `rune`; without it, windows open directly
        /// on the GPU and explicit CPU-first requests warn once per process.
        ///
        /// ```no_run
        /// use rune::{AppSpec, CpuFirst, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("plan", AppSpec::new("Plan", (960.0, 640.0), || (), |_, _| el()))
        ///     .cpu_first(CpuFirst::Only);
        /// let _ = spec;
        /// ```
        cpu_first(mode: crate::CpuFirst);
        /// Configure native keyboard dispatch timing for this window, like
        /// [`App::keyboard_dispatch`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, KeyboardDispatch, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("transport", AppSpec::new("Transport", (800.0, 520.0), || (), |_, _| el()))
        ///     .keyboard_dispatch(KeyboardDispatch::Immediate);
        /// let _ = spec;
        /// ```
        keyboard_dispatch(mode: crate::KeyboardDispatch);
        /// Configure native pointer press/release dispatch timing for this window, like
        /// [`App::pointer_dispatch`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, PointerDispatch, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("transport", AppSpec::new("Transport", (800.0, 520.0), || (), |_, _| el()))
        ///     .pointer_dispatch(PointerDispatch::Immediate);
        /// let _ = spec;
        /// ```
        pointer_dispatch(mode: crate::PointerDispatch);
        /// Configure the Windows drag-only synchronized resize path for this window, like
        /// [`App::resize_sync`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, ResizeSync, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("settings", AppSpec::new("Settings", (620.0, 520.0), || (), |_, _| el()))
        ///     .resize_sync(ResizeSync::On);
        /// let _ = spec;
        /// ```
        resize_sync(mode: crate::ResizeSync);
        /// Name the effect pipelines this window compiles ahead of their first use, like [`App::prewarm_effects`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, PrewarmEffects, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
        ///     .prewarm_effects(PrewarmEffects::BACKDROP_BLUR);
        /// let _ = spec;
        /// ```
        prewarm_effects(effects: impl Into<crate::PrewarmEffects>);
        /// Register custom [`ShaderSpec`](crate::ShaderSpec)s this window compiles ahead of their
        /// first use, like [`App::prewarm_shaders`].
        prewarm_shaders(specs: impl IntoIterator<Item = crate::ShaderSpec>);
        on_focus(f: fn(&mut S, bool, &mut crate::Tx));
        on_modifiers(f: fn(&mut S, crate::Mods, &mut crate::Tx));
        /// This window going off screen and back, like `App::on_visibility`.
        on_visibility(f: fn(&mut S, bool, &mut crate::Tx));
        /// Runs when the host's network reachability or path properties change, like [`App::on_network_change`].
        on_network_change(f: fn(&mut S, crate::NetworkStatus, &mut crate::Tx));
        /// Runs when the active OS keyboard input source or IME conversion mode changes, like [`App::on_input_source_change`].
        on_input_source_change(f: fn(&mut S, crate::InputSource, &mut crate::Tx));
        /// Called when a file drag enters (`true`) or leaves/drops on (`false`) this window, like
        /// [`App::on_file_drag`].
        on_file_drag(f: impl Fn(&mut S, bool, &mut crate::Tx) + 'static);
        /// Called once when a programmatic frame request lands or is superseded, like
        /// [`App::on_frame_landed`].
        on_frame_landed(f: impl Fn(&mut S, crate::FrameLanded, &mut crate::Tx) + 'static);
        /// Runs when this window rests, like `App::on_rest`.
        on_rest(f: fn(&mut S, &mut crate::Tx) -> bool);
        /// Runs when the operating system reports memory pressure, like [`App::on_memory_warning`].
        on_memory_warning(f: fn(&mut S, &mut crate::Tx) -> bool);
        /// Serializes this window's state when the OS saves instance state, like [`App::on_save_state`].
        on_save_state(save: impl FnMut(&S) -> Vec<u8> + 'static);
        /// Restores saved bytes before `setup` and the first `view`, like [`App::on_restore_state`].
        on_restore_state(restore: impl FnMut(&mut S, &[u8]) + 'static);
        /// Pairs [`Self::on_save_state`] and [`Self::on_restore_state`], like [`App::saved_state`].
        saved_state(save: impl FnMut(&S) -> Vec<u8> + 'static, restore: impl FnMut(&mut S, &[u8]) + 'static);
        /// Supplies an initial saved-state payload for this window, like [`App::with_saved_state`].
        with_saved_state(bytes: Vec<u8>);
        /// Runs periodically while this window draws continuously without resting, like
        /// [`App::on_active_trim`].
        on_active_trim(f: fn(&mut S, &mut crate::Tx) -> bool);
        /// Removes any [`Self::on_active_trim`] callback registered on this window, like
        /// [`App::clear_on_active_trim`].
        clear_on_active_trim();
        /// This window's editor's input method events, like `App::on_ime`.
        on_ime(f: fn(&mut S, &crate::Ime, &mut crate::Tx) -> bool);
        /// Predictive back gesture handler for this window, like [`App::on_back_gesture`].
        on_back_gesture(f: fn(&mut S, crate::BackGestureEvent, &mut crate::Tx) -> bool);
        /// In-window handler for text-field menus, like [`App::on_field_menu`].
        on_field_menu(f: fn(&mut S, rune_el::popup_menu::FieldMenuRequest, &mut crate::Tx));
        /// In-window handler for pop-up and context menus, like [`App::on_popup_menu`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, PopupMenuRequest, Tx, WindowSpec, el};
        ///
        /// let _spec = WindowSpec::new("main", AppSpec::new("Main", (480.0, 320.0), || (), |_, _| el()))
        ///     .on_popup_menu(|_: &mut (), _req: PopupMenuRequest, _tx: &mut Tx| {});
        /// ```
        on_popup_menu(f: fn(&mut S, rune_el::popup_menu::PopupMenuRequest, &mut crate::Tx));
        /// Routes pop-up and context menus to `on_popup_menu` / `on_field_menu` on macOS and
        /// Windows too (default `false`), like [`App::in_window_popup_menus`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, PopupMenuRequest, Tx, WindowSpec, el};
        ///
        /// let _spec = WindowSpec::new("main", AppSpec::new("Main", (480.0, 320.0), || (), |_, _| el()))
        ///     .in_window_popup_menus(true)
        ///     .on_popup_menu(|_: &mut (), _req: PopupMenuRequest, _tx: &mut Tx| {});
        /// ```
        in_window_popup_menus(enabled: bool);
        /// Intercepts a native close request before hiding or closing this window, like
        /// [`App::on_close_request`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, CloseResponse, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("draft", AppSpec::new("Draft", (480.0, 320.0), || true, |_, _| el()))
        ///     .on_close_request(|dirty, _| {
        ///         if *dirty { CloseResponse::Defer } else { CloseResponse::Close }
        ///     });
        /// let _ = spec;
        /// ```
        on_close_request(f: fn(&mut S, &mut crate::Tx) -> crate::CloseResponse);
        /// [`App::on_quit_request`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, QuitResponse, WindowSpec, el};
        ///
        /// let _window = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 320.0), || true, |_, _| el()))
        ///     .on_quit_request(|dirty, _| {
        ///         if *dirty { QuitResponse::Defer } else { QuitResponse::Quit }
        ///     });
        /// ```
        on_quit_request(f: fn(&mut S, &mut crate::Tx) -> crate::QuitResponse);
        /// Like [`App::on_quit_request_with_reason`](crate::App::on_quit_request_with_reason).
        ///
        /// ```no_run
        /// use rune::{AppSpec, QuitReason, QuitResponse, WindowSpec, el};
        ///
        /// let _window = WindowSpec::new("notes", AppSpec::new("Notes", (480.0, 320.0), || true, |_, _| el()))
        ///     .on_quit_request_with_reason(|dirty, reason, _| {
        ///         if reason == QuitReason::SessionEnd || !*dirty { QuitResponse::Quit } else { QuitResponse::Defer }
        ///     });
        /// ```
        on_quit_request_with_reason(f: fn(&mut S, crate::QuitReason, &mut crate::Tx) -> crate::QuitResponse);
        /// Like [`App::on_quit_key`](crate::App::on_quit_key).
        on_quit_key(f: fn(&mut S, crate::QuitKeyEvent, &mut crate::Tx) -> crate::QuitKeyResponse);
        /// Runs once with the failure reason when initial native creation fails and the host
        /// finishes, immediately before `on_close`, like [`App::on_open_failed`].
        on_open_failed(f: fn(&mut S, &str, &mut crate::Tx));
        /// Runs whenever this window closes, like `App::on_close`.
        on_close(f: fn(&mut S, &mut crate::Tx));
        /// Runs in this window when the app starts to quit, like `App::on_quit`.
        on_quit(f: fn(&mut S, &mut crate::Tx));
        /// Registers a bounded background cleanup hook for accepted interactive quits, like
        /// [`App::on_quit_cleanup`](crate::App::on_quit_cleanup).
        ///
        /// Multiple windows registering `on_quit_cleanup` share one barrier and one deadline
        /// (the maximum registered `timeout`).
        on_quit_cleanup(timeout: std::time::Duration, f: fn(&mut S, crate::QuitCleanup, &mut crate::Tx));
        /// Controls whether this window stays visible during an active `on_quit_cleanup` phase
        /// so it can show cleanup progress, like
        /// [`App::keep_visible_during_quit_cleanup`](crate::App::keep_visible_during_quit_cleanup).
        keep_visible_during_quit_cleanup(keep: bool);
        /// Runs `enter` before and `leave` after each event-handling turn of this window, like `App::turn_scope`.
        turn_scope(enter: fn(&mut S), leave: fn(&mut S));
        /// Like [`App::turn_scope_with_key`](crate::App::turn_scope_with_key).
        turn_scope_with_key(enter: fn(&mut S, Option<&str>), leave: fn(&mut S, Option<&str>));
        /// Runs when the app is reopened, like `App::on_reopen`.
        on_reopen(f: fn(&mut S, bool, &mut crate::Tx) -> bool);
        /// Runs when the system sleeps, wakes, locks/unlocks the screen, or changes the active user session, like [`App::on_power`].
        on_power(f: fn(&mut S, crate::app::shell_hooks::PowerEvent, &mut crate::Tx));
        /// Runs when the system wall clock, time zone, or sleep/wake boundary changes, like
        /// [`App::on_clock_change`].
        on_clock_change(f: fn(&mut S, crate::ClockChangeKind, &mut crate::Tx));
        /// macOS: runs when the active Space changes, like [`App::on_active_space`].
        on_active_space(f: fn(&mut S, &mut crate::Tx));
        /// Runs when the OS clipboard changes, like [`App::on_clipboard_change`].
        on_clipboard_change(f: fn(&mut S, &mut crate::Tx));
        /// Receives links opened with the app, like `App::on_open_url`.
        on_open_url(f: fn(&mut S, &str, &mut crate::Tx));
        /// Receives files opened with the app, like [`App::on_open_files`].
        ///
        /// ```no_run
        /// use std::path::PathBuf;
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("viewer", AppSpec::new("Viewer", (640.0, 420.0), Vec::<PathBuf>::new, |_, _| el()))
        ///     .on_open_files(|opened, paths, _| opened.extend(paths.iter().cloned()));
        /// let _ = spec;
        /// ```
        on_open_files(f: fn(&mut S, &[std::path::PathBuf], &mut crate::Tx));
        /// Receives raw command-line arguments and caller `cwd` from secondary launches, like
        /// [`App::on_open_args`].
        on_open_args(f: impl Fn(&mut S, crate::app::shell_hooks::LaunchArgs, &mut crate::Tx) + 'static);
        /// Receives CoreSpotlight item identifiers opened from Spotlight on macOS, like
        /// [`App::on_spotlight_open`].
        on_spotlight_open(f: impl Fn(&mut S, String, &mut crate::Tx) + 'static);
        /// Receives content shared into the app from another app, like [`App::on_share`].
        on_share(f: impl Fn(&mut S, crate::app::shell_hooks::SharedContent, &mut crate::Tx) + 'static);
        /// Receives macOS `NSServices` invocations for `message`, like [`App::on_service`].
        on_service(message: impl Into<String>, handler: impl FnMut(&mut S, &crate::ServiceInput, &mut crate::Tx) + 'static);
        /// Opts this window into catching panics in its `view`, `poll`, handlers, and updates,
        /// like [`App::recover_panics`].
        recover_panics(enabled: bool);
        /// Opts into capturing `file:line:col` locations into [`crate::PanicReport::location`],
        /// like [`App::capture_panic_location`].
        capture_panic_location(enabled: bool);
        /// Opts this window into panic recovery with a custom fallback view, like
        /// [`App::recover_panics_with`].
        recover_panics_with(fallback: impl Fn(&S, &crate::PanicReport, &mut crate::Cx<S>) -> crate::El + 'static);
        /// Registers a callback when this window catches a panic, like [`App::on_panic`].
        on_panic(f: impl Fn(&mut S, &crate::PanicReport, &mut crate::Tx) + 'static);
        /// Runs on the UI thread each time the native window is created, like `App::on_window`.
        on_window(f: impl FnMut(&crate::WindowHandle) + 'static);
        /// Runs synchronously on the UI thread immediately before the native window is destroyed
        /// or released, symmetric 1:1 with `on_window`, like [`App::on_window_released`].
        on_window_released(f: impl FnMut(&crate::WindowHandle) + 'static);
        /// Called on the event thread after the first frame is ready, once per native creation.
        on_ready(f: impl FnMut(&crate::WindowHandle) + 'static);
        /// Intercepts native window events before Rune's widget input pipeline using host-neutral
        /// [`WindowEvent`](crate::WindowEvent) values, like
        /// [`App::on_window_event`](crate::App::on_window_event).
        on_window_event(f: fn(&mut S, &crate::WindowEvent, &mut crate::Tx) -> bool);
        /// Hears this window's applied content size, scale, output presence, and
        /// maximized/full-screen state, like
        /// [`App::on_window_geometry`](crate::App::on_window_geometry).
        on_window_geometry(f: fn(&mut S, crate::WindowGeometry, &mut crate::Tx) -> bool);
        /// Hears when this window's display Extended Dynamic Range (EDR) headroom changes,
        /// at most once per frame while ramping, like
        /// [`App::on_edr_headroom`](crate::App::on_edr_headroom).
        on_edr_headroom(f: fn(&mut S, crate::EdrHeadroom, &mut crate::Tx) -> bool);
        /// Runs once on the UI thread immediately before the event loop drops windows and closes
        /// the native display connection, like [`App::on_display_close`].
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("main", AppSpec::new("Display", (320.0, 200.0), || (), |_, _| el()))
        ///     .on_display_close(|| {});
        /// let _ = spec;
        /// ```
        on_display_close(f: impl FnOnce() + 'static);
        /// Runs on the UI thread when connected displays change, like [`App::on_displays`].
        on_displays(f: impl FnMut(&crate::DisplayEvent, &[crate::Display]) + 'static);
        /// Reports each of this window's frames, like `App::on_frame_encoded`. A spec made with
        /// `WindowSpec::from_app` keeps its app's hook unless this replaces it; windows `App::window`
        /// adds have their own.
        on_frame_encoded(f: impl FnMut(&crate::FrameEncoded) + 'static);
        /// Reports when each drawn frame of this window actually reached the screen, like
        /// [`App::on_frame_presented`]. A spec made with [`WindowSpec::from_app`] keeps its app's
        /// hook unless this replaces it; windows [`App::window`] adds have their own.
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let spec = WindowSpec::new("main", AppSpec::new("Timing", (320.0, 200.0), || (), |_, _| el()))
        ///     .on_frame_presented(|p| {
        ///         let _ = (p.seq(), p.presented_at());
        ///     });
        /// let _ = spec;
        /// ```
        on_frame_presented(f: impl FnMut(&crate::FramePresented) + 'static);
        /// Runs on the UI thread after each drawn frame of this window with its runtime, like `App::on_frame_drawn`.
        on_frame_drawn(f: impl FnMut(&crate::Runtime<S>) + 'static);
        /// Reports each CPU wall-time frame, runtime, glyph/atlas, and text stage boundary for
        /// this window, like [`App::on_frame_stage`].
        on_frame_stage(f: impl FnMut(&crate::FrameStageEvent) + 'static);
        /// Reports each stage boundary for this window when `gate` is enabled at scope entry,
        /// like [`App::on_frame_stage_when`].
        on_frame_stage_when(gate: crate::FrameGate, f: impl FnMut(&crate::FrameStageEvent) + 'static);
        /// Reports both stage boundaries and finished frame reports for this window when `gate`
        /// is enabled at redraw entry, like [`App::on_frame_observation_when`].
        on_frame_observation_when(gate: crate::FrameGate, f: impl FnMut(crate::FrameObservation<'_>) + 'static);
        /// Reports native key receipt on this window before routing, like [`App::on_window_key`].
        on_window_key(f: impl FnMut(&crate::WindowKeyEvent) + 'static);
        /// Reports native focus changes on this window, like [`App::on_window_focus`].
        on_window_focus(f: impl FnMut(&crate::WindowFocusEvent) + 'static);
        /// Cap frame pacing (Hz) for motion no recent user input is steering in this window
        /// (`0.0`, default = uncapped display rate), like [`App::ambient_fps`].
        ///
        /// Enforced on macOS (`DisplayLink`), Windows, and Linux/BSD windows; ignored on web,
        /// overlays, mobile, and headless runs.
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, text};
        ///
        /// let spec = WindowSpec::new(
        ///     "chat",
        ///     AppSpec::new("Chat", (720.0, 540.0), String::new, |s, _| text(s.as_str()).wrap()),
        /// )
        /// .ambient_fps(60.0);
        /// let _ = spec;
        /// ```
        ambient_fps(fps: f32);
        /// Cap frame pacing (Hz) for unsteered motion while this window is visible but unfocused
        /// (`0.0`, default = no extra unfocused cap), like [`App::unfocused_fps`].
        ///
        /// Keeps streaming transcripts live on a secondary display without pausing them; live
        /// input over the unfocused window still lifts the cap immediately. Enforced on macOS
        /// (`DisplayLink`), Windows, and Linux/BSD windows.
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, text};
        ///
        /// let _spec = WindowSpec::new(
        ///     "chat",
        ///     AppSpec::new("Chat", (720.0, 540.0), String::new, |s, _| text(s.as_str()).wrap()),
        /// )
        /// .ambient_fps(60.0)
        /// .unfocused_fps(30.0);
        /// ```
        unfocused_fps(fps: f32);
        /// Cap the swap chain's frame latency on macOS, iOS, Windows, and desktop Unix/Linux
        /// (`1` = 2 drawables / swapchain buffers, `2` = 3; clamped to `1..=2`; steady default `2`
        /// across all refresh rates, with explicit `.frame_latency(1)` opt-in for auxiliary or
        /// rarely-presenting surfaces), like [`App::frame_latency`]. On Wayland
        /// frame-callback-paced surfaces with vsync enabled, `.frame_latency(1)` pairs with
        /// `PresentMode::Fifo` instead of `Mailbox`. Ignored on Android and the web.
        ///
        /// On Apple `CAMetalLayer` (iOS and macOS), `.frame_latency(1)` configures double-buffering
        /// (`maximumDrawableCount = 2`). Under sustained drawable contention during continuous
        /// animation or scrolling, Core Animation holds the front drawable across display scanout
        /// past the next vsync boundary, which can halve presentation rate (for example, 60 Hz on a
        /// 120 Hz ProMotion display or 30 Hz on 60 Hz). Keep `.frame_latency(2)` (the default, 3
        /// drawables) for smooth continuous animation or scrolling, and reserve `.frame_latency(1)`
        /// for static or rarely-animating surfaces.
        /// Applied at surface creation rather than live.
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let _spec = WindowSpec::new(
        ///     "panel",
        ///     AppSpec::new("Panel", (488.0, 873.0), || (), |_, _| el()),
        /// )
        /// .frame_latency(1);
        /// ```
        frame_latency(frames: u32);
        /// Opt into wide-color extended-range sRGB output (`Rgba16Float` with
        /// `EXTENDED_SRGB_LINEAR` by default, or `EXTENDED_SRGB` with [`Self::wide_color_blend`]),
        /// like [`App::wide_color`]. Off by default (standard 8-bit sRGB).
        wide_color(enabled: bool);
        /// Blending transfer space when [`Self::wide_color`] is enabled, like
        /// [`App::wide_color_blend`]. Defaults to [`WideColorBlend::Linear`](crate::WideColorBlend::Linear).
        wide_color_blend(blend: crate::WideColorBlend);
        /// Drawable storage format when [`Self::wide_color`] is enabled, like
        /// [`App::wide_color_depth`]. Defaults to [`WideColorDepth::Float16`](crate::WideColorDepth::Float16).
        wide_color_depth(depth: crate::WideColorDepth);
        /// Controls swap-chain vsync on desktop platforms (macOS, Windows, Linux/BSD; default
        /// `true`), like [`App::vsync`]. Ignored on iOS, Android, and the web.
        ///
        /// ```no_run
        /// use rune::{AppSpec, WindowSpec, el};
        ///
        /// let _spec = WindowSpec::new(
        ///     "low-latency",
        ///     AppSpec::new("LowLatency", (960.0, 640.0), || (), |_, _| el()),
        /// )
        /// .vsync(false);
        /// ```
        vsync(enabled: bool);
        /// Requests an explicit swap-chain presentation mode (`wgpu::PresentMode`), like
        /// [`App::present_mode`].
        present_mode(mode: rune_gpu::PresentMode);
        /// Opts into retaining partial-damage backing above Apple Silicon's `8 MiB` cap, like [`App::retain_large_damage`].
        retain_large_damage(enabled: bool);
        /// Sets the `El::cache` offscreen GPU layer budget in bytes, like [`App::layer_cache_budget`].
        layer_cache_budget(bytes: u64);
        /// Keep this window's layout reads across launches, like `App::layout_seed`.
        layout_seed(seed: Option<crate::LayoutSeed>, keep: impl FnMut(crate::LayoutSeed) + 'static);
        /// Render this window on an app-owned `Gpu`, like [`App::with_gpu`].
        with_gpu(gpu: crate::render::Gpu);
        /// Draw every frame of this window through `compositor`, like `App::compositor`.
        compositor(compositor: impl crate::compose::Compositor<S>);
        /// This window's own counters for native trace summaries, like `App::dev_stats`.
        dev_stats(stats: fn() -> String);
        /// This window's playground, like `App::playground`.
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        playground(playground: impl Into<crate::app::tooling_hooks::ErasedPlayground<S>>);
    }
    #[inline]
    fn flush_pending_options(&mut self) {
        if let Some(after) = self.options.apply_pending_extra(
            &mut self.app.macos_window,
            &mut self.app.windows_window,
            &mut self.app.linux_window,
            &mut self.app.resize_edges,
            &mut self.app.transient,
        ) {
            self.app.rest_after = after;
        }
    }
    /// How long this window stays idle after presenting before giving back unused caches (default `2 s`), like [`App::rest_after`].
    #[inline]
    pub fn rest_after(mut self, after: std::time::Duration) -> Self {
        self.flush_pending_options();
        self.app = self.app.rest_after(after);
        self
    }
    /// AppKit native window policy, like [`App::macos_window`]. Ignored on other platforms.
    ///
    /// ```no_run
    /// use rune::{AppSpec, MacWindowOptions, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("doc", AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
    ///     .macos_window(MacWindowOptions::default().accepts_first_mouse(false).show_title(true));
    /// let _ = spec;
    /// ```
    #[inline]
    pub fn macos_window(mut self, options: crate::MacWindowOptions) -> Self {
        self.flush_pending_options();
        self.app = self.app.macos_window(options);
        self
    }
    /// Win32 native window policy, like `App::windows_window`. Ignored on other platforms.
    ///
    /// ```no_run
    /// use rune::{AppSpec, WindowSpec, WindowsWindowOptions, el};
    ///
    /// let spec = WindowSpec::new("panel", AppSpec::new("Panel", (300.0, 200.0), || (), |_, _| el()))
    ///     .windows_window(WindowsWindowOptions::default().tool_window(true));
    /// let _ = spec;
    /// ```
    #[inline]
    pub fn windows_window(mut self, options: crate::WindowsWindowOptions) -> Self {
        self.flush_pending_options();
        self.app = self.app.windows_window(options);
        self
    }
    /// Linux/BSD native window policy, like [`App::linux_window`]. Ignored on other platforms.
    ///
    /// ```no_run
    /// use rune::{AppSpec, LinuxWindowOptions, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("panel", AppSpec::new("Panel", (300.0, 200.0), || (), |_, _| el()))
    ///     .linux_window(LinuxWindowOptions::default().skip_taskbar(true));
    /// let _ = spec;
    /// ```
    #[inline]
    pub fn linux_window(mut self, options: crate::LinuxWindowOptions) -> Self {
        self.flush_pending_options();
        self.app = self.app.linux_window(options);
        self
    }
    /// Configure interior resize bands for Wayland `DecorationMode::Server` windows, like
    /// [`App::resize_edges`].
    ///
    /// ```no_run
    /// use rune::{AppSpec, ResizeEdges, WindowSpec, el};
    ///
    /// let spec = WindowSpec::new("editor", AppSpec::new("Editor", (800.0, 600.0), || (), |_, _| el()))
    ///     .resize_edges(ResizeEdges::Never);
    /// let _ = spec;
    /// ```
    #[inline]
    pub fn resize_edges(mut self, edges: crate::ResizeEdges) -> Self {
        self.flush_pending_options();
        self.app = self.app.resize_edges(edges);
        self
    }
    /// Makes this window transient for `parent`, applied before it maps on Linux/BSD, like
    /// [`App::transient_for`].
    #[inline]
    pub fn transient_for(mut self, parent: impl Into<crate::TransientParent>) -> Self {
        self.flush_pending_options();
        self.app = self.app.transient_for(parent);
        self
    }
    /// Marks this window as modal to its transient parent on Linux/BSD, like [`App::modal`].
    #[inline]
    pub fn modal(mut self, modal: bool) -> Self {
        self.flush_pending_options();
        self.app = self.app.modal(modal);
        self
    }
    /// Configure the underlying `App` directly for any per-window builder not forwarded here.
    #[inline]
    pub fn map_app(mut self, f: impl FnOnce(App<S>) -> App<S>) -> Self {
        self.flush_pending_options();
        self.app = f(self.app);
        self
    }
    /// Replaces this window's portable and platform options (including presets such as
    /// `WindowOptions::launcher_panel()`), preserving prior `resize_edges` and `transient_for` /
    /// `modal` settings unless `options` sets them explicitly.
    #[inline]
    pub fn options(mut self, options: WindowOptions) -> Self {
        if let Some(after) = options.apply_to(
            &mut self.options,
            &mut self.app.macos_window,
            &mut self.app.windows_window,
            &mut self.app.linux_window,
            &mut self.app.resize_edges,
            &mut self.app.transient,
        ) {
            self.app.rest_after = after;
        }
        self.app.placement.override_from_options(&self.options);
        self
    }
    /// Build this window's initial state with `f` instead of [`AppSpec::init`], like [`App::init`].
    pub fn init(mut self, f: impl FnOnce() -> S + 'static) -> Self {
        self.app = self.app.init(f);
        self
    }
    /// Seed this window with an already-constructed initial `state`, like [`App::with_state`].
    pub fn state(mut self, state: S) -> Self {
        self.app = self.app.with_state(state);
        self
    }
    pub fn on_created(mut self, callback: impl FnOnce(crate::window::WindowHandle) + 'static) -> Self {
        self.on_created = Some(Box::new(callback));
        self
    }
    /// Erase the state type, so one factory can return windows of different state types.
    pub fn boxed(self) -> AnyWindowSpec { self.into() }
}


#[cfg(all(not(any(target_os = "ios", target_os = "android")), any(test, feature = "test-hooks", not(any(target_arch = "wasm32", target_os = "macos")))))]
#[doc(hidden)] pub use display::resize_direction;
