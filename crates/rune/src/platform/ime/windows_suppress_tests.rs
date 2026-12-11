//! Windows `RUNI` subclass defense-in-depth gating for IME messages arriving while no editable
//! field is focused (`cursor_area.is_none()`).

use windows_sys::Win32::UI::Input::Ime::{
    IMN_CHANGECANDIDATE, IMN_CLOSECANDIDATE, IMN_OPENCANDIDATE, IMR_QUERYCHARPOSITION,
    ISC_SHOWUIALL, ISC_SHOWUIALLCANDIDATEWINDOW, ISC_SHOWUICANDIDATEWINDOW,
    ISC_SHOWUICOMPOSITIONWINDOW, ISC_SHOWUIGUIDELINE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_IME_REQUEST,
    WM_IME_STARTCOMPOSITION, WM_NCDESTROY,
};

use super::{should_suppress_ime_message, strip_unfocused_ime_setcontext};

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

    // Close-candidate, end-composition, IME requests, and window teardown always pass through.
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
fn strip_unfocused_ime_setcontext_clears_composition_and_candidate_ui_bits() {
    let stripped = strip_unfocused_ime_setcontext(ISC_SHOWUIALL as isize) as usize;
    assert_eq!(stripped & (ISC_SHOWUICOMPOSITIONWINDOW as usize), 0);
    assert_eq!(stripped & (ISC_SHOWUICANDIDATEWINDOW as usize), 0);
    assert_eq!(stripped & (ISC_SHOWUIALLCANDIDATEWINDOW as usize), 0);
    // Unrelated flags (such as guideline) are preserved.
    assert_ne!(stripped & (ISC_SHOWUIGUIDELINE as usize), 0);
}
