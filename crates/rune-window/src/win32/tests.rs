//! Unit tests for pure Win32 backend state machines, layout/surrogate math, and IME placement.

use std::time::Duration;

use rune_core::time::now;

use windows::Win32::Foundation::{POINTS, RECT, WPARAM};
use windows::Win32::UI::Input::Ime::{
    ATTR_CONVERTED, ATTR_INPUT, ATTR_TARGET_CONVERTED, ATTR_TARGET_NOTCONVERTED, CFS_EXCLUDE,
    CFS_POINT, GCS_COMPATTR, GCS_COMPCLAUSE, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR,
    IMN_CHANGECANDIDATE, IMN_CLOSECANDIDATE, IMN_OPENCANDIDATE, IMN_SETCANDIDATEPOS,
    IMN_SETOPENSTATUS,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_2, VK_A, VK_F4, VK_F10, VK_MENU, VK_PACKET, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SW_RESTORE, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, WS_CAPTION, WS_EX_CLIENTEDGE,
    WS_EX_DLGMODALFRAME, WS_EX_STATICEDGE, WS_EX_WINDOWEDGE, WS_OVERLAPPEDWINDOW, WS_SIZEBOX,
};

use crate::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position, Size};

use super::dpi::maximized_outer_rect;
use super::fullscreen::can_restore_rect_directly;
use super::ime::candidate::{
    CandidateWindowState, MAX_CANDIDATE_LISTS, build_candidate_form, build_composition_form,
    candidate_area_rect, candidate_indices,
};
use super::ime::{
    cursor_utf16_to_utf8_byte, has_preedit_update_flags, resolve_composition_cursor,
    should_emit_preedit, utf16_offset_to_utf8_byte,
};
use super::keyboard::surrogate::{InlineUtf16, SurrogateAssembler, TranslatedRing, keyed_char_is_text};
use super::should_def_window_proc_syskeydown;
use super::show_plan::{ApplyDiffShowPlan, MaximizeAction, plan_apply_diff_show};
use super::state::WindowFlags;
use super::window::{force_window_active, pack_points};
use super::wndproc::should_refit_maximized_on_dpi_change;

fn feed_bare(units: &[usize], ime_composing: bool) -> Vec<Option<String>> {
    let mut asm = SurrogateAssembler::default();
    units.iter().map(|&u| asm.bare_char_text(u, ime_composing).map(|s| s.to_string())).collect()
}

#[test]
fn surrogate_assembler_pairs_split_halves_drops_lone_and_ignores_nul_controls_and_ime() {
    let s = |t: &str| Some(t.to_owned());
    assert_eq!(feed_bare(&[0x61, 0xe9, 0x65e5], false), [s("a"), s("é"), s("日")]);
    assert_eq!(feed_bare(&[0xd83d, 0xde00], false), [None, s("😀")]);
    assert_eq!(feed_bare(&[0xd83d, 0x61], false), [None, s("a")]);
    assert_eq!(feed_bare(&[0xde00], false), [None]);
    assert_eq!(feed_bare(&[0xd83d, 0xd83d, 0xde00], false), [None, None, s("😀")]);
    assert_eq!(feed_bare(&[0xd83d, 0x00, 0xde00], false), [None, None, s("😀")]);

    let mut asm = SurrogateAssembler::default();
    let mut high = InlineUtf16::default();
    high.push(0xd83d);
    assert!(!asm.resolve(&mut high));
    assert_eq!(asm.pending(), Some(0xd83d));
    let mut empty = InlineUtf16::default();
    assert!(!asm.resolve(&mut empty));
    assert_eq!(asm.pending(), Some(0xd83d));
    assert_eq!(asm.bare_char_text(0xde00, false).as_deref(), Some("😀"));
    assert_eq!(asm.pending(), None);

    for ctrl in [0x08, 0x09, 0x0a, 0x0d, 0x1b, 0x7f, 0x00, 0x85] {
        assert_eq!(feed_bare(&[ctrl], false), [None]);
    }
    assert_eq!(feed_bare(&[0x61, 0xd83d, 0xde00], true), [None, None, None]);

    assert!(!keyed_char_is_text(0, VK_PACKET));
    assert!(keyed_char_is_text('a' as usize, VK_PACKET));
    assert!(keyed_char_is_text(0, VK_2));
    assert!(keyed_char_is_text(0, VK_A));
}

#[test]
fn translated_ring_deduplicates_posted_copies_and_enforces_cap_and_ttl() {
    const H: usize = 'h' as usize;
    const E: usize = 'e' as usize;
    let lp = |scan: isize| 1 | (scan << 16);

    let mut ring = TranslatedRing::new();
    let mut now = now();

    // Down + keyed char + late duplicate copy -> dropped.
    ring.note_key_down(lp(0x23), now);
    ring.note_keyed_text(lp(0x23), H);
    assert!(ring.bare_char_is_copy(H, lp(0x23), now));

    // Down without keyed char -> late copy is NOT a duplicate (types once).
    ring.note_key_down(lp(0x12), now);
    assert!(!ring.bare_char_is_copy(E, lp(0x12), now));

    // Earlier untyped copy arriving while another key waits is claimed cleanly.
    ring.note_key_down(lp(0x26), now);
    assert!(ring.claim_untyped_copy(lp(0x26), now));
    assert!(!ring.claim_untyped_copy(lp(0x26), now));

    // Entry older than 1s expires and never suppresses later bare text.
    ring.note_key_down(lp(0x23), now);
    ring.note_keyed_text(lp(0x23), H);
    now += Duration::from_millis(1001);
    assert!(!ring.bare_char_is_copy(H, lp(0x23), now));

    // Burst cap at 256 entries evicts oldest first.
    ring.clear();
    for scan in 0..300 {
        ring.note_key_down(lp(scan), now);
    }
    assert_eq!(ring.len(), 256);
    assert_eq!(ring.front_lparam(), Some(lp(44)));
}

