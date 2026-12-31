//! Live Win32 `RuneWndProc` and pointer/sub-pixel regression tests for paint deferral,
//! `WM_SYSCOMMAND`/`WM_SIZE` state sync, negative-coordinate math, and pointer cancellation.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

use rune_win32::Win32::Foundation::{HWND, POINTS};
use rune_win32::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use rune_win32::Win32::Graphics::Gdi::{GetUpdateRect, InvalidateRect, SC_SCREENSAVE};
use rune_win32::Win32::System::SystemServices::MK_LBUTTON;
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::Input::Pointer::{
    POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_FLAGS, POINTER_INFO,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, HTCAPTION, HTRIGHT, IsWindowVisible, MSG, PM_NOREMOVE,
    PM_REMOVE, PeekMessageW, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, SIZE_MAXHIDE, SIZE_MAXIMIZED,
    SIZE_MAXSHOW, SIZE_MINIMIZED, SIZE_RESTORED, SW_HIDE, SW_MINIMIZE, SW_SHOWNOACTIVATE,
    SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW,
    SetWindowPos, ShowWindow, TranslateMessage, WINDOWPOS, WM_CANCELMODE, WM_CREATE, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCACTIVATE, WM_NCLBUTTONDOWN, WM_PAINT,
    WM_POINTERCAPTURECHANGED, WM_POINTERUPDATE, WM_SHOWWINDOW, WM_SIZE, WM_SYSCOMMAND,
    WM_WINDOWPOSCHANGED,
};
use rune_win32::core::BOOL;

use crate::backend::WindowBackend;
use crate::dpi::{LogicalSize, PhysicalPosition};
use crate::event::{Touch, TouchPhase, WindowEvent};
use crate::window::{Fullscreen, ResizeDirection, Theme, WindowAttributes};

use super::event_loop::{
    EventLoopRunner, InternalEvent, Win32ActiveLoop, close_exec_queue, create_event_target_window,
    insert_event_target_window_data, new_exec_queue,
};
use super::pointer::{
    classify_pointer_phase, pointer_frame_handles_originating, split_screen_subpixel,
};
use super::state::{PendingOsDrag, WindowFlags, WindowState};
use super::window::{Win32Window, normalize_drag_threshold, pack_points, system_drag_threshold};

pub(super) struct WndProcTestLoop {
    pub(super) active: Win32ActiveLoop,
    hwnds: Vec<HWND>,
}

impl WndProcTestLoop {
    pub(super) fn new() -> Self {
        // SAFETY: `GetCurrentThreadId` takes no arguments.
        let thread_id = unsafe { GetCurrentThreadId() };
        let thread_msg_target = create_event_target_window();
        let runner_shared = Rc::new(EventLoopRunner::new());
        let exec_tasks = new_exec_queue();
        insert_event_target_window_data(
            thread_msg_target,
            Rc::clone(&runner_shared),
            Arc::clone(&exec_tasks),
        );
        let active = Win32ActiveLoop { thread_id, thread_msg_target, runner_shared, exec_tasks };
        Self { active, hwnds: Vec::new() }
    }

    pub(super) fn create_window(&mut self, attrs: WindowAttributes) -> Win32Window {
        let win = Win32Window::new(&self.active, attrs.with_visible(false).with_active(false))
            .expect("live Win32 test window creation failed");
        self.hwnds.push(win.hwnd());
        win
    }

    fn pump_messages(&self) {
        let mut msg = MSG::default();
        // SAFETY: drains all currently queued messages on this test thread without blocking.
        unsafe {
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                super::ignore(TranslateMessage(&msg));
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for WndProcTestLoop {
    fn drop(&mut self) {
        self.pump_messages();
        close_exec_queue(&self.active.exec_tasks);
        for hwnd in self.hwnds.drain(..) {
            // SAFETY: destroys any live test HWND owned by this thread.
            super::ignore(unsafe { DestroyWindow(hwnd) });
        }
        // SAFETY: destroys the isolated helper target HWND owned by this test thread.
        super::ignore(unsafe { DestroyWindow(self.active.thread_msg_target) });
        self.pump_messages();
    }
}

pub(super) struct HandlerGuard<'a>(pub(super) &'a EventLoopRunner);
impl Drop for HandlerGuard<'_> {
    fn drop(&mut self) { self.0.clear_event_handler(); }
}

fn cloak_window(hwnd: HWND) {
    let cloak: BOOL = 1;
    // SAFETY: cloaks `hwnd` so test windows stay hidden even when `WS_VISIBLE` is set.
    super::ignore(unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK as u32,
            (&raw const cloak).cast::<c_void>(),
            mem::size_of::<BOOL>() as u32,
        )
    });
}

