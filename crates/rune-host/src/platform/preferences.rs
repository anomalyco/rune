//! Native accessibility and appearance preferences, sampled when a host is created or focused
//! (appearance also on each redraw, which a change asks for).
//! Headless runtimes use their explicit Env instead.

#![allow(unsafe_code)]

#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
mod android;
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub mod linux_fallback;
mod transparency;
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
mod windows_dark;
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", not(feature = "dbus"))))]
#[doc(hidden)] pub mod cached_pref;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub mod test_overrides;

#[cfg(target_os = "linux")]
#[doc(hidden)] pub use linux_fallback::read_kdeglobals;
#[cfg(target_os = "linux")]
#[doc(hidden)] pub use linux_fallback::{
    is_kde_desktop, read_double_click_fallback, read_increased_contrast_fallback,
    read_reduced_motion_fallback, with_gsettings,
};
#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub use linux_fallback::{follow_fallback, redraw_fallback_windows};
#[cfg(any(test, feature = "test-hooks"))]
use linux_fallback::{parse_kdeglobals_double_click_ms, parse_kdeglobals_reduced_motion, resolve_double_click_fallback};

#[doc(hidden)] pub use transparency::reduced_transparency_preset;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use windows_dark::{follow as follow_windows_dark, on_setting_change as on_windows_setting_change};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use windows_dark::{WindowsSystemDarkCache, apps_use_light_theme_is_dark};
#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub use android::{
    android_animator_scale_is_reduced, android_contrast_is_increased, read_android_screen_reader,
    set_android_increased_contrast, set_android_reduced_motion, set_android_screen_reader,
};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use android::{
    ANDROID_CONTRAST_THRESHOLD, read_android_increased_contrast, read_android_reduced_motion,
};
#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub use transparency::android_cross_window_blur_is_reduced;
#[cfg(target_os = "android")]
#[doc(hidden)] pub use transparency::set_android_reduced_transparency;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use transparency::windows_enable_transparency_is_reduced;
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", not(feature = "dbus"))))]
#[doc(hidden)] pub use cached_pref::CachedPref;
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", not(feature = "dbus"))))]
use cached_pref::{CachedDoubleClick, CachedReducedMotion};

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
static LEAVE_TO_APP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tells Rune to leave desktop appearance and accessibility preferences to the app instead of
/// reading them from the desktop environment. Call once at startup, before `App::run` or the
/// first window or overlay.
///
/// On Linux without `dbus`, Rune spawns no preference-reader threads and never loads
/// `libgio-2.0.so.0` (GSettings); `dark()` stays unknown (`None`), `Cx::system_reduced_motion()`
/// and `Cx::system_increased_contrast()` stay `false`, `Cx::system_text_scale()` stays `1.0`,
/// the double-click interval stays `0.5` s, caret blink stays `0.5` s on / `0.5` s off, and `system_scroll_bars()` stays `ScrollBars::WhenScrolling`.
///
/// On Linux with `dbus`, this also skips starting the XDG Settings portal worker at launch (no
/// D-Bus session connection and no GSettings fallback); the worker starts lazily only if the app
/// explicitly calls [`desktop_setting`](crate::desktop_setting), and then only reads and forwards
/// those app-watched keys without reading Rune's own preference keys or running fallbacks.
///
/// Per-view overrides such as [`Cx::reduced_motion`](crate::Cx::reduced_motion) continue to work
/// as usual. On non-Linux platforms this is a safe no-op.
pub fn leave_preferences_to_app() {
    #[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
    LEAVE_TO_APP.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub use rune_core::runtime_pods::caret_blink::{CaretBlinkRate, set_caret_blink_rate, set_caret_blink_timeout};

/// Whether the app called [`leave_preferences_to_app`] (or set the thread-local test override).
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn left_to_app() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::left_to_app() {
        return v;
    }
    LEAVE_TO_APP.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the OS's natural scrolling setting is enabled, or `None` where the platform does not
/// expose it. On macOS, reads `com.apple.swipescrolldirection` from
/// `NSUserDefaults.standardUserDefaults` (defaulting to `Some(true)` when unset, matching macOS's
/// default since OS X 10.7).
#[doc(hidden)] pub fn natural_scrolling() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let defaults = rune_objc::foundation::NSUserDefaults::standard_user_defaults();
        let key = rune_objc::NSString::from_str("com.apple.swipescrolldirection");
        if defaults.object_for_key(&key).is_some() {
            Some(defaults.bool_for_key(&key))
        } else {
            Some(true)
        }
    }
    #[cfg(not(target_os = "macos"))]
    { None }
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn reduced_motion() -> bool {
    rune_objc::app_kit::NSWorkspace::shared_workspace().accessibility_display_should_reduce_motion()
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn reduced_motion() -> bool {
    use rune_win32::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION};
    let mut animations: i32 = 1;
    // SAFETY: this SPI writes one BOOL to a valid, aligned local variable.
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut animations as *mut i32).cast(), 0) != 0 && animations == 0 }
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub fn reduced_motion() -> bool {
    crate::platform::portal_appearance::reduced_motion()
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static CACHED_REDUCED_MOTION: CachedReducedMotion = CachedReducedMotion::new();

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static CACHED_DOUBLE_CLICK: CachedDoubleClick = CachedDoubleClick::new();

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static CACHED_INCREASED_CONTRAST: CachedPref<bool> = CachedPref::new(false);

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static CACHED_DARK: CachedPref<Option<bool>> = CachedPref::new(None);

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn reduced_motion() -> bool {
    CACHED_REDUCED_MOTION.get_or_init_notifying(read_reduced_motion_fallback, redraw_fallback_windows)
}

/// Default double-click interval (milliseconds) when the desktop reports none.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub const DEFAULT_DOUBLE_CLICK_MS: u32 = 500;
#[cfg(any(
    test, feature = "test-hooks",
    not(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", not(feature = "dbus"))
    ))
))]
#[doc(hidden)] pub use rune_core::system_prefs::DEFAULT_DOUBLE_CLICK_SECS;
#[doc(hidden)] pub use rune_core::system_prefs::sanitize_double_click_interval;
/// Bounds for a Linux desktop's reported double-click interval (milliseconds).
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub const MIN_DOUBLE_CLICK_MS: u32 = 50;
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub const MAX_DOUBLE_CLICK_MS: u32 = 5000;

