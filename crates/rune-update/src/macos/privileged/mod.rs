//! Opt-in macOS `SMAppService` privileged-helper client, approval-state tracking, and supervisor
//! remote-swap bridge.
//!
//! Enabled strictly by the non-default `privileged-helper` Cargo feature. Never registers the
//! daemon during background checks, never changes `MacUpdateConfig`, `Target`, or `View`, and
//! refuses to register from any user-writable or non-root-owned install.

use std::ffi::CString;
use std::fs::File;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use crate::engine::UpdateEngine;
use crate::feed::FeedCandidate;
use crate::json::{self, JsonDecode, JsonEncode, Obj};
use crate::model::{Payload, PayloadFormat, StagePhase, UpdateError};
use crate::platform::{Report, StageStep};
use crate::privileged::xpc::XpcClient;
use crate::privileged::{
    Ed25519ArchiveSig, HelperErrorCode, HelperStateKind, PrivilegedHelperConfig, TxToken,
    validate_mac_identifier,
};
use crate::store::ApplyFailureKind;

use super::clone::check_writable_access;
use super::{MacPlatform, ReplaceableError, bundle};

pub const SM_STATUS_NOT_REGISTERED: isize = 0;
pub const SM_STATUS_ENABLED: isize = 1;
pub const SM_STATUS_REQUIRES_APPROVAL: isize = 2;
pub const SM_STATUS_NOT_FOUND: isize = 3;

/// `EPERM` returned by `SMAppService` in `NSPOSIXErrorDomain` when disabled by the user.
pub const SM_ERROR_EPERM: isize = 1;
/// `kSMErrorLaunchDeniedByUser` from `<ServiceManagement/SMErrors.h>`.
pub const SM_ERROR_LAUNCH_DENIED_BY_USER: isize = 11;
/// `kSMErrorAlreadyRegistered` from `<ServiceManagement/SMErrors.h>`.
pub const SM_ERROR_ALREADY_REGISTERED: isize = 12;

/// macOS `wheel` group ID.
const GID_WHEEL: u32 = 0;
/// macOS `admin` group ID.
const GID_ADMIN: u32 = 80;

pub(super) const ARCHIVE_FILE_NAME: &str = "payload.tar.zst";
pub(super) const SIG_FILE_NAME: &str = "payload.sig.json";
const APPROVAL_MARKER_FILE: &str = "privileged-helper-state";
const LAUNCH_DAEMONS_REL_DIR: &str = "Contents/Library/LaunchDaemons";

pub(super) const ENV_PRIVILEGED_HELPER: &str = "RUNE_UPDATE_PRIVILEGED_HELPER";
pub(super) const ENV_PRIVILEGED_REQ: &str = "RUNE_UPDATE_PRIVILEGED_REQ";
pub(super) const ENV_PRIVILEGED_ARCHIVE: &str = "RUNE_UPDATE_PRIVILEGED_ARCHIVE";
pub(super) const ENV_PRIVILEGED_SIG: &str = "RUNE_UPDATE_PRIVILEGED_SIG";
pub(super) const ENV_PRIVILEGED_PREPARE_SECS: &str = "RUNE_UPDATE_PRIVILEGED_PREPARE_SECS";
pub(super) const ENV_PRIVILEGED_CONTROL_SECS: &str = "RUNE_UPDATE_PRIVILEGED_CONTROL_SECS";

/// Returns `true` for internal privileged-handoff environment keys that must be scrubbed before
/// launching the replacement application.
pub(super) fn is_privileged_env_key(key: &str) -> bool {
    matches!(
        key,
        ENV_PRIVILEGED_HELPER
            | ENV_PRIVILEGED_REQ
            | ENV_PRIVILEGED_ARCHIVE
            | ENV_PRIVILEGED_SIG
            | ENV_PRIVILEGED_PREPARE_SECS
            | ENV_PRIVILEGED_CONTROL_SECS
    )
}

