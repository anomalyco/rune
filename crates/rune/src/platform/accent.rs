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
        Color { r: 0.0, g: 0.194_618, b: 1.0, a: 1.0 },
        Color { r: 0.003_035, g: 0.230_74, b: 1.0, a: 1.0 },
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
        SystemAccent { focus: [light, dark], ..self }
    }

    /// The same accent with text selection highlights in these colours.
    pub const fn with_selection(self, light: Color, dark: Color) -> SystemAccent {
        SystemAccent { selection: [light, dark], ..self }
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
    Color { r: c.r, g: c.g, b: c.b, a: c.a * 0.5 }
}

const fn selection_tint(c: Color) -> Color {
    Color { r: c.r, g: c.g, b: c.b, a: c.a * 0.3 }
}

impl Default for SystemAccent {
    fn default() -> Self { SystemAccent::DEFAULT }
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
    return mac::current();
    #[cfg(target_os = "ios")]
    return ios::current();
    #[cfg(target_os = "windows")]
    return win::current();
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
    return win::reread();
    #[cfg(not(target_os = "windows"))]
    system_accent()
}

#[cfg(target_os = "ios")]
pub(crate) fn set_ios_accent(accent: SystemAccent) {
    ios::set_current(accent);
}

#[cfg(target_os = "ios")]
mod ios {
    use super::SystemAccent;
    use std::sync::Mutex;

    static CURRENT: Mutex<Option<SystemAccent>> = Mutex::new(None);

    pub(super) fn current() -> SystemAccent {
        let guard = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        guard.unwrap_or(SystemAccent::DEFAULT)
    }

    pub(super) fn set_current(accent: SystemAccent) {
        *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(accent);
    }
}

#[cfg(target_os = "android")]
pub(crate) fn set_android_accent(accent: SystemAccent) {
    android::set_current(accent);
}

#[cfg(target_os = "android")]
mod android {
    use super::SystemAccent;
    use std::sync::Mutex;

    static CURRENT: Mutex<Option<SystemAccent>> = Mutex::new(None);

    pub(super) fn current() -> SystemAccent {
        let guard = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        guard.unwrap_or(SystemAccent::DEFAULT)
    }

    pub(super) fn set_current(accent: SystemAccent) {
        *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(accent);
    }
}

/// Validates and decodes an XDG Settings portal `org.freedesktop.appearance` `accent-color`
/// `(ddd)` sRGB triple into an opaque linear sRGB Rune [`Color`].
///
/// Per the XDG portal specification, every component must be finite and within `0.0..=1.0`; any
/// `NaN`, infinity, or out-of-range value returns `None` so callers ignore it and keep the
/// fallback accent.
#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
pub(crate) fn parse_xdg_accent_rgb(r: f64, g: f64, b: f64) -> Option<Color> {
    let decode = |v: f64| -> Option<f32> {
        if !(0.0..=1.0).contains(&v) {
            return None;
        }
        let clean = if v == 0.0 { 0.0 } else { v as f32 };
        Some(crate::color::srgb_decode(clean))
    };
    Some(Color { r: decode(r)?, g: decode(g)?, b: decode(b)?, a: 1.0 })
}

/// Unwraps an XDG `org.freedesktop.appearance` `accent-color` portal value (`(ddd)`), recursively
/// stripping nested `v` variants (`Read` wraps twice, `ReadOne` once).
#[cfg(all(target_os = "linux", feature = "dbus"))]
pub(crate) fn parse_portal_accent(value: &zbus::zvariant::Value<'_>) -> Option<Color> {
    use zbus::zvariant::Value;
    match value {
        Value::Structure(structure) => {
            let [Value::F64(r), Value::F64(g), Value::F64(b)] = structure.fields() else {
                return None;
            };
            parse_xdg_accent_rgb(*r, *g, *b)
        }
        Value::Value(inner) => parse_portal_accent(inner),
        _ => None,
    }
}

/// Thread-safe slot for the Linux XDG Settings portal's `accent-color`.
#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
pub(crate) struct PortalAccent {
    current: std::sync::Mutex<Option<SystemAccent>>,
}

#[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
impl PortalAccent {
    pub(crate) const fn new() -> Self {
        Self { current: std::sync::Mutex::new(None) }
    }

    pub(crate) fn get(&self) -> Option<SystemAccent> {
        *self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Stores a validated portal accent colour and returns `true` when the effective
    /// [`SystemAccent`] changed (including the first valid answer leaving `None`).
    pub(crate) fn record(&self, color: Color) -> bool {
        let next = SystemAccent::new(color, color);
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let prev = guard.replace(next);
        prev != Some(next)
    }

    #[cfg(test)]
    pub(crate) fn record_rgb(&self, r: f64, g: f64, b: f64) -> bool {
        let Some(color) = parse_xdg_accent_rgb(r, g, b) else { return false };
        self.record(color)
    }
}

/// Starts following process-wide accent changes on macOS (`NSSystemColorsDidChangeNotification`),
/// once per process: each change rereads the colours and asks every window to redraw, which hands
/// them to its runtime. Main thread. Windows registers live windows through [`follow`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn watch() {
    #[cfg(target_os = "macos")]
    mac::watch();
}

