//! Win32 cursor application, `WM_SETCURSOR` dispatch, and client-area hit-test gating.

use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, POINTS, WPARAM};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, HTCLIENT, LoadCursorW, SendMessageW, SetCursor, WM_NCHITTEST, WindowFromPoint,
};

use crate::cursor::Cursor;

use super::event_loop::EventLoopThreadExecutor;
use super::icon::{SelectedCursor, create_custom_cursor};
use super::state::{CursorFlags, MouseProperties, WindowState};
use super::window::pack_points;
use super::wndproc::ProcResult;
use super::{SendHwnd, loword, to_windows_cursor};

/// Stores `cursor` in `window_state` unconditionally and updates the live OS cursor on the UI
/// thread only while the pointer is tracked inside `window` and directly over its `HTCLIENT` area.
pub(crate) fn set_window_cursor(
    window: SendHwnd,
    window_state: &Arc<Mutex<WindowState>>,
    destroyed: &Arc<AtomicBool>,
    thread_executor: &EventLoopThreadExecutor,
    cursor: Cursor,
) {
    let next = match cursor {
        Cursor::Icon(icon) => SelectedCursor::Named(icon),
        Cursor::Custom(custom) => match create_custom_cursor(custom.source()) {
            Ok(raii) => SelectedCursor::Custom(raii),
            Err(err) => {
                crate::diag_log!(warn, "failed to create Win32 custom cursor: {err}");
                return;
            }
        },
    };
    let retired = {
        let mut state = window_state.lock().unwrap_or_else(|e| e.into_inner());
        mem::replace(&mut state.mouse.selected_cursor, next)
    };
    drop(retired);
    if destroyed.load(Ordering::Acquire) {
        return;
    }
    let (state, destroyed) = (Arc::clone(window_state), Arc::clone(destroyed));
    thread_executor.execute_in_thread(move || {
        if destroyed.load(Ordering::Acquire) {
            return;
        }
        reapply_window_cursor(window.raw(), &state);
    });
}

/// Updates `CursorFlags::HIDDEN` on the UI thread and, when restoring visibility, reapplies
/// `selected_cursor` while eligible (`IN_WINDOW` + `WindowFromPoint` + `HTCLIENT`) so a prior
/// `SetCursor(NULL)` does not leave the cursor invisible until the next mouse move.
pub(crate) fn set_window_cursor_visible(
    window: SendHwnd,
    window_state: &Arc<Mutex<WindowState>>,
    destroyed: &Arc<AtomicBool>,
    thread_executor: &EventLoopThreadExecutor,
    visible: bool,
) {
    if destroyed.load(Ordering::Acquire) {
        return;
    }
    let (state, destroyed) = (Arc::clone(window_state), Arc::clone(destroyed));
    thread_executor.execute_in_thread(move || {
        if destroyed.load(Ordering::Acquire) {
            return;
        }
        let hwnd = window.raw();
        let updated = MouseProperties::set_cursor_flags_unlocked(&state, hwnd, |f| {
            f.set(CursorFlags::HIDDEN, !visible);
        })
        .is_ok();
        if updated && visible {
            reapply_window_cursor(hwnd, &state);
        }
    });
}

/// Applies `state`'s stored cursor (or `NULL` while `CursorFlags::HIDDEN` is set) on the UI
/// thread when `IN_WINDOW` is set and the cursor lies directly over `hwnd`'s `HTCLIENT` area.
pub(crate) fn reapply_window_cursor(hwnd: HWND, state: &Mutex<WindowState>) {
    let (flags, selected) = {
        let guard = state.lock().unwrap_or_else(|e| e.into_inner());
        (guard.mouse.cursor_flags(), guard.mouse.selected_cursor.clone())
    };
    if !flags.contains(CursorFlags::IN_WINDOW) || !cursor_over_client(hwnd) {
        return;
    }
    // SAFETY: caller runs on `hwnd`'s UI thread while `selected` pins any owned custom `HCURSOR`.
    unsafe { apply_hcursor(&selected, flags.contains(CursorFlags::HIDDEN)) };
}

