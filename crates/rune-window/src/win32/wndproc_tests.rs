//! Live Win32 `RuneWndProc` and pointer/sub-pixel regression tests for paint deferral,
//! `WM_SYSCOMMAND`/`WM_SIZE` state sync, negative-coordinate math, and pointer cancellation.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem;
use std::rc::Rc;
use std::sync::Arc;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetUpdateRect, InvalidateRect, SC_SCREENSAVE};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::Pointer::{
    POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_FLAGS, POINTER_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, MSG, PM_NOREMOVE, PM_REMOVE, PeekMessageW, SC_MAXIMIZE,
    SC_MINIMIZE, SC_RESTORE, SIZE_MAXHIDE, SIZE_MAXIMIZED, SIZE_MAXSHOW, SIZE_MINIMIZED,
    SIZE_RESTORED, SW_HIDE, SW_SHOWNOACTIVATE, SendMessageW, ShowWindow, TranslateMessage,
    WM_PAINT, WM_POINTERCAPTURECHANGED, WM_POINTERUPDATE, WM_SIZE, WM_SYSCOMMAND,
};
use windows::core::BOOL;

use crate::backend::PlatformWindow;
use crate::dpi::{LogicalSize, PhysicalPosition};
use crate::event::{Touch, TouchPhase, WindowEvent};
use crate::window::{Fullscreen, WindowAttributes};

use super::event_loop::{
    EventLoopRunner, InternalEvent, Win32ActiveLoop, close_exec_queue, create_event_target_window,
    insert_event_target_window_data, new_exec_queue,
};
use super::pointer::{
    classify_pointer_phase, pointer_frame_handles_originating, split_screen_subpixel,
};
use super::state::WindowFlags;
use super::window::Win32Window;

struct WndProcTestLoop {
    active: Win32ActiveLoop,
    hwnds: Vec<HWND>,
}

impl WndProcTestLoop {
    fn new() -> Self {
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

    fn create_window(&mut self, attrs: WindowAttributes) -> Win32Window {
        let win = Win32Window::new(&self.active, attrs.with_visible(false).with_active(false))
            .expect("live Win32 test window creation failed");
        self.hwnds.push(win.hwnd());
        win
    }

    fn pump_messages(&self) {
        let mut msg = MSG::default();
        // SAFETY: drains all currently queued messages on this test thread without blocking.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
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

struct HandlerGuard<'a>(&'a EventLoopRunner);
impl Drop for HandlerGuard<'_> {
    fn drop(&mut self) { self.0.clear_event_handler(); }
}

fn cloak_window(hwnd: HWND) {
    let cloak = BOOL(1);
    // SAFETY: cloaks `hwnd` so test windows stay hidden even when `WS_VISIBLE` is set.
    super::ignore(unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const cloak).cast::<c_void>(),
            mem::size_of::<BOOL>() as u32,
        )
    });
}

fn has_pending_paint(hwnd: HWND) -> bool {
    let mut msg = MSG::default();
    // SAFETY: peeks without removing to check whether `WM_PAINT` is pending for `hwnd`.
    unsafe { PeekMessageW(&mut msg, Some(hwnd), WM_PAINT, WM_PAINT, PM_NOREMOVE) }.as_bool()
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
                unsafe {
                    super::ignore(InvalidateRect(Some(hwnd), None, false));
                    assert!(GetUpdateRect(hwnd, None, false).as_bool());
                    super::ignore(SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0))));
                    assert!(
                        !GetUpdateRect(hwnd, None, false).as_bool(),
                        "buffered WM_PAINT must validate the update region via DefWindowProcW"
                    );
                }
                assert!(
                    !has_pending_paint(hwnd),
                    "buffered WM_PAINT must NOT re-arm RDW_INTERNALPAINT before handler exits"
                );
                assert!(win.window_state_lock().redraw_requested);
                assert_eq!(redraws.get(), 0);
                // Second `WM_PAINT` while still buffering deduplicates cleanly without re-arming.
                // SAFETY: dispatches second synchronous `WM_PAINT` while still inside handler.
                super::ignore(unsafe {
                    SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)))
                });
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
    assert!(
        has_pending_paint(hwnd),
        "dispatch_buffered_events must arm RDW_INTERNALPAINT once handler exits"
    );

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
            Some(WPARAM((SC_MINIMIZE | 0x0002) as usize)),
            Some(LPARAM(0)),
        ));
        assert!(win.window_state_lock().window_flags().contains(WindowFlags::MINIMIZED));

        super::ignore(SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            Some(WPARAM((SC_RESTORE | 0x0002) as usize)),
            Some(LPARAM(0)),
        ));
        assert!(!win.window_state_lock().window_flags().contains(WindowFlags::MINIMIZED));

        super::ignore(SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            Some(WPARAM((SC_MINIMIZE | 0x0004) as usize)),
            Some(LPARAM(0)),
        ));
        assert!(win.window_state_lock().window_flags().contains(WindowFlags::MINIMIZED));

        super::ignore(SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            Some(WPARAM((SC_MAXIMIZE | 0x0002) as usize)),
            Some(LPARAM(0)),
        ));
        assert!(!win.window_state_lock().window_flags().contains(WindowFlags::MINIMIZED));

        win.window_state_lock().fullscreen = Some(Fullscreen::Borderless(None));
        let ss = SendMessageW(
            hwnd,
            WM_SYSCOMMAND,
            Some(WPARAM((SC_SCREENSAVE | 0x0002) as usize)),
            Some(LPARAM(0)),
        );
        assert_eq!(ss, LRESULT(0));
        win.window_state_lock().fullscreen = None;
        super::ignore(ShowWindow(hwnd, SW_HIDE));
    }

    win.window_state_lock().set_window_flags_in_place(|f| {
        f.remove(WindowFlags::MARKER_RETAIN_STATE_ON_SIZE | WindowFlags::MAXIMIZED | WindowFlags::MINIMIZED);
    });

    let send_size = |kind: u32| {
        let lp_dims = LPARAM(((240usize << 16) | 320usize) as isize);
        // SAFETY: sends synthetic `WM_SIZE` to verify `WindowFlags` sync on the live HWND.
        super::ignore(unsafe { SendMessageW(hwnd, WM_SIZE, Some(WPARAM(kind as usize)), Some(lp_dims)) });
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
    assert_eq!(classify_pointer_phase(POINTER_FLAGS(0)), None);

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
        SendMessageW(win.hwnd(), WM_POINTERCAPTURECHANGED, Some(WPARAM(77)), Some(LPARAM(0)))
    };
    assert_eq!(res1, LRESULT(0));

    win.window_state_lock().mouse.last_position = None;
    // SAFETY: dispatches second `WM_POINTERCAPTURECHANGED` with no cached cursor position.
    let res2 = unsafe {
        SendMessageW(win.hwnd(), WM_POINTERCAPTURECHANGED, Some(WPARAM(88)), Some(LPARAM(0)))
    };
    assert_eq!(res2, LRESULT(0));

    // Unhandled/hovering `WM_POINTERUPDATE` forwards through `DefWindowProcW` without touch events.
    // SAFETY: dispatches synthetic `WM_POINTERUPDATE` with no active pointer history.
    super::ignore(unsafe {
        SendMessageW(win.hwnd(), WM_POINTERUPDATE, Some(WPARAM(99)), Some(LPARAM(0)))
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
