//! Native window and application light/dark appearance overrides ([`ColorScheme`]).

use std::sync::atomic::{AtomicU8, Ordering};

/// Preferred native light or dark appearance for a window or the whole application.
///
/// Follows CSS `color-scheme`, Electron's `nativeTheme.themeSource`, winit's `Option<Theme>`,
/// and AppKit's `NSAppearance` (`nil`, `NSAppearanceNameAqua`, `NSAppearanceNameDarkAqua`).
///
/// Set per-window at launch with [`App::color_scheme`](crate::App::color_scheme) or
/// [`WindowSpec::color_scheme`](crate::WindowSpec::color_scheme), update a window at runtime
/// with [`Tx::set_color_scheme`](crate::Tx::set_color_scheme) or
/// [`WindowHandle::set_color_scheme`](crate::WindowHandle::set_color_scheme), or override
/// the whole application with
/// [`AppHandle::set_color_scheme`](crate::AppHandle::set_color_scheme).
///
/// ```no_run
/// use rune::{App, AppSpec, ColorScheme, el};
///
/// App::new(AppSpec::new("Notes", (640.0, 480.0), || (), |_, _| el()))
///     .color_scheme(ColorScheme::Dark)
///     .run();
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorScheme {
    /// Follow the operating system's appearance (default). For a per-window setting,
    /// inherits the app-wide override set via
    /// [`AppHandle::set_color_scheme`](crate::AppHandle::set_color_scheme) when one is active.
    #[default]
    System,
    /// Force light native chrome and appearance.
    Light,
    /// Force dark native chrome and appearance.
    Dark,
}

impl ColorScheme {
    /// Resolves a window's effective scheme against the app-wide scheme: an explicit
    /// per-window `Light` or `Dark` overrides the app-wide scheme, while `System`
    /// inherits `app`.
    pub(crate) const fn effective_for_window(self, app: ColorScheme) -> ColorScheme {
        match self {
            ColorScheme::System => app,
            explicit => explicit,
        }
    }

    /// Resolves this scheme against the OS `system_dark` preference (`Light` → `false`,
    /// `Dark` → `true`, `System` → `system_dark`).
    pub(crate) const fn is_dark(self, system_dark: bool) -> bool {
        match self {
            ColorScheme::Dark => true,
            ColorScheme::Light => false,
            ColorScheme::System => system_dark,
        }
    }

