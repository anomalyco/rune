use std::cell::Cell;
use std::rc::Rc;

use windows_sys::Win32::Foundation::HWND;
use winit::platform::windows::{
    create_standalone_hwnd, destroy_standalone_hwnd, send_standalone_wm_paste,
};

use super::{has_inbox, install_hwnd, take_hwnd};
use crate::runtime::MAX_PENDING_PASTES;

struct MessageWindow(isize);

impl MessageWindow {
    fn new() -> Self {
        let hwnd = create_standalone_hwnd(0, 0, [0, 0, 0, 0], true)
            .expect("create_standalone_hwnd failed");
        Self(hwnd)
    }

    fn hwnd(&self) -> HWND {
        self.0 as HWND
    }

    fn send_paste(&self) -> isize {
        send_standalone_wm_paste(self.0)
    }

    fn destroy(mut self) {
        if self.0 != 0 {
            let hwnd = std::mem::replace(&mut self.0, 0);
            destroy_standalone_hwnd(hwnd);
        }
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        if self.0 != 0 {
            destroy_standalone_hwnd(self.0);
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
    assert_eq!(win.send_paste(), 0);
    assert_eq!(wakes.get(), 1);

    // Burst past MAX_PENDING_PASTES: every SendMessageW returns 0, wake stays coalesced at 1,
    // and pending saturates at MAX_PENDING_PASTES.
    for _ in 0..(MAX_PENDING_PASTES + 8) {
        assert_eq!(win.send_paste(), 0);
    }
    assert_eq!(wakes.get(), 1);
    assert_eq!(take_hwnd(hwnd), MAX_PENDING_PASTES as u32);
    assert_eq!(take_hwnd(hwnd), 0, "second drain returns 0");

    // Next batch after draining fires wake again on 0 -> 1.
    assert_eq!(win.send_paste(), 0);
    assert_eq!(wakes.get(), 2);
    assert_eq!(take_hwnd(hwnd), 1);
}

#[test]
fn destroy_window_cleans_up_inbox_entry() {
    let win = MessageWindow::new();
    let hwnd = win.hwnd();
    install_hwnd(hwnd, || {});
    assert!(has_inbox(hwnd));

    assert_eq!(win.send_paste(), 0);
    win.destroy();

    assert!(!has_inbox(hwnd), "WM_NCDESTROY must remove the HWND paste waker");
    assert_eq!(take_hwnd(hwnd), 0);
}

#[test]
fn nested_reentrant_wm_paste_inside_wake_does_not_panic_and_counts_both() {
    let win = MessageWindow::new();
    let raw = win.0;
    let hwnd = win.hwnd();
    let wakes = Rc::new(Cell::new(0u32));
    let nested_sent = Rc::new(Cell::new(false));
    let wakes_cb = Rc::clone(&wakes);
    let nested_cb = Rc::clone(&nested_sent);

    install_hwnd(hwnd, move || {
        wakes_cb.set(wakes_cb.get() + 1);
        if !nested_cb.replace(true) {
            assert_eq!(send_standalone_wm_paste(raw), 0);
        }
    });

    assert_eq!(win.send_paste(), 0);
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

    assert_eq!(win.send_paste(), 0);
    assert_eq!(first.get(), 0);
    assert_eq!(second.get(), 1);
    assert_eq!(take_hwnd(hwnd), 1);

    win.destroy();
    assert!(!has_inbox(hwnd));
}