/// Clamps a positive millisecond double-click interval to `MIN_DOUBLE_CLICK_MS..=MAX_DOUBLE_CLICK_MS`,
/// returning `None` for zero.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn clamp_double_click_ms(ms: u32) -> Option<u32> {
    (ms > 0).then(|| ms.clamp(MIN_DOUBLE_CLICK_MS, MAX_DOUBLE_CLICK_MS))
}

/// The macOS configured double-click interval in seconds (`NSEvent.doubleClickInterval`),
/// falling back to `0.5` s if non-finite or outside `0.05..=5.0` s.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn double_click_interval() -> f64 {
    sanitize_double_click_interval(crate::window::chrome::mac::double_click_interval())
}

/// The Windows configured double-click interval in seconds (`GetDoubleClickTime`), falling back
/// to `0.5` s if zero or outside `0.05..=5.0` s.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn double_click_interval() -> f64 {
    // SAFETY: `GetDoubleClickTime` takes no arguments and reads the system setting.
    let ms = unsafe { rune_win32::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() };
    sanitize_double_click_interval(f64::from(ms) / 1000.0)
}

/// The Linux desktop's configured double-click interval in seconds: from the XDG Settings portal
/// (`org.gnome.desktop.peripherals.mouse` `double-click`), falling back off the UI thread to
/// `kdeglobals` or GSettings, or `0.5` s when none answers.
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub fn double_click_interval() -> f64 {
    crate::platform::portal_appearance::double_click_interval()
        .map_or(DEFAULT_DOUBLE_CLICK_SECS, sanitize_double_click_interval)
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn double_click_interval() -> f64 {
    sanitize_double_click_interval(
        CACHED_DOUBLE_CLICK.get_or_init_notifying(read_double_click_fallback, redraw_fallback_windows),
    )
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn double_click_interval() -> f64 {
    DEFAULT_DOUBLE_CLICK_SECS
}

#[cfg(target_os = "ios")]
#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    fn UIAccessibilityIsReduceMotionEnabled() -> rune_objc::BOOL;
    fn UIAccessibilityDarkerSystemColorsEnabled() -> rune_objc::BOOL;
    fn UIAccessibilityIsReduceTransparencyEnabled() -> rune_objc::BOOL;
    fn UIAccessibilityIsBoldTextEnabled() -> rune_objc::BOOL;
    fn UIAccessibilityButtonShapesEnabled() -> rune_objc::BOOL;
    fn UIAccessibilityShouldDifferentiateWithoutColor() -> rune_objc::BOOL;
    fn UIAccessibilityIsInvertColorsEnabled() -> rune_objc::BOOL;
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn reduced_motion() -> bool {
    // SAFETY: `UIAccessibilityIsReduceMotionEnabled` is a standard UIKit C function taking no arguments.
    unsafe { rune_objc::from_objc_bool(UIAccessibilityIsReduceMotionEnabled()) }
}

#[cfg(target_os = "android")]
#[doc(hidden)] pub fn reduced_motion() -> bool {
    android::read_android_reduced_motion()
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn reduced_motion() -> bool { false }

/// `RUNE_INCREASE_CONTRAST=1`: [`increased_contrast_with`] on, for captures and checks.
#[doc(hidden)] pub fn increased_contrast_preset() -> bool {
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("RUNE_INCREASE_CONTRAST").is_some_and(|v| v == "1"))
    }
    #[cfg(any(test, feature = "test-hooks"))]
    {
        std::env::var_os("RUNE_INCREASE_CONTRAST").is_some_and(|v| v == "1")
    }
}