fn has_pending_paint(hwnd: HWND) -> bool {
    let mut msg = MSG::default();
    // SAFETY: peeks without removing to check whether `WM_PAINT` is pending for `hwnd`.
    unsafe { PeekMessageW(&mut msg, hwnd, WM_PAINT, WM_PAINT, PM_NOREMOVE) != 0 }
}

#[test]
fn wm_paint_while_buffering_validates_without_rearming_until_handler_exits() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(
        WindowAttributes::default().with_inner_size(LogicalSize::new(64.0, 64.0)),
    );
    let hwnd = win.hwnd();
    cloak_window(hwnd);
    // SAFETY: sets `WS_VISIBLE` without activation so Win32 tracks `WM_PAINT` queues.
    super::ignore(unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) });
    lp.pump_messages();
    lp.active.runner_shared.reset_runner();
    win.window_state_lock().redraw_requested = false;
    assert!(!has_pending_paint(hwnd), "baseline paint queue must be empty");

    let redraws = Cell::new(0u32);
    let saw_buffered_paint = Cell::new(false);
    let re_request_once = Cell::new(true);
    let _guard = HandlerGuard(&lp.active.runner_shared);
    // SAFETY: `_guard` clears the handler before locals drop.
    unsafe {
        lp.active.runner_shared.set_event_handler(|event| match event {
            InternalEvent::UserEvent => {
                assert!(lp.active.runner_shared.should_buffer());
                // SAFETY: dirties `hwnd` and dispatches synchronous `WM_PAINT` while buffering.
                super::ignore(InvalidateRect(hwnd, ptr::null(), 0));
                assert!((GetUpdateRect(hwnd, ptr::null_mut(), 0) != 0));
                super::ignore(SendMessageW(hwnd, WM_PAINT, 0, 0));
                assert!(
                    !(GetUpdateRect(hwnd, ptr::null_mut(), 0) != 0),
                    "buffered WM_PAINT must validate the update region via DefWindowProcW"
                );
                assert!(
                    !has_pending_paint(hwnd),
                    "buffered WM_PAINT must NOT re-arm RDW_INTERNALPAINT before handler exits"
                );
                assert!(win.window_state_lock().redraw_requested);
                assert_eq!(redraws.get(), 0);
                // Second `WM_PAINT` while still buffering deduplicates cleanly without re-arming.
                // SAFETY: dispatches second synchronous `WM_PAINT` while still inside handler.
                super::ignore(SendMessageW(hwnd, WM_PAINT, 0, 0));
                assert!(!has_pending_paint(hwnd));
                saw_buffered_paint.set(true);
            }
            InternalEvent::WindowEvent { event: WindowEvent::RedrawRequested, .. } => {
                redraws.set(redraws.get() + 1);
                if re_request_once.replace(false) {
                    win.request_redraw();
                }
            }
            _ => {}
        });
    }

    lp.active.runner_shared.send_event(InternalEvent::UserEvent);
    assert!(saw_buffered_paint.get());
    assert_eq!(redraws.get(), 0, "deferred wake must arm asynchronously via RedrawWindow");
    assert!(!win.window_state_lock().redraw_requested, "flush consumes redraw_requested");
    // Do not call `has_pending_paint(hwnd)` before pumping: Win32 `PeekMessageW(..., PM_NOREMOVE)`
    // clears the one-shot `RDW_INTERNALPAINT` flag when `hrgnUpdate` is `NULL`, which would drop
    // the deferred `WM_PAINT` before `lp.pump_messages()` can dispatch it.

    // First pump dispatches the deferred `WM_PAINT` -> `RedrawRequested` (which calls
    // `request_redraw()` once) and then a follow-up `WM_PAINT`, leaving the queue clean.
    lp.pump_messages();
    assert_eq!(redraws.get(), 2);
    assert!(!has_pending_paint(hwnd));
    // SAFETY: hides the cloaked test window before teardown.
    super::ignore(unsafe { ShowWindow(hwnd, SW_HIDE) });
}

