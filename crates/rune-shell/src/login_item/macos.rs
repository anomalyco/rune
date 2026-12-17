//! macOS login-item backend via `SMAppService.mainAppService`,
//! `SMAppService.agentServiceWithPlistName:`, and `SMAppService.openSystemSettingsLoginItems`
//! (`ServiceManagement.framework`, macOS 13+).

use std::path::{Path, PathBuf};

use super::{LoginItemError, LoginItemOptions, LoginItemStatus};

/// `SMAppServiceStatusNotRegistered`.
#[doc(hidden)] pub const SM_STATUS_NOT_REGISTERED: isize = 0;
/// `SMAppServiceStatusEnabled`.
#[doc(hidden)] pub const SM_STATUS_ENABLED: isize = 1;
/// `SMAppServiceStatusRequiresApproval`.
#[doc(hidden)] pub const SM_STATUS_REQUIRES_APPROVAL: isize = 2;
/// `SMAppServiceStatusNotFound`.
#[doc(hidden)] pub const SM_STATUS_NOT_FOUND: isize = 3;

/// `EPERM` / `kSMErrorLaunchDeniedByUser` error code reported by `SMAppService`.
#[doc(hidden)] pub const SM_ERROR_OPERATION_NOT_PERMITTED: isize = 1;

/// Relative path inside a macOS `.app` bundle where `SMAppService.agentServiceWithPlistName:`
/// expects LaunchAgent property list files to live.
#[doc(hidden)] pub const LAUNCH_AGENTS_REL_DIR: &str = "Contents/Library/LaunchAgents";

/// Which `SMAppService` entry a macOS login-item operation targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MacosServiceTarget<'a> {
    /// `SMAppService.mainAppService` for the running `.app` bundle.
    MainApp,
    /// `SMAppService.agentServiceWithPlistName:` for `Contents/Library/LaunchAgents/<plist>`.
    AgentPlist(&'a str),
}

impl<'a> MacosServiceTarget<'a> {
    #[doc(hidden)] pub fn from_options(options: &'a LoginItemOptions) -> Self {
        match options.macos_agent_plist_name() {
            Some(plist) => Self::AgentPlist(plist),
            None => Self::MainApp,
        }
    }
}

/// Returns the expected bundle path for a macOS LaunchAgent property list:
/// `<bundle>/Contents/Library/LaunchAgents/<plist_name>`.
#[doc(hidden)] pub fn agent_plist_path(bundle_path: &Path, plist_name: &str) -> PathBuf {
    bundle_path
        .join("Contents")
        .join("Library")
        .join("LaunchAgents")
        .join(plist_name)
}

/// Resolves the running `.app` bundle path when `NSBundle.mainBundle` reports both a non-empty
/// bundle identifier and a `.app` bundle path.
#[doc(hidden)] pub fn app_bundle_path(bundle_id: Option<&str>, bundle_path: Option<&str>) -> Option<PathBuf> {
    let id = bundle_id?;
    let path = bundle_path?;
    if id.is_empty() || !path.ends_with(".app") {
        return None;
    }
    Some(PathBuf::from(path))
}

/// Maps an `SMAppServiceStatus` raw `NSInteger` value into [`LoginItemStatus`].
#[doc(hidden)] pub fn map_sm_status(raw: isize) -> LoginItemStatus {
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
#[doc(hidden)] pub fn classify_register_error(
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
#[doc(hidden)] pub fn classify_unregister_error(
    status_after: LoginItemStatus,
    description: String,
) -> Result<LoginItemStatus, LoginItemError> {
    if status_after == LoginItemStatus::Disabled {
        return Ok(LoginItemStatus::Disabled);
    }
    Err(LoginItemError::Failed(description))
}

/// Error payload extracted from an `NSError` returned by `SMAppService`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct SmError {
    #[doc(hidden)] pub code: isize,
    #[doc(hidden)] pub description: String,
}