/// Whether the system asks apps for more contrast: macOS/iOS Increase Contrast (Accessibility >
/// Display), a Windows contrast theme, Linux's XDG desktop portal `org.freedesktop.appearance`
/// `contrast` setting (falling back to GNOME's `high-contrast` GSettings key when the portal
/// does not answer), or Android's `high_text_contrast_enabled` / API 34+ `UiModeManager.getContrast()`.
/// `RUNE_INCREASE_CONTRAST=1` reports it on, for captures and checks, without turning it on for
/// the whole machine. Read as [`reduced_motion`] is, on macOS/iOS again when display options
/// change (`a11y/macos.rs`, `ios/view/lifecycle.rs`), on Android when settings or configuration
/// change (`RuneView.kt`), and on Linux portal redraws.
///
/// Reuses an already-sampled `contrast().is_some()` on Windows so callers that read both avoid
/// querying `SPI_GETHIGHCONTRAST` twice and always see a consistent pair.
#[doc(hidden)] pub fn increased_contrast_with(
    #[cfg_attr(target_os = "android", allow(unused_variables))] has_contrast: bool,
) -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::increased_contrast() { return v; }
    if increased_contrast_preset() { return true; }
    #[cfg(target_os = "macos")]
    {
        let _ = has_contrast;
        rune_objc::app_kit::NSWorkspace::shared_workspace().accessibility_display_should_increase_contrast()
    }
    #[cfg(target_os = "windows")]
    { has_contrast }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    {
        let _ = has_contrast;
        crate::platform::portal_appearance::increased_contrast()
    }
    #[cfg(all(target_os = "linux", not(feature = "dbus")))]
    {
        let _ = has_contrast;
        CACHED_INCREASED_CONTRAST.get_or_init_with(
            "rune-increased-contrast",
            CachedPref::<bool>::FIRST_ANSWER,
            read_increased_contrast_fallback,
            redraw_fallback_windows,
        )
    }
    #[cfg(target_os = "ios")]
    {
        let _ = has_contrast;
        // SAFETY: `UIAccessibilityDarkerSystemColorsEnabled` is a standard UIKit C function taking no arguments.
        unsafe { rune_objc::from_objc_bool(UIAccessibilityDarkerSystemColorsEnabled()) }
    }
    #[cfg(target_os = "android")]
    {
        android::read_android_increased_contrast()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux", target_os = "ios", target_os = "android")))]
    {
        let _ = has_contrast;
        false
    }
}

/// Whether the system asks apps to reduce transparency: macOS/iOS Reduce Transparency
/// (Accessibility > Display), Windows' Transparency effects turned off, Linux's XDG Settings
/// portal `org.freedesktop.appearance` `reduced-transparency`, or Android's
/// `WindowManager.isCrossWindowBlurEnabled` (API 31+). `RUNE_REDUCE_TRANSPARENCY=1` reports it on,
/// for captures and checks.
#[doc(hidden)] pub fn reduced_transparency() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::reduced_transparency() { return v; }
    if reduced_transparency_preset() { return true; }
    #[cfg(target_os = "macos")]
    {
        rune_objc::app_kit::NSWorkspace::shared_workspace().accessibility_display_should_reduce_transparency()
    }
    #[cfg(target_os = "windows")]
    { transparency::read_windows() }
    #[cfg(target_os = "ios")]
    {
        // SAFETY: `UIAccessibilityIsReduceTransparencyEnabled` is a standard UIKit C function taking no arguments.
        unsafe { rune_objc::from_objc_bool(UIAccessibilityIsReduceTransparencyEnabled()) }
    }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    { crate::platform::portal_appearance::reduced_transparency() }
    #[cfg(all(target_os = "linux", not(feature = "dbus")))]
    { false }
    #[cfg(target_os = "android")]
    { transparency::read_android() }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "ios", target_os = "linux", target_os = "android")))]
    { false }
}

