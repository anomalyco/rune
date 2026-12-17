//! Cross-platform system 12-hour vs. 24-hour time preference reader.
//!
//! - **macOS & iOS:** `NSDateFormatter.dateFormatFromTemplate("j", options: 0, locale: NSLocale.autoupdatingCurrentLocale)`
//!   (`'H'` / `'k'` -> [`HourCycle::H24`], else [`HourCycle::H12`]), refreshed on
//!   `NSCurrentLocaleDidChangeNotification` and `NSSystemClockDidChangeNotification`.
//! - **Windows:** `GetLocaleInfoEx(LOCALE_NAME_USER_DEFAULT, LOCALE_STIMEFORMAT, ...)` (falling back
//!   to `LOCALE_SSHORTTIME`), refreshed on `WM_SETTINGCHANGE` (`"Intl"`).
//! - **Android:** `android.text.format.DateFormat.is24HourFormat(context)` pushed from `RuneView`
//!   into the shared `rune-core` atomic store and refreshed on `onResume`,
//!   `onConfigurationChanged`, `ACTION_TIME_CHANGED`, and `Settings.System.TIME_12_24`.
//! - **Web (`wasm32`):** `Intl.DateTimeFormat().resolvedOptions().hourCycle` (`"h23"`/`"h24"` ->
//!   [`HourCycle::H24`], `"h11"`/`"h12"` -> [`HourCycle::H12`]), refreshed on `languagechange`.
//! - **Linux:** XDG Settings portal `org.gnome.desktop.interface` `clock-format` (`"24h"` vs.
//!   `"12h"`), falling back off the UI thread to GNOME GSettings and POSIX `LC_ALL`/`LC_TIME`/
//!   `LANG` locale defaults (zero UI-thread blocking).

#![allow(unsafe_code)]

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;

#[cfg(any(
    target_os = "windows",
    target_arch = "wasm32",
    not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "linux",
        target_arch = "wasm32",
    ))
))]
use std::sync::atomic::{AtomicU8, Ordering};
#[cfg(target_os = "windows")]
use std::sync::atomic::AtomicU64;

use rune_core::HourCycle;

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_arch = "wasm32",
    all(target_os = "linux", not(feature = "dbus")),
    not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "linux",
        target_arch = "wasm32",
    ))
))]
const UNSET: u8 = 0;
#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_arch = "wasm32",
    all(target_os = "linux", not(feature = "dbus")),
    not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "linux",
        target_arch = "wasm32",
    ))
))]
const ENCODED_H12: u8 = 1;
#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_arch = "wasm32",
    all(target_os = "linux", not(feature = "dbus")),
    not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "linux",
        target_arch = "wasm32",
    ))
))]
const ENCODED_H24: u8 = 2;

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_arch = "wasm32",
    all(target_os = "linux", not(feature = "dbus")),
    not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "linux",
        target_arch = "wasm32",
    ))
))]
#[inline]
const fn encode(cycle: HourCycle) -> u8 {
    match cycle {
        HourCycle::H12 => ENCODED_H12,
        HourCycle::H24 => ENCODED_H24,
    }
}

#[cfg(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_arch = "wasm32",
    all(target_os = "linux", not(feature = "dbus")),
    not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "linux",
        target_arch = "wasm32",
    ))
))]
#[inline]
const fn decode(raw: u8) -> Option<HourCycle> {
    match raw {
        ENCODED_H12 => Some(HourCycle::H12),
        ENCODED_H24 => Some(HourCycle::H24),
        _ => None,
    }
}

