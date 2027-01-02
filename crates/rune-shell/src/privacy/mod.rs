//! OS privacy permission checks and System Settings pane deep-links: [`status`], [`request`],
//! [`open_settings_supported`], [`open_system_settings`], [`open_privacy_settings`], and
//! [`open_app_settings`].
//!
//! This module lives behind the `desktop-shell` feature and keeps `Tx::open_url`'s
//! `http:`/`https:`/`mailto:` allowlist untouched: only the fixed, typed OS settings URIs below are
//! passed to the platform launcher.
//!
//! # Platform behavior
//!
//! - **macOS:**
//!   - [`Permission::Accessibility`]: `AXIsProcessTrusted` / `AXIsProcessTrustedWithOptions`
//!     (`ApplicationServices.framework`).
//!   - [`Permission::ScreenRecording`]: `CGPreflightScreenCaptureAccess` /
//!     `CGRequestScreenCaptureAccess` (resolved lazily via `dlsym` from `CoreGraphics.framework`;
//!     returns [`PermissionStatus::Unsupported`] when absent on macOS < 10.15).
//!   - [`Permission::InputMonitoring`]: `CGPreflightListenEventAccess` /
//!     `CGRequestListenEventAccess` (resolved lazily via `dlsym` from `CoreGraphics.framework`;
//!     returns [`PermissionStatus::Unsupported`] when absent on macOS < 10.15).
//!   - [`Permission::Microphone`] and [`Permission::Camera`]: `AVCaptureDevice` loaded lazily via
//!     `dlopen` of `AVFoundation.framework` so `desktop-shell` does not force-link `AVFoundation`.
//!     On `.app` bundles, [`request`] verifies `NSMicrophoneUsageDescription` /
//!     `NSCameraUsageDescription` in `Info.plist` is a non-empty, non-whitespace `NSString` first
//!     and reports [`PermissionStatus::Denied`] otherwise instead of triggering a TCC abort.
//!   - Accessibility, Screen Recording, and Input Monitoring only expose a boolean check on macOS,
//!     so `false` maps to [`PermissionStatus::Denied`] and [`request`] still invokes the OS prompt
//!     or registration call.
//!   - [`open_system_settings`] opens `x-apple.systempreferences:com.apple.preference.security?...`
//!     (and `x-apple.systempreferences:com.apple.settings.Storage` for
//!     [`SystemSettingsPane::Storage`]) via `NSWorkspace`, and returns
//!     [`PrivacyError::Unsupported`] for [`SystemSettingsPane::App`].
//! - **Windows:**
//!   - [`status`] and [`request`] return [`PermissionStatus::Unsupported`] (no app-level query or
//!     prompt is performed here).
//!   - [`open_system_settings`] opens `ms-settings:privacy-microphone`,
//!     `ms-settings:privacy-webcam`, and `ms-settings:storagesense` via `ShellExecuteW`, and
//!     returns [`PrivacyError::Unsupported`] for panes with no direct Windows equivalent.
//! - **iOS and Android:**
//!   - [`status`] and [`request`] return [`PermissionStatus::Unsupported`].
//!   - [`open_system_settings`] supports [`SystemSettingsPane::App`] (also via
//!     [`open_app_settings`]): iOS opens UIKit's public `UIApplicationOpenSettingsURLString` via
//!     `UIApplication.openURL:options:completionHandler:` on the main thread, and Android launches
//!     `Settings.ACTION_APPLICATION_DETAILS_SETTINGS` with `package:<packageName>` and
//!     `Intent.FLAG_ACTIVITY_NEW_TASK`. Other panes return [`PrivacyError::Unsupported`].
//! - **Linux, web (`wasm32`), and other platforms:**
//!   - [`status`] and [`request`] return [`PermissionStatus::Unsupported`],
//!     [`open_settings_supported`] returns `false`, and [`open_system_settings`] returns
//!     [`PrivacyError::Unsupported`].
//!
//! # Headless / memory mode
//!
//! Headless runs (`--snap`, `--script`, `--tree`, `--html`, `App::headless_runtime`, tests,
//! `test-hooks`, and `RUNE_PRIVACY=memory`) never query the host OS or launch System Settings. Use
//! [`set_headless_status`], [`set_headless_request_result`], [`clear_headless_status`],
//! [`clear_headless_state`], and [`take_open_settings_requests`] to drive and inspect privacy
//! flows deterministically.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Mutex, OnceLock};

