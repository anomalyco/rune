//! System text-size scale factor: Windows Settings > Accessibility > Text size
//! (`UISettings.TextScaleFactor` / `HKCU\Software\Microsoft\Accessibility\TextScaleFactor`),
//! iOS Dynamic Type (`UIFont` body text size / `UIApplication.preferredContentSizeCategory`),
//! macOS preferred body text size (`NSFont.preferredFontForTextStyle:options:` for
//! `NSFontTextStyleBody`, falling back to `NSFont.systemFontSize`, refreshed on
//! `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification`), Linux
//! `org.gnome.desktop.interface` `text-scaling-factor` (XDG Settings portal with off-UI-thread
//! GSettings fallback; suppressed to `1.0` on X11/XWayland whenever `Xft/DPI` or `Xft.dpi`
//! already folds `text-scaling-factor` into `winit`'s `window.scale_factor()`), and `1.0` on
//! headless runs.
//!
//! Headless captures and checks can override the scale with `RUNE_TEXT_SCALE=<factor>`.
//! Native windows and overlays sample `current()` on creation, focus and `WM_SETTINGCHANGE`,
//! and read `cached()` (an atomic load with no I/O) on redraws triggered by live OS changes.

#![allow(unsafe_code)]

#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
mod linux_display;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod win;

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub use linux_display::LinuxDisplayState;

#[doc(hidden)] pub use rune_core::runtime_pods::text_scale::{DEFAULT, MAX, MIN, sanitize};

/// Converts a double-precision scale factor (Linux portal/GSettings, WinRT `TextScaleFactor`)
/// into a sanitized `f32`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_os = "macos", target_os = "ios", target_arch = "wasm32")), allow(dead_code))]
#[doc(hidden)] pub fn from_f64(scale: f64) -> Option<f32> {
    (scale.is_finite() && scale > 0.0).then(|| (scale as f32).clamp(MIN, MAX))
}

/// Converts Windows' `HKCU\Software\Microsoft\Accessibility\TextScaleFactor` DWORD percentage
/// (e.g. `150` -> `1.5`, range `100..=225`) into a sanitized scale factor.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub fn from_windows_percent(percent: u32) -> Option<f32> {
    (percent > 0).then(|| percent as f32 / 100.0).and_then(sanitize)
}

/// Apple's default macOS body / system font size (`NSFont.systemFontSize`), in points.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub const MACOS_DEFAULT_BODY_PT: f64 = 13.0;

/// Converts a macOS body or system font point size into a sanitized scale factor relative to the
/// default 13 pt macOS body size (`MACOS_DEFAULT_BODY_PT`).
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub fn from_macos_body_points(points: f64) -> Option<f32> {
    from_f64(points / MACOS_DEFAULT_BODY_PT)
}

/// Resolves the macOS text-size scale factor from `NSFont.preferredFontForTextStyle:options:`
/// (`NSFontTextStyleBody`) when available and valid, falling back to `NSFont.systemFontSize` and
/// finally [`DEFAULT`] (`1.0`).
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub fn resolve_macos_scale(
    preferred_body_pt: Option<f64>,
    system_font_size_pt: Option<f64>,
) -> f32 {
    preferred_body_pt
        .and_then(from_macos_body_points)
        .or_else(|| system_font_size_pt.and_then(from_macos_body_points))
        .unwrap_or(DEFAULT)
}

/// Apple's default iOS Dynamic Type body font size (`UIContentSizeCategoryLarge`), in points.
#[cfg(any(test, feature = "test-hooks", target_os = "ios"))]
const IOS_DEFAULT_BODY_PT: f64 = 17.0;

/// Converts an iOS Dynamic Type body point size (from `UIFont.preferredFontForTextStyle:`)
/// into a scale factor relative to the default 17 pt `Large` body size.
#[cfg(any(test, feature = "test-hooks", target_os = "ios"))]
#[doc(hidden)] pub fn from_ios_body_points(points: f64) -> Option<f32> {
    from_f64(points / IOS_DEFAULT_BODY_PT)
}

