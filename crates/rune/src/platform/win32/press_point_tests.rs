use windows_sys::Win32::Foundation::{LPARAM, LRESULT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, HTCLIENT, MA_ACTIVATE, MA_ACTIVATEANDEAT, MA_NOACTIVATE, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use super::{ButtonDownKind, MouseActivateState, button_down_kind, button_message};

fn mouse_activate_lparam(hit: u32, trigger: u32) -> LPARAM {
    ((trigger as usize) << 16 | (hit as usize & 0xFFFF)) as LPARAM
}

#[test]
fn button_message_includes_all_down_up_and_double_click_messages() {
    for msg in [
        WM_LBUTTONDOWN,
        WM_LBUTTONUP,
        WM_LBUTTONDBLCLK,
        WM_RBUTTONDOWN,
        WM_RBUTTONUP,
        WM_RBUTTONDBLCLK,
        WM_MBUTTONDOWN,
        WM_MBUTTONUP,
        WM_MBUTTONDBLCLK,
        WM_XBUTTONDOWN,
        WM_XBUTTONUP,
        WM_XBUTTONDBLCLK,
    ] {
        assert!(button_message(msg), "expected mouse button message {msg:#x} to be recorded");
    }

    assert!(!button_message(WM_MOUSEWHEEL));
    assert!(!button_message(WM_MOUSEMOVE));
}

#[test]
fn button_down_kind_matches_presses_and_double_clicks_only() {
    assert_eq!(button_down_kind(WM_LBUTTONDOWN), Some(ButtonDownKind::Left));
    assert_eq!(button_down_kind(WM_LBUTTONDBLCLK), Some(ButtonDownKind::Left));
    assert_eq!(button_down_kind(WM_RBUTTONDOWN), Some(ButtonDownKind::Right));
    assert_eq!(button_down_kind(WM_RBUTTONDBLCLK), Some(ButtonDownKind::Right));
    assert_eq!(button_down_kind(WM_MBUTTONDOWN), Some(ButtonDownKind::Middle));
    assert_eq!(button_down_kind(WM_MBUTTONDBLCLK), Some(ButtonDownKind::Middle));
    assert_eq!(button_down_kind(WM_XBUTTONDOWN), Some(ButtonDownKind::X));
    assert_eq!(button_down_kind(WM_XBUTTONDBLCLK), Some(ButtonDownKind::X));
    assert_eq!(button_down_kind(WM_LBUTTONUP), None);
    assert_eq!(button_down_kind(WM_RBUTTONUP), None);
    assert_eq!(button_down_kind(WM_MBUTTONUP), None);
    assert_eq!(button_down_kind(WM_XBUTTONUP), None);
}

#[test]
fn mouse_activate_pairs_client_activation_with_matching_button_down_and_clears_for_next_press() {
    let mut state = MouseActivateState::default();
    let hwnd = 0x1001;

    // 1. WM_MOUSEACTIVATE (HTCLIENT + WM_LBUTTONDOWN -> MA_ACTIVATE) arms activation.
    state.note_mouse_activate(hwnd, mouse_activate_lparam(HTCLIENT, WM_LBUTTONDOWN), MA_ACTIVATE as LRESULT);
    let outer = state.begin_button_down(hwnd, ButtonDownKind::Left);
    assert_eq!(state.current_activated(hwnd), Some(true));
    assert_eq!(state.current_activated(0x2002), None, "other window must not observe activation");
    state.end_button_down(outer);
    assert_eq!(state.current_activated(hwnd), None, "cleared after DefSubclassProc returns");

    // 2. Subsequent click with no WM_MOUSEACTIVATE reports Some(false).
    let outer = state.begin_button_down(hwnd, ButtonDownKind::Left);
    assert_eq!(state.current_activated(hwnd), Some(false));
    state.end_button_down(outer);

    // 3. CS_DBLCLKS: WM_MOUSEACTIVATE with WM_LBUTTONDOWN pairs with WM_LBUTTONDBLCLK too.
    state.note_mouse_activate(hwnd, mouse_activate_lparam(HTCLIENT, WM_LBUTTONDOWN), MA_ACTIVATE as LRESULT);
    let outer = state.begin_button_down(hwnd, button_down_kind(WM_LBUTTONDBLCLK).unwrap());
    assert_eq!(state.current_activated(hwnd), Some(true));
    state.end_button_down(outer);
}

#[test]
fn non_client_noactivate_and_eaten_results_do_not_arm_activation() {
    let mut state = MouseActivateState::default();
    let hwnd = 0x1001;

    // Titlebar click (HTCAPTION) must not arm client button-down activation.
    state.note_mouse_activate(hwnd, mouse_activate_lparam(HTCAPTION, WM_LBUTTONDOWN), MA_ACTIVATE as LRESULT);
    let outer = state.begin_button_down(hwnd, ButtonDownKind::Left);
    assert_eq!(state.current_activated(hwnd), Some(false));
    state.end_button_down(outer);

    // MA_NOACTIVATE (WS_EX_NOACTIVATE overlay) and MA_ACTIVATEANDEAT must not arm activation.
    for verdict in [MA_NOACTIVATE, MA_ACTIVATEANDEAT] {
        state.note_mouse_activate(hwnd, mouse_activate_lparam(HTCLIENT, WM_LBUTTONDOWN), verdict as LRESULT);
        let outer = state.begin_button_down(hwnd, ButtonDownKind::Left);
        assert_eq!(state.current_activated(hwnd), Some(false));
        state.end_button_down(outer);
    }
}

#[test]
fn killfocus_clears_stale_pending_activation_and_nested_dispatches_restore_outer() {
    let mut state = MouseActivateState::default();
    let (h1, h2) = (0x1001, 0x2002);

    state.note_mouse_activate(h1, mouse_activate_lparam(HTCLIENT, WM_RBUTTONDOWN), MA_ACTIVATE as LRESULT);
    state.clear_hwnd(h2); // other window clearing must leave h1 intact
    let outer1 = state.begin_button_down(h1, ButtonDownKind::Right);
    assert_eq!(state.current_activated(h1), Some(true));

    // Nested dispatch on h2 preserves h1's active status upon unwinding.
    let outer2 = state.begin_button_down(h2, ButtonDownKind::Left);
    assert_eq!(state.current_activated(h2), Some(false));
    state.end_button_down(outer2);
    assert_eq!(state.current_activated(h1), Some(true));
    state.end_button_down(outer1);
    assert_eq!(state.current_activated(h1), None);

    // Focus loss before a button-down clears stale pending activation.
    state.note_mouse_activate(h1, mouse_activate_lparam(HTCLIENT, WM_LBUTTONDOWN), MA_ACTIVATE as LRESULT);
    state.clear_hwnd(h1);
    let outer = state.begin_button_down(h1, ButtonDownKind::Left);
    assert_eq!(state.current_activated(h1), Some(false));
    state.end_button_down(outer);
}
