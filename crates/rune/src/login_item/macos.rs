//! macOS login-item backend via `SMAppService.mainAppService` (`ServiceManagement.framework`,
//! macOS 13+).

use super::{LoginItemError, LoginItemStatus};

/// `SMAppServiceStatusNotRegistered`.
pub(super) const SM_STATUS_NOT_REGISTERED: isize = 0;
/// `SMAppServiceStatusEnabled`.
pub(super) const SM_STATUS_ENABLED: isize = 1;
/// `SMAppServiceStatusRequiresApproval`.
pub(super) const SM_STATUS_REQUIRES_APPROVAL: isize = 2;
/// `SMAppServiceStatusNotFound`.
pub(super) const SM_STATUS_NOT_FOUND: isize = 3;

/// `EPERM` / `kSMErrorLaunchDeniedByUser` error code reported by `SMAppService`.
pub(super) const SM_ERROR_OPERATION_NOT_PERMITTED: isize = 1;

/// Maps an `SMAppServiceStatus` raw `NSInteger` value into [`LoginItemStatus`].
pub(super) fn map_sm_status(raw: isize) -> LoginItemStatus {
    match raw {
        SM_STATUS_NOT_REGISTERED => LoginItemStatus::Disabled,
        SM_STATUS_ENABLED => LoginItemStatus::Enabled,
        SM_STATUS_REQUIRES_APPROVAL => LoginItemStatus::RequiresApproval,
        SM_STATUS_NOT_FOUND => LoginItemStatus::NotFound,
        _ => LoginItemStatus::Unsupported,
    }
}

/// Classifies a failed `registerAndReturnError:` call using the post-call `status` and `NSError`.
///
/// Apple's `SMAppService` documentation notes that when the person has previously disabled the
/// login item in System Settings, `registerAndReturnError:` returns an `Operation not permitted`
/// error while `status` is `SMAppServiceStatusRequiresApproval`; surface that cleanly as
/// `Ok(LoginItemStatus::RequiresApproval)`.
pub(super) fn classify_register_error(
    status_after: LoginItemStatus,
    code: isize,
    description: String,
) -> Result<LoginItemStatus, LoginItemError> {
    if status_after == LoginItemStatus::RequiresApproval {
        return Ok(LoginItemStatus::RequiresApproval);
    }
    if code == SM_ERROR_OPERATION_NOT_PERMITTED {
        return Err(LoginItemError::Denied(description));
    }
    Err(LoginItemError::Failed(description))
}

/// Classifies a failed `unregisterAndReturnError:` call using the post-call `status`.
///
/// Unregistering an item that is already unregistered is treated as idempotent success.
pub(super) fn classify_unregister_error(
    status_after: LoginItemStatus,
    description: String,
) -> Result<LoginItemStatus, LoginItemError> {
    if status_after == LoginItemStatus::Disabled {
        return Ok(LoginItemStatus::Disabled);
    }
    Err(LoginItemError::Failed(description))
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) mod live {
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{msg_send, sel};
    use objc2_foundation::{NSError, NSString};

    use super::{classify_register_error, classify_unregister_error, map_sm_status};
    use crate::login_item::{LoginItemError, LoginItemOptions, LoginItemStatus};

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}

    fn is_bundled() -> bool {
        // SAFETY: `NSBundle.mainBundle`, `bundleIdentifier`, and `bundlePath` are thread-safe
        // Foundation getters; callers invoke this inside an `autoreleasepool`.
        unsafe {
            let Some(ns_bundle) = AnyClass::get(c"NSBundle") else { return false };
            let bundle: *mut AnyObject = msg_send![ns_bundle, mainBundle];
            if bundle.is_null() {
                return false;
            }
            let id: Option<Retained<NSString>> = msg_send![bundle, bundleIdentifier];
            let path: Option<Retained<NSString>> = msg_send![bundle, bundlePath];
            id.is_some() && path.is_some_and(|p| p.to_string().ends_with(".app"))
        }
    }

    fn main_app_service() -> Option<*mut AnyObject> {
        let cls = AnyClass::get(c"SMAppService")?;
        // SAFETY: `cls` is the `SMAppService` class object from `ServiceManagement.framework`;
        // `respondsToSelector:` guards the macOS 13+ `mainAppService` class getter before calling
        // it inside the caller's `autoreleasepool`.
        unsafe {
            let responds: Bool = msg_send![cls, respondsToSelector: sel!(mainAppService)];
            if !responds.as_bool() {
                return None;
            }
            let service: *mut AnyObject = msg_send![cls, mainAppService];
            (!service.is_null()).then_some(service)
        }
    }

    fn read_status(service: *mut AnyObject) -> LoginItemStatus {
        // SAFETY: `service` is a non-null `SMAppService` instance obtained from
        // `+[SMAppService mainAppService]`; `status` returns `SMAppServiceStatus` (`NSInteger`).
        let raw: isize = unsafe { msg_send![service, status] };
        map_sm_status(raw)
    }

    pub(in super::super) fn status(_options: &LoginItemOptions) -> LoginItemStatus {
        autoreleasepool(|_| {
            let Some(service) = main_app_service() else {
                return LoginItemStatus::Unsupported;
            };
            if !is_bundled() {
                return LoginItemStatus::NotFound;
            }
            read_status(service)
        })
    }

    pub(in super::super) fn enable(
        _options: &LoginItemOptions,
    ) -> Result<LoginItemStatus, LoginItemError> {
        autoreleasepool(|_| {
            let Some(service) = main_app_service() else {
                return Err(LoginItemError::Unsupported(
                    "login items require macOS 13 or later".into(),
                ));
            };
            if !is_bundled() {
                return Err(LoginItemError::Unsupported(
                    "the app isn't running from an .app bundle with a bundle identifier".into(),
                ));
            }
            // SAFETY: `service` is the non-null `SMAppService.mainAppService` singleton;
            // `registerAndReturnError:` returns `BOOL` and writes an autoreleased `NSError*` on
            // failure, which `objc2` translates into `Result<(), Retained<NSError>>`.
            let res: Result<(), Retained<NSError>> =
                unsafe { msg_send![service, registerAndReturnError: _] };
            let after = read_status(service);
            match res {
                Ok(()) => Ok(after),
                Err(err) => classify_register_error(
                    after,
                    err.code(),
                    err.localizedDescription().to_string(),
                ),
            }
        })
    }

    pub(in super::super) fn disable(
        _options: &LoginItemOptions,
    ) -> Result<LoginItemStatus, LoginItemError> {
        autoreleasepool(|_| {
            let Some(service) = main_app_service() else {
                return Err(LoginItemError::Unsupported(
                    "login items require macOS 13 or later".into(),
                ));
            };
            if !is_bundled() {
                return Err(LoginItemError::Unsupported(
                    "the app isn't running from an .app bundle with a bundle identifier".into(),
                ));
            }
            // SAFETY: `service` is the non-null `SMAppService.mainAppService` singleton;
            // `unregisterAndReturnError:` returns `BOOL` and writes an autoreleased `NSError*`
            // on failure, which `objc2` translates into `Result<(), Retained<NSError>>`.
            let res: Result<(), Retained<NSError>> =
                unsafe { msg_send![service, unregisterAndReturnError: _] };
            let after = read_status(service);
            match res {
                Ok(()) => Ok(after),
                Err(err) => {
                    classify_unregister_error(after, err.localizedDescription().to_string())
                }
            }
        })
    }
}
