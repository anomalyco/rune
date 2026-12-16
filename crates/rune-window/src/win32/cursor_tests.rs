//! Pure unit tests for Win32 `WM_SETCURSOR` targeting and held-button capture/move recovery.

use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{LPARAM, WPARAM};
use windows_sys::Win32::System::SystemServices::{
    MK_LBUTTON, MK_MBUTTON, MK_RBUTTON, MK_XBUTTON1, MK_XBUTTON2,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, HTCLIENT, HTLEFT, HTTOP, WM_MOUSEMOVE,
};

use crate::event::MouseButton;
use crate::window::{Theme, WindowAttributes};

use super::cursor::{handle_set_cursor, should_handle_set_cursor};
use super::pointer::{
    drain_capture_lost_buttons, drain_released_move_buttons, pressed_button_bit,
};
use super::state::WindowState;
use super::wndproc::ProcResult;

#[test]
fn wm_setcursor_predicate_and_handler_require_own_window_and_htclient() {
    let window_wp: WPARAM = 0x1000;
    let child_wp: WPARAM = 0x2000;
    let window = ptr::without_provenance_mut::<c_void>(window_wp);
    let mk_lparam = |hit: u32| (hit | (WM_MOUSEMOVE << 16)) as LPARAM;

    assert!(should_handle_set_cursor(window, window_wp, mk_lparam(HTCLIENT)));
    assert!(!should_handle_set_cursor(window, window_wp, mk_lparam(HTTOP)));
    assert!(!should_handle_set_cursor(window, window_wp, mk_lparam(HTLEFT)));
    assert!(!should_handle_set_cursor(window, window_wp, mk_lparam(HTCAPTION)));
    assert!(!should_handle_set_cursor(window, child_wp, mk_lparam(HTCLIENT)));

    let state = Mutex::new(WindowState::new(&WindowAttributes::default(), 1.0, Theme::Light, None));
    assert!(matches!(
        handle_set_cursor(window, window_wp, mk_lparam(HTCLIENT), &state),
        ProcResult::Value(1)
    ));
    for (wp, hit) in [
        (window_wp, HTTOP),
        (window_wp, HTLEFT),
        (window_wp, HTCAPTION),
        (child_wp, HTCLIENT),
    ] {
        assert!(matches!(
            handle_set_cursor(window, wp, mk_lparam(hit), &state),
            ProcResult::DefWindowProc(got) if got == wp
        ));
    }
}

#[test]
fn pressed_buttons_bitmask_recovers_lost_capture_and_uncaptured_moves() {
    let left = pressed_button_bit(MouseButton::Left);
    let right = pressed_button_bit(MouseButton::Right);
    let middle = pressed_button_bit(MouseButton::Middle);
    let back = pressed_button_bit(MouseButton::Back);
    let forward = pressed_button_bit(MouseButton::Forward);
    assert_eq!([left, right, middle, back, forward], [1, 2, 4, 8, 16]);
    assert_eq!(pressed_button_bit(MouseButton::Other(7)), 0);

    // Losing capture to another window drains all held buttons and clears `capture_count`.
    let mut capture_count = 2;
    let mut pressed = left | right;
    assert_eq!(drain_capture_lost_buttons(false, &mut capture_count, &mut pressed), left | right);
    assert_eq!(capture_count, 0);
    assert_eq!(pressed, 0);

    // `WM_CAPTURECHANGED` targeting the same window keeps capture and held buttons intact.
    capture_count = 1;
    pressed = left;
    assert_eq!(drain_capture_lost_buttons(true, &mut capture_count, &mut pressed), 0);
    assert_eq!(capture_count, 1);
    assert_eq!(pressed, left);

    // Normal `WM_LBUTTONUP` clears the bit before `ReleaseCapture()` fires `WM_CAPTURECHANGED`.
    capture_count -= 1;
    pressed &= !left;
    assert_eq!(drain_capture_lost_buttons(false, &mut capture_count, &mut pressed), 0);
    assert_eq!(capture_count, 0);
    assert_eq!(pressed, 0);

    // While captured, `WM_MOUSEMOVE` never synthesizes missing button-up releases.
    pressed = left | right;
    assert_eq!(drain_released_move_buttons(0, false, &mut pressed), 0);
    assert_eq!(pressed, left | right);

    // Once uncaptured, only buttons whose `MK_*BUTTON` flag is clear are drained.
    assert_eq!(drain_released_move_buttons(MK_RBUTTON as usize, true, &mut pressed), left);
    assert_eq!(pressed, right);

    // All five standard `MK_*BUTTON` flags map to their tracked bits when uncaptured.
    pressed = left | right | middle | back | forward;
    let keep = (MK_LBUTTON | MK_MBUTTON | MK_XBUTTON2) as usize;
    assert_eq!(drain_released_move_buttons(keep, true, &mut pressed), right | back);
    assert_eq!(pressed, left | middle | forward);
    assert_eq!(drain_released_move_buttons(MK_RBUTTON as usize | MK_XBUTTON1 as usize, true, &mut pressed), left | middle | forward);
    assert_eq!(pressed, 0);
}
