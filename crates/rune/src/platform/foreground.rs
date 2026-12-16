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

use std::cell::RefCell;

use crate::raw_window_handle::RawWindowHandle;

/// A foreground hand-off request recorded on the current thread during headless runs or tests
/// (drained via [`crate::Runtime::take_foreground_requests`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForegroundRequest {
    /// [`allow_foreground`] was called for a specific process ID (`Some(pid)`) or any process
    /// (`None`, corresponding to Win32 `ASFW_ANY`).
    AllowProcess(Option<u32>),
    /// [`bring_window_to_front`] was called with a Win32 `HWND` value (`isize`).
    BringWin32WindowToFront(isize),
}

/// Win32 `ASFW_ANY` (`(DWORD)-1`, `0xFFFF_FFFF`): permits any process to call
/// `SetForegroundWindow`.
#[cfg(any(target_os = "windows", test))]
pub(crate) const ANY_PROCESS_ID: u32 = {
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
#[cfg(any(target_os = "windows", test))]
#[inline]
pub(crate) const fn resolve_process_id(pid: Option<u32>) -> u32 {
    match pid {
        Some(id) => id,
        None => ANY_PROCESS_ID,
    }
}

struct CaptureSlot {
    #[cfg(test)]
    scoped_depth: usize,
    headless_runtimes: usize,
    requests: Vec<ForegroundRequest>,
}

thread_local! {
    static CAPTURE: RefCell<CaptureSlot> = const {
        RefCell::new(CaptureSlot {
            #[cfg(test)]
            scoped_depth: 0,
            headless_runtimes: 0,
            requests: Vec::new(),
        })
    };
}

/// RAII lease held by [`crate::runtime::window_requests::HostState`] while a standalone or
/// headless [`crate::Runtime`] is alive on the creating thread.
///
/// Arming on `Runtime::new` / `Runtime::with_text` / `App::headless_runtime` (and disarming on
/// drop) enables deterministic thread-local capture even in downstream test crates that compile
/// `rune` without `cfg(test)`, while native windowed hosts keep an unarmed lease so OS Win32
/// calls dispatch normally.
pub(crate) struct HeadlessForegroundLease {
    armed: bool,
}

impl HeadlessForegroundLease {
    #[inline]
    pub(crate) const fn unarmed() -> Self {
        Self { armed: false }
    }

    #[inline]
    pub(crate) fn arm(&mut self) {
        if !self.armed {
            CAPTURE.with(|slot| {
                slot.borrow_mut().headless_runtimes += 1;
            });
            self.armed = true;
        }
    }

    #[inline]
    pub(crate) fn disarm(&mut self) {
        if self.armed {
            CAPTURE.with(|slot| {
                let mut slot = slot.borrow_mut();
                slot.headless_runtimes = slot.headless_runtimes.saturating_sub(1);
            });
            self.armed = false;
        }
    }
}

impl Drop for HeadlessForegroundLease {
    fn drop(&mut self) {
        self.disarm();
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

/// Drains and returns all [`ForegroundRequest`]s captured on the current thread.
pub(crate) fn take_requests() -> Vec<ForegroundRequest> {
    CAPTURE.with(|slot| std::mem::take(&mut slot.borrow_mut().requests))
}

fn record_request(request: ForegroundRequest) {
    CAPTURE.with(|slot| slot.borrow_mut().requests.push(request));
}

fn is_capturing() -> bool {
    let thread_armed = CAPTURE.with(|slot| {
        let slot = slot.borrow();
        #[cfg(test)]
        if slot.scoped_depth > 0 {
            return true;
        }
        slot.headless_runtimes > 0
    });
    thread_armed || headless()
}

fn headless() -> bool {
    crate::app::headless_run::headless_runtime_noted()
        || crate::app::headless_run::any_scoped_headless_active()
        || crate::app::headless_run().is_some()
        || crate::is_headless()
        || crate::compose::offscreen_dialogs_suppressed()
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn platform_allow_foreground(pid: Option<u32>) -> bool {
    use rune_win32::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
    let target = resolve_process_id(pid);
    // SAFETY: `AllowSetForegroundWindow` accepts a plain Win32 process ID (or `ASFW_ANY`) by
    // value with no pointers, is thread-safe, and returns a Win32 `BOOL` (`0` on failure).
    unsafe { AllowSetForegroundWindow(target) != 0 }
}

#[cfg(not(target_os = "windows"))]
fn platform_allow_foreground(_pid: Option<u32>) -> bool {
    true
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn platform_bring_win32_to_front(raw_hwnd: isize) -> bool {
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
fn platform_bring_win32_to_front(_raw_hwnd: isize) -> bool {
    false
}

#[cfg(test)]
pub(crate) fn headless_runtime_count() -> usize {
    CAPTURE.with(|slot| slot.borrow().headless_runtimes)
}

/// Runs `f` inside an isolated thread-local foreground capture scope, returning `f`'s output and
/// every [`ForegroundRequest`] recorded on the current thread during `f`.
///
/// Any outer captured requests are saved and restored when `f` returns or unwinds.
#[cfg(test)]
pub(crate) fn with_capture<R>(f: impl FnOnce() -> R) -> (R, Vec<ForegroundRequest>) {
    struct Guard {
        saved: Vec<ForegroundRequest>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let saved = std::mem::take(&mut self.saved);
            CAPTURE.with(|slot| {
                let mut slot = slot.borrow_mut();
                slot.scoped_depth = slot.scoped_depth.saturating_sub(1);
                slot.requests = saved;
            });
        }
    }

    let saved = CAPTURE.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.scoped_depth += 1;
        std::mem::take(&mut slot.requests)
    });
    let guard = Guard { saved };
    let out = f();
    let captured = take_requests();
    drop(guard);
    (out, captured)
}

#[cfg(test)]
#[path = "foreground_tests.rs"]
mod tests;
