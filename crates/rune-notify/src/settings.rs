//! Opening the operating system's notification settings page for this app
//! ([`open_settings`](crate::open_settings)).
//!
//! Pure-Rust URL formatting, error types, platform dispatch helpers, and headless/memory
//! recording live here so every host target compiles and unit-tests the full logic without
//! launching system settings.

use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Environment variable that, when set to `memory`, switches [`crate::open_settings`] to the
/// process-wide headless/memory recorder instead of launching system settings.
pub const MEMORY_ENV: &str = "RUNE_NOTIFY";

/// Base macOS 13+ System Settings URL for the Notifications pane.
#[cfg(any(target_os = "macos", test))]
pub(crate) const MACOS_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.Notifications-Settings.extension";

/// Windows Settings URI for System › Notifications.
#[cfg(any(target_os = "windows", test))]
pub(crate) const WINDOWS_SETTINGS_URI: &str = "ms-settings:notifications";

/// Android `Settings.ACTION_APP_NOTIFICATION_SETTINGS` (API 26+).
#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_ACTION_APP_NOTIFICATION_SETTINGS: &str =
    "android.settings.APP_NOTIFICATION_SETTINGS";

/// Android `Settings.EXTRA_APP_PACKAGE` (`String` extra carrying `Context.getPackageName()`).
#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_EXTRA_APP_PACKAGE: &str = "android.provider.extra.APP_PACKAGE";

/// Android `Settings.ACTION_APPLICATION_DETAILS_SETTINGS` (takes a `package:<pkg>` URI).
#[cfg(any(target_os = "android", test))]
pub(crate) const ANDROID_ACTION_APPLICATION_DETAILS_SETTINGS: &str =
    "android.settings.APPLICATION_DETAILS_SETTINGS";

/// Why opening the system's notification settings failed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpenSettingsError {
    /// This platform or OS version does not provide a notification settings page that can be
    /// opened directly (for example Linux desktop or web).
    Unsupported(String),
    /// The operating system refused or failed to open the notification settings page.
    Failed(String),
}

impl OpenSettingsError {
    /// Whether this error indicates the platform has no notification settings page to open.
    pub const fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported(_))
    }
}

impl fmt::Display for OpenSettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(why) => write!(f, "notification settings unsupported: {why}"),
            Self::Failed(why) => write!(f, "failed to open notification settings: {why}"),
        }
    }
}

impl std::error::Error for OpenSettingsError {}

static HEADLESS: AtomicBool = AtomicBool::new(false);
static OPEN_SETTINGS_REQUESTS: AtomicUsize = AtomicUsize::new(0);

rune_core::tls::thread_local! {
    static HEADLESS_LOCAL: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Configures whether [`crate::open_settings`] records calls in memory and returns `Ok(())`
/// instead of launching the host OS settings application.
///
/// Setting `RUNE_NOTIFY=memory` (see [`MEMORY_ENV`]) also enables headless recording without
/// calling this function.
pub fn set_headless(headless: bool) {
    HEADLESS.store(headless, Ordering::Relaxed);
}

pub(crate) fn is_headless_with(
    local: Option<bool>,
    in_unit_test: bool,
    process_headless: bool,
    core_headless: bool,
    core_scoped_active: bool,
    env_memory: bool,
) -> bool {
    local.unwrap_or(
        in_unit_test
            || process_headless
            || core_headless
            || core_scoped_active
            || env_memory,
    )
}

/// Returns whether [`crate::open_settings`] is currently in headless recording mode (automatically
/// engaged during any Rune headless run or `App::headless_runtime` via `rune_core::headless`, or
/// explicitly via [`set_headless`], `RUNE_NOTIFY=memory`, or `#[cfg(test)]`).
pub fn is_headless() -> bool {
    is_headless_with(
        HEADLESS_LOCAL.try_with(Cell::get).ok().flatten(),
        cfg!(test),
        HEADLESS.load(Ordering::Relaxed),
        rune_core::headless::is_headless(),
        rune_core::headless::any_scoped_headless_active(),
        rune_core::env::var_os(MEMORY_ENV).is_some_and(|v| v == "memory"),
    )
}

/// Drains and returns the number of [`crate::open_settings`] calls recorded in headless mode
/// since the previous call.
pub fn take_open_settings_requests() -> usize {
    OPEN_SETTINGS_REQUESTS.swap(0, Ordering::AcqRel)
}

pub(crate) fn record_open_settings_request() {
    OPEN_SETTINGS_REQUESTS.fetch_add(1, Ordering::AcqRel);
}

#[cfg(test)]
pub(crate) fn swap_headless_for_thread(headless: Option<bool>) -> Option<bool> {
    HEADLESS_LOCAL.with(|cell| cell.replace(headless))
}

/// Whether this platform provides a system notification settings page that
/// [`crate::open_settings`] can open (`true` on macOS, Windows, iOS, and Android; `false` on
/// Linux, web, and elsewhere).
///
/// Apps can check this before rendering an "Open Notification Settings" button when
/// [`crate::permission`] reports [`crate::Permission::Denied`].
pub const fn open_settings_supported() -> bool {
    cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android"
    ))
}

