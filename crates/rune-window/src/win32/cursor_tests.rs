//! Pure unit tests for Win32 `WM_SETCURSOR` targeting, cursor visibility restore, capture release
//! guards, OS-drag handoff, and held-button capture/move recovery.

use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;

use rune_win32::Win32::Foundation::{LPARAM, WPARAM};
use rune_win32::Win32::System::SystemServices::{
    MK_LBUTTON, MK_MBUTTON, MK_RBUTTON, MK_XBUTTON1, MK_XBUTTON2,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, HTCLIENT, HTLEFT, HTTOP, WM_MOUSEMOVE,
};

use crate::event::{MouseButton, WindowEvent};
use crate::window::{Theme, WindowAttributes};

use super::cursor::{handle_set_cursor, should_handle_set_cursor};
use super::pointer::{
    drain_capture_lost_buttons, drain_released_move_buttons, pressed_button_bit,
    should_release_capture,
};
use super::state::{
    CursorFlags, MouseProperties, OsCursorSyncPlan, WindowFlags, WindowState, plan_os_cursor_sync,
};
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

    // While captured, `WM_MOUSEMOVE` never reports missing button-up releases.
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
    assert_eq!(
        drain_released_move_buttons((MK_RBUTTON | MK_XBUTTON1) as usize, true, &mut pressed),
        left | middle | forward
    );
    assert_eq!(pressed, 0);
}

#[test]
fn should_release_capture_guards_foreign_and_null_owners() {
    let window = ptr::without_provenance_mut::<c_void>(0x1000);
    let other = ptr::without_provenance_mut::<c_void>(0x2000);
    let null = ptr::null_mut::<c_void>();

    assert!(should_release_capture(true, window, window));
    assert!(!should_release_capture(false, window, window));
    assert!(!should_release_capture(true, window, other));
    assert!(!should_release_capture(true, window, null));
    assert!(!should_release_capture(true, null, null));
    assert!(!should_release_capture(true, null, window));
}

#[test]
fn start_os_drag_clears_tracking_so_capture_changed_emits_no_duplicate_loss() {
    let mut state = WindowState::new(&WindowAttributes::default(), 1.0, Theme::Light, None);
    state.mouse.capture_count = 1;
    state.mouse.pressed_buttons = pressed_button_bit(MouseButton::Left);

    assert!(state.begin_os_drag_tracking());
    assert!(state.dragging);
    assert_eq!(state.mouse.capture_count, 0);
    assert_eq!(state.mouse.pressed_buttons, 0);
    assert!(!state.begin_os_drag_tracking(), "re-entrant drag handoff must be ignored");

    // The synchronous `WM_CAPTURECHANGED` fired by `ReleaseCapture()` sees empty tracking and
    // therefore emits neither `CaptureLost` nor a duplicate release ahead of `WM_EXITSIZEMOVE`.
    assert_eq!(
        drain_capture_lost_buttons(
            false,
            &mut state.mouse.capture_count,
            &mut state.mouse.pressed_buttons,
        ),
        0
    );
}

#[test]
fn win32_capture_loss_emits_capture_lost_and_guards_release_capture() {
    assert_eq!(WindowEvent::CaptureLost, WindowEvent::CaptureLost);

    let pointer_src = include_str!("pointer.rs");
    assert_eq!(
        pointer_src.matches("ElementState::Released").count(),
        1,
        "only `emit_button_up` may emit `ElementState::Released` so capture loss never clicks",
    );
    assert!(pointer_src.matches("WindowEvent::CaptureLost").count() >= 2);
    assert!(pointer_src.contains("should_release_capture("));
    assert!(pointer_src.contains("GetCapture()"));

    let window_src = include_str!("window.rs");
    let drag_start = window_src.find("fn start_os_drag(").expect("find start_os_drag");
    let drag_end = drag_start
        + window_src[drag_start..].find("#[cfg(test)]").expect("find end of start_os_drag");
    let drag_body = &window_src[drag_start..drag_end];
    let begin_pos = drag_body.find("begin_os_drag_tracking()").expect("find begin_os_drag_tracking");
    let guard_pos = drag_body.find("should_release_capture(").expect("find should_release_capture");
    let release_pos = drag_body.find("ReleaseCapture()").expect("find ReleaseCapture");
    assert!(begin_pos < guard_pos && guard_pos < release_pos);
    assert!(window_src.contains("set_window_cursor_visible("));

    let cursor_src = include_str!("cursor.rs");
    let vis_start = cursor_src
        .find("fn set_window_cursor_visible(")
        .expect("find set_window_cursor_visible");
    let vis_end = vis_start
        + cursor_src[vis_start..].find("fn reapply_window_cursor(").expect("find reapply_window_cursor");
    assert!(cursor_src[vis_start..vis_end].contains("reapply_window_cursor("));
}

