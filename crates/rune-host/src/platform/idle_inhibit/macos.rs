//! macOS idle-inhibit backend using IOKit's `IOPMAssertionCreateWithName` /
//! `IOPMAssertionRelease`.
//!
//! Each active hold owns its own `IOPMAssertionID` typed by [`KeepAwakeScope`]:
//! - [`KeepAwakeScope::System`] — `kIOPMAssertionTypePreventUserIdleSystemSleep`
//!   (`"PreventUserIdleSystemSleep"`), allowing the display to dim, turn off, and lock normally.
//! - [`KeepAwakeScope::Display`] — `kIOPMAssertionTypePreventUserIdleDisplaySleep`
//!   (`"PreventUserIdleDisplaySleep"`), preventing both display and system idle sleep.
//!
//! macOS's `powerd` refcounts assertions independently by type across the process and releases
//! them automatically if the process exits.

use super::KeepAwakeScope;

/// IOKit `kIOPMAssertionTypePreventUserIdleSystemSleep`.
#[doc(hidden)] pub const K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_SYSTEM_SLEEP: &str =
    "PreventUserIdleSystemSleep";
/// IOKit `kIOPMAssertionTypePreventUserIdleDisplaySleep`.
#[doc(hidden)] pub const K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_DISPLAY_SLEEP: &str =
    "PreventUserIdleDisplaySleep";

/// Returns the IOKit assertion type string for `scope`.
#[doc(hidden)] pub const fn assertion_type(scope: KeepAwakeScope) -> &'static str {
    match scope {
        KeepAwakeScope::System => K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_SYSTEM_SLEEP,
        KeepAwakeScope::Display => K_IOPM_ASSERTION_TYPE_PREVENT_USER_IDLE_DISPLAY_SLEEP,
    }
}

/// Returns the fallback assertion name passed to `IOPMAssertionCreateWithName` when the caller
/// passes an empty reason string.
#[doc(hidden)] pub const fn default_reason(scope: KeepAwakeScope) -> &'static str {
    match scope {
        KeepAwakeScope::System => "Rune keep system awake",
        KeepAwakeScope::Display => "Rune keep awake",
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod imp {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rune_objc::CFString;

    use super::{KeepAwakeScope, assertion_type, default_reason};

    const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;

    static SYSTEM_COUNT: AtomicUsize = AtomicUsize::new(0);
    static DISPLAY_COUNT: AtomicUsize = AtomicUsize::new(0);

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

    fn counter(scope: KeepAwakeScope) -> &'static AtomicUsize {
        match scope {
            KeepAwakeScope::System => &SYSTEM_COUNT,
            KeepAwakeScope::Display => &DISPLAY_COUNT,
        }
    }

    /// RAII wrapper around one macOS IOKit power-management assertion.
    #[doc(hidden)] pub struct MacGuard {
        scope: KeepAwakeScope,
        id: Option<u32>,
    }

    impl MacGuard {
        /// Acquires a display-sleep assertion for window-scoped [`super::super::IdleInhibit`].
        #[doc(hidden)] pub fn acquire(reason: &str) -> Result<Self, String> {
            Self::acquire_scope(KeepAwakeScope::Display, reason)
        }

        /// Acquires an IOKit power assertion for `scope` (`System` or `Display`).
        #[doc(hidden)] pub fn acquire_scope(scope: KeepAwakeScope, reason: &str) -> Result<Self, String> {
            let cf_type = CFString::from_str(assertion_type(scope));
            let trimmed = reason.trim();
            let label = if trimmed.is_empty() { default_reason(scope) } else { trimmed };
            let cf_name = CFString::from_str(label);
            let type_ptr: *const c_void = cf_type.as_ptr().cast();
            let name_ptr: *const c_void = cf_name.as_ptr().cast();
            let mut id: u32 = 0;
            // SAFETY: `type_ptr` and `name_ptr` are valid `CFStringRef` pointers live for the call,
            // and `id` is a valid writable `IOPMAssertionID` out-pointer.
            let kr = unsafe {
                IOPMAssertionCreateWithName(type_ptr, K_IOPM_ASSERTION_LEVEL_ON, name_ptr, &mut id)
            };
            if kr == 0 {
                counter(scope).fetch_add(1, Ordering::Relaxed);
                Ok(Self { scope, id: Some(id) })
            } else {
                Err(format!("IOPMAssertionCreateWithName failed (IOReturn {kr})"))
            }
        }

        /// Releases the held IOKit assertion immediately (idempotent).
        #[doc(hidden)] pub fn release(&mut self) {
            if let Some(id) = self.id.take() {
                counter(self.scope).fetch_sub(1, Ordering::Relaxed);
                // SAFETY: `id` was returned by `IOPMAssertionCreateWithName` and is released once.
                let _kr = unsafe { IOPMAssertionRelease(id) };
            }
        }
    }

    impl Drop for MacGuard {
        fn drop(&mut self) {
            self.release();
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn active_counts() -> (usize, usize) {
        (SYSTEM_COUNT.load(Ordering::Relaxed), DISPLAY_COUNT.load(Ordering::Relaxed))
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub use imp::MacGuard;
#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
#[doc(hidden)] pub use imp::active_counts;