#[test]
fn apply_diff_show_plan_never_unhides_hidden_or_activates_inactive_maximized_windows() {
    let base = WindowFlags::RESIZABLE
        | WindowFlags::MINIMIZABLE
        | WindowFlags::MAXIMIZABLE
        | WindowFlags::CLOSABLE
        | WindowFlags::ON_TASKBAR
        | WindowFlags::MARKER_DECORATIONS;
    let hidden_max = base | WindowFlags::MAXIMIZED;
    let vis = base | WindowFlags::VISIBLE;
    let vis_max = hidden_max | WindowFlags::VISIBLE;
    let active_vis = vis | WindowFlags::MARKER_ACTIVATE;
    let active_vis_max = vis_max | WindowFlags::MARKER_ACTIVATE;

    assert_eq!(
        plan_apply_diff_show(base, hidden_max, base ^ hidden_max),
        ApplyDiffShowPlan { show_before_z_order: None, maximize: MaximizeAction::None, hide: false }
    );
    assert_eq!(
        plan_apply_diff_show(vis_max, hidden_max, vis_max ^ hidden_max),
        ApplyDiffShowPlan { show_before_z_order: None, maximize: MaximizeAction::None, hide: true }
    );
    assert_eq!(
        plan_apply_diff_show(hidden_max, vis_max, hidden_max ^ vis_max),
        ApplyDiffShowPlan {
            show_before_z_order: None,
            maximize: MaximizeAction::ShowMaximizedNoActivate,
            hide: false,
        }
    );
    assert_eq!(
        plan_apply_diff_show(vis_max, vis, vis_max ^ vis),
        ApplyDiffShowPlan {
            show_before_z_order: None,
            maximize: MaximizeAction::RestoreNoActivate,
            hide: false,
        }
    );
    assert_eq!(
        plan_apply_diff_show(active_vis, active_vis_max, active_vis ^ active_vis_max),
        ApplyDiffShowPlan {
            show_before_z_order: None,
            maximize: MaximizeAction::ShowMaximized,
            hide: false,
        }
    );
    assert_eq!(
        plan_apply_diff_show(active_vis_max, active_vis, active_vis_max ^ active_vis),
        ApplyDiffShowPlan {
            show_before_z_order: None,
            maximize: MaximizeAction::Restore,
            hide: false,
        }
    );
}

#[test]
fn maximized_outer_rect_expands_work_area_and_clamps_negative_overhang() {
    let primary = RECT { left: 0, top: 0, right: 1920, bottom: 1032 };
    let outer = maximized_outer_rect(primary, 8, 8);
    assert_eq!((outer.left, outer.top, outer.right, outer.bottom), (-8, -8, 1928, 1040));

    let left_mon = RECT { left: -2560, top: 0, right: 0, bottom: 1400 };
    let outer_left = maximized_outer_rect(left_mon, 12, 12);
    assert_eq!(
        (outer_left.left, outer_left.top, outer_left.right, outer_left.bottom),
        (-2572, -12, 12, 1412)
    );

    let clamped = maximized_outer_rect(left_mon, -4, -6);
    assert_eq!(clamped, left_mon);
}

#[test]
fn utf16_offset_to_utf8_byte_handles_cjk_surrogates_and_resolution() {
    assert_eq!(utf16_offset_to_utf8_byte("", 0), 0);
    assert_eq!(cursor_utf16_to_utf8_byte("", -1), None);
    let mixed = "a😀漢𠀀🎉b";
    let expected = [0, 1, 1, 5, 8, 8, 12, 12, 16, 17, 17];
    for (u16_off, &want) in expected.iter().enumerate() {
        let got = utf16_offset_to_utf8_byte(mixed, u16_off);
        assert_eq!(got, want);
        assert!(mixed.is_char_boundary(got));
    }

    let cjk = "a😀漢字🎉b";
    let attrs = [
        ATTR_CONVERTED as u8,
        ATTR_CONVERTED as u8,
        ATTR_CONVERTED as u8,
        ATTR_TARGET_CONVERTED as u8,
        ATTR_TARGET_CONVERTED as u8,
        ATTR_INPUT as u8,
        ATTR_INPUT as u8,
        ATTR_INPUT as u8,
    ];
    assert_eq!(
        resolve_composition_cursor(cjk, &attrs, || panic!("should use target clause")),
        (Some(5), Some(11))
    );
    let tail_attrs = [
        ATTR_CONVERTED as u8,
        ATTR_CONVERTED as u8,
        ATTR_CONVERTED as u8,
        ATTR_CONVERTED as u8,
        ATTR_CONVERTED as u8,
        ATTR_TARGET_NOTCONVERTED as u8,
        ATTR_TARGET_NOTCONVERTED as u8,
        ATTR_TARGET_NOTCONVERTED as u8,
    ];
    assert_eq!(
        resolve_composition_cursor(cjk, &tail_attrs, || panic!("should use target clause")),
        (Some(11), Some(16))
    );

    assert!(!has_preedit_update_flags(GCS_RESULTSTR.0 as isize));
    for f in [GCS_COMPSTR, GCS_CURSORPOS, GCS_COMPATTR, GCS_COMPCLAUSE] {
        assert!(has_preedit_update_flags(f.0 as isize));
        assert!(should_emit_preedit(f.0 as isize, false, false));
    }
    assert!(should_emit_preedit(GCS_COMPSTR.0 as isize, false, true));
    assert!(!should_emit_preedit(GCS_COMPSTR.0 as isize, true, true));
    assert!(!should_emit_preedit(GCS_CURSORPOS.0 as isize, false, true));
}