#[cfg(any(test, target_os = "macos"))]
mod macos;

/// Environment variable that, when set to `memory`, switches this module to the process-wide
/// in-memory backend instead of touching the host OS.
pub const MEMORY_ENV: &str = "RUNE_PRIVACY";

/// An operating system privacy permission that can be queried or requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Permission {
    /// Accessibility / assistive UI automation access.
    Accessibility,
    /// Screen and system-audio recording access.
    ScreenRecording,
    /// Global keyboard/input event monitoring access.
    InputMonitoring,
    /// Microphone / audio capture access.
    Microphone,
    /// Camera / video capture access.
    Camera,
}

/// Authorization status reported for a [`Permission`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PermissionStatus {
    /// The person has not been asked yet.
    NotDetermined,
    /// Access is granted.
    Granted,
    /// Access is denied (or not yet enabled on macOS boolean-only checks).
    Denied,
    /// Access is restricted by system policy (for example parental controls or MDM).
    Restricted,
    /// This platform or environment does not support querying or requesting the permission.
    Unsupported,
}

impl PermissionStatus {
    /// Whether the permission is currently granted.
    pub const fn is_granted(self) -> bool {
        matches!(self, Self::Granted)
    }

    /// Whether this platform or environment supports reporting the permission.
    pub const fn is_supported(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

/// A typed operating system System Settings pane that [`open_system_settings`] can deep-link to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum SystemSettingsPane {
    /// Privacy & Security -> Accessibility.
    Accessibility,
    /// Privacy & Security -> Screen & System Audio Recording.
    ScreenRecording,
    /// Privacy & Security -> Input Monitoring.
    InputMonitoring,
    /// Privacy & Security -> Microphone.
    Microphone,
    /// Privacy & Security -> Camera.
    Camera,
    /// System Storage / Storage Sense.
    Storage,
    /// This app's own page in System Settings (for example to change a refused permission on iOS
    /// or Android).
    App,
}

impl SystemSettingsPane {
    /// Returns the System Settings pane corresponding to `permission`.
    pub const fn from_permission(permission: Permission) -> Self {
        match permission {
            Permission::Accessibility => Self::Accessibility,
            Permission::ScreenRecording => Self::ScreenRecording,
            Permission::InputMonitoring => Self::InputMonitoring,
            Permission::Microphone => Self::Microphone,
            Permission::Camera => Self::Camera,
        }
    }
}

impl From<Permission> for SystemSettingsPane {
    fn from(permission: Permission) -> Self {
        Self::from_permission(permission)
    }
}

/// Why opening a System Settings pane failed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PrivacyError {
    /// This platform has no equivalent settings pane or does not support opening settings.
    Unsupported(String),
    /// The OS launcher rejected or failed to open the settings URI.
    Failed(String),
}

impl fmt::Display for PrivacyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(why) => write!(f, "system settings pane unsupported: {why}"),
            Self::Failed(why) => write!(f, "failed to open system settings pane: {why}"),
        }
    }
}

impl std::error::Error for PrivacyError {}

#[derive(Default)]
struct HeadlessState {
    statuses: BTreeMap<Permission, PermissionStatus>,
    request_results: BTreeMap<Permission, PermissionStatus>,
    open_requests: Vec<SystemSettingsPane>,
}