/// Approval state of the bundled `SMAppService` privileged updater `LaunchDaemon`.
///
/// Exposed via additive side-channel methods on [`MacPlatform`] so opting in never breaks
/// exhaustive matches on `machine::Target` or `machine::View`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperApprovalStatus {
    /// The daemon has not been registered yet.
    NotRegistered,
    /// Registered and waiting for first-time admin approval in System Settings → Login Items.
    RequiresApproval,
    /// Approved and enabled by an administrator (or MDM Managed Login Items).
    Approved,
    /// The user previously declined or disabled/revoked the daemon in System Settings (detected
    /// from `kSMErrorLaunchDeniedByUser` / `EPERM` or a transition away from a prior `Approved`
    /// state).
    DeclinedOrRevoked,
    /// The daemon plist or service was not found in the running `.app` bundle.
    NotFound,
    /// Unsupported on this macOS release (requires macOS 13+) or not configured on `MacPlatform`.
    Unsupported,
}

/// Persisted marker distinguishing first-time `RequiresApproval` from revoked/declined approval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ApprovalHistory {
    #[default]
    None,
    WasApproved,
    WasDenied,
}

impl ApprovalHistory {
    fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path).ok().as_deref().map(str::trim) {
            Some("approved") => Self::WasApproved,
            Some("denied") => Self::WasDenied,
            _ => Self::None,
        }
    }

    fn save(self, path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        match self {
            Self::None => {
                std::fs::remove_file(path).ok();
            }
            Self::WasApproved => {
                std::fs::write(path, b"approved\n").ok();
            }
            Self::WasDenied => {
                std::fs::write(path, b"denied\n").ok();
            }
        }
    }
}

/// Maps a raw `SMAppServiceStatus` `NSInteger` and prior [`ApprovalHistory`] into
/// [`HelperApprovalStatus`] plus the updated history.
pub(crate) fn classify_sm_status(
    raw: isize,
    history: ApprovalHistory,
) -> (HelperApprovalStatus, ApprovalHistory) {
    match raw {
        SM_STATUS_ENABLED => (HelperApprovalStatus::Approved, ApprovalHistory::WasApproved),
        SM_STATUS_REQUIRES_APPROVAL => match history {
            ApprovalHistory::WasApproved | ApprovalHistory::WasDenied => {
                (HelperApprovalStatus::DeclinedOrRevoked, history)
            }
            ApprovalHistory::None => (HelperApprovalStatus::RequiresApproval, history),
        },
        SM_STATUS_NOT_REGISTERED => match history {
            ApprovalHistory::WasApproved => {
                (HelperApprovalStatus::DeclinedOrRevoked, history)
            }
            ApprovalHistory::WasDenied => (HelperApprovalStatus::DeclinedOrRevoked, history),
            ApprovalHistory::None => (HelperApprovalStatus::NotRegistered, history),
        },
        SM_STATUS_NOT_FOUND => (HelperApprovalStatus::NotFound, history),
        _ => (HelperApprovalStatus::Unsupported, history),
    }
}

/// Classifies a failed `registerAndReturnError:` call using the post-call raw status and error code.
pub(crate) fn classify_register_error(
    raw_status_after: isize,
    code: isize,
    description: String,
    history: ApprovalHistory,
) -> Result<(HelperApprovalStatus, ApprovalHistory), String> {
    if code == SM_ERROR_ALREADY_REGISTERED {
        return Ok(classify_sm_status(raw_status_after, history));
    }
    if code == SM_ERROR_LAUNCH_DENIED_BY_USER || code == SM_ERROR_EPERM {
        return Ok((
            HelperApprovalStatus::DeclinedOrRevoked,
            ApprovalHistory::WasDenied,
        ));
    }
    if raw_status_after == SM_STATUS_REQUIRES_APPROVAL {
        return Ok(classify_sm_status(raw_status_after, history));
    }
    Err(description)
}

/// Error returned by `SMAppService` registration/unregistration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SmError {
    pub(crate) code: isize,
    pub(crate) description: String,
}

/// Seam separating `SMAppService` dispatch logic from live Objective-C calls for unit testing.
pub(crate) trait DaemonSmBackend {
    type Service;
    fn supports_daemon(&self) -> bool;
    fn supports_open_settings(&self) -> bool;
    fn open_daemon(&self, plist_name: &str) -> Option<Self::Service>;
    fn raw_status(&self, service: &Self::Service) -> isize;
    fn register(&self, service: &Self::Service) -> Result<(), SmError>;
    fn unregister(&self, service: &Self::Service) -> Result<(), SmError>;
    fn open_settings(&self);
}

pub(crate) fn daemon_plist_path(bundle_path: &Path, plist_name: &str) -> PathBuf {
    bundle_path.join(LAUNCH_DAEMONS_REL_DIR).join(plist_name)
}

