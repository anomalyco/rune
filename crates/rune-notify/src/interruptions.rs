//! Reading whether the operating system currently allows normal notification interruptions
//! ([`interruptions_allowed`]) — that is, whether Do Not Disturb, Focus, Quiet Time, or
//! presentation mode is off.
//!
//! Pure-Rust classification helpers live here so every host target compiles and unit-tests the
//! Windows, Linux, Apple, and Android mappings without live OS notification daemons.

#[cfg(any(target_os = "windows", test))]
pub(crate) const QUNS_NOT_PRESENT: i32 = 1;
#[cfg(any(target_os = "windows", test))]
pub(crate) const QUNS_BUSY: i32 = 2;
#[cfg(any(target_os = "windows", test))]
pub(crate) const QUNS_RUNNING_D3D_FULL_SCREEN: i32 = 3;
#[cfg(any(target_os = "windows", test))]
pub(crate) const QUNS_PRESENTATION_MODE: i32 = 4;
#[cfg(any(target_os = "windows", test))]
pub(crate) const QUNS_ACCEPTS_NOTIFICATIONS: i32 = 5;
#[cfg(any(target_os = "windows", test))]
pub(crate) const QUNS_QUIET_TIME: i32 = 6;
#[cfg(any(target_os = "windows", test))]
pub(crate) const QUNS_APP: i32 = 7;

/// Maps a Win32 `SHQueryUserNotificationState` `(HRESULT, QUERY_USER_NOTIFICATION_STATE)` pair to
/// whether interruptions are allowed.
///
/// Only `QUNS_ACCEPTS_NOTIFICATIONS` (`5`) returns `Some(true)`. All other documented
/// `QUERY_USER_NOTIFICATION_STATE` values suppress normal notifications (`Some(false)`), and a
/// failed `HRESULT` or unrecognized enum value returns `None`.
#[cfg(any(target_os = "windows", test))]
pub(crate) const fn from_windows_notification_state(hr: i32, state: i32) -> Option<bool> {
    if hr < 0 {
        return None;
    }
    match state {
        QUNS_ACCEPTS_NOTIFICATIONS => Some(true),
        QUNS_NOT_PRESENT
        | QUNS_BUSY
        | QUNS_RUNNING_D3D_FULL_SCREEN
        | QUNS_PRESENTATION_MODE
        | QUNS_QUIET_TIME
        | QUNS_APP => Some(false),
        _ => None,
    }
}

/// D-Bus interface exposing the optional `Inhibited` property on Linux desktops.
#[cfg(any(target_os = "linux", test))]
pub(crate) const FDO_NOTIFICATIONS_IFACE: &str = "org.freedesktop.Notifications";
/// Boolean D-Bus property indicating whether the notification daemon is currently inhibited.
#[cfg(any(target_os = "linux", test))]
pub(crate) const FDO_INHIBITED_PROP: &str = "Inhibited";

#[cfg(any(target_os = "linux", test))]
const CACHED_UNKNOWN: u8 = 0;
#[cfg(any(target_os = "linux", test))]
const CACHED_BLOCKED: u8 = 1;
#[cfg(any(target_os = "linux", test))]
const CACHED_ALLOWED: u8 = 2;

/// Maps `org.freedesktop.Notifications.Inhibited` (`true` = suppressed) to interruptions allowed.
#[cfg(any(target_os = "linux", test))]
pub(crate) const fn from_linux_inhibited(inhibited: bool) -> Option<bool> {
    Some(!inhibited)
}

/// Encodes an optional cached interruption state into an `AtomicU8` slot.
#[cfg(any(target_os = "linux", test))]
pub(crate) const fn encode_cached_state(state: Option<bool>) -> u8 {
    match state {
        None => CACHED_UNKNOWN,
        Some(false) => CACHED_BLOCKED,
        Some(true) => CACHED_ALLOWED,
    }
}