    /// Resolves whether a window with this per-window scheme and `app`-wide scheme should draw
    /// dark chrome/backdrop given the OS's `system_dark` preference.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn effective_dark(self, app: ColorScheme, system_dark: bool) -> bool {
        self.effective_for_window(app).is_dark(system_dark)
    }

    /// Resolves whether native pop-up menus, system tooltips, and related surfaces should draw
    /// dark for a window with this effective scheme:
    /// - When the window's root has an opaque fill (`backdrop_dark == Some(dark)`), matches it so
    ///   custom-painted themes stay coherent.
    /// - When the window is transparent or the root has no opaque fill (`backdrop_dark == None`),
    ///   honors explicit `Light` / `Dark` and falls back to `system_dark` only for `System`.
    pub(crate) const fn surface_dark(self, backdrop_dark: Option<bool>, system_dark: bool) -> bool {
        match backdrop_dark {
            Some(dark) => dark,
            None => self.is_dark(system_dark),
        }
    }

    pub(crate) const fn to_u8(self) -> u8 {
        match self {
            ColorScheme::System => 0,
            ColorScheme::Light => 1,
            ColorScheme::Dark => 2,
        }
    }

    pub(crate) const fn from_u8(value: u8) -> Self {
        match value {
            1 => ColorScheme::Light,
            2 => ColorScheme::Dark,
            _ => ColorScheme::System,
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl ColorScheme {
    /// Maps this scheme to winit's `Option<Theme>` (`None` follows the system).
    pub(crate) const fn winit_theme(self) -> Option<winit::window::Theme> {
        match self {
            ColorScheme::System => None,
            ColorScheme::Light => Some(winit::window::Theme::Light),
            ColorScheme::Dark => Some(winit::window::Theme::Dark),
        }
    }

    /// AppKit `NSAppearanceName` corresponding to this scheme, or `None` for `System`
    /// (passing `nil` to `setAppearance:` so AppKit inherits the enclosing or OS appearance).
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    pub(crate) const fn macos_appearance_name(self) -> Option<&'static str> {
        match self {
            ColorScheme::System => None,
            ColorScheme::Light => Some("NSAppearanceNameAqua"),
            ColorScheme::Dark => Some("NSAppearanceNameDarkAqua"),
        }
    }
}

/// Process-wide app-level color scheme set via `AppHandle::set_color_scheme`, retained so
/// windows created or recreated later inherit it when their own per-window override is
/// `ColorScheme::System`.
static APP_COLOR_SCHEME: AtomicU8 = AtomicU8::new(0);

/// Returns the current process-wide app-level color scheme.
pub(crate) fn app_color_scheme() -> ColorScheme {
    ColorScheme::from_u8(APP_COLOR_SCHEME.load(Ordering::Acquire))
}

/// Stores the process-wide app-level color scheme.
pub(crate) fn set_app_color_scheme_state(scheme: ColorScheme) {
    APP_COLOR_SCHEME.store(scheme.to_u8(), Ordering::Release);
}

/// Platform rules for turning a window/app [`ColorScheme`] pair into winit's `Option<Theme>`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThemePlatform {
    /// macOS: AppKit inherits `NSApplication.appearance` when `NSWindow.appearance` is `nil`,
    /// so a `ColorScheme::System` window passes `None` regardless of `app`.
    MacOs,
    /// Windows (and other non-Linux desktops): no process-wide appearance property, so a
    /// `ColorScheme::System` window inherits `app`, and `None` lets winit follow the OS.
    Windows,
    /// Linux: always resolves to an explicit `Some(Theme::Dark | Light)` using Rune's own
    /// XDG Settings portal / GSettings / GTK / KDE detection (`system_dark`) rather than
    /// passing `None` to winit, which would make Wayland's `sctk-adwaita` spawn `dbus-send`
    /// and fall back to a light CSD frame when `dbus-send` is missing (and leave X11's
    /// `_GTK_THEME_VARIANT` pinned to dark on light desktops).
    Linux { system_dark: bool },
}

/// Resolves the winit `Option<Theme>` to apply to a native window on `platform`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const fn window_theme_for_platform(
    window: ColorScheme,
    app: ColorScheme,
    platform: ThemePlatform,
) -> Option<winit::window::Theme> {
    match platform {
        ThemePlatform::MacOs => window.winit_theme(),
        ThemePlatform::Windows => window.effective_for_window(app).winit_theme(),
        ThemePlatform::Linux { system_dark } => {
            if window.effective_dark(app, system_dark) {
                Some(winit::window::Theme::Dark)
            } else {
                Some(winit::window::Theme::Light)
            }
        }
    }
}

/// Deduplicating tracker for applying a window's effective winit theme only when it changes.
/// Used by native hosts and unit-tested behind a fake sink.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn sync_window_theme(
    applied: &mut Option<winit::window::Theme>,
    target: Option<winit::window::Theme>,
    apply: impl FnOnce(Option<winit::window::Theme>),
) -> bool {
    if *applied == target {
        return false;
    }
    *applied = target;
    apply(target);
    true
}

/// Decodes macOS `NSUserDefaults`'s `AppleInterfaceStyle` string into whether the OS
/// appearance is dark (`"Dark"`, ASCII case-insensitive). When the key is absent or any
/// other value, macOS is in light mode.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn parse_macos_interface_style(style: Option<&str>) -> bool {
    style.is_some_and(|s| s.trim().eq_ignore_ascii_case("dark"))
}

