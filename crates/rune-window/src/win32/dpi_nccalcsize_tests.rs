//! Deterministic Win32 borderless style, `WM_NCCALCSIZE`, and maximized auto-hide taskbar inset
//! regression tests.

use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

use rune_win32::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GWL_STYLE, GetWindowLongW, MSG,
    NCCALCSIZE_PARAMS, PM_REMOVE, PeekMessageW, SWP_NOMOVE, SWP_NOSIZE, SendMessageW,
    TranslateMessage, WM_NCACTIVATE, WM_NCCALCSIZE, WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT,
    WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_APPWINDOW, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_STATICEDGE, WS_EX_WINDOWEDGE,
    WS_OVERLAPPEDWINDOW, WS_POPUP,
};

use crate::backend::WindowBackend;
use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::platform::windows::WindowAttributesExtWindows;
use crate::window::WindowAttributes;

use super::cursor::clamp_point_to_points;
use super::dpi::{
    apply_autohide_taskbar_insets, autohide_candidate_edges, maximized_outer_rect,
    should_apply_dpichanged_rect, snap_sizing_rect,
};
use super::event_loop::{
    EventLoopRunner, Win32ActiveLoop, close_exec_queue, create_event_target_window,
    insert_event_target_window_data, new_exec_queue,
};
use super::fullscreen::proposed_windowpos_rect;
use super::state::{WindowFlags, clamp_u32_to_i32, outer_size_from_chrome_rect};
use super::window::Win32Window;
use super::wndproc::should_suppress_ncactivate_paint;

fn rect_tuple(r: RECT) -> (i32, i32, i32, i32) {
    (r.left, r.top, r.right, r.bottom)
}

struct NcCalcTestLoop {
    active: Win32ActiveLoop,
    hwnds: Vec<HWND>,
}

