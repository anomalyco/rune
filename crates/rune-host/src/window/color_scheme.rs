//! Native window and application light/dark appearance overrides ([`ColorScheme`]).

use std::sync::atomic::{AtomicU8, Ordering};

pub use rune_el::window::color_scheme::ColorScheme;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const fn winit_theme(scheme: ColorScheme) -> Option<winit::window::Theme> {
    match scheme {
        ColorScheme::System => None,
        ColorScheme::Light => Some(winit::window::Theme::Light),
        ColorScheme::Dark => Some(winit::window::Theme::Dark),
    }
}

/// Process-wide app-level color scheme set via `AppHandle::set_color_scheme`, retained so
/// windows created or recreated later inherit it when their own per-window override is
/// `ColorScheme::System`.
static APP_COLOR_SCHEME: AtomicU8 = AtomicU8::new(0);

/// Returns the current process-wide app-level color scheme.
#[doc(hidden)] pub fn app_color_scheme() -> ColorScheme {
    ColorScheme::from_u8(APP_COLOR_SCHEME.load(Ordering::Acquire))
}

/// Stores the process-wide app-level color scheme.
#[doc(hidden)] pub fn set_app_color_scheme_state(scheme: ColorScheme) {
    APP_COLOR_SCHEME.store(scheme.to_u8(), Ordering::Release);
}

/// Platform rules for turning a window/app [`ColorScheme`] pair into winit's `Option<Theme>`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ThemePlatform {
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
#[doc(hidden)] pub const fn window_theme_for_platform(
    window: ColorScheme,
    app: ColorScheme,
    platform: ThemePlatform,
) -> Option<winit::window::Theme> {
    match platform {
        ThemePlatform::MacOs => winit_theme(window),
        ThemePlatform::Windows => winit_theme(window.effective_for_window(app)),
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
#[doc(hidden)] pub fn sync_window_theme(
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
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn parse_macos_interface_style(style: Option<&str>) -> bool {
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
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn resolve_macos_system_dark(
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
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub struct MacSystemDarkCache(#[doc(hidden)] pub AtomicU8);

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
impl MacSystemDarkCache {
    const UNSET: u8 = 0;
    const LIGHT: u8 = 1;
    #[doc(hidden)] pub const DARK: u8 = 2;

    #[doc(hidden)] pub const fn new() -> Self {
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
    #[doc(hidden)] pub fn get(&self) -> Option<bool> {
        Self::decode(self.0.load(Ordering::Acquire))
    }

    /// Returns the cached OS dark state, initializing it from `read` on first query.
    #[doc(hidden)] pub fn get_or_init(&self, read: impl FnOnce() -> bool) -> bool {
        if let Some(dark) = Self::decode(self.0.load(Ordering::Acquire)) {
            return dark;
        }
        let dark = read();
        self.0.store(Self::encode(dark), Ordering::Release);
        dark
    }

    /// Stores a fresh reading and returns `(dark, changed)` where `changed` is `true` only
    /// when a previously cached reading existed and differed from `dark`.
    #[doc(hidden)] pub fn refresh(&self, dark: bool) -> (bool, bool) {
        let next = Self::encode(dark);
        let prev = self.0.swap(next, Ordering::AcqRel);
        (dark, prev != Self::UNSET && prev != next)
    }
}

/// Resolves a window's initial `system_dark` value from `--theme`, an authoritative OS
/// appearance reading (used on Linux, macOS, and Windows so `ColorScheme` overrides never mask
/// the OS preference), and winit's `Window::theme` fallback when unavailable, defaulting to dark (`true`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn resolve_window_dark(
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
#[doc(hidden)] pub const fn resolve_theme_changed_dark(
    os_dark: Option<bool>,
    event_theme: winit::window::Theme,
) -> bool {
    match os_dark {
        Some(dark) => dark,
        None => matches!(event_theme, winit::window::Theme::Dark),
    }
}
