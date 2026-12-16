use rune_win32::Win32::Foundation::RECT;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
};

use super::{outer_size_for_content, plan_window_pos};
use crate::ResizeAnchor;

const WORK_AREA: [i32; 4] = [0, 0, 1920, 1040]; // 1080p display with 40 px bottom taskbar
const NO_MIN: (i32, i32) = (0, 0);
const BASE_FLAGS: u32 = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER;

#[test]
fn bottom_anchored_resize_moves_and_resizes_atomically_in_one_set_window_pos() {
    let current = [660, 740, 600, 260]; // bottom = 1000
    // Growing by 140 px moves y up by 140 px and sets neither SWP_NOMOVE nor SWP_NOSIZE.
    let grow = plan_window_pos(current, Some((600, 400)), NO_MIN, false, WORK_AREA, ResizeAnchor::Bottom, None);
    assert_eq!((grow.x, grow.y, grow.cx, grow.cy), (660, 600, 600, 400));
    assert_eq!(grow.y + grow.cy, 1000, "bottom edge stays pinned");
    assert!(grow.moved && grow.resized);
    assert_eq!(grow.flags, BASE_FLAGS, "atomic move+resize omits both SWP_NOMOVE and SWP_NOSIZE");

    // Shrinking moves y down while keeping bottom at 1000.
    let shrink = plan_window_pos(current, Some((600, 120)), NO_MIN, false, WORK_AREA, ResizeAnchor::Bottom, None);
    assert_eq!((shrink.x, shrink.y, shrink.cx, shrink.cy), (660, 880, 600, 120));
    assert_eq!(shrink.y + shrink.cy, 1000);
    assert_eq!(shrink.flags, BASE_FLAGS);
}

#[test]
fn top_left_default_keeps_swp_nomove_when_window_stays_inside_work_area() {
    let current = [100, 120, 500, 300];
    let grow = plan_window_pos(current, Some((500, 450)), NO_MIN, false, WORK_AREA, ResizeAnchor::TopLeft, None);
    assert_eq!((grow.x, grow.y, grow.cx, grow.cy), (100, 120, 500, 450));
    assert!(!grow.moved && grow.resized);
    assert_eq!(grow.flags, BASE_FLAGS | SWP_NOMOVE);

    // Growing past the work-area bottom lifts the window atomically in the same SetWindowPos.
    let clamped = plan_window_pos(current, Some((500, 980)), NO_MIN, false, WORK_AREA, ResizeAnchor::TopLeft, None);
    assert_eq!((clamped.x, clamped.y, clamped.cx, clamped.cy), (100, 60, 500, 980));
    assert!(clamped.moved && clamped.resized);
    assert_eq!(clamped.flags, BASE_FLAGS);
}

#[test]
fn oversized_resize_clamps_to_work_area_and_respects_min_outer() {
    let current = [100, 120, 500, 300];
    let tall = plan_window_pos(current, Some((900, 1600)), (320, 240), false, WORK_AREA, ResizeAnchor::TopLeft, None);
    assert_eq!((tall.x, tall.y, tall.cx, tall.cy), (100, 0, 900, 1040));
    assert!(tall.moved && tall.resized);

    // When work area is smaller than min_outer, min_outer wins instead of shrinking past minimum.
    let tiny_work = [0, 48, 400, 300];
    let floored = plan_window_pos([20, 60, 350, 250], Some((800, 700)), (480, 360), false, tiny_work, ResizeAnchor::TopLeft, None);
    assert_eq!((floored.x, floored.y, floored.cx, floored.cy), (0, 48, 480, 360));
}

#[test]
fn unchanged_size_and_position_is_a_noop_and_center_only_sets_swp_nosize() {
    let current = [100, 120, 500, 300];
    let same = plan_window_pos(current, Some((500, 300)), NO_MIN, false, WORK_AREA, ResizeAnchor::Bottom, None);
    assert!(!same.moved && !same.resized);
    assert_eq!(same.flags, BASE_FLAGS | SWP_NOMOVE | SWP_NOSIZE);

    let centered = plan_window_pos(current, None, NO_MIN, true, WORK_AREA, ResizeAnchor::Bottom, None);
    assert!(centered.moved && !centered.resized);
    assert_eq!((centered.x, centered.y, centered.cx, centered.cy), (710, 185, 500, 300));
    assert_eq!(centered.flags, BASE_FLAGS | SWP_NOSIZE);
}

#[test]
fn outer_size_for_content_adds_non_client_borders_at_dpi_scale() {
    // Borderless window (0 borders) at 150% DPI.
    let bare = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    assert_eq!(outer_size_for_content((600.0, 200.0), 1.5, bare), (900, 300));

    // Custom titlebar frame (0 top inset, 11 px sides/bottom at 150% DPI).
    let custom = RECT { left: 11, top: 0, right: 11, bottom: 11 };
    assert_eq!(outer_size_for_content((600.0, 200.0), 1.5, custom), (922, 311));

    // Standard Win32 frame at 100% DPI.
    let standard = RECT { left: 8, top: 31, right: 8, bottom: 8 };
    assert_eq!(outer_size_for_content((600.0, 200.0), 1.0, standard), (616, 239));
}