#[test]
fn candidate_window_state_tracks_all_four_indices_and_anchors_bottom_left() {
    let mut state = CandidateWindowState::default();
    let area = (
        Position::Logical(LogicalPosition::new(40.0, 50.0)),
        Size::Logical(LogicalSize::new(36.0, 18.0)),
    );
    assert_eq!(state.on_ime_notify(IMN_OPENCANDIDATE, 0b0010), None);
    assert_eq!(state.open_mask(), 0b0010);

    let mask = state.set_cursor_area(area.0, area.1);
    assert_eq!(candidate_indices(mask).collect::<Vec<_>>(), vec![0, 1]);

    let (refresh_area, refresh_mask) =
        state.on_ime_notify(IMN_OPENCANDIDATE, 0b1100).expect("refresh on open");
    assert_eq!(refresh_area, area);
    assert_eq!(candidate_indices(refresh_mask).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
    assert!(state.on_ime_notify(IMN_CHANGECANDIDATE, 0b0100).is_some());
    assert_eq!(state.on_ime_notify(IMN_SETCANDIDATEPOS, 0b1111), None);
    assert_eq!(state.on_ime_notify(IMN_SETOPENSTATUS, 0b1111), None);

    assert_eq!(state.on_ime_notify(IMN_CLOSECANDIDATE, 0b0010), None);
    assert_eq!(state.open_mask(), 0b1100);
    state.on_end_composition();
    assert_eq!(state.open_mask(), 0);
    state.on_ime_allowed(false);
    assert_eq!(state.on_ime_notify(IMN_OPENCANDIDATE, 0b0001), None);

    let rect_15x = candidate_area_rect(area.0, area.1, 1.5);
    assert_eq!((rect_15x.left, rect_15x.top, rect_15x.right, rect_15x.bottom), (60, 75, 114, 102));
    for idx in 0..MAX_CANDIDATE_LISTS {
        let cf = build_candidate_form(idx, rect_15x);
        assert_eq!(cf.dwIndex, idx);
        assert_eq!(cf.dwStyle, CFS_EXCLUDE);
        assert_eq!((cf.ptCurrentPos.x, cf.ptCurrentPos.y), (60, 102));
    }
    let comp = build_composition_form(rect_15x);
    assert_eq!(comp.dwStyle, CFS_POINT);
    assert_eq!((comp.ptCurrentPos.x, comp.ptCurrentPos.y), (60, 102));

    let sat = candidate_area_rect(
        Position::Physical(PhysicalPosition::new(i32::MAX - 5, i32::MAX - 2)),
        Size::Physical(PhysicalSize::new(100, 100)),
        1.0,
    );
    assert_eq!((sat.right, sat.bottom), (i32::MAX, i32::MAX));
}

#[test]
fn syskeydown_alt_f4_fullscreen_styles_pack_points_and_dpi_refit_guards() {
    assert!(!should_def_window_proc_syskeydown(WPARAM(usize::from(VK_F4.0))));
    assert!(should_def_window_proc_syskeydown(WPARAM(usize::from(VK_SPACE.0))));
    assert!(should_def_window_proc_syskeydown(WPARAM(usize::from(VK_F10.0))));
    assert!(should_def_window_proc_syskeydown(WPARAM(usize::from(VK_MENU.0))));

    let maximized = WindowFlags::VISIBLE | WindowFlags::MAXIMIZED;
    assert!(should_refit_maximized_on_dpi_change(maximized, false, true, false));
    assert!(!should_refit_maximized_on_dpi_change(maximized, true, true, false));
    assert!(!should_refit_maximized_on_dpi_change(
        maximized | WindowFlags::MARKER_BORDERLESS_FULLSCREEN,
        false,
        true,
        false,
    ));

    let base = WindowFlags::RESIZABLE
        | WindowFlags::MINIMIZABLE
        | WindowFlags::MAXIMIZABLE
        | WindowFlags::CLOSABLE
        | WindowFlags::VISIBLE
        | WindowFlags::MARKER_DECORATIONS;
    let (win_s, win_ex) = base.to_window_styles();
    assert_eq!(win_s & WS_CAPTION, WS_CAPTION);
    assert_eq!(win_s & WS_SIZEBOX, WS_SIZEBOX);
    assert_eq!(win_ex & WS_EX_WINDOWEDGE, WS_EX_WINDOWEDGE);
    let (fs_s, fs_ex) = (base | WindowFlags::MARKER_BORDERLESS_FULLSCREEN).to_window_styles();
    assert_eq!((fs_s & WS_OVERLAPPEDWINDOW).0, 0);
    assert_eq!(
        (fs_ex & (WS_EX_DLGMODALFRAME | WS_EX_WINDOWEDGE | WS_EX_CLIENTEDGE | WS_EX_STATICEDGE)).0,
        0
    );

    let valid = RECT { left: 100, top: 80, right: 720, bottom: 720 };
    assert!(can_restore_rect_directly(SW_RESTORE.0 as u32, valid, true));
    assert!(!can_restore_rect_directly(SW_SHOWMAXIMIZED.0 as u32, valid, true));
    assert!(!can_restore_rect_directly(SW_SHOWMINIMIZED.0 as u32, valid, true));
    assert!(!can_restore_rect_directly(SW_RESTORE.0 as u32, valid, false));

    for (x, y) in [(0i16, 0i16), (-1920, -100), (-1, -1), (i16::MIN, i16::MAX)] {
        let lp = pack_points(POINTS { x, y });
        assert_eq!(lp.0 as i16, x);
        assert_eq!((lp.0 >> 16) as i16, y);
    }
    // SAFETY: null HWND is a safe no-op smoke test verifying linkage without `SendInput`.
    unsafe { force_window_active(super::show_plan::dummy_null_hwnd()) };
}
#[test]
fn icon_and_mask_is_word_aligned_1bpp_msb_first() {
    use super::icon::build_icon_and_mask;

    assert_eq!(build_icon_and_mask(&[0, 0, 0, 0], 1, 1), vec![0x80, 0x00]);
    assert_eq!(build_icon_and_mask(&[255, 0, 0, 255], 1, 1), vec![0x00, 0x00]);

    let mut rgba15 = vec![255u8; 15 * 15 * 4];
    rgba15[3] = 0;
    rgba15[14 * 4 + 3] = 0;
    let m15 = build_icon_and_mask(&rgba15, 15, 15);
    assert_eq!(m15.len(), 30);
    assert_eq!((m15[0], m15[1]), (0x80, 0x02));

    let mut rgba16 = vec![255u8; 16 * 16 * 4];
    rgba16[15 * 4 + 3] = 0;
    let m16 = build_icon_and_mask(&rgba16, 16, 16);
    assert_eq!(m16.len(), 32);
    assert_eq!((m16[0], m16[1]), (0x00, 0x01));

    let mut rgba17 = vec![255u8; 17 * 2 * 4];
    rgba17[16 * 4 + 3] = 0;
    let m17 = build_icon_and_mask(&rgba17, 17, 2);
    assert_eq!(m17.len(), 8);
    assert_eq!(&m17[0..4], &[0x00, 0x00, 0x80, 0x00]);
}

#[test]
fn event_loop_enforces_singleton_recreation_attempt_and_destroyed_window_rejects_handle() {
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use raw_window_handle::HandleError;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::GetCurrentThreadId;

    use crate::backend::WindowBackend;
    use crate::event_loop::{EventLoop, EventLoopError};
    use crate::platform::windows::EventLoopBuilderExtWindows;

    let mut b1 = EventLoop::<u32>::with_user_event();
    b1.with_any_thread(true);
    let _first = b1.build();
    let mut b2 = EventLoop::<u32>::with_user_event();
    b2.with_any_thread(true);
    assert!(matches!(b2.build(), Err(EventLoopError::RecreationAttempt)));

    // SAFETY: `GetCurrentThreadId` takes no arguments.
    let tid = unsafe { GetCurrentThreadId() };
    let destroyed = Arc::new(AtomicBool::new(false));
    let dummy_hwnd = HWND(std::ptr::with_exposed_provenance_mut::<c_void>(0x1234));
    let win = super::window::Win32Window::dummy_for_destroyed_test(
        dummy_hwnd,
        Arc::clone(&destroyed),
        tid,
    );
    assert!(win.window_handle().is_ok());
    destroyed.store(true, Ordering::Release);
    assert!(matches!(win.window_handle(), Err(HandleError::Unavailable)));
    std::mem::forget(win);
}

struct TestWin32Loop {
    active: super::event_loop::Win32ActiveLoop,
    hwnds: Vec<windows::Win32::Foundation::HWND>,
}

impl TestWin32Loop {
    fn new() -> Self {
        use std::rc::Rc;
        use std::sync::Arc;
        use windows::Win32::System::Threading::GetCurrentThreadId;

        // SAFETY: `GetCurrentThreadId` takes no arguments.
        let thread_id = unsafe { GetCurrentThreadId() };
        let thread_msg_target = super::event_loop::create_event_target_window();
        let runner_shared = Rc::new(super::event_loop::EventLoopRunner::new());
        let exec_tasks = super::event_loop::new_exec_queue();
        super::event_loop::insert_event_target_window_data(
            thread_msg_target,
            Rc::clone(&runner_shared),
            Arc::clone(&exec_tasks),
        );
        let active = super::event_loop::Win32ActiveLoop {
            thread_id,
            thread_msg_target,
            runner_shared,
            exec_tasks,
        };
        Self { active, hwnds: Vec::new() }
    }

    fn create_window(&mut self, attrs: crate::window::WindowAttributes) -> super::window::Win32Window {
        let win = super::window::Win32Window::new(
            &self.active,
            attrs.with_visible(false).with_active(false),
        )
        .expect("live Win32 test window creation failed");
        self.hwnds.push(win.hwnd());
        win
    }

    fn pump_messages(&self) {
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
        };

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

impl Drop for TestWin32Loop {
    fn drop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

        self.pump_messages();
        super::event_loop::close_exec_queue(&self.active.exec_tasks);
        for hwnd in self.hwnds.drain(..) {
            // SAFETY: destroys any live test HWND owned by this thread (no-op if already destroyed).
            super::ignore(unsafe { DestroyWindow(hwnd) });
        }
        // SAFETY: destroys the isolated helper target HWND owned by this test thread.
        super::ignore(unsafe { DestroyWindow(self.active.thread_msg_target) });
        self.pump_messages();
    }
}

struct TestHandlerGuard<'a>(&'a super::event_loop::EventLoopRunner);
impl Drop for TestHandlerGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_event_handler();
    }
}

