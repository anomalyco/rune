//! Win32 OS window move/resize drag initiation and `WM_NCLBUTTONDOWN` handoff.

use std::sync::{Arc, Mutex};

use rune_win32::Win32::Foundation::{HWND, POINT, POINTS};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, PostMessageW, SM_CXDRAG, SM_CYDRAG, WM_NCLBUTTONDOWN,
};

use crate::event::MouseButton;

use super::SendHwnd;
use super::event_loop::EventLoopThreadExecutor;
use super::pointer::{pressed_button_bit, should_release_capture};
use super::state::{PendingOsDrag, WindowState};
use super::window::pack_points;

/// Schedules or immediately runs an OS move/size drag request on the window's UI thread.
pub(crate) fn start_os_drag(
    window: SendHwnd,
    state: &Arc<Mutex<WindowState>>,
    thread_executor: &EventLoopThreadExecutor,
    wparam: usize,
    defer_caption: bool,
) {
    let state = Arc::clone(state);
    thread_executor.execute_in_thread(move || {
        let hwnd = window.raw();
        let threshold = if defer_caption { system_drag_threshold() } else { (0, 0) };
        let start = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            let left_held =
                (guard.mouse.pressed_buttons & pressed_button_bit(MouseButton::Left)) != 0;
            begin_os_drag(&mut guard, defer_caption, left_held, threshold)
        };
        if start {
            // SAFETY: lock is released; `hwnd` belongs to this UI thread.
            unsafe { dispatch_os_drag_unlocked(hwnd, wparam) };
        }
    });
}

/// Claims an OS drag request from `drag_window` (`defer_caption = true`) or `drag_resize_window`
/// (`defer_caption = false`).
///
/// When called synchronously inside a `WM_POINTERDOWN` dispatch (`active_pointer_down`), tags
/// `promoted_drag_pointer` so `WM_POINTERDOWN` and its follow-up pointer messages forward to
/// `DefWindowProcW` for native pointer-to-mouse promotion, and defers caption drags behind
/// `threshold` from the pointer's press origin.
pub(crate) fn begin_os_drag(
    state: &mut WindowState,
    defer_caption: bool,
    left_held: bool,
    threshold: (u32, u32),
) -> bool {
    if state.is_fullscreen() {
        state.pending_drag = None;
        return false;
    }
    if let Some((pointer_id, origin)) = state.active_pointer_down {
        if state.dragging
            || state.pending_drag.is_some()
            || state.promoted_drag_pointer.is_some()
        {
            return false;
        }
        state.promoted_drag_pointer = Some(pointer_id);
        if defer_caption {
            let pending = PendingOsDrag { origin, threshold };
            if !pending.exceeded_by(origin) {
                state.pending_drag = Some(pending);
                return false;
            }
        }
        return state.begin_os_drag_tracking();
    }
    if state.dragging || state.promoted_drag_pointer.is_some() {
        return false;
    }
    if defer_caption {
        state.begin_or_defer_caption_drag(left_held, threshold)
    } else {
        state.begin_os_drag_tracking()
    }
}

/// Normalizes raw `SM_CXDRAG` / `SM_CYDRAG` metrics into non-negative physical-pixel thresholds.
#[inline]
pub(crate) const fn normalize_drag_threshold(cx: i32, cy: i32) -> (u32, u32) {
    (cx.unsigned_abs(), cy.unsigned_abs())
}

/// Queries Win32's `(SM_CXDRAG, SM_CYDRAG)` pointer-drag deadband in physical pixels.
#[inline]
pub(crate) fn system_drag_threshold() -> (u32, u32) {
    // SAFETY: `GetSystemMetrics` is a pure query for documented `SM_C*DRAG` indices.
    unsafe { normalize_drag_threshold(GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) }
}

/// Releases window capture (if still owned) and posts `WM_NCLBUTTONDOWN` to enter an OS move/size
/// loop. Callers must call `WindowState::begin_os_drag_tracking` and drop the `WindowState` lock
/// first so synchronous `WM_CAPTURECHANGED` neither deadlocks nor emits `CaptureLost`.
pub(crate) unsafe fn dispatch_os_drag_unlocked(hwnd: HWND, wparam: usize) {
    let mut pos = POINT::default();
    // SAFETY: packs screen `(x, y)` BY VALUE into `LPARAM` (never a dangling `&POINTS`).
    unsafe {
        crate::win32::ignore(GetCursorPos(&mut pos));
        if should_release_capture(true, hwnd, GetCapture()) {
            crate::win32::ignore(ReleaseCapture());
        }
        let packed = pack_points(POINTS {
            x: pos.x as i16,
            y: pos.y as i16,
        });
        crate::win32::ignore(PostMessageW(hwnd, WM_NCLBUTTONDOWN, wparam, packed));
    }
}
