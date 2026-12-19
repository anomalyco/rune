//! Cross-platform unit tests for Windows MSIX package-identity status classification.

#![forbid(unsafe_code)]

use crate::policy::{
    APPMODEL_ERROR_NO_PACKAGE, WIN32_ERROR_INSUFFICIENT_BUFFER, WIN32_ERROR_SUCCESS,
    is_windows_package_managed_status,
};

#[test]
fn windows_package_identity_constants_match_win32() {
    assert_eq!(WIN32_ERROR_SUCCESS, 0);
    assert_eq!(WIN32_ERROR_INSUFFICIENT_BUFFER, 122);
    assert_eq!(APPMODEL_ERROR_NO_PACKAGE, 15_700);
}

#[test]
fn classifies_get_current_package_full_name_return_codes() {
    // Explicit unpackaged process.
    assert!(!is_windows_package_managed_status(
        APPMODEL_ERROR_NO_PACKAGE
    ));

    // Packaged MSIX/AppX process (zero-length probe normally returns ERROR_INSUFFICIENT_BUFFER).
    assert!(is_windows_package_managed_status(WIN32_ERROR_SUCCESS));
    assert!(is_windows_package_managed_status(
        WIN32_ERROR_INSUFFICIENT_BUFFER
    ));

    // Unexpected Win32 error codes fail safe as externally managed so self-update stays dormant.
    for code in [
        1,
        5,   // ERROR_ACCESS_DENIED
        50,  // ERROR_NOT_SUPPORTED
        87,  // ERROR_INVALID_PARAMETER
        120, // ERROR_CALL_NOT_IMPLEMENTED
        121,
        123,
        15_699,
        15_701,
        u32::MAX,
    ] {
        assert!(
            is_windows_package_managed_status(code),
            "expected fail-safe managed classification for Win32 error code {code}"
        );
    }
}

#[cfg(all(windows, feature = "in-app"))]
#[test]
fn unpackaged_test_process_is_not_externally_managed() {
    assert!(!crate::windows::is_externally_managed());
}