/// Serializes unit tests that mutate the process-wide Android hour-cycle store.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub static ANDROID_HOUR_CYCLE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The user's system 12-hour vs. 24-hour clock preference.
///
/// Queries the platform directly (or reads the non-blocking background cache on Linux). Safe to
/// call before any window or [`Cx`](crate::Cx) exists and from background threads.
///
/// Inside a view, prefer [`Cx::system_hour_cycle`](crate::Cx::system_hour_cycle) or
/// [`Cx::uses_24_hour_time`](crate::Cx::uses_24_hour_time), which avoid per-frame OS queries,
/// honor [`Runtime::set_system_hour_cycle`](crate::Runtime::set_system_hour_cycle) overrides,
/// and re-run the view and its memos when the system setting changes.
///
/// ```
/// let cycle = rune::system_hour_cycle();
/// assert_eq!(cycle.is_24_hour(), !cycle.is_12_hour());
/// ```
pub fn system_hour_cycle() -> HourCycle {
    rune_runtime::runtime::host_hooks::ensure_el_hooks();
    current()
}

/// Samples the system 12/24-hour preference and updates the process cache.
#[doc(hidden)] pub fn current() -> HourCycle {
    platform_current()
}

/// Lock-free cached system 12/24-hour preference, lazily initialized on first read.
#[doc(hidden)] pub fn cached() -> HourCycle {
    platform_cached()
}

/// Whether the process-wide hour-cycle cache already holds a sampled value.
#[doc(hidden)] pub fn is_cached() -> bool {
    platform_is_cached()
}

/// Registers `window` to redraw whenever the OS broadcasts a live 12/24-hour clock-format change.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn follow(window: &std::sync::Arc<winit::window::Window>) {
    #[cfg(target_os = "macos")]
    apple::follow(window);
    #[cfg(not(target_os = "macos"))]
    let _window = window;
}

/// Registers an embedded iOS host's `Waker` so locale/clock notifications wake the host even
/// without a winit window.
#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn follow_waker(waker: crate::Waker) {
    apple::follow_waker(waker);
}

// ── Windows ───────────────────────────────────────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
static WINDOWS_CACHED: AtomicU8 = AtomicU8::new(UNSET);

#[cfg(target_os = "windows")]
static WINDOWS_SETTING_GEN: AtomicU64 = AtomicU64::new(0);

/// Bumps the Windows locale/time-format generation when `WM_SETTINGCHANGE` (`"Intl"`) arrives.
#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn notify_setting_change() {
    WINDOWS_SETTING_GEN.fetch_add(1, Ordering::Release);
}

