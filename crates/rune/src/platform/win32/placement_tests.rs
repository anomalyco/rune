use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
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
    use windows_sys::Win32::UI::WindowsAndMessaging::{WPF_RESTORETOMAXIMIZED, WPF_SETMINPOSITION};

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
    owner: windows_sys::Win32::Foundation::HWND,
) -> windows_sys::Win32::Foundation::HWND {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, IsWindowVisible};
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
    use windows_sys::Win32::UI::WindowsAndMessaging::{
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
