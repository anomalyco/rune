//! Windows 10/11 dark-mode detection and per-window theme application.

use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::OnceLock;

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::System::SystemInformation::OSVERSIONINFOW;
use rune_win32::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use rune_win32::Win32::UI::Controls::SetWindowTheme;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    SPI_GETHIGHCONTRAST, SystemParametersInfoW,
};
use rune_win32::core::BOOL;

use crate::window::Theme;

use super::dll::{self, WCA_USEDARKMODECOLORS, WindowCompositionAttribData};
use super::encode_wide;

pub(crate) fn win10_build_version() -> Option<u32> {
    static BUILD: OnceLock<Option<u32>> = OnceLock::new();
    *BUILD.get_or_init(|| {
        let rtl_get_version = dll::rtl_get_version()?;
        let mut vi = OSVERSIONINFOW {
            dwOSVersionInfoSize: mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // SAFETY: `vi.dwOSVersionInfoSize` is set to `size_of::<OSVERSIONINFOW>()`.
        let status = unsafe { rtl_get_version(&mut vi) };
        (status >= 0 && vi.dwMajorVersion == 10 && vi.dwMinorVersion == 0)
            .then_some(vi.dwBuildNumber)
    })
}

fn dark_mode_supported() -> bool {
    // Windows 10 October 2018 Update (build 17763) introduced Win32 dark mode support.
    win10_build_version().is_some_and(|build| build >= 17763)
}

fn dark_theme_name() -> &'static [u16] {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    NAME.get_or_init(|| encode_wide("DarkMode_Explorer"))
}

fn light_theme_name() -> &'static [u16] {
    static NAME: OnceLock<Vec<u16>> = OnceLock::new();
    NAME.get_or_init(|| encode_wide(""))
}

/// Applies `preferred_theme` (or follows the system dark-mode preference when `None`) to `hwnd`.
///
/// Must be called outside any `WindowState` mutex lock because `SetWindowTheme` and
/// `SetWindowCompositionAttribute` can dispatch synchronous Win32 messages.
pub(crate) fn try_theme(hwnd: HWND, preferred_theme: Option<Theme>) -> Theme {
    if dark_mode_supported() {
        let is_dark = match preferred_theme {
            Some(theme) => theme == Theme::Dark,
            None => should_use_dark_mode(),
        };
        let theme = if is_dark { Theme::Dark } else { Theme::Light };
        let name = match theme {
            Theme::Dark => dark_theme_name(),
            Theme::Light => light_theme_name(),
        };
        // SAFETY: `hwnd` is a valid window handle and `name` is NUL-terminated UTF-16.
        let ok = unsafe { SetWindowTheme(hwnd, name.as_ptr(), ptr::null()) } >= 0;
        if ok && set_dark_mode_for_window(hwnd, is_dark) {
            return theme;
        }
    }
    Theme::Light
}

fn set_dark_mode_for_window(hwnd: HWND, is_dark_mode: bool) -> bool {
    let Some(set_attr) = dll::set_window_composition_attribute() else {
        return false;
    };
    let mut dark_bool: BOOL = i32::from(is_dark_mode);
    let mut data = WindowCompositionAttribData {
        Attrib: WCA_USEDARKMODECOLORS,
        pvData: (&raw mut dark_bool).cast::<c_void>(),
        cbData: mem::size_of_val(&dark_bool),
    };
    // SAFETY: `data` points to `dark_bool` for the duration of the synchronous Win32 call.
    unsafe { set_attr(hwnd, &mut data) != 0 }
}

/// Returns whether applications should use Windows dark mode right now.
pub(crate) fn should_use_dark_mode() -> bool {
    should_apps_use_dark_mode() && !is_high_contrast()
}

/// Decodes the raw byte returned in `AL` by `uxtheme.dll` ordinal 132 (`ShouldAppsUseDarkMode`).
///
/// Only bit 0 encodes dark mode; bits 1..=7 may be unmasked.
#[inline]
pub(crate) const fn decode_should_apps_use_dark_mode(raw: u8) -> bool {
    (raw & 1) != 0
}

fn should_apps_use_dark_mode() -> bool {
    if !dark_mode_supported() {
        return false;
    }
    dll::should_apps_use_dark_mode_fn()
        .map(|f| {
            // SAFETY: `uxtheme.dll` ordinal 132 takes no arguments on Win10 >= 17763 and returns
            // a raw byte in `AL` (reading `u8` avoids Rust `bool` validity UB on bits 1..=7).
            decode_should_apps_use_dark_mode(unsafe { f() })
        })
        .unwrap_or(false)
}

fn is_high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW {
        cbSize: mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `hc.cbSize` is initialized and `SystemParametersInfoW` writes into `hc`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            mem::size_of_val(&hc) as u32,
            (&raw mut hc).cast::<c_void>(),
            0,
        )
    }
    != 0;
    ok && (hc.dwFlags & HCF_HIGHCONTRASTON) != 0
}

#[cfg(test)]
#[path = "dark_mode_tests.rs"]
mod tests;