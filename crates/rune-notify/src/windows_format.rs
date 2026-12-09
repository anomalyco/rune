//! Platform-independent Windows notification permission-error mapping, WinRT apartment-init
//! balancing, and `AppUserModelId` registry value updates. Compiled on Windows and in tests on
//! every host so `HRESULT` classification, RAII uninit balancing, and `IconUri` preservation run
//! deterministically without WinRT or registry mutation.

use std::marker::PhantomData;

use super::{Identity, Permission};

/// Win32/COM `S_OK` (`0x0000_0000`).
pub(crate) const HRESULT_S_OK: i32 = 0;
/// Win32/COM `S_FALSE` (`0x0000_0001`).
pub(crate) const HRESULT_S_FALSE: i32 = 1;
/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)` (`0x8007_0490`), returned by `ToastNotifier::Setting()`
/// when a newly registered `AppUserModelID` has no per-app `Notifications\Settings\<AUMID>` key
/// yet.
pub(crate) const HRESULT_ERROR_NOT_FOUND: i32 = 0x8007_0490_u32 as i32;
/// `RPC_E_CHANGED_MODE` (`0x8001_0106`), returned by `RoInitialize` / `CoInitializeEx` when the
/// calling thread already belongs to an apartment with a different concurrency model.
pub(crate) const HRESULT_RPC_E_CHANGED_MODE: i32 = 0x8001_0106_u32 as i32;

/// Maps an error `HRESULT` from `ToastNotifier::Setting()` to [`Permission`].
///
/// Windows creates `HKCU\...\Notifications\Settings\<AUMID>` lazily on the first toast delivery,
/// so a newly registered sender (fresh install, dev build, or secondary profile) yields
/// `ERROR_NOT_FOUND` (`0x8007_0490`). Because Windows enables notifications by default for a
/// registered `AppUserModelID`, `ERROR_NOT_FOUND` maps to [`Permission::Allowed`] while every
/// other failure maps to [`Permission::Unavailable`].
pub(crate) const fn permission_from_setting_error_code(hr: i32) -> Permission {
    if hr == HRESULT_ERROR_NOT_FOUND {
        Permission::Allowed
    } else {
        Permission::Unavailable
    }
}

/// Outcome of calling `RoInitialize` (or `CoInitializeEx`) on the current thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApartmentInit {
    /// Returned `S_OK` or `S_FALSE` (non-negative `HRESULT`); caller incremented the thread's
    /// apartment reference count and must balance with a matching uninitialize call.
    InitializedNeedsUninit,
    /// Returned `RPC_E_CHANGED_MODE`; the thread already has an active apartment in another
    /// concurrency model, so WinRT calls can proceed and caller must NOT uninitialize.
    AlreadyInitializedOtherMode,
    /// Initialization failed with another error `HRESULT`; WinRT is unavailable and caller must
    /// NOT uninitialize.
    Failed,
}

/// Classifies a `RoInitialize` / `CoInitializeEx` `HRESULT` under COM/WinRT's balancing contract.
pub(crate) const fn classify_apartment_init(hr: i32) -> ApartmentInit {
    if hr >= 0 {
        ApartmentInit::InitializedNeedsUninit
    } else if hr == HRESULT_RPC_E_CHANGED_MODE {
        ApartmentInit::AlreadyInitializedOtherMode
    } else {
        ApartmentInit::Failed
    }
}

/// RAII guard that runs `uninit` on drop only when the matching apartment initialization returned
/// `S_OK` or `S_FALSE` (non-negative `HRESULT`).
///
/// `!Send` via `PhantomData<*const ()>` so uninitialization always runs on the thread that
/// initialized the apartment.
#[must_use = "dropping the apartment guard immediately uninitializes the WinRT apartment"]
pub(crate) struct ApartmentGuard<F: FnOnce()> {
    uninit: Option<F>,
    _not_send: PhantomData<*const ()>,
}

impl<F: FnOnce()> ApartmentGuard<F> {
    /// Enters the calling thread's apartment via `init` (returning a raw `HRESULT` value) and
    /// schedules `uninit` on drop only for `S_OK` / `S_FALSE`.
    ///
    /// Returns `Some` with no teardown callback on `RPC_E_CHANGED_MODE`, and `None` on any other
    /// failure `HRESULT`.
    pub(crate) fn enter(init: impl FnOnce() -> i32, uninit: F) -> Option<Self> {
        match classify_apartment_init(init()) {
            ApartmentInit::InitializedNeedsUninit => Some(Self {
                uninit: Some(uninit),
                _not_send: PhantomData,
            }),
            ApartmentInit::AlreadyInitializedOtherMode => Some(Self {
                uninit: None,
                _not_send: PhantomData,
            }),
            ApartmentInit::Failed => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn needs_uninit(&self) -> bool {
        self.uninit.is_some()
    }
}

impl<F: FnOnce()> Drop for ApartmentGuard<F> {
    fn drop(&mut self) {
        if let Some(uninit) = self.uninit.take() {
            uninit();
        }
    }
}

/// Returns the display name recorded for `identity`, falling back to `identity.id` when empty.
pub(crate) fn display_name(identity: &Identity) -> &str {
    if identity.name.is_empty() {
        identity.id.as_str()
    } else {
        identity.name.as_str()
    }
}

/// Writes `DisplayName` and, when `identity.icon` is `Some`, updates `IconUri`.
///
/// When `identity.icon` is `None`, any existing `IconUri` registry value (for example one written
/// by an installer) is left untouched instead of being removed.
pub(crate) fn write_app_id_values<E>(
    identity: &Identity,
    mut set_string: impl FnMut(&str, &str) -> Result<(), E>,
    format_err: impl Fn(&str, E) -> String,
) -> Result<(), String> {
    set_string("DisplayName", display_name(identity)).map_err(|e| format_err("DisplayName", e))?;
    if let Some(icon) = &identity.icon {
        let uri = icon.to_string_lossy();
        set_string("IconUri", uri.as_ref()).map_err(|e| format_err("IconUri", e))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
