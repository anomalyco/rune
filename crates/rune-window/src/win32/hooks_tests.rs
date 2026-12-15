//! Unit and live standalone-HWND tests for unified `RuneWndProc` hooks, buffered pointer telemetry,
//! re-entrant `WM_NCDESTROY` teardown, panic containment, and paste-waker replacement.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows::Win32::Foundation::{LPARAM, POINTS, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, WM_COMMAND, WM_ENTERMENULOOP,
    WM_EXITMENULOOP, WM_GETOBJECT, WM_SIZING, WM_USER, WM_WTSSESSION_CHANGE,
    WMSZ_RIGHT, WS_OVERLAPPEDWINDOW,
};

use crate::dpi::PhysicalPosition;
use crate::event::{DeviceId, Touch, TouchPhase, WindowEvent};
use crate::platform::windows::{
    Win32A11yHook, Win32ChromeHook, Win32HookOutcome, Win32MenuHook, Win32Next, Win32OverlayHook,
    Win32PenInfo, Win32PointerSample, Win32PopupParentHook, Win32ResizeModalHook,
    Win32TouchInfo, Win32WtsSessionHook, add_hwnd_popup_parent_hook, create_standalone_hwnd,
    current_pointer_sample_for, destroy_standalone_hwnd, has_hwnd_paste_waker, hiword_i16,
    hiword_u16, is_rune_hwnd, loword_i16, loword_u16, post_hwnd_deferred_action,
    remove_hwnd_popup_parent_hook, send_standalone_wm_paste,
    set_hwnd_a11y_hook, set_hwnd_chrome_hook, set_hwnd_content_aspect_ratio, set_hwnd_menu_hook,
    set_hwnd_overlay_hook, set_hwnd_paste_waker, set_hwnd_resize_modal_hook,
    take_hwnd_pending_pastes,
};
use crate::window::WindowId;

use super::event_loop::{EventLoopRunner, InternalEvent};
use super::hooks::{read_setting_change_area, send_standalone_message};
use super::state::WindowFlags;
use super::window::pack_points;

#[test]
fn window_flags_no_activate_and_tool_window_and_word_extractors() {
    use windows::Win32::UI::WindowsAndMessaging::{
        WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };

    let base = WindowFlags::ON_TASKBAR | WindowFlags::NO_ACTIVATE | WindowFlags::TOOL_WINDOW;
    let (_, ex) = base.to_window_styles();
    assert_eq!(ex & WS_EX_NOACTIVATE, WS_EX_NOACTIVATE);
    assert_eq!(ex & WS_EX_TOOLWINDOW, WS_EX_TOOLWINDOW);
    assert_eq!((ex & WS_EX_APPWINDOW).0, 0, "TOOL_WINDOW must clear WS_EX_APPWINDOW");

    for (x, y) in [(0i16, 0i16), (-1920, -100), (-1, -1), (i16::MIN, i16::MAX)] {
        let lp = pack_points(POINTS { x, y }).0;
        assert_eq!(loword_i16(lp), x);
        assert_eq!(hiword_i16(lp), y);
        assert_eq!(loword_u16(lp), x as u16);
        assert_eq!(hiword_u16(lp), y as u16);
    }
}