/// Registers `window` to redraw whenever the OS notifies a live accent change on Windows
/// (`WM_SETTINGCHANGE` `"ImmersiveColorSet"` or `UISettings.ColorValuesChanged`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn follow(window: &std::sync::Arc<winit::window::Window>) {
    #[cfg(target_os = "windows")]
    win::follow(window);
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Re-reads the Windows accent after a matching `WM_SETTINGCHANGE` (`"ImmersiveColorSet"` or
/// generic `lParam == 0`) broadcast and asks every tracked window to redraw when it changed.
#[cfg(target_os = "windows")]
pub(crate) fn on_windows_setting_change() {
    win::refresh();
}

/// Whether a Windows `WM_SETTINGCHANGE` area string (`lParam`) announces an immersive colour set
/// update: matches `"ImmersiveColorSet"` (ASCII case-insensitive, broadcast by Windows Settings on
/// Light/Dark and accent switches) or `None` (`lParam == 0`, generic settings broadcast).
#[cfg(any(target_os = "windows", test))]
pub(crate) fn is_immersive_color_set_area(area: Option<&[u16]>) -> bool {
    const TARGET: &[u8] = b"ImmersiveColorSet";
    match area {
        None => true,
        Some(units) => {
            units.len() == TARGET.len()
                && units
                    .iter()
                    .zip(TARGET)
                    .all(|(&u, &b)| u <= 0x7f && (u as u8).eq_ignore_ascii_case(&b))
        }
    }
}

/// Converts an sRGB 8-bit RGBA tuple into a linear sRGB Rune [`Color`] with straight alpha,
/// decoding each RGB channel once through `srgb_decode`.
#[cfg(any(target_os = "windows", target_os = "android", test))]
pub(crate) fn color_from_srgb_rgba8(r: u8, g: u8, b: u8, a: u8) -> Color {
    let decode = |v: u8| crate::color::srgb_decode(f32::from(v) / 255.0);
    Color {
        r: decode(r),
        g: decode(g),
        b: decode(b),
        a: f32::from(a) / 255.0,
    }
}

/// Converts an Android packed sRGB `ARGB` integer (`0xAARRGGBB`, from `TypedArray.getColor` /
/// `android.graphics.Color`) into a linear sRGB Rune [`Color`] with straight alpha.
#[cfg(any(target_os = "android", test))]
pub(crate) fn color_from_argb(argb: u32) -> Color {
    let a = ((argb >> 24) & 0xff) as u8;
    let r = ((argb >> 16) & 0xff) as u8;
    let g = ((argb >> 8) & 0xff) as u8;
    let b = (argb & 0xff) as u8;
    color_from_srgb_rgba8(r, g, b, a)
}

/// Builds an Android [`SystemAccent`] from optional packed `0xAARRGGBB` theme readings for
/// `android.R.attr.colorAccent` and `android.R.attr.textColorHighlight`.
#[cfg(any(target_os = "android", test))]
pub(crate) fn android_accent_from_argb(
    accent_argb: Option<u32>,
    selection_argb: Option<u32>,
) -> SystemAccent {
    let base = match accent_argb {
        Some(argb) => {
            let c = color_from_argb(argb);
            SystemAccent::new(c, c)
        }
        None => SystemAccent::DEFAULT,
    };
    match selection_argb {
        Some(argb) => {
            let sel = color_from_argb(argb);
            base.with_selection(sel, sel)
        }
        None => base,
    }
}

/// Converts a Win32 `COLORREF` (`0x00BBGGRR`, as returned by `GetSysColor`) into an opaque linear
/// sRGB Rune [`Color`].
#[cfg(any(target_os = "windows", test))]
pub(crate) fn color_from_colorref(colorref: u32) -> Color {
    let r = (colorref & 0xff) as u8;
    let g = ((colorref >> 8) & 0xff) as u8;
    let b = ((colorref >> 16) & 0xff) as u8;
    color_from_srgb_rgba8(r, g, b, 0xff)
}

/// Builds a Windows [`SystemAccent`] from WinUI's light (`UIColorType::AccentDark1`) and dark
/// (`UIColorType::AccentLight2`) sRGB RGBA8 readings, returning `None` when either is missing.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn try_windows_accent_from_rgba8(
    light_accent_dark1: Option<[u8; 4]>,
    dark_accent_light2: Option<[u8; 4]>,
) -> Option<SystemAccent> {
    let ([lr, lg, lb, la], [dr, dg, db, da]) = (light_accent_dark1?, dark_accent_light2?);
    Some(SystemAccent::new(
        color_from_srgb_rgba8(lr, lg, lb, la),
        color_from_srgb_rgba8(dr, dg, db, da),
    ))
}

/// Like [`try_windows_accent_from_rgba8`], also overriding [`SystemAccent::selection`] with a
/// Win32 `COLOR_HIGHLIGHT` `COLORREF` when provided.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn try_windows_accent_from_rgba8_with_selection(
    light_accent_dark1: Option<[u8; 4]>,
    dark_accent_light2: Option<[u8; 4]>,
    selection_colorref: Option<u32>,
) -> Option<SystemAccent> {
    let accent = try_windows_accent_from_rgba8(light_accent_dark1, dark_accent_light2)?;
    match selection_colorref {
        Some(cref) => {
            let sel = color_from_colorref(cref);
            Some(accent.with_selection(sel, sel))
        }
        None => Some(accent),
    }
}