impl NcCalcTestLoop {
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
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                super::ignore(TranslateMessage(&msg));
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for NcCalcTestLoop {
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

#[test]
fn top_level_borderless_keeps_frame_styles_while_child_and_fullscreen_strip_them() {
    let top_level = WindowFlags::RESIZABLE
        | WindowFlags::MINIMIZABLE
        | WindowFlags::MAXIMIZABLE
        | WindowFlags::CLOSABLE
        | WindowFlags::ON_TASKBAR;
    let (style, ex) = top_level.to_window_styles();
    assert_eq!(style & (WS_CAPTION | WS_BORDER), WS_CAPTION | WS_BORDER);
    assert_eq!(ex & WS_EX_WINDOWEDGE, WS_EX_WINDOWEDGE);
    assert_eq!(style & WS_CHILD, 0);

    let (fixed_style, fixed_ex) = WindowFlags::ON_TASKBAR.to_window_styles();
    assert_eq!(fixed_style & (WS_CAPTION | WS_BORDER), WS_CAPTION | WS_BORDER);
    assert_eq!(fixed_ex & WS_EX_WINDOWEDGE, WS_EX_WINDOWEDGE);

    let (popup_style, popup_ex) = WindowFlags::POPUP.to_window_styles();
    assert_eq!(popup_style & WS_POPUP, WS_POPUP);
    assert_eq!(popup_ex & WS_EX_APPWINDOW, 0);

    let (child_style, child_ex) = (top_level | WindowFlags::CHILD).to_window_styles();
    assert_eq!(child_style & WS_CHILD, WS_CHILD);
    assert_eq!(child_style & (WS_CAPTION | WS_BORDER), 0);
    assert_eq!(child_ex & WS_EX_WINDOWEDGE, 0);

    let (dec_child_style, dec_child_ex) =
        (top_level | WindowFlags::CHILD | WindowFlags::MARKER_DECORATIONS).to_window_styles();
    assert_eq!(dec_child_style & (WS_CAPTION | WS_BORDER), WS_CAPTION | WS_BORDER);
    assert_eq!(dec_child_ex & WS_EX_WINDOWEDGE, WS_EX_WINDOWEDGE);

    for marker in [
        WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
        WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN,
    ] {
        let (fs_style, fs_ex) = (top_level | marker).to_window_styles();
        assert_eq!(fs_style & WS_OVERLAPPEDWINDOW, 0);
        assert_eq!(
            fs_ex & (WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE),
            0
        );
    }
}

#[test]
fn live_borderless_hwnd_matches_outer_size_on_create_and_nccalcsize() {
    let mut lp = NcCalcTestLoop::new();
    let expected = PhysicalSize::new(400u32, 300u32);
    let proposed = RECT { left: 40, top: 40, right: 440, bottom: 340 };

    for resizable in [true, false] {
        let win = lp.create_window(
            WindowAttributes::default()
                .with_decorations(false)
                .with_resizable(resizable)
                .with_position(PhysicalPosition::new(40i32, 40i32))
                .with_inner_size(expected),
        );
        assert_eq!(win.inner_size(), expected, "resizable={resizable}");
        assert_eq!(win.inner_size(), win.outer_size(), "resizable={resizable}");

        let hwnd = win.hwnd();
        let flags = win.window_state_lock().window_flags;
        assert_eq!(flags.adjust_size(hwnd, expected), expected, "resizable={resizable}");
        // SAFETY: reads style bits of a live HWND owned by this test thread.
        let (style, ex) = unsafe {
            (GetWindowLongW(hwnd, GWL_STYLE) as u32, GetWindowLongW(hwnd, GWL_EXSTYLE) as u32)
        };
        assert_eq!(style & (WS_CAPTION | WS_BORDER), WS_CAPTION | WS_BORDER);
        assert_eq!(ex & WS_EX_WINDOWEDGE, WS_EX_WINDOWEDGE);

        let mut rect = proposed;
        let lp0 = (&raw mut rect).expose_provenance() as LPARAM;
        // SAFETY: `hwnd` is live on this thread and `lp0` points to a valid `RECT` (`wparam == 0`).
        assert_eq!(unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 0, lp0) }, 0);
        assert_eq!(rect_tuple(rect), rect_tuple(proposed));

        let mut params =
            NCCALCSIZE_PARAMS { rgrc: [proposed, proposed, proposed], lppos: ptr::null_mut() };
        let lp1 = (&raw mut params).expose_provenance() as LPARAM;
        // SAFETY: `hwnd` is live on this thread and `lp1` points to `NCCALCSIZE_PARAMS` (`wparam == 1`).
        assert_eq!(unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 1, lp1) }, 0);
        assert_eq!(rect_tuple(params.rgrc[0]), rect_tuple(proposed));

        // SAFETY: null `lparam` is handled without dereferencing in `handle_nccalcsize`.
        assert_eq!(unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 0, 0) }, 0);
        // SAFETY: null `lparam` is handled without dereferencing in `handle_nccalcsize`.
        assert_eq!(unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 1, 0) }, 0);
    }

    let shadowed = lp.create_window(
        WindowAttributes::default()
            .with_decorations(false)
            .with_undecorated_shadow(true)
            .with_position(PhysicalPosition::new(40i32, 40i32))
            .with_inner_size(expected),
    );
    let mut s_rect = proposed;
    let s_lp0 = (&raw mut s_rect).expose_provenance() as LPARAM;
    // SAFETY: `shadowed` is live on this thread and `s_lp0` points to a valid `RECT`.
    assert_eq!(unsafe { SendMessageW(shadowed.hwnd(), WM_NCCALCSIZE, 0, s_lp0) }, 0);
    let mut s_params =
        NCCALCSIZE_PARAMS { rgrc: [proposed, proposed, proposed], lppos: ptr::null_mut() };
    let s_lp1 = (&raw mut s_params).expose_provenance() as LPARAM;
    // SAFETY: `shadowed` is live on this thread and `s_lp1` points to `NCCALCSIZE_PARAMS`.
    assert_eq!(unsafe { SendMessageW(shadowed.hwnd(), WM_NCCALCSIZE, 1, s_lp1) }, 0);
    assert_eq!(rect_tuple(s_rect), (40, 41, 440, 341));
    assert_eq!(rect_tuple(s_params.rgrc[0]), (40, 41, 440, 341));

    let decorated = lp.create_window(
        WindowAttributes::default()
            .with_decorations(true)
            .with_position(PhysicalPosition::new(40i32, 40i32))
            .with_inner_size(expected),
    );
    let mut d_rect = proposed;
    let d_lp0 = (&raw mut d_rect).expose_provenance() as LPARAM;
    // SAFETY: `decorated` is live on this thread and `d_lp0` points to a valid `RECT`.
    let _ = unsafe { SendMessageW(decorated.hwnd(), WM_NCCALCSIZE, 0, d_lp0) };
    assert!(d_rect.top > proposed.top, "decorated window must forward WM_NCCALCSIZE(0) to DefWindowProcW");
}