#[test]
fn unified_wndproc_standalone_hooks_dispatch_order_deferred_actions_and_teardown() {
    let hwnd = create_standalone_hwnd(WS_OVERLAPPEDWINDOW.0, 0, [40, 40, 400, 300], false)
        .expect("standalone RuneWndProc HWND");
    assert!(is_rune_hwnd(hwnd));

    let trace = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let destroyed = Rc::new(RefCell::new(Vec::<&'static str>::new()));

    struct PopupProbe(&'static str, Rc<RefCell<Vec<&'static str>>>, Rc<RefCell<Vec<&'static str>>>);
    impl Win32PopupParentHook for PopupProbe {
        fn on_parent_message(&self, _: isize, msg: u32, _: usize, _: isize) -> Win32HookOutcome {
            if msg == WM_USER + 7 { self.1.borrow_mut().push(self.0); }
            Win32HookOutcome::Pass
        }
        fn on_ncdestroy(&self, _: isize) { self.2.borrow_mut().push(self.0); }
    }
    struct A11yProbe(Rc<RefCell<Vec<&'static str>>>);
    impl Win32A11yHook for A11yProbe {
        fn on_message(&self, _: isize, msg: u32, _: usize, lparam: isize) -> Win32HookOutcome {
            if msg == WM_GETOBJECT && lparam == -4 {
                self.0.borrow_mut().push("a11y_client");
                return Win32HookOutcome::Handled(77);
            }
            Win32HookOutcome::Pass
        }
    }
    struct OverlayProbe(Rc<RefCell<Vec<&'static str>>>);
    impl Win32OverlayHook for OverlayProbe {
        fn around_message(&self, _: isize, msg: u32, _: usize, _: isize, next: &mut Win32Next<'_>) -> isize {
            if msg == WM_USER + 7 { self.0.borrow_mut().push("overlay"); }
            next.call()
        }
    }
    struct ChromeProbe(Rc<RefCell<Vec<&'static str>>>);
    impl Win32ChromeHook for ChromeProbe {
        fn around_message(&self, _: isize, msg: u32, _: usize, _: isize, next: &mut Win32Next<'_>) -> isize {
            if msg == WM_USER + 7 { self.0.borrow_mut().push("chrome"); }
            next.call()
        }
    }
    struct ResizeProbe(Rc<RefCell<Vec<&'static str>>>);
    impl Win32ResizeModalHook for ResizeProbe {
        fn around_message(&self, _: isize, msg: u32, _: usize, _: isize, next: &mut Win32Next<'_>) -> isize {
            if msg == WM_USER + 7 { self.0.borrow_mut().push("resize"); }
            next.call()
        }
    }

    let tok1 = add_hwnd_popup_parent_hook(hwnd, Rc::new(PopupProbe("p1", Rc::clone(&trace), Rc::clone(&destroyed)))).unwrap();
    let tok2 = add_hwnd_popup_parent_hook(hwnd, Rc::new(PopupProbe("p2", Rc::clone(&trace), Rc::clone(&destroyed)))).unwrap();
    assert_ne!(tok1, tok2);
    assert!(set_hwnd_a11y_hook(hwnd, Some(Rc::new(A11yProbe(Rc::clone(&trace))))));
    assert!(set_hwnd_overlay_hook(hwnd, Some(Rc::new(OverlayProbe(Rc::clone(&trace))))));
    assert!(set_hwnd_chrome_hook(hwnd, Some(Rc::new(ChromeProbe(Rc::clone(&trace))))));
    assert!(set_hwnd_resize_modal_hook(hwnd, Some(Rc::new(ResizeProbe(Rc::clone(&trace))))));

    // SAFETY: `WM_USER + 7` and `WM_GETOBJECT` carry pure scalar parameters.
    unsafe {
        send_standalone_message(hwnd, WM_USER + 7, 0, 0);
        assert_eq!(*trace.borrow(), vec!["p2", "p1", "overlay", "chrome", "resize"]);
        assert_eq!(send_standalone_message(hwnd, WM_GETOBJECT, 0, -4), 77);
    }
    assert!(remove_hwnd_popup_parent_hook(hwnd, tok1));

    // 2. Native WM_PASTE coalescing + replacement resetting undrained count.
    let wakes1 = Rc::new(Cell::new(0u32));
    let w1 = Rc::clone(&wakes1);
    assert!(set_hwnd_paste_waker(hwnd, 4, Some(Box::new(move || w1.set(w1.get() + 1)))));
    assert!(has_hwnd_paste_waker(hwnd));
    assert_eq!(send_standalone_wm_paste(hwnd), 0);
    assert_eq!(send_standalone_wm_paste(hwnd), 0);
    assert_eq!(wakes1.get(), 1);
    // Replace waker while pending == 2: must reset pending to 0 so new waker fires immediately.
    let wakes2 = Rc::new(Cell::new(0u32));
    let w2 = Rc::clone(&wakes2);
    assert!(set_hwnd_paste_waker(hwnd, 4, Some(Box::new(move || w2.set(w2.get() + 1)))));
    assert_eq!(send_standalone_wm_paste(hwnd), 0);
    assert_eq!(wakes2.get(), 1, "replacement waker must wake on its first WM_PASTE");
    assert_eq!(take_hwnd_pending_pastes(hwnd), 1);

    // 3. Native Menu hook (WM_COMMAND / WM_ENTERMENULOOP / WM_EXITMENULOOP).
    let menu_events = Rc::new(RefCell::new(Vec::<u16>::new()));
    struct MenuProbe(Rc<RefCell<Vec<u16>>>);
    impl Win32MenuHook for MenuProbe {
        fn on_menu_command(&self, _: isize, cmd_id: u16) -> bool { self.0.borrow_mut().push(cmd_id); cmd_id == 42 }
        fn on_enter_menu_loop(&self, _: isize, track: bool) { self.0.borrow_mut().push(if track { 101 } else { 100 }); }
        fn on_exit_menu_loop(&self, _: isize) { self.0.borrow_mut().push(200); }
    }
    assert!(set_hwnd_menu_hook(hwnd, Some(Rc::new(MenuProbe(Rc::clone(&menu_events))))));
    // SAFETY: scalar menu command / loop notifications carry no pointers.
    unsafe {
        assert_eq!(send_standalone_message(hwnd, WM_COMMAND, 42, 0), 0);
        send_standalone_message(hwnd, WM_ENTERMENULOOP, 0, 0);
        send_standalone_message(hwnd, WM_EXITMENULOOP, 0, 0);
    }
    assert_eq!(*menu_events.borrow(), vec![42, 100, 200]);

    // 4. Native WTS session hook + WM_NCDESTROY unregister.
    static WTS_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static WTS_UNREG: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn on_wts(_: isize, wp: usize) { WTS_HITS.fetch_add(wp, std::sync::atomic::Ordering::Relaxed); }
    fn unreg_wts(_: isize) { WTS_UNREG.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
    assert!(super::hooks::set_hwnd_wts_session_hook(
        hwnd,
        Some(Win32WtsSessionHook { on_session_change: on_wts, unregister: unreg_wts }),
    ));
    // SAFETY: `WM_WTSSESSION_CHANGE` carries scalar session state code.
    unsafe { send_standalone_message(hwnd, WM_WTSSESSION_CHANGE, 7, 0) };
    assert_eq!(WTS_HITS.load(std::sync::atomic::Ordering::Relaxed), 7);

    // 5. Native WM_SIZING content_aspect_ratio raw RECT read/write.
    assert!(set_hwnd_content_aspect_ratio(hwnd, Some((16.0, 9.0))));
    let mut sizing_rect = RECT { left: 100, top: 100, right: 500, bottom: 500 };
    let lp = (&raw mut sizing_rect).expose_provenance() as isize;
    // SAFETY: `lp` addresses stack-local writable `RECT` for `WM_SIZING`.
    assert_eq!(unsafe { send_standalone_message(hwnd, WM_SIZING, WMSZ_RIGHT as usize, lp) }, 1);
    assert_eq!((sizing_rect.left, sizing_rect.top), (100, 100));
    assert!(sizing_rect.bottom < 500, "16:9 content ratio should shrink proposed square height");

    // 6. Deferred action delivered via message loop AND cancelled action drained on WM_NCDESTROY.
    let ran = Rc::new(Cell::new(None::<bool>));
    let ran_cb = Rc::clone(&ran);
    assert!(post_hwnd_deferred_action(hwnd, Box::new(move |live| ran_cb.set(Some(live)))));
    let mut msg = MSG::default();
    // SAFETY: drains queued messages for this thread's test window.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&msg);
        }
    }
    assert_eq!(ran.get(), Some(true));

    let cancelled = Rc::new(Cell::new(None::<bool>));
    let cancelled_cb = Rc::clone(&cancelled);
    assert!(post_hwnd_deferred_action(hwnd, Box::new(move |live| cancelled_cb.set(Some(live)))));

    destroy_standalone_hwnd(hwnd);
    assert!(!is_rune_hwnd(hwnd));
    assert!(!has_hwnd_paste_waker(hwnd));
    assert_eq!(cancelled.get(), Some(false));
    assert_eq!(*destroyed.borrow(), vec!["p2"]);
    assert_eq!(WTS_UNREG.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[test]
fn buffered_pen_cancel_during_finger_event_retains_pen_telemetry_and_pointer_id() {
    let runner = Rc::new(EventLoopRunner::new());
    let observed = Rc::new(RefCell::new(Vec::<(u64, TouchPhase, Option<Win32PointerSample>)>::new()));
    let pen_info = Win32PenInfo {
        pointer_id: 99,
        pen_flags: 1,
        pen_mask: 1,
        pressure: 768,
        rotation: 45,
        tilt_x: 15,
        tilt_y: -10,
    };
    let touch_info = Win32TouchInfo {
        pointer_id: 100,
        touch_mask: 1,
        contact_width_px: 24,
        contact_height_px: 24,
        pressure: 512,
    };
    let mk_touch = |id: u64, phase: TouchPhase| Touch {
        device_id: DeviceId::dummy(),
        phase,
        location: PhysicalPosition::new(10.0, 20.0),
        force: None,
        id,
    };

    struct Guard<'a>(&'a EventLoopRunner);
    impl Drop for Guard<'_> { fn drop(&mut self) { self.0.clear_event_handler(); } }
    let _g = Guard(&runner);
    let runner_in = Rc::clone(&runner);
    let obs_in = Rc::clone(&observed);
    let injected = Cell::new(false);

    // SAFETY: `_g` removes the event handler before locals drop.
    unsafe {
        runner.set_event_handler(move |ev| {
            if let InternalEvent::WindowEvent { event: WindowEvent::Touch(t), .. } = ev {
                let sample = current_pointer_sample_for(t.id as u32);
                obs_in.borrow_mut().push((t.id, t.phase, sample));
                // While finger 100 is live in the handler, buffer pen 99 Moved + Cancelled!
                if t.id == 100 && !injected.replace(true) {
                    assert_eq!(current_pointer_sample_for(99), None, "finger 100 must not leak to pen 99");
                    runner_in.send_touch_event(
                        WindowId(1),
                        mk_touch(99, TouchPhase::Moved),
                        Some((Some(99), Win32PointerSample::Pen(Some(pen_info)))),
                    );
                    runner_in.send_touch_event(
                        WindowId(1),
                        mk_touch(99, TouchPhase::Cancelled),
                        Some((Some(99), Win32PointerSample::Pen(None))),
                    );
                }
            }
        });
    }

    runner.send_touch_event(
        WindowId(1),
        mk_touch(100, TouchPhase::Started),
        Some((Some(100), Win32PointerSample::Touch(Some(touch_info)))),
    );

    assert_eq!(
        *observed.borrow(),
        vec![
            (100, TouchPhase::Started, Some(Win32PointerSample::Touch(Some(touch_info)))),
            (99, TouchPhase::Moved, Some(Win32PointerSample::Pen(Some(pen_info)))),
            (99, TouchPhase::Cancelled, Some(Win32PointerSample::Pen(None))),
        ]
    );
    assert_eq!(current_pointer_sample_for(99), None);
    assert_eq!(current_pointer_sample_for(100), None);
}

#[test]
fn hook_panic_is_caught_inside_wndproc_and_reentrant_ncdestroy_is_safe() {
    let hwnd = create_standalone_hwnd(WS_OVERLAPPEDWINDOW.0, 0, [0, 0, 100, 100], false)
        .expect("standalone HWND");

    struct PanickingChrome;
    impl Win32ChromeHook for PanickingChrome {
        fn around_message(&self, _: isize, msg: u32, _: usize, _: isize, next: &mut Win32Next<'_>) -> isize {
            if msg == WM_USER + 99 {
                panic!("simulated hook panic");
            }
            next.call()
        }
    }
    assert!(set_hwnd_chrome_hook(hwnd, Some(Rc::new(PanickingChrome))));

    // SAFETY: scalar `WM_USER + 99` must not unwind across `extern "system"`.
    let res = unsafe { send_standalone_message(hwnd, WM_USER + 99, 0, 0) };
    assert_eq!(res, -1, "panicking hook must be caught and return -1");
    assert!(is_rune_hwnd(hwnd), "window stays live after caught hook panic");

    // Re-entrant `on_ncdestroy` attempting to clear hooks must not panic on RefCell borrow.
    let order = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    struct ReentrantDestroyHook(Rc<RefCell<Vec<&'static str>>>);
    impl Win32A11yHook for ReentrantDestroyHook {
        fn on_message(&self, _: isize, _: u32, _: usize, _: isize) -> Win32HookOutcome {
            Win32HookOutcome::Pass
        }
        fn on_ncdestroy(&self, h: isize) {
            self.0.borrow_mut().push("a11y_ncdestroy");
            assert!(!set_hwnd_a11y_hook(h, None), "HWND must already be unregistered on WM_NCDESTROY");
            assert!(!set_hwnd_chrome_hook(h, None));
        }
    }
    assert!(set_hwnd_a11y_hook(hwnd, Some(Rc::new(ReentrantDestroyHook(Rc::clone(&order))))));
    let ord_def = Rc::clone(&order);
    assert!(post_hwnd_deferred_action(hwnd, Box::new(move |live| {
        assert!(!live);
        ord_def.borrow_mut().push("deferred_after_ncdestroy");
    })));

    destroy_standalone_hwnd(hwnd);
    assert_eq!(*order.borrow(), vec!["a11y_ncdestroy", "deferred_after_ncdestroy"]);
}

#[test]
fn read_setting_change_area_handles_null_empty_and_bounded_utf16() {
    let mut buf = [0u16; 128];
    // SAFETY: null `LPARAM(0)` is safe and returns `None`.
    assert_eq!(unsafe { read_setting_change_area(LPARAM(0), &mut buf) }, None);

    let empty = [0u16];
    let lp_empty = LPARAM(empty.as_ptr().expose_provenance() as isize);
    // SAFETY: `empty` is NUL-terminated UTF-16.
    assert_eq!(unsafe { read_setting_change_area(lp_empty, &mut buf) }, Some(&[][..]));

    let slate: Vec<u16> = "ConvertibleSlateMode\0".encode_utf16().collect();
    let lp_slate = LPARAM(slate.as_ptr().expose_provenance() as isize);
    // SAFETY: `slate` is NUL-terminated UTF-16.
    let got = unsafe { read_setting_change_area(lp_slate, &mut buf) }.unwrap();
    assert_eq!(String::from_utf16_lossy(got), "ConvertibleSlateMode");

    let long = [u16::from(b'x'); 200];
    let lp_long = LPARAM(long.as_ptr().expose_provenance() as isize);
    // SAFETY: `long` has >128 `u16` elements; scan stops strictly at 128.
    let got_long = unsafe { read_setting_change_area(lp_long, &mut buf) }.unwrap();
    assert_eq!(got_long.len(), 128);
}