/// Current Windows `WM_SETTINGCHANGE` (`"Intl"`) generation for time-format syncing.
#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn setting_generation() -> u64 {
    WINDOWS_SETTING_GEN.load(Ordering::Acquire)
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn read_windows_locale_info(lc_type: u32) -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocaleInfoEx(
            lp_locale_name: *const u16,
            lc_type: u32,
            lp_lc_data: *mut u16,
            cch_data: i32,
        ) -> i32;
    }

    // `LOCALE_NAME_USER_DEFAULT` is `NULL` (`*const u16`).
    // SAFETY: with a null output buffer and zero length, Windows writes nothing and returns the
    // required UTF-16 length including the terminating NUL, or 0 on error.
    let len = unsafe { GetLocaleInfoEx(std::ptr::null(), lc_type, std::ptr::null_mut(), 0) };
    if len <= 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` has `len` UTF-16 units as requested by the sizing call above.
    let written = unsafe { GetLocaleInfoEx(std::ptr::null(), lc_type, buf.as_mut_ptr(), len) };
    if written <= 0 {
        return None;
    }
    let slice = &buf[..usize::min(written as usize, buf.len())];
    let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
    Some(String::from_utf16_lossy(trimmed))
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn read_windows_hour_cycle() -> HourCycle {
    const LOCALE_STIMEFORMAT: u32 = 0x0000_1003;
    const LOCALE_SSHORTTIME: u32 = 0x0000_0079;

    read_windows_locale_info(LOCALE_STIMEFORMAT)
        .as_deref()
        .and_then(rune_core::hour_cycle::from_windows_time_format)
        .or_else(|| {
            read_windows_locale_info(LOCALE_SSHORTTIME)
                .as_deref()
                .and_then(rune_core::hour_cycle::from_windows_time_format)
        })
        .unwrap_or(HourCycle::H24)
}

#[cfg(target_os = "windows")]
fn platform_current() -> HourCycle {
    let cycle = read_windows_hour_cycle();
    WINDOWS_CACHED.store(encode(cycle), Ordering::Release);
    cycle
}

#[cfg(target_os = "windows")]
fn platform_cached() -> HourCycle {
    decode(WINDOWS_CACHED.load(Ordering::Acquire)).unwrap_or_else(platform_current)
}

#[cfg(target_os = "windows")]
fn platform_is_cached() -> bool {
    WINDOWS_CACHED.load(Ordering::Acquire) != UNSET
}

// ── Apple (macOS & iOS) ───────────────────────────────────────────────────────────────────────────

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn platform_current() -> HourCycle {
    apple::current()
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn platform_cached() -> HourCycle {
    apple::cached()
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
fn platform_is_cached() -> bool {
    apple::is_cached()
}

// ── Android ───────────────────────────────────────────────────────────────────────────────────────

/// Stores Android's `DateFormat.is24HourFormat(context)` flag in the shared `rune-core` store.
#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub fn set_android_is_24_hour(is_24_hour: bool) -> HourCycle {
    rune_core::hour_cycle::set_android_is_24_hour(is_24_hour)
}

/// Snapshot of the latest Android 12/24-hour preference pushed by `RuneView`, or `None` before
/// the first JNI sync.
#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub fn android_hour_cycle() -> Option<HourCycle> {
    rune_core::hour_cycle::android_hour_cycle()
}

/// Clears the shared Android hour-cycle store back to `None` (for tests).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn clear_android_hour_cycle() {
    rune_core::hour_cycle::clear_android_hour_cycle();
}

#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub fn android_platform_hour_cycle(fallback: impl FnOnce() -> HourCycle) -> HourCycle {
    android_hour_cycle().unwrap_or_else(fallback)
}

#[cfg(target_os = "android")]
fn platform_current() -> HourCycle {
    android_platform_hour_cycle(|| posix_hour_cycle_opt().unwrap_or(HourCycle::H24))
}

#[cfg(target_os = "android")]
fn platform_cached() -> HourCycle {
    platform_current()
}

#[cfg(target_os = "android")]
fn platform_is_cached() -> bool {
    android_hour_cycle().is_some()
}

// ── Web (wasm32) ──────────────────────────────────────────────────────────────────────────────────

#[cfg(target_arch = "wasm32")]
static WEB_CACHED: AtomicU8 = AtomicU8::new(UNSET);

/// Updates the cached web hour cycle when `languagechange` delivers an updated `hour_cycle` event.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn store_web_cached(cycle: HourCycle) {
    WEB_CACHED.store(encode(cycle), Ordering::Release);
}

#[cfg(target_arch = "wasm32")]
fn platform_current() -> HourCycle {
    let raw = crate::platform::target_hooks::web_system_hour_cycle();
    let cycle = rune_core::hour_cycle::from_intl_hour_cycle(&raw).unwrap_or(HourCycle::H24);
    WEB_CACHED.store(encode(cycle), Ordering::Release);
    cycle
}

#[cfg(target_arch = "wasm32")]
fn platform_cached() -> HourCycle {
    decode(WEB_CACHED.load(Ordering::Acquire)).unwrap_or_else(platform_current)
}

#[cfg(target_arch = "wasm32")]
fn platform_is_cached() -> bool {
    WEB_CACHED.load(Ordering::Acquire) != UNSET
}

// ── Linux ─────────────────────────────────────────────────────────────────────────────────────────

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    not(any(
        target_os = "windows",
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "linux",
        target_arch = "wasm32",
    ))
))]
fn posix_hour_cycle_opt() -> Option<HourCycle> {
    rune_core::hour_cycle::from_posix_env(|name| {
        std::env::var_os(name).and_then(|value| value.into_string().ok())
    })
}

#[cfg(target_os = "linux")]
fn gnome_clock_format() -> Option<HourCycle> {
    use std::ffi::{CStr, c_char, c_void};
    // SAFETY: `g_settings_get_string` and `g_free` match GIO/GLib's C ABI; `with_gsettings`
    // checks schema and key existence before creating settings, and every non-null string pointer
    // is freed after copying into Rust.
    let raw = unsafe {
        crate::platform::preferences::with_gsettings(
            c"org.gnome.desktop.interface",
            c"clock-format",
            |gio, settings, key_ptr| {
                let get = gio
                    .get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char>(
                        c"g_settings_get_string",
                    )
                    .ok()?;
                let free = gio.get::<unsafe extern "C" fn(*mut c_void)>(c"g_free").ok()?;
                let ptr = get(settings, key_ptr);
                if ptr.is_null() {
                    return None;
                }
                let value = CStr::from_ptr(ptr).to_str().ok().map(str::to_owned);
                free(ptr.cast());
                value
            },
        )
    };
    raw.as_deref().and_then(rune_core::hour_cycle::from_gnome_clock_format)
}

/// Off-UI-thread Linux fallback reading GNOME `org.gnome.desktop.interface` `clock-format`
/// (unless `leave_preferences_to_app()` is set) and falling back to POSIX `LC_ALL`/`LC_TIME`/
/// `LANG`. Called only on background worker threads.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn read_linux_fallback() -> Option<HourCycle> {
    if !crate::platform::preferences::left_to_app()
        && let Some(cycle) = gnome_clock_format()
    {
        return Some(cycle);
    }
    posix_hour_cycle_opt()
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn platform_current() -> HourCycle {
    crate::platform::portal_appearance::hour_cycle()
        .or_else(posix_hour_cycle_opt)
        .unwrap_or(HourCycle::H24)
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn platform_cached() -> HourCycle {
    platform_current()
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn platform_is_cached() -> bool {
    true
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static CACHED_LINUX: CachedHourCycle = CachedHourCycle::new();

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn linux_fallback_late_changed() -> bool {
    CACHED_LINUX.late_changed()
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
struct CachedHourCycle(crate::platform::preferences::CachedPref<u8>);

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
impl CachedHourCycle {
    #[doc(hidden)] pub const fn new() -> Self {
        Self(crate::platform::preferences::CachedPref::new(UNSET))
    }

    fn get_or_init_notifying(&'static self, read: fn() -> Option<HourCycle>, on_late: fn()) -> HourCycle {
        let encoded = self.0.get_or_init_with(
            "rune-hour-cycle",
            std::time::Duration::ZERO,
            move || read().map_or(ENCODED_H24, encode),
            on_late,
        );
        decode(encoded).unwrap_or_else(|| posix_hour_cycle_opt().unwrap_or(HourCycle::H24))
    }

    fn late_changed(&self) -> bool {
        self.0.late_changed()
    }
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
fn platform_current() -> HourCycle {
    CACHED_LINUX.get_or_init_notifying(
        read_linux_fallback,
        crate::platform::preferences::redraw_fallback_windows,
    )
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
fn platform_cached() -> HourCycle {
    platform_current()
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
fn platform_is_cached() -> bool {
    true
}

// ── Other POSIX / fallback targets ────────────────────────────────────────────────────────────────

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_os = "linux",
    target_arch = "wasm32",
)))]
static POSIX_CACHED: AtomicU8 = AtomicU8::new(UNSET);

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_os = "linux",
    target_arch = "wasm32",
)))]
fn platform_current() -> HourCycle {
    let cycle = posix_hour_cycle_opt().unwrap_or(HourCycle::H24);
    POSIX_CACHED.store(encode(cycle), Ordering::Release);
    cycle
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_os = "linux",
    target_arch = "wasm32",
)))]
fn platform_cached() -> HourCycle {
    decode(POSIX_CACHED.load(Ordering::Acquire)).unwrap_or_else(platform_current)
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_os = "linux",
    target_arch = "wasm32",
)))]
fn platform_is_cached() -> bool {
    POSIX_CACHED.load(Ordering::Acquire) != UNSET
}