#[test]
fn wm_syscommand_masks_low_bits_and_wm_size_syncs_minimized_preserving_maximized() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(WindowAttributes::default());
    let hwnd = win.hwnd();
    cloak_window(hwnd);

    // Hold `MARKER_RETAIN_STATE_ON_SIZE` so nested `WM_SIZE` from `DefWindowProcW` cannot mask
    // `WM_SYSCOMMAND`'s own `MINIMIZED` flag transitions.
    win.window_state_lock()
        .set_window_flags_in_place(|f| f.insert(WindowFlags::MARKER_RETAIN_STATE_ON_SIZE));

    // SAFETY: sends `WM_SYSCOMMAND` with Windows low-nibble flags set (`| 0x0002`).
    unsafe {
        super::ignore(SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            (SC_MINIMIZE | 0x0002) as usize,
            0,
        ));
        assert!(win.window_state_lock().window_flags().contains(WindowFlags::MINIMIZED));

        super::ignore(SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            (SC_RESTORE | 0x0002) as usize,
            0,
        ));
        assert!(!win.window_state_lock().window_flags().contains(WindowFlags::MINIMIZED));

        super::ignore(SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            (SC_MINIMIZE | 0x0004) as usize,
            0,
        ));
        assert!(win.window_state_lock().window_flags().contains(WindowFlags::MINIMIZED));

        super::ignore(SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            (SC_MAXIMIZE | 0x0002) as usize,
            0,
        ));
        assert!(!win.window_state_lock().window_flags().contains(WindowFlags::MINIMIZED));

        win.window_state_lock().fullscreen = Some(Fullscreen::Borderless(None));
        let ss = SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            (SC_SCREENSAVE | 0x0002) as usize,
            0,
        );
        assert_eq!(ss, 0);
        win.window_state_lock().fullscreen = None;
        super::ignore(ShowWindow(hwnd, SW_HIDE));
    }

    win.window_state_lock().set_window_flags_in_place(|f| {
        f.remove(WindowFlags::MARKER_RETAIN_STATE_ON_SIZE | WindowFlags::MAXIMIZED | WindowFlags::MINIMIZED);
    });

    let send_size = |kind: u32| {
        let lp_dims = ((240usize << 16) | 320usize) as isize;
        // SAFETY: sends synthetic `WM_SIZE` to verify `WindowFlags` sync on the live HWND.
        super::ignore(unsafe { SendMessageW(hwnd, WM_SIZE, kind as usize, lp_dims) });
        win.window_state_lock().window_flags()
    };

    let f = send_size(SIZE_MAXIMIZED);
    assert!(f.contains(WindowFlags::MAXIMIZED) && !f.contains(WindowFlags::MINIMIZED));

    // Minimizing a maximized window MUST preserve `MAXIMIZED` alongside `MINIMIZED`.
    let f = send_size(SIZE_MINIMIZED);
    assert!(f.contains(WindowFlags::MINIMIZED) && f.contains(WindowFlags::MAXIMIZED));

    // `SIZE_MAXSHOW` and `SIZE_MAXHIDE` concern other pop-up windows and must leave flags alone.
    assert_eq!(send_size(SIZE_MAXSHOW), f);
    assert_eq!(send_size(SIZE_MAXHIDE), f);

    let f = send_size(SIZE_MAXIMIZED);
    assert!(f.contains(WindowFlags::MAXIMIZED) && !f.contains(WindowFlags::MINIMIZED));

    let f = send_size(SIZE_RESTORED);
    assert!(!f.contains(WindowFlags::MAXIMIZED) && !f.contains(WindowFlags::MINIMIZED));

    let f = send_size(SIZE_MINIMIZED);
    assert!(f.contains(WindowFlags::MINIMIZED) && !f.contains(WindowFlags::MAXIMIZED));

    let f = send_size(SIZE_RESTORED);
    assert!(!f.contains(WindowFlags::MAXIMIZED) && !f.contains(WindowFlags::MINIMIZED));
}

