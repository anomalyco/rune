//! The user's accent colour, keyboard focus ring colour, and text selection highlight colour.
//! macOS reads `controlAccentColor`, `keyboardFocusIndicatorColor`, and
//! `selectedTextBackgroundColor` and follows `NSSystemColorsDidChangeNotification`; Windows reads
//! `Windows.UI.ViewManagement.UISettings::GetColorValue` (`AccentDark1` light, `AccentLight2`
//! dark) plus `GetSysColor(COLOR_HIGHLIGHT)` and follows `WM_SETTINGCHANGE`
//! (`"ImmersiveColorSet"`), `WM_SYSCOLORCHANGE`, `WM_THEMECHANGED`, and `ColorValuesChanged`;
//! Linux reads `org.freedesktop.appearance` `accent-color` (`(ddd)`) from the XDG Settings
//! portal; Android reads `android.R.attr.colorAccent` and `android.R.attr.textColorHighlight` via
//! `RuneView`; iOS reads the active view's UIKit `tintColor`; other platforms and headless runs
//! use macOS's default blue.

#[cfg(any(target_os = "android", test))]
mod android;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
mod tests;
#[cfg(any(target_os = "windows", test))]
mod windows;

#[cfg(any(target_os = "android", test))]
pub(crate) use android::android_accent_from_argb;
#[cfg(all(target_os = "linux", feature = "dbus"))]
pub(crate) use linux::{PortalAccent, parse_portal_accent};
#[cfg(target_os = "windows")]
pub(crate) use windows::{attach_ui_settings, is_immersive_color_set_area};

use crate::Color;

/// The user's accent colour, keyboard focus ring colour, and standard text selection highlight
/// colour, each for a light and a dark appearance. Read it with [`system_accent`], or in a view
/// with [`Cx::accent`](crate::Cx::accent), [`Cx::focus_color`](crate::Cx::focus_color), and
/// [`Cx::selection_color`](crate::Cx::selection_color), which pick the window's appearance and
/// re-run the view (and memos) when any colour changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SystemAccent {
    accent: [Color; 2],
    focus: [Color; 2],
    selection: [Color; 2],
}

impl SystemAccent {
    /// macOS's default blue (`#007AFF` light, `#0A84FF` dark), its focus ring at 50%, and its
    /// text selection highlight at 30%: what platforms without an accent setting, and headless
    /// runs, report.
    pub const DEFAULT: SystemAccent = SystemAccent::new(
        Color {
            r: 0.0,
            g: 0.194_618,
            b: 1.0,
            a: 1.0,
        },
        Color {
            r: 0.003_035,
            g: 0.230_74,
            b: 1.0,
            a: 1.0,
        },
    );

    /// An accent in light and dark, with focus rings at 50% alpha and text selection highlights at
    /// 30% alpha. For tests: `Runtime::set_system_accent(SystemAccent::new(..))`.
    pub const fn new(light: Color, dark: Color) -> SystemAccent {
        SystemAccent {
            accent: [light, dark],
            focus: [half(light), half(dark)],
            selection: [selection_tint(light), selection_tint(dark)],
        }
    }

    /// The same accent with focus rings in these colours.
    pub const fn with_focus(self, light: Color, dark: Color) -> SystemAccent {
        SystemAccent {
            focus: [light, dark],
            ..self
        }
    }

    /// The same accent with text selection highlights in these colours.
    pub const fn with_selection(self, light: Color, dark: Color) -> SystemAccent {
        SystemAccent {
            selection: [light, dark],
            ..self
        }
    }

    /// The accent colour for a dark or light appearance.
    pub fn accent(&self, dark: bool) -> Color {
        self.accent[dark as usize]
    }

    /// The keyboard focus ring colour for a dark or light appearance.
    ///
    /// macOS reads `NSColor.keyboardFocusIndicatorColor`; Windows, Linux, Android, iOS, other
    /// platforms and headless runs report [`Self::accent`] at 50% alpha (as constructed by
    /// [`SystemAccent::new`]). Apps that want WinUI's primary-text focus stroke can pass an
    /// explicit focus-ring colour on their elements.
    pub fn focus(&self, dark: bool) -> Color {
        self.focus[dark as usize]
    }

    /// The standard (non-high-contrast) text selection highlight colour for a dark or light
    /// appearance.
    ///
    /// macOS reads `NSColor.selectedTextBackgroundColor`, Windows reads
    /// `GetSysColor(COLOR_HIGHLIGHT)`, Android reads `android.R.attr.textColorHighlight` when the
    /// activity theme defines it, and Linux, iOS, web, and headless runs report [`Self::accent`]
    /// at 30% alpha (as constructed by [`SystemAccent::new`]).
    pub fn selection(&self, dark: bool) -> Color {
        self.selection[dark as usize]
    }
}

const fn half(c: Color) -> Color {
    Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a * 0.5,
    }
}

const fn selection_tint(c: Color) -> Color {
    Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a * 0.3,
    }
}

impl Default for SystemAccent {
    fn default() -> Self {
        SystemAccent::DEFAULT
    }
}