#[test]
fn autohide_taskbar_insets_shrink_active_edges_without_inverting() {
    let base = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    for (edges, want) in [
        ([false, false, false, false], (0, 0, 1920, 1080)),
        ([true, false, false, false], (0, 1, 1920, 1080)),
        ([false, true, false, false], (1, 0, 1920, 1080)),
        ([false, false, true, false], (0, 0, 1920, 1079)),
        ([false, false, false, true], (0, 0, 1919, 1080)),
        ([true, true, true, true], (1, 1, 1919, 1079)),
    ] {
        let mut rc = base;
        apply_autohide_taskbar_insets(&mut rc, edges);
        assert_eq!(rect_tuple(rc), want, "edges={edges:?}");
    }

    let mut min_valid = RECT { left: 10, top: 20, right: 13, bottom: 23 };
    apply_autohide_taskbar_insets(&mut min_valid, [true, true, true, true]);
    assert_eq!(rect_tuple(min_valid), (11, 21, 12, 22));

    for degenerate in [
        RECT { left: 0, top: 0, right: 2, bottom: 2 },
        RECT { left: 5, top: 5, right: 6, bottom: 6 },
        RECT { left: 0, top: 0, right: 0, bottom: 0 },
        RECT { left: 100, top: 100, right: 50, bottom: 50 },
    ] {
        let mut rc = degenerate;
        apply_autohide_taskbar_insets(&mut rc, [true, true, true, true]);
        assert_eq!(rect_tuple(rc), rect_tuple(degenerate));
    }

    let mut wide_thin = RECT { left: 0, top: 0, right: 100, bottom: 2 };
    apply_autohide_taskbar_insets(&mut wide_thin, [true, true, true, true]);
    assert_eq!(rect_tuple(wide_thin), (1, 0, 99, 2));

    let mut narrow_tall = RECT { left: 0, top: 0, right: 2, bottom: 100 };
    apply_autohide_taskbar_insets(&mut narrow_tall, [true, true, true, true]);
    assert_eq!(rect_tuple(narrow_tall), (0, 1, 2, 99));

    let mut extreme = RECT { left: i32::MIN, top: i32::MIN, right: i32::MAX, bottom: i32::MAX };
    apply_autohide_taskbar_insets(&mut extreme, [true, true, true, true]);
    assert_eq!(rect_tuple(extreme), (i32::MIN + 1, i32::MIN + 1, i32::MAX - 1, i32::MAX - 1));

    let docked_bottom = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
    assert_eq!(autohide_candidate_edges(base, docked_bottom), [true, true, false, true]);
    let docked_all = RECT { left: 40, top: 30, right: 1880, bottom: 1040 };
    assert_eq!(autohide_candidate_edges(base, docked_all), [false, false, false, false]);
    assert_eq!(autohide_candidate_edges(base, base), [true, true, true, true]);
}