/// Like [`try_windows_accent_from_rgba8`], falling back to [`SystemAccent::DEFAULT`] when either
/// WinRT colour reading is unavailable.
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn windows_accent_from_rgba8(
    light_accent_dark1: Option<[u8; 4]>,
    dark_accent_light2: Option<[u8; 4]>,
) -> SystemAccent {
    try_windows_accent_from_rgba8(light_accent_dark1, dark_accent_light2)
        .unwrap_or(SystemAccent::DEFAULT)
}

/// Thread-safe cached [`SystemAccent`] shared by the Windows reader and deterministic unit tests.
#[cfg(any(target_os = "windows", test))]
pub(crate) struct AccentCache {
    current: std::sync::Mutex<Option<SystemAccent>>,
}

#[cfg(any(target_os = "windows", test))]
impl AccentCache {
    pub(crate) const fn new() -> Self {
        Self { current: std::sync::Mutex::new(None) }
    }

    /// Returns the cached accent, initializing it once with `read` (falling back to
    /// [`SystemAccent::DEFAULT`] when `read` returns `None`). `read` runs without holding the lock.
    pub(crate) fn get_or_init(&self, read: impl FnOnce() -> Option<SystemAccent>) -> SystemAccent {
        if let Some(cached) = *self.current.lock().unwrap_or_else(|e| e.into_inner()) {
            return cached;
        }
        let accent = read().unwrap_or(SystemAccent::DEFAULT);
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        *guard.get_or_insert(accent)
    }

    /// Stores a newly sampled accent. Returns `true` when the cache already held a different value
    /// so live windows know to redraw.
    pub(crate) fn store(&self, accent: SystemAccent) -> bool {
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let prev = guard.replace(accent);
        prev.is_some_and(|old| old != accent)
    }

    /// Refreshes the cache on a matching settings notification (`WM_SETTINGCHANGE`
    /// `"ImmersiveColorSet"` or `UISettings.ColorValuesChanged`).
    ///
    /// Preserves any already-cached accent when `read` returns `None`. Returns `true` only when the
    /// cached accent changed and windows should redraw.
    pub(crate) fn refresh_if(
        &self,
        should_refresh: bool,
        read: impl FnOnce() -> Option<SystemAccent>,
    ) -> bool {
        if !should_refresh {
            return false;
        }
        let Some(accent) = read() else {
            return false;
        };
        self.store(accent)
    }

    /// Samples freshly via `read`, updating the cache on `Some(accent)` and preserving any
    /// previously cached value (or [`SystemAccent::DEFAULT`] if empty) on `None`.
    pub(crate) fn reread(&self, read: impl FnOnce() -> Option<SystemAccent>) -> SystemAccent {
        if let Some(accent) = read() {
            *self.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(accent);
            return accent;
        }
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        *guard.get_or_insert(SystemAccent::DEFAULT)
    }
}

#[cfg(target_os = "windows")]
mod win {
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    use winit::window::Window;

    use super::{AccentCache, SystemAccent, try_windows_accent_from_rgba8_with_selection};

