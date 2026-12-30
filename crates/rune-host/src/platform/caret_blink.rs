//! Native caret blink timing: Windows `GetCaretBlinkTime`, macOS
//! `AXPrefersNonBlinkingTextInsertionIndicator` (15+) and `NSUserDefaults`
//! `NSTextInsertionPointBlinkPeriodOn` / `Off`, Linux XDG Settings portal
//! (`org.gnome.desktop.interface` `cursor-blink` and `cursor-blink-time`, falling back off the UI
//! thread to `kdeglobals` `CursorBlinkRate` or GSettings), and 500 ms on / 500 ms off elsewhere.

#![allow(unsafe_code)]

#[doc(hidden)] pub use rune_core::runtime_pods::caret_blink::CaretBlinkTiming;
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_core::runtime_pods::caret_blink::{DEFAULT_BLINK_MS, MAX_BLINK_MS, MIN_BLINK_MS};

/// Default AppKit on/off blink duration in milliseconds when `NSUserDefaults` omits the keys.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub const MACOS_DEFAULT_BLINK_MS: f64 = 560.0;
/// Default Windows on/off blink duration in milliseconds when `GetCaretBlinkTime` fails (returns 0).
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub const WINDOWS_DEFAULT_BLINK_MS: f64 = 530.0;
/// Bounds for a Linux full-cycle `cursor-blink-time` / `CursorBlinkRate` value in milliseconds
/// (half on, half off).
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub const MIN_LINUX_CYCLE_MS: u32 = 100;
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub const MAX_LINUX_CYCLE_MS: u32 = 120_000;

/// Decodes Windows' `GetCaretBlinkTime()` return value (milliseconds):
/// - `u32::MAX` (`INFINITE`) means the user disabled caret blinking -> `None` (steady caret).
/// - `0` indicates a Win32 failure -> Windows' 530 ms default.
/// - Any positive millisecond value -> symmetric on/off period clamped to `MIN_BLINK_MS..=MAX_BLINK_MS`.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub fn windows_caret_blink(ms: u32) -> Option<CaretBlinkTiming> {
    if ms == u32::MAX {
        return None;
    }
    if ms == 0 {
        return CaretBlinkTiming::from_millis(WINDOWS_DEFAULT_BLINK_MS, WINDOWS_DEFAULT_BLINK_MS);
    }
    let ms = f64::from(ms);
    CaretBlinkTiming::from_millis(ms, ms)
}

/// Decodes macOS's `AXPrefersNonBlinkingTextInsertionIndicator` preference and
/// `NSTextInsertionPointBlinkPeriodOn` / `NSTextInsertionPointBlinkPeriodOff` defaults
/// (milliseconds). `prefers_non_blinking` disables blinking (`None`); missing keys default to
/// AppKit's 560 ms; non-positive or non-finite values disable blinking (`None`).
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub fn macos_caret_blink(
    on_ms: Option<f64>,
    off_ms: Option<f64>,
    prefers_non_blinking: bool,
) -> Option<CaretBlinkTiming> {
    if prefers_non_blinking {
        return None;
    }
    let on = on_ms.unwrap_or(MACOS_DEFAULT_BLINK_MS);
    let off = off_ms.unwrap_or(MACOS_DEFAULT_BLINK_MS);
    CaretBlinkTiming::from_millis(on, off)
}

/// Clamps a positive Linux full-cycle caret blink time (milliseconds) to
/// `MIN_LINUX_CYCLE_MS..=MAX_LINUX_CYCLE_MS`, preserving `0` as explicitly disabled.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn clamp_linux_cycle_ms(ms: u32) -> u32 {
    if ms == 0 { 0 } else { ms.clamp(MIN_LINUX_CYCLE_MS, MAX_LINUX_CYCLE_MS) }
}