fn headless_state() -> std::sync::MutexGuard<'static, HeadlessState> {
    static STATE: OnceLock<Mutex<HeadlessState>> = OnceLock::new();
    STATE
        .get_or_init(|| Mutex::new(HeadlessState::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn headless() -> bool {
    cfg!(any(test, feature = "test-hooks"))
        || crate::credentials::headless_runtime_noted()
        || rune_core::env::var(MEMORY_ENV).is_some_and(|v| v == "memory")
        || crate::app::headless_run().is_some()
        || crate::app::is_headless()
}

/// Sets the in-memory status returned by [`status`] (and default [`request`]) in headless mode.
pub fn set_headless_status(permission: Permission, status: PermissionStatus) {
    headless_state().statuses.insert(permission, status);
}

/// Sets the status returned by [`request`] in headless mode and persisted into the status map.
pub fn set_headless_request_result(permission: Permission, status: PermissionStatus) {
    headless_state().request_results.insert(permission, status);
}

/// Removes any headless status and request-result overrides for `permission`.
pub fn clear_headless_status(permission: Permission) {
    let mut state = headless_state();
    state.statuses.remove(&permission);
    state.request_results.remove(&permission);
}

/// Clears all headless status overrides, request results, and recorded open-settings requests.
pub fn clear_headless_state() {
    let mut state = headless_state();
    state.statuses.clear();
    state.request_results.clear();
    state.open_requests.clear();
}

/// Drains and returns the panes passed to [`open_system_settings`] (or [`open_privacy_settings`])
/// in headless mode, in FIFO order.
pub fn take_open_settings_requests() -> Vec<SystemSettingsPane> {
    std::mem::take(&mut headless_state().open_requests)
}

/// Queries the current status of `permission` without prompting the user.
pub fn status(permission: Permission) -> PermissionStatus {
    if headless() {
        return headless_state()
            .statuses
            .get(&permission)
            .copied()
            .unwrap_or(PermissionStatus::Unsupported);
    }
    status_live(permission)
}

/// Requests `permission` and invokes `callback` with the resulting [`PermissionStatus`].
///
/// `callback` may run synchronously on the calling thread or asynchronously on an OS background
/// queue (for example macOS `AVCaptureDevice` prompts).
pub fn request(permission: Permission, callback: impl FnOnce(PermissionStatus) + Send + 'static) {
    if headless() {
        let next = {
            let mut state = headless_state();
            if let Some(answer) = state.request_results.get(&permission).copied() {
                state.statuses.insert(permission, answer);
                answer
            } else {
                state
                    .statuses
                    .get(&permission)
                    .copied()
                    .unwrap_or(PermissionStatus::Unsupported)
            }
        };
        callback(next);
        return;
    }
    request_live(permission, Box::new(callback));
}

/// Returns whether [`open_system_settings`] has a native OS deep-link target for `pane` on this
/// platform.
pub const fn open_settings_supported(pane: SystemSettingsPane) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_settings_uri(pane).is_some()
    }
    #[cfg(target_os = "windows")]
    {
        windows_settings_uri(pane).is_some()
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        matches!(pane, SystemSettingsPane::App)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android",
    )))]
    {
        let _ = pane;
        false
    }
}

/// Opens the operating system's System Settings pane for `pane`.
///
/// In headless mode, records `pane` for [`take_open_settings_requests`] and returns `Ok(())`
/// without launching System Settings.
pub fn open_system_settings(pane: SystemSettingsPane) -> Result<(), PrivacyError> {
    if headless() {
        headless_state().open_requests.push(pane);
        return Ok(());
    }
    open_system_settings_live(pane)
}

/// Opens the operating system's System Settings pane corresponding to `permission`.
pub fn open_privacy_settings(permission: Permission) -> Result<(), PrivacyError> {
    open_system_settings(SystemSettingsPane::from_permission(permission))
}