#[test]
fn split_screen_subpixel_handles_negative_zero_and_positive_coordinates() {
    for (coord, expected_base, expected_frac) in [
        (12.25_f64, 12_i32, 0.25_f64),
        (7.0, 7, 0.0),
        (0.0, 0, 0.0),
        (-0.0, 0, 0.0),
        (-0.25, -1, 0.75),
        (-10.25, -11, 0.75),
        (-1919.75, -1920, 0.25),
        (-3.0, -3, 0.0),
    ] {
        let (base, frac) = split_screen_subpixel(coord);
        assert_eq!(base, expected_base, "coord={coord}");
        assert!((frac - expected_frac).abs() < 1e-12, "coord={coord}, frac={frac}");
        assert!((0.0..1.0).contains(&frac), "coord={coord}, frac={frac}");
        assert!(((f64::from(base) + frac) - coord).abs() < 1e-12, "coord={coord}");
    }
}

#[test]
fn pointer_phase_classification_and_capture_changed_emit_cancelled() {
    assert_eq!(classify_pointer_phase(POINTER_FLAG_CANCELED), Some(TouchPhase::Cancelled));
    assert_eq!(
        classify_pointer_phase(POINTER_FLAG_CANCELED | POINTER_FLAG_UP),
        Some(TouchPhase::Cancelled)
    );
    assert_eq!(
        classify_pointer_phase(
            POINTER_FLAG_CANCELED | POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT
        ),
        Some(TouchPhase::Cancelled)
    );
    assert_eq!(classify_pointer_phase(POINTER_FLAG_DOWN), Some(TouchPhase::Started));
    assert_eq!(
        classify_pointer_phase(POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT),
        Some(TouchPhase::Started)
    );
    assert_eq!(classify_pointer_phase(POINTER_FLAG_UP), Some(TouchPhase::Ended));
    assert_eq!(
        classify_pointer_phase(POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT),
        Some(TouchPhase::Moved)
    );
    // Hovering update (without `INCONTACT`) must return `None` to promote via `DefWindowProcW`.
    assert_eq!(classify_pointer_phase(POINTER_FLAG_UPDATE), None);
    assert_eq!(classify_pointer_phase(0), None);

    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(WindowAttributes::default());
    let touches = RefCell::new(Vec::<Touch>::new());
    let _guard = HandlerGuard(&lp.active.runner_shared);
    // SAFETY: `_guard` clears the handler before `touches` drops.
    unsafe {
        lp.active.runner_shared.set_event_handler(|event| {
            if let InternalEvent::WindowEvent { event: WindowEvent::Touch(touch), .. } = event {
                touches.borrow_mut().push(touch);
            }
        });
    }

    win.window_state_lock().mouse.last_position = Some(PhysicalPosition::new(42.5, 84.25));
    // SAFETY: dispatches synthetic `WM_POINTERCAPTURECHANGED` to the live test HWND.
    let res1 = unsafe {
        SendMessageW(win.hwnd(), WM_POINTERCAPTURECHANGED, 77, 0)
    };
    assert_eq!(res1, 0);

    win.window_state_lock().mouse.last_position = None;
    // SAFETY: dispatches second `WM_POINTERCAPTURECHANGED` with no cached cursor position.
    let res2 = unsafe {
        SendMessageW(win.hwnd(), WM_POINTERCAPTURECHANGED, 88, 0)
    };
    assert_eq!(res2, 0);

    // Unhandled/hovering `WM_POINTERUPDATE` forwards through `DefWindowProcW` without touch events.
    // SAFETY: dispatches synthetic `WM_POINTERUPDATE` with no active pointer history.
    super::ignore(unsafe {
        SendMessageW(win.hwnd(), WM_POINTERUPDATE, 99, 0)
    });

    let recorded = touches.borrow();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].phase, TouchPhase::Cancelled);
    assert_eq!(recorded[0].id, 77);
    assert_eq!(recorded[0].location, PhysicalPosition::new(42.5, 84.25));
    assert_eq!(recorded[1].phase, TouchPhase::Cancelled);
    assert_eq!(recorded[1].id, 88);
    assert_eq!(recorded[1].location, PhysicalPosition::new(0.0, 0.0));
}