#[test]
fn aspect_ratio_preserves_content_ratio_with_win32_non_client_borders() {
    // Standard Win32 frame (16 px horizontal, 39 px vertical) on 1920x1040 work area.
    let chrome = (16.0, 39.0);
    let aspect = Some(crate::window::frame::AspectConstraint { ratio: (9.0, 19.5), chrome });
    let plan = plan_window_pos(
        [100, 100, 376, 819],
        Some((916, 1989)), // 900x1950 content + borders
        (216, 239),
        false,
        WORK_AREA,
        ResizeAnchor::TopLeft,
        aspect,
    );
    assert_eq!(plan.cy, 1040, "outer height clamps to rcWork");
    let cw = (plan.cx - 16) as f32;
    let ch = (plan.cy - 39) as f32;
    assert_eq!(ch, 1001.0);
    let expected_cw = (1001.0_f64 * 9.0 / 19.5).round() as f32;
    assert_eq!(cw, expected_cw);
    assert!(((cw / ch) - (9.0 / 19.5)).abs() < 2e-3, "content ratio drift: {cw}/{ch}");
}

#[test]
fn plan_outer_frame_converts_logical_points_and_sets_swp_flags_atomically() {
    use super::plan_outer_frame;

    // Atomic move + resize at 150% DPI onto a negative secondary monitor origin.
    let current = [100, 120, 900, 600];
    let moved_resized = plan_outer_frame(current, (-400.0, 80.0), (800.0, 600.0), 1.5);
    assert_eq!((moved_resized.x, moved_resized.y, moved_resized.cx, moved_resized.cy), (-600, 120, 1200, 900));
    assert!(moved_resized.moved && moved_resized.resized);
    assert_eq!(moved_resized.flags, BASE_FLAGS);

    // Move only sets SWP_NOSIZE.
    let move_only = plan_outer_frame([150, 300, 1200, 900], (200.0, 200.0), (800.0, 600.0), 1.5);
    assert_eq!((move_only.x, move_only.y, move_only.cx, move_only.cy), (300, 300, 1200, 900));
    assert!(move_only.moved && !move_only.resized);
    assert_eq!(move_only.flags, BASE_FLAGS | SWP_NOSIZE);

    // Resize only sets SWP_NOMOVE.
    let resize_only = plan_outer_frame([150, 300, 1200, 900], (100.0, 200.0), (1000.0, 700.0), 1.5);
    assert_eq!((resize_only.x, resize_only.y, resize_only.cx, resize_only.cy), (150, 300, 1500, 1050));
    assert!(!resize_only.moved && resize_only.resized);
    assert_eq!(resize_only.flags, BASE_FLAGS | SWP_NOMOVE);

    // Identical round-trip is a no-op with both SWP_NOMOVE and SWP_NOSIZE.
    let same = plan_outer_frame([150, 300, 1200, 900], (100.0, 200.0), (800.0, 600.0), 1.5);
    assert!(!same.moved && !same.resized);
    assert_eq!(same.flags, BASE_FLAGS | SWP_NOMOVE | SWP_NOSIZE);

    // Tiny fractional size still floors to 1x1 physical pixel; invalid scale falls back to 1.0.
    let tiny = plan_outer_frame([0, 0, 500, 400], (10.0, 20.0), (0.1, 0.2), 0.0);
    assert_eq!((tiny.x, tiny.y, tiny.cx, tiny.cy), (10, 20, 1, 1));
}

#[test]
fn plan_win32_restore_preserves_maximized_and_normal_placements() {
    use super::{Win32RestoreAction, placement_restores_to_maximized, plan_win32_restore};
    use rune_win32::Win32::UI::WindowsAndMessaging::{WPF_RESTORETOMAXIMIZED, WPF_SETMINPOSITION};

    // Placement flag check requires both iconic state and WPF_RESTORETOMAXIMIZED.
    assert!(placement_restores_to_maximized(true, WPF_RESTORETOMAXIMIZED));
    assert!(placement_restores_to_maximized(true, WPF_RESTORETOMAXIMIZED | WPF_SETMINPOSITION));
    assert!(!placement_restores_to_maximized(true, 0));
    assert!(!placement_restores_to_maximized(true, WPF_SETMINPOSITION));
    assert!(!placement_restores_to_maximized(false, WPF_RESTORETOMAXIMIZED));

    // Minimized from maximized or normal while still iconic -> single SW_RESTORE.
    assert_eq!(plan_win32_restore(true, false, true), Win32RestoreAction::Restore);
    assert_eq!(plan_win32_restore(true, false, false), Win32RestoreAction::Restore);
    assert_eq!(plan_win32_restore(true, true, true), Win32RestoreAction::Restore);

    // Non-minimized normal or maximized windows never receive SW_RESTORE.
    assert_eq!(plan_win32_restore(false, false, false), Win32RestoreAction::None);
    assert_eq!(plan_win32_restore(false, true, false), Win32RestoreAction::None);

    // Hidden+minimized-from-maximized tray reopen: if OrderIn's SW_SHOWNOACTIVATE already
    // unminimized the cloaked HWND to normal bounds, restore maximized placement once.
    assert_eq!(plan_win32_restore(false, false, true), Win32RestoreAction::Maximize);
    // Already zoomed after OrderIn -> no redundant ShowWindow.
    assert_eq!(plan_win32_restore(false, true, true), Win32RestoreAction::None);
}

