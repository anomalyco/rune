//! The user's "Show scroll bars" and "Click in the scroll bar to" preferences, and the
//! pointing-device scroller style.
//!
//! macOS reads `AppleShowScrollBars`, `AppleScrollerPagingBehavior` and
//! `NSScroller.preferredScrollerStyle`, and follows
//! `NSPreferredScrollerStyleDidChangeNotification` while windows are open; Windows reads
//! Settings › Accessibility › Visual effects › "Always show scrollbars" via
//! `Windows.UI.ViewManagement.UISettings::AutoHideScrollBars` and follows
//! `UISettings::AutoHideScrollBarsChanged` on Windows 10 1809 and later (with
//! `HKCU\Control Panel\Accessibility\DynamicScrollbars` as cold-launch and pre-1809 fallback,
//! refreshed on `WM_SETTINGCHANGE`, window focus and reveal); Linux reads GNOME's
//! `org.gnome.desktop.interface` `overlay-scrolling` via the shared XDG Settings portal watcher
//! (`org.freedesktop.portal.Settings` `ReadOne`/`Read` and live `SettingChanged`, with a one-shot
//! off-UI-thread `libgio` GSettings fallback); iOS always uses overlay scroll bars; other
//! platforms and headless runs default to [`ScrollBars::WhenScrolling`].

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac;
#[cfg(any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks"))]
#[doc(hidden)] pub mod portal;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod win;

#[cfg(any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks"))]
#[doc(hidden)] pub use portal::PortalOverlayScrolling;

pub use rune_core::system_prefs::ScrollBars;
#[doc(hidden)] pub use rune_core::system_prefs::SystemScrollBars;

#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn parse_show_scroll_bars(raw: Option<&str>) -> ScrollBars {
    match raw {
        Some("Always") => ScrollBars::Always,
        Some("WhenScrolling") => ScrollBars::WhenScrolling,
        _ => ScrollBars::Automatic,
    }
}

/// Maps WinRT `Windows.UI.ViewManagement.UISettings::AutoHideScrollBars()` (`IUISettings5`,
/// Windows 10 1809+) to [`ScrollBars`]: `false` means "Always show scrollbars" is on.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn from_windows_auto_hide(auto_hide: bool) -> ScrollBars {
    if auto_hide { ScrollBars::WhenScrolling } else { ScrollBars::Always }
}

/// Maps Windows `HKCU\Control Panel\Accessibility\DynamicScrollbars` (`REG_DWORD`) to
/// [`ScrollBars`]: `0` means always shown, non-zero means auto-hide, missing falls back to
/// [`SystemScrollBars::DEFAULT`].
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn from_windows_dynamic_scrollbars(raw: Option<u32>) -> ScrollBars {
    match raw {
        Some(0) => ScrollBars::Always,
        Some(_) | None => SystemScrollBars::DEFAULT.bars,
    }
}

/// Resolves Windows' scroll-bar preference, preferring WinRT `UISettings::AutoHideScrollBars`
/// over the `DynamicScrollbars` registry value and defaulting to [`SystemScrollBars::DEFAULT`].
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn resolve_windows_scroll_bars(
    auto_hide: Option<bool>,
    dynamic_scrollbars: Option<u32>,
) -> SystemScrollBars {
    let bars = match auto_hide {
        Some(v) => from_windows_auto_hide(v),
        None => from_windows_dynamic_scrollbars(dynamic_scrollbars),
    };
    SystemScrollBars { bars, ..SystemScrollBars::DEFAULT }
}

/// Maps GNOME's `org.gnome.desktop.interface` `overlay-scrolling` boolean (`Some(false)` = always
/// show scroll bars; `Some(true)` or absent = overlay while scrolling) to [`ScrollBars`].
#[cfg(any(target_os = "linux", test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn from_linux_overlay_scrolling(overlay_scrolling: Option<bool>) -> ScrollBars {
    match overlay_scrolling {
        Some(false) => ScrollBars::Always,
        Some(true) | None => SystemScrollBars::DEFAULT.bars,
    }
}

/// Lock-free process cache for Windows' scroll-bar preference with a change generation counter.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub struct WindowsCache {
    /// `0` = unset, `1` = `WhenScrolling`, `2` = `Always`.
    #[doc(hidden)] pub value: std::sync::atomic::AtomicU8,
    /// Bumped whenever `refresh` changes an already-populated preference.
    #[doc(hidden)] pub generation: std::sync::atomic::AtomicUsize,
}

#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
impl WindowsCache {
    const UNSET: u8 = 0;
    const WHEN_SCROLLING: u8 = 1;
    const ALWAYS: u8 = 2;

    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            value: std::sync::atomic::AtomicU8::new(Self::UNSET),
            generation: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    const fn encode(bars: ScrollBars) -> u8 {
        match bars {
            ScrollBars::Always => Self::ALWAYS,
            ScrollBars::WhenScrolling | ScrollBars::Automatic => Self::WHEN_SCROLLING,
        }
    }

