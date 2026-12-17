//! Windows OS app appearance (`AppsUseLightTheme`) reader, cache, and redraw subscribers.

use std::sync::atomic::{AtomicU8, Ordering};
#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex, Weak};

/// Decodes Windows' `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
/// `AppsUseLightTheme` DWORD into whether OS app appearance is dark:
/// `0` -> `Some(true)` (dark), any non-zero value -> `Some(false)` (light), absent -> `None`.
#[doc(hidden)] pub const fn apps_use_light_theme_is_dark(value: Option<u32>) -> Option<bool> {
    match value {
        Some(0) => Some(true),
        Some(_) => Some(false),
        None => None,
    }
}

/// Lock-free cache for Windows' `AppsUseLightTheme` preference (`Option<bool>`), refreshed on
/// `WM_SETTINGCHANGE`, focus, overlay reveal, `ThemeChanged`, and `ColorScheme` changes so
/// 120 Hz redraws perform a single atomic load without touching the registry.
#[doc(hidden)] pub struct WindowsSystemDarkCache(AtomicU8);

impl WindowsSystemDarkCache {
    const UNSET: u8 = 0;
    const NONE: u8 = 1;
    const LIGHT: u8 = 2;
    const DARK: u8 = 3;

    #[doc(hidden)] pub const fn new() -> Self {
        Self(AtomicU8::new(Self::UNSET))
    }

    const fn encode(dark: Option<bool>) -> u8 {
        match dark {
            None => Self::NONE,
            Some(false) => Self::LIGHT,
            Some(true) => Self::DARK,
        }
    }

    const fn decode(raw: u8) -> Option<Option<bool>> {
        match raw {
            Self::NONE => Some(None),
            Self::LIGHT => Some(Some(false)),
            Self::DARK => Some(Some(true)),
            _ => None,
        }
    }

    /// Returns the cached reading, initializing it from `read` on first query.
    #[doc(hidden)] pub fn get_or_init(&self, read: impl FnOnce() -> Option<bool>) -> Option<bool> {
        if let Some(dark) = Self::decode(self.0.load(Ordering::Acquire)) {
            return dark;
        }
        let dark = read();
        self.0.store(Self::encode(dark), Ordering::Release);
        dark
    }

    /// Stores a fresh reading and returns `(dark, changed)` where `changed` is `true` only when
    /// a previously cached reading existed and differed from `dark`.
    #[doc(hidden)] pub fn refresh(&self, dark: Option<bool>) -> (Option<bool>, bool) {
        let next = Self::encode(dark);
        let prev = self.0.swap(next, Ordering::AcqRel);
        (dark, prev != Self::UNSET && prev != next)
    }
}

#[cfg(target_os = "windows")]
static SYSTEM_DARK: WindowsSystemDarkCache = WindowsSystemDarkCache::new();

#[cfg(target_os = "windows")]
static THEME_WINDOWS: Mutex<Vec<Weak<winit::window::Window>>> = Mutex::new(Vec::new());

#[cfg(target_os = "windows")]
fn read_registry() -> Option<bool> {
    let val = rune_core::win_reg::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .ok()
        .and_then(|key| crate::platform::win32::win_com::read_u32_lossless(&key, "AppsUseLightTheme"));
    apps_use_light_theme_is_dark(val)
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn current() -> Option<bool> {
    SYSTEM_DARK.get_or_init(read_registry)
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn reread() -> Option<bool> {
    SYSTEM_DARK.refresh(read_registry()).0
}

/// Registers `window` to redraw when Windows broadcasts `WM_SETTINGCHANGE` with a changed
/// `AppsUseLightTheme` value (even while an explicit `ColorScheme` override pins its frame).
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn follow(window: &Arc<winit::window::Window>) {
    let weak = Arc::downgrade(window);
    let mut windows = THEME_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.retain(|w| w.strong_count() > 0);
    if !windows.iter().any(|w| w.ptr_eq(&weak)) {
        windows.push(weak);
    }
}

/// Refreshes Windows' cached `AppsUseLightTheme` preference on `WM_SETTINGCHANGE` and requests
/// redraws on tracked windows when it changed.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn on_setting_change() {
    if SYSTEM_DARK.refresh(read_registry()).1 {
        let live: Vec<_> = {
            let mut windows = THEME_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
            windows.retain(|w| w.strong_count() > 0);
            windows.iter().filter_map(Weak::upgrade).collect()
        };
        for window in live {
            window.request_redraw();
        }
    }
}