#[test]
fn mixed_pointer_frame_promotes_hovering_originating_pointer_to_def_window_proc() {
    let mk_info = |id: u32, flags: POINTER_FLAGS| POINTER_INFO {
        pointerId: id,
        pointerFlags: flags,
        ..Default::default()
    };

    // Mixed current frame (`pointers = 2`): pointer 1 is touching, pointer 2 is hovering.
    // Pointer 2's message must NOT be treated as handled so `DefWindowProcW` promotes hover.
    let mixed = [
        mk_info(1, POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT),
        mk_info(2, POINTER_FLAG_UPDATE),
    ];
    assert!(!pointer_frame_handles_originating(&mixed, 2, 2));
    assert!(pointer_frame_handles_originating(&mixed, 2, 1));

    // Stale history (`entries = 2, pointers = 1`): current frame (index 0) is hovering while
    // older history entry (index 1) was in contact. Must still promote hover to `DefWindowProcW`.
    let stale_history = [
        mk_info(2, POINTER_FLAG_UPDATE),
        mk_info(2, POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT),
    ];
    assert!(!pointer_frame_handles_originating(&stale_history, 1, 2));

    // Active multi-history contact (`entries = 2, pointers = 1`): current frame is in contact.
    let active_history = [
        mk_info(1, POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT),
        mk_info(1, POINTER_FLAG_DOWN),
    ];
    assert!(pointer_frame_handles_originating(&active_history, 1, 1));

    // Cancelled originating pointer in current frame is handled.
    let cancelled = [mk_info(3, POINTER_FLAG_CANCELED)];
    assert!(pointer_frame_handles_originating(&cancelled, 1, 3));

    // Missing originating pointer or zero-pointer frame is unhandled.
    assert!(!pointer_frame_handles_originating(&mixed, 2, 99));
    assert!(!pointer_frame_handles_originating(&mixed, 0, 1));
}

#[test]
fn pending_caption_drag_state_honors_threshold_and_edge_cases() {
    assert_eq!(normalize_drag_threshold(4, 6), (4, 6));
    assert_eq!(normalize_drag_threshold(-4, -6), (4, 6));
    assert_eq!(normalize_drag_threshold(0, 0), (0, 0));
    assert_eq!(
        normalize_drag_threshold(i32::MIN, i32::MAX),
        (i32::MIN.unsigned_abs(), i32::MAX as u32)
    );

    let pending = PendingOsDrag {
        origin: (100, 20),
        threshold: (4, 2),
    };
    for pos in [(100, 20), (103, 21), (97, 19)] {
        assert!(!pending.exceeded_by(pos), "inside threshold: {pos:?}");
    }
    for pos in [(104, 20), (96, 20), (100, 22), (100, 18)] {
        assert!(pending.exceeded_by(pos), "at threshold: {pos:?}");
    }

    let mut state = WindowState::new(&WindowAttributes::default(), 1.0, Theme::Light, None);
    state.mouse.left_down_position = Some((50, 20));
    assert!(!state.begin_or_defer_caption_drag(true, (4, 4)));
    assert_eq!(
        state.pending_drag,
        Some(PendingOsDrag {
            origin: (50, 20),
            threshold: (4, 4)
        })
    );
    assert!(!state.dragging);

    // Partial move stays deferred, and duplicate drag requests keep the original press origin.
    state.mouse.left_move_position = Some((53, 20));
    assert!(!state.advance_pending_drag((53, 23), true));
    assert!(!state.begin_or_defer_caption_drag(true, (4, 4)));
    assert_eq!(state.pending_drag.map(|p| p.origin), Some((50, 20)));

    // Crossing the threshold promotes into active drag tracking and blocks re-entrant calls.
    assert!(state.advance_pending_drag((54, 20), true));
    assert_eq!(state.pending_drag, None);
    assert!(state.dragging);
    assert!(!state.begin_or_defer_caption_drag(true, (4, 4)));

    // Missing `MK_LBUTTON` cancels pending drag without starting.
    state.dragging = false;
    state.mouse.left_down_position = Some((50, 20));
    state.mouse.left_move_position = None;
    assert!(!state.begin_or_defer_caption_drag(true, (4, 4)));
    assert!(!state.advance_pending_drag((80, 20), false));
    assert_eq!(state.pending_drag, None);
    assert!(!state.dragging);

    // Zero threshold, already-crossed move, and non-mouse calls start immediately.
    assert!(state.begin_or_defer_caption_drag(true, (0, 4)));
    state.dragging = false;
    state.mouse.left_down_position = Some((50, 20));
    state.mouse.left_move_position = Some((54, 20));
    assert!(state.begin_or_defer_caption_drag(true, (4, 4)));
    state.dragging = false;
    assert!(state.begin_or_defer_caption_drag(false, (4, 4)));
}