#[test]
fn win32_window_creation_with_logical_size_and_reentrant_set_window_pos_never_deadlocks() {
    use std::cell::RefCell;
    use windows::Win32::UI::WindowsAndMessaging::{
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos,
    };

    use crate::backend::WindowBackend;
    use crate::event::WindowEvent;
    use crate::window::{Theme, WindowAttributes};

    let mut lp = TestWin32Loop::new();
    let win = lp.create_window(
        WindowAttributes::default().with_inner_size(LogicalSize::new(320.0, 240.0)),
    );
    assert!(win.inner_size().width > 0 && win.inner_size().height > 0);

    let resized = RefCell::new(Vec::<PhysicalSize<u32>>::new());
    let _guard = TestHandlerGuard(&lp.active.runner_shared);
    // SAFETY: `_guard` clears the handler before `win` and `resized` drop.
    unsafe {
        lp.active.runner_shared.set_event_handler(|event| {
            if let super::event_loop::InternalEvent::WindowEvent {
                event: WindowEvent::Resized(size),
                ..
            } = event
            {
                assert!(win.scale_factor() > 0.0);
                super::ignore(win.theme());
                resized.borrow_mut().push(size);
            }
        });
    }

    super::ignore(win.request_inner_size(Size::Logical(LogicalSize::new(420.0, 260.0))));
    win.set_outer_position(Position::Physical(PhysicalPosition::new(64, 64)));
    win.set_theme(Some(Theme::Dark));
    win.set_theme(None);

    // SAFETY: synchronously re-enters `RuneWndProc` (`WM_WINDOWPOSCHANGING`/`WM_SIZE`) on live HWND.
    super::ignore(unsafe {
        SetWindowPos(
            win.hwnd(),
            None,
            64,
            64,
            480,
            320,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        )
    });
    lp.pump_messages();

    assert!(!resized.borrow().is_empty(), "expected synchronous SetWindowPos to emit Resized");
    assert!(win.inner_size().width > 0 && win.inner_size().height > 0);
}

