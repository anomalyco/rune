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

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn runi_preserves_wm_ime_setcontext_candidate_ui_and_sync_ime_publishes_area_before_set_allowed() {
    const ISC_SHOWUICANDIDATEWINDOW: u32 = 0x0000_0001;
    const ISC_SHOWUIALLCANDIDATEWINDOW: u32 = 0x0000_000F;
    const ISC_SHOWUIGUIDELINE: u32 = 0x4000_0000;
    const ISC_SHOWUICOMPOSITIONWINDOW: u32 = 0x8000_0000;
    const ISC_SHOWUIALL: u32 = 0xC000_000F;

    // Winit's WM_IME_SETCONTEXT mask hides only the OS floating composition window while keeping
    // all four candidate-window flags intact across 32-bit and 64-bit isize.
    let masked = ((ISC_SHOWUIALL as isize) & !(ISC_SHOWUICOMPOSITIONWINDOW as isize)) as u32;
    assert_eq!(masked & ISC_SHOWUICOMPOSITIONWINDOW, 0);
    assert_eq!(masked & ISC_SHOWUICANDIDATEWINDOW, ISC_SHOWUICANDIDATEWINDOW);
    assert_eq!(
        masked & ISC_SHOWUIALLCANDIDATEWINDOW,
        ISC_SHOWUIALLCANDIDATEWINDOW
    );
    assert_eq!(masked & ISC_SHOWUIGUIDELINE, ISC_SHOWUIGUIDELINE);

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read_lf = |rel: &str| match std::fs::read_to_string(root.join(rel)) {
        Ok(s) => s.replace("\r\n", "\n"),
        Err(err) => panic!("read {rel}: {err}"),
    };

    // RUNI must never intercept WM_IME_SETCONTEXT or strip ISC_SHOWUIALLCANDIDATEWINDOW:
    // Win32's Default IME / TSF CUAS latches candidate-UI visibility for the active context,
    // so stripping it suppresses the candidate window for Microsoft Pinyin, WeType, and others.
    let win_ime = read_lf("crates/rune/src/platform/ime/windows.rs");
    let win_ime_code: String = win_ime
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !win_ime_code.contains("WM_IME_SETCONTEXT"),
        "platform/ime/windows.rs must not intercept WM_IME_SETCONTEXT",
    );
    assert!(
        !win_ime_code.contains("ISC_SHOWUIALLCANDIDATEWINDOW")
            && !win_ime_code.contains("ISC_SHOWUICANDIDATEWINDOW"),
        "platform/ime/windows.rs must never strip candidate UI flags",
    );
    assert!(
        win_ime_code.contains("should_suppress_ime_message")
            && win_ime_code.contains("WM_IME_STARTCOMPOSITION =>")
            && win_ime_code.contains("WM_INPUTLANGCHANGE =>"),
        "platform/ime/windows.rs must keep unfocused per-message suppression and WM_INPUTLANGCHANGE",
    );

    // Vendored winit must strip only ISC_SHOWUICOMPOSITIONWINDOW in WM_IME_SETCONTEXT.
    let winit_el = read_lf("vendor/winit/src/platform_impl/windows/event_loop.rs");
    let setctx = winit_el
        .split("WM_IME_SETCONTEXT => {")
        .nth(1)
        .and_then(|s| s.split("WM_SYSCOMMAND => {").next())
        .expect("winit WM_IME_SETCONTEXT handler");
    assert!(
        setctx.contains("let lparam = lparam & !(ISC_SHOWUICOMPOSITIONWINDOW as isize);")
            && setctx.contains("DefWindowProcW(window, msg, wparam, lparam)")
            && !setctx.contains("ISC_SHOWUIALLCANDIDATEWINDOW")
            && !setctx.contains("ISC_SHOWUICANDIDATEWINDOW"),
        "vendored winit WM_IME_SETCONTEXT must preserve candidate window flags",
    );

    // sync_ime must publish RUNI cursor_area and ime_text BEFORE calling window.set_ime_allowed
    // (which synchronously sends WM_IME_SETCONTEXT / WM_IME_NOTIFY / WM_IME_REQUEST via
    // ImmAssociateContextEx), while still calling window.set_ime_cursor_area AFTER set_ime_allowed.
    let host_ime = read_lf("crates/rune/src/input/host_events/ime.rs");
    let sync_code: String = host_ime
        .split("pub(crate) fn sync_ime(")
        .nth(1)
        .and_then(|s| s.split("#[cfg(test)]").next())
        .expect("sync_ime body")
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let sync_area_pos = sync_code
        .find("crate::platform::ime::sync_cursor_area(window, Some((a, window.scale_factor())))")
        .expect("sync_cursor_area(Some) in sync_ime");
    let sync_text_pos = sync_code
        .find("crate::platform::ime::sync(window, rt.ime_text())")
        .expect("platform::ime::sync(rt.ime_text()) in sync_ime");
    let set_allowed_pos = sync_code
        .find("ImeOp::SetAllowed(allowed) => window.set_ime_allowed(allowed)")
        .expect("ImeOp::SetAllowed in sync_ime");
    let winit_area_pos = sync_code
        .find("window.set_ime_cursor_area(")
        .expect("window.set_ime_cursor_area in sync_ime");
    assert!(
        sync_area_pos < set_allowed_pos && sync_text_pos < set_allowed_pos,
        "sync_ime must publish RUNI cursor_area and ime_text before window.set_ime_allowed",
    );
    assert!(
        set_allowed_pos < winit_area_pos,
        "sync_ime must call window.set_ime_cursor_area after window.set_ime_allowed attaches HIMC",
    );
}
