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
use super::keyboard::surrogate::{SurrogateAssembler, TranslatedRing, keyed_char_is_text};
use super::should_def_window_proc_syskeydown;
use super::show_plan::{ApplyDiffShowPlan, MaximizeAction, plan_apply_diff_show};
use super::state::WindowFlags;
use super::window::{force_window_active, pack_points};
use super::wndproc::should_refit_maximized_on_dpi_change;

fn feed_bare(units: &[usize], ime_composing: bool) -> Vec<Option<String>> {
    let mut asm = SurrogateAssembler::default();
    units.iter().map(|&u| asm.bare_char_text(u, ime_composing)).collect()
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
    let mut high = vec![0xd83d];
    assert!(!asm.resolve(&mut high));
    assert_eq!(asm.pending(), Some(0xd83d));
    let mut empty = Vec::new();
    assert!(!asm.resolve(&mut empty));
    assert_eq!(asm.pending(), Some(0xd83d));
    assert_eq!(asm.bare_char_text(0xde00, false), s("😀"));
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

    use crate::backend::PlatformWindowHandle;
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