#[allow(unsafe_code)]
fn create_hidden_test_hwnd(
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    owner: rune_win32::Win32::Foundation::HWND,
) -> rune_win32::Win32::Foundation::HWND {
    use rune_win32::Win32::UI::WindowsAndMessaging::{CreateWindowExW, IsWindowVisible};
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: system STATIC class with no WS_VISIBLE; never shown and destroyed by the test on
    // the same thread.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            std::ptr::null(),
            style,
            x,
            y,
            width,
            height,
            owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!hwnd.is_null(), "CreateWindowExW failed");
    // SAFETY: `hwnd` is a live window just created on this thread.
    assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0, "test window must remain hidden");
    hwnd
}

#[test]
#[allow(unsafe_code)]
fn destroyed_and_null_hwnd_placement_rects_return_none_without_panicking() {
    use super::hwnd_placement_rects;
    use super::super::is_live_hwnd;
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, WS_OVERLAPPEDWINDOW, WS_POPUP,
    };

    // Null handle is neither live nor queryable.
    let null = std::ptr::null_mut();
    assert!(!is_live_hwnd(null));
    assert_eq!(hwnd_placement_rects(null), None);

    // Borderless hidden popup: live returns exact origin and client size; destroyed returns None.
    let popup = create_hidden_test_hwnd(WS_POPUP, 120, 140, 200, 150, null);
    assert!(is_live_hwnd(popup));
    assert_eq!(hwnd_placement_rects(popup), Some(((120, 140), (120, 140), (200, 150))));
    // SAFETY: destroys the test window owned by this thread.
    assert_ne!(unsafe { DestroyWindow(popup) }, 0, "DestroyWindow(popup) failed");
    assert!(!is_live_hwnd(popup));
    assert_eq!(hwnd_placement_rects(popup), None);

    // Decorated hidden overlapped window: client origin sits inside/at outer origin while live,
    // and returns None cleanly after destruction.
    let framed = create_hidden_test_hwnd(WS_OVERLAPPEDWINDOW, 80, 90, 320, 240, null);
    assert!(is_live_hwnd(framed));
    let (outer, inner, size) = hwnd_placement_rects(framed).expect("live framed HWND has rects");
    assert_eq!(outer, (80, 90));
    assert!(inner.0 >= outer.0 && inner.1 >= outer.1, "client origin {inner:?} inside outer {outer:?}");
    assert!(size.0 > 0 && size.1 > 0 && size.0 <= 320 && size.1 <= 240, "unexpected client size {size:?}");
    // SAFETY: destroys the test window owned by this thread.
    assert_ne!(unsafe { DestroyWindow(framed) }, 0, "DestroyWindow(framed) failed");
    assert!(!is_live_hwnd(framed));
    assert_eq!(hwnd_placement_rects(framed), None);

    // Owner-cascade destruction: destroying an owner HWND invalidates owned popup HWNDs even
    // while another handle still holds the old HWND value.
    let owner = create_hidden_test_hwnd(WS_POPUP, 40, 50, 100, 100, null);
    let owned = create_hidden_test_hwnd(WS_POPUP, 60, 70, 90, 80, owner);
    assert!(is_live_hwnd(owner) && is_live_hwnd(owned));
    assert_eq!(hwnd_placement_rects(owned), Some(((60, 70), (60, 70), (90, 80))));
    // SAFETY: destroys the owner test window, cascading to `owned` on this thread.
    assert_ne!(unsafe { DestroyWindow(owner) }, 0, "DestroyWindow(owner) failed");
    assert!(!is_live_hwnd(owner));
    assert!(!is_live_hwnd(owned));
    assert_eq!(hwnd_placement_rects(owned), None);
}

#[test]
#[allow(unsafe_code)]
fn borderless_with_ws_caption_keeps_exact_400x300_placement_and_restore_size() {
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_BORDER, WS_CAPTION, WS_CLIPSIBLINGS, WS_EX_APPWINDOW,
        WS_EX_WINDOWEDGE, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SIZEBOX, WS_SYSMENU,
    };

    use super::super::frame::restored_borders;
    use super::{apply_hwnd_frame, restore_hwnd_frame};

    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let base_style = WS_CAPTION | WS_BORDER | WS_CLIPSIBLINGS | WS_SYSMENU;
    let resizable_style = base_style | WS_SIZEBOX | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
    let ex_style = WS_EX_WINDOWEDGE | WS_EX_APPWINDOW;

    for style in [resizable_style, base_style] {
        // SAFETY: hidden system `STATIC` HWND owned and destroyed by this test on this thread.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class.as_ptr(),
                std::ptr::null(),
                style,
                60,
                60,
                400,
                300,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed");

        for dpi in [96u32, 144u32] {
            let b = restored_borders(hwnd, dpi, false);
            assert_eq!((b.left, b.top, b.right, b.bottom), (0, 0, 0, 0), "dpi={dpi} style={style:#x}");
        }
        let dec = restored_borders(hwnd, 96, true);
        assert!(
            dec.left + dec.right > 0 && dec.top + dec.bottom > 0,
            "decorated policy must still report non-client borders for style={style:#x}",
        );

        // SAFETY: `hwnd` is a live top-level window owned by this thread.
        let restored = unsafe { restore_hwnd_frame(hwnd, false) }
            .expect("restore_hwnd_frame succeeded");
        assert_eq!(restored.1, (400, 300), "style={style:#x}");

        // SAFETY: `hwnd` is a live top-level window owned by this thread.
        let (plan, was_zoomed) = unsafe {
            apply_hwnd_frame(
                hwnd,
                1.0,
                false,
                Some((80.0, 80.0)),
                Some((400.0, 300.0)),
                (100.0, 100.0),
                false,
                ResizeAnchor::TopLeft,
                None,
            )
        }
        .expect("apply_hwnd_frame succeeded");
        assert!(!was_zoomed);
        assert_eq!((plan.cx, plan.cy), (400, 300), "style={style:#x}");
        assert_eq!(plan.content_size, Some((400.0, 300.0)), "style={style:#x}");

        // SAFETY: `hwnd` is a live top-level window owned by this thread.
        let (dec_plan, _) = unsafe {
            apply_hwnd_frame(
                hwnd,
                1.0,
                true,
                Some((80.0, 80.0)),
                Some((400.0, 300.0)),
                (100.0, 100.0),
                false,
                ResizeAnchor::TopLeft,
                None,
            )
        }
        .expect("decorated apply_hwnd_frame succeeded");
        assert!(dec_plan.cx > 400 && dec_plan.cy > 300, "style={style:#x}");

        // SAFETY: destroys the test HWND created above on this thread.
        assert_ne!(unsafe { DestroyWindow(hwnd) }, 0, "DestroyWindow failed");
    }
}

