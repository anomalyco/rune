use std::cell::Cell;

use windows_sys::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, HTCLIENT, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_XBUTTONDOWN, WS_OVERLAPPEDWINDOW,
};
use winit::platform::windows::{
    create_standalone_hwnd, current_hwnd_button_activated, current_hwnd_button_press_point,
    destroy_standalone_hwnd, dispatch_standalone_mouse_button, send_standalone_kill_focus,
    send_standalone_mouse_activate,
};

struct StandaloneWin(isize);
impl StandaloneWin {
    fn new() -> Self {
        Self(
            create_standalone_hwnd(WS_OVERLAPPEDWINDOW, 0, [40, 40, 200, 150], false)
                .expect("create_standalone_hwnd failed"),
        )
    }
}
impl Drop for StandaloneWin {
    fn drop(&mut self) {
        destroy_standalone_hwnd(self.0);
    }
}

#[test]
fn rune_wndproc_tracks_press_point_and_mouse_activate_across_buttons_and_nesting() {
    let w1 = StandaloneWin::new();
    let w2 = StandaloneWin::new();

    // 1. WM_MOUSEACTIVATE(HTCLIENT, WM_LBUTTONDOWN) arms activation for matching press & dblclk.
    send_standalone_mouse_activate(w1.0, HTCLIENT as u16, WM_LBUTTONDOWN as u16);
    let seen = Cell::new(None);
    assert!(dispatch_standalone_mouse_button(w1.0, WM_LBUTTONDOWN, -12, 34, || {
        seen.set(Some((
            current_hwnd_button_press_point(w1.0),
            current_hwnd_button_activated(w1.0),
            current_hwnd_button_activated(w2.0),
        )));
    }));
    assert_eq!(seen.get(), Some((Some((-12, 34)), Some(true), None)));
    assert_eq!(current_hwnd_button_press_point(w1.0), None, "cleared after dispatch returns");
    assert_eq!(current_hwnd_button_activated(w1.0), None);

    // 2. Subsequent click with no WM_MOUSEACTIVATE reports Some(false).
    let second = Cell::new(None);
    assert!(dispatch_standalone_mouse_button(w1.0, WM_LBUTTONDOWN, 50, 60, || {
        second.set(current_hwnd_button_activated(w1.0));
    }));
    assert_eq!(second.get(), Some(false));

    // 3. Button-up records client point without reporting button-down activation.
    let up = Cell::new(None);
    assert!(dispatch_standalone_mouse_button(w1.0, WM_LBUTTONUP, 77, 88, || {
        up.set(Some((
            current_hwnd_button_press_point(w1.0),
            current_hwnd_button_activated(w1.0),
        )));
    }));
    assert_eq!(up.get(), Some((Some((77, 88)), None)));

    // 4. CS_DBLCLKS: WM_MOUSEACTIVATE(WM_LBUTTONDOWN) pairs with WM_LBUTTONDBLCLK too.
    send_standalone_mouse_activate(w1.0, HTCLIENT as u16, WM_LBUTTONDOWN as u16);
    let dbl = Cell::new(None);
    assert!(dispatch_standalone_mouse_button(w1.0, WM_LBUTTONDBLCLK, 5, 6, || {
        dbl.set(current_hwnd_button_activated(w1.0));
    }));
    assert_eq!(dbl.get(), Some(true));

    // 5. Non-client hit (HTCAPTION) does not arm client activation.
    send_standalone_mouse_activate(w1.0, HTCAPTION as u16, WM_LBUTTONDOWN as u16);
    let nc = Cell::new(None);
    assert!(dispatch_standalone_mouse_button(w1.0, WM_LBUTTONDOWN, 10, 10, || {
        nc.set(current_hwnd_button_activated(w1.0));
    }));
    assert_eq!(nc.get(), Some(false));

    // 6. WM_KILLFOCUS clears stale armed activation; nested dispatch restores outer scope.
    send_standalone_mouse_activate(w1.0, HTCLIENT as u16, WM_RBUTTONDOWN as u16);
    send_standalone_kill_focus(w1.0);
    let after_blur = Cell::new(None);
    assert!(dispatch_standalone_mouse_button(w1.0, WM_RBUTTONDOWN, 1, 2, || {
        after_blur.set(current_hwnd_button_activated(w1.0));
    }));
    assert_eq!(after_blur.get(), Some(false));

    send_standalone_mouse_activate(w1.0, HTCLIENT as u16, WM_MBUTTONDOWN as u16);
    let restored = Cell::new(None);
    assert!(dispatch_standalone_mouse_button(w1.0, WM_MBUTTONDOWN, 11, 22, || {
        assert_eq!(current_hwnd_button_activated(w1.0), Some(true));
        assert!(dispatch_standalone_mouse_button(w2.0, WM_XBUTTONDOWN, 33, 44, || {
            assert_eq!(current_hwnd_button_press_point(w2.0), Some((33, 44)));
            assert_eq!(current_hwnd_button_activated(w2.0), Some(false));
        }));
        restored.set(Some((
            current_hwnd_button_press_point(w1.0),
            current_hwnd_button_activated(w1.0),
        )));
    }));
    assert_eq!(restored.get(), Some((Some((11, 22)), Some(true))));
    assert!(!dispatch_standalone_mouse_button(w1.0, WM_MOUSEWHEEL, 0, 0, || {}));
}