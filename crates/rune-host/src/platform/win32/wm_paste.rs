//! Win32 `WM_PASTE` (`0x0302`) waker registration for top-level windows and key-taking overlays.
//!
//! External clipboard managers, password managers, dictation engines, and UI Automation tools
//! often deliver pastes by sending `WM_PASTE` directly to the focused HWND rather than
//! synthesizing `Ctrl+V`. `RuneWndProc` handles `WM_PASTE` natively, saturates the per-window
//! pending count at `MAX_PENDING_PASTES`, invokes the waker on `0 -> 1` transitions without
//! holding a `RefCell` borrow across the callback, and returns `0`.

#![forbid(unsafe_code)]

use rune_win32::Win32::Foundation::HWND;
use winit::platform::windows::{
    WindowExtWindows, set_hwnd_paste_waker, take_hwnd_pending_pastes,
};

/// Registers the `WM_PASTE` waker on `window`, invoking `wake` on `0 -> 1` pending transitions.
#[doc(hidden)] pub fn install(window: &winit::window::Window, wake: impl Fn() + 'static) {
    window.set_win32_paste_waker(
        crate::runtime::MAX_PENDING_PASTES as u32,
        Some(Box::new(wake)),
    );
}

/// Registers the `WM_PASTE` waker directly on a `RuneWndProc` `hwnd`.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn install_hwnd(hwnd: HWND, wake: impl Fn() + 'static) {
    if hwnd.is_null() {
        return;
    }
    let _ = set_hwnd_paste_waker(
        hwnd as isize,
        crate::runtime::MAX_PENDING_PASTES as u32,
        Some(Box::new(wake)),
    );
}

/// Drains and returns the number of pending `WM_PASTE` messages recorded for `hwnd`.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn take_hwnd(hwnd: HWND) -> u32 {
    if hwnd.is_null() {
        return 0;
    }
    take_hwnd_pending_pastes(hwnd as isize)
}

/// Drains and returns the number of pending `WM_PASTE` messages recorded for `window`.
#[doc(hidden)] pub fn take(window: &winit::window::Window) -> u32 {
    window.take_win32_pending_pastes()
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn has_inbox(hwnd: HWND) -> bool {
    !hwnd.is_null() && winit::platform::windows::has_hwnd_paste_waker(hwnd as isize)
}
