//! The system's notification permission for this app (`permission`, `request_permission`,
//! `request_permission_with_options`).

use std::sync::Arc;

use crate::{PermissionHandler, permission_handler};

/// Whether the system allows this app to deliver notifications.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Permission {
    /// Notifications are allowed (macOS `Authorized` / `Ephemeral`, Windows `Enabled`, Linux
    /// with an active notification backend).
    Allowed,
    /// Notifications are allowed quietly, delivered to Notification Center without banners or
    /// sound (macOS `Provisional`).
    Provisional,
    /// The user has not been asked yet (macOS `NotDetermined`); call
    /// [`request_permission`](crate::request_permission) to ask without posting a notification.
    NotDetermined,
    /// Notifications are turned off or explicitly blocked (macOS `Denied`; Windows
    /// `DisabledForApplication`, `DisabledForUser`, `DisabledByGroupPolicy`, or
    /// `DisabledByManifest`; Linux D-Bus `AccessDenied` / `InteractiveAuthorizationRequired` or
    /// portal `NotAllowed`).
    Denied,
    /// This process cannot check or post notifications (not a `.app` bundle on macOS, not
    /// registered or adopted on Windows, no notification server on Linux, or an unsupported
    /// platform).
    Unavailable,
}

impl Permission {
    /// Whether notifications can be delivered (`Allowed` or `Provisional`).
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed | Self::Provisional)
    }
}

/// Options passed to [`request_permission_with_options`].
///
/// Defaults match [`request_permission`]: notifications stay silent unless [`Self::sound`] is
/// opted into (`PermissionOptions::new().sound(true)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PermissionOptions {
    sound: bool,
}

impl PermissionOptions {
    /// Creates default permission options (silent: `sound == false`).
    pub const fn new() -> Self {
        Self { sound: false }
    }

    /// Opts into requesting sound authorization alongside banners and badges on platforms that
    /// gate notification sound on permission (macOS and iOS `UNAuthorizationOptionSound`).
    pub const fn sound(mut self, sound: bool) -> Self {
        self.sound = sound;
        self
    }

    /// Whether sound authorization is requested.
    pub const fn has_sound(self) -> bool {
        self.sound
    }
}

/// Maps Apple's `UNAuthorizationStatus` (`NSInteger`) to [`Permission`].
#[cfg(any(target_os = "ios", target_os = "macos", test))]
pub(crate) fn permission_from_un_authorization_status(status: isize) -> Permission {
    match status {
        0 => Permission::NotDetermined,
        1 => Permission::Denied,
        2 | 4 => Permission::Allowed,
        3 => Permission::Provisional,
        _ => Permission::Unavailable,
    }
}

/// Reads the system's notification permission for this app and passes it to `cb`, without
/// prompting the user or posting a notification.
///
/// `cb` may run synchronously on the calling thread or asynchronously on a background thread
/// (wake the app's loop from it).
///
/// - **macOS & iOS:** when [`available`](crate::available), calls
///   `UNUserNotificationCenter::getNotificationSettingsWithCompletionHandler:` (dispatched
///   asynchronously onto `dev.rune.notify` on macOS, or directly on the calling thread on iOS),
///   reporting `NotDetermined`, `Denied`, `Allowed`, or `Provisional` from the center's completion
///   queue (or `Unavailable` if settings or `currentNotificationCenter` are null). Outside a `.app`
///   bundle (without a bundle identifier), calls `cb(Permission::Unavailable)` synchronously on the
///   calling thread.
/// - **Windows:** reads `ToastNotifier::Setting()` for the registered `AppUserModelID`,
///   reporting `Allowed` when enabled (or when `Setting()` returns `ERROR_NOT_FOUND` for a newly
///   registered `AppUserModelID` with no per-app settings entry yet), `Denied` when disabled (for
///   the app, for the user, by group policy, or by manifest), or `Unavailable` before
///   `register`/`adopt` or if the query fails for another reason.
/// - **Linux:** reports `Allowed` when a notification backend answers on the session bus,
///   `Denied` when the bus, daemon, or portal returns `AccessDenied`,
///   `InteractiveAuthorizationRequired`, or `org.freedesktop.portal.Error.NotAllowed`, and
///   `Unavailable` otherwise. When the backend has not been probed yet, `cb` is queued until the
///   background worker's initial probe completes so the calling thread never blocks.
/// - **Web (`wasm32-unknown-unknown`):** reads `Notification.permission` (`"granted"` ->
///   `Allowed`, `"denied"` -> `Denied`, `"default"` -> `NotDetermined`) in a secure `Window`
///   context, or reports `Unavailable` when the API is absent or insecure.
/// - **Elsewhere:** reports `Unavailable`.
pub fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    #[cfg(target_os = "android")]
    crate::android::permission(cb);
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    if crate::available() {
        crate::apple::permission(cb);
    } else {
        cb(Permission::Unavailable);
    }
    #[cfg(target_os = "linux")]
    crate::linux::permission(cb);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    crate::web::permission(cb);
    #[cfg(target_os = "windows")]
    crate::windows::permission(cb);
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))))]
    cb(Permission::Unavailable);
}