pub(crate) fn dispatch_status<B: DaemonSmBackend>(
    backend: &B,
    bundle_path: &Path,
    plist_name: &str,
    history: ApprovalHistory,
) -> (HelperApprovalStatus, ApprovalHistory) {
    if !backend.supports_daemon() {
        return (HelperApprovalStatus::Unsupported, history);
    }
    if !daemon_plist_path(bundle_path, plist_name).is_file() {
        return (HelperApprovalStatus::NotFound, history);
    }
    let Some(svc) = backend.open_daemon(plist_name) else {
        return (HelperApprovalStatus::NotFound, history);
    };
    classify_sm_status(backend.raw_status(&svc), history)
}

pub(crate) fn dispatch_register<B: DaemonSmBackend>(
    backend: &B,
    bundle_path: &Path,
    plist_name: &str,
    history: ApprovalHistory,
    open_settings_if_pending: bool,
) -> Result<(HelperApprovalStatus, ApprovalHistory), String> {
    if !backend.supports_daemon() {
        return Err("privileged updater helper requires macOS 13 or later".to_owned());
    }
    let plist = daemon_plist_path(bundle_path, plist_name);
    if !plist.is_file() {
        return Err(format!(
            "bundled LaunchDaemon plist not found at {}",
            plist.display()
        ));
    }
    let svc = backend.open_daemon(plist_name).ok_or_else(|| {
        format!("SMAppService.daemonServiceWithPlistName: returned nil for {plist_name:?}")
    })?;
    let res = backend.register(&svc);
    let after = backend.raw_status(&svc);
    let (status, next_history) = match res {
        Ok(()) => classify_sm_status(after, history),
        Err(err) => classify_register_error(after, err.code, err.description, history)?,
    };
    if open_settings_if_pending
        && matches!(
            status,
            HelperApprovalStatus::RequiresApproval | HelperApprovalStatus::DeclinedOrRevoked
        )
        && backend.supports_open_settings()
    {
        backend.open_settings();
    }
    Ok((status, next_history))
}

/// Verifies the install is eligible to register a root `SMAppService` helper:
/// `check_replaceable_reason` must be `PermissionDenied`, every component from `/` to `app` must
/// be a real root-owned directory (no symlinks, not world-writable, group-writable only by `wheel`
/// or `admin`), and neither `app` nor its parent may be writable by the calling user.
pub fn check_registration_precondition(app: &Path, app_name: &str) -> Result<(), String> {
    match bundle::check_replaceable_reason(app, app_name) {
        Err(ReplaceableError::PermissionDenied { .. }) => {}
        Ok(()) => {
            return Err(
                "refusing to register privileged helper for a user-writable install".to_owned(),
            );
        }
        Err(other) => {
            return Err(format!(
                "refusing to register privileged helper: {other}"
            ));
        }
    }
    if !app.is_absolute() {
        return Err("app bundle path must be absolute".to_owned());
    }
    let parent = app
        .parent()
        .ok_or_else(|| "app bundle has no parent directory".to_owned())?;
    let mut cur = PathBuf::new();
    for comp in app.components() {
        match comp {
            Component::RootDir => cur.push("/"),
            Component::Normal(seg) => cur.push(seg),
            _ => return Err(format!("app bundle path is not canonical: {}", app.display())),
        }
        let meta = std::fs::symlink_metadata(&cur)
            .map_err(|e| format!("could not inspect {}: {e}", cur.display()))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "refusing to register privileged helper through symlink or non-directory {}",
                cur.display()
            ));
        }
        check_root_owned_dir_mode(&cur, meta.uid(), meta.gid(), meta.mode())?;
    }
    if check_writable_access(parent).is_ok() || check_writable_access(app).is_ok() {
        return Err("refusing to register privileged helper: install is writable by caller".to_owned());
    }
    Ok(())
}

pub(crate) fn check_root_owned_dir_mode(
    path: &Path,
    uid: u32,
    gid: u32,
    mode: u32,
) -> Result<(), String> {
    if uid != 0 {
        return Err(format!(
            "refusing to register privileged helper: {} is owned by uid {uid}, expected root",
            path.display()
        ));
    }
    if (mode & 0o002) != 0 {
        return Err(format!(
            "refusing to register privileged helper: {} is world-writable",
            path.display()
        ));
    }
    if (mode & 0o020) != 0 && gid != GID_WHEEL && gid != GID_ADMIN {
        return Err(format!(
            "refusing to register privileged helper: {} is group-writable by non-admin gid {gid}",
            path.display()
        ));
    }
    Ok(())
}