/// The user's accent, focus ring, and standard text selection highlight colours.
///
/// - **macOS:** `NSColor.controlAccentColor`, `keyboardFocusIndicatorColor`, and
///   `selectedTextBackgroundColor`, read on the main thread and kept up to date while a window is
///   open.
/// - **Windows:** `Windows.UI.ViewManagement.UISettings::GetColorValue` (`AccentDark1` light,
///   `AccentLight2` dark) plus `GetSysColor(COLOR_HIGHLIGHT)` for selection, refreshed on
///   `WM_SETTINGCHANGE` (`"ImmersiveColorSet"`), `WM_SYSCOLORCHANGE`, `WM_THEMECHANGED`, and
///   `UISettings.ColorValuesChanged`. Falls back to [`SystemAccent::DEFAULT`] when `UISettings` is
///   unavailable.
/// - **Linux (`dbus` feature):** `org.freedesktop.appearance` `accent-color` (`(ddd)`) from the
///   XDG Settings portal, falling back to [`SystemAccent::DEFAULT`] when unsupported or invalid.
/// - **Android:** `android.R.attr.colorAccent` and `android.R.attr.textColorHighlight` bridged
///   from `dev.rune.RuneView`, falling back to [`SystemAccent::DEFAULT`] before sync.
/// - **iOS:** the active view's UIKit `tintColor` resolved for light and dark appearances.
/// - **Elsewhere:** [`SystemAccent::DEFAULT`].
///
/// Headless [`Runtime`](crate::Runtime) runs never query the OS and keep
/// [`SystemAccent::DEFAULT`] unless overridden with
/// [`Runtime::set_system_accent`](crate::Runtime::set_system_accent).
pub fn system_accent() -> SystemAccent {
    #[cfg(target_os = "macos")]
    return macos::current();
    #[cfg(target_os = "ios")]
    return ios::current();
    #[cfg(target_os = "windows")]
    return windows::current();
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    return crate::platform::portal_appearance::accent().unwrap_or(SystemAccent::DEFAULT);
    #[cfg(target_os = "android")]
    return android::current();
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "windows",
        target_os = "android",
        all(target_os = "linux", feature = "dbus"),
    )))]
    SystemAccent::DEFAULT
}

/// Refreshes the cached system accent from the OS when a window or overlay is revealed after being
/// hidden without a native handle (and so may have missed `WM_SETTINGCHANGE` on Windows).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn reread() -> SystemAccent {
    #[cfg(target_os = "windows")]
    return windows::reread();
    #[cfg(not(target_os = "windows"))]
    system_accent()
}

#[cfg(target_os = "ios")]
pub(crate) fn set_ios_accent(accent: SystemAccent) {
    ios::set_current(accent);
}

#[cfg(target_os = "android")]
pub(crate) fn set_android_accent(accent: SystemAccent) {
    android::set_current(accent);
}

/// Starts following process-wide accent changes on macOS (`NSSystemColorsDidChangeNotification`),
/// once per process: each change rereads the colours and asks every window to redraw, which hands
/// them to its runtime. Main thread. Windows registers live windows through [`follow`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn watch() {
    #[cfg(target_os = "macos")]
    macos::watch();
}

/// Registers `window` to redraw whenever the OS notifies a live accent change on Windows
/// (`WM_SETTINGCHANGE` `"ImmersiveColorSet"` or `UISettings.ColorValuesChanged`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) fn follow(window: &std::sync::Arc<winit::window::Window>) {
    #[cfg(target_os = "windows")]
    windows::follow(window);
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Re-reads the Windows accent after a matching `WM_SETTINGCHANGE` (`"ImmersiveColorSet"` or
/// generic `lParam == 0`) broadcast and asks every tracked window to redraw when it changed.
#[cfg(target_os = "windows")]
pub(crate) fn on_windows_setting_change() {
    windows::refresh();
}

/// Thread-safe cached slot shared by push-bridged mobile backends (iOS and Android).
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(super) struct AccentSlot(std::sync::Mutex<Option<SystemAccent>>);

#[cfg(any(target_os = "ios", target_os = "android"))]
impl AccentSlot {
    pub(super) const fn new() -> Self {
        Self(std::sync::Mutex::new(None))
    }

    pub(super) fn current(&self) -> SystemAccent {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.unwrap_or(SystemAccent::DEFAULT)
    }

    pub(super) fn set(&self, accent: SystemAccent) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(accent);
    }
}

/// Converts an sRGB 8-bit RGBA tuple into a linear sRGB Rune [`Color`] with straight alpha,
/// decoding each RGB channel once through `srgb_decode`.
#[cfg(any(target_os = "windows", target_os = "android", test))]
pub(super) fn color_from_srgb_rgba8(r: u8, g: u8, b: u8, a: u8) -> Color {
    let decode = |v: u8| crate::color::srgb_decode(f32::from(v) / 255.0);
    Color {
        r: decode(r),
        g: decode(g),
        b: decode(b),
        a: f32::from(a) / 255.0,
    }
}
