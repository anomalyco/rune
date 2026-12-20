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

#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod android;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks"))]
#[doc(hidden)] pub mod linux;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod macos;
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod windows;

#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
#[doc(hidden)] pub use android::android_accent_from_argb;
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub use linux::{PortalAccent, parse_portal_accent};
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use windows::{attach_ui_settings, is_immersive_color_set_area};

#[cfg(any(target_os = "windows", target_os = "android", test, feature = "test-hooks"))]
use crate::Color;

pub use rune_core::system_prefs::SystemAccent;

/// The user's accent, focus ring, and standard text selection highlight colours.
///
/// - **macOS:** `NSColor.controlAccentColor`, `keyboardFocusIndicatorColor`, and
///   `selectedTextBackgroundColor`, resolved lazily per appearance polarity on the main thread and
///   kept up to date while a window is open. Calling this on the main thread resolves any
///   still-missing polarity and returns both light and dark colours. Calling it off the main thread
///   never blocks on AppKit and returns the cached snapshot (polarities not yet resolved on the
///   main thread, or cleared by `NSSystemColorsDidChangeNotification` before the next main-thread
///   read, remain [`SystemAccent::DEFAULT`]).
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

/// Like [`system_accent`], but on macOS resolves and caches only `dark`'s appearance polarity so
/// startup avoids synchronously loading the unused light or dark CoreUI asset catalog.
#[doc(hidden)] pub fn current_for(dark: bool) -> SystemAccent {
    #[cfg(target_os = "macos")]
    {
        macos::current_for(dark)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dark;
        system_accent()
    }
}

/// Like [`current_for`], and on macOS also resolves the forced polarity when the effective
/// window/app `ColorScheme` is explicitly `Light` or `Dark` while keeping `system_dark`
/// (OS/`--theme`) resolved as well.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn current_for_scheme(
    window_scheme: crate::ColorScheme,
    system_dark: bool,
) -> SystemAccent {
    #[cfg(target_os = "macos")]
    {
        let mask = macos::scheme_polarity_mask(
            window_scheme,
            crate::window::app_color_scheme(),
            system_dark,
        );
        macos::current_with_mask(mask)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window_scheme, system_dark);
        system_accent()
    }
}

/// On macOS, ensures `dark`'s appearance polarity has been resolved and cached when called on the
/// main thread. No-op on other targets and off the main thread.
#[doc(hidden)] pub fn ensure_polarity(dark: bool) {
    #[cfg(target_os = "macos")]
    macos::ensure_polarity(dark);
    #[cfg(not(target_os = "macos"))]
    let _ = dark;
}

/// Initial accent polarity hint for macOS host startup (`--theme` override, else the live OS
/// appearance via `platform::macos::appearance::system_dark`). Returns `false` on other platforms
/// without querying the OS, since [`watch_for`] and [`current_for`] ignore the polarity there.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn initial_dark(theme_arg: Option<&str>) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::initial_dark(theme_arg)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = theme_arg;
        false
    }
}

/// Refreshes the cached system accent from the OS when a window or overlay is revealed after being
/// hidden without a native handle (and so may have missed `WM_SETTINGCHANGE` on Windows).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn reread() -> SystemAccent {
    #[cfg(target_os = "windows")]
    return windows::reread();
    #[cfg(not(target_os = "windows"))]
    system_accent()
}

/// Like [`reread`], but on macOS resolves only `dark`'s appearance polarity instead of both.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn reread_for(dark: bool) -> SystemAccent {
    #[cfg(target_os = "macos")]
    {
        macos::current_for(dark)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dark;
        reread()
    }
}

/// Like [`reread_for`], and on macOS also includes the forced polarity when the effective
/// window/app `ColorScheme` is explicitly `Light` or `Dark`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn reread_for_scheme(
    window_scheme: crate::ColorScheme,
    system_dark: bool,
) -> SystemAccent {
    #[cfg(target_os = "macos")]
    {
        current_for_scheme(window_scheme, system_dark)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window_scheme, system_dark);
        reread()
    }
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn set_ios_accent(accent: SystemAccent) {
    ios::set_current(accent);
}

#[cfg(target_os = "android")]
#[doc(hidden)] pub fn set_android_accent(accent: SystemAccent) {
    android::set_current(accent);
}

/// Starts following process-wide accent changes on macOS (`NSSystemColorsDidChangeNotification`),
/// once per process: initial setup and each change resolve only the active appearance polarity
/// (leaving the opposite polarity for lazy resolution on demand) and ask every window to redraw,
/// which hands the colours to its runtime. Main thread. Windows registers live windows through
/// [`follow`].
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn watch() {
    #[cfg(target_os = "macos")]
    macos::watch();
}

/// Like [`watch`], ensuring `dark`'s polarity is resolved on macOS without resolving the opposite
/// appearance.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn watch_for(dark: bool) {
    #[cfg(target_os = "macos")]
    macos::watch_for(dark);
    #[cfg(not(target_os = "macos"))]
    let _ = dark;
}

/// Like [`watch_for`], and on macOS also ensures the forced polarity when the effective window/app
/// `ColorScheme` is explicitly `Light` or `Dark`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn watch_for_scheme(
    window_scheme: crate::ColorScheme,
    system_dark: bool,
) {
    #[cfg(target_os = "macos")]
    {
        let mask = macos::scheme_polarity_mask(
            window_scheme,
            crate::window::app_color_scheme(),
            system_dark,
        );
        macos::watch_mask(mask);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window_scheme, system_dark);
}

/// Registers `window` to redraw whenever the OS notifies a live accent change on Windows
/// (`WM_SETTINGCHANGE` `"ImmersiveColorSet"` or `UISettings.ColorValuesChanged`).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn follow(window: &std::sync::Arc<winit::window::Window>) {
    #[cfg(target_os = "windows")]
    windows::follow(window);
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Re-reads the Windows accent after a matching `WM_SETTINGCHANGE` (`"ImmersiveColorSet"` or
/// generic `lParam == 0`) broadcast and asks every tracked window to redraw when it changed.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn on_windows_setting_change() {
    windows::refresh();
}

/// Thread-safe cached slot shared by push-bridged mobile backends (iOS and Android).
#[cfg(any(target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub struct AccentSlot(std::sync::Mutex<Option<SystemAccent>>);

#[cfg(any(target_os = "ios", target_os = "android"))]
impl AccentSlot {
    #[doc(hidden)] pub const fn new() -> Self {
        Self(std::sync::Mutex::new(None))
    }

    #[doc(hidden)] pub fn current(&self) -> SystemAccent {
        let guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.unwrap_or(SystemAccent::DEFAULT)
    }

    #[doc(hidden)] pub fn set(&self, accent: SystemAccent) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(accent);
    }
}

/// Converts an sRGB 8-bit RGBA tuple into a linear sRGB Rune [`Color`] with straight alpha,
/// decoding each RGB channel once through `srgb_decode`.
#[cfg(any(target_os = "windows", target_os = "android", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn color_from_srgb_rgba8(r: u8, g: u8, b: u8, a: u8) -> Color {
    let decode = |v: u8| crate::color::srgb_decode(f32::from(v) / 255.0);
    Color {
        r: decode(r),
        g: decode(g),
        b: decode(b),
        a: f32::from(a) / 255.0,
    }
}