/// Decodes a cached interruption state produced by [`encode_cached_state`].
#[cfg(any(target_os = "linux", test))]
pub(crate) const fn decode_cached_state(raw: u8) -> Option<bool> {
    match raw {
        CACHED_BLOCKED => Some(false),
        CACHED_ALLOWED => Some(true),
        _ => None,
    }
}

/// Parsed effect of an `org.freedesktop.DBus.Properties.PropertiesChanged` signal on the Linux
/// notification daemon's `Inhibited` property.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LinuxPropertyUpdate {
    /// `changed_properties` included a boolean `Inhibited` value.
    Set(bool),
    /// `invalidated_properties` included `Inhibited`; the worker must re-read it.
    Invalidated,
    /// The signal did not affect `org.freedesktop.Notifications.Inhibited`.
    Unchanged,
}

/// Classifies a `PropertiesChanged` signal payload for `org.freedesktop.Notifications.Inhibited`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn classify_linux_inhibited_change(
    iface: &str,
    changed_inhibited: Option<bool>,
    invalidated: &[String],
) -> LinuxPropertyUpdate {
    if iface != FDO_NOTIFICATIONS_IFACE {
        return LinuxPropertyUpdate::Unchanged;
    }
    if let Some(inhibited) = changed_inhibited {
        return LinuxPropertyUpdate::Set(inhibited);
    }
    if invalidated.iter().any(|prop| prop == FDO_INHIBITED_PROP) {
        return LinuxPropertyUpdate::Invalidated;
    }
    LinuxPropertyUpdate::Unchanged
}

/// `INFocusStatusAuthorizationStatus` (`NSInteger`) raw values from `Intents.framework`:
/// `0 = NotDetermined`, `1 = Restricted`, `2 = Denied`, `3 = Authorized`.
#[cfg(test)]
pub(crate) const APPLE_FOCUS_NOT_DETERMINED: isize = 0;
#[cfg(test)]
pub(crate) const APPLE_FOCUS_RESTRICTED: isize = 1;
#[cfg(test)]
pub(crate) const APPLE_FOCUS_DENIED: isize = 2;
#[cfg(any(target_os = "ios", target_os = "macos", test))]
pub(crate) const APPLE_FOCUS_AUTHORIZED: isize = 3;

/// Returns whether an `INFocusStatusAuthorizationStatus` raw value grants Focus status reads.
#[cfg(any(target_os = "ios", target_os = "macos", test))]
pub(crate) const fn apple_focus_authorized(auth_status: isize) -> bool {
    auth_status == APPLE_FOCUS_AUTHORIZED
}

/// Maps Apple's `(INFocusStatusAuthorizationStatus, INFocusStatus.isFocused)` to whether
/// interruptions are allowed. Returns `None` unless `auth_status` is `Authorized` (`3`) and
/// `is_focused` is present (`Some`).
#[cfg(any(target_os = "ios", target_os = "macos", test))]
pub(crate) const fn from_apple_focus_status(
    auth_status: isize,
    is_focused: Option<bool>,
) -> Option<bool> {
    if !apple_focus_authorized(auth_status) {
        return None;
    }
    match is_focused {
        Some(focused) => Some(!focused),
        None => None,
    }
}

/// Android 6.0 (Marshmallow): `NotificationManager.getCurrentInterruptionFilter()` introduced.
#[cfg(any(target_os = "android", test))]
const API_INTERRUPTION_FILTER: i32 = 23;

#[cfg(test)]
pub(crate) const INTERRUPTION_FILTER_UNKNOWN: i32 = 0;
#[cfg(any(target_os = "android", test))]
pub(crate) const INTERRUPTION_FILTER_ALL: i32 = 1;
#[cfg(any(target_os = "android", test))]
pub(crate) const INTERRUPTION_FILTER_PRIORITY: i32 = 2;
#[cfg(any(target_os = "android", test))]
pub(crate) const INTERRUPTION_FILTER_NONE: i32 = 3;
#[cfg(any(target_os = "android", test))]
pub(crate) const INTERRUPTION_FILTER_ALARMS: i32 = 4;