#[test]
fn live_win32_caption_drag_defers_until_system_threshold_and_cancels_cleanly() {
    let mut lp = WndProcTestLoop::new();
    let win = lp
        .create_window(WindowAttributes::default().with_inner_size(LogicalSize::new(200.0, 80.0)));
    let hwnd = win.hwnd();
    let pt = |x: i16, y: i16| pack_points(POINTS { x, y });
    let take_nc_down = || {
        let mut msg = MSG::default();
        // SAFETY: removes any queued `WM_NCLBUTTONDOWN` so the test never enters a modal drag loop.
        (unsafe {
            PeekMessageW(
                &mut msg,
                hwnd,
                WM_NCLBUTTONDOWN,
                WM_NCLBUTTONDOWN,
                PM_REMOVE,
            )
        } != 0)
            .then_some(msg.wParam)
    };
    let (cx, cy) = system_drag_threshold();

    if cx > 0 && cx <= 1000 && cy > 0 && cy <= 1000 {
        let (dx, dy) = (cx as i16, cy as i16);
        // Sub-threshold jitter followed by release never posts `WM_NCLBUTTONDOWN`.
        // SAFETY: dispatches synthetic mouse messages to a live window owned by this thread.
        unsafe {
            super::ignore(SendMessageW(
                hwnd,
                WM_LBUTTONDOWN,
                MK_LBUTTON as usize,
                pt(50, 20),
            ));
        }
        win.drag_window().unwrap();
        assert!(win.window_state_lock().pending_drag.is_some());
        assert!(!win.window_state_lock().dragging);
        assert_eq!(take_nc_down(), None);
        // SAFETY: synthetic client-area move while left button is held.
        unsafe {
            super::ignore(SendMessageW(
                hwnd,
                WM_MOUSEMOVE,
                MK_LBUTTON as usize,
                pt(50 + dx - 1, 20 + dy - 1),
            ));
            super::ignore(SendMessageW(
                hwnd,
                WM_LBUTTONUP,
                0,
                pt(50 + dx - 1, 20 + dy - 1),
            ));
        }
        assert_eq!(win.window_state_lock().pending_drag, None);
        assert!(!win.window_state_lock().dragging);
        assert_eq!(take_nc_down(), None);

        // Moving to `SM_CXDRAG` promotes to `WM_NCLBUTTONDOWN(HTCAPTION)`.
        // SAFETY: synthetic press and threshold-crossing move on a live test window.
        unsafe {
            super::ignore(SendMessageW(
                hwnd,
                WM_LBUTTONDOWN,
                MK_LBUTTON as usize,
                pt(50, 20),
            ));
        }
        win.drag_window().unwrap();
        // SAFETY: synthetic move reaching `SM_CXDRAG`.
        unsafe {
            super::ignore(SendMessageW(
                hwnd,
                WM_MOUSEMOVE,
                MK_LBUTTON as usize,
                pt(50 + dx, 20),
            ));
        }
        assert!(win.window_state_lock().dragging);
        assert_eq!(win.window_state_lock().pending_drag, None);
        assert_eq!(take_nc_down(), Some(HTCAPTION as usize));
        win.window_state_lock().dragging = false;

        // Cancel, deactivation, and non-modal resize discard pending drag before button release.
        for (cancel_msg, wp, lparam) in [
            (WM_CANCELMODE, 0usize, 0isize),
            (WM_KILLFOCUS, 0, 0),
            (WM_NCACTIVATE, 0, 0),
            (WM_SIZE, SIZE_RESTORED as usize, pt(240, 100)),
        ] {
            // SAFETY: synthetic press on a live test window owned by this thread.
            unsafe {
                super::ignore(SendMessageW(
                    hwnd,
                    WM_LBUTTONDOWN,
                    MK_LBUTTON as usize,
                    pt(50, 20),
                ));
            }
            win.drag_window().unwrap();
            assert!(win.window_state_lock().pending_drag.is_some());
            // SAFETY: synthetic cancellation/blur/resize message on a live test window.
            unsafe {
                super::ignore(SendMessageW(hwnd, cancel_msg, wp, lparam));
            }
            assert_eq!(
                win.window_state_lock().pending_drag,
                None,
                "msg={cancel_msg}"
            );
            assert!(!win.window_state_lock().dragging, "msg={cancel_msg}");
            assert_eq!(take_nc_down(), None, "msg={cancel_msg}");
            // SAFETY: clean up held-button tracking after verifying cancellation directly.
            unsafe {
                super::ignore(SendMessageW(hwnd, WM_LBUTTONUP, 0, pt(50, 20)));
            }
        }
    }

    // Resize drags bypass the caption deadband and dispatch immediately.
    // SAFETY: synthetic press on a live test window.
    unsafe {
        super::ignore(SendMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            MK_LBUTTON as usize,
            pt(50, 20),
        ));
    }
    win.drag_resize_window(ResizeDirection::East).unwrap();
    assert!(win.window_state_lock().dragging);
    assert_eq!(win.window_state_lock().pending_drag, None);
    assert_eq!(take_nc_down(), Some(HTRIGHT as usize));
    win.window_state_lock().dragging = false;
    // SAFETY: synthetic release on a live test window.
    unsafe {
        super::ignore(SendMessageW(hwnd, WM_LBUTTONUP, 0, pt(50, 20)));
    }
}

