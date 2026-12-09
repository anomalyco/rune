//! Windows IMM32/TSF candidate popup placement (`CANDIDATEFORM` / `WM_IME_NOTIFY`) and
//! `IMR_QUERYCHARPOSITION` (`IMECHARPOSITION`) screen-coordinate mapping tests (#5050).

use super::{
    WINDOWS_IMN_CHANGECANDIDATE, WINDOWS_IMN_CLOSECANDIDATE, WINDOWS_IMN_OPENCANDIDATE,
    WINDOWS_IMR_QUERYCHARPOSITION, WindowsImeCharPosition, windows_dpi_scale,
    windows_ime_char_position,
};

#[test]
fn windows_ime_constants_match_win32_imm_h() {
    assert_eq!(WINDOWS_IMN_CHANGECANDIDATE, 0x0003);
    assert_eq!(WINDOWS_IMN_CLOSECANDIDATE, 0x0004);
    assert_eq!(WINDOWS_IMN_OPENCANDIDATE, 0x0005);
    assert_eq!(WINDOWS_IMR_QUERYCHARPOSITION, 0x0006);
}

#[test]
fn windows_dpi_scale_prefers_live_dpi_and_falls_back_safely() {
    assert_eq!(windows_dpi_scale(96, 2.0), 1.0);
    assert_eq!(windows_dpi_scale(120, 1.0), 1.25);
    assert_eq!(windows_dpi_scale(144, 1.0), 1.5);
    assert_eq!(windows_dpi_scale(192, 1.0), 2.0);
    assert_eq!(windows_dpi_scale(0, 1.75), 1.75);
    assert_eq!(windows_dpi_scale(0, 0.0), 1.0);
    assert_eq!(windows_dpi_scale(0, -1.5), 1.0);
    assert_eq!(windows_dpi_scale(0, f64::NAN), 1.0);
    assert_eq!(windows_dpi_scale(0, f64::INFINITY), 1.0);
}

#[test]
fn imr_querycharposition_maps_client_area_and_dpi_to_screen_coordinates() {
    // 100% DPI (1.0x), primary monitor at (100, 200), 800x600 client area.
    let at_1x = windows_ime_char_position([40.0, 50.0, 2.0, 18.0], 1.0, [0, 0, 800, 600], [100, 200])
        .expect("valid 1x mapping");
    assert_eq!(
        at_1x,
        WindowsImeCharPosition {
            pt: [140, 250],
            line_height: 18,
            document: [100, 200, 900, 800],
        },
    );

    // 150% DPI (1.5x) on a secondary monitor to the left/above primary (negative screen origin).
    let at_15x = windows_ime_char_position(
        [40.0, 50.0, 36.0, 18.0],
        1.5,
        [0, 0, 1200, 900],
        [-1920, -100],
    )
    .expect("valid 1.5x multi-monitor mapping");
    assert_eq!(
        at_15x,
        WindowsImeCharPosition {
            pt: [-1860, -25],
            line_height: 27,
            document: [-1920, -100, -720, 800],
        },
    );

    // 200% DPI (2.0x) with fractional logical coordinates rounds to nearest physical pixel.
    let at_2x = windows_ime_char_position(
        [10.4, 20.6, 1.5, 14.4],
        2.0,
        [0, 0, 1600, 1200],
        [50, 80],
    )
    .expect("valid 2x fractional mapping");
    assert_eq!(
        at_2x,
        WindowsImeCharPosition {
            pt: [71, 121],
            line_height: 29,
            document: [50, 80, 1650, 1280],
        },
    );

    // 125% DPI (1.25x): 40*1.25 = 50, 60*1.25 = 75, 16*1.25 = 20.
    let at_125x = windows_ime_char_position(
        [40.0, 60.0, 2.0, 16.0],
        1.25,
        [0, 0, 1000, 750],
        [300, 120],
    )
    .expect("valid 1.25x mapping");
    assert_eq!(
        at_125x,
        WindowsImeCharPosition {
            pt: [350, 195],
            line_height: 20,
            document: [300, 120, 1300, 870],
        },
    );
}

