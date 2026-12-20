//! Pure unit tests for Win32 `WM_SETCURSOR` targeting, cursor visibility restore, capture release
//! guards, OS-drag handoff, and held-button capture/move recovery.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::io;
use std::mem;
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use rune_win32::Win32::Foundation::{LPARAM, WPARAM};
use rune_win32::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW};
use rune_win32::Win32::System::SystemServices::{
    MK_LBUTTON, MK_MBUTTON, MK_RBUTTON, MK_XBUTTON1, MK_XBUTTON2,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetIconInfo, HTCAPTION, HTCLIENT, HTLEFT, HTTOP, ICONINFO, IDC_IBEAM, LoadCursorW,
    WM_MOUSEMOVE,
};

use crate::event::{MouseButton, WindowEvent};
use crate::window::{Theme, WindowAttributes};

use super::cursor::{clear_stock_cursor_cache, handle_set_cursor, should_handle_set_cursor};
use super::icon::{
    XorPlane, build_icon_and_mask, create_bgra_hcursor, materialize_non_xor_stock_cursor,
    synthesize_outlined_from_pure_xor,
};
use super::pointer::{
    drain_capture_lost_buttons, drain_released_move_buttons, pressed_button_bit,
    should_release_capture,
};
use super::state::cursor_sync::{
    ClipOwnerRegistry, OsCursorOps, adjust_current_thread_hide, adjust_hide_counter,
    reconcile_os_cursor, release_for_destroy_with_ops, set_cursor_flags_with_ops,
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

struct MockCursorState {
    client_rect: io::Result<super::state::RectTuple>,
    cursor_pos: io::Result<(i32, i32)>,
    os_clip: Option<super::state::RectTuple>,
    get_clip_err: Option<io::ErrorKind>,
    set_clip_err: Option<io::ErrorKind>,
    set_clip_calls: Vec<Option<super::state::RectTuple>>,
    get_clip_calls: usize,
    hide_count: Cell<usize>,
    show_cursor_calls: Vec<bool>,
    on_get_clip: Option<Box<dyn FnOnce(&MockCursorOps)>>,
    on_set_clip: Option<Box<dyn FnOnce(&MockCursorOps)>>,
    reenter_before_apply: bool,
}

struct MockCursorOps {
    registry: ClipOwnerRegistry,
    inner: RefCell<MockCursorState>,
}

impl MockCursorOps {
    fn new(rect: super::state::RectTuple) -> Self {
        Self {
            registry: ClipOwnerRegistry::new(),
            inner: RefCell::new(MockCursorState {
                client_rect: Ok(rect),
                cursor_pos: Ok((rect.0, rect.1)),
                os_clip: None,
                get_clip_err: None,
                set_clip_err: None,
                set_clip_calls: Vec::new(),
                get_clip_calls: 0,
                hide_count: Cell::new(0),
                show_cursor_calls: Vec::new(),
                on_get_clip: None,
                on_set_clip: None,
                reenter_before_apply: false,
            }),
        }
    }
}

impl OsCursorOps for MockCursorOps {
    fn get_client_rect(&self) -> io::Result<super::state::RectTuple> {
        match &self.inner.borrow().client_rect {
            Ok(r) => Ok(*r),
            Err(e) => Err(io::Error::from(e.kind())),
        }
    }

    fn get_cursor_pos(&self) -> io::Result<(i32, i32)> {
        match &self.inner.borrow().cursor_pos {
            Ok(p) => Ok(*p),
            Err(e) => Err(io::Error::from(e.kind())),
        }
    }

    fn get_cursor_clip(&self) -> io::Result<super::state::RectTuple> {
        let (hook, result) = {
            let mut s = self.inner.borrow_mut();
            s.get_clip_calls += 1;
            let result = match s.get_clip_err {
                Some(kind) => Err(io::Error::from(kind)),
                None => Ok(s.os_clip.unwrap_or((-32000, -32000, 32000, 32000))),
            };
            (s.on_get_clip.take(), result)
        };
        if let Some(cb) = hook {
            cb(self);
        }
        result
    }

    fn set_cursor_clip(&self, rect: Option<super::state::RectTuple>) -> io::Result<()> {
        let (hook, before, err_kind) = {
            let mut s = self.inner.borrow_mut();
            s.set_clip_calls.push(rect);
            let before = s.reenter_before_apply;
            let err_kind = s.set_clip_err;
            if !before && err_kind.is_none() {
                s.os_clip = rect;
            }
            (s.on_set_clip.take(), before, err_kind)
        };
        if let Some(cb) = hook {
            cb(self);
        }
        if let Some(kind) = err_kind {
            return Err(io::Error::from(kind));
        }
        if before {
            self.inner.borrow_mut().os_clip = rect;
        }
        Ok(())
    }

    fn adjust_thread_hide(&self, delta: i8) {
        let s = self.inner.borrow();
        let mut calls = Vec::new();
        adjust_hide_counter(&s.hide_count, delta, |hidden| calls.push(hidden));
        drop(s);
        self.inner.borrow_mut().show_cursor_calls.extend(calls);
    }
}

fn focused_visible_state() -> Mutex<WindowState> {
    let mut ws = WindowState::new(&WindowAttributes::default(), 1.0, Theme::Light, None);
    ws.set_window_flags_in_place(|f| f.insert(WindowFlags::VISIBLE));
    ws.set_active(true);
    ws.set_focused(true);
    Mutex::new(ws)
}

#[test]
fn os_cursor_sync_negative_1x1_and_extreme_bounds_stay_inside_rect() {
    let locked = CursorFlags::GRABBED | CursorFlags::LOCKED;
    let hidden_grab = CursorFlags::GRABBED | CursorFlags::HIDDEN;
    for rect in [(-1, -1, 0, 0), (-5, -5, -4, -4), (i32::MIN, i32::MIN, i32::MIN + 1, i32::MIN + 1)]
    {
        for flags in [locked, hidden_grab] {
            let plan = plan_os_cursor_sync(flags, true, true, None, false, Some(rect), None);
            assert_eq!(plan.next_clip, Some(rect), "flags={flags:?} rect={rect:?}");
        }
    }
    let extreme = (i32::MIN, i32::MIN, i32::MAX, i32::MAX);
    let plan = plan_os_cursor_sync(hidden_grab, true, true, None, false, Some(extreme), None);
    assert_eq!(plan.next_clip, Some((-1, -1, 0, 0)));
}

#[test]
fn os_cursor_sync_owner_token_and_thread_hide_refcount_prevent_multi_window_clobber() {
    let shared = (100, 100, 500, 500);
    let ops = MockCursorOps::new(shared);
    let win_a = Rc::new(focused_visible_state());
    let win_b = Rc::new(focused_visible_state());
    let id_a = win_a.lock().unwrap().mouse.os_clip_owner_id;
    let id_b = win_b.lock().unwrap().mouse.os_clip_owner_id;
    assert_ne!(id_a, 0);
    assert_ne!(id_b, 0);
    assert_ne!(id_a, id_b);

    let all = CursorFlags::GRABBED | CursorFlags::HIDDEN | CursorFlags::IN_WINDOW;
    set_cursor_flags_with_ops(&win_a, &ops.registry, &ops, |f| *f = all).unwrap();
    assert_eq!(ops.registry.owner(), id_a);
    assert_eq!(ops.inner.borrow().hide_count.get(), 1);
    assert_eq!(ops.inner.borrow().show_cursor_calls, vec![true]);

    // Window B grabs the exact same rect and also hides: ShowCursor is not called again (1 -> 2).
    set_cursor_flags_with_ops(&win_b, &ops.registry, &ops, |f| *f = all).unwrap();
    assert_eq!(ops.registry.owner(), id_b);
    assert_eq!(ops.inner.borrow().os_clip, Some((300, 300, 301, 301)));
    assert_eq!(ops.inner.borrow().hide_count.get(), 2);
    assert_eq!(ops.inner.borrow().show_cursor_calls, vec![true]);

    // Destroying Window A must not clobber B's identical clip or unhide the cursor while B hides.
    let calls_before = ops.inner.borrow().set_clip_calls.len();
    release_for_destroy_with_ops(&win_a, &ops.registry, &ops);
    release_for_destroy_with_ops(&win_a, &ops.registry, &ops); // WM_NCDESTROY idempotence
    assert_eq!(ops.inner.borrow().set_clip_calls.len(), calls_before);
    assert_eq!(ops.registry.owner(), id_b);
    assert_eq!(ops.inner.borrow().os_clip, Some((300, 300, 301, 301)));
    assert_eq!(ops.inner.borrow().hide_count.get(), 1);
    assert_eq!(ops.inner.borrow().show_cursor_calls, vec![true]);

    // Releasing Window B clears both the clip and the last hide count (1 -> 0).
    release_for_destroy_with_ops(&win_b, &ops.registry, &ops);
    release_for_destroy_with_ops(&win_b, &ops.registry, &ops);
    assert_eq!(ops.registry.owner(), 0);
    assert_eq!(ops.inner.borrow().os_clip, None);
    assert_eq!(ops.inner.borrow().hide_count.get(), 0);
    assert_eq!(ops.inner.borrow().show_cursor_calls, vec![true, false]);
}

#[test]
fn os_cursor_sync_error_paths_preserve_owner_and_restore_visibility() {
    let rect = (10, 20, 210, 220);
    let ops = MockCursorOps::new(rect);
    let win = focused_visible_state();
    let id = win.lock().unwrap().mouse.os_clip_owner_id;
    let center = (110, 120, 111, 121);

    set_cursor_flags_with_ops(&win, &ops.registry, &ops, |f| {
        *f = CursorFlags::GRABBED | CursorFlags::HIDDEN | CursorFlags::IN_WINDOW;
    })
    .unwrap();
    assert_eq!(ops.inner.borrow().os_clip, Some(center));
    assert_eq!(ops.inner.borrow().hide_count.get(), 1);

    // Failed GetClipCursor still releases when this window owns the clip.
    ops.inner.borrow_mut().get_clip_err = Some(io::ErrorKind::PermissionDenied);
    set_cursor_flags_with_ops(&win, &ops.registry, &ops, |f| f.remove(CursorFlags::GRABBED))
        .unwrap();
    assert_eq!(ops.inner.borrow().os_clip, None);
    assert_eq!(ops.registry.owner(), 0);
    ops.inner.borrow_mut().get_clip_err = None;

    // Re-acquire, then fail ClipCursor(None) during hide/minimize: owner stays tracked AND
    // ShowCursor visibility restoration still runs.
    set_cursor_flags_with_ops(&win, &ops.registry, &ops, |f| f.insert(CursorFlags::GRABBED))
        .unwrap();
    ops.inner.borrow_mut().set_clip_err = Some(io::ErrorKind::PermissionDenied);
    win.lock().unwrap().set_window_flags_in_place(|f| f.insert(WindowFlags::MINIMIZED));
    assert!(reconcile_os_cursor(&win, &ops.registry, &ops).is_err());
    assert_eq!(win.lock().unwrap().mouse.os_clip_rect, Some(center));
    assert_eq!(ops.registry.owner(), id);
    assert!(!win.lock().unwrap().mouse.os_hidden_applied);
    assert_eq!(ops.inner.borrow().hide_count.get(), 0);
    assert_eq!(*ops.inner.borrow().show_cursor_calls.last().unwrap(), false);

    // Destroy with failing ClipCursor(None) still releases owner token and does not double-dec.
    release_for_destroy_with_ops(&win, &ops.registry, &ops);
    assert_eq!(ops.registry.owner(), 0);
    assert_eq!(win.lock().unwrap().mouse.os_clip_rect, None);
    assert_eq!(ops.inner.borrow().hide_count.get(), 0);

    // Failed grab acquire rolls back GRABBED | LOCKED without reverting HIDDEN | IN_WINDOW.
    let win2 = focused_visible_state();
    assert!(
        set_cursor_flags_with_ops(&win2, &ops.registry, &ops, |f| {
            *f = CursorFlags::GRABBED | CursorFlags::LOCKED | CursorFlags::HIDDEN | CursorFlags::IN_WINDOW;
        })
        .is_err()
    );
    assert_eq!(
        win2.lock().unwrap().mouse.cursor_flags(),
        CursorFlags::HIDDEN | CursorFlags::IN_WINDOW,
    );
    assert_eq!(win2.lock().unwrap().mouse.os_clip_rect, None);
    assert!(win2.lock().unwrap().mouse.os_hidden_applied);
    assert_eq!(ops.inner.borrow().hide_count.get(), 1);
}

#[test]
fn os_cursor_sync_external_clip_replacement_is_not_clobbered() {
    let rect = (0, 0, 200, 200);
    let external = (500, 500, 900, 900);
    let ops = MockCursorOps::new(rect);
    let win = focused_visible_state();

    set_cursor_flags_with_ops(&win, &ops.registry, &ops, |f| f.insert(CursorFlags::GRABBED))
        .unwrap();
    ops.inner.borrow_mut().os_clip = Some(external);
    let calls_before = ops.inner.borrow().set_clip_calls.len();
    set_cursor_flags_with_ops(&win, &ops.registry, &ops, |f| f.remove(CursorFlags::GRABBED))
        .unwrap();
    assert_eq!(ops.inner.borrow().set_clip_calls.len(), calls_before);
    assert_eq!(ops.inner.borrow().os_clip, Some(external));
    assert_eq!(ops.registry.owner(), 0);
}

#[test]
fn os_cursor_sync_reentrant_destroy_during_clip_reconciles_without_leak() {
    for reenter_before_apply in [false, true] {
        let old_rect = (0, 0, 100, 100);
        let new_rect = (50, 50, 250, 250);
        let ops = MockCursorOps::new(old_rect);
        let win = Rc::new(focused_visible_state());
        set_cursor_flags_with_ops(&win, &ops.registry, &ops, |f| {
            *f = CursorFlags::GRABBED | CursorFlags::HIDDEN | CursorFlags::IN_WINDOW;
        })
        .unwrap();
        assert_eq!(ops.inner.borrow().hide_count.get(), 1);

        // Move window while reentrantly destroying it mid-ClipCursor.
        let win_hook = Rc::clone(&win);
        {
            let mut s = ops.inner.borrow_mut();
            s.client_rect = Ok(new_rect);
            s.reenter_before_apply = reenter_before_apply;
            s.on_set_clip = Some(Box::new(move |hook_ops| {
                release_for_destroy_with_ops(&win_hook, &hook_ops.registry, hook_ops);
            }));
        }
        win.lock().unwrap().mouse.bump_os_cursor_gen();
        reconcile_os_cursor(&win, &ops.registry, &ops).unwrap();

        let ws = win.lock().unwrap();
        assert!(ws.mouse.os_cursor_destroyed);
        assert_eq!(ws.mouse.os_clip_rect, None);
        assert!(!ws.mouse.os_hidden_applied);
        assert!(ws.mouse.cursor_flags().is_empty());
        assert_eq!(ops.registry.owner(), 0);
        assert_eq!(ops.inner.borrow().os_clip, None);
        assert_eq!(ops.inner.borrow().hide_count.get(), 0);
        assert_eq!(ops.inner.borrow().show_cursor_calls, vec![true, false]);
    }

    // Reentrant focus loss (generation bump without destroy) during acquire releases the clip.
    let ops = MockCursorOps::new((0, 0, 200, 200));
    let win = Rc::new(focused_visible_state());
    let win_hook = Rc::clone(&win);
    ops.inner.borrow_mut().on_set_clip = Some(Box::new(move |_| {
        win_hook.lock().unwrap().set_focused(false);
    }));
    set_cursor_flags_with_ops(&win, &ops.registry, &ops, |f| f.insert(CursorFlags::GRABBED))
        .unwrap();
    assert_eq!(ops.registry.owner(), 0);
    assert_eq!(ops.inner.borrow().os_clip, None);
    assert_eq!(win.lock().unwrap().mouse.os_clip_rect, None);
}

#[test]
fn os_cursor_sync_reentrant_acquire_during_release_preserves_new_owner() {
    let rect_a = (0, 0, 200, 200);
    let rect_b_other = (300, 300, 600, 600);

    // Window B acquiring during A's `get_cursor_clip` skips A's `ClipCursor(None)` entirely, even
    // when B picks the exact same rect or `get_cursor_clip` fails.
    for rect_b in [rect_a, rect_b_other] {
        for get_clip_err in [None, Some(io::ErrorKind::PermissionDenied)] {
            let ops = MockCursorOps::new(rect_a);
            let win_a = focused_visible_state();
            let win_b = Rc::new(focused_visible_state());
            let id_b = win_b.lock().unwrap().mouse.os_clip_owner_id;
            set_cursor_flags_with_ops(&win_a, &ops.registry, &ops, |f| {
                f.insert(CursorFlags::GRABBED);
            })
            .unwrap();

            let win_b_hook = Rc::clone(&win_b);
            let calls_before = {
                let mut s = ops.inner.borrow_mut();
                s.get_clip_err = get_clip_err;
                s.on_get_clip = Some(Box::new(move |hook_ops| {
                    hook_ops.inner.borrow_mut().client_rect = Ok(rect_b);
                    set_cursor_flags_with_ops(&win_b_hook, &hook_ops.registry, hook_ops, |f| {
                        f.insert(CursorFlags::GRABBED);
                    })
                    .unwrap();
                }));
                s.set_clip_calls.len()
            };
            set_cursor_flags_with_ops(&win_a, &ops.registry, &ops, |f| {
                f.remove(CursorFlags::GRABBED);
            })
            .unwrap();

            assert_eq!(ops.registry.owner(), id_b);
            assert_eq!(ops.inner.borrow().os_clip, Some(rect_b));
            assert_eq!(ops.inner.borrow().set_clip_calls[calls_before..], [Some(rect_b)]);
            assert_eq!(win_a.lock().unwrap().mouse.os_clip_rect, None);
            assert_eq!(win_b.lock().unwrap().mouse.os_clip_rect, Some(rect_b));
        }
    }

    // Window B acquiring during A's `set_cursor_clip(None)` is restored even when A's `None`
    // takes effect after B's acquire (`reenter_before_apply = true`).
    for reenter_before_apply in [false, true] {
        let ops = MockCursorOps::new(rect_a);
        let win_a = focused_visible_state();
        let win_b = Rc::new(focused_visible_state());
        let id_b = win_b.lock().unwrap().mouse.os_clip_owner_id;
        set_cursor_flags_with_ops(&win_a, &ops.registry, &ops, |f| f.insert(CursorFlags::GRABBED))
            .unwrap();

        let win_b_hook = Rc::clone(&win_b);
        {
            let mut s = ops.inner.borrow_mut();
            s.reenter_before_apply = reenter_before_apply;
            s.on_set_clip = Some(Box::new(move |hook_ops| {
                hook_ops.inner.borrow_mut().client_rect = Ok(rect_b_other);
                set_cursor_flags_with_ops(&win_b_hook, &hook_ops.registry, hook_ops, |f| {
                    f.insert(CursorFlags::GRABBED);
                })
                .unwrap();
            }));
        }
        set_cursor_flags_with_ops(&win_a, &ops.registry, &ops, |f| f.remove(CursorFlags::GRABBED))
            .unwrap();

        assert_eq!(ops.registry.owner(), id_b);
        assert_eq!(ops.inner.borrow().os_clip, Some(rect_b_other));
        assert_eq!(win_a.lock().unwrap().mouse.os_clip_rect, None);
        assert_eq!(win_b.lock().unwrap().mouse.os_clip_rect, Some(rect_b_other));
    }

    // Window A re-acquiring during its own `set_cursor_clip(None)` keeps A's newer clip active.
    let rect_a2 = (20, 30, 220, 230);
    let ops = MockCursorOps::new(rect_a);
    let win_a = Rc::new(focused_visible_state());
    let id_a = win_a.lock().unwrap().mouse.os_clip_owner_id;
    set_cursor_flags_with_ops(&win_a, &ops.registry, &ops, |f| f.insert(CursorFlags::GRABBED))
        .unwrap();
    let win_a_hook = Rc::clone(&win_a);
    {
        let mut s = ops.inner.borrow_mut();
        s.reenter_before_apply = true;
        s.on_set_clip = Some(Box::new(move |hook_ops| {
            hook_ops.inner.borrow_mut().client_rect = Ok(rect_a2);
            set_cursor_flags_with_ops(&win_a_hook, &hook_ops.registry, hook_ops, |f| {
                f.insert(CursorFlags::GRABBED);
            })
            .unwrap();
        }));
    }
    set_cursor_flags_with_ops(&win_a, &ops.registry, &ops, |f| f.remove(CursorFlags::GRABBED))
        .unwrap();
    assert_eq!(ops.registry.owner(), id_a);
    assert_eq!(ops.inner.borrow().os_clip, Some(rect_a2));
    assert_eq!(win_a.lock().unwrap().mouse.os_clip_rect, Some(rect_a2));
}

#[test]
fn os_cursor_sync_thread_hide_refcount_is_independent_across_threads() {
    let b1 = Arc::new(Barrier::new(2));
    let b2 = Arc::new(Barrier::new(2));
    let b3 = Arc::new(Barrier::new(2));
    let log = Arc::new(Mutex::new(Vec::new()));

    let (b1_a, b2_a, b3_a, log_a) =
        (Arc::clone(&b1), Arc::clone(&b2), Arc::clone(&b3), Arc::clone(&log));
    let t1 = thread::spawn(move || {
        let mut record = |hidden| log_a.lock().unwrap().push((1u8, hidden));
        adjust_current_thread_hide(1, &mut record);
        adjust_current_thread_hide(1, &mut record);
        b1_a.wait();
        b2_a.wait();
        adjust_current_thread_hide(-1, &mut record);
        adjust_current_thread_hide(-1, &mut record);
        b3_a.wait();
        thread::current().id()
    });

    let log_b = Arc::clone(&log);
    let t2 = thread::spawn(move || {
        let mut record = |hidden| log_b.lock().unwrap().push((2u8, hidden));
        b1.wait();
        adjust_current_thread_hide(1, &mut record);
        adjust_current_thread_hide(1, &mut record);
        b2.wait();
        b3.wait();
        adjust_current_thread_hide(-1, &mut record);
        adjust_current_thread_hide(-1, &mut record);
        thread::current().id()
    });

    assert_ne!(t1.join().unwrap(), t2.join().unwrap());
    assert_eq!(*log.lock().unwrap(), vec![(1, true), (2, true), (1, false), (2, false)]);
}

fn set_mono_bit(buf: &mut [u8], stride: usize, x: usize, y: usize, one: bool) {
    let bit = 0x80u8 >> (x & 7);
    let slot = &mut buf[y * stride + (x >> 3)];
    if one { *slot |= bit; } else { *slot &= !bit; }
}

#[test]
fn pure_xor_1bpp_cursor_synthesizes_light_and_dark_halos() {
    let (w, h, stride) = (32usize, 32usize, 4usize);
    let and_mask = vec![0xffu8; stride * h];
    let mut xor_mask = vec![0u8; stride * h];
    for y in 4..=27 { set_mono_bit(&mut xor_mask, stride, 16, y, true); }
    for x in 13..=19 {
        set_mono_bit(&mut xor_mask, stride, x, 4, true);
        set_mono_bit(&mut xor_mask, stride, x, 27, true);
    }
    let plane = XorPlane::Mono { data: &xor_mask, stride };
    let light = synthesize_outlined_from_pure_xor(32, 32, &and_mask, stride, plane, (32, 32), false)
        .expect("light 1-bpp pure-XOR synthesis");
    let dark = synthesize_outlined_from_pure_xor(32, 32, &and_mask, stride, plane, (32, 32), true)
        .expect("dark 1-bpp pure-XOR synthesis");
    assert_eq!((light.len(), dark.len()), (w * h * 4, w * h * 4));

    let px = |buf: &[u8], rw: usize, x: usize, y: usize| -> [u8; 4] {
        buf[(y * rw + x) * 4..(y * rw + x) * 4 + 4].try_into().unwrap()
    };
    assert_eq!(px(&light, w, 16, 16), [0, 0, 0, 255]);
    assert_eq!(px(&light, w, 15, 16), [216, 216, 216, 216]);
    assert_eq!(px(&light, w, 12, 3), [216, 216, 216, 216]);
    assert_eq!(px(&light, w, 0, 0), [0, 0, 0, 0]);
    assert_eq!(px(&dark, w, 16, 16), [255, 255, 255, 255]);
    assert_eq!(px(&dark, w, 15, 16), [0, 0, 0, 216]);
    assert_eq!(px(&dark, w, 12, 3), [0, 0, 0, 216]);
    assert_eq!(px(&dark, w, 0, 0), [0, 0, 0, 0]);

    let rebuilt_and = build_icon_and_mask(&light, 32, 32);
    for y in 0..h {
        for x in 0..w {
            let and_one = ((rebuilt_and[y * stride + (x >> 3)] >> (7 - (x & 7))) & 1) == 1;
            let opaque = px(&light, w, x, y)[3] > 0;
            assert_eq!(and_one, !opaque, "AND mask mismatch at ({x}, {y})");
        }
    }

    let created = create_bgra_hcursor(&light, 32, 32, 16, 15).expect("create_bgra_hcursor");
    assert!(!created.as_raw_handle().is_null());
    let mut info = ICONINFO::default();
    // SAFETY: `created` holds a live `HCURSOR` and `&mut info` is writable.
    assert_ne!(unsafe { GetIconInfo(created.as_raw_handle(), &mut info) }, 0);
    let mut bm = BITMAP::default();
    // SAFETY: `info.hbmColor` is non-null for a 32-bpp cursor and `&raw mut bm` is writable.
    let got = unsafe {
        GetObjectW(info.hbmColor, mem::size_of::<BITMAP>() as i32, (&raw mut bm).cast::<c_void>())
    };
    // SAFETY: delete the bitmaps returned by `GetIconInfo`.
    unsafe {
        if !info.hbmColor.is_null() { crate::win32::ignore(DeleteObject(info.hbmColor)); }
        if !info.hbmMask.is_null() { crate::win32::ignore(DeleteObject(info.hbmMask)); }
    }
    assert_ne!(got, 0);
    assert_eq!((info.fIcon, info.xHotspot, info.yHotspot, bm.bmWidth, bm.bmHeight), (0, 16, 15, 32, 32));

    // Nearest-neighbor scaling of the core grid before halo generation: 4x4 pixel (2, 2) maps to
    // 6x6 block (3..=4, 3..=4) with a crisp 1 px 8-connected halo around the scaled block.
    let sm_and = vec![0xffu8; 4 * 4];
    let mut sm_xor = vec![0u8; 4 * 4];
    set_mono_bit(&mut sm_xor, 4, 2, 2, true);
    let scaled = synthesize_outlined_from_pure_xor(
        4, 4, &sm_and, 4, XorPlane::Mono { data: &sm_xor, stride: 4 }, (6, 6), false,
    )
    .expect("scaled 4x4 -> 6x6 synthesis");
    assert_eq!(scaled.len(), 6 * 6 * 4);
    assert_eq!(px(&scaled, 6, 3, 3), [0, 0, 0, 255]);
    assert_eq!(px(&scaled, 6, 4, 4), [0, 0, 0, 255]);
    assert_eq!(px(&scaled, 6, 2, 2), [216, 216, 216, 216]);
    assert_eq!(px(&scaled, 6, 5, 5), [216, 216, 216, 216]);
    assert_eq!(px(&scaled, 6, 1, 1), [0, 0, 0, 0]);
}

#[test]
fn pure_xor_4bpp_expanded_bgra_cursor_is_synthesized() {
    let (w, h, stride) = (48usize, 48usize, 48usize.div_ceil(32) * 4);
    let and_mask = vec![0xffu8; stride * h];
    let mut color = vec![0u8; w * h * 4];
    for y in 10..=38 {
        color[(y * w + 24) * 4..(y * w + 24) * 4 + 4].copy_from_slice(&[255, 255, 255, 0]);
    }
    for x in 20..=28 {
        color[(10 * w + x) * 4..(10 * w + x) * 4 + 4].copy_from_slice(&[255, 255, 255, 0]);
        color[(38 * w + x) * 4..(38 * w + x) * 4 + 4].copy_from_slice(&[255, 255, 255, 0]);
    }
    let light = synthesize_outlined_from_pure_xor(
        48, 48, &and_mask, stride, XorPlane::Bgra32 { data: &color }, (48, 48), false,
    )
    .expect("48x48 expanded pure-XOR synthesis");
    assert_eq!(&light[(24 * w + 24) * 4..(24 * w + 24) * 4 + 4], &[0, 0, 0, 255]);
    assert_eq!(&light[(23 * w + 23) * 4..(23 * w + 23) * 4 + 4], &[216, 216, 216, 216]);
    assert_eq!(&light[0..4], &[0, 0, 0, 0]);
}

#[test]
fn opaque_black_inverted_and_argb_cursors_return_none() {
    let (w, h, stride) = (16usize, 16usize, 4usize);
    let opaque_and = vec![0u8; stride * h];
    let empty_xor = vec![0u8; stride * h];
    let all_and = vec![0xffu8; stride * h];
    let empty_mono = XorPlane::Mono { data: &empty_xor, stride };
    assert!(synthesize_outlined_from_pure_xor(16, 16, &opaque_and, stride, empty_mono, (16, 16), false).is_none());

    let mut inv_and = all_and.clone();
    let mut inv_xor = empty_xor.clone();
    set_mono_bit(&mut inv_and, stride, 7, 8, false);
    set_mono_bit(&mut inv_xor, stride, 8, 8, true);
    let inv_mono = XorPlane::Mono { data: &inv_xor, stride };
    assert!(synthesize_outlined_from_pure_xor(16, 16, &inv_and, stride, inv_mono, (16, 16), false).is_none());

    let mut argb = vec![0u8; w * h * 4];
    argb[(8 * w + 8) * 4..(8 * w + 8) * 4 + 4].copy_from_slice(&[0x12, 0x34, 0x56, 0x80]);
    assert!(synthesize_outlined_from_pure_xor(16, 16, &all_and, stride, XorPlane::Bgra32 { data: &argb }, (16, 16), false).is_none());

    assert!(synthesize_outlined_from_pure_xor(16, 16, &all_and, stride, empty_mono, (16, 16), true).is_none());
    let zero_bgra = vec![0u8; w * h * 4];
    assert!(synthesize_outlined_from_pure_xor(16, 16, &all_and, stride, XorPlane::Bgra32 { data: &zero_bgra }, (16, 16), true).is_none());
    let lit_mono = XorPlane::Mono { data: &all_and, stride };
    assert!(synthesize_outlined_from_pure_xor(0, 16, &all_and, stride, lit_mono, (16, 16), false).is_none());
    assert!(synthesize_outlined_from_pure_xor(16, 16, &all_and, stride, lit_mono, (0, 16), false).is_none());
    assert!(synthesize_outlined_from_pure_xor(16, 16, &all_and, stride, lit_mono, (513, 16), false).is_none());
    assert!(synthesize_outlined_from_pure_xor(16, 16, &all_and, 2, lit_mono, (16, 16), false).is_none());
    let bad_buf = vec![0xffu8; 5 * h];
    assert!(synthesize_outlined_from_pure_xor(16, 16, &bad_buf, 5, lit_mono, (16, 16), false).is_none());
    assert!(synthesize_outlined_from_pure_xor(16, 16, &all_and, stride, XorPlane::Mono { data: &bad_buf, stride: 5 }, (16, 16), false).is_none());
}

#[cfg(target_os = "windows")]
#[test]
fn live_win32_ibeam_materialization_does_not_leak_or_panic() {
    assert!(materialize_non_xor_stock_cursor(ptr::null_mut(), false, (32, 32)).is_none());
    // SAFETY: reads the shared stock `IDC_IBEAM` cursor handle without mutating global cursor state.
    let ibeam = unsafe { LoadCursorW(ptr::null_mut(), IDC_IBEAM) };
    assert!(!ibeam.is_null());
    for dark in [false, true] {
        if let Some(raii) = materialize_non_xor_stock_cursor(ibeam, dark, (32, 32)) {
            assert!(!raii.as_raw_handle().is_null());
            drop(raii);
        }
    }
    drop(clear_stock_cursor_cache());
}
