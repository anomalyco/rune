//! Regression tests for Win32 pointer-initiated OS drag promotion and `DefWindowProcW` forwarding.

use std::cell::{Cell, RefCell};

use rune_win32::Win32::Foundation::{HWND, LPARAM, POINTS};
use rune_win32::Win32::System::SystemServices::MK_LBUTTON;
use rune_win32::Win32::UI::Input::Pointer::{
    POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_INFO,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    HTCAPTION, HTRIGHT, MSG, PM_REMOVE, PT_PEN, PT_TOUCH, PeekMessageW, SendMessageW, WM_ENTERSIZEMOVE,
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
    should_forward_pointer_to_def_proc, take_cached_pointer_source,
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
                |_, _| Some((PhysicalPosition::new(50.75, 20.25), None, Some(Win32PointerSample::Pen(None)))),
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
                |_, _| Some((PhysicalPosition::new(50.9, 20.4), None, Some(Win32PointerSample::Pen(None)))),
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
                |_, _| Some((PhysicalPosition::new(199.0, 40.0), None, Some(Win32PointerSample::Pen(None)))),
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

#[test]
fn deferred_touch_drag_on_pointer_update_does_not_misclaim_and_balances_end() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(WindowAttributes::default().with_inner_size(LogicalSize::new(200.0, 80.0)));
    let hwnd = win.hwnd();
    let window_id = hwnd_to_window_id(hwnd);

    let touch_info = |id: u32, flags: u32| POINTER_INFO {
        pointerType: PT_TOUCH,
        pointerId: id,
        pointerFlags: flags,
        ..Default::default()
    };
    let resolve = |_: usize, _: &POINTER_INFO| {
        Some((PhysicalPosition::new(50.0, 20.0), None, Some(Win32PointerSample::Touch(None))))
    };

    let phases = RefCell::new(Vec::<(u64, TouchPhase)>::new());
    let skipped = Cell::new(0u32);
    let _guard = HandlerGuard(&lp.active.runner_shared);
    // SAFETY: `_guard` clears the handler before `phases` drops.
    unsafe {
        lp.active.runner_shared.set_event_handler(|ev| {
            if let InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } = ev {
                phases.borrow_mut().push((t.id, t.phase));
                if t.id == 41 && t.phase == TouchPhase::Moved {
                    win.drag_window().unwrap();
                }
            }
        });
    }

    // 1. `WM_POINTERDOWN` defers behind `TOUCH_SLOP` without calling `drag_window()`.
    let down = [touch_info(41, POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT)];
    let handled = with_live_window(hwnd as isize, |wd| {
        dispatch_pointer_sample_batch(
            window_id,
            PointerFrame { infos: &down, pointers_per_frame: 1, pointer_id: 41, is_pointer_down: true },
            wd,
            resolve,
            |id| skipped.set(id),
        )
    })
    .expect("live window");
    assert!(handled);
    assert_eq!(skipped.get(), 41);
    assert_eq!(win.window_state_lock().promoted_drag_pointer, None);
    assert!(win.window_state_lock().active_rune_pointers.contains(&41));

    // 2. Later `WM_POINTERUPDATE` calls `drag_window()` — must NOT misclaim `promoted_drag_pointer`.
    skipped.set(0);
    let upd = [touch_info(41, POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT)];
    let handled = with_live_window(hwnd as isize, |wd| {
        dispatch_pointer_sample_batch(
            window_id,
            PointerFrame { infos: &upd, pointers_per_frame: 1, pointer_id: 41, is_pointer_down: false },
            wd,
            resolve,
            |id| skipped.set(id),
        )
    })
    .expect("live window");
    assert!(handled);
    assert_eq!(skipped.get(), 41);
    assert_eq!(win.window_state_lock().promoted_drag_pointer, None);
    assert!(win.window_state_lock().dragging);
    assert_eq!(take_nc_down(hwnd), Some(HTCAPTION as usize));

    // 3. Subsequent `WM_POINTERUP` still routes to Rune (`Ended`) instead of forwarding blindly.
    assert!(!should_forward_pointer_to_def_proc(&mut win.window_state_lock(), WM_POINTERUP, 41));
    skipped.set(0);
    let up = [touch_info(41, POINTER_FLAG_UP)];
    let handled = with_live_window(hwnd as isize, |wd| {
        dispatch_pointer_sample_batch(
            window_id,
            PointerFrame { infos: &up, pointers_per_frame: 1, pointer_id: 41, is_pointer_down: false },
            wd,
            resolve,
            |id| skipped.set(id),
        )
    })
    .expect("live window");
    assert!(handled);
    assert_eq!(skipped.get(), 41);
    assert!(!win.window_state_lock().active_rune_pointers.contains(&41));
    assert_eq!(
        *phases.borrow(),
        [(41, TouchPhase::Started), (41, TouchPhase::Moved), (41, TouchPhase::Ended)]
    );
}