    const fn decode(raw: u8) -> Option<ScrollBars> {
        match raw {
            Self::WHEN_SCROLLING => Some(ScrollBars::WhenScrolling),
            Self::ALWAYS => Some(ScrollBars::Always),
            _ => None,
        }
    }

    #[doc(hidden)] pub const fn state(bars: ScrollBars) -> SystemScrollBars {
        SystemScrollBars { bars, ..SystemScrollBars::DEFAULT }
    }

    #[doc(hidden)] pub fn get(&self) -> Option<SystemScrollBars> {
        Self::decode(self.value.load(std::sync::atomic::Ordering::Acquire)).map(Self::state)
    }

    /// Returns the cached preference without I/O, or populates it once with `read`. Uses
    /// `compare_exchange` so a cold-launch registry read never overwrites a concurrent WinRT
    /// update published by the background watcher.
    #[doc(hidden)] pub fn get_or_init(&self, read: impl FnOnce() -> ScrollBars) -> SystemScrollBars {
        if let Some(cached) = self.get() {
            return cached;
        }
        let bars = read();
        let encoded = Self::encode(bars);
        match self.value.compare_exchange(
            Self::UNSET,
            encoded,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        ) {
            Ok(_) => Self::state(bars),
            Err(existing) => Self::state(Self::decode(existing).unwrap_or(bars)),
        }
    }

    /// Stores `bars` and returns `(state, changed)` where `changed` is `true` only when a
    /// previously populated preference actually transitioned to a different value.
    #[doc(hidden)] pub fn refresh(&self, bars: ScrollBars) -> (SystemScrollBars, bool) {
        let encoded = Self::encode(bars);
        let prev = self.value.swap(encoded, std::sync::atomic::Ordering::AcqRel);
        let changed = prev != Self::UNSET && prev != encoded;
        if changed {
            self.generation.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        (Self::state(bars), changed)
    }

    /// Returns a non-zero monotonic generation stamp once populated, or `0` while unset.
    #[doc(hidden)] pub fn paint_generation(&self) -> u64 {
        let stamp = self.generation.load(std::sync::atomic::Ordering::Acquire) as u64;
        if self.value.load(std::sync::atomic::Ordering::Acquire) == Self::UNSET {
            return 0;
        }
        stamp.wrapping_add(1).max(1)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn generation(&self) -> usize {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }
}

rune_core::tls::thread_local! {
    static VIEW_SCOPE: std::cell::Cell<Option<(SystemScrollBars, u64)>> = const { std::cell::Cell::new(None) };
}

/// Holds a runtime's scroll-bar preference and id for [`system_scroll_bars`] during a view build.
#[must_use]
#[doc(hidden)] pub struct Scope(Option<(SystemScrollBars, u64)>);

#[doc(hidden)] pub fn scope(bars: SystemScrollBars, runtime_id: u64) -> Scope {
    rune_runtime::runtime::host_hooks::ensure_el_hooks();
    Scope(VIEW_SCOPE.with(|c| c.replace(Some((bars, runtime_id)))))
}

impl Drop for Scope {
    fn drop(&mut self) {
        VIEW_SCOPE.with(|c| c.set(self.0));
    }
}

#[doc(hidden)] pub fn scoped() -> Option<SystemScrollBars> {
    VIEW_SCOPE.with(std::cell::Cell::get).map(|(bars, _)| bars)
}

#[doc(hidden)]
pub fn current_runtime_id() -> u64 {
    VIEW_SCOPE.with(std::cell::Cell::get).map_or(0, |(_, id)| id)
}

/// The user's "Show scroll bars" preference: the building window's setting inside a view, or the
/// host setting outside one (`AppleShowScrollBars` on macOS, `UISettings.AutoHideScrollBars` /
/// `HKCU\Control Panel\Accessibility\DynamicScrollbars` on Windows,
/// `org.gnome.desktop.interface` `overlay-scrolling` on Linux, [`ScrollBars::WhenScrolling`]
/// elsewhere and headless).
pub fn system_scroll_bars() -> ScrollBars {
    rune_runtime::runtime::host_hooks::ensure_el_hooks();
    scoped().unwrap_or_else(current).bars
}

/// Whether the connected pointing device prefers overlay scroll bars: the building window's
/// setting inside a view, or `NSScroller.preferredScrollerStyle == .overlay` on macOS (`true`
/// elsewhere and headless).
pub fn system_scroller_overlay() -> bool {
    scoped().unwrap_or_else(current).scroller_overlay
}