/// Seam separating macOS `SMAppService` dispatch logic from live Objective-C calls so target
/// selection, missing-plist errors, and status/error mapping are unit-tested on all platforms.
#[doc(hidden)] pub trait SmBackend {
    type Service;

    fn supports_target(&self, target: MacosServiceTarget<'_>) -> bool;
    fn supports_open_settings(&self) -> bool;
    fn main_bundle_path(&self) -> Option<PathBuf>;
    fn plist_exists(&self, path: &Path) -> bool {
        path.is_file()
    }
    fn open_service(&self, target: MacosServiceTarget<'_>) -> Option<Self::Service>;
    fn service_status(&self, service: &Self::Service) -> LoginItemStatus;
    fn register(&self, service: &Self::Service) -> Result<(), SmError>;
    fn unregister(&self, service: &Self::Service) -> Result<(), SmError>;
    fn open_settings(&self);
}

#[cold]
#[inline(never)]
fn missing_plist_error(plist_name: &str) -> LoginItemError {
    LoginItemError::Failed(format!(
        "bundled macOS LaunchAgent plist \"{plist_name}\" was not found at {LAUNCH_AGENTS_REL_DIR}/{plist_name}"
    ))
}

#[cold]
#[inline(never)]
fn nil_service_error(target: MacosServiceTarget<'_>) -> LoginItemError {
    match target {
        MacosServiceTarget::MainApp => {
            LoginItemError::Failed("SMAppService.mainAppService returned nil".into())
        }
        MacosServiceTarget::AgentPlist(plist_name) => LoginItemError::Failed(format!(
            "SMAppService.agentServiceWithPlistName: returned nil for \"{plist_name}\""
        )),
    }
}

#[doc(hidden)] pub fn dispatch_status<B: SmBackend>(
    backend: &B,
    options: &LoginItemOptions,
) -> LoginItemStatus {
    let target = MacosServiceTarget::from_options(options);
    if !backend.supports_target(target) {
        return LoginItemStatus::Unsupported;
    }
    let Some(bundle_path) = backend.main_bundle_path() else {
        return LoginItemStatus::NotFound;
    };
    if let MacosServiceTarget::AgentPlist(plist_name) = target
        && !backend.plist_exists(&agent_plist_path(&bundle_path, plist_name))
    {
        return LoginItemStatus::NotFound;
    }
    let Some(service) = backend.open_service(target) else {
        return LoginItemStatus::NotFound;
    };
    backend.service_status(&service)
}

#[doc(hidden)] pub fn dispatch_enable<B: SmBackend>(
    backend: &B,
    options: &LoginItemOptions,
) -> Result<LoginItemStatus, LoginItemError> {
    let target = MacosServiceTarget::from_options(options);
    if !backend.supports_target(target) {
        return Err(LoginItemError::Unsupported("login items require macOS 13 or later".into()));
    }
    let Some(bundle_path) = backend.main_bundle_path() else {
        return Err(LoginItemError::Unsupported(
            "the app isn't running from an .app bundle with a bundle identifier".into(),
        ));
    };
    if let MacosServiceTarget::AgentPlist(plist_name) = target
        && !backend.plist_exists(&agent_plist_path(&bundle_path, plist_name))
    {
        return Err(missing_plist_error(plist_name));
    }
    let Some(service) = backend.open_service(target) else {
        return Err(nil_service_error(target));
    };
    let res = backend.register(&service);
    let after = backend.service_status(&service);
    match res {
        Ok(()) => Ok(after),
        Err(err) => classify_register_error(after, err.code, err.description),
    }
}

#[doc(hidden)] pub fn dispatch_disable<B: SmBackend>(
    backend: &B,
    options: &LoginItemOptions,
) -> Result<LoginItemStatus, LoginItemError> {
    let target = MacosServiceTarget::from_options(options);
    if !backend.supports_target(target) {
        return Err(LoginItemError::Unsupported("login items require macOS 13 or later".into()));
    }
    let Some(bundle_path) = backend.main_bundle_path() else {
        return Err(LoginItemError::Unsupported(
            "the app isn't running from an .app bundle with a bundle identifier".into(),
        ));
    };
    if let MacosServiceTarget::AgentPlist(plist_name) = target
        && !backend.plist_exists(&agent_plist_path(&bundle_path, plist_name))
    {
        return Err(missing_plist_error(plist_name));
    }
    let Some(service) = backend.open_service(target) else {
        return Err(nil_service_error(target));
    };
    let res = backend.unregister(&service);
    let after = backend.service_status(&service);
    match res {
        Ok(()) => Ok(after),
        Err(err) => classify_unregister_error(after, err.description),
    }
}

