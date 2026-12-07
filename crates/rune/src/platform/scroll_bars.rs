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
//! refreshed on `WM_SETTINGCHANGE`, window focus and reveal); iOS always uses overlay scroll bars;
//! other platforms and headless runs default to [`ScrollBars::WhenScrolling`].

/// The system's "Show scroll bars" preference (System Settings › Appearance on macOS;
/// Settings › Accessibility › Visual effects › "Always show scrollbars" on Windows).
///
/// Read it with [`system_scroll_bars`], or in a view with [`Cx::scroll_bars`](crate::Cx::scroll_bars)
/// and [`Cx::overlay_scroll_bars`](crate::Cx::overlay_scroll_bars), which re-run the view and its
/// memos when the preference or connected pointing device changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScrollBars {
    /// Follow the connected pointing device (`NSScroller.preferredScrollerStyle` on macOS):
    /// overlay with a trackpad or touch surface, always shown with a mouse.
    Automatic,
    /// Overlay over the content while scrolling and fade out after a short rest.
    #[default]
    WhenScrolling,
    /// Show whenever content overflows.
    Always,
}

impl ScrollBars {
    /// Whether scroll bars overlay and fade out at rest, given whether the pointing device prefers
    /// overlay scrollers (`NSScroller.preferredScrollerStyle == .overlay` on macOS). iOS always
    /// uses overlay scroll bars.
    pub const fn is_overlay(self, scroller_overlay: bool) -> bool {
        #[cfg(target_os = "ios")]
        {
            let _ = scroller_overlay;
            return true;
        }
        #[cfg(not(target_os = "ios"))]
        match self {
            Self::Automatic => scroller_overlay,
            Self::WhenScrolling => true,
            Self::Always => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SystemScrollBars {
    pub bars: ScrollBars,
    pub scroller_overlay: bool,
    /// A click in the track jumps to the spot clicked instead of paging toward it.
    pub jump_to_click: bool,
}

impl SystemScrollBars {
    pub const DEFAULT: Self = Self { bars: ScrollBars::WhenScrolling, scroller_overlay: true, jump_to_click: false };

    pub const fn is_overlay(self) -> bool {
        self.bars.is_overlay(self.scroller_overlay)
    }

    pub const fn with_override(self, bars: Option<ScrollBars>) -> Self {
        match bars {
            Some(bars) => Self { bars, ..self },
            None => self,
        }
    }
}

impl Default for SystemScrollBars {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(any(target_os = "macos", test))]
fn parse_show_scroll_bars(raw: Option<&str>) -> ScrollBars {
    match raw {
        Some("Always") => ScrollBars::Always,
        Some("WhenScrolling") => ScrollBars::WhenScrolling,
        _ => ScrollBars::Automatic,
    }
}

/// Maps WinRT `Windows.UI.ViewManagement.UISettings::AutoHideScrollBars()` (`IUISettings5`,
/// Windows 10 1809+) to [`ScrollBars`]: `false` means "Always show scrollbars" is on.
#[cfg(any(target_os = "windows", test))]
pub(crate) const fn from_windows_auto_hide(auto_hide: bool) -> ScrollBars {
    if auto_hide { ScrollBars::WhenScrolling } else { ScrollBars::Always }
}

/// Maps Windows `HKCU\Control Panel\Accessibility\DynamicScrollbars` (`REG_DWORD`) to
/// [`ScrollBars`]: `0` means always shown, non-zero means auto-hide, missing falls back to
/// [`SystemScrollBars::DEFAULT`].
#[cfg(any(target_os = "windows", test))]
pub(crate) const fn from_windows_dynamic_scrollbars(raw: Option<u32>) -> ScrollBars {
    match raw {
        Some(0) => ScrollBars::Always,
        Some(_) | None => SystemScrollBars::DEFAULT.bars,
    }
}

/// Resolves Windows' scroll-bar preference, preferring WinRT `UISettings::AutoHideScrollBars`
/// over the `DynamicScrollbars` registry value and defaulting to [`SystemScrollBars::DEFAULT`].
#[cfg(any(target_os = "windows", test))]
pub(crate) const fn resolve_windows_scroll_bars(
    auto_hide: Option<bool>,
    dynamic_scrollbars: Option<u32>,
) -> SystemScrollBars {
    let bars = match auto_hide {
        Some(v) => from_windows_auto_hide(v),
        None => from_windows_dynamic_scrollbars(dynamic_scrollbars),
    };
    SystemScrollBars { bars, ..SystemScrollBars::DEFAULT }
}

/// Lock-free process cache for Windows' scroll-bar preference with a change generation counter.
#[cfg(any(target_os = "windows", test))]
struct WindowsCache {
    /// `0` = unset, `1` = `WhenScrolling`, `2` = `Always`.
    value: std::sync::atomic::AtomicU8,
    /// Bumped whenever `refresh` changes an already-populated preference.
    generation: std::sync::atomic::AtomicUsize,
}

#[cfg(any(target_os = "windows", test))]
impl WindowsCache {
    const UNSET: u8 = 0;
    const WHEN_SCROLLING: u8 = 1;
    const ALWAYS: u8 = 2;

    const fn new() -> Self {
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

    const fn state(bars: ScrollBars) -> SystemScrollBars {
        SystemScrollBars { bars, ..SystemScrollBars::DEFAULT }
    }

    fn get(&self) -> Option<SystemScrollBars> {
        Self::decode(self.value.load(std::sync::atomic::Ordering::Acquire)).map(Self::state)
    }

    /// Returns the cached preference without I/O, or populates it once with `read`. Uses
    /// `compare_exchange` so a cold-launch registry read never overwrites a concurrent WinRT
    /// update published by the background watcher.
    fn get_or_init(&self, read: impl FnOnce() -> ScrollBars) -> SystemScrollBars {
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
    fn refresh(&self, bars: ScrollBars) -> (SystemScrollBars, bool) {
        let encoded = Self::encode(bars);
        let prev = self.value.swap(encoded, std::sync::atomic::Ordering::AcqRel);
        let changed = prev != Self::UNSET && prev != encoded;
        if changed {
            self.generation.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        (Self::state(bars), changed)
    }

    #[cfg(test)]
    fn generation(&self) -> usize {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }
}

thread_local! {
    static VIEW_SCOPE: std::cell::Cell<Option<(SystemScrollBars, u64)>> = const { std::cell::Cell::new(None) };
}

/// Holds a runtime's scroll-bar preference and id for [`system_scroll_bars`] during a view build.
#[must_use]
pub(crate) struct Scope(Option<(SystemScrollBars, u64)>);

pub(crate) fn scope(bars: SystemScrollBars, runtime_id: u64) -> Scope {
    Scope(VIEW_SCOPE.with(|c| c.replace(Some((bars, runtime_id)))))
}

impl Drop for Scope {
    fn drop(&mut self) {
        VIEW_SCOPE.with(|c| c.set(self.0));
    }
}

pub(crate) fn scoped() -> Option<SystemScrollBars> {
    VIEW_SCOPE.with(std::cell::Cell::get).map(|(bars, _)| bars)
}

#[doc(hidden)]
pub fn current_runtime_id() -> u64 {
    VIEW_SCOPE.with(std::cell::Cell::get).map_or(0, |(_, id)| id)
}

/// The user's "Show scroll bars" preference: the building window's setting inside a view, or the
/// host setting outside one (`AppleShowScrollBars` on macOS, `UISettings.AutoHideScrollBars` /
/// `HKCU\Control Panel\Accessibility\DynamicScrollbars` on Windows, [`ScrollBars::WhenScrolling`]
/// elsewhere and headless).
pub fn system_scroll_bars() -> ScrollBars {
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

pub(crate) fn current() -> SystemScrollBars {
    #[cfg(test)]
    if let Some(v) = test_overrides::get() { return v; }
    #[cfg(target_os = "macos")]
    return mac::current();
    #[cfg(target_os = "windows")]
    return win::current();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    SystemScrollBars::DEFAULT
}

pub(crate) fn reread() -> SystemScrollBars {
    #[cfg(test)]
    if let Some(v) = test_overrides::get() { return v; }
    #[cfg(target_os = "macos")]
    return mac::reread();
    #[cfg(target_os = "windows")]
    return win::reread();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    SystemScrollBars::DEFAULT
}

/// Starts following OS scroll-bar preference changes (`NSPreferredScrollerStyleDidChangeNotification`
/// on macOS; `UISettings::AutoHideScrollBarsChanged` off the UI thread on Windows), once per
/// process: each change rereads the preference and asks every window to redraw, which hands it to
/// its runtime. Main thread.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn watch() {
    #[cfg(target_os = "macos")]
    mac::watch();
    #[cfg(target_os = "windows")]
    win::watch();
}

/// Registers `window` to redraw whenever the OS notifies a live scroll-bar preference change.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn follow(window: &std::sync::Arc<winit::window::Window>) {
    #[cfg(target_os = "windows")]
    win::follow(window);
    #[cfg(not(target_os = "windows"))]
    let _ = window;
}

/// Refreshes Windows' cached scroll-bar preference on `WM_SETTINGCHANGE` and requests redraws
/// on tracked windows if the preference changed.
#[cfg(target_os = "windows")]
pub(crate) fn notify_wm_setting_change() {
    win::notify_wm_setting_change();
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac {
    use super::{SystemScrollBars, parse_show_scroll_bars};
    use objc2::{MainThreadMarker, class, msg_send, rc::Retained, runtime::{AnyObject, Bool}};
    use objc2_foundation::{NSString, NSUserDefaults};
    use std::{cell::Cell, sync::Mutex};

    const OVERLAY_STYLE: isize = 1;

    static CURRENT: Mutex<Option<SystemScrollBars>> = Mutex::new(None);

    pub(super) fn current() -> SystemScrollBars {
        let mut cur = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        if cur.is_none() && MainThreadMarker::new().is_some() {
            *cur = Some(read());
        }
        cur.unwrap_or_default()
    }

    pub(super) fn reread() -> SystemScrollBars {
        let mut cur = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        if MainThreadMarker::new().is_some() {
            *cur = Some(read());
        }
        cur.unwrap_or_default()
    }

    fn read() -> SystemScrollBars {
        // SAFETY: main thread (`MainThreadMarker` checked by callers); `standardUserDefaults`
        // returns a valid shared instance and `NSScroller.preferredScrollerStyle` returns NSInteger.
        unsafe {
            let pref = NSUserDefaults::standardUserDefaults()
                .stringForKey(&NSString::from_str("AppleShowScrollBars"))
                .map(|s| s.to_string());
            let style: isize = msg_send![class!(NSScroller), preferredScrollerStyle];
            let jump_to_click = NSUserDefaults::standardUserDefaults()
                .boolForKey(&NSString::from_str("AppleScrollerPagingBehavior"));
            SystemScrollBars {
                bars: parse_show_scroll_bars(pref.as_deref()),
                scroller_overlay: style == OVERLAY_STYLE,
                jump_to_click,
            }
        }
    }

    pub(super) fn watch() {
        thread_local! { static WATCHING: Cell<bool> = const { Cell::new(false) }; }
        if MainThreadMarker::new().is_none() || WATCHING.replace(true) {
            return;
        }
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
                    if !view.is_null() {
                        let _: () = msg_send![view, setNeedsDisplay: Bool::YES];
                    }
                }
            }
        });
        // SAFETY: main thread; the observer lives for the process, so its token is leaked.
        unsafe {
            let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
            let name = NSString::from_str("NSPreferredScrollerStyleDidChangeNotification");
            let token: Option<Retained<AnyObject>> = msg_send![
                &*center,
                addObserverForName: &*name,
                object: std::ptr::null::<AnyObject>(),
                queue: std::ptr::null::<AnyObject>(),
                usingBlock: &*block
            ];
            std::mem::forget(token);
        }
    }
}

#[cfg(target_os = "windows")]
mod win {
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    use winit::window::Window;

    use super::{
        SystemScrollBars, WindowsCache, from_windows_auto_hide, resolve_windows_scroll_bars,
    };

    static CACHED: WindowsCache = WindowsCache::new();
    static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());
    static WATCH_STARTED: OnceLock<()> = OnceLock::new();
    /// Keeps the WinRT `UISettings` instance alive for the lifetime of the process so its
    /// `AutoHideScrollBarsChanged` subscription stays registered and live rereads reuse it
    /// without re-activating WinRT.
    static UI_SETTINGS: OnceLock<windows::UI::ViewManagement::UISettings> = OnceLock::new();

    fn read_registry() -> Option<u32> {
        windows_registry::CURRENT_USER
            .open(r"Control Panel\Accessibility")
            .and_then(|key| key.get_u32("DynamicScrollbars"))
            .ok()
    }

    fn read_live() -> SystemScrollBars {
        let auto_hide = UI_SETTINGS.get().and_then(|s| s.AutoHideScrollBars().ok());
        let dynamic = if auto_hide.is_none() { read_registry() } else { None };
        resolve_windows_scroll_bars(auto_hide, dynamic)
    }

    pub(super) fn current() -> SystemScrollBars {
        CACHED.get_or_init(|| read_live().bars)
    }

    pub(super) fn reread() -> SystemScrollBars {
        CACHED.refresh(read_live().bars).0
    }

    pub(super) fn notify_wm_setting_change() {
        if CACHED.refresh(read_live().bars).1 {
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

    /// Reads `Windows.UI.ViewManagement.UISettings::AutoHideScrollBars` directly.
    #[cfg(test)]
    pub(super) fn read_ui_settings() -> Option<bool> {
        let settings = crate::platform::win32::winrt::new_ui_settings().ok()?;
        settings.AutoHideScrollBars().ok()
    }

    pub(super) fn watch() {
        // Subscribe off the UI thread so cold launch never waits on WinRT activation.
        WATCH_STARTED.get_or_init(|| {
            std::thread::Builder::new()
                .name("rune-scroll-bars".into())
                .spawn(subscribe_ui_settings)
                .ok();
        });
    }

    pub(super) fn follow(window: &Arc<Window>) {
        let weak = Arc::downgrade(window);
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        if !windows.iter().any(|w| w.ptr_eq(&weak)) {
            windows.push(weak);
        }
        drop(windows);
        watch();
    }

    fn subscribe_ui_settings() {
        use windows::Foundation::TypedEventHandler;
        use windows::UI::ViewManagement::{UISettings, UISettingsAutoHideScrollBarsChangedEventArgs};

        let Ok(settings) = crate::platform::win32::winrt::new_ui_settings() else { return };
        // `AutoHideScrollBars` requires `IUISettings5` (Windows 10 1809 / build 17763+); on older
        // builds `cast::<IUISettings5>` returns `E_NOINTERFACE` and we stay on the registry +
        // `WM_SETTINGCHANGE` path.
        let Ok(auto_hide) = settings.AutoHideScrollBars() else { return };
        if CACHED.refresh(from_windows_auto_hide(auto_hide)).1 {
            redraw_windows();
        }
        let handler =
            TypedEventHandler::<UISettings, UISettingsAutoHideScrollBarsChangedEventArgs>::new(
                |sender, _| {
                    if let Some(s) = sender.as_ref()
                        && let Ok(auto_hide) = s.AutoHideScrollBars()
                        && CACHED.refresh(from_windows_auto_hide(auto_hide)).1
                    {
                        redraw_windows();
                    }
                    Ok(())
                },
            );
        // Best-effort subscription: even if WinRT event registration declines, keeping `settings`
        // lets focus and `WM_SETTINGCHANGE` rereads query `AutoHideScrollBars` directly.
        settings.AutoHideScrollBarsChanged(&handler).ok();
        UI_SETTINGS.set(settings).ok();
    }
}

#[cfg(test)]
pub(crate) mod test_overrides {
    use std::cell::Cell;

    use super::SystemScrollBars;

    thread_local! {
        static STATE: Cell<Option<SystemScrollBars>> = const { Cell::new(None) };
    }

    pub(super) fn get() -> Option<SystemScrollBars> {
        STATE.with(Cell::get)
    }

    #[must_use]
    pub(crate) struct Guard {
        prev: Option<SystemScrollBars>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            STATE.with(|c| c.set(self.prev));
        }
    }

    pub(crate) fn set(state: SystemScrollBars) -> Guard {
        let prev = STATE.with(|c| c.replace(Some(state)));
        Guard { prev }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::{Cx, El, Env, Runtime, el, memo, text};

    #[test]
    fn defaults_and_resolution_match_system_modes() {
        assert_eq!(ScrollBars::default(), ScrollBars::WhenScrolling);
        assert!(SystemScrollBars::DEFAULT.is_overlay());
        assert!(ScrollBars::WhenScrolling.is_overlay(false));
        assert!(ScrollBars::WhenScrolling.is_overlay(true));
        #[cfg(not(target_os = "ios"))]
        {
            assert!(!ScrollBars::Always.is_overlay(true));
            assert!(!ScrollBars::Always.is_overlay(false));
            assert!(ScrollBars::Automatic.is_overlay(true));
            assert!(!ScrollBars::Automatic.is_overlay(false));
        }
    }

    #[test]
    fn parses_macos_show_scroll_bars_values() {
        assert_eq!(parse_show_scroll_bars(None), ScrollBars::Automatic);
        assert_eq!(parse_show_scroll_bars(Some("Automatic")), ScrollBars::Automatic);
        assert_eq!(parse_show_scroll_bars(Some("WhenScrolling")), ScrollBars::WhenScrolling);
        assert_eq!(parse_show_scroll_bars(Some("Always")), ScrollBars::Always);
        assert_eq!(parse_show_scroll_bars(Some("Unexpected")), ScrollBars::Automatic);
    }

    #[test]
    fn maps_windows_auto_hide_and_dynamic_scrollbars_with_winrt_precedence() {
        assert_eq!(from_windows_auto_hide(false), ScrollBars::Always);
        assert_eq!(from_windows_auto_hide(true), ScrollBars::WhenScrolling);

        assert_eq!(from_windows_dynamic_scrollbars(Some(0)), ScrollBars::Always);
        assert_eq!(from_windows_dynamic_scrollbars(Some(1)), ScrollBars::WhenScrolling);
        assert_eq!(from_windows_dynamic_scrollbars(Some(2)), ScrollBars::WhenScrolling);
        assert_eq!(from_windows_dynamic_scrollbars(Some(u32::MAX)), ScrollBars::WhenScrolling);
        assert_eq!(from_windows_dynamic_scrollbars(None), ScrollBars::WhenScrolling);

        // WinRT AutoHideScrollBars takes precedence over registry DynamicScrollbars.
        let winrt_always = resolve_windows_scroll_bars(Some(false), Some(1));
        assert_eq!(winrt_always.bars, ScrollBars::Always);
        assert!(!winrt_always.jump_to_click);
        #[cfg(not(target_os = "ios"))]
        assert!(!winrt_always.is_overlay());

        assert_eq!(resolve_windows_scroll_bars(Some(false), None).bars, ScrollBars::Always);

        let winrt_auto_hide = resolve_windows_scroll_bars(Some(true), Some(0));
        assert_eq!(winrt_auto_hide.bars, ScrollBars::WhenScrolling);
        assert!(winrt_auto_hide.is_overlay());

        // When WinRT is unavailable (pre-1809 or before background init), fall back to registry.
        assert_eq!(resolve_windows_scroll_bars(None, Some(0)).bars, ScrollBars::Always);
        assert_eq!(resolve_windows_scroll_bars(None, Some(1)).bars, ScrollBars::WhenScrolling);
        assert_eq!(resolve_windows_scroll_bars(None, None), SystemScrollBars::DEFAULT);
    }

    #[test]
    fn windows_cache_refreshes_and_bumps_generation_only_on_change() {
        let cache = WindowsCache::new();
        assert_eq!(cache.generation(), 0);

        // Cold-start population does not bump generation.
        let calls = Cell::new(0usize);
        let initial = cache.get_or_init(|| {
            calls.set(calls.get() + 1);
            ScrollBars::WhenScrolling
        });
        assert_eq!(initial, SystemScrollBars::DEFAULT);
        assert_eq!(calls.get(), 1);
        assert_eq!(cache.generation(), 0);

        // Subsequent cached reads do not invoke the reader again.
        let again = cache.get_or_init(|| {
            calls.set(calls.get() + 1);
            ScrollBars::Always
        });
        assert_eq!(again.bars, ScrollBars::WhenScrolling);
        assert_eq!(calls.get(), 1);

        // Unchanged refresh is a no-op (no duplicate redraw).
        let (same, changed) = cache.refresh(ScrollBars::WhenScrolling);
        assert_eq!(same.bars, ScrollBars::WhenScrolling);
        assert!(!changed);
        assert_eq!(cache.generation(), 0);

        // Turning "Always show scrollbars" on updates state and bumps generation.
        let (always, changed) = cache.refresh(ScrollBars::Always);
        assert_eq!(always.bars, ScrollBars::Always);
        assert!(changed);
        assert_eq!(cache.generation(), 1);
        assert_eq!(cache.get_or_init(|| ScrollBars::WhenScrolling).bars, ScrollBars::Always);

        // Back-to-back WM_SETTINGCHANGE after AutoHideScrollBarsChanged deduplicates.
        let (_, changed) = cache.refresh(ScrollBars::Always);
        assert!(!changed);
        assert_eq!(cache.generation(), 1);

        // Turning "Always show scrollbars" back off returns to WhenScrolling and bumps again.
        let (off, changed) = cache.refresh(ScrollBars::WhenScrolling);
        assert_eq!(off.bars, ScrollBars::WhenScrolling);
        assert!(changed);
        assert_eq!(cache.generation(), 2);

        // Background worker publishing before the first `current()` does not spuriously bump.
        let early = WindowsCache::new();
        let (seeded, changed) = early.refresh(ScrollBars::Always);
        assert_eq!(seeded.bars, ScrollBars::Always);
        assert!(!changed);
        assert_eq!(early.generation(), 0);
        assert_eq!(early.get_or_init(|| ScrollBars::WhenScrolling).bars, ScrollBars::Always);
    }

    #[test]
    fn headless_runtime_stays_default_even_when_host_prefers_always_and_rebuilds_on_change() {
        let always = SystemScrollBars { bars: ScrollBars::Always, ..SystemScrollBars::DEFAULT };
        let _host = test_overrides::set(always);
        // Outside a view, system_scroll_bars() reflects the host setting.
        assert_eq!(system_scroll_bars(), ScrollBars::Always);

        struct State {
            views: Rc<Cell<usize>>,
            memos: Rc<Cell<usize>>,
            seen_cx: Rc<Cell<ScrollBars>>,
            seen_fn: Rc<Cell<ScrollBars>>,
        }

        let views = Rc::new(Cell::new(0usize));
        let memos = Rc::new(Cell::new(0usize));
        let seen_cx = Rc::new(Cell::new(ScrollBars::Automatic));
        let seen_fn = Rc::new(Cell::new(ScrollBars::Automatic));

        let state = State {
            views: views.clone(),
            memos: memos.clone(),
            seen_cx: seen_cx.clone(),
            seen_fn: seen_fn.clone(),
        };
        let mut rt = Runtime::new(
            state,
            |s: &State, cx: &mut Cx<State>| -> El {
                s.views.set(s.views.get() + 1);
                let bars = cx.scroll_bars();
                s.seen_cx.set(bars);
                s.seen_fn.set(system_scroll_bars());
                let mc = s.memos.clone();
                el().size(160.0, 40.0).child(memo("sb-label", 0u8, move || {
                    mc.set(mc.get() + 1);
                    text(format!("{bars:?}"))
                }))
            },
            (160.0, 40.0),
            Env::new(true, 1.0),
        );

        // Headless runtime remains deterministically at SystemScrollBars::DEFAULT.
        assert_eq!(rt.system_scroll_bars(), ScrollBars::WhenScrolling);
        rt.frame(0.0);
        assert_eq!(seen_cx.get(), ScrollBars::WhenScrolling);
        assert_eq!(seen_fn.get(), ScrollBars::WhenScrolling);
        assert_eq!(views.get(), 1);
        assert_eq!(memos.get(), 1);

        // Focus refresh pulls reread() from the host (Always) and rebuilds view + memos.
        crate::input::host_events::refresh_focus_preferences(rt.core_mut(), None);
        assert_eq!(rt.system_scroll_bars(), ScrollBars::Always);
        rt.frame(0.0);
        assert_eq!(seen_cx.get(), ScrollBars::Always);
        assert_eq!(seen_fn.get(), ScrollBars::Always);
        assert_eq!(views.get(), 2);
        assert_eq!(memos.get(), 2);

        // Explicit CLI/window override wins over host preference.
        crate::input::host_events::refresh_focus_preferences(
            rt.core_mut(),
            Some(ScrollBars::WhenScrolling),
        );
        assert_eq!(rt.system_scroll_bars(), ScrollBars::WhenScrolling);
        rt.frame(0.0);
        assert_eq!(views.get(), 3);
        assert_eq!(memos.get(), 3);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_ui_settings_reads_auto_hide_on_calling_and_worker_thread() {
        let direct = win::read_ui_settings();
        let worker = std::thread::spawn(win::read_ui_settings)
            .join()
            .expect("worker thread panicked");
        assert_eq!(direct, worker);
    }
}
