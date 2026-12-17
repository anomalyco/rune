//! Off-portal Linux preference reads from KDE and GSettings, and wakeups for late answers.

use super::clamp_double_click_ms;
#[cfg(target_os = "linux")]
use super::left_to_app;
#[cfg(all(target_os = "linux", not(feature = "dbus")))]
use super::{CACHED_DARK, CACHED_DOUBLE_CLICK, CACHED_INCREASED_CONTRAST, CACHED_REDUCED_MOTION, transparency};

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static FALLBACK_WINDOWS: std::sync::Mutex<Vec<std::sync::Weak<winit::window::Window>>> =
    std::sync::Mutex::new(Vec::new());

/// Registers `window` to redraw if a slow Linux fallback preference read finishes with a
/// non-default value after launch already fell back to the default.
#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn follow_fallback(window: &std::sync::Arc<winit::window::Window>) {
    if left_to_app() {
        return;
    }
    let mut windows = FALLBACK_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.retain(|w| w.strong_count() > 0);
    windows.push(std::sync::Arc::downgrade(window));
    drop(windows);
    if CACHED_REDUCED_MOTION.late_changed()
        || CACHED_DOUBLE_CLICK.late_changed()
        || CACHED_INCREASED_CONTRAST.late_changed()
        || CACHED_DARK.late_changed()
        || crate::platform::text_scale::linux_fallback_late_changed()
        || crate::platform::hour_cycle::linux_fallback_late_changed()
        || crate::platform::caret_blink::linux_fallback_late_changed()
        || crate::platform::scroll_bars::linux_fallback_late_changed()
        || crate::titlebar::linux::fallback_late_changed()
        || transparency::linux_fallback_late_changed()
    {
        window.request_redraw();
    }
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn redraw_fallback_windows() {
    let live: Vec<_> = {
        let mut windows = FALLBACK_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        windows.iter().filter_map(std::sync::Weak::upgrade).collect()
    };
    for window in live {
        window.request_redraw();
    }
}

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn parse_kdeglobals_reduced_motion(contents: &str) -> Option<bool> {
    contents.lines()
        .filter_map(|line| line.trim().split_once('='))
        .find_map(|(k, v)| (k.trim() == "AnimationDurationFactor").then(|| v.trim().parse::<f64>().ok()).flatten())
        .map(|factor| factor == 0.0)
}

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn parse_kdeglobals_double_click_ms(contents: &str) -> Option<u32> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut in_kde = false;
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_kde = section.trim() == "KDE";
            continue;
        }
        if !in_kde { continue; }
        if let Some((k, v)) = line.split_once('=')
            && k.trim() == "DoubleClickInterval"
        {
            let ms = v.trim().parse::<i64>().ok()?;
            if ms <= 0 { return None; }
            return clamp_double_click_ms(ms.min(i64::from(u32::MAX)) as u32);
        }
    }
    None
}

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn resolve_double_click_fallback(
    is_kde: bool,
    kdeglobals: impl FnOnce() -> Option<u32>,
    gsettings: impl FnOnce() -> Option<u32>,
) -> Option<u32> {
    if is_kde { kdeglobals() } else { gsettings().or_else(kdeglobals) }
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn is_kde_desktop() -> bool {
    rune_core::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().split(':').any(|d| d.eq_ignore_ascii_case("KDE"))
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn read_kdeglobals() -> Option<String> {
    let config = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|h| std::path::PathBuf::from(h).join(".config")))?;
    std::fs::read_to_string(config.join("kdeglobals")).ok()
}

/// Fallback reduced-motion read for Linux desktops whose Settings portal answers neither
/// `org.freedesktop.appearance` `reduced-motion` nor `org.gnome.desktop.interface`
/// `enable-animations`, or builds without the `dbus` feature. Called at most once per process,
/// on a background worker thread.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn read_reduced_motion_fallback() -> bool {
    if left_to_app() {
        return false;
    }
    // KDE exposes animation duration in kdeglobals; zero disables animation.
    if is_kde_desktop()
        && let Some(contents) = read_kdeglobals()
        && let Some(reduced) = parse_kdeglobals_reduced_motion(&contents)
    { return reduced; }
    // Optional GNOME GSettings, with schema lookup before constructing settings (missing
    // schemas otherwise abort GLib). No subprocess or required GNOME dependency.
    // SAFETY: `gnome_animations` dynamically resolves GIO symbols, checks every pointer for null,
    // and releases each GLib object before returning.
    unsafe { gnome_animations().is_some_and(|enabled| !enabled) }
}