#[test]
fn plan_window_pos_with_origin_moves_and_resizes_atomically_and_clamps_to_work_area() {
    use super::plan_window_pos_with_origin;

    let current = [100, 100, 400, 300];
    let plan = plan_window_pos_with_origin(
        current,
        Some((700, 400)),
        Some((800, 600)),
        NO_MIN,
        false,
        WORK_AREA,
        ResizeAnchor::BottomRight,
        None,
    );
    assert_eq!((plan.x, plan.y, plan.cx, plan.cy), (700, 400, 800, 600));
    assert!(plan.moved && plan.resized);
    assert_eq!(plan.flags, BASE_FLAGS, "neither SWP_NOMOVE nor SWP_NOSIZE when both change");

    // Overflow clamps inside 1920x1040 work area.
    let clamped = plan_window_pos_with_origin(
        current,
        Some((1600, 800)),
        Some((800, 600)),
        NO_MIN,
        false,
        WORK_AREA,
        ResizeAnchor::TopLeft,
        None,
    );
    assert_eq!((clamped.x, clamped.y, clamped.cx, clamped.cy), (1120, 440, 800, 600));

    // Negative secondary monitor coordinates are preserved.
    let left_work = [-1920, 0, 1920, 1040];
    let secondary = plan_window_pos_with_origin(
        current,
        Some((-1200, 120)),
        Some((600, 400)),
        NO_MIN,
        false,
        left_work,
        ResizeAnchor::TopLeft,
        None,
    );
    assert_eq!((secondary.x, secondary.y, secondary.cx, secondary.cy), (-1200, 120, 600, 400));

    // No-op move+resize to current frame sets both SWP_NOMOVE and SWP_NOSIZE.
    let noop = plan_window_pos_with_origin(
        current,
        Some((100, 100)),
        Some((400, 300)),
        NO_MIN,
        false,
        WORK_AREA,
        ResizeAnchor::TopLeft,
        None,
    );
    assert!(!noop.moved && !noop.resized);
    assert_eq!(noop.flags, BASE_FLAGS | SWP_NOMOVE | SWP_NOSIZE);
}

#[test]
fn unmaximize_helpers_strip_only_ws_maximize_and_add_framechanged() {
    use super::{pack_wm_size_lparam, strip_maximize_style, swp_flags_for_unmaximize};
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        SWP_FRAMECHANGED, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
    };

    // Clears WS_MAXIMIZE while preserving all other style bits, including WS_VISIBLE and WS_POPUP.
    let framed_hidden = (WS_OVERLAPPEDWINDOW | WS_MAXIMIZE) as isize;
    assert_eq!(strip_maximize_style(framed_hidden), WS_OVERLAPPEDWINDOW as isize);

    let framed_visible = (WS_OVERLAPPEDWINDOW | WS_VISIBLE | WS_MAXIMIZE) as isize;
    assert_eq!(strip_maximize_style(framed_visible), (WS_OVERLAPPEDWINDOW | WS_VISIBLE) as isize);

    // Bit 31 (WS_POPUP = 0x8000_0000) stays intact even if sign-extended in `isize`.
    let popup_max = ((WS_POPUP | WS_MAXIMIZE) as i32) as isize;
    let stripped_popup = strip_maximize_style(popup_max);
    assert_eq!(stripped_popup as u32 & WS_MAXIMIZE, 0);
    assert_ne!(stripped_popup as u32 & WS_POPUP, 0);

    // SWP_FRAMECHANGED is added iff `was_zoomed`, always preserving non-activating flags.
    assert_eq!(swp_flags_for_unmaximize(BASE_FLAGS, false), BASE_FLAGS);
    assert_eq!(swp_flags_for_unmaximize(BASE_FLAGS, true), BASE_FLAGS | SWP_FRAMECHANGED);
    let nomove = BASE_FLAGS | SWP_NOMOVE;
    assert_eq!(swp_flags_for_unmaximize(nomove, true), nomove | SWP_FRAMECHANGED);

    // WM_SIZE LPARAM packing: LOWORD = width, HIWORD = height, clamped to [0, u16::MAX].
    let packed = pack_wm_size_lparam(1280, 720) as u32;
    assert_eq!((packed & 0xffff, (packed >> 16) & 0xffff), (1280, 720));
    let clamped_neg = pack_wm_size_lparam(-10, -20) as u32;
    assert_eq!((clamped_neg & 0xffff, (clamped_neg >> 16) & 0xffff), (0, 0));
    let clamped_hi = pack_wm_size_lparam(i32::MAX, i32::MAX) as u32;
    assert_eq!((clamped_hi & 0xffff, (clamped_hi >> 16) & 0xffff), (u32::from(u16::MAX), u32::from(u16::MAX)));
}