/// Decodes Linux's `cursor-blink` (`bool`) and `cursor-blink-time` / KDE `CursorBlinkRate`
/// (full-cycle milliseconds, half on and half off):
/// - `enabled == Some(false)` or `cycle_ms == Some(0)` -> `None` (steady caret).
/// - `cycle_ms == Some(ms)` -> half `ms` on, half `ms` off.
/// - Neither disabled nor timed -> 500 ms on / 500 ms off default.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn linux_caret_blink(enabled: Option<bool>, cycle_ms: Option<u32>) -> Option<CaretBlinkTiming> {
    if enabled == Some(false) {
        return None;
    }
    match cycle_ms {
        Some(0) => None,
        Some(ms) => {
            let half = f64::from(clamp_linux_cycle_ms(ms)) * 0.5;
            CaretBlinkTiming::from_millis(half, half)
        }
        None => Some(CaretBlinkTiming::DEFAULT),
    }
}

/// Parses KDE's `[KDE]` `CursorBlinkRate` (full cycle in milliseconds; `<= 0` disables blinking).
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn parse_kdeglobals_cursor_blink_ms(contents: &str) -> Option<u32> {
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
        if !in_kde {
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim() == "CursorBlinkRate"
        {
            let ms = v.trim().parse::<i64>().ok()?;
            if ms <= 0 {
                return Some(0);
            }
            return Some(clamp_linux_cycle_ms(ms.min(i64::from(u32::MAX)) as u32));
        }
    }
    None
}

/// Raw Linux fallback reading (`cursor-blink` and full-cycle `cursor-blink-time` / `CursorBlinkRate`).
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct LinuxBlinkRaw {
    #[doc(hidden)] pub enabled: Option<bool>,
    #[doc(hidden)] pub cycle_ms: Option<u32>,
    #[doc(hidden)] pub timeout_secs: Option<u32>,
}

#[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
static CACHED_SYSTEM_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
static CACHED_SYSTEM_BITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Returns the effective caret blink timing: process-wide `set_caret_blink_rate` override first,
/// then the OS or (on web) host-page setting, then the 500 ms fallback.
#[doc(hidden)] pub fn current() -> Option<CaretBlinkTiming> {
    if let Some(timing) = rune_core::runtime_pods::caret_blink::app_caret_blink_override() {
        return timing;
    }
    let timing = system_current();
    #[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
    {
        use std::sync::atomic::Ordering;
        let bits = rune_core::runtime_pods::caret_blink::encode_rate_override(Some(timing));
        CACHED_SYSTEM_BITS.store(bits, Ordering::Release);
    }
    timing
}

/// Syncs a live runtime's caret blink timing after `set_caret_blink_rate` has been called, without
/// re-querying OS preferences on every frame when no override has ever been set.
#[cfg(not(any(target_os = "linux", target_arch = "wasm32")))]
#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn sync_if_overridden(rt: &mut crate::runtime::RuntimeCore) {
    use rune_core::runtime_pods::caret_blink::{
        app_caret_blink_gen, app_caret_blink_override, decode_rate_override, encode_rate_override,
    };
    use std::sync::atomic::Ordering;
    let current_gen = app_caret_blink_gen();
    if current_gen == 0 {
        return;
    }
    if let Some(timing) = app_caret_blink_override() {
        rt.set_system_caret_blink(timing);
        return;
    }
    let timing = if CACHED_SYSTEM_GEN.load(Ordering::Acquire) == current_gen {
        decode_rate_override(CACHED_SYSTEM_BITS.load(Ordering::Acquire))
            .unwrap_or(Some(CaretBlinkTiming::DEFAULT))
    } else {
        let fresh = system_current();
        CACHED_SYSTEM_BITS.store(encode_rate_override(Some(fresh)), Ordering::Release);
        CACHED_SYSTEM_GEN.store(current_gen, Ordering::Release);
        fresh
    };
    rt.set_system_caret_blink(timing);
}