/// Asks the user for notification permission without posting a notification, and passes the
/// resulting [`Permission`] to `cb`.
///
/// Equivalent to `request_permission_with_options(PermissionOptions::new(), cb)` (silent default;
/// does not request sound authorization on Apple platforms). Call
/// [`request_permission_with_options`] with `PermissionOptions::new().sound(true)` if the app
/// posts audible notifications via [`Notification::sound`](crate::Notification::sound).
///
/// `cb` may run synchronously on the calling thread or asynchronously on a background thread
/// (wake the app's loop from it).
///
/// - **macOS & iOS:** calls `UNUserNotificationCenter::requestAuthorizationWithOptions:` (alert
///   and badge, matching [`post`](crate::post)'s silent default) when `available()`, prompting the
///   user when the status is `NotDetermined` and reporting `Allowed` or `Denied`. Reports
///   `Unavailable` outside a `.app` bundle.
/// - **Android:** requests `android.permission.POST_NOTIFICATIONS` on Android 13+ (API 33+) or
///   reports [`permission`] on older versions.
/// - **Web (`wasm32-unknown-unknown`):** calls `Notification.requestPermission()` (call from a
///   user gesture) and resolves to `Allowed`, `Denied`, `NotDetermined`, or `Unavailable`.
/// - **Windows & Linux:** there is no system permission prompt; reports the same status as
///   [`permission`] without posting anything.
/// - **Elsewhere:** reports `Unavailable`.
pub fn request_permission(cb: impl FnOnce(Permission) + Send + 'static) {
    request_permission_with_options(PermissionOptions::new(), cb);
}

/// Asks the user for notification permission with explicit [`PermissionOptions`] without posting a
/// notification, and passes the resulting [`Permission`] to `cb`.
///
/// `cb` may run synchronously on the calling thread or asynchronously on a background thread
/// (wake the app's loop from it).
///
/// - **macOS & iOS:** when [`available`](crate::available), calls
///   `UNUserNotificationCenter::requestAuthorizationWithOptions:` (alert and badge, plus
///   `UNAuthorizationOptionSound` when `options.has_sound()` is `true`), dispatched asynchronously
///   onto `dev.rune.notify` on macOS or directly on the calling thread on iOS, invoking `cb` from
///   the center's completion queue (or reporting `Unavailable` if `currentNotificationCenter` is
///   null). Outside a `.app` bundle, calls `cb(Permission::Unavailable)` synchronously on the
///   calling thread.
/// - **Android:** ignores `options` (notification channels control sound) and requests
///   `android.permission.POST_NOTIFICATIONS` on Android 13+ (API 33+).
/// - **Web (`wasm32-unknown-unknown`):** ignores `options` and calls
///   `Notification.requestPermission()` (call from a user gesture).
/// - **Windows & Linux:** ignores `options`; there is no system permission prompt, so this
///   reports the same status as [`permission`] without posting anything.
/// - **Elsewhere:** ignores `options` and reports `Unavailable`.
pub fn request_permission_with_options(
    options: PermissionOptions,
    cb: impl FnOnce(Permission) + Send + 'static,
) {
    #[cfg(target_os = "android")]
    {
        let _ = options;
        crate::android::request_permission(cb);
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    crate::apple::request_permission(options, cb);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = options;
        crate::web::request_permission(cb);
    }
    #[cfg(not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        all(target_arch = "wasm32", target_os = "unknown"),
    )))]
    {
        let _ = options;
        permission(cb);
    }
}

/// Calls `f` whenever the system notification [`Permission`] changes while the process runs, from
/// any thread (wake the app's loop from it).
///
/// - **Linux:** starts the background D-Bus worker (if not already running) and observes
///   `org.freedesktop.DBus::NameOwnerChanged` for `org.freedesktop.Notifications` (and, inside a
///   Flatpak sandbox, `org.freedesktop.portal.Desktop`), reporting live transitions between
///   `Allowed`, `Denied`, and `Unavailable` as the notification daemon starts, restarts, exits, or
///   denies access. Read the current snapshot with [`permission`].
/// - **Elsewhere:** stores the handler without starting a background observer.
pub fn on_permission_change(f: impl Fn(Permission) + Send + Sync + 'static) {
    let f: PermissionHandler = Arc::new(f);
    let prev = permission_handler().lock().unwrap_or_else(|e| e.into_inner()).replace(f);
    drop(prev);
    #[cfg(target_os = "linux")]
    crate::linux::prepare();
}