#[allow(unsafe_code)]
mod live {
    use rune_objc::foundation::NSError;
    use rune_objc::{
        AnyObject, BOOL, NSString, Retained, from_objc_bool, lookup_class, msg_send, sel,
    };

    use super::{DaemonSmBackend, SmError};

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}

    pub(super) struct LiveDaemonSmBackend;

    impl DaemonSmBackend for LiveDaemonSmBackend {
        type Service = Retained<AnyObject>;

        fn supports_daemon(&self) -> bool {
            let Some(cls) = lookup_class(c"SMAppService") else {
                return false;
            };
            let selector = sel!(daemonServiceWithPlistName:);
            // SAFETY: `cls` is `SMAppService`; `respondsToSelector:` is a standard `NSObject` method.
            let ok: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
            from_objc_bool(ok)
        }

        fn supports_open_settings(&self) -> bool {
            let Some(cls) = lookup_class(c"SMAppService") else {
                return false;
            };
            let selector = sel!(openSystemSettingsLoginItems);
            // SAFETY: `cls` is `SMAppService`; `respondsToSelector:` is a standard `NSObject` method.
            let ok: BOOL = unsafe { msg_send![cls, respondsToSelector: selector] };
            from_objc_bool(ok)
        }

        fn open_daemon(&self, plist_name: &str) -> Option<Self::Service> {
            let cls = lookup_class(c"SMAppService")?;
            let ns_name = NSString::from_str(plist_name);
            // SAFETY: `supports_daemon` verified `+[SMAppService daemonServiceWithPlistName:]`;
            // called inside an `autoreleasepool` and retains any non-nil `+0` result.
            unsafe {
                let raw: *mut AnyObject =
                    msg_send![cls, daemonServiceWithPlistName: ns_name.as_objc_ptr()];
                Retained::retain_raw(raw)
            }
        }

        fn raw_status(&self, service: &Self::Service) -> isize {
            // SAFETY: `service` is a valid retained `SMAppService` instance.
            unsafe { msg_send![service.as_ptr(), status] }
        }

        fn register(&self, service: &Self::Service) -> Result<(), SmError> {
            let mut err: *mut NSError = std::ptr::null_mut();
            // SAFETY: `service` is a valid retained `SMAppService`; `registerAndReturnError:`
            // returns `BOOL` and writes an autoreleased `NSError *` on `NO`.
            let ok: BOOL =
                unsafe { msg_send![service.as_ptr(), registerAndReturnError: &raw mut err] };
            if from_objc_bool(ok) {
                return Ok(());
            }
            // SAFETY: `err` is null or a live autoreleased `NSError` inside the caller's pool.
            Err(match unsafe { err.as_ref() } {
                Some(e) => SmError {
                    code: e.code(),
                    description: e.localized_description().to_string_utf8(),
                },
                None => SmError {
                    code: -1,
                    description: "unknown ServiceManagement error".to_owned(),
                },
            })
        }

        fn unregister(&self, service: &Self::Service) -> Result<(), SmError> {
            let mut err: *mut NSError = std::ptr::null_mut();
            // SAFETY: `service` is a valid retained `SMAppService`; `unregisterAndReturnError:`
            // returns `BOOL` and writes an autoreleased `NSError *` on `NO`.
            let ok: BOOL =
                unsafe { msg_send![service.as_ptr(), unregisterAndReturnError: &raw mut err] };
            if from_objc_bool(ok) {
                return Ok(());
            }
            // SAFETY: `err` is null or a live autoreleased `NSError` inside the caller's pool.
            Err(match unsafe { err.as_ref() } {
                Some(e) => SmError {
                    code: e.code(),
                    description: e.localized_description().to_string_utf8(),
                },
                None => SmError {
                    code: -1,
                    description: "unknown ServiceManagement error".to_owned(),
                },
            })
        }

        fn open_settings(&self) {
            let Some(cls) = lookup_class(c"SMAppService") else {
                return;
            };
            // SAFETY: `supports_open_settings` verified `+[SMAppService openSystemSettingsLoginItems]`.
            let _: () = unsafe { msg_send![cls, openSystemSettingsLoginItems] };
        }
    }
}