#[test]
fn mid_drag_second_finger_and_preexisting_finger_stay_balanced() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(WindowAttributes::default().with_inner_size(LogicalSize::new(200.0, 80.0)));
    let hwnd = win.hwnd();
    let window_id = hwnd_to_window_id(hwnd);

    let touch_info = |id: u32, flags: u32| POINTER_INFO {
        pointerType: PT_TOUCH,
        pointerId: id,
        pointerFlags: flags,
        ..Default::default()
    };
    let resolve = |_: usize, info: &POINTER_INFO| {
        let sample = if info.pointerType == PT_PEN {
            Win32PointerSample::Pen(None)
        } else {
            Win32PointerSample::Touch(None)
        };
        Some((PhysicalPosition::new(40.0, 20.0), None, Some(sample)))
    };

    let events = RefCell::new(Vec::<(u64, TouchPhase)>::new());
    let skipped = Cell::new(0u32);
    {
        let _guard = HandlerGuard(&lp.active.runner_shared);
        // SAFETY: `_guard` clears the handler before `events` drops.
        unsafe {
            lp.active.runner_shared.set_event_handler(|ev| {
                if let InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } = ev {
                    events.borrow_mut().push((t.id, t.phase));
                    if matches!(t.id, 52 | 63) && t.phase == TouchPhase::Started {
                        win.drag_resize_window(ResizeDirection::East).unwrap();
                    }
                }
            });
        }

        // Pre-existing fingers 51 and 55 start before the drag.
        for id in [51u32, 55] {
            let down = [touch_info(id, POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT)];
            with_live_window(hwnd as isize, |wd| {
                assert!(dispatch_pointer_sample_batch(
                    window_id,
                    PointerFrame { infos: &down, pointers_per_frame: 1, pointer_id: id, is_pointer_down: true },
                    wd,
                    resolve,
                    |_| {},
                ));
            })
            .expect("live window");
        }

        // Pen 52 claims the OS drag.
        let pen = [pen_down_info(52)];
        with_live_window(hwnd as isize, |wd| {
            assert!(!dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &pen, pointers_per_frame: 1, pointer_id: 52, is_pointer_down: true },
                wd,
                resolve,
                |id| skipped.set(id),
            ));
        })
        .expect("live window");
        assert_eq!(skipped.get(), 0);
        assert_eq!(take_nc_down(hwnd), Some(HTRIGHT as usize));
        assert_eq!(win.window_state_lock().promoted_drag_pointer, Some(52));
        assert!(!win.window_state_lock().active_rune_pointers.contains(&52));
        events.borrow_mut().clear();

        // Brand-new finger 53 touching down/moving/lifting mid-drag forwards directly to DefWindowProcW.
        for msg in [WM_POINTERDOWN, WM_POINTERUPDATE, WM_POINTERUP] {
            with_live_window(hwnd as isize, |wd| {
                // SAFETY: live test HWND on this UI thread.
                let res = unsafe { handle_pointer_message(hwnd, msg, 53, 0, wd) };
                assert!(matches!(res, Some(ProcResult::DefWindowProc(53))), "msg={msg}");
            })
            .expect("live window");
        }
        assert!(events.borrow().is_empty());
        assert!(!win.window_state_lock().active_rune_pointers.contains(&53));

        // Pre-existing finger 51's `WM_POINTERUP` still delivers `Ended` to Rune.
        assert!(!should_forward_pointer_to_def_proc(&mut win.window_state_lock(), WM_POINTERUP, 51));
        let up51 = [touch_info(51, POINTER_FLAG_UP)];
        with_live_window(hwnd as isize, |wd| {
            assert!(dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &up51, pointers_per_frame: 1, pointer_id: 51, is_pointer_down: false },
                wd,
                resolve,
                |id| skipped.set(id),
            ));
        })
        .expect("live window");
        assert_eq!(skipped.get(), 51);
        assert_eq!(*events.borrow(), [(51, TouchPhase::Ended)]);
        assert!(!win.window_state_lock().active_rune_pointers.contains(&51));
        events.borrow_mut().clear();

        // Pre-existing finger 55's `WM_POINTERCAPTURECHANGED` delivers `Cancelled` to Rune.
        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live test HWND on this UI thread.
            let res = unsafe { handle_pointer_message(hwnd, WM_POINTERCAPTURECHANGED, 55, 0, wd) };
            assert!(matches!(res, Some(ProcResult::Value(0))));
        })
        .expect("live window");
        assert_eq!(*events.borrow(), [(55, TouchPhase::Cancelled)]);
        assert!(!win.window_state_lock().active_rune_pointers.contains(&55));
        events.borrow_mut().clear();

        // Pen 52's `WM_POINTERUP` forwards to DefWindowProcW and clears `promoted_drag_pointer`.
        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live test HWND on this UI thread.
            let res = unsafe { handle_pointer_message(hwnd, WM_POINTERUP, 52, 0, wd) };
            assert!(matches!(res, Some(ProcResult::DefWindowProc(52))));
        })
        .expect("live window");
        assert_eq!(win.window_state_lock().promoted_drag_pointer, None);
        assert!(events.borrow().is_empty());

        // New finger 54 during a *pending* (pre-threshold) drag also forwards to DefWindowProcW.
        {
            let mut st = win.window_state_lock();
            st.dragging = false;
            st.promoted_drag_pointer = Some(60);
            st.pending_drag = Some(PendingOsDrag { origin: (10, 10), threshold: (4, 4) });
            st.active_rune_pointers.push(61);
        }
        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live test HWND on this UI thread.
            let res = unsafe { handle_pointer_message(hwnd, WM_POINTERDOWN, 54, 0, wd) };
            assert!(matches!(res, Some(ProcResult::DefWindowProc(54))));
        })
        .expect("live window");
        assert!(events.borrow().is_empty());

        // Shared multi-contact frame: promoted pen 60 and new finger 62 are skipped; active 61 ends.
        skipped.set(0);
        let shared = [
            POINTER_INFO {
                pointerType: PT_PEN,
                pointerId: 60,
                pointerFlags: POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT,
                ..Default::default()
            },
            touch_info(62, POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT),
            touch_info(61, POINTER_FLAG_UP),
        ];
        with_live_window(hwnd as isize, |wd| {
            assert!(dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &shared, pointers_per_frame: 3, pointer_id: 61, is_pointer_down: false },
                wd,
                resolve,
                |id| skipped.set(id),
            ));
        })
        .expect("live window");
        assert_eq!(skipped.get(), 0, "skip_frame must not suppress skipped peer records in shared frame");
        assert_eq!(*events.borrow(), [(61, TouchPhase::Ended)]);
        assert!(!win.window_state_lock().active_rune_pointers.contains(&61));
        assert!(!win.window_state_lock().active_rune_pointers.contains(&62));
        assert!(win.window_state_lock().forwarded_drag_pointers.contains(&62));
        assert_eq!(take_cached_pointer_source(62), None);
        events.borrow_mut().clear();

        // Same-frame promotion: pen 63 (visited first via `.rev()`) claims drag, so finger 64 is skipped.
        {
            let mut st = win.window_state_lock();
            st.promoted_drag_pointer = None;
            st.pending_drag = None;
            st.dragging = false;
        }
        skipped.set(0);
        let same_frame = [touch_info(64, POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT), pen_down_info(63)];
        with_live_window(hwnd as isize, |wd| {
            assert!(!dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &same_frame, pointers_per_frame: 2, pointer_id: 63, is_pointer_down: true },
                wd,
                resolve,
                |id| skipped.set(id),
            ));
        })
        .expect("live window");
        assert_eq!(skipped.get(), 0);
        assert_eq!(take_nc_down(hwnd), Some(HTRIGHT as usize));
        assert_eq!(*events.borrow(), [(63, TouchPhase::Started)]);
        assert!(!win.window_state_lock().active_rune_pointers.contains(&64));
        assert!(win.window_state_lock().forwarded_drag_pointers.contains(&64));
        assert_eq!(take_cached_pointer_source(64), None);
    }

    // `WM_DESTROY` clears `active_rune_pointers`.
    win.window_state_lock().active_rune_pointers.push(65);
    drop(lp);
    assert!(win.window_state_lock().active_rune_pointers.is_empty());
}

