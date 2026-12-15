//! Runtime-level settings and hooks shared across every `App` and `OverlaySpec`
//! bootstrap site (native window, overlay, web, headless, virtual desktop, playground tests,
//! hot reload and HTML export).

use crate::el::Tx;
use crate::runtime::Runtime;

/// Normalizes an opt-in frame-rate cap (Hz): positive finite values clamp to at least `1.0` Hz,
/// while zero, negative, NaN and infinite values normalize to `0.0` (uncapped display rate).
#[inline]
pub(crate) fn normalize_fps_cap(fps: f32) -> f32 {
    if fps.is_finite() && fps > 0.0 {
        fps.max(1.0)
    } else {
        0.0
    }
}

/// Converts an opt-in `ambient_fps` rate (Hz) into its target frame period, or `None` when
/// uncapped (zero, negative, non-finite, or so large that its period rounds to zero).
#[inline]
pub(crate) fn ambient_period_from_fps(fps: f32) -> Option<std::time::Duration> {
    let hz = normalize_fps_cap(fps);
    (hz > 0.0)
        .then(|| std::time::Duration::from_secs_f64(1.0 / f64::from(hz)))
        .filter(|period| !period.is_zero())
}

/// Normalizes a wheel-notch scroll distance (window points per line/notch): positive finite
/// values override the platform default; zero, negative, NaN, and infinite values normalize
/// to `None` (platform default).
#[inline]
pub(crate) fn normalize_wheel_line(points: f32) -> Option<f32> {
    (points.is_finite() && points > 0.0).then_some(points)
}

/// Settings and callbacks copied from an `App` or `OverlaySpec` into its `Runtime`.
///
/// Exhaustively destructured in [`Runtime::configure`] so adding a field updates every host
/// together instead of drifting across bootstrap sites.
pub(crate) type OnFileDrag<S> = std::rc::Rc<dyn Fn(&mut S, bool, &mut Tx)>;
pub(crate) type OnFrameLanded<S> = std::rc::Rc<dyn Fn(&mut S, crate::FrameLanded, &mut Tx)>;

pub(crate) struct RuntimeConfig<S: 'static> {
    pub(crate) map_pointer: Option<crate::runtime::PointerMap<S>>,
    pub(crate) on_focus: Option<fn(&mut S, bool, &mut Tx)>,
    pub(crate) on_focus_exit: Option<fn(&mut S, crate::FocusExit, &mut Tx)>,
    pub(crate) on_key_capture: Option<fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool>,
    pub(crate) on_key_up_capture: Option<fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool>,
    pub(crate) on_mods: Option<fn(&mut S, crate::Mods, &mut Tx)>,
    pub(crate) on_visibility: Option<fn(&mut S, bool, &mut Tx)>,
    pub(crate) on_url_change: Option<fn(&mut S, &str, &mut Tx)>,
    pub(crate) on_network_change: Option<fn(&mut S, crate::NetworkStatus, &mut Tx)>,
    pub(crate) on_clock_change: Option<crate::clock::OnClockChange<S>>,
    pub(crate) on_file_drag: Option<OnFileDrag<S>>,
    pub(crate) on_frame_landed: Option<OnFrameLanded<S>>,
    pub(crate) on_ime: Option<fn(&mut S, &crate::Ime, &mut Tx) -> bool>,
    pub(crate) on_magic_tap: Option<fn(&mut S, &mut Tx) -> bool>,
    pub(crate) on_back_gesture: Option<fn(&mut S, crate::BackGestureEvent, &mut Tx) -> bool>,
    pub(crate) on_field_menu: Option<fn(&mut S, crate::FieldMenuRequest, &mut Tx)>,
    pub(crate) on_popup_menu: Option<fn(&mut S, crate::PopupMenuRequest, &mut Tx)>,
    pub(crate) turn_scope: Option<crate::app::TurnScope<S>>,
    pub(crate) in_window_popup_menus: bool,
    pub(crate) modifier_keys: bool,
    pub(crate) media_keys: bool,
    pub(crate) keymap: Option<crate::Keymap>,
    pub(crate) tab_visits_controls: bool,
    pub(crate) srgb_blend: bool,
    pub(crate) font_smoothing: crate::FontSmoothing,
    pub(crate) respect_user_font_smoothing: bool,
    pub(crate) emoji_family: Option<String>,
    pub(crate) script_fallbacks: crate::text::ScriptFallbackMap,
    pub(crate) family_features: crate::text::FamilyFeatureMap,
    pub(crate) lazy_pua_fonts: Vec<&'static [&'static [u8]]>,
    pub(crate) max_native_materials: usize,
    pub(crate) reveal_fps: f32,
    pub(crate) wheel_glide: bool,
    pub(crate) wheel_curve: crate::WheelCurve,
    pub(crate) wheel_line: Option<f32>,
    pub(crate) trackpad_momentum: Option<bool>,
    pub(crate) test_id_attribute: Option<String>,
    pub(crate) dev_stats: Option<fn() -> String>,
    pub(crate) scene_setup: Option<crate::SceneSetup>,
    pub(crate) recover_panics: bool,
    pub(crate) capture_panic_location: bool,
    pub(crate) strict_keys: Option<bool>,
    #[allow(clippy::type_complexity)]
    pub(crate) panic_fallback: Option<std::rc::Rc<dyn Fn(&S, &crate::PanicReport, &mut crate::Cx<S>) -> crate::El>>,
    #[allow(clippy::type_complexity)]
    pub(crate) on_panic: Option<std::rc::Rc<dyn Fn(&mut S, &crate::PanicReport, &mut Tx)>>,
}