/// Returns `true` iff `WM_SETCURSOR` targets `window` itself and its `HTCLIENT` hit-test region.
///
/// Messages bubbled from a child `HWND` (`wparam != window`) or targeting non-client areas
/// (`HTTOP`, `HTLEFT`, `HTCAPTION`, etc.) must pass through to `DefWindowProcW` untouched.
#[inline]
pub(crate) fn should_handle_set_cursor(window: HWND, wparam: WPARAM, lparam: LPARAM) -> bool {
    ptr::with_exposed_provenance_mut::<c_void>(wparam) == window
        && u32::from(loword(lparam as u32)) == HTCLIENT
}

/// Handles `WM_SETCURSOR` for `window`, applying the stored cursor (or `NULL` while hidden) and
/// returning `TRUE` (`1`) for `window`'s own client area, else forwarding to `DefWindowProcW`.
pub(crate) fn handle_set_cursor(
    window: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    state: &Mutex<WindowState>,
) -> ProcResult {
    if !should_handle_set_cursor(window, wparam, lparam) {
        return ProcResult::DefWindowProc(wparam);
    }
    let (selected, hidden) = {
        let guard = state.lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.mouse.selected_cursor.clone(),
            guard.mouse.cursor_flags().contains(CursorFlags::HIDDEN),
        )
    };
    // SAFETY: `WM_SETCURSOR` runs synchronously on `window`'s owning UI thread.
    unsafe { apply_hcursor(&selected, hidden) };
    ProcResult::Value(1)
}

/// Returns `true` when the OS cursor sits directly over `hwnd` (not a child or foreign window)
/// and `hwnd` answers `HTCLIENT` to `WM_NCHITTEST` at that screen point.
///
/// Callers must not hold `WindowState`'s mutex because `SendMessageW(WM_NCHITTEST)` dispatches
/// synchronously into the window procedure.
fn cursor_over_client(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let mut pt = POINT::default();
    // SAFETY: `pt` is a valid writable stack local for `GetCursorPos`.
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return false;
    }
    // SAFETY: read-only desktop hit-test query on the UI thread.
    if unsafe { WindowFromPoint(pt) } != hwnd {
        return false;
    }
    let lparam = pack_points(clamp_point_to_points(pt));
    // SAFETY: `hwnd` is a live window on this UI thread and `WindowState` is unlocked.
    unsafe { SendMessageW(hwnd, WM_NCHITTEST, 0, lparam) == HTCLIENT as LRESULT }
}

/// Clamps a 32-bit Win32 screen [`POINT`] into the signed 16-bit [`POINTS`] `LPARAM` range.
#[inline]
pub(crate) fn clamp_point_to_points(pt: POINT) -> POINTS {
    POINTS {
        x: pt.x.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
        y: pt.y.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
    }
}

unsafe fn apply_hcursor(cursor: &SelectedCursor, hidden: bool) {
    if hidden {
        // SAFETY: `SetCursor(NULL)` hides the OS cursor image while `CursorFlags::HIDDEN` is set.
        let _ = unsafe { SetCursor(ptr::null_mut()) };
        return;
    }
    let hcursor = match cursor {
        SelectedCursor::Named(icon) => {
            // SAFETY: loads a stock system cursor resource on the UI thread.
            let h = unsafe { LoadCursorW(ptr::null_mut(), to_windows_cursor(*icon)) };
            (!h.is_null()).then_some(h)
        }
        SelectedCursor::Custom(raii) => Some(raii.as_raw_handle()),
    };
    if let Some(hc) = hcursor {
        // SAFETY: applies the loaded stock or live owned cursor handle on the UI thread.
        let _ = unsafe { SetCursor(hc) };
    }
}
