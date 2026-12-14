#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassW, SendMessageW,
    WM_PASTE, WNDCLASSW,
};

use super::{has_inbox, install_hwnd, take_hwnd};
use crate::runtime::MAX_PENDING_PASTES;

unsafe extern "system" fn test_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: default window procedure for a hidden test message-only window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct MessageWindow(HWND);

impl MessageWindow {
    fn new() -> Self {
        let class: Vec<u16> = "RuneWmPasteTest\0".encode_utf16().collect();
        // SAFETY: creates a hidden message-only window owned by this thread; never shown.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            assert!(!hwnd.is_null(), "CreateWindowExW failed");
            Self(hwnd)
        }
    }

    fn hwnd(&self) -> HWND {
        self.0
    }

    fn destroy(mut self) {
        if !self.0.is_null() {
            let hwnd = std::mem::replace(&mut self.0, std::ptr::null_mut());
            // SAFETY: destroys the message-only window created by this test.
            unsafe {
                DestroyWindow(hwnd);
            }
        }
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: destroys the message-only window created by this test.
            unsafe {
                DestroyWindow(self.0);
            }
        }
    }
}

#[test]
fn wm_paste_returns_zero_wakes_once_per_batch_saturates_and_drains() {
    let win = MessageWindow::new();
    let hwnd = win.hwnd();
    let wakes = Rc::new(Cell::new(0u32));
    let wakes_cb = Rc::clone(&wakes);
    install_hwnd(hwnd, move || {
        wakes_cb.set(wakes_cb.get() + 1);
    });

    assert!(has_inbox(hwnd));
    assert_eq!(take_hwnd(hwnd), 0);

    // First WM_PASTE returns 0 and fires wake once on the 0 -> 1 transition.
    // SAFETY: sends WM_PASTE to this thread's live test window.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_PASTE, 0, 0) }, 0);
    assert_eq!(wakes.get(), 1);

    // Burst past MAX_PENDING_PASTES: every SendMessageW returns 0, wake stays coalesced at 1,
    // and pending saturates at MAX_PENDING_PASTES.
    for _ in 0..(MAX_PENDING_PASTES + 8) {
        // SAFETY: sends WM_PASTE to this thread's live test window.
        assert_eq!(unsafe { SendMessageW(hwnd, WM_PASTE, 0, 0) }, 0);
    }
    assert_eq!(wakes.get(), 1);
    assert_eq!(take_hwnd(hwnd), MAX_PENDING_PASTES as u32);
    assert_eq!(take_hwnd(hwnd), 0, "second drain returns 0");

    // Next batch after draining fires wake again on 0 -> 1.
    // SAFETY: sends WM_PASTE to this thread's live test window.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_PASTE, 0, 0) }, 0);
    assert_eq!(wakes.get(), 2);
    assert_eq!(take_hwnd(hwnd), 1);
}

#[test]
fn destroy_window_cleans_up_inbox_entry() {
    let win = MessageWindow::new();
    let hwnd = win.hwnd();
    install_hwnd(hwnd, || {});
    assert!(has_inbox(hwnd));

    // SAFETY: sends WM_PASTE to this thread's live test window.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_PASTE, 0, 0) }, 0);
    win.destroy();

    assert!(!has_inbox(hwnd), "WM_NCDESTROY must remove the HWND from INBOXES");
    assert_eq!(take_hwnd(hwnd), 0);
}

#[test]
fn nested_reentrant_wm_paste_inside_wake_does_not_panic_and_counts_both() {
    let win = MessageWindow::new();
    let hwnd = win.hwnd();
    let wakes = Rc::new(Cell::new(0u32));
    let nested_sent = Rc::new(Cell::new(false));
    let wakes_cb = Rc::clone(&wakes);
    let nested_cb = Rc::clone(&nested_sent);

    install_hwnd(hwnd, move || {
        wakes_cb.set(wakes_cb.get() + 1);
        if !nested_cb.replace(true) {
            // Re-entrant synchronous SendMessageW(WM_PASTE) from inside wake must not panic on a
            // held RefCell borrow and must increment pending without firing wake a second time.
            // SAFETY: sends WM_PASTE to this thread's live test window.
            assert_eq!(unsafe { SendMessageW(hwnd, WM_PASTE, 0, 0) }, 0);
        }
    });

    // SAFETY: sends WM_PASTE to this thread's live test window.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_PASTE, 0, 0) }, 0);
    assert!(nested_sent.get());
    assert_eq!(wakes.get(), 1, "re-entrant WM_PASTE saw pending == 1 so wake stays coalesced");
    assert_eq!(take_hwnd(hwnd), 2, "both outer and re-entrant WM_PASTE were recorded");
}

#[test]
fn reinstall_replaces_wake_callback_cleanly() {
    let win = MessageWindow::new();
    let hwnd = win.hwnd();
    let first = Rc::new(Cell::new(0u32));
    let second = Rc::new(Cell::new(0u32));

    let first_cb = Rc::clone(&first);
    install_hwnd(hwnd, move || first_cb.set(first_cb.get() + 1));

    let second_cb = Rc::clone(&second);
    install_hwnd(hwnd, move || second_cb.set(second_cb.get() + 1));

    // SAFETY: sends WM_PASTE to this thread's live test window.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_PASTE, 0, 0) }, 0);
    assert_eq!(first.get(), 0);
    assert_eq!(second.get(), 1);
    assert_eq!(take_hwnd(hwnd), 1);

    win.destroy();
    assert!(!has_inbox(hwnd));
}