/// Maps an iOS `UIContentSizeCategory` string (both raw `UICTContentSizeCategory*` values and
/// symbolic `UIContentSizeCategory*` names) to Apple's HIG body scale relative to 17 pt `Large`.
#[cfg(any(test, feature = "test-hooks", target_os = "ios"))]
#[doc(hidden)] pub fn from_ios_category(category: &str) -> Option<f32> {
    let pt: f64 = match category {
        "UICTContentSizeCategoryXS" | "UIContentSizeCategoryExtraSmall" => 14.0,
        "UICTContentSizeCategoryS" | "UIContentSizeCategorySmall" => 15.0,
        "UICTContentSizeCategoryM" | "UIContentSizeCategoryMedium" => 16.0,
        "UICTContentSizeCategoryL" | "UIContentSizeCategoryLarge" => 17.0,
        "UICTContentSizeCategoryXL" | "UIContentSizeCategoryExtraLarge" => 19.0,
        "UICTContentSizeCategoryXXL" | "UIContentSizeCategoryExtraExtraLarge" => 21.0,
        "UICTContentSizeCategoryXXXL" | "UIContentSizeCategoryExtraExtraExtraLarge" => 23.0,
        "UICTContentSizeCategoryAccessibilityM" | "UIContentSizeCategoryAccessibilityMedium" => 28.0,
        "UICTContentSizeCategoryAccessibilityL" | "UIContentSizeCategoryAccessibilityLarge" => 33.0,
        "UICTContentSizeCategoryAccessibilityXL" | "UIContentSizeCategoryAccessibilityExtraLarge" => 40.0,
        "UICTContentSizeCategoryAccessibilityXXL" | "UIContentSizeCategoryAccessibilityExtraExtraLarge" => 47.0,
        "UICTContentSizeCategoryAccessibilityXXXL" | "UIContentSizeCategoryAccessibilityExtraExtraExtraLarge" => 53.0,
        _ => return None,
    };
    from_ios_body_points(pt)
}

/// Parses a `RUNE_TEXT_SCALE` value (e.g. `"1.5"`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn parse_env(raw: &str) -> Option<f32> {
    raw.trim().parse::<f32>().ok().and_then(sanitize)
}

/// `RUNE_TEXT_SCALE=<factor>`: capture and check preset (e.g. `RUNE_TEXT_SCALE=1.5`), without
/// changing the machine's own text size.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn preset() -> Option<f32> {
    rune_core::env::var("RUNE_TEXT_SCALE").as_deref().and_then(parse_env)
}

/// Resolves the effective text-size scale factor with strict override precedence:
/// test override > `RUNE_TEXT_SCALE` preset > OS preference.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn resolve_with_overrides(
    test_override: Option<f32>,
    env_preset: Option<f32>,
    platform: impl FnOnce() -> f32,
) -> f32 {
    if let Some(v) = test_override { return v; }
    if let Some(p) = env_preset { return p; }
    platform()
}

/// Samples the system text-size scale factor freshly (on window creation, focus, or OS settings
/// broadcast). Honors test overrides and `RUNE_TEXT_SCALE` ahead of the OS.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn current() -> f32 {
    #[cfg(any(test, feature = "test-hooks"))]
    let override_scale = test_overrides::get();
    #[cfg(not(any(test, feature = "test-hooks")))]
    let override_scale = None;
    resolve_with_overrides(override_scale, preset(), platform_current)
}

/// Reads the cached system text-size scale factor without touching disk, registry, or D-Bus on
/// the UI thread (safe to call on every redraw).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn cached() -> f32 {
    #[cfg(any(test, feature = "test-hooks"))]
    let override_scale = test_overrides::get();
    #[cfg(not(any(test, feature = "test-hooks")))]
    let override_scale = None;
    resolve_with_overrides(override_scale, preset(), platform_cached)
}

/// Active Linux display backend for system text-scale resolution.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LinuxDisplay {
    /// Display backend not yet recorded (headless runs or before the event loop builds).
    Unknown,
    /// Native Wayland session (`wl_output` / `wp_fractional_scale_v1` reports display scale only).
    Wayland,
    /// X11 or XWayland session (`winit` derives `scale_factor` from XSETTINGS `Xft/DPI` /
    /// `RESOURCE_MANAGER` `Xft.dpi` unless overridden by `WINIT_X11_SCALE_FACTOR`).
    X11,
}

/// Whether `WINIT_X11_SCALE_FACTOR` bypasses `winit`'s `Xft/DPI` / `Xft.dpi` lookup.
/// Matches `vendor/winit/src/platform_impl/linux/x11/util/randr.rs`: any non-empty value
/// (`"randr"` or a numeric scale factor) overrides `get_xft_dpi()`.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn winit_x11_scale_override(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| !v.is_empty())
}

