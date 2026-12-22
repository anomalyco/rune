//! Regression tests for Win32 pointer-initiated OS drag promotion and `DefWindowProcW` forwarding.

use std::cell::{Cell, RefCell};

use rune_win32::Win32::Foundation::{HWND, LPARAM, POINTS};
use rune_win32::Win32::System::SystemServices::MK_LBUTTON;
use rune_win32::Win32::UI::Input::Pointer::{POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_INFO};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, HTRIGHT, MSG, PM_REMOVE, PT_PEN, PeekMessageW, SendMessageW, WM_ENTERSIZEMOVE,
    WM_EXITSIZEMOVE, WM_MOUSEMOVE, WM_NCLBUTTONDOWN, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN,
    WM_POINTERUP, WM_POINTERUPDATE,
};

use crate::backend::WindowBackend;
use crate::dpi::{LogicalSize, PhysicalPosition};
use crate::event::{ElementState, MouseButton, TouchPhase, WindowEvent};
use crate::platform::windows::Win32PointerSample;
use crate::win32::event_loop::InternalEvent;
use crate::win32::hooks::{ButtonDownKind, with_live_window};
use crate::win32::os_drag::{begin_os_drag, system_drag_threshold};
use crate::win32::state::{PendingOsDrag, WindowFlags, WindowState};
use crate::win32::window::pack_points;
use crate::win32::wndproc::ProcResult;
use crate::win32::wndproc_tests::{HandlerGuard, WndProcTestLoop};
use crate::win32::hwnd_to_window_id;
use crate::window::{ResizeDirection, Theme, WindowAttributes};

use super::{
    MI_WP_SIGNATURE, PointerFrame, cache_pointer_source, dispatch_pointer_sample_batch,
    emit_button_down_with_extra, handle_pointer_message, is_promoted_pointer_extra_info,
    take_cached_pointer_source,
};

fn take_nc_down(hwnd: HWND) -> Option<usize> {
    let mut msg = MSG::default();
    // SAFETY: removes any queued `WM_NCLBUTTONDOWN` so tests never enter a modal move/size loop.
    (unsafe { PeekMessageW(&mut msg, hwnd, WM_NCLBUTTONDOWN, WM_NCLBUTTONDOWN, PM_REMOVE) } != 0)
        .then_some(msg.wParam)
}

fn pen_down_info(pointer_id: u32) -> POINTER_INFO {
    POINTER_INFO {
        pointerType: PT_PEN,
        pointerId: pointer_id,
        pointerFlags: POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT,
        ..Default::default()
    }
}

#[test]
fn promoted_extra_info_and_begin_os_drag_state_transitions() {
    assert!(is_promoted_pointer_extra_info(MI_WP_SIGNATURE as usize));
    assert!(is_promoted_pointer_extra_info((MI_WP_SIGNATURE | 0x0000_0007) as usize));
    assert!(is_promoted_pointer_extra_info((MI_WP_SIGNATURE | 0x0000_0080) as usize));
    assert!(!is_promoted_pointer_extra_info(0));
    assert!(!is_promoted_pointer_extra_info(0xFF51_5800));
    assert!(!is_promoted_pointer_extra_info(0x1234_5678));

    let mut state = WindowState::new(&WindowAttributes::default(), 1.0, Theme::Light, None);
    state.active_pointer_down = Some((12, (100, 20)));
    assert!(!begin_os_drag(&mut state, true, false, (4, 4)));
    assert_eq!(state.promoted_drag_pointer, Some(12));
    assert_eq!(state.pending_drag, Some(PendingOsDrag { origin: (100, 20), threshold: (4, 4) }));
    assert!(!state.dragging);

    // Zero threshold starts immediately while still tagging `promoted_drag_pointer`.
    state.pending_drag = None;
    state.promoted_drag_pointer = None;
    state.active_pointer_down = Some((13, (40, 10)));
    assert!(begin_os_drag(&mut state, true, false, (0, 4)));
    assert_eq!(state.promoted_drag_pointer, Some(13));
    assert_eq!(state.pending_drag, None);
    assert!(state.dragging);

    // A second pointer while an OS drag is already active must not overwrite `promoted_drag_pointer`.
    state.active_pointer_down = Some((99, (10, 10)));
    assert!(!begin_os_drag(&mut state, true, false, (4, 4)));
    assert_eq!(state.promoted_drag_pointer, Some(13));

    // Resize drags (`defer_caption = false`) start immediately and tag `promoted_drag_pointer`.
    state.dragging = false;
    state.promoted_drag_pointer = None;
    state.active_pointer_down = Some((14, (50, 25)));
    assert!(begin_os_drag(&mut state, false, false, (0, 0)));
    assert_eq!(state.promoted_drag_pointer, Some(14));
    assert!(state.dragging);
    assert_eq!(state.pending_drag, None);
}

