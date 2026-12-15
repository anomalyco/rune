//! Where the mouse button message being handled says the button went down or up, and whether
//! Windows' `WM_MOUSEACTIVATE` said the press brought the window to the front.
//!
//! Tracked natively inside `rune-window`'s `RuneWndProc` (`WindowExtWindows`); this module
//! exposes the safe query facade with zero per-window subclasses.

#![forbid(unsafe_code)]

use windows_sys::Win32::Foundation::HWND;
use winit::platform::windows::WindowExtWindows;

/// No-op: `RuneWndProc` natively records button points and `WM_MOUSEACTIVATE` verdicts.
#[inline]
pub(crate) fn install(_window: &winit::window::Window) {}

/// No-op: `RuneWndProc` natively records button points and `WM_MOUSEACTIVATE` verdicts.
#[inline]
pub(crate) fn install_hwnd(_hwnd: HWND) {}

/// The client point, in physical pixels, of the button message `window` is handling now.
#[inline]
pub(crate) fn current(window: &winit::window::Window) -> Option<(i32, i32)> {
    window.current_button_press_point()
}

/// Whether the client button-down message `window` is handling now was preceded by
/// `WM_MOUSEACTIVATE` (`MA_ACTIVATE` on `HTCLIENT`), or `None` outside a button-down message.
#[inline]
pub(crate) fn current_activated(window: &winit::window::Window) -> Option<bool> {
    window.current_button_activated_window()
}

#[cfg(test)]
#[path = "press_point_tests.rs"]
mod tests;