#[cfg(target_os = "windows")]
fn system_current() -> Option<CaretBlinkTiming> {
    // SAFETY: `GetCaretBlinkTime` takes no arguments and reads the system caret blink rate.
    let ms = unsafe { rune_win32::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime() };
    windows_caret_blink(ms)
}

/// Queries Apple's public `AXPrefersNonBlinkingTextInsertionIndicator()` (macOS 15+,
/// `Accessibility.framework`, System Settings -> Accessibility -> Display -> "Prefer non-blinking
/// cursor"). Resolved once via `dlsym` (with a lazy `dlopen` of the public framework) so binaries
/// still link and run on older macOS releases, returning `false` when the symbol is absent.
#[cfg(target_os = "macos")]
fn macos_prefers_non_blinking_cursor() -> bool {
    type PrefersFn = unsafe extern "C" fn() -> rune_objc::BOOL;
    static FN: std::sync::OnceLock<Option<PrefersFn>> = std::sync::OnceLock::new();
    let Some(func) = *FN.get_or_init(|| {
        const SYMBOL: &std::ffi::CStr = c"AXPrefersNonBlinkingTextInsertionIndicator";
        const FRAMEWORK: &std::ffi::CStr =
            c"/System/Library/Frameworks/Accessibility.framework/Accessibility";
        // SAFETY: `RTLD_DEFAULT` searches already-loaded images and `SYMBOL` is NUL-terminated.
        let mut sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, SYMBOL.as_ptr()) };
        if sym.is_null() {
            // SAFETY: `FRAMEWORK` is a NUL-terminated path to Apple's public Accessibility
            // framework; the handle stays loaded for the process lifetime so `sym` stays valid.
            let handle =
                unsafe { libc::dlopen(FRAMEWORK.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                // SAFETY: `handle` is a live handle from `dlopen` and `SYMBOL` is NUL-terminated.
                sym = unsafe { libc::dlsym(handle, SYMBOL.as_ptr()) };
            }
        }
        if sym.is_null() {
            None
        } else {
            // SAFETY: `<Accessibility/AXSettings.h>` declares
            // `BOOL AXPrefersNonBlinkingTextInsertionIndicator(void)`.
            Some(unsafe { std::mem::transmute::<*mut libc::c_void, PrefersFn>(sym) })
        }
    }) else {
        return false;
    };
    // SAFETY: `func` is `AXPrefersNonBlinkingTextInsertionIndicator`, a public zero-argument C
    // function returning Objective-C `BOOL`.
    rune_objc::from_objc_bool(unsafe { func() })
}