#[test]
fn windowposchanging_and_dpichanged_reenter_without_holding_window_state_lock() {
    use std::cell::Cell;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{
        SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, WINDOWPOS, WM_DPICHANGED,
        WM_WINDOWPOSCHANGING,
    };

    use crate::backend::WindowBackend;
    use crate::window::{Fullscreen, WindowAttributes};

    let mut lp = TestWin32Loop::new();
    let win = lp.create_window(
        WindowAttributes::default().with_inner_size(LogicalSize::new(300.0, 220.0)),
    );
    let new_dpi: u32 = if (win.scale_factor() - 1.5).abs() < 0.01 { 96 } else { 144 };
    let expected_scale = super::dpi::dpi_to_scale_factor(new_dpi);

    // Exercise `WM_WINDOWPOSCHANGING` under borderless fullscreen, then restore.
    win.set_fullscreen(Some(Fullscreen::Borderless(None)));
    let mut wp = WINDOWPOS {
        hwnd: win.hwnd(),
        x: 40,
        y: 40,
        cx: 400,
        cy: 300,
        flags: SWP_NOZORDER | SWP_NOACTIVATE,
        ..Default::default()
    };
    let wp_lparam = LPARAM((&raw mut wp).expose_provenance() as isize);
    // SAFETY: `wp` remains live on this stack during synchronous `SendMessageW`.
    super::ignore(unsafe {
        SendMessageW(win.hwnd(), WM_WINDOWPOSCHANGING, Some(WPARAM(0)), Some(wp_lparam))
    });
    win.set_fullscreen(None);

    let seen_scale = Cell::new(None);
    let _guard = TestHandlerGuard(&lp.active.runner_shared);
    // SAFETY: `_guard` clears the handler before `win` and `seen_scale` drop.
    unsafe {
        lp.active.runner_shared.set_event_handler(|event| {
            if let super::event_loop::InternalEvent::ScaleFactorChanged {
                scale_factor,
                new_inner_size,
                ..
            } = event
            {
                seen_scale.set(Some(scale_factor));
                // Re-entrantly acquire `window_state_lock()` via `PlatformWindow` getters and a
                // nested `WM_WINDOWPOSCHANGING` while `WM_DPICHANGED` is in flight.
                assert!(win.scale_factor() > 0.0);
                super::ignore(win.is_resizable());
                *new_inner_size.lock().unwrap_or_else(|e| e.into_inner()) =
                    PhysicalSize::new(500, 360);
                let mut nested = WINDOWPOS {
                    hwnd: win.hwnd(),
                    x: 50,
                    y: 50,
                    cx: 500,
                    cy: 360,
                    flags: SWP_NOZORDER | SWP_NOACTIVATE,
                    ..Default::default()
                };
                let nested_lp = LPARAM((&raw mut nested).expose_provenance() as isize);
                // SAFETY: `nested` remains live on this stack during synchronous `SendMessageW`.
                super::ignore(SendMessageW(
                    win.hwnd(),
                    WM_WINDOWPOSCHANGING,
                    Some(WPARAM(0)),
                    Some(nested_lp),
                ));
            }
        });
    }

    let mut suggested = RECT { left: 50, top: 50, right: 550, bottom: 450 };
    let dpi_wparam = WPARAM(((new_dpi << 16) | new_dpi) as usize);
    let dpi_lparam = LPARAM((&raw mut suggested).expose_provenance() as isize);
    // SAFETY: `suggested` remains live on this stack during synchronous `WM_DPICHANGED`.
    super::ignore(unsafe {
        SendMessageW(win.hwnd(), WM_DPICHANGED, Some(dpi_wparam), Some(dpi_lparam))
    });

    assert!(
        (seen_scale.get().expect("ScaleFactorChanged dispatched") - expected_scale).abs()
            < f64::EPSILON
    );
    assert!((win.scale_factor() - expected_scale).abs() < f64::EPSILON);
}