#[test]
fn live_win32_fullscreen_ignores_drag_and_clears_pending_drag() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(
        WindowAttributes::default()
            .with_visible(false)
            .with_active(false)
            .with_inner_size(LogicalSize::new(200.0, 80.0)),
    );
    let hwnd = win.hwnd();
    let take_nc_down = || {
        let mut msg = MSG::default();
        // SAFETY: drains any queued `WM_NCLBUTTONDOWN` so the test never enters a modal drag loop.
        (unsafe {
            PeekMessageW(&mut msg, hwnd, WM_NCLBUTTONDOWN, WM_NCLBUTTONDOWN, PM_REMOVE)
        } != 0)
            .then_some(msg.wParam)
    };

    // Entering borderless fullscreen clears any armed deferred caption drag.
    win.window_state_lock().pending_drag =
        Some(PendingOsDrag { origin: (50, 20), threshold: (4, 4) });
    win.set_fullscreen(Some(Fullscreen::Borderless(None)));
    assert_eq!(win.window_state_lock().pending_drag, None);

    // Move and resize drags return `Ignored` without posting `WM_NCLBUTTONDOWN`.
    assert!(matches!(win.drag_window(), Err(crate::event_loop::ExternalError::Ignored)));
    assert!(matches!(
        win.drag_resize_window(ResizeDirection::East),
        Err(crate::event_loop::ExternalError::Ignored),
    ));
    assert_eq!(win.window_state_lock().pending_drag, None);
    assert!(!win.window_state_lock().dragging);
    assert_eq!(take_nc_down(), None);

    // Leaving fullscreen allows OS drags again.
    win.set_fullscreen(None);
    assert!(win.drag_resize_window(ResizeDirection::East).is_ok());
    assert_eq!(take_nc_down(), Some(HTRIGHT as usize));
    win.window_state_lock().dragging = false;
}

