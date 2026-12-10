use std::sync::Mutex;

use super::{SystemAccent, color_from_srgb_rgba8};
use crate::Color;

/// Whether a Windows `WM_SETTINGCHANGE` area string (`lParam`) announces an immersive colour set
/// update: matches `"ImmersiveColorSet"` (ASCII case-insensitive, broadcast by Windows Settings on
/// Light/Dark and accent switches) or `None` (`lParam == 0`, generic settings broadcast).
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

/// Converts a Win32 `COLORREF` (`0x00BBGGRR`, as returned by `GetSysColor`) into an opaque linear
/// sRGB Rune [`Color`].
pub(super) fn color_from_colorref(colorref: u32) -> Color {
    let r = (colorref & 0xff) as u8;
    let g = ((colorref >> 8) & 0xff) as u8;
    let b = ((colorref >> 16) & 0xff) as u8;
    color_from_srgb_rgba8(r, g, b, 0xff)
}

/// Builds a Windows [`SystemAccent`] from WinUI's light (`UIColorType::AccentDark1`) and dark
/// (`UIColorType::AccentLight2`) sRGB RGBA8 readings, returning `None` when either is missing.
pub(super) fn try_windows_accent_from_rgba8(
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
pub(super) fn try_windows_accent_from_rgba8_with_selection(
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
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn windows_accent_from_rgba8(
    light_accent_dark1: Option<[u8; 4]>,
    dark_accent_light2: Option<[u8; 4]>,
) -> SystemAccent {
    try_windows_accent_from_rgba8(light_accent_dark1, dark_accent_light2)
        .unwrap_or(SystemAccent::DEFAULT)
}

/// Thread-safe cached [`SystemAccent`] shared by the Windows reader and deterministic unit tests.
pub(super) struct AccentCache {
    current: Mutex<Option<SystemAccent>>,
}

impl AccentCache {
    pub(super) const fn new() -> Self {
        Self {
            current: Mutex::new(None),
        }
    }

    /// Returns the cached accent, initializing it once with `read` (falling back to
    /// [`SystemAccent::DEFAULT`] when `read` returns `None`). `read` runs without holding the lock.
    pub(super) fn get_or_init(&self, read: impl FnOnce() -> Option<SystemAccent>) -> SystemAccent {
        if let Some(cached) = *self.current.lock().unwrap_or_else(|e| e.into_inner()) {
            return cached;
        }
        let accent = read().unwrap_or(SystemAccent::DEFAULT);
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        *guard.get_or_insert(accent)
    }

    /// Stores a newly sampled accent. Returns `true` when the cache already held a different value
    /// so live windows know to redraw.
    pub(super) fn store(&self, accent: SystemAccent) -> bool {
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let prev = guard.replace(accent);
        prev.is_some_and(|old| old != accent)
    }

    /// Refreshes the cache on a matching settings notification (`WM_SETTINGCHANGE`
    /// `"ImmersiveColorSet"` or `UISettings.ColorValuesChanged`).
    ///
    /// Preserves any already-cached accent when `read` returns `None`. Returns `true` only when the
    /// cached accent changed and windows should redraw.
    pub(super) fn refresh_if(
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
    pub(super) fn reread(&self, read: impl FnOnce() -> Option<SystemAccent>) -> SystemAccent {
        if let Some(accent) = read() {
            *self.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(accent);
            return accent;
        }
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        *guard.get_or_insert(SystemAccent::DEFAULT)
    }
}

#[cfg(all(target_os = "windows", test))]
pub(super) use live::read;
#[cfg(target_os = "windows")]
pub(super) use live::{current, follow, refresh, reread};

#[cfg(target_os = "windows")]
mod live {
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    use winit::window::Window;

    use super::{AccentCache, SystemAccent, try_windows_accent_from_rgba8_with_selection};

    static CACHE: AccentCache = AccentCache::new();
    static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());
    static WATCH_STARTED: OnceLock<()> = OnceLock::new();
    /// Keeps the WinRT `UISettings` instance alive for the lifetime of the process so its
    /// `ColorValuesChanged` subscription stays registered.
    static UI_SETTINGS: OnceLock<windows::UI::ViewManagement::UISettings> = OnceLock::new();

    #[allow(unsafe_code)]
    fn read_highlight_colorref() -> u32 {
        use windows_sys::Win32::Graphics::Gdi::GetSysColor;
        // `COLOR_HIGHLIGHT` (13) is a read-only Win32 system colour index.
        // SAFETY: `GetSysColor` reads a standard static system colour table entry.
        unsafe { GetSysColor(13) }
    }

    fn read_from(settings: &windows::UI::ViewManagement::UISettings) -> Option<SystemAccent> {
        use windows::UI::ViewManagement::UIColorType;
        let light = settings.GetColorValue(UIColorType::AccentDark1).ok()?;
        let dark = settings.GetColorValue(UIColorType::AccentLight2).ok()?;
        try_windows_accent_from_rgba8_with_selection(
            Some([light.R, light.G, light.B, light.A]),
            Some([dark.R, dark.G, dark.B, dark.A]),
            Some(read_highlight_colorref()),
        )
    }

    pub(in super::super) fn read() -> Option<SystemAccent> {
        let settings = crate::platform::win32::winrt::new_ui_settings().ok()?;
        read_from(&settings)
    }

    pub(in super::super) fn current() -> SystemAccent {
        CACHE.get_or_init(read)
    }

    pub(in super::super) fn reread() -> SystemAccent {
        CACHE.reread(read)
    }

    pub(in super::super) fn refresh() {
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

    pub(in super::super) fn follow(window: &Arc<Window>) {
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

        let Ok(settings) = crate::platform::win32::winrt::new_ui_settings() else {
            return;
        };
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
