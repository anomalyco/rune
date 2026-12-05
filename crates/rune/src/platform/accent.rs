//! The user's accent colour and keyboard focus ring colour. macOS reads `controlAccentColor` and
//! `keyboardFocusIndicatorColor` and follows `NSSystemColorsDidChangeNotification`; Windows reads
//! `Windows.UI.ViewManagement.UISettings::GetColorValue` (`AccentDark1` light, `AccentLight2`
//! dark) and follows `WM_SETTINGCHANGE` (`"ImmersiveColorSet"`) and `ColorValuesChanged`; iOS
//! reads the active view's UIKit `tintColor`; other platforms and headless runs use macOS's default
//! blue.

use crate::Color;

/// The user's accent colour and the colour of keyboard focus rings, each for a light and a dark
/// appearance. Read it with [`system_accent`], or in a view with [`Cx::accent`](crate::Cx::accent)
/// and [`Cx::focus_color`](crate::Cx::focus_color), which pick the window's appearance and re-run
/// the view when the user picks another accent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SystemAccent {
    accent: [Color; 2],
    focus: [Color; 2],
}

impl SystemAccent {
    /// macOS's default blue (`#007AFF` light, `#0A84FF` dark) and its focus ring at 50%: what
    /// platforms without an accent setting, and headless runs, report.
    pub const DEFAULT: SystemAccent = SystemAccent::new(
        Color { r: 0.0, g: 0.194_618, b: 1.0, a: 1.0 },
        Color { r: 0.003_035, g: 0.230_74, b: 1.0, a: 1.0 },
    );

    /// An accent in light and dark, with focus rings in the same colour at 50%, as AppKit draws
    /// them. For tests: `Runtime::set_system_accent(SystemAccent::new(..))`.
    pub const fn new(light: Color, dark: Color) -> SystemAccent {
        SystemAccent { accent: [light, dark], focus: [half(light), half(dark)] }
    }

    /// The same accent with focus rings in these colours.
    pub const fn with_focus(self, light: Color, dark: Color) -> SystemAccent {
        SystemAccent { focus: [light, dark], ..self }
    }

    /// The accent colour for a dark or light appearance.
    pub fn accent(&self, dark: bool) -> Color {
        self.accent[dark as usize]
    }

    /// The keyboard focus ring colour for a dark or light appearance.
    ///
    /// macOS reads `NSColor.keyboardFocusIndicatorColor`; Windows, iOS, other platforms and
    /// headless runs report [`Self::accent`] at 50% alpha (as constructed by
    /// [`SystemAccent::new`]). Apps that want WinUI's primary-text focus stroke can pass an
    /// explicit focus-ring colour on their elements.
    pub fn focus(&self, dark: bool) -> Color {
        self.focus[dark as usize]
    }
}

const fn half(c: Color) -> Color {
    Color { r: c.r, g: c.g, b: c.b, a: c.a * 0.5 }
}

impl Default for SystemAccent {
    fn default() -> Self { SystemAccent::DEFAULT }
}

/// The user's accent and focus ring colours.
///
/// - **macOS:** the accent picked in System Settings (`NSColor.controlAccentColor` and
///   `keyboardFocusIndicatorColor`), read on the main thread and kept up to date while a window is
///   open.
/// - **Windows:** the accent picked in Settings › Personalization › Colors, read through
///   `Windows.UI.ViewManagement.UISettings::GetColorValue` with WinUI's contrast mapping
///   (`UIColorType::AccentDark1` for light, `UIColorType::AccentLight2` for dark) and refreshed on
///   `WM_SETTINGCHANGE` (`"ImmersiveColorSet"`) and `UISettings.ColorValuesChanged`.
///   [`SystemAccent::focus`] is the accent at 50% alpha, matching [`SystemAccent::new`]. Falls back
///   to [`SystemAccent::DEFAULT`] when `UISettings` is unavailable.
/// - **iOS:** the active view's UIKit `tintColor` resolved for light and dark appearances, with
///   [`SystemAccent::focus`] at 50% alpha.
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
    #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "windows")))]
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

/// Converts an sRGB 8-bit RGBA tuple (`windows::UI::Color` channels) into a linear sRGB Rune
/// [`Color`] with straight alpha, decoding each RGB channel once through `srgb_decode`.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn color_from_srgb_rgba8(r: u8, g: u8, b: u8, a: u8) -> Color {
    let decode = |v: u8| crate::color::srgb_decode(f32::from(v) / 255.0);
    Color {
        r: decode(r),
        g: decode(g),
        b: decode(b),
        a: f32::from(a) / 255.0,
    }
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

    use super::{AccentCache, SystemAccent, try_windows_accent_from_rgba8};

    static CACHE: AccentCache = AccentCache::new();
    static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());
    static WATCH_STARTED: OnceLock<()> = OnceLock::new();
    /// Keeps the WinRT `UISettings` instance alive for the lifetime of the process so its
    /// `ColorValuesChanged` subscription stays registered.
    static UI_SETTINGS: OnceLock<windows::UI::ViewManagement::UISettings> = OnceLock::new();

    fn read_from(settings: &windows::UI::ViewManagement::UISettings) -> Option<SystemAccent> {
        use windows::UI::ViewManagement::UIColorType;
        let light = settings.GetColorValue(UIColorType::AccentDark1).ok()?;
        let dark = settings.GetColorValue(UIColorType::AccentLight2).ok()?;
        try_windows_accent_from_rgba8(
            Some([light.R, light.G, light.B, light.A]),
            Some([dark.R, dark.G, dark.B, dark.A]),
        )
    }

    pub(super) fn read() -> Option<SystemAccent> {
        // `windows-core` automatically initializes the implicit process MTA (`CoIncrementMTAUsage`)
        // when `RoGetActivationFactory` reports `CO_E_NOTINITIALIZED`.
        let settings = windows::UI::ViewManagement::UISettings::new().ok()?;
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

        let Ok(settings) = UISettings::new() else { return };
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
        let ([Some(light), Some(dark)], focus) = (resolve(sel!(controlAccentColor)), resolve(sel!(keyboardFocusIndicatorColor)))
        else { return SystemAccent::DEFAULT };
        let accent = SystemAccent::new(light, dark);
        match focus {
            [Some(light), Some(dark)] => accent.with_focus(light, dark),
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