/// Fallback double-click interval read (in milliseconds) for Linux desktops whose Settings portal
/// does not answer `org.gnome.desktop.peripherals.mouse` `double-click`, or builds without the
/// `dbus` feature. Called at most once per process, on a background worker thread.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn read_double_click_fallback() -> Option<u32> {
    if left_to_app() {
        return None;
    }
    resolve_double_click_fallback(
        is_kde_desktop(),
        || read_kdeglobals().as_deref().and_then(parse_kdeglobals_double_click_ms),
        // SAFETY: `gnome_double_click_ms` dynamically resolves GIO symbols, checks every pointer
        // for null, and releases each GLib object before returning.
        || unsafe { gnome_double_click_ms() },
    )
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub unsafe fn with_gsettings<T>(
    schema_id: &std::ffi::CStr,
    key: &std::ffi::CStr,
    read: impl FnOnce(&rune_unix::Library, *mut std::ffi::c_void, *const std::ffi::c_char) -> Option<T>,
) -> Option<T> {
    if left_to_app() {
        return None;
    }
    use std::ffi::{c_char, c_void};
    type Ptr = *mut c_void;
    // SAFETY: signatures match GIO/GLib's public C API; every reference is released while
    // the library is loaded. Null source/schema/settings are handled before use.
    unsafe {
        static GIO: std::sync::OnceLock<Option<rune_unix::Library>> = std::sync::OnceLock::new();
        let gio = GIO.get_or_init(|| rune_unix::Library::open_cstr(c"libgio-2.0.so.0").ok()).as_ref()?;
        let default = gio.get::<unsafe extern "C" fn() -> Ptr>(c"g_settings_schema_source_get_default").ok()?;
        let lookup = gio.get::<unsafe extern "C" fn(Ptr, *const c_char, i32) -> Ptr>(c"g_settings_schema_source_lookup").ok()?;
        let has_key = gio.get::<unsafe extern "C" fn(Ptr, *const c_char) -> i32>(c"g_settings_schema_has_key").ok()?;
        let new = gio.get::<unsafe extern "C" fn(Ptr, Ptr, *const c_char) -> Ptr>(c"g_settings_new_full").ok()?;
        let schema_unref = gio.get::<unsafe extern "C" fn(Ptr)>(c"g_settings_schema_unref").ok()?;
        let unref = gio.get::<unsafe extern "C" fn(Ptr)>(c"g_object_unref").ok()?;
        let source = default();
        if source.is_null() { return None; }
        let schema = lookup(source, schema_id.as_ptr(), 1);
        if schema.is_null() { return None; }
        if has_key(schema, key.as_ptr()) == 0 { schema_unref(schema); return None; }
        let settings = new(schema, std::ptr::null_mut(), std::ptr::null());
        schema_unref(schema);
        if settings.is_null() { return None; }
        let value = read(gio, settings, key.as_ptr());
        unref(settings);
        // The static library stays loaded for GLib's retained backend callbacks.
        value
    }
}

#[cfg(target_os = "linux")]
unsafe fn gnome_animations() -> Option<bool> {
    use std::ffi::{c_char, c_void};
    // SAFETY: `g_settings_get_boolean` matches GIO's C ABI and `settings` is valid for the closure.
    unsafe {
        with_gsettings(c"org.gnome.desktop.interface", c"enable-animations", |gio, settings, key| {
            let get = gio.get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> i32>(c"g_settings_get_boolean").ok()?;
            Some(get(settings, key) != 0)
        })
    }
}

#[cfg(target_os = "linux")]
unsafe fn gnome_double_click_ms() -> Option<u32> {
    use std::ffi::{c_char, c_void};
    // SAFETY: `g_settings_get_int` matches GIO's C ABI and `settings` is valid for the closure.
    unsafe {
        with_gsettings(c"org.gnome.desktop.peripherals.mouse", c"double-click", |gio, settings, key| {
            let get = gio.get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> i32>(c"g_settings_get_int").ok()?;
            let ms = get(settings, key);
            u32::try_from(ms).ok().and_then(clamp_double_click_ms)
        })
    }
}

#[cfg(target_os = "linux")]
unsafe fn gnome_high_contrast() -> Option<bool> {
    use std::ffi::{c_char, c_void};
    // SAFETY: `g_settings_get_boolean` matches GIO's C ABI and `settings` is valid for the closure.
    unsafe {
        with_gsettings(c"org.gnome.desktop.a11y.interface", c"high-contrast", |gio, settings, key| {
            let get = gio.get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> i32>(c"g_settings_get_boolean").ok()?;
            Some(get(settings, key) != 0)
        })
    }
}

/// Fallback increased-contrast read for Linux desktops whose Settings portal does not answer
/// `org.freedesktop.appearance` `contrast`, or builds without the `dbus` feature. Called at
/// most once per process, on a background worker thread.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn read_increased_contrast_fallback() -> bool {
    if left_to_app() {
        return false;
    }
    // Optional GNOME GSettings, with schema lookup before constructing settings (missing
    // schemas otherwise abort GLib). No subprocess or required GNOME dependency.
    // SAFETY: `gnome_high_contrast` dynamically resolves GIO symbols, checks every pointer for
    // null, and releases each GLib object before returning.
    unsafe { gnome_high_contrast().unwrap_or(false) }
}