/// Returns whether `NotificationManager.getCurrentInterruptionFilter()` exists on `api` (API 23+).
#[cfg(any(target_os = "android", test))]
pub(crate) const fn supports_android_interruption_filter(api: i32) -> bool {
    api >= API_INTERRUPTION_FILTER
}

/// Maps Android's `NotificationManager.getCurrentInterruptionFilter()` constant to whether
/// interruptions are allowed (`INTERRUPTION_FILTER_ALL` -> `Some(true)`, `PRIORITY`/`NONE`/
/// `ALARMS` -> `Some(false)`, `UNKNOWN` or unrecognized -> `None`).
#[cfg(any(target_os = "android", test))]
pub(crate) const fn from_android_interruption_filter(filter: i32) -> Option<bool> {
    match filter {
        INTERRUPTION_FILTER_ALL => Some(true),
        INTERRUPTION_FILTER_PRIORITY | INTERRUPTION_FILTER_NONE | INTERRUPTION_FILTER_ALARMS => {
            Some(false)
        }
        // `INTERRUPTION_FILTER_UNKNOWN` (0) and any unrecognized future constant.
        _ => None,
    }
}

/// Returns whether the operating system currently allows normal notification interruptions,
/// without ever prompting the user for permission.
///
/// - `Some(true)`: the system accepts normal notifications (Do Not Disturb / Focus is off).
/// - `Some(false)`: the system is suppressing interruptions (for example Do Not Disturb, Focus,
///   Focus Assist / Quiet Time, presentation mode, full-screen exclusive busy state, or screen
///   lock / away).
/// - `None`: the state is unavailable, unauthorized, not yet probed, or unsupported on this
///   platform.
///
/// Platform behavior:
/// - **Windows:** queries `SHQueryUserNotificationState` (`QUNS_ACCEPTS_NOTIFICATIONS` ->
///   `Some(true)`; other documented states including `QUNS_QUIET_TIME`, `QUNS_BUSY`,
///   `QUNS_RUNNING_D3D_FULL_SCREEN`, `QUNS_PRESENTATION_MODE`, `QUNS_NOT_PRESENT`, and `QUNS_APP`
///   -> `Some(false)`; call failure or unknown state -> `None`). Not gated on [`crate::available`].
/// - **Linux:** reads the cached `Inhibited` property of `org.freedesktop.Notifications` on the
///   background D-Bus worker (kept current via `PropertiesChanged`), returning `Some(!inhibited)`.
///   Never blocks: starts the worker if not yet running and returns `None` until the initial probe
///   completes (call [`crate::prepare`] early to warm it), inside portal-only sandboxes, or when
///   the notification daemon does not expose `Inhibited`.
/// - **macOS & iOS:** loads the public `Intents.framework` lazily at runtime and reads
///   `INFocusStatusCenter.defaultCenter` when running inside a `.app` bundle. Returns
///   `Some(!isFocused)` only when `authorizationStatus` is `Authorized` and `focusStatus.isFocused`
///   is non-null; returns `None` otherwise (never requests authorization and uses no private APIs).
///   Runs directly on the calling thread inside an autorelease pool with no internal thread check.
/// - **Android:** queries `NotificationManager.getCurrentInterruptionFilter()` on API 23+
///   (`INTERRUPTION_FILTER_ALL` -> `Some(true)`; `PRIORITY`, `NONE`, and `ALARMS` -> `Some(false)`;
///   `UNKNOWN`, API < 23, missing host context, or JNI error -> `None`).
/// - **Web, headless mode, and elsewhere:** returns `None`.
pub fn interruptions_allowed() -> Option<bool> {
    if crate::settings::is_headless() {
        return None;
    }
    interruptions_allowed_system()
}

fn interruptions_allowed_system() -> Option<bool> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::interruptions_allowed()
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux::interruptions_allowed()
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        crate::apple_focus::interruptions_allowed()
    }
    #[cfg(target_os = "android")]
    {
        crate::android::interruptions_allowed()
    }
    #[cfg(not(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "ios",
        target_os = "macos",
        target_os = "android",
    )))]
    {
        None
    }
}