#[cfg(target_os = "macos")]
fn system_current() -> Option<CaretBlinkTiming> {
    use rune_objc::foundation::NSUserDefaults;
    use rune_objc::{NSString, autoreleasepool};
    autoreleasepool(|| {
        if macos_prefers_non_blinking_cursor() {
            return None;
        }
        let defaults = NSUserDefaults::standard_user_defaults();
        let read = |name: &str| -> Option<f64> {
            let key = NSString::from_str(name);
            defaults.object_for_key(&key)?;
            Some(defaults.double_for_key(&key))
        };
        macos_caret_blink(
            read("NSTextInsertionPointBlinkPeriodOn"),
            read("NSTextInsertionPointBlinkPeriodOff"),
            false,
        )
    })
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
fn system_current() -> Option<CaretBlinkTiming> {
    crate::platform::portal_appearance::caret_blink().unwrap_or(Some(CaretBlinkTiming::DEFAULT))
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
fn system_current() -> Option<CaretBlinkTiming> {
    let raw = CACHED_LINUX_BLINK.get_or_init_with(
        "rune-caret-blink",
        super::preferences::CachedPref::<LinuxBlinkRaw>::FIRST_ANSWER,
        read_linux_fallback,
        super::preferences::redraw_fallback_windows,
    );
    if let Some(secs) = raw.timeout_secs {
        rune_core::runtime_pods::caret_blink::set_system_idle_timeout_secs(Some(f64::from(secs)));
    }
    linux_caret_blink(raw.enabled, raw.cycle_ms)
}

#[cfg(target_arch = "wasm32")]
static WEB_HOST_BLINK_BITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Updates the cached host-page caret blink timing delivered by `globalThis.rune.setCaretBlink`
/// or `globalThis.RUNE_CARET_BLINK` (`None` restores the 500 ms web default).
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn store_web_cached(rate: Option<Option<CaretBlinkTiming>>) {
    use std::sync::atomic::Ordering;
    let bits = rune_core::runtime_pods::caret_blink::encode_rate_override(rate);
    WEB_HOST_BLINK_BITS.store(bits, Ordering::Release);
}

#[cfg(target_arch = "wasm32")]
fn system_current() -> Option<CaretBlinkTiming> {
    use std::sync::atomic::Ordering;
    rune_core::runtime_pods::caret_blink::decode_rate_override(
        WEB_HOST_BLINK_BITS.load(Ordering::Acquire),
    )
    .unwrap_or(Some(CaretBlinkTiming::DEFAULT))
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux", target_arch = "wasm32")))]
fn system_current() -> Option<CaretBlinkTiming> {
    Some(CaretBlinkTiming::DEFAULT)
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static CACHED_LINUX_BLINK: super::preferences::CachedPref<LinuxBlinkRaw> =
    super::preferences::CachedPref::new(LinuxBlinkRaw { enabled: None, cycle_ms: None, timeout_secs: None });

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn linux_fallback_late_changed() -> bool {
    CACHED_LINUX_BLINK.late_changed()
}

/// Off-UI-thread Linux fallback read for caret blink settings when the XDG Settings portal does not
/// answer `org.gnome.desktop.interface` `cursor-blink` / `cursor-blink-time`, or when `dbus`
/// is disabled.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn read_linux_fallback() -> LinuxBlinkRaw {
    if super::preferences::left_to_app() {
        return LinuxBlinkRaw::default();
    }
    if super::preferences::is_kde_desktop()
        && let Some(ms) = super::preferences::read_kdeglobals().as_deref().and_then(parse_kdeglobals_cursor_blink_ms)
    {
        return LinuxBlinkRaw { enabled: None, cycle_ms: Some(ms), timeout_secs: None };
    }
    // SAFETY: `gnome_cursor_blink` dynamically resolves GIO symbols, checks every pointer for
    // null, and releases each GLib object before returning.
    let gnome = unsafe { gnome_cursor_blink() };
    if gnome.enabled.is_some() || gnome.cycle_ms.is_some() {
        return gnome;
    }
    let kde = super::preferences::read_kdeglobals().as_deref().and_then(parse_kdeglobals_cursor_blink_ms);
    LinuxBlinkRaw { enabled: None, cycle_ms: kde, timeout_secs: gnome.timeout_secs }
}

#[cfg(target_os = "linux")]
unsafe fn gnome_cursor_blink() -> LinuxBlinkRaw {
    use std::ffi::{c_char, c_void};
    // SAFETY: `g_settings_get_boolean` matches GIO's C ABI and `settings` is valid for the closure.
    let enabled = unsafe {
        super::preferences::with_gsettings(c"org.gnome.desktop.interface", c"cursor-blink", |gio, settings, key| {
            let get = gio.get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> i32>(c"g_settings_get_boolean").ok()?;
            Some(get(settings, key) != 0)
        })
    };
    // SAFETY: `g_settings_get_int` matches GIO's C ABI and `settings` is valid for the closure.
    let cycle_ms = unsafe {
        super::preferences::with_gsettings(c"org.gnome.desktop.interface", c"cursor-blink-time", |gio, settings, key| {
            let get = gio.get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> i32>(c"g_settings_get_int").ok()?;
            let ms = get(settings, key);
            Some(if ms <= 0 { 0 } else { clamp_linux_cycle_ms(ms as u32) })
        })
    };
    // SAFETY: `g_settings_get_int` matches GIO's C ABI and `settings` is valid for the closure.
    let timeout_secs = unsafe {
        super::preferences::with_gsettings(c"org.gnome.desktop.interface", c"cursor-blink-timeout", |gio, settings, key| {
            let get = gio.get::<unsafe extern "C" fn(*mut c_void, *const c_char) -> i32>(c"g_settings_get_int").ok()?;
            u32::try_from(get(settings, key)).ok().filter(|&s| s > 0)
        })
    };
    LinuxBlinkRaw { enabled, cycle_ms, timeout_secs }
}


/// Atomic portal + fallback storage for Linux `cursor-blink` and `cursor-blink-time` (used by
/// `portal_appearance`). Portal values take precedence over one-shot fallback reads.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
#[doc(hidden)] pub struct PortalCaretBlink {
    #[doc(hidden)] pub on: std::sync::atomic::AtomicU8,
    time: std::sync::atomic::AtomicU32,
    timeout: std::sync::atomic::AtomicU32,
}

#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "dbus")))]
impl PortalCaretBlink {
    const PORTAL_ON_KNOWN: u8 = 1 << 0;
    const PORTAL_ON_OFF: u8 = 1 << 1;
    const FALLBACK_ON_KNOWN: u8 = 1 << 2;
    const FALLBACK_ON_OFF: u8 = 1 << 3;
    const TIME_UNKNOWN: u32 = 0;
    const TIME_DISABLED: u32 = 1;
    const PORTAL_TIME_BIT: u32 = 1 << 31;
    const TIME_MASK: u32 = !Self::PORTAL_TIME_BIT;
    const TIMEOUT_UNKNOWN: u32 = 0;
    const PORTAL_TIMEOUT_BIT: u32 = 1 << 31;
    const TIMEOUT_MASK: u32 = !Self::PORTAL_TIMEOUT_BIT;

    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            on: std::sync::atomic::AtomicU8::new(0),
            time: std::sync::atomic::AtomicU32::new(Self::TIME_UNKNOWN),
            timeout: std::sync::atomic::AtomicU32::new(Self::TIMEOUT_UNKNOWN),
        }
    }

    #[doc(hidden)] pub fn has_portal_on(&self) -> bool {
        self.on.load(std::sync::atomic::Ordering::Relaxed) & Self::PORTAL_ON_KNOWN != 0
    }

    #[doc(hidden)] pub fn has_portal_time(&self) -> bool {
        self.time.load(std::sync::atomic::Ordering::Relaxed) & Self::PORTAL_TIME_BIT != 0
    }

    #[doc(hidden)] pub fn has_portal_timeout(&self) -> bool {
        self.timeout.load(std::sync::atomic::Ordering::Relaxed) & Self::PORTAL_TIMEOUT_BIT != 0
    }

    #[doc(hidden)] pub fn resolved_timeout_secs(&self) -> Option<u32> {
        let secs = self.timeout.load(std::sync::atomic::Ordering::Relaxed) & Self::TIMEOUT_MASK;
        (secs != Self::TIMEOUT_UNKNOWN).then_some(secs)
    }

    #[doc(hidden)] pub fn record_portal_timeout(&self, secs: u32) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if secs == 0 { return false; }
        let next = secs.min(Self::TIMEOUT_MASK) | Self::PORTAL_TIMEOUT_BIT;
        let prev = self.timeout.swap(next, Relaxed);
        (prev & Self::TIMEOUT_MASK) != (next & Self::TIMEOUT_MASK)
    }

    #[doc(hidden)] pub fn record_fallback_timeout(&self, secs: u32) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if secs == 0 { return false; }
        let next = secs.min(Self::TIMEOUT_MASK);
        let mut prev = self.timeout.load(Relaxed);
        loop {
            if prev & Self::PORTAL_TIMEOUT_BIT != 0 { return false; }
            match self.timeout.compare_exchange_weak(prev, next, Relaxed, Relaxed) {
                Ok(_) => return (prev & Self::TIMEOUT_MASK) != next,
                Err(actual) => prev = actual,
            }
        }
    }

    fn encode_time(ms: u32) -> u32 {
        let c = clamp_linux_cycle_ms(ms);
        if c == 0 { Self::TIME_DISABLED } else { c }
    }

    fn resolve(on_bits: u8, time_bits: u32) -> Option<Option<CaretBlinkTiming>> {
        let enabled = if on_bits & Self::PORTAL_ON_KNOWN != 0 {
            Some(on_bits & Self::PORTAL_ON_OFF == 0)
        } else if on_bits & Self::FALLBACK_ON_KNOWN != 0 {
            Some(on_bits & Self::FALLBACK_ON_OFF == 0)
        } else {
            None
        };
        let cycle_ms = match time_bits & Self::TIME_MASK {
            Self::TIME_UNKNOWN => None,
            Self::TIME_DISABLED => Some(0),
            ms => Some(ms),
        };
        (enabled.is_some() || cycle_ms.is_some()).then(|| linux_caret_blink(enabled, cycle_ms))
    }

    fn effective(on_bits: u8, time_bits: u32) -> Option<CaretBlinkTiming> {
        Self::resolve(on_bits, time_bits).unwrap_or(Some(CaretBlinkTiming::DEFAULT))
    }

    #[doc(hidden)] pub fn resolved(&self) -> Option<Option<CaretBlinkTiming>> {
        use std::sync::atomic::Ordering::Relaxed;
        Self::resolve(self.on.load(Relaxed), self.time.load(Relaxed))
    }

    #[doc(hidden)] pub fn record_portal_on(&self, enabled: bool) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let time = self.time.load(Relaxed);
        let mut prev = self.on.load(Relaxed);
        loop {
            let next = ((prev | Self::PORTAL_ON_KNOWN) & !Self::PORTAL_ON_OFF) | if enabled { 0 } else { Self::PORTAL_ON_OFF };
            match self.on.compare_exchange_weak(prev, next, Relaxed, Relaxed) {
                Ok(_) => return Self::effective(prev, time) != Self::effective(next, time),
                Err(actual) => prev = actual,
            }
        }
    }

    #[doc(hidden)] pub fn record_fallback_on(&self, enabled: bool) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let time = self.time.load(Relaxed);
        let mut prev = self.on.load(Relaxed);
        loop {
            if prev & Self::PORTAL_ON_KNOWN != 0 { return false; }
            let next = ((prev | Self::FALLBACK_ON_KNOWN) & !Self::FALLBACK_ON_OFF) | if enabled { 0 } else { Self::FALLBACK_ON_OFF };
            match self.on.compare_exchange_weak(prev, next, Relaxed, Relaxed) {
                Ok(_) => return Self::effective(prev, time) != Self::effective(next, time),
                Err(actual) => prev = actual,
            }
        }
    }

    #[doc(hidden)] pub fn record_portal_time(&self, ms: u32) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let on = self.on.load(Relaxed);
        let next = Self::encode_time(ms) | Self::PORTAL_TIME_BIT;
        let prev = self.time.swap(next, Relaxed);
        Self::effective(on, prev) != Self::effective(on, next)
    }

    #[doc(hidden)] pub fn record_fallback_time(&self, ms: u32) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let on = self.on.load(Relaxed);
        let next = Self::encode_time(ms);
        let mut prev = self.time.load(Relaxed);
        loop {
            if prev & Self::PORTAL_TIME_BIT != 0 { return false; }
            match self.time.compare_exchange_weak(prev, next, Relaxed, Relaxed) {
                Ok(_) => return Self::effective(on, prev) != Self::effective(on, next),
                Err(actual) => prev = actual,
            }
        }
    }
}