#[test]
fn nccalcsize_guards_null_lparam_and_fullscreen_before_decorations() {
    let mut lp = NcCalcTestLoop::new();
    let decorated = lp.create_window(
        WindowAttributes::default()
            .with_decorations(true)
            .with_position(PhysicalPosition::new(40i32, 40i32))
            .with_inner_size(PhysicalSize::new(400u32, 300u32)),
    );
    let hwnd = decorated.hwnd();

    // SAFETY: null `lparam` returns `0` before the `MARKER_DECORATIONS` `DefWindowProcW` branch.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 0, 0) }, 0);
    // SAFETY: null `lparam` returns `0` before the `MARKER_DECORATIONS` `DefWindowProcW` branch.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 1, 0) }, 0);

    // Keep `WS_CAPTION` on the live HWND while setting fullscreen markers in place so any fallthrough
    // to `DefWindowProcW` would visibly inset `proposed.top`.
    let proposed = RECT { left: 40, top: 40, right: 440, bottom: 340 };
    for marker in [
        WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
        WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN,
    ] {
        decorated.window_state_lock().set_window_flags_in_place(|f| f.insert(marker));
        let mut rect = proposed;
        let lp0 = (&raw mut rect).expose_provenance() as LPARAM;
        // SAFETY: `hwnd` is live on this thread and `lp0` points to a valid `RECT` (`wparam == 0`).
        assert_eq!(unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 0, lp0) }, 0);
        assert_eq!(rect_tuple(rect), rect_tuple(proposed), "marker={marker:?} wparam=0");

        let mut params =
            NCCALCSIZE_PARAMS { rgrc: [proposed, proposed, proposed], lppos: ptr::null_mut() };
        let lp1 = (&raw mut params).expose_provenance() as LPARAM;
        // SAFETY: `hwnd` is live on this thread and `lp1` points to `NCCALCSIZE_PARAMS` (`wparam == 1`).
        assert_eq!(unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 1, lp1) }, 0);
        assert_eq!(rect_tuple(params.rgrc[0]), rect_tuple(proposed), "marker={marker:?} wparam=1");

        decorated.window_state_lock().set_window_flags_in_place(|f| f.remove(marker));
    }

    let mut restored = proposed;
    let lp_restored = (&raw mut restored).expose_provenance() as LPARAM;
    // SAFETY: `hwnd` is live on this thread and `lp_restored` points to a valid `RECT`.
    let _ = unsafe { SendMessageW(hwnd, WM_NCCALCSIZE, 0, lp_restored) };
    assert!(restored.top > proposed.top, "clearing fullscreen markers must restore DefWindowProcW forwarding");
}

#[test]
fn borderless_top_level_suppresses_ncactivate_paint_and_keeps_activation_state() {
    assert!(should_suppress_ncactivate_paint(WindowFlags::ON_TASKBAR | WindowFlags::RESIZABLE));
    assert!(should_suppress_ncactivate_paint(WindowFlags::POPUP));
    assert!(!should_suppress_ncactivate_paint(WindowFlags::MARKER_DECORATIONS));
    assert!(!should_suppress_ncactivate_paint(
        WindowFlags::MARKER_DECORATIONS | WindowFlags::ON_TASKBAR
    ));
    assert!(!should_suppress_ncactivate_paint(WindowFlags::CHILD));
    assert!(!should_suppress_ncactivate_paint(
        WindowFlags::CHILD | WindowFlags::MARKER_DECORATIONS
    ));

    let mut lp = NcCalcTestLoop::new();
    let borderless = lp.create_window(
        WindowAttributes::default()
            .with_decorations(false)
            .with_position(PhysicalPosition::new(40i32, 40i32))
            .with_inner_size(PhysicalSize::new(400u32, 300u32)),
    );
    let hwnd = borderless.hwnd();
    // SAFETY: `hwnd` is live on this thread; `WM_NCACTIVATE` forwards to `DefWindowProcW` with `-1`.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_NCACTIVATE, 1, 0) }, 1);
    assert!(borderless.window_state_lock().is_active);
    // SAFETY: `hwnd` is live on this thread; `WM_NCACTIVATE` forwards to `DefWindowProcW` with `-1`.
    assert_eq!(unsafe { SendMessageW(hwnd, WM_NCACTIVATE, 0, 0) }, 1);
    assert!(!borderless.window_state_lock().is_active);
}