/// Percent-encodes `value` for a URI query parameter value, keeping only RFC 3986 unreserved
/// characters (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`) unencoded.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn percent_encode_query_value(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for &b in value.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

/// Formats the macOS 13+ System Settings URL for Notifications.
///
/// When `bundle_id` is present, non-empty, and free of NUL or control characters, returns
/// `x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=<encoded-bundle-id>`
/// so System Settings opens directly to the app's entry. Otherwise falls back to the
/// Notifications pane URL [`MACOS_SETTINGS_URL`].
#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_settings_url(bundle_id: Option<&str>) -> String {
    let Some(raw) = bundle_id else {
        return MACOS_SETTINGS_URL.to_owned();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c == '\0' || c.is_control()) {
        return MACOS_SETTINGS_URL.to_owned();
    }
    let encoded = percent_encode_query_value(trimmed);
    let mut out = String::with_capacity(MACOS_SETTINGS_URL.len() + 4 + encoded.len());
    out.push_str(MACOS_SETTINGS_URL);
    out.push_str("?id=");
    out.push_str(&encoded);
    out
}

/// Candidate macOS System Settings URLs in preference order: the app-specific URL (when a valid
/// bundle identifier is known) followed by the Notifications pane fallback [`MACOS_SETTINGS_URL`].
#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_settings_candidates(bundle_id: Option<&str>) -> Vec<String> {
    let specific = macos_settings_url(bundle_id);
    if specific == MACOS_SETTINGS_URL {
        vec![specific]
    } else {
        vec![specific, MACOS_SETTINGS_URL.to_owned()]
    }
}

/// Dispatches macOS notification settings opening across [`macos_settings_candidates`], trying
/// the app-specific URL first and falling back to the Notifications pane URL if the specific URL
/// fails to open.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn dispatch_macos_open_settings(
    bundle_id: Option<&str>,
    mut open_url: impl FnMut(&str) -> Result<(), OpenSettingsError>,
) -> Result<(), OpenSettingsError> {
    let candidates = macos_settings_candidates(bundle_id);
    let mut last_err = None;
    for url in &candidates {
        match open_url(url) {
            Ok(()) => return Ok(()),
            Err(err @ OpenSettingsError::Unsupported(_)) => return Err(err),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        OpenSettingsError::Failed("no notification settings URL candidate succeeded".into())
    }))
}

/// Maps a Win32 `ShellExecuteW` return value (`HINSTANCE` cast to `usize`) to a result.
///
/// Per Win32 documentation, values strictly greater than `32` indicate success; `0..=32` are
/// shell error codes.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn windows_shell_execute_result(code: usize) -> Result<(), OpenSettingsError> {
    if code > 32 {
        Ok(())
    } else {
        Err(OpenSettingsError::Failed(format!("ShellExecuteW returned {code}")))
    }
}

/// Selects the best iOS settings URL string: `UIApplicationOpenNotificationSettingsURLString`
/// (iOS 16+) when available and non-empty, falling back to `UIApplicationOpenSettingsURLString`.
#[cfg(any(target_os = "ios", test))]
pub(crate) fn select_ios_settings_url<'a>(
    notification_settings_url: Option<&'a str>,
    app_settings_url: Option<&'a str>,
) -> Option<&'a str> {
    notification_settings_url
        .filter(|s| !s.is_empty())
        .or_else(|| app_settings_url.filter(|s| !s.is_empty()))
}