impl<S: 'static> RuntimeConfig<S> {
    /// Normalizes a wake-rate cap (Hz) for `El::reveal` word fades: finite positive values clamp
    /// to at least `1.0` Hz, while zero, negative, NaN and infinite values normalize to `0.0`
    /// (uncapped display rate).
    #[inline]
    pub(crate) fn normalize_reveal_fps(fps: f32) -> f32 {
        normalize_fps_cap(fps)
    }
}

impl<S: 'static> Clone for RuntimeConfig<S> {
    fn clone(&self) -> Self {
        let heap = clone_heap_config_fields(
            &self.keymap,
            &self.emoji_family,
            &self.script_fallbacks,
            &self.family_features,
            &self.lazy_pua_fonts,
            &self.test_id_attribute,
            &self.scene_setup,
        );
        Self {
            map_pointer: self.map_pointer.clone(),
            on_focus: self.on_focus,
            on_focus_exit: self.on_focus_exit,
            on_key_capture: self.on_key_capture,
            on_key_up_capture: self.on_key_up_capture,
            on_mods: self.on_mods,
            on_visibility: self.on_visibility,
            on_url_change: self.on_url_change,
            on_network_change: self.on_network_change,
            on_clock_change: self.on_clock_change,
            on_file_drag: self.on_file_drag.clone(),
            on_frame_landed: self.on_frame_landed.clone(),
            on_ime: self.on_ime,
            on_magic_tap: self.on_magic_tap,
            on_back_gesture: self.on_back_gesture,
            on_field_menu: self.on_field_menu,
            on_popup_menu: self.on_popup_menu,
            turn_scope: self.turn_scope,
            in_window_popup_menus: self.in_window_popup_menus,
            modifier_keys: self.modifier_keys,
            media_keys: self.media_keys,
            keymap: heap.keymap,
            tab_visits_controls: self.tab_visits_controls,
            srgb_blend: self.srgb_blend,
            font_smoothing: self.font_smoothing,
            respect_user_font_smoothing: self.respect_user_font_smoothing,
            emoji_family: heap.emoji_family,
            script_fallbacks: heap.script_fallbacks,
            family_features: heap.family_features,
            lazy_pua_fonts: heap.lazy_pua_fonts,
            max_native_materials: self.max_native_materials,
            reveal_fps: self.reveal_fps,
            wheel_glide: self.wheel_glide,
            wheel_curve: self.wheel_curve,
            wheel_line: self.wheel_line,
            trackpad_momentum: self.trackpad_momentum,
            test_id_attribute: heap.test_id_attribute,
            dev_stats: self.dev_stats,
            scene_setup: heap.scene_setup,
            recover_panics: self.recover_panics,
            capture_panic_location: self.capture_panic_location,
            strict_keys: self.strict_keys,
            panic_fallback: self.panic_fallback.clone(),
            on_panic: self.on_panic.clone(),
        }
    }
}

impl<S: 'static> Default for RuntimeConfig<S> {
    fn default() -> Self {
        let core = default_core_config();
        Self {
            map_pointer: None,
            on_focus: None,
            on_focus_exit: None,
            on_key_capture: None,
            on_key_up_capture: None,
            on_mods: None,
            on_visibility: None,
            on_url_change: None,
            on_network_change: None,
            on_clock_change: None,
            on_file_drag: None,
            on_frame_landed: None,
            on_ime: None,
            on_magic_tap: None,
            on_back_gesture: None,
            on_field_menu: None,
            on_popup_menu: None,
            turn_scope: None,
            in_window_popup_menus: core.in_window_popup_menus,
            modifier_keys: core.modifier_keys,
            media_keys: core.media_keys,
            keymap: core.keymap,
            tab_visits_controls: core.tab_visits_controls,
            srgb_blend: core.srgb_blend,
            font_smoothing: core.font_smoothing,
            respect_user_font_smoothing: core.respect_user_font_smoothing,
            emoji_family: core.emoji_family,
            script_fallbacks: core.script_fallbacks,
            family_features: core.family_features,
            lazy_pua_fonts: core.lazy_pua_fonts,
            max_native_materials: core.max_native_materials,
            reveal_fps: 0.0,
            wheel_glide: core.wheel_glide,
            wheel_curve: core.wheel_curve,
            wheel_line: core.wheel_line,
            trackpad_momentum: core.trackpad_momentum,
            test_id_attribute: core.test_id_attribute,
            dev_stats: core.dev_stats,
            scene_setup: core.scene_setup,
            recover_panics: core.recover_panics,
            capture_panic_location: core.capture_panic_location,
            strict_keys: core.strict_keys,
            panic_fallback: None,
            on_panic: None,
        }
    }
}

