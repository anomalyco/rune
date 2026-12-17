use std::sync::Mutex;

use super::{SystemAccent, color_from_srgb_rgba8};
use crate::Color;

/// Whether a Windows `WM_SETTINGCHANGE` area string (`lParam`) announces an immersive colour set
/// update: matches `"ImmersiveColorSet"` (ASCII case-insensitive, broadcast by Windows Settings on
/// Light/Dark and accent switches) or `None` (`lParam == 0`, generic settings broadcast).
#[doc(hidden)] pub fn is_immersive_color_set_area(area: Option<&[u16]>) -> bool {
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

/// Converts a Win32 `COLORREF` (`0x00BBGGRR`, as returned by `GetSysColor`) into an opaque linear
/// sRGB Rune [`Color`].
#[doc(hidden)] pub fn color_from_colorref(colorref: u32) -> Color {
    let r = (colorref & 0xff) as u8;
    let g = ((colorref >> 8) & 0xff) as u8;
    let b = ((colorref >> 16) & 0xff) as u8;
    color_from_srgb_rgba8(r, g, b, 0xff)
}

/// Builds a Windows [`SystemAccent`] from WinUI's light (`UIColorType::AccentDark1`) and dark
/// (`UIColorType::AccentLight2`) sRGB RGBA8 readings, returning `None` when either is missing.
#[doc(hidden)] pub fn try_windows_accent_from_rgba8(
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
#[doc(hidden)] pub fn try_windows_accent_from_rgba8_with_selection(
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
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn windows_accent_from_rgba8(
    light_accent_dark1: Option<[u8; 4]>,
    dark_accent_light2: Option<[u8; 4]>,
) -> SystemAccent {
    try_windows_accent_from_rgba8(light_accent_dark1, dark_accent_light2)
        .unwrap_or(SystemAccent::DEFAULT)
}

/// Thread-safe cached [`SystemAccent`] shared by the Windows reader and deterministic unit tests.
#[doc(hidden)] pub struct AccentCache {
    current: Mutex<Option<SystemAccent>>,
}

impl AccentCache {
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }

    /// Returns the cached accent, initializing it once with `read` (falling back to
    /// [`SystemAccent::DEFAULT`] when `read` returns `None`). `read` runs without holding the lock.
    #[doc(hidden)] pub fn get_or_init(&self, read: impl FnOnce() -> Option<SystemAccent>) -> SystemAccent {
        let cached = *self.current.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cached {
            return cached;
        }
        let accent = read().unwrap_or(SystemAccent::DEFAULT);
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        *guard.get_or_insert(accent)
    }

    /// Stores a newly sampled accent. Returns `true` when the cache already held a different value
    /// so live windows know to redraw.
    #[doc(hidden)] pub fn store(&self, accent: SystemAccent) -> bool {
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let prev = guard.replace(accent);
        prev.is_some_and(|old| old != accent)
    }

    /// Refreshes the cache on a matching settings notification (`WM_SETTINGCHANGE`
    /// `"ImmersiveColorSet"` or `UISettings.ColorValuesChanged`).
    ///
    /// Preserves any already-cached accent when `read` returns `None`. Returns `true` only when the
    /// cached accent changed and windows should redraw.
    #[doc(hidden)] pub fn refresh_if(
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
    #[doc(hidden)] pub fn reread(&self, read: impl FnOnce() -> Option<SystemAccent>) -> SystemAccent {
        if let Some(accent) = read() {
            *self.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(accent);
            return accent;
        }
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        *guard.get_or_insert(SystemAccent::DEFAULT)
    }
}

#[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
#[doc(hidden)] pub use live::read;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use live::attach_ui_settings;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use live::{current, follow, refresh, reread};

#[cfg(target_os = "windows")]
mod live {
    use std::sync::{Arc, Mutex, Weak};
    use winit::window::Window;

    use super::{AccentCache, SystemAccent, try_windows_accent_from_rgba8_with_selection};

    static CACHE: AccentCache = AccentCache::new();
    static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());

    #[allow(unsafe_code)]
    fn read_highlight_colorref() -> u32 {
        use rune_win32::Win32::Graphics::Gdi::GetSysColor;
        // `COLOR_HIGHLIGHT` (13) is a read-only Win32 system colour index.
        // SAFETY: `GetSysColor` reads a standard static system colour table entry.
        unsafe { GetSysColor(13) }
    }

    fn read_from(settings: &crate::platform::win32::win_com::ui_settings::UISettings) -> Option<SystemAccent> {
        use crate::platform::win32::win_com::ui_settings::{UI_COLOR_TYPE_ACCENT_DARK1, UI_COLOR_TYPE_ACCENT_LIGHT2};
        let light = settings.get_color_value(UI_COLOR_TYPE_ACCENT_DARK1).ok()?;
        let dark = settings.get_color_value(UI_COLOR_TYPE_ACCENT_LIGHT2).ok()?;
        try_windows_accent_from_rgba8_with_selection(
            Some([light.r, light.g, light.b, light.a]),
            Some([dark.r, dark.g, dark.b, dark.a]),
            Some(read_highlight_colorref()),
        )
    }

    #[doc(hidden)] pub fn read() -> Option<SystemAccent> {
        let settings = crate::platform::win32::winrt::shared_ui_settings()?;
        read_from(settings)
    }

    #[doc(hidden)] pub fn current() -> SystemAccent {
        CACHE.get_or_init(read)
    }

    #[doc(hidden)] pub fn reread() -> SystemAccent {
        CACHE.reread(read)
    }

    #[doc(hidden)] pub fn refresh() {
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

    #[doc(hidden)] pub fn follow(window: &Arc<Window>) {
        let weak = Arc::downgrade(window);
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        if !windows.iter().any(|w| w.ptr_eq(&weak)) {
            windows.push(weak);
        }
        drop(windows);
        crate::platform::win32::winrt::ensure_ui_settings_watch();
    }

    #[doc(hidden)] pub fn attach_ui_settings(settings: &crate::platform::win32::win_com::ui_settings::UISettings) {
        if let Some(accent) = read_from(settings)
            && CACHE.store(accent)
        {
            redraw_windows();
        }
        settings
            .color_values_changed(|sender| {
                if let Some(s) = sender
                    && let Some(accent) = read_from(s)
                    && CACHE.store(accent)
                {
                    redraw_windows();
                }
            })
            .ok();
    }
}
