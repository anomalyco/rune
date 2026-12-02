//! macOS idle-inhibit backend using IOKit's `IOPMAssertionCreateWithName` /
//! `IOPMAssertionRelease`.
//!
//! Each shown window holding `keep_awake` owns its own `IOPMAssertionID` with type
//! `kIOPMAssertionTypePreventUserIdleDisplaySleep`; macOS's `powerd` refcounts assertions
//! across windows and releases them automatically if the process exits.

#![allow(unsafe_code)]

use std::ffi::c_void;

use objc2_core_foundation::CFString;

const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;
const K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_DISPLAY_SLEEP: &str = "PreventUserIdleDisplaySleep";

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: *const c_void,
        assertion_level: u32,
        assertion_name: *const c_void,
        assertion_id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(assertion_id: u32) -> i32;
}

/// RAII wrapper around one macOS IOKit display-sleep assertion.
pub(crate) struct MacGuard {
    id: Option<u32>,
}

impl MacGuard {
    pub(crate) fn acquire(reason: &str) -> Result<Self, String> {
        let cf_type = CFString::from_str(K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_DISPLAY_SLEEP);
        let cf_name = CFString::from_str(if reason.is_empty() { "Rune keep awake" } else { reason });
        let type_ptr: *const c_void = (&*cf_type as *const CFString).cast();
        let name_ptr: *const c_void = (&*cf_name as *const CFString).cast();
        let mut id: u32 = 0;
        // SAFETY: `type_ptr` and `name_ptr` are valid `CFStringRef` pointers live for the call,
        // and `id` is a valid writable `IOPMAssertionID` out-pointer.
        let kr = unsafe {
            IOPMAssertionCreateWithName(type_ptr, K_IOPM_ASSERTION_LEVEL_ON, name_ptr, &mut id)
        };
        if kr == 0 {
            Ok(Self { id: Some(id) })
        } else {
            Err(format!("IOPMAssertionCreateWithName failed (IOReturn {kr})"))
        }
    }
}

impl Drop for MacGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            // SAFETY: `id` was returned by `IOPMAssertionCreateWithName` and is released once.
            unsafe {
                let _ = IOPMAssertionRelease(id);
            }
        }
    }
}