/// Opens **System Settings → Login Items** on macOS 13+.
pub fn open_login_items_settings() -> Result<(), String> {
    rune_objc::autoreleasepool(|| {
        let backend = live::LiveDaemonSmBackend;
        if !backend.supports_open_settings() {
            return Err("opening Login Items settings requires macOS 13 or later".to_owned());
        }
        backend.open_settings();
        Ok(())
    })
}

pub(super) struct PrivilegedClientState {
    pub(super) config: PrivilegedHelperConfig,
    pub(super) peer_requirement: String,
    marker_path: PathBuf,
    last_status: Mutex<Option<HelperApprovalStatus>>,
}

impl PrivilegedClientState {
    pub(super) fn new(config: PrivilegedHelperConfig, updates_dir: &Path) -> Result<Self, String> {
        config.validate()?;
        let peer_requirement = config.peer_requirement()?;
        Ok(Self {
            config,
            peer_requirement,
            marker_path: updates_dir.join(APPROVAL_MARKER_FILE),
            last_status: Mutex::new(None),
        })
    }

    pub(super) fn refresh_status(&self, bundle_path: &Path) -> HelperApprovalStatus {
        let history = ApprovalHistory::load(&self.marker_path);
        let (status, next_history) = rune_objc::autoreleasepool(|| {
            dispatch_status(
                &live::LiveDaemonSmBackend,
                bundle_path,
                &self.config.plist_name,
                history,
            )
        });
        if next_history != history {
            next_history.save(&self.marker_path);
        }
        if let Ok(mut slot) = self.last_status.lock() {
            *slot = Some(status);
        }
        status
    }

    pub(super) fn cached_or_refresh(&self, bundle_path: &Path) -> HelperApprovalStatus {
        if let Ok(slot) = self.last_status.lock()
            && let Some(st) = *slot
        {
            return st;
        }
        self.refresh_status(bundle_path)
    }

    fn connect(&self) -> Result<XpcClient, String> {
        XpcClient::connect(
            &self.config.helper_identifier,
            &self.peer_requirement,
            self.config.prepare_timeout,
            self.config.control_timeout,
        )
        .map_err(|e| e.to_string())
    }
}

mod handoff;
pub(super) use handoff::{PrivilegedHandoff, PrivilegedSwap, stage_privileged_archive};

impl MacPlatform {
    /// Opts this [`MacPlatform`] into an `SMAppService` privileged updater `LaunchDaemon`.
    ///
    /// Does not register the daemon or touch `MacUpdateConfig`, `Target`, or `View`. When the
    /// running bundle is already writable by the current user, the helper is never used.
    pub fn with_privileged_helper(mut self, config: PrivilegedHelperConfig) -> Result<Self, String> {
        let state = PrivilegedClientState::new(config, &self.updates_dir)?;
        self.privileged = Some(state);
        Ok(self)
    }

    /// Returns the last observed [`HelperApprovalStatus`] (querying `SMAppService` once if unset).
    pub fn privileged_helper_status(&self) -> HelperApprovalStatus {
        let Some(ref state) = self.privileged else {
            return HelperApprovalStatus::Unsupported;
        };
        state.cached_or_refresh(&self.bundle.path)
    }

    /// Re-reads `SMAppService.status` (call when the app regains focus after opening System Settings).
    pub fn refresh_privileged_helper_status(&self) -> HelperApprovalStatus {
        let Some(ref state) = self.privileged else {
            return HelperApprovalStatus::Unsupported;
        };
        state.refresh_status(&self.bundle.path)
    }

    /// Explicitly requests one-time `SMAppService` daemon registration in response to user action.
    ///
    /// Refuses to register when the install is user-writable or not root-owned. When macOS reports
    /// `RequiresApproval` or `DeclinedOrRevoked`, opens **System Settings → Login Items**.
    pub fn request_privileged_helper_approval(&self) -> Result<HelperApprovalStatus, String> {
        let state = self
            .privileged
            .as_ref()
            .ok_or_else(|| "privileged helper is not configured".to_owned())?;
        check_registration_precondition(&self.bundle.path, &self.config.app_name)?;
        let history = ApprovalHistory::load(&state.marker_path);
        let (status, next_history) = rune_objc::autoreleasepool(|| {
            dispatch_register(
                &live::LiveDaemonSmBackend,
                &self.bundle.path,
                &state.config.plist_name,
                history,
                true,
            )
        })?;
        next_history.save(&state.marker_path);
        if let Ok(mut slot) = state.last_status.lock() {
            *slot = Some(status);
        }
        Ok(status)
    }