#[test]
fn event_loop_runner_drains_events_buffered_during_redraw_requested_and_about_to_wait() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use crate::event::WindowEvent;
    use crate::window::WindowId;

    use super::event_loop::{EventLoopRunner, InternalEvent};

    let runner = Rc::new(EventLoopRunner::new());
    let log = RefCell::new(Vec::<&'static str>::new());
    let sent_init = Cell::new(false);
    let sent_wait = Cell::new(false);
    let _guard = TestHandlerGuard(&runner);

    // SAFETY: `_guard` clears the handler before `runner`, `log`, `sent_init`, and `sent_wait` drop.
    unsafe {
        runner.set_event_handler(|event| match event {
            InternalEvent::NewEvents(_) => {
                log.borrow_mut().push("new_events");
                if !sent_init.replace(true) {
                    runner.send_event(InternalEvent::WindowEvent {
                        window_id: WindowId(1),
                        event: WindowEvent::Focused(true),
                    });
                }
            }
            InternalEvent::Resumed => {
                log.borrow_mut().push("resumed");
                runner.send_event(InternalEvent::WindowEvent {
                    window_id: WindowId(1),
                    event: WindowEvent::Focused(false),
                });
            }
            InternalEvent::WindowEvent { event: WindowEvent::RedrawRequested, .. } => {
                log.borrow_mut().push("redraw");
                // Nested `RedrawRequested` while `should_buffer()` must not panic.
                runner.send_event(InternalEvent::WindowEvent {
                    window_id: WindowId(1),
                    event: WindowEvent::RedrawRequested,
                });
                runner.send_event(InternalEvent::WindowEvent {
                    window_id: WindowId(1),
                    event: WindowEvent::Moved(PhysicalPosition::new(10, 20)),
                });
            }
            InternalEvent::WindowEvent { event: WindowEvent::Focused(true), .. } => {
                log.borrow_mut().push("focused_in");
            }
            InternalEvent::WindowEvent { event: WindowEvent::Focused(false), .. } => {
                log.borrow_mut().push("focused_out");
            }
            InternalEvent::WindowEvent { event: WindowEvent::Moved(_), .. } => {
                log.borrow_mut().push("moved");
            }
            InternalEvent::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                log.borrow_mut().push("close_req");
            }
            InternalEvent::AboutToWait => {
                log.borrow_mut().push("about_to_wait");
                if !sent_wait.replace(true) {
                    runner.send_event(InternalEvent::WindowEvent {
                        window_id: WindowId(1),
                        event: WindowEvent::CloseRequested,
                    });
                }
            }
            InternalEvent::LoopExiting => {
                log.borrow_mut().push("exiting");
            }
            _ => {}
        });
    }

    runner.wakeup();
    assert_eq!(*log.borrow(), vec!["new_events", "focused_in", "resumed", "focused_out"]);

    runner.send_event(InternalEvent::WindowEvent {
        window_id: WindowId(1),
        event: WindowEvent::RedrawRequested,
    });
    assert_eq!(
        *log.borrow(),
        vec!["new_events", "focused_in", "resumed", "focused_out", "redraw", "moved"]
    );

    runner.prepare_wait();
    assert_eq!(
        *log.borrow(),
        vec![
            "new_events",
            "focused_in",
            "resumed",
            "focused_out",
            "redraw",
            "moved",
            "about_to_wait",
            "close_req",
        ]
    );

    runner.loop_destroyed();
    assert_eq!(log.borrow().last().copied(), Some("exiting"));
    assert!(runner.take_panic_error().is_ok());
}

