//! Win32 `WM_PASTE` (`0x0302`) subclass for top-level windows and key-taking overlays.
//!
//! External clipboard managers, password managers, dictation engines, and UI Automation tools
//! often deliver pastes by sending `WM_PASTE` directly to the focused HWND rather than
//! synthesizing `Ctrl+V`. Because `winit` does not translate `WM_PASTE`, `DefWindowProcW`
//! silently drops it.
//!
//! This subclass never touches `Runtime` or `Host` synchronously inside `SendMessageW(WM_PASTE)`:
//! it increments a per-HWND counter (saturated at `MAX_PENDING_PASTES`), wakes the event loop
//! once on the `0 -> 1` transition without holding any `RefCell` borrow across the callback, and
//! returns `0`. The host or overlay drains the pending count on the next UI-thread wake turn and
//! routes each paste through `RuntimeCore::perform_edit_action(EditAction::Paste)`.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_NCDESTROY, WM_PASTE};

const SUBCLASS: usize = 0x5255_4e56; // "RUNV"

struct PasteInbox {
    pending: Cell<u32>,
    wake: Box<dyn Fn()>,
}

thread_local! {
    /// Per-HWND `WM_PASTE` inbox on the window's owning UI thread, keyed by `hwnd as usize`.
    static INBOXES: RefCell<HashMap<usize, Rc<PasteInbox>>> = RefCell::new(HashMap::new());
}

/// Installs the `WM_PASTE` subclass on `window`, invoking `wake` on `0 -> 1` pending transitions.
pub(crate) fn install(window: &winit::window::Window, wake: impl Fn() + 'static) {
    let Some(hwnd) = super::hwnd(window) else {
        return;
    };
    install_hwnd(hwnd, wake);
}

/// Installs the `WM_PASTE` subclass directly on `hwnd`.
pub(crate) fn install_hwnd(hwnd: HWND, wake: impl Fn() + 'static) {
    if hwnd.is_null() {
        return;
    }
    let key = hwnd as usize;
    let prev = INBOXES.with(|map| map.borrow_mut().remove(&key));
    if let Some(prev) = prev {
        // SAFETY: removes our existing subclass on this thread's `hwnd` before re-installing so
        // its previous `dwRefData` strong reference is reclaimed cleanly.
        if unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS) } != 0 {
            // SAFETY: reclaims the strong reference previously handed to `SetWindowSubclass`.
            unsafe { drop(Rc::from_raw(Rc::as_ptr(&prev))) };
        }
    }
    let inbox = Rc::new(PasteInbox {
        pending: Cell::new(0),
        wake: Box::new(wake),
    });
    let raw = Rc::into_raw(Rc::clone(&inbox));
    // SAFETY: `hwnd` is owned by this thread; `subclass` holds a strong `Rc` across every
    // callback and reclaims `raw` on `WM_NCDESTROY`.
    if unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS, raw.expose_provenance()) } != 0 {
        INBOXES.with(|map| {
            map.borrow_mut().insert(key, inbox);
        });
    } else {
        // SAFETY: Windows refused the subclass, so reclaim the strong ref we created.
        unsafe { drop(Rc::from_raw(raw)) };
    }
}

/// Drains and returns the number of pending `WM_PASTE` messages recorded for `hwnd`.
pub(crate) fn take_hwnd(hwnd: HWND) -> u32 {
    if hwnd.is_null() {
        return 0;
    }
    let key = hwnd as usize;
    INBOXES.with(|map| map.borrow().get(&key).map_or(0, |inbox| inbox.pending.replace(0)))
}

/// Drains and returns the number of pending `WM_PASTE` messages recorded for `window`.
pub(crate) fn take(window: &winit::window::Window) -> u32 {
    super::hwnd(window).map_or(0, take_hwnd)
}

#[cfg(test)]
pub(super) fn has_inbox(hwnd: HWND) -> bool {
    let key = hwnd as usize;
    INBOXES.with(|map| map.borrow().contains_key(&key))
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    if data == 0 {
        // SAFETY: no subclass state attached; forward untouched to the next procedure.
        return unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    }
    let ptr = std::ptr::with_exposed_provenance::<PasteInbox>(data);
    // SAFETY: `data` is the live `Rc<PasteInbox>` pointer passed to `SetWindowSubclass`, valid
    // until `WM_NCDESTROY` removes the subclass. Cloning an `Rc` here keeps `PasteInbox` alive
    // across `wake()` and `DefSubclassProc` even if a nested callback destroys `hwnd`.
    let inbox = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    if message == WM_PASTE {
        let cap = crate::runtime::MAX_PENDING_PASTES as u32;
        let prev = inbox.pending.get();
        inbox.pending.set(prev.saturating_add(1).min(cap));
        if prev == 0 {
            (inbox.wake)();
        }
        return 0;
    }
    if message == WM_NCDESTROY {
        let key = hwnd as usize;
        INBOXES.with(|map| {
            map.borrow_mut().remove(&key);
        });
        // SAFETY: removes this subclass on window destruction and reclaims `dwRefData`.
        if unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS) } != 0 {
            // SAFETY: reclaims the strong reference passed to `SetWindowSubclass`.
            unsafe { drop(Rc::from_raw(ptr)) };
        }
    }
    // SAFETY: forward unhandled messages (including `WM_NCDESTROY`) while `inbox` stays alive.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
#[path = "wm_paste_tests.rs"]
mod tests;