#[test]
fn external_hide_syncs_visibility_and_allows_set_visible_restore() {
    const SW_OTHERZOOM: isize = 2;

    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(
        WindowAttributes::default().with_inner_size(LogicalSize::new(64.0, 64.0)),
    );
    let hwnd = win.hwnd();
    cloak_window(hwnd);

    let assert_vis = |expected: bool, label: &str| {
        assert_eq!(win.is_visible(), Some(expected), "{label}: is_visible");
        // SAFETY: lock-free Win32 visibility query on a live test HWND.
        assert_eq!(unsafe { IsWindowVisible(hwnd) } != 0, expected, "{label}: IsWindowVisible");
        let st = win.window_state_lock();
        assert_eq!(st.window_flags().contains(WindowFlags::VISIBLE), expected, "{label}: VISIBLE flag");
        assert_eq!(st.atomics.visible(), expected, "{label}: atomics.visible");
    };

    // 1. Initial cloaked show syncs native visibility, cached flag, and atomics.
    win.set_visible(true);
    lp.pump_messages();
    assert_vis(true, "initial show");

    // 2. Direct `ShowWindow(SW_HIDE)` clears cached visibility and atomics.
    // SAFETY: hides the cloaked live test HWND directly.
    super::ignore(unsafe { ShowWindow(hwnd, SW_HIDE) });
    lp.pump_messages();
    assert_vis(false, "external ShowWindow(SW_HIDE)");

    // 3. `set_visible(true)` restores visibility instead of treating cached state as a no-op.
    win.set_visible(true);
    lp.pump_messages();
    assert_vis(true, "restore after ShowWindow(SW_HIDE)");

    // 4. Direct `SetWindowPos(..., SWP_HIDEWINDOW)` hides and `set_visible(true)` restores.
    // SAFETY: hides the cloaked live test HWND without moving, sizing, or activating.
    super::ignore(unsafe {
        SetWindowPos(
            hwnd,
            ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    });
    lp.pump_messages();
    assert_vis(false, "external SWP_HIDEWINDOW");
    win.set_visible(true);
    lp.pump_messages();
    assert_vis(true, "restore after SWP_HIDEWINDOW");

    // 5. Non-zero `WM_SHOWWINDOW` reason (`SW_OTHERZOOM`) does not clobber cached visibility.
    // SAFETY: dispatches synthetic `WM_SHOWWINDOW` notification to the live test HWND.
    super::ignore(unsafe { SendMessageW(hwnd, WM_SHOWWINDOW, 0, SW_OTHERZOOM) });
    lp.pump_messages();
    assert_vis(true, "SW_OTHERZOOM ignored");

    // 6. Minimized then externally hidden stays minimized/hidden and `set_visible(true)` restores visibility.
    // SAFETY: minimizes then hides the cloaked live test HWND.
    unsafe {
        super::ignore(ShowWindow(hwnd, SW_MINIMIZE));
        super::ignore(ShowWindow(hwnd, SW_HIDE));
    }
    lp.pump_messages();
    assert_eq!(win.is_minimized(), Some(true), "minimized before external hide");
    assert_vis(false, "minimized then SW_HIDE");
    win.set_visible(true);
    lp.pump_messages();
    assert_vis(true, "restore visibility after minimize + SW_HIDE");

    // SAFETY: hides the cloaked test window before teardown.
    super::ignore(unsafe { ShowWindow(hwnd, SW_HIDE) });
}

#[test]
fn wm_windowposchanged_and_create_guard_null_lparam() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(
        WindowAttributes::default().with_inner_size(LogicalSize::new(64.0, 64.0)),
    );
    let hwnd = win.hwnd();
    cloak_window(hwnd);
    win.set_visible(true);
    lp.pump_messages();
    assert_eq!(win.is_visible(), Some(true));

    let moved = RefCell::new(Vec::<PhysicalPosition<i32>>::new());
    let _guard = HandlerGuard(&lp.active.runner_shared);
    // SAFETY: `_guard` clears the handler before `moved` drops.
    unsafe {
        lp.active.runner_shared.set_event_handler(|event| {
            if let InternalEvent::WindowEvent { event: WindowEvent::Moved(pos), .. } = event {
                moved.borrow_mut().push(pos);
            }
        });
    }

    // Synthetic null `lparam` on `WM_WINDOWPOSCHANGED` must return `0` without dereferencing null,
    // emitting `Moved`, or disturbing visibility.
    // SAFETY: dispatches synthetic `WM_WINDOWPOSCHANGED` with `lparam == 0` on a live test HWND.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_WINDOWPOSCHANGED, 0, 0) }, 0);
    assert!(moved.borrow().is_empty());
    assert_eq!(win.is_visible(), Some(true));

    // Synthetic null `lparam` on `WM_CREATE` must abort cleanly with `-1` instead of reading null.
    // SAFETY: dispatches synthetic `WM_CREATE` with `lparam == 0` on a live test HWND.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_CREATE, 0, 0) }, -1);

    // Valid non-null `WINDOWPOS` continues to emit `WindowEvent::Moved`.
    let wp = WINDOWPOS {
        hwnd,
        x: 123,
        y: 456,
        flags: SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        ..Default::default()
    };
    let wp_lparam = (&raw const wp).expose_provenance() as isize;
    // SAFETY: `wp` stays live on this stack across the synchronous `SendMessageW`.
    super::ignore(unsafe { SendMessageW(hwnd, WM_WINDOWPOSCHANGED, 0, wp_lparam) });
    assert_eq!(*moved.borrow(), vec![PhysicalPosition::new(123, 456)]);

    // SAFETY: hides the cloaked test window before teardown.
    super::ignore(unsafe { ShowWindow(hwnd, SW_HIDE) });
}