#[test]
fn keyboard_layout_cache_and_builder_dispatch_without_holding_cache_lock_across_win32() {
    use std::cell::RefCell;
    use std::sync::Arc;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        PostMessageW, SendMessageW, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
    };

    use crate::event::{ElementState, WindowEvent};
    use crate::window::WindowAttributes;

    use super::keyboard::layout::{LayoutCache, layout_cache};
    use super::keyboard::warm_keyboard_layout;

    // SAFETY: `GetCurrentThreadId` takes no arguments.
    let tid = unsafe { GetCurrentThreadId() };
    warm_keyboard_layout(tid);
    let first = LayoutCache::current_layout();
    let second = LayoutCache::current_layout();
    assert_ne!(first.hkl, 0);
    assert!(Arc::ptr_eq(&first, &second));
    assert!(layout_cache().try_lock().is_ok());
    super::ignore(LayoutCache::current_mods());
    assert!(layout_cache().try_lock().is_ok());

    let mut lp = TestWin32Loop::new();
    let win = lp.create_window(WindowAttributes::default());
    let states = RefCell::new(Vec::<ElementState>::new());
    let _guard = TestHandlerGuard(&lp.active.runner_shared);

    // SAFETY: `_guard` clears the handler before `win` and `states` drop.
    unsafe {
        lp.active.runner_shared.set_event_handler(|event| {
            if let super::event_loop::InternalEvent::WindowEvent {
                event: WindowEvent::KeyboardInput { event, .. },
                ..
            } = event
            {
                assert!(
                    layout_cache().try_lock().is_ok(),
                    "layout_cache must never be held during KeyboardInput dispatch"
                );
                assert_ne!(LayoutCache::current_layout().hkl, 0);
                super::ignore(LayoutCache::current_mods());
                states.borrow_mut().push(event.state);
            }
        });
    }

    let down_lp = LPARAM(0x001E_0001);
    let up_lp = LPARAM((0xC01E_0001u32 as i32) as isize);
    // Queue `WM_CHAR` before synchronous `WM_KEYDOWN` so `KeyEventBuilder` takes the paired
    // `WM_KEYDOWN` -> `WM_CHAR` path, then pump to exercise `LayoutCache::current_layout()` in
    // `WM_CHAR` as well as `WM_KEYUP`.
    // SAFETY: posts/sends keyboard messages to the live test HWND owned by this thread.
    unsafe {
        super::ignore(PostMessageW(
            Some(win.hwnd()),
            WM_CHAR,
            WPARAM('a' as usize),
            down_lp,
        ));
        super::ignore(SendMessageW(
            win.hwnd(),
            WM_KEYDOWN,
            Some(WPARAM(usize::from(VK_A.0))),
            Some(down_lp),
        ));
    }
    lp.pump_messages();
    // SAFETY: sends synchronous `WM_KEYUP` to the live test HWND owned by this thread.
    unsafe {
        super::ignore(SendMessageW(
            win.hwnd(),
            WM_KEYUP,
            Some(WPARAM(usize::from(VK_A.0))),
            Some(up_lp),
        ));
    }

    assert!(states.borrow().contains(&ElementState::Pressed));
    assert!(states.borrow().contains(&ElementState::Released));
    assert!(layout_cache().try_lock().is_ok());
}

#[test]
fn cursor_visibility_and_destroyed_window_grab_never_block_background_caller() {
    use std::sync::{Arc, mpsc};
    use std::thread;
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

    use crate::backend::WindowBackend;
    use crate::event_loop::ExternalError;
    use crate::window::{CursorGrabMode, WindowAttributes};

    let mut lp = TestWin32Loop::new();
    let win = Arc::new(lp.create_window(WindowAttributes::default()));

    // 1. Fire-and-forget `set_cursor_visible` never blocks when UI thread is not pumping.
    let (vis_tx, vis_rx) = mpsc::channel();
    let win_vis = Arc::clone(&win);
    let t_vis = thread::spawn(move || {
        win_vis.set_cursor_visible(false);
        win_vis.set_cursor_visible(true);
        super::ignore(vis_tx.send(()));
    });
    vis_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("set_cursor_visible must not block background caller");
    t_vis.join().expect("cursor visibility worker panicked");

    // 2. Destroyed HWND immediately returns `Err(ExternalError::Ignored)` from background thread.
    // SAFETY: destroys `win.hwnd()` synchronously on its owning UI thread (`WM_NCDESTROY`).
    super::ignore(unsafe { DestroyWindow(win.hwnd()) });
    let (grab_tx, grab_rx) = mpsc::channel();
    let win_grab = Arc::clone(&win);
    let t_grab = thread::spawn(move || {
        super::ignore(grab_tx.send(win_grab.set_cursor_grab(CursorGrabMode::Confined)));
    });
    let destroyed_res = grab_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("destroyed window set_cursor_grab must not block background caller");
    assert!(matches!(destroyed_res, Err(ExternalError::Ignored)));
    t_grab.join().expect("destroyed grab worker panicked");

    // 3. Live HWND whose event loop has closed immediately rejects off-thread grab cleanly.
    let win2 = Arc::new(lp.create_window(WindowAttributes::default()));
    super::event_loop::close_exec_queue(&lp.active.exec_tasks);
    let (closed_tx, closed_rx) = mpsc::channel();
    let win2_bg = Arc::clone(&win2);
    let t_closed = thread::spawn(move || {
        super::ignore(closed_tx.send(win2_bg.set_cursor_grab(CursorGrabMode::Confined)));
    });
    let closed_res = closed_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("closed-loop set_cursor_grab must not block background caller");
    assert!(matches!(closed_res, Err(ExternalError::Ignored)));
    t_closed.join().expect("closed-loop grab worker panicked");
}