/// Whether the system requests Bold Text (iOS Settings > Accessibility > Display & Text Size >
/// Bold Text, `UIAccessibilityIsBoldTextEnabled`). Returns `false` on platforms without this setting.
#[doc(hidden)] pub fn bold_text() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::bold_text() { return v; }
    #[cfg(target_os = "ios")]
    {
        // SAFETY: `UIAccessibilityIsBoldTextEnabled` is a standard UIKit C function taking no arguments.
        unsafe { rune_objc::from_objc_bool(UIAccessibilityIsBoldTextEnabled()) }
    }
    #[cfg(not(target_os = "ios"))]
    { false }
}

/// Whether the system requests Button Shapes (iOS `UIAccessibilityButtonShapesEnabled`, macOS
/// `NSWorkspace.accessibilityDisplayShouldShowButtonShapes` when exposed by AppKit). Returns
/// `false` on platforms without this setting.
#[doc(hidden)] pub fn button_shapes() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::button_shapes() { return v; }
    #[cfg(target_os = "ios")]
    {
        // SAFETY: `UIAccessibilityButtonShapesEnabled` is a standard UIKit C function (iOS 14+).
        unsafe { rune_objc::from_objc_bool(UIAccessibilityButtonShapesEnabled()) }
    }
    #[cfg(target_os = "macos")]
    {
        let ws = rune_objc::app_kit::NSWorkspace::shared_workspace();
        // SAFETY: `NSWorkspace` is a live AppKit singleton; guard with `respondsToSelector:` so
        // macOS versions without `accessibilityDisplayShouldShowButtonShapes` safely return false.
        unsafe {
            let responds: rune_objc::BOOL = rune_objc::msg_send![
                &*ws,
                respondsToSelector: rune_objc::sel!(accessibilityDisplayShouldShowButtonShapes)
            ];
            if rune_objc::from_objc_bool(responds) {
                let enabled: rune_objc::BOOL = rune_objc::msg_send![
                    &*ws,
                    accessibilityDisplayShouldShowButtonShapes
                ];
                rune_objc::from_objc_bool(enabled)
            } else {
                false
            }
        }
    }
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    { false }
}

/// Whether the system asks apps to Differentiate Without Color (iOS
/// `UIAccessibilityShouldDifferentiateWithoutColor`, macOS
/// `NSWorkspace.accessibilityDisplayShouldDifferentiateWithoutColor`). Returns `false` elsewhere.
#[doc(hidden)] pub fn differentiate_without_color() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::differentiate_without_color() { return v; }
    #[cfg(target_os = "ios")]
    {
        // SAFETY: `UIAccessibilityShouldDifferentiateWithoutColor` is a standard UIKit C function (iOS 13+).
        unsafe { rune_objc::from_objc_bool(UIAccessibilityShouldDifferentiateWithoutColor()) }
    }
    #[cfg(target_os = "macos")]
    {
        let ws = rune_objc::app_kit::NSWorkspace::shared_workspace();
        // SAFETY: `NSWorkspace` is a live AppKit singleton; `accessibilityDisplayShouldDifferentiateWithoutColor` returns `BOOL`.
        let enabled: rune_objc::BOOL = unsafe {
            rune_objc::msg_send![&*ws, accessibilityDisplayShouldDifferentiateWithoutColor]
        };
        rune_objc::from_objc_bool(enabled)
    }
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    { false }
}

/// Whether system Invert Colors / Smart Invert is active (iOS `UIAccessibilityIsInvertColorsEnabled`,
/// macOS `NSWorkspace.accessibilityDisplayShouldInvertColors`). Returns `false` elsewhere.
#[doc(hidden)] pub fn invert_colors() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::invert_colors() { return v; }
    #[cfg(target_os = "ios")]
    {
        // SAFETY: `UIAccessibilityIsInvertColorsEnabled` is a standard UIKit C function (iOS 4+).
        unsafe { rune_objc::from_objc_bool(UIAccessibilityIsInvertColorsEnabled()) }
    }
    #[cfg(target_os = "macos")]
    {
        let ws = rune_objc::app_kit::NSWorkspace::shared_workspace();
        // SAFETY: `NSWorkspace` is a live AppKit singleton; `accessibilityDisplayShouldInvertColors` returns `BOOL`.
        let enabled: rune_objc::BOOL = unsafe {
            rune_objc::msg_send![&*ws, accessibilityDisplayShouldInvertColors]
        };
        rune_objc::from_objc_bool(enabled)
    }
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    { false }
}