    static CACHE: AccentCache = AccentCache::new();
    static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());
    static WATCH_STARTED: OnceLock<()> = OnceLock::new();
    /// Keeps the WinRT `UISettings` instance alive for the lifetime of the process so its
    /// `ColorValuesChanged` subscription stays registered.
    static UI_SETTINGS: OnceLock<windows::UI::ViewManagement::UISettings> = OnceLock::new();

    #[allow(unsafe_code)]
    fn read_highlight_colorref() -> u32 {
        use windows_sys::Win32::Graphics::Gdi::GetSysColor;
        // `COLOR_HIGHLIGHT` (13) is a read-only Win32 system colour index.
        // SAFETY: `GetSysColor` reads a standard static system colour table entry.
        unsafe { GetSysColor(13) }
    }

    fn read_from(settings: &windows::UI::ViewManagement::UISettings) -> Option<SystemAccent> {
        use windows::UI::ViewManagement::UIColorType;
        let light = settings.GetColorValue(UIColorType::AccentDark1).ok()?;
        let dark = settings.GetColorValue(UIColorType::AccentLight2).ok()?;
        try_windows_accent_from_rgba8_with_selection(
            Some([light.R, light.G, light.B, light.A]),
            Some([dark.R, dark.G, dark.B, dark.A]),
            Some(read_highlight_colorref()),
        )
    }

    pub(super) fn read() -> Option<SystemAccent> {
        let settings = crate::platform::win32::winrt::new_ui_settings().ok()?;
        read_from(&settings)
    }

    pub(super) fn current() -> SystemAccent {
        CACHE.get_or_init(read)
    }

    pub(super) fn reread() -> SystemAccent {
        CACHE.reread(read)
    }

    pub(super) fn refresh() {
        if CACHE.refresh_if(true, read) {
            redraw_windows();
        }
    }

    fn redraw_windows() {
        let live: Vec<_> = {
            let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
            windows.retain(|w| w.strong_count() > 0);
            windows.iter().filter_map(Weak::upgrade).collect()
        };
        for window in live {
            window.request_redraw();
        }
    }

    pub(super) fn follow(window: &Arc<Window>) {
        let weak = Arc::downgrade(window);
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        if !windows.iter().any(|w| w.ptr_eq(&weak)) {
            windows.push(weak);
        }
        drop(windows);
        // Subscribe off the UI thread so cold launch never waits on WinRT event registration.
        WATCH_STARTED.get_or_init(|| {
            std::thread::Builder::new()
                .name("rune-accent".into())
                .spawn(subscribe_ui_settings)
                .ok();
        });
    }

    fn subscribe_ui_settings() {
        use windows::Foundation::TypedEventHandler;
        use windows::UI::ViewManagement::UISettings;
        use windows::core::IInspectable;

        let Ok(settings) = crate::platform::win32::winrt::new_ui_settings() else { return };
        if let Some(accent) = read_from(&settings)
            && CACHE.store(accent)
        {
            redraw_windows();
        }
        let handler = TypedEventHandler::<UISettings, IInspectable>::new(|sender, _| {
            if let Some(s) = sender.as_ref()
                && let Some(accent) = read_from(s)
                && CACHE.store(accent)
            {
                redraw_windows();
            }
            Ok(())
        });
        if settings.ColorValuesChanged(&handler).is_ok() {
            UI_SETTINGS.set(settings).ok();
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use super::SystemAccent;
    use crate::Color;
    use objc2::{MainThreadMarker, class, msg_send, rc::Retained, runtime::{AnyObject, Bool, Sel}, sel};
    use objc2_foundation::NSString;
    use std::{cell::Cell, rc::Rc, sync::Mutex};

    static CURRENT: Mutex<Option<SystemAccent>> = Mutex::new(None);

    pub(super) fn current() -> SystemAccent {
        let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        if current.is_none() && MainThreadMarker::new().is_some() { *current = Some(read()); }
        current.unwrap_or_default()
    }

    fn read() -> SystemAccent {
        let resolve = |selector: Sel| ["NSAppearanceNameAqua", "NSAppearanceNameDarkAqua"].map(|name| resolve(selector, name));
        let ([Some(light), Some(dark)], focus, selection) = (
            resolve(sel!(controlAccentColor)),
            resolve(sel!(keyboardFocusIndicatorColor)),
            resolve(sel!(selectedTextBackgroundColor)),
        ) else { return SystemAccent::DEFAULT };
        let accent = SystemAccent::new(light, dark);
        let accent = match focus {
            [Some(light), Some(dark)] => accent.with_focus(light, dark),
            _ => accent,
        };
        match selection {
            [Some(light), Some(dark)] => accent.with_selection(light, dark),
            _ => accent,
        }
    }

    /// `NSColor`'s `selector` as `appearance` draws it, in linear sRGB.
    fn resolve(selector: Sel, appearance: &str) -> Option<Color> {
        let out = Rc::new(Cell::new(None));
        let found = out.clone();
        let read = move || {
            // SAFETY: main thread; NSColor's class colours and sRGB conversion return
            // autoreleased objects or nil, and the component getters return CGFloat.
            unsafe {
                let color: *mut AnyObject = msg_send![class!(NSColor), performSelector: selector];
                if color.is_null() { return; }
                let space: *mut AnyObject = msg_send![class!(NSColorSpace), sRGBColorSpace];
                let srgb: *mut AnyObject = msg_send![color, colorUsingColorSpace: space];
                if srgb.is_null() { return; }
                let [r, g, b, a]: [f64; 4] = [msg_send![srgb, redComponent], msg_send![srgb, greenComponent],
                    msg_send![srgb, blueComponent], msg_send![srgb, alphaComponent]];
                let d = |v: f64| crate::color::srgb_decode(v.clamp(0.0, 1.0) as f32);
                found.set(Some(Color { r: d(r), g: d(g), b: d(b), a: a.clamp(0.0, 1.0) as f32 }));
            }
        };
        // SAFETY: main thread (callers check); `appearanceNamed:` returns nil for unknown names,
        // and the block runs synchronously before `performAsCurrentDrawingAppearance:` returns.
        unsafe {
            let name = NSString::from_str(appearance);
            let appearance: *mut AnyObject = msg_send![class!(NSAppearance), appearanceNamed: &*name];
            let draws: Bool = if appearance.is_null() { Bool::NO }
                else { msg_send![appearance, respondsToSelector: sel!(performAsCurrentDrawingAppearance:)] };
            if draws.as_bool() {
                let block = block2::RcBlock::new(read);
                let _: () = msg_send![appearance, performAsCurrentDrawingAppearance: &*block];
            } else {
                read();
            }
        }
        out.get()
    }

    pub(super) fn watch() {
        thread_local! { static WATCHING: Cell<bool> = const { Cell::new(false) }; }
        if !MainThreadMarker::new().is_some() || WATCHING.replace(true) { return; }
        *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(read());
        let block = block2::RcBlock::new(|_: *mut AnyObject| {
            *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(read());
            // SAFETY: main thread (the observer has no queue, and AppKit posts this there);
            // `windows` is an NSArray of NSWindow, each with a content view or nil.
            unsafe {
                let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
                let windows: *mut AnyObject = msg_send![app, windows];
                let count: usize = msg_send![windows, count];
                for i in 0..count {
                    let window: *mut AnyObject = msg_send![windows, objectAtIndex: i];
                    let view: *mut AnyObject = msg_send![window, contentView];
                    if !view.is_null() { let _: () = msg_send![view, setNeedsDisplay: Bool::YES]; }
                }
            }
        });
        // SAFETY: main thread; the observer lives for the process, so its token is leaked.
        unsafe {
            let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
            let name = NSString::from_str("NSSystemColorsDidChangeNotification");
            let token: Option<Retained<AnyObject>> = msg_send![&*center, addObserverForName: &*name,
                object: std::ptr::null::<AnyObject>(), queue: std::ptr::null::<AnyObject>(), usingBlock: &*block];
            std::mem::forget(token);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::{Cx, El, Env, Runtime, el, memo};

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn the_default_is_macos_blue_with_rings_at_half() {
        let a = SystemAccent::DEFAULT;
        assert_eq!((a.accent(false).hex(), a.accent(true).hex()), ("#007affff".into(), "#0a84ffff".into()));
        assert_eq!((a.focus(false).hex(), a.focus(true).hex()), ("#007aff80".into(), "#0a84ff80".into()));
        assert_eq!((a.selection(false).hex(), a.selection(true).hex()), ("#007aff4d".into(), "#0a84ff4d".into()));
    }

    #[test]
    fn srgb_rgba8_decodes_once_without_double_gamma_and_keeps_linear_alpha() {
        // Every 8-bit sRGB value round-trips through `srgb_decode` -> `srgb_encode`.
        for v in 0u8..=255 {
            let c = color_from_srgb_rgba8(v, v, v, v);
            let want_rgb = crate::color::srgb_decode(f32::from(v) / 255.0);
            let want_a = f32::from(v) / 255.0;
            assert!((c.r - want_rgb).abs() < 1e-6);
            assert!((c.g - want_rgb).abs() < 1e-6);
            assert!((c.b - want_rgb).abs() < 1e-6);
            assert!((c.a - want_a).abs() < 1e-6);
            let enc = (crate::color::srgb_encode(c.r) * 255.0).round() as u8;
            assert_eq!(enc, v);
        }

        // WinUI default light AccentDark1 (#005FB8): decoded once, neither raw sRGB nor double-decoded.
        let win_light = color_from_srgb_rgba8(0x00, 0x5f, 0xb8, 0xff);
        let raw_g = f32::from(0x5fu8) / 255.0;
        let double_g = crate::color::srgb_decode(crate::color::srgb_decode(raw_g));
        assert_eq!(win_light.hex(), "#005fb8ff");
        assert!(win_light.g < raw_g && win_light.g > double_g);

        // Straight alpha stays linear rather than passing through `srgb_decode`.
        let half_alpha = color_from_srgb_rgba8(0x80, 0x80, 0x80, 0x80);
        assert!((half_alpha.a - 128.0 / 255.0).abs() < 1e-6);
        assert!(half_alpha.a > half_alpha.r * 2.0);

        // Endpoints and macOS default parity.
        assert_eq!(color_from_srgb_rgba8(0, 0, 0, 0), Color::TRANSPARENT);
        assert_eq!(color_from_srgb_rgba8(255, 255, 255, 255), Color::WHITE);
        assert_eq!(color_from_srgb_rgba8(0x00, 0x7a, 0xff, 0xff).hex(), SystemAccent::DEFAULT.accent(false).hex());
        assert_eq!(color_from_srgb_rgba8(0x0a, 0x84, 0xff, 0xff).hex(), SystemAccent::DEFAULT.accent(true).hex());
    }

    #[test]
    fn windows_accent_maps_light_dark1_and_dark_light2_with_contrast_and_fallback() {
        // Windows 11 default blue: AccentDark1 (#005FB8) for light, AccentLight2 (#60CDFF) for dark.
        let win_blue = windows_accent_from_rgba8(Some([0x00, 0x5f, 0xb8, 0xff]), Some([0x60, 0xcd, 0xff, 0xff]));
        assert_eq!(win_blue.accent(false).hex(), "#005fb8ff");
        assert_eq!(win_blue.accent(true).hex(), "#60cdffff");
        assert_eq!(win_blue.focus(false).hex(), "#005fb880");
        assert_eq!(win_blue.focus(true).hex(), "#60cdff80");
        assert!((win_blue.focus(false).a - 0.5).abs() < 1e-6);
        assert!((win_blue.focus(true).a - 0.5).abs() < 1e-6);
        assert!(
            win_blue.accent(true).luminance() > win_blue.accent(false).luminance(),
            "dark-mode AccentLight2 must be brighter than light-mode AccentDark1",
        );

        // Any missing WinRT reading falls back cleanly to SystemAccent::DEFAULT.
        assert_eq!(windows_accent_from_rgba8(None, Some([0x60, 0xcd, 0xff, 0xff])), SystemAccent::DEFAULT);
        assert_eq!(windows_accent_from_rgba8(Some([0x00, 0x5f, 0xb8, 0xff]), None), SystemAccent::DEFAULT);
        assert_eq!(windows_accent_from_rgba8(None, None), SystemAccent::DEFAULT);
        assert_eq!(try_windows_accent_from_rgba8(None, Some([0x60, 0xcd, 0xff, 0xff])), None);
        assert_eq!(try_windows_accent_from_rgba8(Some([0x00, 0x5f, 0xb8, 0xff]), None), None);
    }

    #[test]
    fn accent_cache_refreshes_on_immersive_color_set_and_preserves_on_error() {
        let blue = windows_accent_from_rgba8(Some([0x00, 0x5f, 0xb8, 0xff]), Some([0x60, 0xcd, 0xff, 0xff]));
        let purple = windows_accent_from_rgba8(Some([0x6b, 0x2f, 0xa0, 0xff]), Some([0xc9, 0x9b, 0xff, 0xff]));
        let teal = windows_accent_from_rgba8(Some([0x00, 0x6b, 0x6b, 0xff]), Some([0x5e, 0xe8, 0xe8, 0xff]));

        let cache = AccentCache::new();
        let reads = AtomicUsize::new(0);
        let first = cache.get_or_init(|| {
            reads.fetch_add(1, Ordering::Relaxed);
            Some(blue)
        });
        assert_eq!(first, blue);
        // Cached fast path does not call the reader again.
        let second = cache.get_or_init(|| {
            reads.fetch_add(1, Ordering::Relaxed);
            Some(purple)
        });
        assert_eq!(second, blue);
        assert_eq!(reads.load(Ordering::Relaxed), 1);

        // Unrelated WM_SETTINGCHANGE areas are ignored without touching UISettings.
        for other in ["", "Environment", "Intl", "Policy", "ImmersiveColor", "ImmersiveColorSet2"] {
            let area = utf16(other);
            let changed = cache.refresh_if(is_immersive_color_set_area(Some(&area)), || {
                reads.fetch_add(1, Ordering::Relaxed);
                Some(purple)
            });
            assert!(!changed, "unrelated area {other:?} must not trigger refresh");
        }
        assert_eq!(reads.load(Ordering::Relaxed), 1);

        // Case-insensitive "ImmersiveColorSet" updates the cache and signals redraw once.
        let area = utf16("immersivecolorset");
        assert!(cache.refresh_if(is_immersive_color_set_area(Some(&area)), || Some(purple)));
        assert_eq!(cache.get_or_init(|| None), purple);

        // Duplicate broadcast (e.g. sibling window or trailing ColorValuesChanged) is a no-op.
        let exact = utf16("ImmersiveColorSet");
        assert!(!cache.refresh_if(is_immersive_color_set_area(Some(&exact)), || Some(purple)));

        // Transient WinRT failure keeps the last valid accent instead of resetting to macOS blue.
        assert!(!cache.refresh_if(is_immersive_color_set_area(Some(&exact)), || None));
        assert_eq!(cache.get_or_init(|| None), purple);

        // Generic WM_SETTINGCHANGE (lParam == 0 -> None) also triggers refresh.
        assert!(cache.refresh_if(is_immersive_color_set_area(None), || Some(teal)));
        assert_eq!(cache.get_or_init(|| None), teal);

        // `reread` updates on success and preserves the cached accent on failure.
        assert_eq!(cache.reread(|| None), teal);
        assert_eq!(cache.reread(|| Some(blue)), blue);

        // An uninitialized cache falls back to SystemAccent::DEFAULT when the OS reader fails.
        let empty = AccentCache::new();
        assert_eq!(empty.get_or_init(|| None), SystemAccent::DEFAULT);
        assert!(empty.store(purple));
        assert_eq!(empty.get_or_init(|| None), purple);
    }

    #[test]
    fn headless_runtime_defaults_to_macos_blue_and_reruns_on_windows_accent() {
        struct Probe {
            accent: Rc<Cell<Color>>,
            focus: Rc<Cell<Color>>,
            memo_runs: Rc<Cell<u32>>,
        }

        let seen_accent = Rc::new(Cell::new(Color::TRANSPARENT));
        let seen_focus = Rc::new(Cell::new(Color::TRANSPARENT));
        let memo_runs = Rc::new(Cell::new(0u32));

        let mut rt = Runtime::new(
            Probe {
                accent: seen_accent.clone(),
                focus: seen_focus.clone(),
                memo_runs: memo_runs.clone(),
            },
            |s: &Probe, cx: &mut Cx<Probe>| -> El {
                s.accent.set(cx.accent());
                s.focus.set(cx.focus_color());
                let mc = s.memo_runs.clone();
                el().child(memo("win-accent", 0u8, move || {
                    mc.set(mc.get() + 1);
                    el().size(10.0, 10.0)
                }))
            },
            (100.0, 40.0),
            Env::new(false, 1.0),
        );

        // Headless runs report SystemAccent::DEFAULT regardless of the host OS accent.
        rt.frame(0.0);
        assert_eq!(seen_accent.get(), SystemAccent::DEFAULT.accent(false));
        assert_eq!(seen_focus.get(), SystemAccent::DEFAULT.focus(false));
        assert_eq!(memo_runs.get(), 1);

        // Applying a Windows WinUI accent pair updates light (AccentDark1) and invalidates memos.
        let win_accent = windows_accent_from_rgba8(
            Some([0x00, 0x5f, 0xb8, 0xff]),
            Some([0x60, 0xcd, 0xff, 0xff]),
        );
        rt.set_system_accent(win_accent);
        rt.frame(0.1);
        assert_eq!(seen_accent.get().hex(), "#005fb8ff");
        assert_eq!(seen_focus.get().hex(), "#005fb880");
        assert_eq!(memo_runs.get(), 2);

        // Switching to dark picks AccentLight2 and invalidates memos again.
        rt.set_system_dark(true);
        rt.frame(0.2);
        assert_eq!(seen_accent.get().hex(), "#60cdffff");
        assert_eq!(seen_focus.get().hex(), "#60cdff80");
        assert_eq!(memo_runs.get(), 3);
    }

    #[test]
    fn xdg_accent_rgb_validates_bounds_rejects_nan_and_decodes_once() {
        // Endpoints and -0.0 normalization.
        assert_eq!(parse_xdg_accent_rgb(0.0, 0.0, 0.0), Some(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }));
        let neg_zero = parse_xdg_accent_rgb(-0.0, 0.0, 1.0).expect("-0.0 is within 0..=1");
        assert!(!neg_zero.r.is_sign_negative() && neg_zero.r == 0.0);
        assert_eq!(neg_zero.b, 1.0);
        assert_eq!(parse_xdg_accent_rgb(1.0, 1.0, 1.0), Some(Color::WHITE));

        // Single sRGB decode (GNOME default blue #3584e4).
        let r = f64::from(0x35u8) / 255.0;
        let g = f64::from(0x84u8) / 255.0;
        let b = f64::from(0xe4u8) / 255.0;
        let gnome_blue = parse_xdg_accent_rgb(r, g, b).expect("valid sRGB triple");
        assert_eq!(gnome_blue.hex(), "#3584e4ff");
        assert!(gnome_blue.g < g as f32);

        // Out-of-range, NaN, and infinity rejected in every channel slot.
        for bad in [-1.0, -0.0001, 1.0001, 2.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(parse_xdg_accent_rgb(bad, 0.5, 0.5), None, "r={bad:?} must be rejected");
            assert_eq!(parse_xdg_accent_rgb(0.5, bad, 0.5), None, "g={bad:?} must be rejected");
            assert_eq!(parse_xdg_accent_rgb(0.5, 0.5, bad), None, "b={bad:?} must be rejected");
        }
    }

    #[test]
    fn portal_accent_slot_tracks_changes_and_ignores_invalid_updates() {
        let slot = PortalAccent::new();
        assert_eq!(slot.get(), None);

        // Invalid initial values leave the slot unanswered (caller falls back to DEFAULT).
        assert!(!slot.record_rgb(-1.0, -1.0, -1.0));
        assert!(!slot.record_rgb(f64::NAN, 0.5, 0.5));
        assert!(!slot.record_rgb(0.5, 1.5, 0.5));
        assert_eq!(slot.get(), None);

        // First valid value populates slot and signals redraw; duplicate is a no-op.
        assert!(slot.record_rgb(0.0, 0.5, 1.0));
        let stored = slot.get().expect("valid accent stored");
        assert_eq!(stored.accent(false), stored.accent(true));
        assert!((stored.focus(false).a - 0.5).abs() < 1e-6);
        assert!((stored.selection(false).a - 0.3).abs() < 1e-6);
        assert!(!slot.record_rgb(0.0, 0.5, 1.0));

        // Subsequent invalid/NaN readings do not clobber the cached valid accent.
        assert!(!slot.record_rgb(f64::NAN, 0.0, 0.0));
        assert!(!slot.record_rgb(1.2, 0.0, 0.0));
        assert_eq!(slot.get(), Some(stored));

        // A new valid colour updates and signals redraw.
        assert!(slot.record_rgb(1.0, 0.25, 0.0));
        assert_ne!(slot.get(), Some(stored));
    }

    #[test]
    fn android_argb_conversion_and_selection_override() {
        // Signed Kotlin Int (`0xFF1A73E8.toInt()`) cast to `u32` preserves alpha & RGB.
        let kotlin_blue: i32 = 0xff1a_73e8_u32 as i32;
        assert_eq!(kotlin_blue as u32, 0xff1a_73e8);
        assert_eq!(color_from_argb(kotlin_blue as u32).hex(), "#1a73e8ff");
        assert_eq!(color_from_argb(0x0000_0000), Color::TRANSPARENT);
        assert_eq!(color_from_argb(0xffff_ffff), Color::WHITE);

        // Translucent selection highlight keeps straight linear alpha.
        let sel = color_from_argb(0x661a_73e8);
        assert_eq!(sel.hex(), "#1a73e866");
        assert!((sel.a - f32::from(0x66u8) / 255.0).abs() < 1e-6);

        // Missing accent and selection fall back to SystemAccent::DEFAULT.
        assert_eq!(android_accent_from_argb(None, None), SystemAccent::DEFAULT);

        // Accent alone derives 50% focus and 30% selection tint.
        let accent_only = android_accent_from_argb(Some(0xff1a_73e8), None);
        assert_eq!(accent_only.accent(false).hex(), "#1a73e8ff");
        assert_eq!(accent_only.accent(true).hex(), "#1a73e8ff");
        assert!((accent_only.focus(false).a - 0.5).abs() < 1e-6);
        assert!((accent_only.selection(false).a - 0.3).abs() < 1e-6);

        // Explicit `textColorHighlight` overrides selection without changing accent or focus.
        let with_sel = android_accent_from_argb(Some(0xff1a_73e8), Some(0x66ff_5500));
        assert_eq!(with_sel.accent(false).hex(), "#1a73e8ff");
        assert_eq!(with_sel.selection(false).hex(), "#ff550066");
        assert_eq!(with_sel.selection(true).hex(), "#ff550066");

        // Selection alone keeps DEFAULT accent while overriding selection.
        let sel_only = android_accent_from_argb(None, Some(0x8022_aa44));
        assert_eq!(sel_only.accent(false), SystemAccent::DEFAULT.accent(false));
        assert_eq!(sel_only.selection(true).hex(), "#22aa4480");
    }

    #[test]
    fn windows_colorref_decodes_bgr_and_sets_selection() {
        // COLORREF is 0x00BBGGRR: #0078D7 -> 0x00_D7_78_00. High byte is ignored.
        assert_eq!(color_from_colorref(0x00d7_7800).hex(), "#0078d7ff");
        assert_eq!(color_from_colorref(0xffd7_7800).hex(), "#0078d7ff");
        assert_eq!(color_from_colorref(0x00ff_ffff), Color::WHITE);
        assert_eq!(color_from_colorref(0x0000_0000), Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 });

        let a = try_windows_accent_from_rgba8_with_selection(
            Some([0x00, 0x5f, 0xb8, 0xff]),
            Some([0x60, 0xcd, 0xff, 0xff]),
            Some(0x00d7_7800),
        )
        .expect("complete Windows accent + highlight");
        assert_eq!(a.accent(false).hex(), "#005fb8ff");
        assert_eq!(a.accent(true).hex(), "#60cdffff");
        assert_eq!(a.selection(false).hex(), "#0078d7ff");
        assert_eq!(a.selection(true).hex(), "#0078d7ff");
    }

    #[test]
    fn env_defaults_selection_color_memo_invalidation_and_core_sizes() {
        assert_eq!(std::mem::size_of::<El>(), 192);
        assert!(std::mem::size_of::<crate::Tx>() <= 400);

        let default_env = Env::default();
        assert!(default_env.system_dark);
        assert_eq!(default_env.scale, 1.0);

        let seen_sel = Rc::new(Cell::new(Color::TRANSPARENT));
        let seen_rt = Rc::new(Cell::new(true));
        let memo_runs = Rc::new(Cell::new(0u32));
        type SelProbe = (Rc<Cell<Color>>, Rc<Cell<bool>>, Rc<Cell<u32>>);
        let mut rt = Runtime::new(
            (seen_sel.clone(), seen_rt.clone(), memo_runs.clone()),
            |s: &SelProbe, cx: &mut Cx<SelProbe>| -> El {
                s.0.set(cx.selection_color());
                s.1.set(cx.system_reduced_transparency());
                let mc = s.2.clone();
                el().child(memo("sel-color", 0u8, move || {
                    mc.set(mc.get() + 1);
                    el().size(10.0, 10.0)
                }))
            },
            (100.0, 40.0),
            default_env,
        );
        rt.frame(0.0);
        assert_eq!(seen_sel.get(), SystemAccent::DEFAULT.selection(true));
        assert!(!seen_rt.get());
        assert_eq!(memo_runs.get(), 1);

        // Changing ONLY `selection` rebuilds the view and invalidates memos.
        let light_sel = color_from_srgb_rgba8(0xb3, 0xd7, 0xff, 0xff);
        let dark_sel = color_from_srgb_rgba8(0x3f, 0x63, 0x8b, 0xff);
        rt.set_system_accent(SystemAccent::DEFAULT.with_selection(light_sel, dark_sel));
        rt.frame(0.1);
        assert_eq!(seen_sel.get().hex(), "#3f638bff");
        assert_eq!(memo_runs.get(), 2);

        rt.set_system_dark(false);
        rt.frame(0.2);
        assert_eq!(seen_sel.get().hex(), "#b3d7ffff");
        assert_eq!(memo_runs.get(), 3);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_ui_settings_reads_valid_accent_on_calling_and_worker_thread() {
        let check = |a: SystemAccent| {
            for dark in [false, true] {
                let c = a.accent(dark);
                for ch in [c.r, c.g, c.b, c.a] {
                    assert!(ch.is_finite() && (0.0..=1.0).contains(&ch), "invalid channel {ch} in {c:?}");
                }
                let f = a.focus(dark);
                assert!((f.a - c.a * 0.5).abs() < 1e-6);
                let s = a.selection(dark);
                for ch in [s.r, s.g, s.b, s.a] {
                    assert!(ch.is_finite() && (0.0..=1.0).contains(&ch), "invalid selection channel {ch} in {s:?}");
                }
            }
        };
        let direct = win::read();
        if let Some(a) = direct {
            check(a);
        }
        let worker = std::thread::spawn(win::read).join().expect("worker thread panicked");
        if let Some(a) = worker {
            check(a);
        }
        assert_eq!(direct, worker);
    }
}
