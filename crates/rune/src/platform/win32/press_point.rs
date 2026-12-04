//! Where the mouse button message being handled says the button went down or up, and whether
//! Windows' `WM_MOUSEACTIVATE` said the press brought the window to the front. winit drops the
//! point a button message carries and reports only that the button changed, so the press lands
//! wherever the last move left the pointer. Input that isn't the real mouse (window messages
//! posted by an automation driver) has no real cursor over the window: Windows' leave tracking
//! ends the pointer between the move and the press, and the system cursor is elsewhere, or
//! unreadable on a desktop no one sees. The message's own point is the truth.

#![allow(unsafe_code)]

use std::cell::Cell;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HTCLIENT, MA_ACTIVATE, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MBUTTONDBLCLK,
    WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_RBUTTONDBLCLK,
    WM_RBUTTONDOWN, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN,
};

const SUBCLASS: usize = 0x5255_4e50;

/// Button family for pairing `WM_MOUSEACTIVATE`'s trigger message with the client button-down
/// message that follows (including `WM_*BUTTONDBLCLK` on `CS_DBLCLKS` windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonDownKind {
    Left,
    Right,
    Middle,
    X,
}

fn button_down_kind(message: u32) -> Option<ButtonDownKind> {
    match message {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => Some(ButtonDownKind::Left),
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => Some(ButtonDownKind::Right),
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => Some(ButtonDownKind::Middle),
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => Some(ButtonDownKind::X),
        _ => None,
    }
}

/// Pure `WM_MOUSEACTIVATE` -> button-down pairing state for this UI thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MouseActivateState {
    /// Armed by `WM_MOUSEACTIVATE` returning `MA_ACTIVATE` for an `HTCLIENT` button-down.
    pending: Option<(usize, ButtonDownKind)>,
    /// Active while a client button-down message is inside `DefSubclassProc`: `(hwnd, activated)`.
    current: Option<(usize, bool)>,
}

impl MouseActivateState {
    /// Records the result of `WM_MOUSEACTIVATE` on `hwnd` with `lparam` (`LOWORD` = hit-test,
    /// `HIWORD` = triggering mouse message).
    fn note_mouse_activate(&mut self, hwnd: usize, lparam: LPARAM, result: LRESULT) {
        let hit = (lparam as usize & 0xFFFF) as u32;
        let trigger = ((lparam as usize >> 16) & 0xFFFF) as u32;
        if result == MA_ACTIVATE as LRESULT
            && hit == HTCLIENT
            && let Some(kind) = button_down_kind(trigger)
        {
            self.pending = Some((hwnd, kind));
        } else if self.pending.is_some_and(|(h, _)| h == hwnd) {
            self.pending = None;
        }
    }

    /// Consumes any armed activation for `hwnd` + `kind` and enters the button-down dispatch
    /// scope, returning the outer `current` value to restore once `DefSubclassProc` returns.
    fn begin_button_down(&mut self, hwnd: usize, kind: ButtonDownKind) -> Option<(usize, bool)> {
        let activated = if self.pending.is_some_and(|(h, _)| h == hwnd) {
            let Some((_, pending_kind)) = self.pending.take() else {
                unreachable!()
            };
            pending_kind == kind
        } else {
            false
        };
        self.current.replace((hwnd, activated))
    }

    /// Restores the outer `current` value after a button-down `DefSubclassProc` finishes.
    fn end_button_down(&mut self, outer: Option<(usize, bool)>) {
        self.current = outer;
    }

    /// Drops any unconsumed `WM_MOUSEACTIVATE` armed for `hwnd` (focus lost or window destroyed).
    fn clear_hwnd(&mut self, hwnd: usize) {
        if self.pending.is_some_and(|(h, _)| h == hwnd) {
            self.pending = None;
        }
    }

    /// Whether the button-down message `hwnd` is currently handling activated the window.
    fn current_activated(&self, hwnd: usize) -> Option<bool> {
        self.current.filter(|(h, _)| *h == hwnd).map(|(_, activated)| activated)
    }
}

thread_local! {
    /// The window and client point of the button message this thread is handling.
    static CURRENT: Cell<Option<(usize, i32, i32)>> = const { Cell::new(None) };
    /// `WM_MOUSEACTIVATE` tracking for button-down messages on this thread.
    static ACTIVATE: Cell<MouseActivateState> = const { Cell::new(MouseActivateState { pending: None, current: None }) };
}

/// Records the point and activation status of each button message `window` receives while its
/// handlers run.
pub(crate) fn install(window: &winit::window::Window) {
    let Some(hwnd) = super::hwnd(window) else { return };
    install_hwnd(hwnd);
}

/// Installs the button-point and `WM_MOUSEACTIVATE` subclass directly on `hwnd`.
pub(crate) fn install_hwnd(hwnd: HWND) {
    // SAFETY: the subclass reads no data, and goes at WM_NCDESTROY.
    unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS, 0); }
}

/// The client point, in physical pixels, of the button message `window` is handling now.
pub(crate) fn current(window: &winit::window::Window) -> Option<(i32, i32)> {
    let hwnd = super::hwnd(window)? as usize;
    CURRENT.get().filter(|c| c.0 == hwnd).map(|c| (c.1, c.2))
}

/// Whether the client button-down message `window` is handling now was preceded by
/// `WM_MOUSEACTIVATE` (`MA_ACTIVATE` on `HTCLIENT`), or `None` outside a button-down message.
pub(crate) fn current_activated(window: &winit::window::Window) -> Option<bool> {
    let hwnd = super::hwnd(window)? as usize;
    ACTIVATE.with(|c| c.get().current_activated(hwnd))
}

fn button_message(message: u32) -> bool {
    (WM_LBUTTONDOWN..=WM_XBUTTONDBLCLK).contains(&message) && message != WM_MOUSEWHEEL
}

unsafe extern "system" fn subclass(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize) -> LRESULT {
    if message == WM_MOUSEACTIVATE {
        // SAFETY: forwards to the next window procedure to learn the activation verdict.
        let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        ACTIVATE.with(|c| {
            let mut state = c.get();
            state.note_mouse_activate(hwnd as usize, lparam, result);
            c.set(state);
        });
        return result;
    }
    if button_message(message) {
        let (x, y) = (i32::from(lparam as u16 as i16), i32::from((lparam >> 16) as u16 as i16));
        let outer_point = CURRENT.replace(Some((hwnd as usize, x, y)));
        let outer_act = button_down_kind(message).map(|kind| {
            ACTIVATE.with(|c| {
                let mut state = c.get();
                let outer = state.begin_button_down(hwnd as usize, kind);
                c.set(state);
                outer
            })
        });
        // SAFETY: forwards to the next window procedure.
        let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
        if let Some(outer) = outer_act {
            ACTIVATE.with(|c| {
                let mut state = c.get();
                state.end_button_down(outer);
                c.set(state);
            });
        }
        CURRENT.set(outer_point);
        return result;
    }
    if message == WM_KILLFOCUS || message == WM_NCDESTROY {
        ACTIVATE.with(|c| {
            let mut state = c.get();
            state.clear_hwnd(hwnd as usize);
            c.set(state);
        });
    }
    if message == WM_NCDESTROY {
        // SAFETY: removes this subclass from the window it's on.
        unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS); }
    }
    // SAFETY: forwards to the next window procedure.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
#[path = "press_point_tests.rs"]
mod tests;