    /// Unregisters and re-registers the bundled daemon after a committed update changed the helper
    /// executable or plist.
    pub fn reregister_privileged_helper(&self) -> Result<HelperApprovalStatus, String> {
        let state = self
            .privileged
            .as_ref()
            .ok_or_else(|| "privileged helper is not configured".to_owned())?;
        check_registration_precondition(&self.bundle.path, &self.config.app_name)?;
        let history = ApprovalHistory::load(&state.marker_path);
        let (status, next_history) = rune_objc::autoreleasepool(|| {
            let backend = live::LiveDaemonSmBackend;
            if !backend.supports_daemon() {
                return Err("privileged updater helper requires macOS 13 or later".to_owned());
            }
            if let Some(svc) = backend.open_daemon(&state.config.plist_name) {
                backend.unregister(&svc).ok();
            }
            dispatch_register(
                &backend,
                &self.bundle.path,
                &state.config.plist_name,
                history,
                false,
            )
        })?;
        next_history.save(&state.marker_path);
        if let Ok(mut slot) = state.last_status.lock() {
            *slot = Some(status);
        }
        Ok(status)
    }

    /// Opens **System Settings → Login Items** on macOS 13+.
    pub fn open_login_items_settings() -> Result<(), String> {
        open_login_items_settings()
    }