#[allow(unsafe_code)]
mod zoomed_hwnd_tests {
    use std::cell::{Cell, RefCell};

    use rune_win32::Win32::Foundation::{HWND, RECT};
    use rune_win32::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, SetActiveWindow};
    use rune_win32::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GetClientRect, GetWindowRect, IsWindowVisible, IsZoomed, SIZE_RESTORED,
        SW_SHOWMAXIMIZED, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
        SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, WA_INACTIVE,
        WINDOWPOS, WM_ACTIVATE, WM_NCCALCSIZE, WM_NCDESTROY, WM_SHOWWINDOW, WM_SIZE,
        WM_WINDOWPOSCHANGED, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_POPUP,
    };

    use super::super::{
        apply_hwnd_frame, notify_restored_size, resize_hwnd_no_activate, set_hwnd_outer_frame,
    };
    use super::create_hidden_test_hwnd;
    use crate::ResizeAnchor;

    const PROBE_SUBCLASS_ID: usize = 0x5255_4e50;
    const NORMAL_RECT: [i32; 4] = [30, 40, 220, 160];

    #[derive(Default)]
    struct Probe {
        show_window_events: Cell<usize>,
        activate_events: Cell<usize>,
        nccalcsize_events: Cell<usize>,
        windowpos_rects: RefCell<Vec<[i32; 4]>>,
        wm_size_events: RefCell<Vec<(usize, u32, u32)>>,
    }

    unsafe extern "system" fn probe_subclass(
        hwnd: HWND,
        msg: u32,
        wparam: usize,
        lparam: isize,
        id: usize,
        data: usize,
    ) -> isize {
        if msg == WM_NCDESTROY {
            // SAFETY: removes this test subclass before destruction finishes.
            unsafe {
                RemoveWindowSubclass(hwnd, Some(probe_subclass), id);
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            }
        }
        // SAFETY: `data` points to `ObservedHwnd::probe` (`Box<Probe>`), which outlives this
        // subclass because `Drop` removes the subclass before `probe` is dropped.
        let probe = unsafe { &*(data as *const Probe) };
        match msg {
            WM_SHOWWINDOW => probe.show_window_events.set(probe.show_window_events.get() + 1),
            WM_ACTIVATE if (wparam & 0xffff) != WA_INACTIVE as usize => {
                probe.activate_events.set(probe.activate_events.get() + 1);
            }
            WM_NCCALCSIZE => probe.nccalcsize_events.set(probe.nccalcsize_events.get() + 1),
            WM_WINDOWPOSCHANGED if lparam != 0 => {
                // SAFETY: `WM_WINDOWPOSCHANGED` supplies a valid `*const WINDOWPOS` in `lparam`.
                let wp = unsafe { &*(lparam as *const WINDOWPOS) };
                probe.windowpos_rects.borrow_mut().push([wp.x, wp.y, wp.cx, wp.cy]);
            }
            WM_SIZE => {
                let w = (lparam as u32) & 0xffff;
                let h = ((lparam as u32) >> 16) & 0xffff;
                probe.wm_size_events.borrow_mut().push((wparam, w, h));
            }
            _ => {}
        }
        // SAFETY: forwards every message unchanged to the next procedure in the subclass chain.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    struct ObservedHwnd {
        hwnd: HWND,
        probe: Box<Probe>,
    }

    impl ObservedHwnd {
        fn attach(hwnd: HWND) -> Self {
            let probe = Box::new(Probe::default());
            let data = (&*probe as *const Probe) as usize;
            // SAFETY: `hwnd` is a live window owned by this thread; `probe` has a stable heap
            // address and `Drop` removes the subclass before `probe` is dropped.
            assert_ne!(
                unsafe { SetWindowSubclass(hwnd, Some(probe_subclass), PROBE_SUBCLASS_ID, data) },
                0,
                "SetWindowSubclass failed"
            );
            Self { hwnd, probe }
        }

        fn hidden_maximized(style: u32) -> Self {
            let hwnd = create_hidden_test_hwnd(
                style | WS_MAXIMIZE,
                NORMAL_RECT[0],
                NORMAL_RECT[1],
                NORMAL_RECT[2],
                NORMAL_RECT[3],
                std::ptr::null_mut(),
            );
            // SAFETY: read-only query on the live test window just created on this thread.
            assert_ne!(unsafe { IsZoomed(hwnd) }, 0, "window must start maximized");
            Self::attach(hwnd)
        }

        fn visible_unfocused_maximized() -> Self {
            let hwnd = create_hidden_test_hwnd(
                WS_OVERLAPPEDWINDOW | WS_MAXIMIZE,
                NORMAL_RECT[0],
                NORMAL_RECT[1],
                NORMAL_RECT[2],
                NORMAL_RECT[3],
                std::ptr::null_mut(),
            );
            // SAFETY: shows `hwnd` without activating it or clearing `WS_MAXIMIZE`.
            unsafe {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
                );
                assert_ne!(IsWindowVisible(hwnd), 0, "window must start visible");
                assert_ne!(IsZoomed(hwnd), 0, "window must stay maximized when shown");
                assert_ne!(GetActiveWindow(), hwnd, "unfocused test window must not be active");
            }
            Self::attach(hwnd)
        }

        fn visible_active_maximized() -> Self {
            let hwnd = create_hidden_test_hwnd(
                WS_OVERLAPPEDWINDOW | WS_MAXIMIZE,
                NORMAL_RECT[0],
                NORMAL_RECT[1],
                NORMAL_RECT[2],
                NORMAL_RECT[3],
                std::ptr::null_mut(),
            );
            // SAFETY: shows and activates `hwnd` maximized on this thread before attaching probe.
            unsafe {
                ShowWindow(hwnd, SW_SHOWMAXIMIZED);
                SetActiveWindow(hwnd);
                assert_ne!(IsWindowVisible(hwnd), 0, "window must start visible");
                assert_ne!(IsZoomed(hwnd), 0, "window must start maximized");
            }
            Self::attach(hwnd)
        }

        fn window_rect(&self) -> [i32; 4] {
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: read-only query on a live test window owned by this thread.
            assert_ne!(unsafe { GetWindowRect(self.hwnd, &mut r) }, 0, "GetWindowRect failed");
            [r.left, r.top, r.right - r.left, r.bottom - r.top]
        }

        fn windowpos_rects(&self) -> Vec<[i32; 4]> {
            self.probe.windowpos_rects.borrow().clone()
        }

        fn wm_size_events(&self) -> Vec<(usize, u32, u32)> {
            self.probe.wm_size_events.borrow().clone()
        }
    }

    impl Drop for ObservedHwnd {
        fn drop(&mut self) {
            // SAFETY: removes the subclass before destroying `hwnd` and before `self.probe` drops.
            unsafe {
                RemoveWindowSubclass(self.hwnd, Some(probe_subclass), PROBE_SUBCLASS_ID);
                DestroyWindow(self.hwnd);
            }
        }
    }

    #[test]
    fn hidden_maximized_resize_and_placement_stay_hidden_with_zero_show_window() {
        // 1. `apply_hwnd_frame` (e.g. `RevealEffect::ApplyFrame` before `OrderIn`).
        let win = ObservedHwnd::hidden_maximized(WS_OVERLAPPEDWINDOW);
        let active_before = unsafe { GetActiveWindow() };
        let (plan, was_zoomed) = unsafe {
            apply_hwnd_frame(
                win.hwnd,
                1.0,
                true,
                Some((120.0, 100.0)),
                Some((360.0, 240.0)),
                (100.0, 100.0),
                false,
                ResizeAnchor::TopLeft,
                None,
            )
        }
        .expect("apply_hwnd_frame succeeded");
        assert!(was_zoomed);
        assert_ne!(plan.flags & SWP_FRAMECHANGED, 0);
        assert_ne!(plan.flags & SWP_NOACTIVATE, 0);
        assert_ne!(plan.flags & SWP_NOZORDER, 0);
        assert_ne!(plan.flags & SWP_NOOWNERZORDER, 0);
        unsafe {
            assert_eq!(IsWindowVisible(win.hwnd), 0, "hidden window must stay hidden");
            assert_eq!(IsZoomed(win.hwnd), 0, "WS_MAXIMIZE must be cleared");
            assert_eq!(GetActiveWindow(), active_before, "hidden window must not steal focus");
        }
        assert_eq!(win.probe.show_window_events.get(), 0, "must never call ShowWindow(SW_RESTORE)");
        assert_eq!(win.probe.activate_events.get(), 0, "must never activate");
        assert!(win.probe.nccalcsize_events.get() >= 1, "SWP_FRAMECHANGED must recalc frame");
        let rects = win.windowpos_rects();
        assert_eq!(rects.len(), 1, "single atomic SetWindowPos: {rects:?}");
        assert_ne!(rects[0], NORMAL_RECT, "must not flash rcNormalPosition");
        assert_eq!(win.window_rect(), [plan.x, plan.y, plan.cx, plan.cy]);

        // 2. `set_hwnd_outer_frame` on a hidden maximized window.
        let outer = ObservedHwnd::hidden_maximized(WS_OVERLAPPEDWINDOW);
        let active_before = unsafe { GetActiveWindow() };
        let (plan, was_zoomed) = unsafe {
            set_hwnd_outer_frame(outer.hwnd, (140.0, 110.0), (380.0, 260.0), 1.0)
        }
        .expect("set_hwnd_outer_frame succeeded");
        assert!(was_zoomed);
        assert_ne!(plan.flags & SWP_FRAMECHANGED, 0);
        assert_ne!(plan.flags & SWP_NOACTIVATE, 0);
        unsafe {
            assert_eq!(IsWindowVisible(outer.hwnd), 0, "hidden window must stay hidden");
            assert_eq!(IsZoomed(outer.hwnd), 0, "WS_MAXIMIZE must be cleared");
            assert_eq!(GetActiveWindow(), active_before);
        }
        assert_eq!(outer.probe.show_window_events.get(), 0);
        assert_eq!(outer.probe.activate_events.get(), 0);
        assert!(outer.probe.nccalcsize_events.get() >= 1);
        assert_eq!(outer.windowpos_rects().len(), 1);
        assert_eq!(outer.window_rect(), [140, 110, 380, 260]);

        // 3. `resize_hwnd_no_activate` (core of `frame::request_inner_size`) on hidden maximized.
        let inner = ObservedHwnd::hidden_maximized(WS_OVERLAPPEDWINDOW);
        let active_before = unsafe { GetActiveWindow() };
        let origin_before = {
            let r = inner.window_rect();
            (r[0], r[1])
        };
        let was_zoomed = unsafe { resize_hwnd_no_activate(inner.hwnd, |_| (360, 250)) };
        assert!(was_zoomed);
        unsafe {
            assert_eq!(IsWindowVisible(inner.hwnd), 0, "hidden window must stay hidden");
            assert_eq!(IsZoomed(inner.hwnd), 0, "WS_MAXIMIZE must be cleared");
            assert_eq!(GetActiveWindow(), active_before);
        }
        assert_eq!(inner.probe.show_window_events.get(), 0);
        assert_eq!(inner.probe.activate_events.get(), 0);
        assert!(inner.probe.nccalcsize_events.get() >= 1);
        assert_eq!(inner.windowpos_rects().len(), 1);
        assert_eq!(inner.window_rect(), [origin_before.0, origin_before.1, 360, 250]);

        // 4. Move-only / same-size unmaximize on a hidden borderless maximized window:
        // `notify_restored_size` dispatches `WM_SIZE(SIZE_RESTORED)` with current client dims
        // while keeping the window hidden and unactivated.
        let borderless = ObservedHwnd::hidden_maximized(WS_POPUP);
        let before = borderless.window_rect();
        let (plan, was_zoomed) = unsafe {
            set_hwnd_outer_frame(
                borderless.hwnd,
                (f64::from(before[0] + 10), f64::from(before[1] + 10)),
                (before[2] as f32, before[3] as f32),
                1.0,
            )
        }
        .expect("move-only set_hwnd_outer_frame succeeded");
        assert!(was_zoomed);
        assert_eq!(plan.flags & (SWP_NOSIZE | SWP_FRAMECHANGED), SWP_NOSIZE | SWP_FRAMECHANGED);
        unsafe { notify_restored_size(borderless.hwnd) };
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe {
            assert_ne!(GetClientRect(borderless.hwnd, &mut client), 0);
            assert_eq!(IsWindowVisible(borderless.hwnd), 0);
            assert_eq!(IsZoomed(borderless.hwnd), 0);
        }
        let expected_w = (client.right - client.left) as u32;
        let expected_h = (client.bottom - client.top) as u32;
        assert_eq!(borderless.probe.show_window_events.get(), 0);
        assert_eq!(borderless.probe.activate_events.get(), 0);
        let size_events = borderless.wm_size_events();
        assert!(
            size_events
                .iter()
                .any(|&(wp, w, h)| wp == SIZE_RESTORED as usize && w == expected_w && h == expected_h),
            "expected WM_SIZE(SIZE_RESTORED, {expected_w}x{expected_h}), got {size_events:?}",
        );
    }

    #[test]
    fn unfocused_visible_maximized_resize_and_placement_never_steal_focus_or_flash_normal_rect() {
        // 1. `apply_hwnd_frame` on unfocused visible maximized window.
        let win = ObservedHwnd::visible_unfocused_maximized();
        let active_before = unsafe { GetActiveWindow() };
        let (plan, was_zoomed) = unsafe {
            apply_hwnd_frame(
                win.hwnd,
                1.0,
                true,
                Some((130.0, 110.0)),
                Some((360.0, 240.0)),
                (100.0, 100.0),
                false,
                ResizeAnchor::TopLeft,
                None,
            )
        }
        .expect("apply_hwnd_frame succeeded");
        assert!(was_zoomed);
        unsafe {
            assert_ne!(IsWindowVisible(win.hwnd), 0, "visible window must stay visible");
            assert_eq!(IsZoomed(win.hwnd), 0, "WS_MAXIMIZE must be cleared");
            assert_eq!(GetActiveWindow(), active_before, "active window must not change");
            assert_ne!(GetActiveWindow(), win.hwnd, "unfocused window must not steal focus");
        }
        assert_eq!(win.probe.activate_events.get(), 0, "must never emit WM_ACTIVATE");
        assert!(win.probe.nccalcsize_events.get() >= 1);
        let rects = win.windowpos_rects();
        assert_eq!(rects.len(), 1, "single atomic move+resize: {rects:?}");
        assert_ne!(rects[0], NORMAL_RECT, "must not flash rcNormalPosition");
        assert_eq!(win.window_rect(), [plan.x, plan.y, plan.cx, plan.cy]);

        // 2. `set_hwnd_outer_frame` on unfocused visible maximized window.
        let outer = ObservedHwnd::visible_unfocused_maximized();
        let active_before = unsafe { GetActiveWindow() };
        let (_, was_zoomed) = unsafe {
            set_hwnd_outer_frame(outer.hwnd, (150.0, 120.0), (380.0, 260.0), 1.0)
        }
        .expect("set_hwnd_outer_frame succeeded");
        assert!(was_zoomed);
        unsafe {
            assert_ne!(IsWindowVisible(outer.hwnd), 0);
            assert_eq!(IsZoomed(outer.hwnd), 0);
            assert_eq!(GetActiveWindow(), active_before);
            assert_ne!(GetActiveWindow(), outer.hwnd);
        }
        assert_eq!(outer.probe.activate_events.get(), 0);
        assert!(outer.probe.nccalcsize_events.get() >= 1);
        let rects = outer.windowpos_rects();
        assert_eq!(rects.len(), 1, "single atomic outer frame jump: {rects:?}");
        assert_ne!(rects[0], NORMAL_RECT);
        assert_eq!(outer.window_rect(), [150, 120, 380, 260]);

        // 3. `resize_hwnd_no_activate` on unfocused visible maximized window.
        let inner = ObservedHwnd::visible_unfocused_maximized();
        let active_before = unsafe { GetActiveWindow() };
        let origin_before = {
            let r = inner.window_rect();
            (r[0], r[1])
        };
        let was_zoomed = unsafe { resize_hwnd_no_activate(inner.hwnd, |_| (370, 250)) };
        assert!(was_zoomed);
        unsafe {
            assert_ne!(IsWindowVisible(inner.hwnd), 0);
            assert_eq!(IsZoomed(inner.hwnd), 0);
            assert_eq!(GetActiveWindow(), active_before);
            assert_ne!(GetActiveWindow(), inner.hwnd);
        }
        assert_eq!(inner.probe.activate_events.get(), 0);
        assert!(inner.probe.nccalcsize_events.get() >= 1);
        assert_eq!(inner.windowpos_rects().len(), 1);
        assert_eq!(inner.window_rect(), [origin_before.0, origin_before.1, 370, 250]);
    }

    #[test]
    fn visible_active_maximized_resize_and_placement_unmaximize_atomically() {
        // 1. `set_hwnd_outer_frame` cleanly unmaximizes and places directly at target rect.
        let win = ObservedHwnd::visible_active_maximized();
        let active_before = unsafe { GetActiveWindow() };
        let (_, was_zoomed) = unsafe {
            set_hwnd_outer_frame(win.hwnd, (160.0, 120.0), (400.0, 280.0), 1.0)
        }
        .expect("set_hwnd_outer_frame succeeded");
        assert!(was_zoomed);
        unsafe {
            assert_ne!(IsWindowVisible(win.hwnd), 0, "active window stays visible");
            assert_eq!(IsZoomed(win.hwnd), 0, "WS_MAXIMIZE must be cleared");
            assert_eq!(GetActiveWindow(), active_before, "SWP_NOACTIVATE keeps active window active");
        }
        assert!(win.probe.nccalcsize_events.get() >= 1);
        let rects = win.windowpos_rects();
        assert_eq!(rects.len(), 1, "single atomic jump without rcNormalPosition flash: {rects:?}");
        assert_ne!(rects[0], NORMAL_RECT);
        assert_eq!(win.window_rect(), [160, 120, 400, 280]);

        // 2. `apply_hwnd_frame` cleanly unmaximizes and places directly at target rect.
        let framed = ObservedHwnd::visible_active_maximized();
        let active_before = unsafe { GetActiveWindow() };
        let (plan, was_zoomed) = unsafe {
            apply_hwnd_frame(
                framed.hwnd,
                1.0,
                true,
                Some((140.0, 100.0)),
                Some((360.0, 240.0)),
                (100.0, 100.0),
                false,
                ResizeAnchor::TopLeft,
                None,
            )
        }
        .expect("apply_hwnd_frame succeeded");
        assert!(was_zoomed);
        unsafe {
            assert_ne!(IsWindowVisible(framed.hwnd), 0);
            assert_eq!(IsZoomed(framed.hwnd), 0);
            assert_eq!(GetActiveWindow(), active_before);
        }
        assert!(framed.probe.nccalcsize_events.get() >= 1);
        assert_eq!(framed.windowpos_rects().len(), 1);
        assert_eq!(framed.window_rect(), [plan.x, plan.y, plan.cx, plan.cy]);

        // 3. `resize_hwnd_no_activate` cleanly unmaximizes and resizes in place.
        let inner = ObservedHwnd::visible_active_maximized();
        let active_before = unsafe { GetActiveWindow() };
        let origin_before = {
            let r = inner.window_rect();
            (r[0], r[1])
        };
        let was_zoomed = unsafe { resize_hwnd_no_activate(inner.hwnd, |_| (390, 270)) };
        assert!(was_zoomed);
        unsafe {
            assert_ne!(IsWindowVisible(inner.hwnd), 0);
            assert_eq!(IsZoomed(inner.hwnd), 0);
            assert_eq!(GetActiveWindow(), active_before);
        }
        assert!(inner.probe.nccalcsize_events.get() >= 1);
        assert_eq!(inner.windowpos_rects().len(), 1);
        assert_eq!(inner.window_rect(), [origin_before.0, origin_before.1, 390, 270]);
    }
}