pub use rune_core::system_prefs::SystemContrast;

/// The system's contrast theme, when one is on (Windows: Settings > Accessibility > Contrast
/// themes). Read when a window or overlay opens and when Windows says its settings or colours changed.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn contrast() -> Option<SystemContrast> {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::contrast() { return v; }
    if let Some(preset) = contrast_preset() { return Some(preset); }
    use rune_win32::Win32::Graphics::Gdi::GetSysColor;
    use rune_win32::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use rune_win32::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};
    let mut hc = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, dwFlags: 0, lpszDefaultScheme: std::ptr::null_mut() };
    // SAFETY: SPI_GETHIGHCONTRAST fills a HIGHCONTRASTW whose size it is told.
    let read = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, (&mut hc as *mut HIGHCONTRASTW).cast(), 0) } != 0;
    if !read || hc.dwFlags & HCF_HIGHCONTRASTON == 0 { return None; }
    let sys = |index: i32| {
        // SAFETY: `GetSysColor` is a read-only Win32 query; callers pass standard `COLOR_*` indices.
        let c = unsafe { GetSysColor(index) };
        let d = |v: u32| crate::color::srgb_decode((v & 0xff) as f32 / 255.0);
        crate::Color { r: d(c), g: d(c >> 8), b: d(c >> 16), a: 1.0 }
    };
    // COLOR_WINDOW 5, WINDOWTEXT 8, HIGHLIGHT 13, HIGHLIGHTTEXT 14, BTNFACE 15, GRAYTEXT 17,
    // BTNTEXT 18, HOTLIGHT 26.
    Some(SystemContrast { window: sys(5), text: sys(8), highlight: sys(13), highlight_text: sys(14), disabled: sys(17), button: sys(15), button_text: sys(18), link: sys(26) })
}

#[cfg(not(target_os = "windows"))]
#[doc(hidden)] pub fn contrast() -> Option<SystemContrast> {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::contrast() { return v; }
    contrast_preset()
}

/// `RUNE_CONTRAST=aquatic|desert|dusk|night-sky`: Windows 11's contrast theme of that name, as
/// its system colours are, without turning it on for the whole machine: for captures and checks
/// of an app in each.
#[doc(hidden)] pub fn contrast_preset() -> Option<SystemContrast> {
    let name = rune_core::env::var("RUNE_CONTRAST")?;
    let [window, text, highlight, highlight_text, disabled, link] = match name.to_ascii_lowercase().as_str() {
        "aquatic" => ["#202020", "#ffffff", "#8ee3f0", "#263b50", "#a6a6a6", "#75e9fc"],
        "desert" => ["#fffaef", "#3d3d3d", "#903909", "#fff5e3", "#6d6d6d", "#1c5e75"],
        "dusk" => ["#2d3236", "#ffffff", "#a1bfde", "#212d3b", "#a6a6a6", "#70ebde"],
        "night-sky" | "nightsky" => ["#000000", "#ffffff", "#d6b4fd", "#2b2b2b", "#a6a6a6", "#8080ff"],
        _ => return None,
    }.map(|h| crate::color::hex(h).unwrap_or(crate::Color::BLACK));
    Some(SystemContrast { window, text, highlight, highlight_text, disabled, button: window, button_text: text, link })
}
/// The desktop's appearance as an app keeps it from one run to the next (`last_appearance`):
/// light or dark (None: the desktop says neither), and whether it asks for reduced motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    pub dark: Option<bool>,
    pub reduced_motion: bool,
}

/// Gives Rune the desktop's appearance as the app's last run saw it, before the first window:
/// `last` is what `keep` was last given (None on a first run). Linux asks the XDG desktop portal
/// for the appearance, over D-Bus, and a window's first frame can't wait for an answer that may
/// take a tenth of a second (a portal that is starting) without the window coming that much
/// later. With `last`, the first frame draws with it at once, and the portal's answer redraws
/// the windows only when it differs (the desktop's setting changed while the app was closed).
/// Without it, the first window waits for the portal as it did.
///
/// `keep` runs on a worker thread with each answer that isn't what it last had: save it where
/// the app keeps its launch state. Windows and macOS report their appearance without a wait, so
/// there this does nothing.
pub fn last_appearance(last: Option<Appearance>, keep: impl FnMut(Appearance) + Send + 'static) {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    crate::platform::portal_appearance::last(last, Box::new(keep));
    #[cfg(not(all(target_os = "linux", feature = "dbus")))]
    let _ = (last, keep);
}