#[test]
fn adjust_size_and_minmax_clamping_saturate_unbounded_sizes_instead_of_collapsing_to_chrome() {
    assert_eq!(clamp_u32_to_i32(0), 0);
    assert_eq!(clamp_u32_to_i32(42), 42);
    assert_eq!(clamp_u32_to_i32(i32::MAX as u32), i32::MAX);
    assert_eq!(clamp_u32_to_i32(i32::MAX as u32 + 1), i32::MAX);
    assert_eq!(clamp_u32_to_i32(u32::MAX), i32::MAX);

    let frame = RECT { left: -8, top: -31, right: 8, bottom: 8 };
    assert_eq!(
        outer_size_from_chrome_rect(PhysicalSize::new(400, 300), frame),
        PhysicalSize::new(416, 339),
    );
    assert_eq!(
        outer_size_from_chrome_rect(PhysicalSize::new(u32::MAX, u32::MAX), frame),
        PhysicalSize::new(u32::MAX, u32::MAX),
    );
    assert_eq!(
        outer_size_from_chrome_rect(PhysicalSize::new(u32::MAX - 4, u32::MAX - 10), frame),
        PhysicalSize::new(u32::MAX, u32::MAX),
    );
    let near_i32_max =
        outer_size_from_chrome_rect(PhysicalSize::new(i32::MAX as u32, i32::MAX as u32), frame);
    assert_eq!(near_i32_max, PhysicalSize::new(i32::MAX as u32 + 16, i32::MAX as u32 + 39));
    assert_eq!(clamp_u32_to_i32(near_i32_max.width), i32::MAX);
    assert_eq!(clamp_u32_to_i32(near_i32_max.height), i32::MAX);

    let inverted_frame = RECT { left: 10, top: 20, right: -5, bottom: -5 };
    assert_eq!(
        outer_size_from_chrome_rect(PhysicalSize::new(400, 300), inverted_frame),
        PhysicalSize::new(400, 300),
    );
    let max_span_frame = RECT { left: i32::MIN, top: i32::MIN, right: i32::MAX, bottom: i32::MAX };
    assert_eq!(
        outer_size_from_chrome_rect(PhysicalSize::new(0, 0), max_span_frame),
        PhysicalSize::new(u32::MAX, u32::MAX),
    );

    let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
    assert_eq!(rect_tuple(maximized_outer_rect(work, 8, 8)), (-8, -8, 1928, 1048));
    assert_eq!(rect_tuple(maximized_outer_rect(work, -4, -9)), (0, 0, 1920, 1040));
    let extreme_work =
        RECT { left: i32::MIN, top: i32::MIN + 2, right: i32::MAX - 3, bottom: i32::MAX };
    assert_eq!(
        rect_tuple(maximized_outer_rect(extreme_work, 10, 10)),
        (i32::MIN, i32::MIN, i32::MAX, i32::MAX),
    );

    let mut lp = NcCalcTestLoop::new();
    let expected = PhysicalSize::new(400u32, 300u32);
    let decorated = lp.create_window(
        WindowAttributes::default()
            .with_decorations(true)
            .with_position(PhysicalPosition::new(40i32, 40i32))
            .with_inner_size(expected)
            .with_max_inner_size(PhysicalSize::new(u32::MAX, u32::MAX)),
    );
    lp.pump_messages();
    assert_eq!(decorated.inner_size(), expected);

    let hwnd = decorated.hwnd();
    let flags = decorated.window_state_lock().window_flags;
    let chrome = flags.adjust_size(hwnd, PhysicalSize::new(0u32, 0u32));
    assert!(chrome.width > 0 && chrome.height > 0);
    assert_eq!(
        flags.adjust_size(hwnd, expected),
        PhysicalSize::new(expected.width + chrome.width, expected.height + chrome.height),
    );
    assert_eq!(
        flags.adjust_size(hwnd, PhysicalSize::new(u32::MAX, u32::MAX)),
        PhysicalSize::new(u32::MAX, u32::MAX),
    );
    assert_eq!(
        flags.adjust_size(hwnd, PhysicalSize::new(i32::MAX as u32, i32::MAX as u32)),
        PhysicalSize::new(i32::MAX as u32 + chrome.width, i32::MAX as u32 + chrome.height),
    );
}

