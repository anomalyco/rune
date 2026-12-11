//! Windows `RUNI` subclass defense-in-depth gating for IME messages arriving while no editable
//! field is focused (`cursor_area.is_none()`).

use windows_sys::Win32::UI::Input::Ime::{
    IMN_CHANGECANDIDATE, IMN_CLOSECANDIDATE, IMN_OPENCANDIDATE, IMR_QUERYCHARPOSITION,
    ISC_SHOWUIALL, ISC_SHOWUIALLCANDIDATEWINDOW, ISC_SHOWUICANDIDATEWINDOW,
    ISC_SHOWUICOMPOSITIONWINDOW, ISC_SHOWUIGUIDELINE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_IME_REQUEST, WM_IME_SETCONTEXT,
    WM_IME_STARTCOMPOSITION, WM_NCDESTROY,
};

use super::should_suppress_ime_message;

#[test]
fn runi_subclass_suppresses_stray_ime_popups_only_when_no_text_field_is_focused() {
    // No text field focused: composition start/update and candidate open/change are suppressed.
    assert!(should_suppress_ime_message(
        WM_IME_STARTCOMPOSITION,
        0,
        false
    ));
    assert!(should_suppress_ime_message(WM_IME_COMPOSITION, 0, false));
    assert!(should_suppress_ime_message(
        WM_IME_NOTIFY,
        IMN_OPENCANDIDATE,
        false
    ));
    assert!(should_suppress_ime_message(
        WM_IME_NOTIFY,
        IMN_CHANGECANDIDATE,
        false
    ));

    // WM_IME_SETCONTEXT, close-candidate, end-composition, IME requests, and window teardown
    // always pass through so the OS Default IME window never latches candidate-UI suppression.
    assert!(!should_suppress_ime_message(WM_IME_SETCONTEXT, 1, false));
    assert!(!should_suppress_ime_message(WM_IME_SETCONTEXT, 0, false));
    assert!(!should_suppress_ime_message(WM_IME_SETCONTEXT, 1, true));
    assert!(!should_suppress_ime_message(WM_IME_SETCONTEXT, 0, true));
    assert!(!should_suppress_ime_message(
        WM_IME_NOTIFY,
        IMN_CLOSECANDIDATE,
        false
    ));
    assert!(!should_suppress_ime_message(
        WM_IME_ENDCOMPOSITION,
        0,
        false
    ));
    assert!(!should_suppress_ime_message(
        WM_IME_REQUEST,
        IMR_QUERYCHARPOSITION,
        false
    ));
    assert!(!should_suppress_ime_message(WM_NCDESTROY, 0, false));

    // When a text field IS focused (`cursor_area.is_some()`), every IME message passes through.
    assert!(!should_suppress_ime_message(
        WM_IME_STARTCOMPOSITION,
        0,
        true
    ));
    assert!(!should_suppress_ime_message(WM_IME_COMPOSITION, 0, true));
    assert!(!should_suppress_ime_message(
        WM_IME_NOTIFY,
        IMN_OPENCANDIDATE,
        true
    ));
    assert!(!should_suppress_ime_message(
        WM_IME_NOTIFY,
        IMN_CHANGECANDIDATE,
        true
    ));
}

#[test]
fn winit_wm_ime_setcontext_mask_hides_only_composition_window_and_keeps_candidates() {
    let masked = ((ISC_SHOWUIALL as isize) & !(ISC_SHOWUICOMPOSITIONWINDOW as isize)) as u32;
    assert_eq!(masked & ISC_SHOWUICOMPOSITIONWINDOW, 0);
    assert_eq!(masked & ISC_SHOWUICANDIDATEWINDOW, ISC_SHOWUICANDIDATEWINDOW);
    assert_eq!(
        masked & ISC_SHOWUIALLCANDIDATEWINDOW,
        ISC_SHOWUIALLCANDIDATEWINDOW
    );
    assert_eq!(masked & ISC_SHOWUIGUIDELINE, ISC_SHOWUIGUIDELINE);
}