/// Whether a click in a scroll bar's track jumps to the spot clicked rather than paging toward
/// it (System Settings › Appearance › "Click in the scroll bar to"): the building window's setting
/// inside a view, or `AppleScrollerPagingBehavior` on macOS (`false`, paging, elsewhere and
/// headless). Option-click does the other.
pub fn system_scroller_jumps() -> bool {
    scoped().unwrap_or_else(current).jump_to_click
}

/// Lock-free monotonic generation stamp for [`current`], or `0` when the active platform cache is
/// not yet initialized (or has no generation tracker).
///
/// Bumped whenever the OS reports a scroll-bar preference change so `Host::paint` skips mutex
/// locks and redundant runtime writes on steady frames via a single atomic load.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn generation() -> u64 {
    let platform = platform_generation();
    #[cfg(any(test, feature = "test-hooks"))]
    {
        let override_stamp = test_overrides::generation();
        if override_stamp != 0 {
            return if platform == 0 {
                0
            } else {
                let mixed =
                    platform.wrapping_add(override_stamp.wrapping_mul(0x9e37_79b9_7f4a_7c15));
                if mixed == 0 { 1 } else { mixed }
            };
        }
    }
    platform
}

#[cfg(not(target_arch = "wasm32"))]
fn platform_generation() -> u64 {
    #[cfg(target_os = "macos")]
    { mac::generation() }
    #[cfg(target_os = "windows")]
    { win::generation() }
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    { linux::generation() }
    #[cfg(all(target_os = "linux", not(feature = "dbus")))]
    { 0 }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    { 1 }
}

#[doc(hidden)] pub fn current() -> SystemScrollBars {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::get() { return v; }
    #[cfg(target_os = "macos")]
    return mac::current();
    #[cfg(target_os = "windows")]
    return win::current();
    #[cfg(target_os = "linux")]
    return linux::current();
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    SystemScrollBars::DEFAULT
}

#[doc(hidden)] pub fn reread() -> SystemScrollBars {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(v) = test_overrides::get() { return v; }
    #[cfg(target_os = "macos")]
    return mac::reread();
    #[cfg(target_os = "windows")]
    return win::reread();
    #[cfg(target_os = "linux")]
    return linux::reread();
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    SystemScrollBars::DEFAULT
}

/// Starts following OS scroll-bar preference changes (`NSPreferredScrollerStyleDidChangeNotification`
/// on macOS; `UISettings::AutoHideScrollBarsChanged` off the UI thread on Windows; the shared
/// XDG Settings portal watcher on Linux), once per process: each change updates the cached
/// preference and asks every window to redraw, which hands it to its runtime. Main thread.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn watch() {
    #[cfg(target_os = "macos")]
    mac::watch();
    #[cfg(target_os = "windows")]
    win::watch();
    #[cfg(target_os = "linux")]
    linux::watch();
}

/// Registers `window` to redraw whenever the OS notifies a live scroll-bar preference change.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn follow(window: &std::sync::Arc<winit::window::Window>) {
    #[cfg(target_os = "windows")]
    win::follow(window);
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Refreshes Windows' cached scroll-bar preference on `WM_SETTINGCHANGE` and requests redraws
/// on tracked windows if the preference changed.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn notify_wm_setting_change() {
    win::notify_wm_setting_change();
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn attach_windows_ui_settings(settings: &crate::platform::win32::win_com::ui_settings::UISettings) {
    win::attach_ui_settings(settings);
}

/// Off-UI-thread fallback read for GNOME's `org.gnome.desktop.interface` `overlay-scrolling`
/// boolean via `libgio-2.0.so.0` when the XDG Settings portal does not answer the key, or when
/// Rune is built without the `dbus` feature. Never spawns a subprocess.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn read_linux_fallback() -> Option<bool> {
    if crate::platform::preferences::left_to_app() {
        return None;
    }
    linux::gnome_overlay_scrolling()
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn linux_fallback_late_changed() -> bool {
    linux::late_changed()
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub mod test_overrides {
    use std::cell::Cell;

    use super::SystemScrollBars;

    rune_core::tls::thread_local! {
        static STATE: Cell<Option<SystemScrollBars>> = const { Cell::new(None) };
        #[cfg(not(target_arch = "wasm32"))]
        static GENERATION: Cell<u64> = const { Cell::new(0) };
    }

    #[doc(hidden)] pub fn get() -> Option<SystemScrollBars> {
        STATE.with(Cell::get)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn generation() -> u64 {
        GENERATION.with(Cell::get)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn bump() {
        GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
    }

    #[must_use]
    #[doc(hidden)] pub struct Guard {
        prev: Option<SystemScrollBars>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            STATE.with(|c| c.set(self.prev));
            #[cfg(not(target_arch = "wasm32"))]
            bump();
        }
    }

    #[doc(hidden)] pub fn set(state: SystemScrollBars) -> Guard {
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
        let prev = STATE.with(|c| c.replace(Some(state)));
        #[cfg(not(target_arch = "wasm32"))]
        bump();
        Guard { prev }
    }
}
