//! Windows package-identity detection (MSIX / Store) and publisher-policy support checks.

use std::mem;
use std::ptr;

use rune_win32::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, WIN32_ERROR};
use rune_win32::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use rune_win32::core::PWSTR;

pub use crate::policy::{
    APPMODEL_ERROR_NO_PACKAGE, WIN32_ERROR_INSUFFICIENT_BUFFER, WIN32_ERROR_SUCCESS,
    is_windows_package_managed_status,
};

const _: () = {
    assert!(WIN32_ERROR_SUCCESS == ERROR_SUCCESS);
    assert!(WIN32_ERROR_INSUFFICIENT_BUFFER == ERROR_INSUFFICIENT_BUFFER);
};

type RawProc = unsafe extern "system" fn() -> isize;
type GetCurrentPackageFullNameFn = unsafe extern "system" fn(*mut u32, PWSTR) -> WIN32_ERROR;

/// Queries `kernel32.dll!GetCurrentPackageFullName` dynamically with a zero-length buffer.
///
/// Returns `None` when `kernel32.dll` does not export `GetCurrentPackageFullName` (pre-Windows 8,
/// where MSIX/AppX package identity does not exist).
#[allow(unsafe_code)]
fn query_current_package_full_name_status() -> Option<u32> {
    // SAFETY: `rune_win32::core::w!("kernel32.dll")` is a static NUL-terminated UTF-16 module
    // name. `kernel32.dll` is permanently mapped in every Win32 process, and `GetModuleHandleW`
    // does not increment its reference count, so the returned handle must not be passed to
    // `FreeLibrary`.
    let module = unsafe { GetModuleHandleW(rune_win32::core::w!("kernel32.dll")) };
    if module.is_null() {
        return None;
    }
    // SAFETY: `module` is a live `HMODULE` for `kernel32.dll` and the symbol name is a static
    // NUL-terminated ASCII string.
    let raw = unsafe { GetProcAddress(module, b"GetCurrentPackageFullName\0".as_ptr()) }?;
    // SAFETY: `kernel32.dll!GetCurrentPackageFullName` has the Win32 `appmodel.h` signature
    // `LONG WINAPI GetCurrentPackageFullName(UINT32 *packageFullNameLength, PWSTR packageFullName)`
    // (`extern "system" fn(*mut u32, PWSTR) -> WIN32_ERROR`, matching `windows-sys`).
    let get_pkg = unsafe { mem::transmute::<RawProc, GetCurrentPackageFullNameFn>(raw) };
    let mut len = 0u32;
    // SAFETY: `&raw mut len` is a valid aligned pointer to an initialized `u32` set to `0`, and a
    // null `packageFullName` with length `0` probes package identity without writing to a buffer.
    let status = unsafe { get_pkg(&raw mut len, ptr::null_mut()) };
    Some(status)
}

/// Returns `true` when the current process runs with an MSIX/AppX package identity, or when
/// `GetCurrentPackageFullName` returns an unexpected status code (failing safe so self-update
/// never modifies a package-managed install or prompts for an unmanaged `-setup.exe`).
///
/// Mirrors `crate::linux::detect::is_externally_managed`. Returns `false` for unpackaged Windows
/// installs (`APPMODEL_ERROR_NO_PACKAGE` = `15700`) and pre-Windows 8 systems lacking the export.
pub fn is_externally_managed() -> bool {
    query_current_package_full_name_status().is_some_and(is_windows_package_managed_status)
}

/// Fails closed when `policy` requires Windows Authenticode verification but this build was
/// compiled without the `authenticode` feature.
pub fn verify_publisher_policy_supported(
    policy: &crate::trust::WindowsPublisherPolicy,
) -> Result<(), crate::model::UpdateError> {
    #[cfg(not(feature = "authenticode"))]
    if !matches!(policy, crate::trust::WindowsPublisherPolicy::Disabled) {
        return Err(crate::model::UpdateError::verification(
            "Windows publisher verification requires the `authenticode` feature",
        ));
    }
    #[cfg(feature = "authenticode")]
    let _ = policy;
    Ok(())
}