#[test]
fn snap_sizing_rect_and_windowpos_and_cursor_points_never_overflow_or_invert() {
    let base = RECT { left: 0, top: 0, right: 100, bottom: 100 };
    let adj = RECT { left: -8, top: -31, right: 108, bottom: 108 };
    let inc10 = PhysicalSize::new(10, 10);
    for (edge, want) in [
        (WMSZ_LEFT, (4, 0, 100, 100)),
        (WMSZ_RIGHT, (0, 0, 96, 100)),
        (WMSZ_TOP, (0, 1, 100, 100)),
        (WMSZ_BOTTOM, (0, 0, 100, 99)),
        (WMSZ_TOPLEFT, (4, 1, 100, 100)),
        (WMSZ_TOPRIGHT, (0, 1, 96, 100)),
        (WMSZ_BOTTOMLEFT, (4, 0, 100, 99)),
        (WMSZ_BOTTOMRIGHT, (0, 0, 96, 99)),
        (0, (0, 0, 100, 100)),
    ] {
        assert_eq!(
            rect_tuple(snap_sizing_rect(base, adj, edge, inc10, None, None)),
            want,
            "edge={edge}",
        );
    }

    let tie = RECT { left: 0, top: 0, right: 15, bottom: 14 };
    assert_eq!(
        rect_tuple(snap_sizing_rect(tie, tie, WMSZ_BOTTOMRIGHT, inc10, None, None)),
        (0, 0, 20, 10),
    );
    let odd = RECT { left: 0, top: 0, right: 14, bottom: 13 };
    assert_eq!(
        rect_tuple(snap_sizing_rect(odd, odd, WMSZ_BOTTOMRIGHT, PhysicalSize::new(9, 9), None, None)),
        (0, 0, 18, 9),
    );

    let inverted = RECT { left: 200, top: 200, right: 100, bottom: 100 };
    assert_eq!(
        rect_tuple(snap_sizing_rect(
            inverted,
            inverted,
            WMSZ_BOTTOMRIGHT,
            PhysicalSize::new(16, 12),
            None,
            None,
        )),
        (200, 200, 216, 212),
    );
    let tiny = RECT { left: 0, top: 0, right: 10, bottom: 10 };
    let tiny_adj = RECT { left: -8, top: -31, right: 18, bottom: 18 };
    assert_eq!(
        rect_tuple(snap_sizing_rect(
            tiny,
            tiny_adj,
            WMSZ_BOTTOMRIGHT,
            PhysicalSize::new(16, 12),
            None,
            None,
        )),
        (0, 0, 32, 51),
    );

    assert_eq!(
        rect_tuple(snap_sizing_rect(
            base,
            base,
            WMSZ_BOTTOMRIGHT,
            inc10,
            Some(PhysicalSize::new(120, 150)),
            None,
        )),
        (0, 0, 120, 150),
    );
    assert_eq!(
        rect_tuple(snap_sizing_rect(
            base,
            base,
            WMSZ_BOTTOMRIGHT,
            inc10,
            None,
            Some(PhysicalSize::new(60, 70)),
        )),
        (0, 0, 60, 70),
    );
    assert_eq!(
        rect_tuple(snap_sizing_rect(
            base,
            base,
            WMSZ_BOTTOMRIGHT,
            inc10,
            None,
            Some(PhysicalSize::new(-50, -50)),
        )),
        (0, 0, 0, 0),
    );

    let full = RECT { left: i32::MIN, top: i32::MIN, right: i32::MAX, bottom: i32::MAX };
    assert_eq!(
        rect_tuple(snap_sizing_rect(full, full, WMSZ_BOTTOMRIGHT, PhysicalSize::new(16, 16), None, None)),
        (i32::MIN, i32::MIN, i32::MAX, i32::MAX),
    );
    let near_min =
        RECT { left: i32::MIN, top: i32::MIN, right: i32::MIN + 10, bottom: i32::MIN + 10 };
    assert_eq!(
        rect_tuple(snap_sizing_rect(
            near_min,
            near_min,
            WMSZ_TOPLEFT,
            PhysicalSize::new(16, 16),
            None,
            None,
        )),
        (i32::MIN, i32::MIN, i32::MIN + 10, i32::MIN + 10),
    );
    let near_max =
        RECT { left: i32::MAX - 10, top: i32::MAX - 10, right: i32::MAX, bottom: i32::MAX };
    assert_eq!(
        rect_tuple(snap_sizing_rect(
            near_max,
            near_max,
            WMSZ_BOTTOMRIGHT,
            PhysicalSize::new(16, 16),
            None,
            None,
        )),
        (i32::MAX - 10, i32::MAX - 10, i32::MAX, i32::MAX),
    );
    assert_eq!(
        rect_tuple(snap_sizing_rect(base, adj, WMSZ_RIGHT, PhysicalSize::new(0, 16), None, None)),
        rect_tuple(base),
    );

    let mut called = false;
    assert!(
        proposed_windowpos_rect(1, 2, 3, 4, SWP_NOMOVE | SWP_NOSIZE, || {
            called = true;
            None
        })
        .is_none()
    );
    assert!(!called);
    assert_eq!(
        proposed_windowpos_rect(10, 20, 800, 600, 0, || None).map(rect_tuple),
        Some((10, 20, 810, 620)),
    );
    assert_eq!(
        proposed_windowpos_rect(10, 20, -50, -100, 0, || None).map(rect_tuple),
        Some((10, 20, 10, 20)),
    );
    assert_eq!(
        proposed_windowpos_rect(i32::MAX - 5, i32::MAX - 5, 100, 100, 0, || None).map(rect_tuple),
        Some((i32::MAX - 5, i32::MAX - 5, i32::MAX, i32::MAX)),
    );
    assert_eq!(
        proposed_windowpos_rect(0, 0, 100, -5, SWP_NOMOVE, || {
            Some(RECT { left: i32::MAX - 5, top: -10, right: 0, bottom: 0 })
        })
        .map(rect_tuple),
        Some((i32::MAX - 5, -10, i32::MAX, -10)),
    );
    assert!(proposed_windowpos_rect(0, 0, 100, 100, SWP_NOMOVE, || None).is_none());
    assert_eq!(
        proposed_windowpos_rect(i32::MIN, 100, 0, 0, SWP_NOSIZE, || Some(full)).map(rect_tuple),
        Some((i32::MIN, 100, i32::MAX, i32::MAX)),
    );
    assert_eq!(
        proposed_windowpos_rect(50, 60, 0, 0, SWP_NOSIZE, || {
            Some(RECT { left: 200, top: 300, right: 100, bottom: 100 })
        })
        .map(rect_tuple),
        Some((50, 60, 50, 60)),
    );
    assert!(proposed_windowpos_rect(50, 60, 0, 0, SWP_NOSIZE, || None).is_none());

    for (raw_x, raw_y, want) in [
        (0, 0, (0, 0)),
        (1234, -5678, (1234, -5678)),
        (i32::from(i16::MAX), i32::from(i16::MIN), (i16::MAX, i16::MIN)),
        (i32::MAX, i32::MIN, (i16::MAX, i16::MIN)),
        (40_000, -40_000, (i16::MAX, i16::MIN)),
    ] {
        let clamped = clamp_point_to_points(POINT { x: raw_x, y: raw_y });
        assert_eq!((clamped.x, clamped.y), want, "raw=({raw_x}, {raw_y})");
    }
}

#[test]
fn dpichanged_skips_set_window_pos_when_minimized_or_zero_sized() {
    let normal = PhysicalSize::new(800, 600);
    let scaled = PhysicalSize::new(1000, 750);
    assert!(should_apply_dpichanged_rect(false, normal, scaled));
    assert!(!should_apply_dpichanged_rect(true, normal, scaled));
    assert!(!should_apply_dpichanged_rect(true, PhysicalSize::new(0, 0), PhysicalSize::new(0, 0)));
    assert!(!should_apply_dpichanged_rect(false, PhysicalSize::new(0, 0), scaled));
    assert!(!should_apply_dpichanged_rect(false, PhysicalSize::new(0, 600), scaled));
    assert!(!should_apply_dpichanged_rect(false, PhysicalSize::new(800, 0), scaled));
    assert!(!should_apply_dpichanged_rect(false, normal, PhysicalSize::new(0, 750)));
    assert!(!should_apply_dpichanged_rect(false, normal, PhysicalSize::new(1000, 0)));
}