#[test]
fn pen_pointer_down_drag_and_non_drag_skip_frame_and_cache_contract() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(WindowAttributes::default().with_inner_size(LogicalSize::new(200.0, 80.0)));
    let hwnd = win.hwnd();
    let window_id = hwnd_to_window_id(hwnd);
    let (cx, cy) = system_drag_threshold();

    // 1. Non-drag `WM_POINTERDOWN` stays handled, calls `skip_frame`, and leaves no drag promotion.
    let phases = RefCell::new(Vec::<TouchPhase>::new());
    let skipped = Cell::new(0u32);
    {
        let _guard = HandlerGuard(&lp.active.runner_shared);
        // SAFETY: `_guard` clears the handler before `phases` drops.
        unsafe {
            lp.active.runner_shared.set_event_handler(|ev| {
                if let InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } = ev {
                    phases.borrow_mut().push(t.phase);
                }
            });
        }
        let info = [pen_down_info(21)];
        let handled = with_live_window(hwnd as isize, |wd| {
            dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &info, pointers_per_frame: 1, pointer_id: 21, is_pointer_down: true },
                wd,
                |_| Some((PhysicalPosition::new(50.75, 20.25), None, Some(Win32PointerSample::Pen(None)))),
                |id| skipped.set(id),
            )
        })
        .expect("live window");
        assert!(handled);
    }
    assert_eq!(skipped.get(), 21);
    assert_eq!(*phases.borrow(), [TouchPhase::Started]);
    assert_eq!(win.window_state_lock().active_pointer_down, None);
    assert_eq!(win.window_state_lock().promoted_drag_pointer, None);
    assert_eq!(take_cached_pointer_source(21), Some(Win32PointerSample::Pen(None)));

    // 2. `WM_POINTERDOWN` calling `drag_window()` forwards to `DefWindowProcW`, skips `skip_frame`,
    //    clears cached pointer source, and does not synthesize `TouchPhase::Cancelled`.
    phases.borrow_mut().clear();
    skipped.set(0);
    {
        let _guard = HandlerGuard(&lp.active.runner_shared);
        // SAFETY: `_guard` clears the handler before locals drop.
        unsafe {
            lp.active.runner_shared.set_event_handler(|ev| {
                if let InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } = ev {
                    phases.borrow_mut().push(t.phase);
                    if t.phase == TouchPhase::Started {
                        win.drag_window().unwrap();
                    }
                }
            });
        }
        let info = [pen_down_info(22)];
        let handled = with_live_window(hwnd as isize, |wd| {
            dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &info, pointers_per_frame: 1, pointer_id: 22, is_pointer_down: true },
                wd,
                |_| Some((PhysicalPosition::new(50.9, 20.4), None, Some(Win32PointerSample::Pen(None)))),
                |id| skipped.set(id),
            )
        })
        .expect("live window");
        assert!(!handled, "claimed WM_POINTERDOWN must return false to forward to DefWindowProcW");
    }
    assert_eq!(skipped.get(), 0, "SkipPointerFrameMessages must not run for promoted drag");
    assert_eq!(*phases.borrow(), [TouchPhase::Started]);
    assert_eq!(take_cached_pointer_source(22), None);
    {
        let st = win.window_state_lock();
        assert_eq!(st.active_pointer_down, None);
        assert_eq!(st.promoted_drag_pointer, Some(22));
        if cx > 0 && cy > 0 {
            assert_eq!(st.pending_drag, Some(PendingOsDrag { origin: (50, 20), threshold: (cx, cy) }));
            assert!(!st.dragging);
        } else {
            assert!(st.dragging);
        }
    }
    let _ = take_nc_down(hwnd);

    // 3. Promoted `WM_LBUTTONDOWN` preserves `pending_drag`; non-promoted clears it.
    let pt = |x: i16, y: i16| pack_points(POINTS { x, y });
    {
        let mut st = win.window_state_lock();
        st.dragging = false;
        st.promoted_drag_pointer = Some(22);
        st.pending_drag = Some(PendingOsDrag { origin: (50, 20), threshold: (4, 4) });
        st.mouse.clear_capture_tracking();
    }
    // Pre-promotion hover `WM_MOUSEMOVE` without `MK_LBUTTON` must not cancel `pending_drag`.
    // SAFETY: synthetic mouse move on live window owned by this thread.
    super::super::ignore(unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, 0, pt(50, 20)) });
    assert_eq!(win.window_state_lock().pending_drag, Some(PendingOsDrag { origin: (50, 20), threshold: (4, 4) }));

    with_live_window(hwnd as isize, |wd| {
        // SAFETY: `hwnd` is a live window on this UI thread.
        unsafe {
            emit_button_down_with_extra(
                hwnd,
                pt(50, 20),
                wd,
                MouseButton::Left,
                ButtonDownKind::Left,
                MI_WP_SIGNATURE as LPARAM,
            );
        }
    })
    .expect("live window");
    assert_eq!(win.window_state_lock().pending_drag, Some(PendingOsDrag { origin: (50, 20), threshold: (4, 4) }));

    // Crossing the threshold on promoted `WM_MOUSEMOVE(MK_LBUTTON)` posts `WM_NCLBUTTONDOWN(HTCAPTION)`.
    // SAFETY: synthetic move crossing threshold on live window.
    super::super::ignore(unsafe { SendMessageW(hwnd, WM_MOUSEMOVE, MK_LBUTTON as usize, pt(54, 20)) });
    assert!(win.window_state_lock().dragging);
    assert_eq!(win.window_state_lock().pending_drag, None);
    assert_eq!(take_nc_down(hwnd), Some(HTCAPTION as usize));

    // Real mouse `WM_LBUTTONDOWN` (extra == 0) still clears `pending_drag`.
    {
        let mut st = win.window_state_lock();
        st.dragging = false;
        st.promoted_drag_pointer = Some(22);
        st.pending_drag = Some(PendingOsDrag { origin: (50, 20), threshold: (4, 4) });
    }
    with_live_window(hwnd as isize, |wd| {
        // SAFETY: `hwnd` is a live window on this UI thread.
        unsafe {
            emit_button_down_with_extra(hwnd, pt(50, 20), wd, MouseButton::Left, ButtonDownKind::Left, 0);
        }
    })
    .expect("live window");
    assert_eq!(win.window_state_lock().pending_drag, None);
    win.window_state_lock().mouse.clear_capture_tracking();
}