/// Candidate Android settings `Intent` shape tried by [`dispatch_android_open_settings`].
#[cfg(any(target_os = "android", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AndroidSettingsIntent {
    /// `Settings.ACTION_APP_NOTIFICATION_SETTINGS` with `Settings.EXTRA_APP_PACKAGE = pkg` (API 26+).
    AppNotificationSettings,
    /// `Settings.ACTION_APPLICATION_DETAILS_SETTINGS` with `Uri.fromParts("package", pkg, null)`.
    ApplicationDetailsSettings,
}

#[cfg(any(target_os = "android", test))]
impl AndroidSettingsIntent {
    /// Returns the Android `Settings.ACTION_*` intent action string.
    pub(crate) const fn action(self) -> &'static str {
        match self {
            Self::AppNotificationSettings => ANDROID_ACTION_APP_NOTIFICATION_SETTINGS,
            Self::ApplicationDetailsSettings => ANDROID_ACTION_APPLICATION_DETAILS_SETTINGS,
        }
    }
}

/// Outcome of a single `Context.startActivity` attempt on Android.
#[cfg(any(target_os = "android", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AndroidLaunchOutcome {
    /// `startActivity` returned without throwing a Java exception.
    Started,
    /// `startActivity` threw `android.content.ActivityNotFoundException`; try the next candidate.
    ActivityNotFound(String),
    /// Building or launching the intent failed for another reason (for example `SecurityException`).
    Failed(String),
}

/// Ordered Android settings `Intent` candidates for `api_level` (`Build.VERSION.SDK_INT`).
///
/// API 26+ prefers [`AndroidSettingsIntent::AppNotificationSettings`] and falls back to
/// [`AndroidSettingsIntent::ApplicationDetailsSettings`]; API `< 26` starts with app details.
#[cfg(any(target_os = "android", test))]
pub(crate) const fn android_settings_intents(api_level: i32) -> &'static [AndroidSettingsIntent] {
    const MODERN: &[AndroidSettingsIntent] = &[
        AndroidSettingsIntent::AppNotificationSettings,
        AndroidSettingsIntent::ApplicationDetailsSettings,
    ];
    const LEGACY: &[AndroidSettingsIntent] = &[AndroidSettingsIntent::ApplicationDetailsSettings];
    if api_level >= crate::android_format::API_NOTIFICATION_CHANNELS {
        MODERN
    } else {
        LEGACY
    }
}

/// Extra `Intent` flags for launching Android settings (`FLAG_ACTIVITY_NEW_TASK` when starting from
/// a non-`Activity` context, matching Android's `Context.startActivity` requirement).
#[cfg(any(target_os = "android", test))]
pub(crate) const fn android_settings_intent_flags(from_activity: bool) -> i32 {
    if from_activity {
        0
    } else {
        crate::android_format::INTENT_FLAG_ACTIVITY_NEW_TASK
    }
}

/// Dispatches Android settings opening across [`android_settings_intents`], falling back to app
/// details only when `startActivity` reports [`AndroidLaunchOutcome::ActivityNotFound`].
#[cfg(any(target_os = "android", test))]
pub(crate) fn dispatch_android_open_settings(
    api_level: i32,
    mut launch: impl FnMut(AndroidSettingsIntent) -> AndroidLaunchOutcome,
) -> Result<(), OpenSettingsError> {
    let mut last_err = None;
    for &candidate in android_settings_intents(api_level) {
        match launch(candidate) {
            AndroidLaunchOutcome::Started => return Ok(()),
            AndroidLaunchOutcome::ActivityNotFound(msg) => last_err = Some(msg),
            AndroidLaunchOutcome::Failed(msg) => return Err(OpenSettingsError::Failed(msg)),
        }
    }
    Err(OpenSettingsError::Failed(last_err.unwrap_or_else(|| {
        "no Android settings activity handled the intent".into()
    })))
}

/// Returns the platform-appropriate [`OpenSettingsError::Unsupported`] for targets without a
/// shared system notification settings page.
#[cfg(any(
    not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android"
    )),
    test
))]
pub(crate) fn unsupported_for_platform() -> OpenSettingsError {
    #[cfg(target_os = "linux")]
    {
        OpenSettingsError::Unsupported(
            "Linux does not provide a shared notification settings page".into(),
        )
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        OpenSettingsError::Unsupported(
            "web browsers do not expose system notification settings".into(),
        )
    }
    #[cfg(not(any(
        target_os = "linux",
        all(target_arch = "wasm32", target_os = "unknown")
    )))]
    {
        OpenSettingsError::Unsupported(
            "this platform does not support opening notification settings".into(),
        )
    }
}