    /// Finalizes an orphaned `Swapped` transaction after a supervisor crash, if the helper is
    /// currently approved and waiting on this newly launched executable's version and inode.
    ///
    /// Returns `Ok(true)` if a pending swap was committed, `Ok(false)` if none was pending.
    pub fn commit_pending_privileged_update(&self) -> Result<bool, String> {
        let Some(ref state) = self.privileged else {
            return Ok(false);
        };
        if state.refresh_status(&self.bundle.path) != HelperApprovalStatus::Approved {
            return Ok(false);
        }
        let client = state.connect()?;
        let st = client.status().map_err(|e| e.to_string())?;
        if st.state != HelperStateKind::Swapped
            || st.pending_version.as_deref() != Some(self.bundle.version.as_str())
        {
            return Ok(false);
        }
        client
            .commit_pending(&self.bundle.version)
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Returns `true` when the bundle cannot be replaced due to `PermissionDenied` and the
    /// configured privileged helper is currently `Approved` (never registers).
    pub(super) fn uses_privileged_helper(&self) -> bool {
        let Some(ref state) = self.privileged else {
            return false;
        };
        matches!(
            bundle::check_replaceable_reason(&self.bundle.path, &self.config.app_name),
            Err(ReplaceableError::PermissionDenied { .. })
        ) && state.refresh_status(&self.bundle.path) == HelperApprovalStatus::Approved
    }

    /// Checks whether a `PermissionDenied` bundle should propagate privileged-handoff env vars to
    /// the `--apply-update` supervisor, failing without recording `FailedApply` if approval was
    /// revoked before install.
    pub(super) fn configure_privileged_handoff(
        &self,
        cmd: &mut Command,
        ready_dir: &Path,
    ) -> Result<(), String> {
        let Err(ReplaceableError::PermissionDenied { .. }) =
            bundle::check_replaceable_reason(&self.bundle.path, &self.config.app_name)
        else {
            return Ok(());
        };
        let Some(ref state) = self.privileged else {
            return Ok(());
        };
        let status = state.refresh_status(&self.bundle.path);
        if status != HelperApprovalStatus::Approved {
            return Err(format!(
                "privileged updater helper is not approved ({status:?}); download the update manually"
            ));
        }
        let archive = ready_dir.join(ARCHIVE_FILE_NAME);
        if !archive.is_file() {
            return Err("staged privileged update is missing payload.tar.zst".to_owned());
        }
        cmd.env(ENV_PRIVILEGED_HELPER, &state.config.helper_identifier)
            .env(ENV_PRIVILEGED_REQ, &state.peer_requirement)
            .env(ENV_PRIVILEGED_ARCHIVE, &archive)
            .env(
                ENV_PRIVILEGED_PREPARE_SECS,
                state.config.prepare_timeout.as_secs().max(1).to_string(),
            )
            .env(
                ENV_PRIVILEGED_CONTROL_SECS,
                state.config.control_timeout.as_secs().max(1).to_string(),
            );
        let sig = ready_dir.join(SIG_FILE_NAME);
        if sig.is_file() {
            cmd.env(ENV_PRIVILEGED_SIG, &sig);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct FakeSm {
        supported: bool,
        status: Cell<isize>,
        reg_result: Option<SmError>,
        opened_settings: Cell<usize>,
    }

    impl DaemonSmBackend for FakeSm {
        type Service = ();
        fn supports_daemon(&self) -> bool { self.supported }
        fn supports_open_settings(&self) -> bool { self.supported }
        fn open_daemon(&self, _plist_name: &str) -> Option<()> { Some(()) }
        fn raw_status(&self, _service: &()) -> isize { self.status.get() }
        fn register(&self, _service: &()) -> Result<(), SmError> {
            match &self.reg_result {
                Some(e) => Err(e.clone()),
                None => Ok(()),
            }
        }
        fn unregister(&self, _service: &()) -> Result<(), SmError> { Ok(()) }
        fn open_settings(&self) { self.opened_settings.set(self.opened_settings.get() + 1); }
    }

    #[test]
    fn approval_status_distinguishes_pending_approved_and_revoked() {
        let dir = std::env::temp_dir().join(format!("rune-sm-test-{}.app", std::process::id()));
        let plist_dir = dir.join(LAUNCH_DAEMONS_REL_DIR);
        std::fs::create_dir_all(&plist_dir).unwrap();
        std::fs::write(plist_dir.join("com.example.updater.plist"), b"<plist/>").unwrap();

        let sm = FakeSm {
            supported: true,
            status: Cell::new(SM_STATUS_NOT_REGISTERED),
            reg_result: None,
            opened_settings: Cell::new(0),
        };
        let (st, hist) = dispatch_status(&sm, &dir, "com.example.updater.plist", ApprovalHistory::None);
        assert_eq!(st, HelperApprovalStatus::NotRegistered);

        sm.status.set(SM_STATUS_REQUIRES_APPROVAL);
        let (st, hist) = dispatch_register(&sm, &dir, "com.example.updater.plist", hist, true).unwrap();
        assert_eq!(st, HelperApprovalStatus::RequiresApproval);
        assert_eq!(sm.opened_settings.get(), 1);

        sm.status.set(SM_STATUS_ENABLED);
        let (st, hist) = dispatch_status(&sm, &dir, "com.example.updater.plist", hist);
        assert_eq!(st, HelperApprovalStatus::Approved);
        assert_eq!(hist, ApprovalHistory::WasApproved);

        // Revoked in System Settings -> DeclinedOrRevoked (not first-time RequiresApproval).
        sm.status.set(SM_STATUS_REQUIRES_APPROVAL);
        let (st, _) = dispatch_status(&sm, &dir, "com.example.updater.plist", hist);
        assert_eq!(st, HelperApprovalStatus::DeclinedOrRevoked);

        // Explicit kSMErrorLaunchDeniedByUser -> DeclinedOrRevoked.
        let denied = FakeSm {
            supported: true,
            status: Cell::new(SM_STATUS_REQUIRES_APPROVAL),
            reg_result: Some(SmError { code: SM_ERROR_LAUNCH_DENIED_BY_USER, description: "denied".into() }),
            opened_settings: Cell::new(0),
        };
        let (st, hist) = dispatch_register(&denied, &dir, "com.example.updater.plist", ApprovalHistory::None, true).unwrap();
        assert_eq!(st, HelperApprovalStatus::DeclinedOrRevoked);
        assert_eq!(hist, ApprovalHistory::WasDenied);
        assert_eq!(denied.opened_settings.get(), 1);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn root_owned_dir_mode_rejects_unsafe_permissions() {
        let p = Path::new("/Applications");
        assert!(check_root_owned_dir_mode(p, 0, 80, 0o40775).is_ok());
        assert!(check_root_owned_dir_mode(p, 0, 0, 0o40755).is_ok());
        assert!(check_root_owned_dir_mode(p, 501, 20, 0o40755).is_err());
        assert!(check_root_owned_dir_mode(p, 0, 0, 0o40777).is_err());
        assert!(check_root_owned_dir_mode(p, 0, 20, 0o40775).is_err());
    }
}
