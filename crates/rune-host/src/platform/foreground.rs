//! Cross-platform helpers for handing off Windows foreground-window permission to a child process
//! ([`allow_foreground`]) and activating an existing external window by raw handle
//! ([`bring_window_to_front`]).
//!
//! Windows restricts `SetForegroundWindow` to the process that last received user input. When a
//! Rune app launches another program (a game launcher, an IDE starting a built app, or a tool
//! opening an editor), the new program's window can otherwise open behind Rune or only flash in
//! the taskbar. Calling [`allow_foreground`] while Rune holds foreground permission delegates that
//! permission to the target process (`AllowSetForegroundWindow(pid)` or `ASFW_ANY`), and
//! [`bring_window_to_front`] restores a minimized Win32 window (`ShowWindow(SW_RESTORE)`) and
//! activates it (`SetForegroundWindow`).
//!
//! On non-Windows targets there is no OS foreground-stealing lock, so [`allow_foreground`] is a
//! no-op returning `true`, and [`bring_window_to_front`] returns `false` for non-matching handles.
//! During headless runs and standalone [`crate::Runtime`] usage, both calls record
//! [`ForegroundRequest`] entries into a thread-local capture buffer (drained via
//! [`crate::Runtime::take_foreground_requests`]) without touching desktop focus.

use crate::raw_window_handle::RawWindowHandle;
use rune_el::runtime_pods::foreground::{is_thread_capturing, record_request};

pub use rune_el::runtime_pods::foreground::ForegroundRequest;
#[doc(hidden)] pub use rune_el::runtime_pods::foreground::{HeadlessForegroundLease, take_requests};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_el::runtime_pods::foreground::{headless_runtime_count, with_capture};

/// Win32 `ASFW_ANY` (`(DWORD)-1`, `0xFFFF_FFFF`): permits any process to call
/// `SetForegroundWindow`.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub const ANY_PROCESS_ID: u32 = {
    #[cfg(target_os = "windows")]
    {
        rune_win32::Win32::UI::WindowsAndMessaging::ASFW_ANY
    }
    #[cfg(not(target_os = "windows"))]
    {
        u32::MAX
    }
};

/// Resolves an optional target process ID into the concrete Win32 `dwProcessId` passed to
/// `AllowSetForegroundWindow` (`Some(pid)` -> `pid`, `None` -> `ASFW_ANY`).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub const fn resolve_process_id(pid: Option<u32>) -> u32 {
    match pid {
        Some(id) => id,
        None => ANY_PROCESS_ID,
    }
}

/// Grants another process permission to take the foreground window on Windows.
///
/// Synchronous and safe to call from any thread. Pass `Some(child_pid)` to allow a specific
/// spawned process, or `None` (`ASFW_ANY`) to allow any process when the target PID is not yet
/// known (for example when launching through a shell or launcher shim).
///
/// - **Windows:** calls `AllowSetForegroundWindow(pid.unwrap_or(ASFW_ANY)) != 0`. Returns `true`
///   when Windows accepts the grant and `false` when this process does not currently hold
///   foreground permission.
/// - **Other platforms:** returns `true` (no OS foreground lock restricts child windows).
/// - **Headless runs and standalone [`crate::Runtime`]s:** records
///   [`ForegroundRequest::AllowProcess`] on the current thread (read with
///   [`crate::Runtime::take_foreground_requests`]) and returns `true` without touching desktop
///   focus.
///
/// ```no_run
/// use rune::allow_foreground;
///
/// let child_pid: u32 = 1234;
/// let _ = allow_foreground(Some(child_pid));
/// let _ = allow_foreground(None);
/// ```
pub fn allow_foreground(pid: Option<u32>) -> bool {
    if is_capturing() {
        record_request(ForegroundRequest::AllowProcess(pid));
        return true;
    }
    platform_allow_foreground(pid)
}

/// Restores (if minimized) and activates an existing native window by its raw handle.
///
/// Synchronous and safe to call from any thread.
///
/// - **Windows (`RawWindowHandle::Win32`):** if the window is minimized (`IsIconic != 0`), calls
///   `ShowWindow(hwnd, SW_RESTORE)`, then calls `SetForegroundWindow(hwnd) != 0`.
/// - **Non-matching handles or non-Windows platforms:** returns `false`.
/// - **Headless runs and standalone [`crate::Runtime`]s:** for a `RawWindowHandle::Win32` handle,
///   records [`ForegroundRequest::BringWin32WindowToFront`] on the current thread (read with
///   [`crate::Runtime::take_foreground_requests`]) and returns `true` without touching desktop
///   focus; non-`Win32` handles record nothing and return `false`.
///
/// ```no_run
/// use std::num::NonZeroIsize;
/// use rune::bring_window_to_front;
/// use rune::raw_window_handle::{RawWindowHandle, Win32WindowHandle};
///
/// fn activate(hwnd: NonZeroIsize) -> bool {
///     bring_window_to_front(RawWindowHandle::Win32(Win32WindowHandle::new(hwnd)))
/// }
/// ```
pub fn bring_window_to_front(window: RawWindowHandle) -> bool {
    let RawWindowHandle::Win32(handle) = window else {
        return false;
    };
    let hwnd = handle.hwnd.get();
    if is_capturing() {
        record_request(ForegroundRequest::BringWin32WindowToFront(hwnd));
        return true;
    }
    platform_bring_win32_to_front(hwnd)
}

#[doc(hidden)] pub fn is_capturing() -> bool {
    is_thread_capturing() || headless()
}

#[doc(hidden)] pub fn headless() -> bool {
    crate::app::headless_run::headless_runtime_noted()
        || crate::app::headless_run::any_scoped_headless_active()
        || crate::app::headless_run().is_some()
        || crate::app::is_headless()
        || crate::compose::offscreen_dialogs_suppressed()
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn platform_allow_foreground(pid: Option<u32>) -> bool {
    use rune_win32::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    let target = resolve_process_id(pid);
    // SAFETY: `AllowSetForegroundWindow` accepts a plain Win32 process ID (or `ASFW_ANY`) by
    // value with no pointers, is thread-safe, and returns a Win32 `BOOL` (`0` on failure).
    unsafe { AllowSetForegroundWindow(target) != 0 }
}

#[cfg(not(target_os = "windows"))]
#[doc(hidden)] pub fn platform_allow_foreground(_pid: Option<u32>) -> bool {
    true
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn platform_bring_win32_to_front(raw_hwnd: isize) -> bool {
    use rune_win32::Win32::Foundation::HWND;
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    let hwnd = raw_hwnd as HWND;
    // SAFETY: `hwnd` came from a non-zero `Win32WindowHandle`. `IsIconic`, `ShowWindow`, and
    // `SetForegroundWindow` validate window handles in user32 and safely return `0` if the handle
    // is invalid or Windows denies foreground activation.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd) != 0
    }
}

#[cfg(not(target_os = "windows"))]
#[doc(hidden)] pub fn platform_bring_win32_to_front(_raw_hwnd: isize) -> bool {
    false
}