#[test]
fn pending_drag_preserves_original_owner_before_threshold() {
    let mut state = WindowState::new(&WindowAttributes::default(), 1.0, Theme::Light, None);
    state.active_pointer_down = Some((70, (100, 20)));
    assert!(!begin_os_drag(&mut state, true, false, (4, 4)));
    assert_eq!(state.promoted_drag_pointer, Some(70));
    assert_eq!(state.pending_drag, Some(PendingOsDrag { origin: (100, 20), threshold: (4, 4) }));

    // Competing pointer (caption or resize) before threshold crossing must not overwrite owner/origin.
    state.active_pointer_down = Some((71, (10, 5)));
    assert!(!begin_os_drag(&mut state, true, false, (4, 4)));
    assert!(!begin_os_drag(&mut state, false, false, (0, 0)));
    assert_eq!(state.promoted_drag_pointer, Some(70));
    assert_eq!(state.pending_drag, Some(PendingOsDrag { origin: (100, 20), threshold: (4, 4) }));
    assert!(!state.dragging);

    // Non-pointer request while promoted drag is pending must not hijack it either.
    state.active_pointer_down = None;
    assert!(!begin_os_drag(&mut state, true, false, (4, 4)));
    assert_eq!(state.promoted_drag_pointer, Some(70));
    assert_eq!(state.pending_drag, Some(PendingOsDrag { origin: (100, 20), threshold: (4, 4) }));

    // Promoted pointer awaiting `WM_POINTERUP` (`pending_drag == None`) is also preserved.
    state.pending_drag = None;
    state.active_pointer_down = Some((72, (30, 30)));
    assert!(!begin_os_drag(&mut state, true, false, (4, 4)));
    assert_eq!(state.promoted_drag_pointer, Some(70));

    // Existing mouse `pending_drag` is not overwritten by a competing pointer press.
    state.promoted_drag_pointer = None;
    state.pending_drag = Some(PendingOsDrag { origin: (15, 15), threshold: (4, 4) });
    state.active_pointer_down = Some((73, (80, 80)));
    assert!(!begin_os_drag(&mut state, true, false, (4, 4)));
    assert_eq!(state.promoted_drag_pointer, None);
    assert_eq!(state.pending_drag, Some(PendingOsDrag { origin: (15, 15), threshold: (4, 4) }));
}