/// The desktop's light or dark preference where winit reports none (Linux: the XDG desktop
/// portal's `color-scheme`, falling back off the UI thread to GSettings, GTK `settings.ini`,
/// or `kdeglobals`). None leaves the host's own default.
#[cfg(all(target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub fn dark() -> Option<bool> { crate::platform::portal_appearance::dark() }

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn dark() -> Option<bool> {
    CACHED_DARK.get_or_init_with(
        "rune-color-scheme",
        CachedPref::<Option<bool>>::FIRST_ANSWER,
        crate::platform::linux_color_scheme::read_color_scheme_fallback,
        redraw_fallback_windows,
    )
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn dark() -> Option<bool> { Some(crate::platform::macos::appearance::system_dark()) }
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn dark() -> Option<bool> { windows_dark::current() }
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows", target_arch = "wasm32")))]
#[doc(hidden)] pub fn dark() -> Option<bool> { None }

/// Re-samples the OS light/dark preference on macOS/Windows, or returns [`dark`].
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn reread_dark() -> Option<bool> {
    #[cfg(target_os = "macos")] { Some(crate::platform::macos::appearance::reread_system_dark()) }
    #[cfg(target_os = "windows")] { windows_dark::reread() }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))] { dark() }
}

/// Resolves Linux's dark preference from `--theme` and the sampled portal/fallback value.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn resolve_linux_dark(theme_arg: Option<&str>, desktop_dark: Option<bool>) -> bool {
    crate::window::resolve_window_dark(theme_arg, desktop_dark, None)
}
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn resolved_linux_dark(theme_arg: Option<&str>) -> bool { resolve_linux_dark(theme_arg, dark()) }

/// [`dark`] for platforms tracked independently of `Window::theme` (Linux, macOS, Windows).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn desktop_dark(window: &winit::window::Window) -> Option<bool> {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))] { let _ = window; dark() }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))] { dark().filter(|_| window.theme().is_none()) }
}

/// A new window's appearance: `--theme` when given, else the platform's OS theme ([`dark`] on
/// Linux, macOS, and Windows, decoupled from `ColorScheme` overrides; falling back to
/// `Window::theme` when unavailable), else dark.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn window_dark(window: &std::sync::Arc<winit::window::Window>, theme: Option<&str>) -> bool {
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    crate::platform::portal_appearance::follow(window);
    #[cfg(all(target_os = "linux", not(feature = "dbus")))]
    follow_fallback(window);
    #[cfg(target_os = "macos")]
    crate::platform::macos::appearance::follow_system_dark(window);
    #[cfg(target_os = "windows")]
    windows_dark::follow(window);
    crate::platform::text_scale::follow(window);
    crate::platform::hour_cycle::follow(window);
    crate::platform::accent::follow(window);
    crate::platform::scroll_bars::follow(window);
    #[cfg(target_os = "linux")]
    { resolved_linux_dark(theme) }
    #[cfg(target_os = "macos")]
    { crate::window::resolve_window_dark(theme, Some(crate::platform::macos::appearance::reread_system_dark()), None) }
    #[cfg(target_os = "windows")]
    { crate::window::resolve_window_dark(theme, windows_dark::reread(), window.theme()) }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    { crate::window::resolve_window_dark(theme, desktop_dark(window), window.theme()) }
}

/// macOS "Keyboard navigation" (Full Keyboard Access): when off, Tab visits only text fields
/// and lists, as in AppKit. Windows and Linux always Tab through every control.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn full_keyboard_access() -> bool {
    if !rune_objc::foundation::NSThread::is_main_thread() {
        return false;
    }
    // SAFETY: verified main thread above; `NSApplication.sharedApplication` is a live AppKit
    // singleton and `isFullKeyboardAccessEnabled` returns `BOOL`.
    let enabled: rune_objc::BOOL = unsafe {
        let app = rune_objc::app_kit::NSApplication::shared_application();
        rune_objc::msg_send![&*app, isFullKeyboardAccessEnabled]
    };
    rune_objc::from_objc_bool(enabled)
}

#[cfg(not(target_os = "macos"))]
#[doc(hidden)] pub fn full_keyboard_access() -> bool { true }