pub(crate) struct CoreConfig {
    pub(crate) in_window_popup_menus: bool,
    pub(crate) modifier_keys: bool,
    pub(crate) media_keys: bool,
    pub(crate) keymap: Option<crate::Keymap>,
    pub(crate) tab_visits_controls: bool,
    pub(crate) srgb_blend: bool,
    pub(crate) font_smoothing: crate::FontSmoothing,
    pub(crate) respect_user_font_smoothing: bool,
    pub(crate) emoji_family: Option<String>,
    pub(crate) script_fallbacks: crate::text::ScriptFallbackMap,
    pub(crate) family_features: crate::text::FamilyFeatureMap,
    pub(crate) lazy_pua_fonts: Vec<&'static [&'static [u8]]>,
    pub(crate) max_native_materials: usize,
    pub(crate) wheel_glide: bool,
    pub(crate) wheel_curve: crate::WheelCurve,
    pub(crate) wheel_line: Option<f32>,
    pub(crate) trackpad_momentum: Option<bool>,
    pub(crate) test_id_attribute: Option<String>,
    pub(crate) dev_stats: Option<fn() -> String>,
    pub(crate) scene_setup: Option<crate::SceneSetup>,
    pub(crate) recover_panics: bool,
    pub(crate) capture_panic_location: bool,
    pub(crate) strict_keys: Option<bool>,
}

impl<S: 'static> Runtime<S> {
    /// Applies every runtime-level setting and callback collected by `App` or `OverlaySpec`.
    pub(crate) fn configure(&mut self, config: RuntimeConfig<S>) {
        let RuntimeConfig {
            map_pointer,
            on_focus,
            on_focus_exit,
            on_key_capture,
            on_key_up_capture,
            on_mods,
            on_visibility,
            on_url_change,
            on_network_change,
            on_clock_change,
            on_file_drag,
            on_frame_landed,
            on_ime,
            on_magic_tap,
            on_back_gesture,
            on_field_menu,
            on_popup_menu,
            turn_scope,
            in_window_popup_menus,
            modifier_keys,
            media_keys,
            keymap,
            tab_visits_controls,
            srgb_blend,
            font_smoothing,
            respect_user_font_smoothing,
            emoji_family,
            script_fallbacks,
            family_features,
            lazy_pua_fonts,
            max_native_materials,
            reveal_fps,
            wheel_glide,
            wheel_curve,
            wheel_line,
            trackpad_momentum,
            test_id_attribute,
            dev_stats,
            scene_setup,
            recover_panics,
            capture_panic_location,
            strict_keys,
            panic_fallback,
            on_panic,
        } = config;
        let flags = HookPresenceFlags {
            has_on_key_up_capture: on_key_up_capture.is_some(),
            has_on_file_drag: on_file_drag.is_some(),
            has_on_frame_landed: on_frame_landed.is_some(),
            has_on_network_change: on_network_change.is_some(),
            has_on_clock_change: on_clock_change.is_some(),
        };
        self.hooks.map_pointer = map_pointer;
        self.hooks.on_focus = on_focus;
        self.hooks.on_focus_exit = on_focus_exit;
        self.hooks.on_key_capture = on_key_capture;
        self.hooks.on_key_up_capture = on_key_up_capture;
        self.hooks.on_mods = on_mods;
        self.hooks.on_visibility = on_visibility;
        self.hooks.on_url_change = on_url_change;
        self.hooks.on_network_change = on_network_change;
        self.hooks.on_clock_change = on_clock_change;
        self.hooks.on_file_drag = on_file_drag;
        self.hooks.on_frame_landed = on_frame_landed;
        self.hooks.on_ime = on_ime;
        self.hooks.on_magic_tap = on_magic_tap;
        self.hooks.on_back_gesture = on_back_gesture;
        self.hooks.on_field_menu = on_field_menu;
        self.hooks.on_popup_menu = on_popup_menu;
        self.hooks.turn_scope = turn_scope;
        self.hooks.panic_fallback = panic_fallback;
        self.hooks.on_panic = on_panic;
        let core = CoreConfig {
            in_window_popup_menus,
            modifier_keys,
            media_keys,
            keymap,
            tab_visits_controls,
            srgb_blend,
            font_smoothing, respect_user_font_smoothing, emoji_family,
            script_fallbacks, family_features, lazy_pua_fonts, max_native_materials,
            wheel_glide, wheel_curve, wheel_line, trackpad_momentum,
            test_id_attribute, dev_stats, scene_setup,
            recover_panics, capture_panic_location, strict_keys,
        };
        apply_runtime_core_config(self.core_mut(), reveal_fps, flags, core);
    }
}