#[test]
fn imr_querycharposition_clamps_bounds_enforces_min_line_height_and_rejects_invalid_inputs() {
    // Scrolled off-client caret clamps to the window's client bounds; zero height clamps to 1 px.
    let clamped = windows_ime_char_position(
        [-50.0, 700.0, 2.0, 0.0],
        1.0,
        [0, 0, 800, 600],
        [100, 200],
    )
    .expect("clamped caret stays valid");
    assert_eq!(
        clamped,
        WindowsImeCharPosition {
            pt: [100, 800],
            line_height: 1,
            document: [100, 200, 900, 800],
        },
    );

    // Extreme monitor origins saturate without integer overflow.
    let sat = windows_ime_char_position(
        [100.0, 100.0, 2.0, 18.0],
        1.0,
        [0, 0, 800, 600],
        [i32::MAX - 20, i32::MIN],
    )
    .expect("saturated mapping");
    assert_eq!(sat.pt, [i32::MAX, i32::MIN + 100]);
    assert_eq!(sat.document[2], i32::MAX);

    // Minimized / empty client rect returns None.
    assert_eq!(
        windows_ime_char_position([10.0, 20.0, 2.0, 18.0], 1.0, [0, 0, 0, 0], [0, 0]),
        None,
    );
    assert_eq!(
        windows_ime_char_position([10.0, 20.0, 2.0, 18.0], 1.0, [0, 0, 800, 0], [0, 0]),
        None,
    );

    // Non-finite area or non-positive/non-finite scale returns None.
    assert_eq!(
        windows_ime_char_position([f32::NAN, 20.0, 2.0, 18.0], 1.0, [0, 0, 800, 600], [0, 0]),
        None,
    );
    assert_eq!(
        windows_ime_char_position([10.0, f32::INFINITY, 2.0, 18.0], 1.0, [0, 0, 800, 600], [0, 0]),
        None,
    );
    assert_eq!(
        windows_ime_char_position([10.0, 20.0, 2.0, 18.0], 0.0, [0, 0, 800, 600], [0, 0]),
        None,
    );
    assert_eq!(
        windows_ime_char_position([10.0, 20.0, 2.0, 18.0], f64::NAN, [0, 0, 800, 600], [0, 0]),
        None,
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn windows_ime_candidate_placement_wiring_and_winit_patch_stay_in_sync() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read_lf = |rel: &str| match std::fs::read_to_string(root.join(rel)) {
        Ok(s) => s.replace("\r\n", "\n"),
        Err(err) => panic!("read {rel}: {err}"),
    };

    let win_ime = read_lf("crates/rune/src/platform/ime/windows.rs");
    for needle in [
        "WM_IME_REQUEST if wparam as u32 == IMR_QUERYCHARPOSITION && lparam != 0",
        "assert!(IMR_QUERYCHARPOSITION == super::WINDOWS_IMR_QUERYCHARPOSITION);",
        "pub(crate) fn sync_cursor_area(",
        "caller_size < expected_size",
        "ClientToScreen(hwnd, &mut origin)",
        "GetClientRect(hwnd, &mut client)",
    ] {
        assert!(
            win_ime.contains(needle),
            "platform/ime/windows.rs must include `{needle}` for #5050",
        );
    }

    let host_ime = read_lf("crates/rune/src/input/host_events/ime.rs");
    assert!(
        host_ime.contains("crate::platform::ime::sync_cursor_area(window, None)")
            && host_ime.contains("crate::platform::ime::sync_cursor_area(window, Some((a, window.scale_factor())))"),
        "input/host_events/ime.rs must sync cursor area to platform::ime for IMR_QUERYCHARPOSITION",
    );

    let winit_el = read_lf("vendor/winit/src/platform_impl/windows/event_loop.rs");
    for needle in [
        "WM_IME_NOTIFY => {",
        "ImeContext::handle_ime_notify(window, wparam as u32, lparam, scale_factor);",
        "ImeContext::on_end_composition(window);",
        "ImeContext::remove_window_state(window);",
    ] {
        assert!(
            winit_el.contains(needle),
            "vendor/winit Windows event_loop.rs must include `{needle}` for #5050",
        );
    }

    let winit_ime = read_lf("vendor/winit/src/platform_impl/windows/ime.rs");
    for needle in [
        "pub(crate) const MAX_CANDIDATE_LISTS: u32 = 4;",
        "ptCurrentPos: POINT { x: rc_area.left, y: rc_area.bottom }",
        "for dw_index in candidate_indices(mask)",
        "IMN_OPENCANDIDATE | IMN_CHANGECANDIDATE =>",
        "IMN_CLOSECANDIDATE =>",
    ] {
        assert!(
            winit_ime.contains(needle),
            "vendor/winit Windows ime.rs must include `{needle}` for #5050",
        );
    }

    let patch = read_lf("vendor/winit.patch");
    for needle in [
        "+        WM_IME_NOTIFY => {",
        "+                    ImeContext::handle_ime_notify(window, wparam as u32, lparam, scale_factor);",
        "+            ImeContext::on_end_composition(window);",
        "+            ImeContext::remove_window_state(window);",
        "+        ptCurrentPos: POINT { x: rc_area.left, y: rc_area.bottom },",
        "+            for dw_index in candidate_indices(mask) {",
        "+            IMN_OPENCANDIDATE | IMN_CHANGECANDIDATE => {",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves #5050",
        );
    }
}