/// Opens this app's own page in the operating system's System Settings.
///
/// Supported on iOS and Android (for example to let the user re-enable a refused permission);
/// returns [`PrivacyError::Unsupported`] on other platforms. Equivalent to
/// `open_system_settings(SystemSettingsPane::App)`. In headless mode, records
/// [`SystemSettingsPane::App`] for [`take_open_settings_requests`] and returns `Ok(())`.
pub fn open_app_settings() -> Result<(), PrivacyError> {
    open_system_settings(SystemSettingsPane::App)
}

#[cfg(any(test, target_os = "macos"))]
pub(crate) const fn macos_settings_uri(pane: SystemSettingsPane) -> Option<&'static str> {
    match pane {
        SystemSettingsPane::Accessibility => {
            Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        }
        SystemSettingsPane::ScreenRecording => {
            Some("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
        }
        SystemSettingsPane::InputMonitoring => {
            Some("x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent")
        }
        SystemSettingsPane::Microphone => {
            Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")
        }
        SystemSettingsPane::Camera => {
            Some("x-apple.systempreferences:com.apple.preference.security?Privacy_Camera")
        }
        SystemSettingsPane::Storage => Some("x-apple.systempreferences:com.apple.settings.Storage"),
        SystemSettingsPane::App => None,
    }
}

#[cfg(any(test, target_os = "windows"))]
pub(crate) const fn windows_settings_uri(pane: SystemSettingsPane) -> Option<&'static str> {
    match pane {
        SystemSettingsPane::Microphone => Some("ms-settings:privacy-microphone"),
        SystemSettingsPane::Camera => Some("ms-settings:privacy-webcam"),
        SystemSettingsPane::Storage => Some("ms-settings:storagesense"),
        SystemSettingsPane::Accessibility
        | SystemSettingsPane::ScreenRecording
        | SystemSettingsPane::InputMonitoring
        | SystemSettingsPane::App => None,
    }
}

#[cfg(target_os = "macos")]
fn status_live(permission: Permission) -> PermissionStatus {
    macos::live::status(permission)
}

#[cfg(not(target_os = "macos"))]
fn status_live(_permission: Permission) -> PermissionStatus {
    PermissionStatus::Unsupported
}

#[cfg(target_os = "macos")]
fn request_live(permission: Permission, callback: Box<dyn FnOnce(PermissionStatus) + Send>) {
    macos::live::request(permission, callback);
}

#[cfg(not(target_os = "macos"))]
fn request_live(permission: Permission, callback: Box<dyn FnOnce(PermissionStatus) + Send>) {
    callback(status_live(permission));
}

fn open_system_settings_live(pane: SystemSettingsPane) -> Result<(), PrivacyError> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        #[cfg(target_os = "macos")]
        let uri: Option<&'static str> = macos_settings_uri(pane);
        #[cfg(target_os = "windows")]
        let uri: Option<&'static str> = windows_settings_uri(pane);

        let Some(uri) = uri else {
            return Err(PrivacyError::Unsupported(format!(
                "{pane:?} settings pane is not supported on this platform"
            )));
        };
        crate::open_url::open(uri).map_err(|err| PrivacyError::Failed(err.to_string()))
    }
    #[cfg(target_os = "ios")]
    {
        if matches!(pane, SystemSettingsPane::App) {
            return rune_host::platform::target_hooks::ios_open_app_settings()
                .map_err(PrivacyError::Failed);
        }
        Err(PrivacyError::Unsupported(format!(
            "{pane:?} settings pane is not supported on this platform"
        )))
    }
    #[cfg(target_os = "android")]
    {
        if matches!(pane, SystemSettingsPane::App) {
            return rune_host::platform::target_hooks::android_open_app_settings()
                .map_err(PrivacyError::Failed);
        }
        Err(PrivacyError::Unsupported(format!(
            "{pane:?} settings pane is not supported on this platform"
        )))
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android",
    )))]
    {
        Err(PrivacyError::Unsupported(format!(
            "{pane:?} settings pane is not supported on this platform"
        )))
    }
}

#[cfg(test)]
mod tests;