/// Resolves macOS's OS dark-mode preference from:
/// - `live_app_dark`: `Some(dark)` from `NSApplication.effectiveAppearance` when no app-wide
///   `NSApplication.appearance` override is active (`NSApp.appearance == nil`), or `None` when an
///   app-wide override masks `NSApp.effectiveAppearance` (or off the main thread).
/// - `defaults_style`: `NSUserDefaults` `AppleInterfaceStyle` (`Some("Dark")`, etc.).
/// - `switches_automatically`: `NSUserDefaults` `AppleInterfaceStyleSwitchesAutomatically`.
/// - `cached_dark`: previously sampled OS dark state, if any.
///
/// Under System Settings -> Appearance -> Auto (`switches_automatically == true`),
/// `AppleInterfaceStyle` can stay stale while `NSApp.effectiveAppearance` tracks the live OS
/// appearance (unaffected by per-window `NSWindow.appearance` overrides). When `live_app_dark`
/// is unavailable under Auto, preserving an already-cached live reading avoids regressing to the
/// stale defaults key.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn resolve_macos_system_dark(
    live_app_dark: Option<bool>,
    defaults_style: Option<&str>,
    switches_automatically: bool,
    cached_dark: Option<bool>,
) -> bool {
    if let Some(dark) = live_app_dark {
        return dark;
    }
    if switches_automatically
        && let Some(cached) = cached_dark
    {
        return cached;
    }
    parse_macos_interface_style(defaults_style)
}

/// Lock-free cache for macOS's OS dark-mode preference, updated by `NSApp.effectiveAppearance`
/// KVO, `AppleInterfaceThemeChangedNotification`, focus, overlay reveal, and `ThemeChanged` so
/// 120 Hz redraws do a single atomic load without querying AppKit or `NSUserDefaults`.
#[cfg(any(target_os = "macos", test))]
pub(crate) struct MacSystemDarkCache(AtomicU8);

#[cfg(any(target_os = "macos", test))]
impl MacSystemDarkCache {
    const UNSET: u8 = 0;
    const LIGHT: u8 = 1;
    const DARK: u8 = 2;

    pub(crate) const fn new() -> Self {
        Self(AtomicU8::new(Self::UNSET))
    }

    const fn encode(dark: bool) -> u8 {
        if dark { Self::DARK } else { Self::LIGHT }
    }

    const fn decode(raw: u8) -> Option<bool> {
        match raw {
            Self::LIGHT => Some(false),
            Self::DARK => Some(true),
            _ => None,
        }
    }

    /// Returns the cached OS dark state if initialized, without sampling.
    pub(crate) fn get(&self) -> Option<bool> {
        Self::decode(self.0.load(Ordering::Acquire))
    }

    /// Returns the cached OS dark state, initializing it from `read` on first query.
    pub(crate) fn get_or_init(&self, read: impl FnOnce() -> bool) -> bool {
        if let Some(dark) = Self::decode(self.0.load(Ordering::Acquire)) {
            return dark;
        }
        let dark = read();
        self.0.store(Self::encode(dark), Ordering::Release);
        dark
    }

    /// Stores a fresh reading and returns `(dark, changed)` where `changed` is `true` only
    /// when a previously cached reading existed and differed from `dark`.
    pub(crate) fn refresh(&self, dark: bool) -> (bool, bool) {
        let next = Self::encode(dark);
        let prev = self.0.swap(next, Ordering::AcqRel);
        (dark, prev != Self::UNSET && prev != next)
    }
}

/// Resolves a window's initial `system_dark` value from `--theme`, an authoritative OS
/// appearance reading (used on Linux, macOS, and Windows so `ColorScheme` overrides never mask
/// the OS preference), and winit's `Window::theme` fallback when unavailable, defaulting to dark (`true`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn resolve_window_dark(
    theme_arg: Option<&str>,
    os_dark: Option<bool>,
    window_theme: Option<winit::window::Theme>,
) -> bool {
    match theme_arg {
        Some("light") => false,
        Some("dark") => true,
        _ => os_dark.unwrap_or_else(|| window_theme.is_none_or(|t| t == winit::window::Theme::Dark)),
    }
}

/// Resolves `system_dark` when winit emits `WindowEvent::ThemeChanged(event_theme)`.
/// When the platform provides an authoritative `os_dark` reading (macOS live
/// `NSApp.effectiveAppearance` / `AppleInterfaceStyle` or Windows `AppsUseLightTheme`), it
/// takes precedence over `event_theme` so app/window `ColorScheme` overrides never overwrite
/// `Cx::system_dark()`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const fn resolve_theme_changed_dark(
    os_dark: Option<bool>,
    event_theme: winit::window::Theme,
) -> bool {
    match os_dark {
        Some(dark) => dark,
        None => matches!(event_theme, winit::window::Theme::Dark),
    }
}

#[cfg(test)]
#[path = "color_scheme_tests.rs"]
mod tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "color_scheme_macos_auto_tests.rs"]
mod macos_auto_tests;