impl<S: 'static> crate::App<S> {
    /// In-window handler for pop-up and context menus on platforms where
    /// [`crate::popup_menu_supported`] is `false` (such as Linux), or on macOS and Windows when
    /// opted in via [`Self::in_window_popup_menus`].
    ///
    /// When active (not on `wasm32`), Rune hands every validated pop-up menu request (app
    /// [`Tx::popup_menu`], selectable-text Copy menus, default link/image menus, and text-field
    /// menus when [`Self::on_field_menu`] is unset) as a [`crate::PopupMenuRequest`] to `f` so
    /// the app can render it in-window (for example with `rune_kit::Menu::from_popup_menu`) and
    /// answer with [`Tx::resolve_popup_menu`]. By default (`in_window_popup_menus(false)`),
    /// macOS and Windows keep opening native menus; on `wasm32`, `bridge.js` continues to render
    /// DOM menus.
    ///
    /// ```
    /// use rune::{App, AppSpec, PopupMenuRequest, Tx, el};
    ///
    /// struct S { menu: Option<PopupMenuRequest> }
    /// let _app = App::new(AppSpec::new("demo", (480.0, 320.0), || S { menu: None }, |_, _| el()))
    ///     .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _tx: &mut Tx| {
    ///         s.menu = Some(req);
    ///     });
    /// ```
    pub fn on_popup_menu(mut self, f: fn(&mut S, crate::PopupMenuRequest, &mut Tx)) -> Self {
        self.runtime.on_popup_menu = Some(f);
        self
    }

    /// Opts into routing pop-up and context menus through [`Self::on_popup_menu`] and
    /// [`Self::on_field_menu`] on macOS and Windows too instead of opening native `NSMenu` /
    /// Win32 `TrackPopupMenuEx` menus (default `false`).
    ///
    /// When `true`, text-field menus (including `El::field_menu` additions and spelling items),
    /// selectable-text Copy menus, default link/image menus, and [`Tx::popup_menu`] all flow to
    /// [`Self::on_popup_menu`] (with [`Self::on_field_menu`] keeping precedence for text fields
    /// when also registered). If neither hook is registered, native menus still open as before.
    /// Overlays added with [`Self::overlay`] (before or after this call) inherit this setting
    /// unless overridden with
    /// [`OverlaySpec::in_window_popup_menus`](crate::OverlaySpec::in_window_popup_menus).
    ///
    /// Web (`wasm32`) keeps rendering `bridge.js` DOM menus, Android keeps yielding text menus
    /// to its native `ActionMode` toolbar, and [`crate::popup_menu_supported`] is unchanged.
    ///
    /// ```
    /// use rune::{App, AppSpec, PopupMenuRequest, Tx, el};
    ///
    /// struct S { menu: Option<PopupMenuRequest> }
    /// let _app = App::new(AppSpec::new("demo", (480.0, 320.0), || S { menu: None }, |_, _| el()))
    ///     .in_window_popup_menus(true)
    ///     .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _tx: &mut Tx| {
    ///         s.menu = Some(req);
    ///     });
    /// ```
    #[inline]
    pub fn in_window_popup_menus(mut self, enabled: bool) -> Self {
        self.runtime.in_window_popup_menus = enabled;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_in_window_popup_menus(&mut self.overlays, enabled);
        self
    }

    /// Controls whether Rune calls glibc's `malloc_trim(0)` off the UI thread on Linux
    /// (`target_env = "gnu"`) — both once after initial startup GPU pipeline compilation and once
    /// after a window or overlay finishes resting.
    ///
    /// Enabled by default (`true`). At rest, Rune releases unused text layouts, glyph runs,
    /// images, dormant scene slots, and GPU caches; on Linux with glibc, fragmented free arena
    /// chunks remain resident in `VmRSS` until `malloc_trim(0)` runs. Rune runs it once per
    /// rest on its shared task pool, coalesced across windows and overlays with a 30 s cooldown,
    /// never on a periodic idle timer.
    ///
    /// While `malloc_trim(0)` runs off the UI thread after rest, glibc locks each arena in turn
    /// while trimming it: on very large freed heaps (~387 MiB), another thread allocating in that
    /// same arena can wait ~14 ms (longer than one 120 Hz frame at 8.3 ms). Apps with allocating
    /// real-time threads can opt out with `.trim_heap_at_rest(false)` or `RUNE_MALLOC_TRIM=0`.
    /// (Rune's own `AudioOutput` worker thread allocates nothing while playing.)
    ///
    /// At runtime Rune probes once whether Rust's global allocator is backed by glibc `malloc`;
    /// binaries using a custom `#[global_allocator]` (such as mimalloc or jemalloc) or an
    /// `LD_PRELOAD` allocator skip the trim automatically unless opted in via
    /// [`Self::trim_c_heap_at_rest`]. Ignored on macOS, Windows, musl, Android, iOS, and `wasm32`.
    ///
    /// ```
    /// use rune::{App, AppSpec, el};
    ///
    /// let _app = App::new(AppSpec::new("Audio", (640.0, 480.0), || (), |_, _| el()))
    ///     .trim_heap_at_rest(false);
    /// ```
    pub fn trim_heap_at_rest(self, enabled: bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        crate::window::rest::set_heap_trim_enabled(enabled);
        #[cfg(target_arch = "wasm32")]
        let _ = enabled;
        self
    }

    /// Opts in to trimming glibc's C-library arenas on Linux (`target_env = "gnu"`) — both
    /// after initial startup GPU pipeline compilation and at rest — even when the binary uses a
    /// custom Rust `#[global_allocator]` (such as mimalloc or jemalloc).
    ///
    /// By default (`false`), Rune's rest trim skips when its allocator probe detects a custom
    /// global allocator. Apps that link heavy glibc-allocating C libraries (Mesa/Vulkan,
    /// GLib/GIO, fontconfig) can enable this so freed C-library arena pages still return to
    /// `VmRSS` at rest, sharing the same 30 s cooldown, off-UI-thread task pool, and
    /// `.trim_heap_at_rest(false)` / `RUNE_MALLOC_TRIM=0` opt-outs. This setting is
    /// process-wide (the last call wins), resolves `malloc_trim` dynamically via `dlsym`
    /// (a no-op under `crt-static`), and is ignored on macOS, Windows, musl, Android, iOS,
    /// and `wasm32`.
    ///
    /// ```
    /// use rune::{App, AppSpec, el};
    ///
    /// let _app = App::new(AppSpec::new("MimallocApp", (640.0, 480.0), || (), |_, _| el()))
    ///     .trim_c_heap_at_rest(true);
    /// ```
    pub fn trim_c_heap_at_rest(self, enabled: bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        crate::window::rest::set_c_heap_trim_enabled(enabled);
        #[cfg(target_arch = "wasm32")]
        let _ = enabled;
        self
    }

    /// Controls whether whole mouse-wheel notches ease smoothly rather than jumping immediately
    /// for this app's window and overlays (default `true`; reduced motion still jumps).
    ///
    /// Overlays added with [`Self::overlay`] (before or after this call) inherit this setting
    /// unless overridden with [`OverlaySpec::wheel_glide`](crate::OverlaySpec::wheel_glide).
    /// Touchpad scrolling is unaffected.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Launcher", (480.0, 320.0), || (), |_, _| el()))
    ///     .wheel_glide(false)
    ///     .run();
    /// ```
    #[inline]
    pub fn wheel_glide(mut self, on: bool) -> Self {
        self.runtime.wheel_glide = on;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_wheel_glide(&mut self.overlays, on);
        self
    }

    /// Controls whether phased trackpad scroll gestures synthesize elastic edge rubber-band and
    /// release momentum coasting for this app's windows (including shared secondary windows) and
    /// overlays.
    ///
    /// When unset, Rune enables synthesized trackpad momentum on native Linux/BSD windows and
    /// overlays (where the platform does not supply OS momentum phases) and disables it on macOS,
    /// Windows, iOS, Android, web, and headless runtimes. Pass `false` to opt out on Linux/BSD so
    /// trackpad gestures scroll 1:1 clamped to each viewport's ends without rubber-banding or
    /// coasting while keeping springs and transitions enabled.
    ///
    /// Overlays added with [`Self::overlay`] (before or after this call) inherit this setting
    /// unless overridden with
    /// [`OverlaySpec::trackpad_momentum`](crate::OverlaySpec::trackpad_momentum).
    /// [`Tx::set_trackpad_momentum`](crate::Tx::set_trackpad_momentum) switches it while running.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Chat", (720.0, 540.0), || (), |_, _| el()))
    ///     .trackpad_momentum(false)
    ///     .run();
    /// ```
    #[inline]
    pub fn trackpad_momentum(mut self, on: bool) -> Self {
        self.runtime.trackpad_momentum = Some(on);
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_trackpad_momentum(&mut self.overlays, on);
        self
    }

    /// Sets the easing curve whole mouse-wheel notches use when [`Self::wheel_glide`] is enabled
    /// for this app's window and overlays (default [`crate::WheelCurve::Chromium`]).
    ///
    /// Overlays added with [`Self::overlay`] (before or after this call) inherit this setting
    /// unless overridden with [`OverlaySpec::wheel_curve`](crate::OverlaySpec::wheel_curve).
    /// [`Tx::set_wheel_curve`](crate::Tx::set_wheel_curve) switches it while running.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, WheelCurve, el};
    ///
    /// App::new(AppSpec::new("List", (480.0, 320.0), || (), |_, _| el()))
    ///     .wheel_curve(WheelCurve::FastStart)
    ///     .run();
    /// ```
    #[inline]
    pub fn wheel_curve(mut self, curve: crate::WheelCurve) -> Self {
        self.runtime.wheel_curve = curve;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_wheel_curve(&mut self.overlays, curve);
        self
    }

    /// Sets how many window points one mouse-wheel line/notch scrolls for this app's window and
    /// overlays, overriding the platform default (Windows `SPI_GETWHEELSCROLLLINES`, 120 pt on
    /// Linux, 40 pt on macOS and web).
    ///
    /// Positive finite values override the platform default; zero, negative, or non-finite values
    /// restore the platform default. Overlays added with [`Self::overlay`] (before or after this
    /// call) inherit this setting unless overridden with
    /// [`OverlaySpec::wheel_line`](crate::OverlaySpec::wheel_line). Touchpad point
    /// deltas and Ctrl+wheel pinch-zoom (`on_magnify`) are unaffected.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Launcher", (480.0, 320.0), || (), |_, _| el()))
    ///     .wheel_line(60.0)
    ///     .wheel_glide(false)
    ///     .run();
    /// ```
    #[inline]
    pub fn wheel_line(mut self, points: f32) -> Self {
        let points = normalize_wheel_line(points);
        self.runtime.wheel_line = points;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_wheel_line(&mut self.overlays, points);
        self
    }

    /// Controls whether the swap chain synchronises presents to display scanout on desktop
    /// platforms (macOS, Windows, and Linux/BSD; default `true`). Ignored on iOS, Android, and
    /// the web.
    ///
    /// When `false` on desktop, the surface configures `PresentMode::AutoNoVsync`, which resolves
    /// to `Immediate`, then `Mailbox`, then `Fifo` according to the surface's advertised
    /// capabilities:
    /// - On macOS, disables `CAMetalLayer.displaySyncEnabled` on both Rune's native Metal backend
    ///   and `wgpu`'s Metal backend while `CVDisplayLink` and its half-refresh admission guard
    ///   continue to pace submissions to the display refresh grid.
    /// - On Windows and Linux, presents without waiting for vblank so games and benchmarks can
    ///   measure frame cost or cut input latency. Idle windows still draw nothing; animating
    ///   windows pace themselves through their redraw and wake requests.
    ///
    /// Tearing is allowed when vsync is disabled, so vsync stays `true` by default. Applied at
    /// surface creation, Windows CPU-to-GPU handover, and GPU surface reattach.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("LowLatency", (960.0, 640.0), || (), |_, _| el()))
    ///     .vsync(false)
    ///     .run();
    /// ```
    pub fn vsync(mut self, enabled: bool) -> Self {
        self.vsync = enabled;
        self.present_mode = None;
        self
    }

    /// Requests an explicit swap-chain presentation mode (`wgpu::PresentMode`) on native
    /// surfaces (unset by default, preserving Rune's tear-free hardware-vblank pacing).
    ///
    /// Unsupported modes fall back safely (`Mailbox`/`FifoRelaxed`/`Fifo` to `AutoVsync`,
    /// `Immediate` to `AutoNoVsync`). Non-vsync requests (`Immediate`, `AutoNoVsync`) are
    /// ignored on iOS, Android, and the web. Updates [`Self::vsync`] to stay consistent, and
    /// calling [`Self::vsync`] later clears this override. On desktop, `RUNE_PRESENT_MODE` and
    /// `RUNE_VSYNC` override builder settings (`RUNE_PRESENT_MODE` > `RUNE_VSYNC` > builder).
    #[inline]
    pub fn present_mode(mut self, mode: rune_gpu::PresentMode) -> Self {
        set_present_mode_fields(&mut self.present_mode, &mut self.vsync, mode);
        self
    }

    /// Opts into (`true`) or out of (`false`) panicking when duplicate sibling keys are committed
    /// (matching [`Runtime::strict_keys`](crate::Runtime::strict_keys)).
    ///
    /// Off by default (duplicate siblings warn once and repair to `key#dupN`). When unset,
    /// setting `RUNE_STRICT_KEYS=1` (or `RUNE_KEYS_STRICT=1`) enables strict mode without
    /// rebuilding.
    ///
    /// ```
    /// use rune::{App, AppSpec, Env, col, el};
    ///
    /// let spec = AppSpec::new("strict", (200.0, 120.0), || (), |_: &(), _| {
    ///     col().children([el().key("a"), el().key("b")])
    /// });
    /// let mut rt = App::new(spec).strict_keys(true).headless_runtime((200.0, 120.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(rt.duplicate_keys().is_empty());
    /// ```
    pub fn strict_keys(mut self, strict: bool) -> Self {
        self.runtime.strict_keys = Some(strict);
        self
    }

    /// Opts into capturing `file:line:col` source locations into [`crate::PanicReport::location`]
    /// when panic recovery ([`Self::recover_panics`], [`Self::recover_panics_with`], or
    /// [`Self::on_panic`]) catches a panic (default `false`).
    ///
    /// Off by default so Rune never touches the process-wide `std::panic::set_hook` unless you
    /// opt in, keeping host crash reporters in full control. When enabled alongside panic
    /// recovery, Rune lazily chains `std::panic::set_hook` once (forwarding unconditionally to
    /// the previously installed hook) and records `PanicHookInfo::location()` only while an
    /// active recovery scope is executing on the panicking thread.
    ///
    /// ```
    /// use rune::{App, AppSpec, el};
    ///
    /// let _app = App::new(AppSpec::new("Embed", (390.0, 844.0), || (), |_, _| el()))
    ///     .recover_panics(true)
    ///     .capture_panic_location(true);
    /// ```
    pub fn capture_panic_location(mut self, enabled: bool) -> Self {
        self.runtime.capture_panic_location = enabled;
        self
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_in_window_popup_menus(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    enabled: bool,
) {
    for overlay in overlays {
        overlay.inherit_in_window_popup_menus(enabled);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_wheel_glide(overlays: &mut [Box<dyn crate::overlay::PendingOverlay>], on: bool) {
    for overlay in overlays {
        overlay.inherit_wheel_glide(on);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_trackpad_momentum(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    on: bool,
) {
    for overlay in overlays {
        overlay.inherit_trackpad_momentum(on);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_wheel_curve(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    curve: crate::WheelCurve,
) {
    for overlay in overlays {
        overlay.inherit_wheel_curve(curve);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_wheel_line(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    points: Option<f32>,
) {
    for overlay in overlays {
        overlay.inherit_wheel_line(points);
    }
}

struct HeapConfigFields {
    keymap: Option<crate::Keymap>,
    emoji_family: Option<String>,
    script_fallbacks: crate::text::ScriptFallbackMap,
    family_features: crate::text::FamilyFeatureMap,
    lazy_pua_fonts: Vec<&'static [&'static [u8]]>,
    test_id_attribute: Option<String>,
    scene_setup: Option<crate::SceneSetup>,
}

#[inline(never)]
fn clone_heap_config_fields(
    keymap: &Option<crate::Keymap>,
    emoji_family: &Option<String>,
    script_fallbacks: &crate::text::ScriptFallbackMap,
    family_features: &crate::text::FamilyFeatureMap,
    lazy_pua_fonts: &Vec<&'static [&'static [u8]]>,
    test_id_attribute: &Option<String>,
    scene_setup: &Option<crate::SceneSetup>,
) -> HeapConfigFields {
    HeapConfigFields {
        keymap: keymap.clone(),
        emoji_family: emoji_family.clone(),
        script_fallbacks: script_fallbacks.clone(),
        family_features: family_features.clone(),
        lazy_pua_fonts: lazy_pua_fonts.clone(),
        test_id_attribute: test_id_attribute.clone(),
        scene_setup: scene_setup.clone(),
    }
}

#[inline(never)]
fn default_core_config() -> CoreConfig {
    CoreConfig {
        in_window_popup_menus: false,
        modifier_keys: false,
        media_keys: false,
        keymap: None,
        tab_visits_controls: false,
        srgb_blend: true,
        font_smoothing: crate::FontSmoothing::default(),
        respect_user_font_smoothing: true,
        emoji_family: None,
        script_fallbacks: crate::text::ScriptFallbackMap::new(),
        family_features: crate::text::FamilyFeatureMap::new(),
        lazy_pua_fonts: Vec::new(),
        max_native_materials: crate::MAX_NATIVE_MATERIALS,
        wheel_glide: true,
        wheel_curve: crate::WheelCurve::Chromium,
        wheel_line: None,
        trackpad_momentum: None,
        test_id_attribute: None,
        dev_stats: None,
        scene_setup: None,
        recover_panics: false,
        capture_panic_location: false,
        strict_keys: None,
    }
}

struct HookPresenceFlags {
    has_on_key_up_capture: bool,
    has_on_file_drag: bool,
    has_on_frame_landed: bool,
    has_on_network_change: bool,
    has_on_clock_change: bool,
}

#[inline(never)]
fn apply_runtime_core_config(
    core: &mut crate::runtime::RuntimeCore,
    reveal_fps: f32,
    flags: HookPresenceFlags,
    config: CoreConfig,
) {
    core.set_reveal_fps(reveal_fps);
    core.set_has_on_key_up_capture(flags.has_on_key_up_capture);
    core.set_has_on_file_drag(flags.has_on_file_drag);
    core.host.has_on_frame_landed = flags.has_on_frame_landed;
    core.host.has_on_network_change = flags.has_on_network_change;
    core.host.has_on_clock_change = flags.has_on_clock_change;
    core.configure_core(config);
}

#[inline(never)]
fn set_present_mode_fields(
    present_mode: &mut Option<rune_gpu::PresentMode>,
    vsync: &mut bool,
    mode: rune_gpu::PresentMode,
) {
    *present_mode = Some(mode);
    *vsync = !matches!(
        mode,
        rune_gpu::PresentMode::AutoNoVsync | rune_gpu::PresentMode::Immediate
    );
}

#[cfg(test)]
mod tests {
    use crate::{App, AppSpec, Cx, Env, FontSmoothing, Ime, Key, KeyEvent, Mods, PhysicalInput, el};

    #[derive(Default)]
    struct Seen {
        focus: Vec<bool>,
        mods: Vec<Mods>,
        visibility: Vec<bool>,
        ime: usize,
    }

    fn stats() -> String { "ok".into() }

    fn configured_app() -> App<Seen> {
        let spec = AppSpec::new("config", (200.0, 120.0), Seen::default, |_: &Seen, _: &mut Cx<Seen>| {
            el().key("btn").size(40.0, 20.0).focusable(true)
        });
        App::new(spec)
            .map_pointer(|_, pt| Some(pt))
            .on_focus(|s, f, _| s.focus.push(f))
            .on_focus_exit(|_, _, _| {})
            .on_modifiers(|s, m, _| s.mods.push(m))
            .on_visibility(|s, v, _| s.visibility.push(v))
            .on_network_change(|_, _, _| {})
            .on_clock_change(|_, _, _| {})
            .on_file_drag(|_, _, _| {})
            .on_frame_landed(|_, _, _| {})
            .on_ime(|s, _: &Ime, _| { s.ime += 1; true })
            .on_magic_tap(|_, _| true)
            .on_back_gesture(|_, _, _| true)
            .on_field_menu(|_, _, _| {})
            .on_popup_menu(|_, _, _| {})
            .in_window_popup_menus(true)
            .modifier_keys()
            .media_keys()
            .tab_visits_controls(true)
            .srgb_blend(false)
            .font_smoothing(FontSmoothing::Off)
            .emoji_family("Twemoji")
            .max_native_materials(6)
            .reveal_fps(30.0)
            .wheel_glide(false)
            .wheel_curve(crate::WheelCurve::FastStart)
            .wheel_line(60.0)
            .trackpad_momentum(true)
            .test_id_attribute("data-qa")
            .dev_stats(stats)
            .strict_keys(true)
    }

    #[test]
    fn headless_runtime_applies_every_runtime_config_field() {
        let _guard = crate::text::with_families("Inter", "ui-monospace");
        let mut rt = configured_app().headless_runtime((200.0, 120.0), Env::default());
        assert!(rt.has_pointer_map());
        assert!(rt.hooks.on_focus.is_some());
        assert!(rt.hooks.on_focus_exit.is_some());
        assert!(rt.hooks.on_mods.is_some());
        assert!(rt.hooks.on_visibility.is_some());
        assert!(rt.hooks.on_network_change.is_some());
        assert!(rt.core().host.has_on_network_change);
        assert!(rt.hooks.on_clock_change.is_some());
        assert!(rt.core().host.has_on_clock_change);
        assert!(rt.hooks.on_file_drag.is_some());
        assert!(rt.hooks.on_frame_landed.is_some());
        assert!(rt.core().host.has_on_frame_landed);
        assert!(rt.hooks.on_ime.is_some());
        assert!(rt.hooks.on_magic_tap.is_some());
        assert!(rt.hooks.on_back_gesture.is_some());
        assert!(rt.hooks.on_field_menu.is_some());
        assert!(rt.hooks.on_popup_menu.is_some());
        assert!(rt.in_window_popup_menus());
        assert!(rt.modifier_keys());
        assert!(rt.media_keys());
        assert!(!rt.srgb_blend());
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
        assert_eq!(rt.emoji_family(), Some("Twemoji"));
        assert_eq!(rt.max_native_materials(), 6);
        assert_eq!(rt.reveal_fps(), 30.0);
        assert!(!rt.wheel_glide());
        assert_eq!(rt.wheel_curve(), crate::WheelCurve::FastStart);
        assert_eq!(rt.wheel_line(), Some(60.0));
        assert!(rt.trackpad_momentum());
        assert_eq!(rt.core().test_id_attribute(), "data-qa");
        assert_eq!(rt.host.app_stats.map(|f| f()).as_deref(), Some("ok"));
        assert!(rt.is_strict_keys());

        // tab_visits_controls overrides full_keyboard_access(false) so Tab reaches a focusable control.
        rt.set_full_keyboard_access(false);
        rt.frame(0.0);
        rt.window_focus(true);
        let alt = Mods { alt: true, ..Mods::default() };
        rt.physical_observation(PhysicalInput::Modifiers(alt));
        rt.set_live_visible(false);
        rt.ime(Ime::Commit("x".into()));
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(0.0);

        assert_eq!(rt.state.focus, [true]);
        assert_eq!(rt.state.mods, [alt]);
        assert_eq!(rt.state.visibility, [false]);
        assert_eq!(rt.state.ime, 1);
        assert!(rt.has_focus(), "tab_visits_controls lets Tab focus a control with full keyboard access off");
        rt.set_emoji_family(None);
        assert_eq!(rt.emoji_family(), None);
        for invalid in [0.0, -10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            rt.set_wheel_line(Some(invalid));
            assert_eq!(rt.wheel_line(), None, "invalid wheel_line {invalid} normalizes to None");
        }
        rt.set_wheel_line(Some(45.0));
        assert_eq!(rt.wheel_line(), Some(45.0));
        rt.set_wheel_line(None);
        assert_eq!(rt.wheel_line(), None);
    }

    #[test]
    fn runtime_config_defaults_match_app_and_overlay() {
        let cfg = super::RuntimeConfig::<()>::default();
        assert!(cfg.srgb_blend);
        assert!(!cfg.in_window_popup_menus && !cfg.modifier_keys && !cfg.media_keys && !cfg.tab_visits_controls);
        assert_eq!(cfg.font_smoothing, FontSmoothing::default());
        assert!(cfg.respect_user_font_smoothing);
        assert_eq!(cfg.emoji_family, None);
        assert_eq!(cfg.max_native_materials, crate::MAX_NATIVE_MATERIALS);
        assert_eq!(cfg.reveal_fps, 0.0);
        assert!(cfg.wheel_glide);
        assert_eq!(cfg.wheel_curve, crate::WheelCurve::Chromium);
        assert_eq!(cfg.wheel_line, None);
        assert_eq!(cfg.trackpad_momentum, None);
        assert_eq!(cfg.test_id_attribute, None);
        assert!(cfg.map_pointer.is_none());
        assert!(!cfg.recover_panics && !cfg.capture_panic_location && cfg.strict_keys.is_none() && cfg.panic_fallback.is_none() && cfg.on_panic.is_none());
        assert!(cfg.on_focus.is_none() && cfg.on_focus_exit.is_none() && cfg.on_mods.is_none() && cfg.on_visibility.is_none() && cfg.on_url_change.is_none() && cfg.on_network_change.is_none() && cfg.on_clock_change.is_none() && cfg.on_file_drag.is_none() && cfg.on_frame_landed.is_none() && cfg.on_ime.is_none() && cfg.on_magic_tap.is_none() && cfg.on_back_gesture.is_none() && cfg.on_field_menu.is_none() && cfg.on_popup_menu.is_none() && cfg.dev_stats.is_none());
    }
}