#[test]
fn concurrent_shutdown_cancels_queued_tasks_before_exit_callbacks_without_hanging() {
    use std::cell::Cell;
    use std::sync::{Arc, Barrier, mpsc};
    use std::thread;

    use crate::backend::WindowBackend;
    use crate::event_loop::ExternalError;
    use crate::window::{CursorGrabMode, WindowAttributes};

    // 1. A task queued before shutdown is cancelled BEFORE `LoopExiting` runs so joining the
    //    blocked worker inside an exit callback never deadlocks.
    let mut lp = TestWin32Loop::new();
    let win = Arc::new(lp.create_window(WindowAttributes::default()));
    let (done_tx, done_rx) = mpsc::channel();
    let win_bg = Arc::clone(&win);
    let worker = thread::spawn(move || {
        super::ignore(done_tx.send(win_bg.set_cursor_grab(CursorGrabMode::Confined)));
    });
    let deadline = now() + Duration::from_secs(3);
    loop {
        let queued = lp
            .active
            .exec_tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|q| !q.is_empty());
        if queued {
            break;
        }
        assert!(now() < deadline, "timed out waiting for background grab task to enqueue");
        thread::yield_now();
    }

    let exited_cleanly = Cell::new(false);
    {
        let _guard = TestHandlerGuard(&lp.active.runner_shared);
        // SAFETY: `_guard` clears the handler before `done_rx` and `exited_cleanly` drop.
        unsafe {
            lp.active.runner_shared.set_event_handler(|event| {
                if matches!(event, super::event_loop::InternalEvent::LoopExiting) {
                    let res = done_rx
                        .recv_timeout(Duration::from_secs(3))
                        .expect("queued grab task must wake before LoopExiting");
                    assert!(matches!(res, Err(ExternalError::Ignored)));
                    exited_cleanly.set(true);
                }
            });
        }
        // Mirror `Win32EventLoop::run_app_dyn`: close exec queue strictly BEFORE `loop_destroyed()`.
        super::event_loop::close_exec_queue(&lp.active.exec_tasks);
        lp.active.runner_shared.loop_destroyed();
    }
    assert!(exited_cleanly.get(), "LoopExiting callback must observe cancelled worker");
    worker.join().expect("shutdown worker panicked");

    // 2. Concurrent worker storm racing `execute_in_thread_checked` and `set_cursor_grab` against
    //    `close_exec_queue` always terminates cleanly with zero hangs.
    let mut lp2 = TestWin32Loop::new();
    let win2 = Arc::new(lp2.create_window(WindowAttributes::default()));
    let exec = lp2.active.create_thread_executor();
    let barrier = Arc::new(Barrier::new(5));
    let (storm_tx, storm_rx) = mpsc::channel();
    let mut threads = Vec::with_capacity(4);
    for _ in 0..4 {
        let b = Arc::clone(&barrier);
        let w = Arc::clone(&win2);
        let ex = exec.clone();
        let tx = storm_tx.clone();
        threads.push(thread::spawn(move || {
            b.wait();
            for _ in 0..32 {
                if !ex.execute_in_thread_checked(|| {}) {
                    break;
                }
                if matches!(w.set_cursor_grab(CursorGrabMode::Confined), Err(ExternalError::Ignored)) {
                    break;
                }
            }
            super::ignore(tx.send(()));
        }));
    }
    drop(storm_tx);
    barrier.wait();
    lp2.pump_messages();
    lp2.pump_messages();
    super::event_loop::close_exec_queue(&lp2.active.exec_tasks);
    for _ in 0..4 {
        storm_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("concurrent shutdown worker must not hang");
    }
    for t in threads {
        t.join().expect("concurrent shutdown storm worker panicked");
    }
}
#[test]
fn drain_exec_queue_preserves_fifo_order_across_nested_dispatch() {
    use std::sync::{Arc, Mutex};
    let tasks = super::event_loop::new_exec_queue();
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let (tasks_a, order_a, order_b, order_c) =
        (Arc::clone(&tasks), Arc::clone(&order), Arc::clone(&order), Arc::clone(&order));
    {
        let mut guard = tasks.lock().unwrap_or_else(|e| e.into_inner());
        let q = guard.as_mut().expect("open exec queue");
        q.push_back((1, Box::new(move || {
            order_a.lock().unwrap_or_else(|e| e.into_inner()).push("A");
            tasks_a.lock().unwrap_or_else(|e| e.into_inner()).as_mut().unwrap().push_back((
                3,
                Box::new(move || order_c.lock().unwrap_or_else(|e| e.into_inner()).push("C")),
            ));
            super::event_loop::drain_exec_queue(&tasks_a);
        })));
        q.push_back((2, Box::new(move || order_b.lock().unwrap_or_else(|e| e.into_inner()).push("B"))));
    }
    super::event_loop::drain_exec_queue(&tasks);
    assert_eq!(*order.lock().unwrap_or_else(|e| e.into_inner()), vec!["A", "B", "C"]);
}