/// Resolves the effective Linux `Cx::system_text_scale()` from the active display backend,
/// optional `Xft/DPI` / `Xft.dpi` value reported by X11, whether `WINIT_X11_SCALE_FACTOR`
/// bypasses `Xft.dpi`, and the raw OS `text-scaling-factor` (portal / GSettings).
///
/// On X11 and XWayland, desktops such as GNOME multiply `text-scaling-factor` into `Xft/DPI` /
/// `Xft.dpi`, which `winit` divides by `96.0` for `window.scale_factor()`. Reporting the same
/// `text-scaling-factor` again via `Cx::system_text_scale()` would square text scaling
/// (`1.25 -> 1.5625`, `1.5 -> 2.25`). When `Xft.dpi` is active (positive finite DPI and not
/// bypassed by `WINIT_X11_SCALE_FACTOR`), return `1.0`. On Wayland—and on X11 without `Xft.dpi`
/// or with `WINIT_X11_SCALE_FACTOR` set—preserve the sanitized OS `text-scaling-factor`.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn resolve_linux_scale(
    display: LinuxDisplay,
    xft_dpi: Option<f64>,
    winit_scale_override: bool,
    os_scale: f32,
) -> f32 {
    let clean = sanitize(os_scale).unwrap_or(DEFAULT);
    let xft_scales_window = display == LinuxDisplay::X11
        && !winit_scale_override
        && xft_dpi.is_some_and(|dpi| dpi.is_finite() && dpi > 0.0);
    if xft_scales_window { DEFAULT } else { clean }
}

#[cfg(target_os = "linux")]
static LINUX_DISPLAY: LinuxDisplayState = LinuxDisplayState::new();

#[cfg(target_os = "linux")]
fn read_x11_xft_dpi() -> Option<f64> {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    { crate::platform::x11::query::xft_dpi(None) }
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    { None }
}

#[cfg(target_os = "linux")]
fn env_winit_x11_scale_override() -> bool {
    winit_x11_scale_override(rune_core::env::var("WINIT_X11_SCALE_FACTOR").as_deref())
}

/// Records the active Linux display backend once the winit event loop has been built and
/// samples X11 `Xft/DPI` / `Xft.dpi` when running on X11/XWayland.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn set_linux_display(wayland: bool) {
    LINUX_DISPLAY.set_display(
        wayland,
        crate::platform::preferences::left_to_app(),
        env_winit_x11_scale_override(),
        read_x11_xft_dpi,
    );
}

/// Re-samples X11 `Xft/DPI` / `Xft.dpi` after a live `ScaleFactorChanged` event on X11.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn refresh_x11_dpi() {
    if crate::platform::preferences::left_to_app() {
        return;
    }
    LINUX_DISPLAY.refresh_x11_dpi(env_winit_x11_scale_override(), read_x11_xft_dpi);
}

/// Registers `window` to redraw whenever the OS notifies a live text-size change.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn follow(window: &std::sync::Arc<winit::window::Window>) {
    #[cfg(target_os = "windows")]
    win::follow(window);
    #[cfg(target_os = "macos")]
    crate::platform::macos::text_scale::follow(window);
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let _ = window;
}

/// Registers an embedded host's `Waker` on iOS so `UIContentSizeCategoryDidChangeNotification`
/// wakes the host even without a winit window.
#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn follow_waker(waker: crate::Waker) {
    ios::follow_waker(waker);
}

#[cfg(target_os = "windows")]
fn platform_current() -> f32 { win::current() }

#[cfg(target_os = "windows")]
fn platform_cached() -> f32 { win::cached() }

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn raw_linux_text_scale() -> f32 { crate::platform::portal_appearance::text_scale() }

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
fn raw_linux_text_scale() -> f32 {
    CACHED_LINUX.get_or_init_notifying(read_linux_fallback, crate::platform::preferences::redraw_fallback_windows)
}

#[cfg(target_os = "linux")]
fn platform_current() -> f32 {
    LINUX_DISPLAY.resolve_current(
        crate::platform::preferences::left_to_app(),
        env_winit_x11_scale_override(),
        read_x11_xft_dpi,
        raw_linux_text_scale,
    )
}

#[cfg(target_os = "linux")]
fn platform_cached() -> f32 {
    LINUX_DISPLAY.resolve_cached(
        crate::platform::preferences::left_to_app(),
        raw_linux_text_scale,
    )
}

#[cfg(target_os = "macos")]
fn platform_current() -> f32 { crate::platform::macos::text_scale::current() }