#[test]
fn buffered_event_does_not_inherit_outer_active_pointer_down() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(WindowAttributes::default().with_inner_size(LogicalSize::new(200.0, 80.0)));
    let hwnd = win.hwnd();
    let window_id = hwnd_to_window_id(hwnd);
    let resolve = |_: usize, _: &POINTER_INFO| {
        Some((PhysicalPosition::new(30.0, 15.0), None, Some(Win32PointerSample::Pen(None))))
    };

    let buffered_saw_active = Cell::new(Some((999u32, (0, 0))));
    let skipped = Cell::new(0u32);
    {
        let _guard = HandlerGuard(&lp.active.runner_shared);
        // SAFETY: `_guard` clears the handler before locals drop.
        unsafe {
            lp.active.runner_shared.set_event_handler(|ev| match ev {
                InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } if t.id == 80 => {
                    assert_eq!(win.window_state_lock().active_pointer_down, Some((80, (30, 15))));
                    // Re-entrant `WM_POINTERDOWN(81)` buffers while outer callback holds the handler.
                    let inner = [pen_down_info(81)];
                    with_live_window(hwnd as isize, |wd| {
                        let _ = dispatch_pointer_sample_batch(
                            window_id,
                            PointerFrame { infos: &inner, pointers_per_frame: 1, pointer_id: 81, is_pointer_down: true },
                            wd,
                            resolve,
                            |_| {},
                        );
                    });
                }
                InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } if t.id == 81 => {
                    buffered_saw_active.set(win.window_state_lock().active_pointer_down);
                    win.drag_window().unwrap();
                }
                _ => {}
            });
        }
        let outer = [pen_down_info(80)];
        let handled = with_live_window(hwnd as isize, |wd| {
            dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &outer, pointers_per_frame: 1, pointer_id: 80, is_pointer_down: true },
                wd,
                resolve,
                |id| skipped.set(id),
            )
        })
        .expect("live window");
        assert!(handled, "outer WM_POINTERDOWN(80) must not be promoted by buffered inner event");
    }
    assert_eq!(skipped.get(), 80);
    assert_eq!(buffered_saw_active.get(), None);
    assert_eq!(win.window_state_lock().active_pointer_down, None);
    assert_eq!(win.window_state_lock().promoted_drag_pointer, None);
    let _ = take_nc_down(hwnd);
    let _ = take_cached_pointer_source(80);
    let _ = take_cached_pointer_source(81);
}