#[doc(hidden)] pub fn dispatch_open_settings<B: SmBackend>(backend: &B) -> Result<(), LoginItemError> {
    if !backend.supports_open_settings() {
        return Err(LoginItemError::Unsupported(
            "opening login item settings requires macOS 13 or later".into(),
        ));
    }
    backend.open_settings();
    Ok(())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod live {
    use std::path::PathBuf;

    use rune_objc::foundation::NSError;
    use rune_objc::{
        AnyObject, BOOL, NSString, Retained, autoreleasepool, from_objc_bool, lookup_class,
        msg_send, sel,
    };

    use super::{
        MacosServiceTarget, SmBackend, SmError, app_bundle_path, dispatch_disable,
        dispatch_enable, dispatch_open_settings, dispatch_status, map_sm_status,
    };
    use crate::login_item::{LoginItemError, LoginItemOptions, LoginItemStatus};

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}

    struct LiveSmBackend;

    impl SmBackend for LiveSmBackend {
        type Service = Retained<AnyObject>;

        fn supports_target(&self, target: MacosServiceTarget<'_>) -> bool {
            let Some(cls) = lookup_class(c"SMAppService") else {
                return false;
            };
            let selector = match target {
                MacosServiceTarget::MainApp => sel!(mainAppService),
                MacosServiceTarget::AgentPlist(_) => sel!(agentServiceWithPlistName:),
            };
            // SAFETY: `cls` is the `SMAppService` class object from `ServiceManagement.framework`;
            // `respondsToSelector:` is a standard `NSObject` class method invoked inside the
            // caller's `autoreleasepool`.
            let responds: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
            from_objc_bool(responds)
        }

        fn supports_open_settings(&self) -> bool {
            let Some(cls) = lookup_class(c"SMAppService") else {
                return false;
            };
            let selector = sel!(openSystemSettingsLoginItems);
            // SAFETY: `cls` is the `SMAppService` class object from `ServiceManagement.framework`;
            // `respondsToSelector:` is a standard `NSObject` class method invoked inside the
            // caller's `autoreleasepool`.
            let responds: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
            from_objc_bool(responds)
        }

        fn main_bundle_path(&self) -> Option<PathBuf> {
            // SAFETY: `NSBundle.mainBundle`, `bundleIdentifier`, and `bundlePath` are thread-safe
            // Foundation getters returning `+0` or nil; callers invoke this inside an `autoreleasepool`.
            unsafe {
                let ns_bundle = lookup_class(c"NSBundle")?;
                let bundle: *mut AnyObject = msg_send![ns_bundle, mainBundle];
                if bundle.is_null() {
                    return None;
                }
                let id_raw: *const AnyObject = msg_send![bundle, bundleIdentifier];
                let path_raw: *const AnyObject = msg_send![bundle, bundlePath];
                let id_str = NSString::retain_ptr(id_raw).map(|s| s.to_string_utf8());
                let path_str = NSString::retain_ptr(path_raw).map(|s| s.to_string_utf8());
                app_bundle_path(id_str.as_deref(), path_str.as_deref())
            }
        }

        fn open_service(&self, target: MacosServiceTarget<'_>) -> Option<Self::Service> {
            let cls = lookup_class(c"SMAppService")?;
            match target {
                MacosServiceTarget::MainApp => {
                    // SAFETY: `supports_target` already checked `+[SMAppService mainAppService]`;
                    // callers run inside an `autoreleasepool` and we retain a non-nil `+0` result.
                    unsafe {
                        let raw: *mut AnyObject = msg_send![cls, mainAppService];
                        Retained::retain_raw(raw)
                    }
                }
                MacosServiceTarget::AgentPlist(plist_name) => {
                    let ns_name = NSString::from_str(plist_name);
                    // SAFETY: `supports_target` already checked
                    // `+[SMAppService agentServiceWithPlistName:]`; `ns_name` is a valid
                    // `NSString` for the call inside the caller's `autoreleasepool`, and we
                    // retain a non-nil `+0` `SMAppService` result.
                    unsafe {
                        let raw: *mut AnyObject =
                            msg_send![cls, agentServiceWithPlistName: ns_name.as_objc_ptr()];
                        Retained::retain_raw(raw)
                    }
                }
            }
        }

        fn service_status(&self, service: &Self::Service) -> LoginItemStatus {
            // SAFETY: `service` is a valid retained `SMAppService` instance; `status` returns
            // `SMAppServiceStatus` (`NSInteger`).
            let raw: isize = unsafe { msg_send![service.as_ptr(), status] };
            map_sm_status(raw)
        }

        fn register(&self, service: &Self::Service) -> Result<(), SmError> {
            let mut err: *mut NSError = std::ptr::null_mut();
            // SAFETY: `service` is a valid retained `SMAppService` instance;
            // `registerAndReturnError:` returns `BOOL` and writes an autoreleased `NSError *` on failure.
            let ok: BOOL =
                unsafe { msg_send![service.as_ptr(), registerAndReturnError: &raw mut err] };
            if from_objc_bool(ok) {
                return Ok(());
            }
            // SAFETY: On `NO`, `registerAndReturnError:` writes a live autoreleased `NSError` or leaves `err` null.
            Err(match unsafe { err.as_ref() } {
                Some(err) => SmError {
                    code: err.code(),
                    description: err.localized_description().to_string_utf8(),
                },
                None => SmError {
                    code: -1,
                    description: "unknown ServiceManagement error".into(),
                },
            })
        }

        fn unregister(&self, service: &Self::Service) -> Result<(), SmError> {
            let mut err: *mut NSError = std::ptr::null_mut();
            // SAFETY: `service` is a valid retained `SMAppService` instance;
            // `unregisterAndReturnError:` returns `BOOL` and writes an autoreleased `NSError *` on failure.
            let ok: BOOL =
                unsafe { msg_send![service.as_ptr(), unregisterAndReturnError: &raw mut err] };
            if from_objc_bool(ok) {
                return Ok(());
            }
            // SAFETY: On `NO`, `unregisterAndReturnError:` writes a live autoreleased `NSError` or leaves `err` null.
            Err(match unsafe { err.as_ref() } {
                Some(err) => SmError {
                    code: err.code(),
                    description: err.localized_description().to_string_utf8(),
                },
                None => SmError {
                    code: -1,
                    description: "unknown ServiceManagement error".into(),
                },
            })
        }

        fn open_settings(&self) {
            let Some(cls) = lookup_class(c"SMAppService") else {
                return;
            };
            // SAFETY: `dispatch_open_settings` already checked
            // `+[SMAppService openSystemSettingsLoginItems]`, a zero-argument void class method
            // introduced in macOS 13; callers invoke this inside an `autoreleasepool`.
            let _: () = unsafe { msg_send![cls, openSystemSettingsLoginItems] };
        }
    }

    #[doc(hidden)] pub fn status(options: &LoginItemOptions) -> LoginItemStatus {
        autoreleasepool(|| dispatch_status(&LiveSmBackend, options))
    }

    #[doc(hidden)] pub fn enable(
        options: &LoginItemOptions,
    ) -> Result<LoginItemStatus, LoginItemError> {
        autoreleasepool(|| dispatch_enable(&LiveSmBackend, options))
    }

    #[doc(hidden)] pub fn disable(
        options: &LoginItemOptions,
    ) -> Result<LoginItemStatus, LoginItemError> {
        autoreleasepool(|| dispatch_disable(&LiveSmBackend, options))
    }

    #[doc(hidden)] pub fn open_settings() -> Result<(), LoginItemError> {
        autoreleasepool(|| dispatch_open_settings(&LiveSmBackend))
    }
}