#[cfg(target_os = "macos")]
fn platform_cached() -> f32 { crate::platform::macos::text_scale::cached() }

#[cfg(target_os = "ios")]
fn platform_current() -> f32 { ios::current() }

#[cfg(target_os = "ios")]
fn platform_cached() -> f32 { ios::cached() }

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_os = "ios")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn platform_current() -> f32 { DEFAULT }

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_os = "ios")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn platform_cached() -> f32 { DEFAULT }

// ── Windows ───────────────────────────────────────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn attach_windows_ui_settings(settings: &crate::platform::win32::win_com::ui_settings::UISettings) {
    win::attach_ui_settings(settings);
}

// ── Linux off-UI-thread fallback (when dbus is disabled or portal does not answer) ────────────────

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static CACHED_LINUX: CachedTextScale = CachedTextScale::new();

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn linux_fallback_late_changed() -> bool {
    CACHED_LINUX.late_changed()
}

/// One-shot off-UI-thread cache for the Linux fallback `text-scaling-factor` read when the
/// `dbus` feature is disabled.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", not(feature = "dbus"))))]
#[doc(hidden)] pub struct CachedTextScale(#[doc(hidden)] pub crate::platform::preferences::CachedPref<u32>);

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", not(feature = "dbus"))))]
impl CachedTextScale {
    #[doc(hidden)] pub const fn new() -> Self {
        Self(crate::platform::preferences::CachedPref::new(DEFAULT.to_bits()))
    }

    fn get_or_init_notifying(&'static self, read: fn() -> Option<f32>, on_late: fn()) -> f32 {
        let bits = self.0.get_or_init_with(
            "rune-text-scale",
            crate::platform::preferences::CachedPref::<u32>::FIRST_ANSWER,
            move || read().and_then(sanitize).unwrap_or(DEFAULT).to_bits(),
            on_late,
        );
        f32::from_bits(bits)
    }

    #[doc(hidden)] pub fn late_changed(&self) -> bool {
        self.0.late_changed()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn get_or_init(&'static self, read: fn() -> Option<f32>) -> f32 {
        self.get_or_init_notifying(read, || {})
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn get_or_init_with(
        &'static self,
        wait: std::time::Duration,
        read: impl FnOnce() -> Option<f32> + Send + 'static,
        on_late: impl FnOnce() + Send + 'static,
    ) -> f32 {
        let bits = self.0.get_or_init_with(
            "rune-text-scale",
            wait,
            move || read().and_then(sanitize).unwrap_or(DEFAULT).to_bits(),
            on_late,
        );
        f32::from_bits(bits)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wait_ready(&self) {
        self.0.wait_ready();
    }
}

/// Fallback `text-scaling-factor` read for Linux desktops whose Settings portal does not answer
/// `org.gnome.desktop.interface` `text-scaling-factor`, or builds without the `dbus` feature.
/// Called at most once per process, on a background worker thread.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn read_linux_fallback() -> Option<f32> {
    if crate::platform::preferences::left_to_app() {
        return None;
    }
    // SAFETY: `gnome_text_scaling_factor` dynamically resolves GIO symbols, checks every pointer
    // for null, and releases each GLib object before returning.
    unsafe { gnome_text_scaling_factor() }
}

#[cfg(target_os = "linux")]
unsafe fn gnome_text_scaling_factor() -> Option<f32> {
    use std::ffi::{c_char, c_void};
    // SAFETY: `g_settings_get_double` matches GIO's C ABI and `settings` is valid for the closure.
    unsafe {
        crate::platform::preferences::with_gsettings(
            c"org.gnome.desktop.interface",
            c"text-scaling-factor",
            |gio, settings, key| {
                let get = gio
                    .get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> f64>(c"g_settings_get_double")
                    .ok()?;
                from_f64(get(settings, key))
            },
        )
    }
}

// ── Test overrides ────────────────────────────────────────────────────────────────────────────────

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub mod test_overrides {
    use std::cell::Cell;

    rune_core::tls::thread_local! {
        static SCALE: Cell<Option<f32>> = const { Cell::new(None) };
    }

    #[doc(hidden)] pub fn get() -> Option<f32> { SCALE.with(Cell::get) }

    #[doc(hidden)] pub struct Guard {
        prev: Option<f32>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            SCALE.with(|c| c.set(self.prev));
        }
    }

    #[doc(hidden)] pub fn set(scale: f32) -> Guard {
        let prev = SCALE.with(|c| c.replace(Some(scale)));
        Guard { prev }
    }
}