#[test]
fn forwarded_mid_drag_finger_outliving_drag_stays_forwarded_until_release() {
    let mut lp = WndProcTestLoop::new();
    let win = lp.create_window(WindowAttributes::default().with_inner_size(LogicalSize::new(200.0, 80.0)));
    let hwnd = win.hwnd();
    let window_id = hwnd_to_window_id(hwnd);

    let touch_info = |id: u32, flags: u32| POINTER_INFO {
        pointerType: PT_TOUCH,
        pointerId: id,
        pointerFlags: flags,
        ..Default::default()
    };
    let resolve = |_: usize, info: &POINTER_INFO| {
        let sample = if info.pointerType == PT_PEN {
            Win32PointerSample::Pen(None)
        } else {
            Win32PointerSample::Touch(None)
        };
        Some((PhysicalPosition::new(40.0, 20.0), None, Some(sample)))
    };

    let events = RefCell::new(Vec::<(u64, TouchPhase)>::new());
    let skipped = Cell::new(0u32);
    {
        let _guard = HandlerGuard(&lp.active.runner_shared);
        // SAFETY: `_guard` clears the handler before `events` drops.
        unsafe {
            lp.active.runner_shared.set_event_handler(|ev| {
                if let InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } = ev {
                    events.borrow_mut().push((t.id, t.phase));
                    if t.id == 90 && t.phase == TouchPhase::Started {
                        win.drag_resize_window(ResizeDirection::East).unwrap();
                    }
                }
            });
        }

        // 1. Pen 90 starts an active drag; finger 91 touches down mid-drag.
        let pen = [pen_down_info(90)];
        with_live_window(hwnd as isize, |wd| {
            assert!(!dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &pen, pointers_per_frame: 1, pointer_id: 90, is_pointer_down: true },
                wd,
                resolve,
                |_| {},
            ));
        })
        .expect("live window");
        assert_eq!(take_nc_down(hwnd), Some(HTRIGHT as usize));
        events.borrow_mut().clear();

        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live test HWND on this UI thread.
            let res = unsafe { handle_pointer_message(hwnd, WM_POINTERDOWN, 91, 0, wd) };
            assert!(matches!(res, Some(ProcResult::DefWindowProc(91))));
        })
        .expect("live window");
        assert!(events.borrow().is_empty());
        assert_eq!(win.window_state_lock().forwarded_drag_pointers, [91]);
        assert!(!win.window_state_lock().active_rune_pointers.contains(&91));

        // 2. Pen 90 lifts and `WM_EXITSIZEMOVE` ends the drag while finger 91 stays down.
        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live test HWND on this UI thread.
            let res = unsafe { handle_pointer_message(hwnd, WM_POINTERUP, 90, 0, wd) };
            assert!(matches!(res, Some(ProcResult::DefWindowProc(90))));
        })
        .expect("live window");
        // SAFETY: synthetic size-move exit notification on live test HWND.
        super::super::ignore(unsafe { SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0) });
        assert!(!win.window_state_lock().dragging);
        assert_eq!(win.window_state_lock().promoted_drag_pointer, None);

        // 3. Finger 91 moving after drag ends still forwards and never enters Rune.
        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live test HWND on this UI thread.
            let res = unsafe { handle_pointer_message(hwnd, WM_POINTERUPDATE, 91, 0, wd) };
            assert!(matches!(res, Some(ProcResult::DefWindowProc(91))));
        })
        .expect("live window");
        assert!(events.borrow().is_empty());
        assert!(!win.window_state_lock().active_rune_pointers.contains(&91));
        assert_eq!(win.window_state_lock().forwarded_drag_pointers, [91]);

        // 4. Shared frame after drag ends skips finger 91 (without `skip_frame`) and keeps 91 queued.
        let shared = [
            touch_info(91, POINTER_FLAG_UPDATE | POINTER_FLAG_INCONTACT),
            touch_info(92, POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT),
        ];
        with_live_window(hwnd as isize, |wd| {
            assert!(dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &shared, pointers_per_frame: 2, pointer_id: 92, is_pointer_down: true },
                wd,
                resolve,
                |id| skipped.set(id),
            ));
        })
        .expect("live window");
        assert_eq!(skipped.get(), 0);
        assert_eq!(*events.borrow(), [(92, TouchPhase::Started)]);
        assert!(!win.window_state_lock().active_rune_pointers.contains(&91));
        assert_eq!(win.window_state_lock().forwarded_drag_pointers, [91]);
        events.borrow_mut().clear();

        // 5. Finger 91 lifting after drag ends forwards and clears `forwarded_drag_pointers`.
        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live test HWND on this UI thread.
            let res = unsafe { handle_pointer_message(hwnd, WM_POINTERUP, 91, 0, wd) };
            assert!(matches!(res, Some(ProcResult::DefWindowProc(91))));
        })
        .expect("live window");
        assert!(events.borrow().is_empty());
        assert!(!win.window_state_lock().active_rune_pointers.contains(&91));
        assert!(win.window_state_lock().forwarded_drag_pointers.is_empty());

        // 6. Fresh `WM_POINTERDOWN` reusing finger 91's ID works normally and enters Rune.
        assert!(!should_forward_pointer_to_def_proc(&mut win.window_state_lock(), WM_POINTERDOWN, 91));
        let down91 = [touch_info(91, POINTER_FLAG_DOWN | POINTER_FLAG_INCONTACT)];
        with_live_window(hwnd as isize, |wd| {
            assert!(dispatch_pointer_sample_batch(
                window_id,
                PointerFrame { infos: &down91, pointers_per_frame: 1, pointer_id: 91, is_pointer_down: true },
                wd,
                resolve,
                |id| skipped.set(id),
            ));
        })
        .expect("live window");
        assert_eq!(skipped.get(), 91);
        assert_eq!(*events.borrow(), [(91, TouchPhase::Started)]);
        assert!(win.window_state_lock().active_rune_pointers.contains(&91));

        // 7. `WM_POINTERCAPTURECHANGED` clears forwarded contact after drag ends, and reused-ID
        //    `WM_POINTERDOWN` clears any stale forwarded entry.
        win.window_state_lock().forwarded_drag_pointers.push(93);
        with_live_window(hwnd as isize, |wd| {
            // SAFETY: live test HWND on this UI thread.
            let res = unsafe { handle_pointer_message(hwnd, WM_POINTERCAPTURECHANGED, 93, 0, wd) };
            assert!(matches!(res, Some(ProcResult::DefWindowProc(93))));
        })
        .expect("live window");
        assert!(win.window_state_lock().forwarded_drag_pointers.is_empty());
        win.window_state_lock().forwarded_drag_pointers.push(94);
        assert!(!should_forward_pointer_to_def_proc(&mut win.window_state_lock(), WM_POINTERDOWN, 94));
        assert!(win.window_state_lock().forwarded_drag_pointers.is_empty());
    }

    // `WM_DESTROY` clears `forwarded_drag_pointers`.
    win.window_state_lock().forwarded_drag_pointers.push(95);
    drop(lp);
    assert!(win.window_state_lock().forwarded_drag_pointers.is_empty());
}