#[test]
fn os_cursor_sync_plan_releases_and_restores_clip_across_focus_move_hide_and_multi_window() {
    let rect_a = (100, 200, 500, 600);
    let rect_a_moved = (-1920, -1080, -1120, -480);
    let rect_b = (600, 100, 1200, 700);
    let none = OsCursorSyncPlan { next_clip: None, release_prior_clip: None, set_hidden: None };

    // Idle state and grabbed-while-unfocused do not claim an OS clip or touch ShowCursor.
    assert_eq!(plan_os_cursor_sync(CursorFlags::empty(), false, false, None, false, None, None), none);
    assert_eq!(
        plan_os_cursor_sync(CursorFlags::GRABBED, false, true, None, false, Some(rect_a), None),
        none,
    );

    // Gaining focus acquires the confined client rect; moving replaces it without unclipping first.
    assert_eq!(
        plan_os_cursor_sync(CursorFlags::GRABBED, true, true, None, false, Some(rect_a), None),
        OsCursorSyncPlan { next_clip: Some(rect_a), release_prior_clip: None, set_hidden: None },
    );
    assert_eq!(
        plan_os_cursor_sync(
            CursorFlags::GRABBED,
            true,
            true,
            Some(rect_a),
            false,
            Some(rect_a_moved),
            None,
        ),
        OsCursorSyncPlan {
            next_clip: Some(rect_a_moved),
            release_prior_clip: None,
            set_hidden: None,
        },
    );

    // Locked mode clamps cursor_pos into [left, right - 1] x [top, bottom - 1] and defaults to center.
    let locked = CursorFlags::GRABBED | CursorFlags::LOCKED;
    assert_eq!(
        plan_os_cursor_sync(locked, true, true, None, false, Some(rect_a), Some((250, 350))),
        OsCursorSyncPlan {
            next_clip: Some((250, 350, 251, 351)),
            release_prior_clip: None,
            set_hidden: None,
        },
    );
    assert_eq!(
        plan_os_cursor_sync(locked, true, true, None, false, Some(rect_a), Some((10, 999))),
        OsCursorSyncPlan {
            next_clip: Some((100, 599, 101, 600)),
            release_prior_clip: None,
            set_hidden: None,
        },
    );
    assert_eq!(
        plan_os_cursor_sync(locked, true, true, None, false, Some(rect_a), None),
        OsCursorSyncPlan {
            next_clip: Some((300, 400, 301, 401)),
            release_prior_clip: None,
            set_hidden: None,
        },
    );
    assert_eq!(
        plan_os_cursor_sync(locked, true, true, None, false, Some((-3, -2, -2, -1)), None),
        OsCursorSyncPlan {
            next_clip: Some((-3, -2, -2, -1)),
            release_prior_clip: None,
            set_hidden: None,
        },
    );

    // Confined + hidden locks to center (ignoring cursor_pos) and toggles ShowCursor only on change.
    let grabbed_hidden_in = CursorFlags::GRABBED | CursorFlags::HIDDEN | CursorFlags::IN_WINDOW;
    assert_eq!(
        plan_os_cursor_sync(grabbed_hidden_in, true, true, None, false, Some(rect_a), Some((111, 222))),
        OsCursorSyncPlan {
            next_clip: Some((300, 400, 301, 401)),
            release_prior_clip: None,
            set_hidden: Some(true),
        },
    );
    assert_eq!(
        plan_os_cursor_sync(
            grabbed_hidden_in,
            true,
            true,
            Some((300, 400, 301, 401)),
            true,
            Some(rect_a),
            None,
        ),
        OsCursorSyncPlan {
            next_clip: Some((300, 400, 301, 401)),
            release_prior_clip: None,
            set_hidden: None,
        },
    );
    // Leaving the window or hiding/minimizing releases ShowCursor and any active clip.
    assert_eq!(
        plan_os_cursor_sync(
            CursorFlags::GRABBED | CursorFlags::HIDDEN,
            true,
            true,
            Some((300, 400, 301, 401)),
            true,
            Some(rect_a),
            None,
        ),
        OsCursorSyncPlan {
            next_clip: Some((300, 400, 301, 401)),
            release_prior_clip: None,
            set_hidden: Some(false),
        },
    );
    assert_eq!(
        plan_os_cursor_sync(grabbed_hidden_in, false, false, Some(rect_a), true, Some(rect_a), None),
        OsCursorSyncPlan {
            next_clip: None,
            release_prior_clip: Some(rect_a),
            set_hidden: Some(false),
        },
    );

    // Empty, inverted, or missing client rects release any prior clip instead of clamping.
    for empty in [None, Some((10, 20, 10, 50)), Some((10, 20, 50, 20)), Some((50, 20, 10, 50))] {
        assert_eq!(
            plan_os_cursor_sync(locked, true, true, Some(rect_a), false, empty, None),
            OsCursorSyncPlan {
                next_clip: None,
                release_prior_clip: Some(rect_a),
                set_hidden: None,
            },
        );
    }

    // Multi-window handoff: window B taking ClipCursor before A's blur prevents A from clobbering B.
    let mut os_clip: Option<(i32, i32, i32, i32)> = Some(rect_a);
    let plan_b =
        plan_os_cursor_sync(CursorFlags::GRABBED, true, true, None, false, Some(rect_b), None);
    assert_eq!(plan_b.next_clip, Some(rect_b));
    if let Some(next) = plan_b.next_clip {
        os_clip = Some(next);
    }
    let plan_a_blur =
        plan_os_cursor_sync(CursorFlags::GRABBED, false, true, Some(rect_a), false, Some(rect_a), None);
    assert_eq!(plan_a_blur.release_prior_clip, Some(rect_a));
    if plan_a_blur.release_prior_clip == os_clip {
        os_clip = None;
    }
    assert_eq!(os_clip, Some(rect_b));
    let plan_b_blur =
        plan_os_cursor_sync(CursorFlags::GRABBED, false, true, Some(rect_b), false, Some(rect_b), None);
    if plan_b_blur.release_prior_clip == os_clip {
        os_clip = None;
    }
    assert_eq!(os_clip, None);
    // Refocusing restores the clip cleanly from None; ungrabbing releases it.
    let plan_a_refocus =
        plan_os_cursor_sync(CursorFlags::GRABBED, true, true, None, false, Some(rect_a), None);
    assert_eq!(plan_a_refocus.next_clip, Some(rect_a));
    assert_eq!(
        plan_os_cursor_sync(CursorFlags::empty(), true, true, Some(rect_a), false, Some(rect_a), None),
        OsCursorSyncPlan { next_clip: None, release_prior_clip: Some(rect_a), set_hidden: None },
    );

    // WindowState predicates gate clip/hide ownership on focus, visibility, and minimize state.
    let state = Mutex::new(WindowState::new(&WindowAttributes::default(), 1.0, Theme::Light, None));
    {
        let mut ws = state.lock().unwrap();
        assert_eq!(ws.mouse.os_clip_rect, None);
        assert!(!ws.mouse.os_hidden_applied);
        assert!(!ws.can_own_cursor_clip() && !ws.can_hide_cursor());
        ws.set_window_flags_in_place(|f| f.insert(WindowFlags::VISIBLE));
        assert!(!ws.can_own_cursor_clip() && ws.can_hide_cursor());
        ws.set_active(true);
        assert!(!ws.can_own_cursor_clip());
        ws.set_focused(true);
        assert!(ws.can_own_cursor_clip() && ws.can_hide_cursor());
        ws.set_window_flags_in_place(|f| f.insert(WindowFlags::MINIMIZED));
        assert!(!ws.can_own_cursor_clip() && !ws.can_hide_cursor());
        ws.set_window_flags_in_place(|f| f.remove(WindowFlags::MINIMIZED));
        assert!(ws.can_own_cursor_clip() && ws.can_hide_cursor());
    }
    // Zero-syscall fast paths do not touch a null HWND when no grab/hide or OS state is active.
    MouseProperties::set_cursor_flags_unlocked(&state, ptr::null_mut(), |f| {
        f.insert(CursorFlags::IN_WINDOW);
    })
    .unwrap();
    MouseProperties::sync_os_cursor_for_window(&state, ptr::null_mut(), true);
    assert!(state.lock().unwrap().mouse.cursor_flags().is_empty());
    MouseProperties::release_os_cursor_for_destroy(&state);
}