#[test]
fn resize_drag_skips_promoted_lbuttondown_and_pointer_messages_forward_cleanly() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(WindowAttributes::default().with_inner_size(LogicalSize::new(200.0, 80.0)));
    let hwnd = win.hwnd();
    let window_id = hwnd_to_window_id(hwnd);

    let mouse_events = RefCell::new(Vec::<(ElementState, MouseButton)>::new());
    let touch_events = RefCell::new(Vec::<(u64, TouchPhase)>::new());
    {
        let _guard = HandlerGuard(&lp.active.runner_shared);
        // SAFETY: `_guard` clears the handler before locals drop.
        unsafe {
            lp.active.runner_shared.set_event_handler(|ev| match ev {
                InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } => {
                    touch_events.borrow_mut().push((t.id, t.phase));
                    if t.id == 30 && t.phase == TouchPhase::Started {
                        win.drag_resize_window(ResizeDirection::East).unwrap();
                    }
                }
                InternalEvent::WindowEvent { event: WindowEvent::MouseInput { state, button, .. }, .. } => {
                    mouse_events.borrow_mut().push((state, button));
                }
                _ => {}
            });
        }

        let info = [pen_down_info(30)];
        let skipped = Cell::new(false);
        let handled = with_live_window(hwnd as isize, |wd| {
            let h = dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &info, pointers_per_frame: 1, pointer_id: 30, is_pointer_down: true },
                wd,
                |_| Some((PhysicalPosition::new(199.0, 40.0), None, Some(Win32PointerSample::Pen(None)))),
                |_| skipped.set(true),
            );
            // Promoted `WM_LBUTTONDOWN` while `dragging == true` must return early.
            // SAFETY: `hwnd` is a live window on this UI thread.
            unsafe {
                emit_button_down_with_extra(
                    hwnd,
                    pack_points(POINTS { x: 199, y: 40 }),
                    wd,
                    MouseButton::Left,
                    ButtonDownKind::Left,
                    (MI_WP_SIGNATURE | 0x01) as LPARAM,
                );
            }
            h
        })
        .expect("live window");
        assert!(!handled);
        assert!(!skipped.get());
    }
    assert_eq!(take_nc_down(hwnd), Some(HTRIGHT as usize));
    assert!(mouse_events.borrow().is_empty(), "promoted WM_LBUTTONDOWN must not emit MouseInput");
    {
        let st = win.window_state_lock();
        assert!(st.dragging);
        assert_eq!(st.promoted_drag_pointer, Some(30));
        assert_eq!(st.mouse.capture_count, 0);
        assert_eq!(st.mouse.pressed_buttons, 0);
    }

    // `WM_ENTERSIZEMOVE` / `WM_EXITSIZEMOVE` preserve `promoted_drag_pointer` until `WM_POINTERUP`.
    // SAFETY: synthetic size-move lifecycle notifications on live test window.
    unsafe {
        super::super::ignore(SendMessageW(hwnd, WM_ENTERSIZEMOVE, 0, 0));
        assert_eq!(win.window_state_lock().promoted_drag_pointer, Some(30));
        super::super::ignore(SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0));
        assert_eq!(win.window_state_lock().promoted_drag_pointer, Some(30));
    }

    touch_events.borrow_mut().clear();
    let _guard = HandlerGuard(&lp.active.runner_shared);
    // SAFETY: `_guard` clears the handler before `touch_events` drops.
    unsafe {
        lp.active.runner_shared.set_event_handler(|ev| {
            if let InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } = ev {
                touch_events.borrow_mut().push((t.id, t.phase));
            }
        });
    }

    // `WM_POINTERUPDATE` forwards while `promoted_drag_pointer` matches without dispatching touch.
    with_live_window(hwnd as isize, |wd| {
        // SAFETY: live window handle on this UI thread.
        let upd = unsafe { handle_pointer_message(hwnd, WM_POINTERUPDATE, 30, 0, wd) };
        assert!(matches!(upd, Some(ProcResult::DefWindowProc(30))));
    })
    .expect("live window");

    // Unrelated pointer up/capture-changed does not clear pointer 30.
    with_live_window(hwnd as isize, |wd| {
        // SAFETY: live window handle on this UI thread.
        let _ = unsafe { handle_pointer_message(hwnd, WM_POINTERCAPTURECHANGED, 31, 0, wd) };
    })
    .expect("live window");
    assert_eq!(win.window_state_lock().promoted_drag_pointer, Some(30));
    assert_eq!(*touch_events.borrow(), [(31, TouchPhase::Cancelled)]);
    touch_events.borrow_mut().clear();

    // Sub-threshold tap + `WM_POINTERUP` and `WM_POINTERCAPTURECHANGED` clear both fields and cache.
    for release_msg in [WM_POINTERUP, WM_POINTERCAPTURECHANGED] {
        cache_pointer_source(30, Win32PointerSample::Pen(None), TouchPhase::Started);
        {
            let mut st = win.window_state_lock();
            st.promoted_drag_pointer = Some(30);
            st.pending_drag = Some(PendingOsDrag { origin: (10, 10), threshold: (4, 4) });
            st.dragging = false;
        }
        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live window handle on this UI thread.
            let res = unsafe { handle_pointer_message(hwnd, release_msg, 30, 0, wd) };
            assert!(matches!(res, Some(ProcResult::DefWindowProc(30))));
        })
        .expect("live window");
        assert_eq!(win.window_state_lock().promoted_drag_pointer, None);
        assert_eq!(win.window_state_lock().pending_drag, None);
        assert_eq!(take_cached_pointer_source(30), None);
    }
    assert!(touch_events.borrow().is_empty());

    // `dragging` or `MARKER_IN_SIZE_MOVE` alone forwards non-down pointer messages to `DefWindowProc`.
    for (dragging, in_size_move) in [(true, false), (false, true)] {
        cache_pointer_source(77, Win32PointerSample::Touch(None), TouchPhase::Started);
        {
            let mut st = win.window_state_lock();
            st.dragging = dragging;
            st.promoted_drag_pointer = None;
            st.set_window_flags_in_place(|f| f.set(WindowFlags::MARKER_IN_SIZE_MOVE, in_size_move));
        }
        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live window handle on this UI thread.
            let upd = unsafe { handle_pointer_message(hwnd, WM_POINTERUPDATE, 77, 0, wd) };
            // SAFETY: live window handle on this UI thread.
            let cap = unsafe { handle_pointer_message(hwnd, WM_POINTERCAPTURECHANGED, 77, 0, wd) };
            assert!(matches!(upd, Some(ProcResult::DefWindowProc(77))));
            assert!(matches!(cap, Some(ProcResult::DefWindowProc(77))));
        })
        .expect("live window");
        assert_eq!(take_cached_pointer_source(77), None);
    }
    assert!(touch_events.borrow().is_empty());

    // Stale `promoted_drag_pointer` with a reused `pointerId` on fresh `WM_POINTERDOWN` is cleared.
    {
        let mut st = win.window_state_lock();
        st.dragging = false;
        st.set_window_flags_in_place(|f| f.remove(WindowFlags::MARKER_IN_SIZE_MOVE));
        st.promoted_drag_pointer = Some(55);
        st.pending_drag = Some(PendingOsDrag { origin: (5, 5), threshold: (4, 4) });
    }
    with_live_window(hwnd as isize, |wd| {
        // SAFETY: live window handle on this UI thread; no live pointer history exists for ID 55.
        let _ = unsafe { handle_pointer_message(hwnd, WM_POINTERDOWN, 55, 0, wd) };
    })
    .expect("live window");
    assert_eq!(win.window_state_lock().promoted_drag_pointer, None);
    assert_eq!(win.window_state_lock().pending_drag, None);

    // `WM_DESTROY` clears `promoted_drag_pointer` and `active_pointer_down`.
    {
        let mut st = win.window_state_lock();
        st.promoted_drag_pointer = Some(66);
        st.active_pointer_down = Some((66, (1, 2)));
    }
    drop(_guard);
    drop(lp);
    assert_eq!(win.window_state_lock().promoted_drag_pointer, None);
    assert_eq!(win.window_state_lock().active_pointer_down, None);
}
