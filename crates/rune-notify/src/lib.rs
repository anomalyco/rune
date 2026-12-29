//! System notifications for Rune apps: post one with an id, title, body and string user info,
//! take it back out of the system's list, and hear about clicks.
//!
//! - **Android:** platform `NotificationManager`, `NotificationChannel` (API 26+),
//!   `Notification.Builder`, and `PendingIntent` over JNI 1.6 (no AndroidX). Registers silent
//!   and audible default channels, checks/requests `POST_NOTIFICATIONS` on API 33+, posts/replaces/
//!   removes by string `Notification::id` tag, and routes cold-launch and foreground tap `Intent`
//!   extras to `on_click` (with FIFO buffering via `prepare` or `android::handle_intent`).
//! - **macOS & iOS:** `UNUserNotificationCenter`. Only a bundled `.app` with a non-null bundle
//!   identifier reports `available` (otherwise `UNUserNotificationCenter` calls return early so
//!   `currentNotificationCenter` does not throw); `permission` reads the current authorization and
//!   `request_permission` asks without posting (otherwise the first post asks, and posts are
//!   dropped until allowed). On macOS, `UNUserNotificationCenter` requests (`permission`,
//!   `request_permission`, `post`, `remove`, `remove_group`, and `delivered`) are dispatched
//!   asynchronously onto a dedicated serial background queue (`dev.rune.notify`) so callers never
//!   block or self-deadlock inside `UNUserNotificationServiceConnection`, while `on_click` installs
//!   the delegate directly on the calling thread; completion and click callbacks run on
//!   `UNUserNotificationCenter`'s own queues, and `prepare` is a no-op with no click buffer—call
//!   `on_click` on the main thread before `App::run` (before `applicationDidFinishLaunching:`
//!   returns) to receive launch-triggering clicks. On iOS, call `prepare` (or `on_click`) before
//!   `App::run` to install the delegate before `application:didFinishLaunchingWithOptions:` returns;
//!   early and cold-launch taps buffer until `on_click` is installed and then drain in FIFO order.
//!   `set_badge` / `clear_badge` set and clear the iOS app icon badge count.
//! - **Windows:** toast notifications (`Windows.UI.Notifications`) under the app's
//!   `AppUserModelID`. `register` gives the process that identity, with a name and icon for its
//!   toasts, or `adopt` takes one an installer registered without writing anything; nothing
//!   posts before either. With an activation scheme (`Identity::activation`) a click
//!   opens a link on that scheme, which reaches the app whether it runs or not, as long as the
//!   toast is in the notification center; `click_from_url` turns the link back into the click.
//! - **Linux:** on its own D-Bus connection and thread. Inside a Flatpak sandbox
//!   (`FLATPAK_ID` or `/.flatpak-info`), uses the XDG Notification portal
//!   (`org.freedesktop.portal.Notification`, gating v2-only keys such as `sound` on
//!   `version >= 2`) and falls back to `org.freedesktop.Notifications` if the portal is
//!   unavailable; outside a sandbox, talks to `org.freedesktop.Notifications`. Calls never block
//!   on D-Bus: the first call spawns the background worker (call `prepare`, `permission`, or
//!   `on_permission_change` early to observe readiness live). The worker watches
//!   `org.freedesktop.DBus::NameOwnerChanged` to reconnect and refresh capabilities when a daemon
//!   starts or restarts. Buttons post where supported; text boxes (`Notification::reply`) are left
//!   out. A click comes back while the process that posted runs, with the activation token
//!   (`Click::activation_token`) when provided. `register` names the app, its optional themed or
//!   local `app_icon`, and its desktop entry for `org.freedesktop.Notifications`.
//! - **Web (`wasm32-unknown-unknown`):** browser `Notification` API in secure `Window`
//!   contexts (returns `false` / `Permission::Unavailable` in workers, restricted iframes, and
//!   insecure contexts). `permission` reads `Notification.permission`, `request_permission` calls
//!   `Notification.requestPermission()`, `post` constructs `new Notification(title, options)` when
//!   permission is `"granted"` with `body`, `tag` (`Notification::id`), and `silent`, `onclick`
//!   focuses the window and dispatches to `on_click`, and `remove` closes tracked notifications.
//!   Opt-in Web Push (`push_supported`, `subscribe_push`, `current_push_subscription`,
//!   `unsubscribe_push`) uses `navigator.serviceWorker` and `PushManager` with VAPID keys.
//! - **Elsewhere:** `available` is false and every call does nothing.
//!
//! Notifications are silent by default; call `Notification::sound(true)` to opt into the
//! system's default notification sound.

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

#[cfg(target_os = "android")]
pub mod android;
#[cfg(any(target_os = "android", test))]
mod android_format;
#[cfg(any(target_os = "ios", target_os = "macos"))]
mod apple_focus;
#[cfg(any(target_os = "ios", target_os = "macos"))]
mod apple_media;
mod dispatch;
mod image;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(any(target_os = "ios", test))]
mod ios_format;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", test))]
mod linux_format;
#[cfg(target_os = "macos")]
mod mac;
mod model;
mod protocol;
mod push;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
mod web_format;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(any(target_os = "windows", test))]
mod windows_format;

mod interruptions;
mod permission;
mod settings;
pub use image::{MAX_IMAGE_BYTES, MAX_IMAGE_DIMENSION, NotificationImage};
pub use interruptions::interruptions_allowed;
pub use model::{Click, DeliveredNotification, Identity, Notification, Urgency};
// Shared with the platform backends and tests, each of which uses a subset.
#[allow(unused_imports)]
pub(crate) use model::{ACTION, Action, INPUT, TOKEN};
pub use permission::{
    Permission, PermissionOptions, on_permission_change, permission, request_permission,
    request_permission_with_options,
};
pub use push::{
    PushError, PushSubscription, current_push_subscription, push_supported, subscribe_push,
    unsubscribe_push,
};
pub use settings::{
    MEMORY_ENV, OpenSettingsError, is_headless, open_settings_supported, set_headless,
    take_open_settings_requests,
};
#[cfg(any(target_os = "ios", target_os = "macos", test))]
pub(crate) use permission::permission_from_un_authorization_status;

use dispatch::{Handler, handler};
#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(unused_imports))]
use dispatch::{caught, deliver};
#[cfg(any(target_os = "ios", test))]
use dispatch::{deliver_or_buffer, pending};

use std::sync::{Arc, Mutex, OnceLock};

// The Apple backend: iOS and macOS share one `UNUserNotificationCenter` surface.
#[cfg(target_os = "ios")]
use crate::ios as apple;
#[cfg(target_os = "macos")]
use crate::mac as apple;

/// Gives this process the app's identity. Call it first thing in `main`, before any window
/// opens, so the taskbar groups the windows under it.
///
/// Windows: sets the process's `AppUserModelID` and registers the name and optional icon for it
/// under `HKEY_CURRENT_USER\Software\Classes\AppUserModelId\<id>`, the identity an app without a
/// package or Start-menu shortcut posts toasts with, and the activation scheme, if any, under
/// `HKEY_CURRENT_USER\Software\Classes\<scheme>`. When `Identity::icon` is omitted, any existing
/// `IconUri` value on the key (for example written by an installer) is preserved. Linux writes
/// nothing: notifications carry the name, and the id as their desktop entry (`<id>.desktop`,
/// where the server finds the app's icon). macOS reads the identity from the bundle, so this does
/// nothing there, nor elsewhere.
pub fn register(identity: &Identity) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        android::register(&identity.id, &identity.name);
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        windows::register(identity)
    }
    #[cfg(target_os = "linux")]
    {
        linux::register(identity);
        Ok(())
    }
    #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "windows")))]
    {
        let _ = identity;
        Ok(())
    }
}

/// Gives this process the app's identity without writing anything, for an app whose installer
/// registered it (the `AppUserModelId\<id>` key and the activation scheme): toasts post under
/// `identity.id` and, with an activation scheme, open links on it. Its name and icon are ignored;
/// the registration names the toasts. Call it where `register` would go; calling it again with
/// the same id only changes the activation scheme. Windows only; elsewhere it does nothing.
pub fn adopt(identity: &Identity) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        windows::adopt(identity)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = identity;
        Ok(())
    }
}

type PermissionHandler = Arc<dyn Fn(Permission) + Send + Sync>;

fn permission_handler() -> &'static Mutex<Option<PermissionHandler>> {
    static HANDLER: OnceLock<Mutex<Option<PermissionHandler>>> = OnceLock::new();
    HANDLER.get_or_init(|| Mutex::new(None))
}

#[cfg(any(target_os = "linux", all(target_arch = "wasm32", target_os = "unknown"), test))]
fn deliver_permission(permission: Permission) {
    let handler = permission_handler().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(f) = handler else { return };
    caught("a permission-change handler", (), || f(permission));
}

/// Whether this process can post: on macOS and iOS it runs from a `.app` bundle with a non-null
/// bundle identifier; on Windows `register` gave it an identity; on Linux a notification server
/// answers on the session bus; on web (`wasm32-unknown-unknown`) the page runs in a secure `Window`
/// context exposing `Notification`.
///
/// On macOS this reads `NSBundle.mainBundle.bundleIdentifier` and `bundlePath` (ending in `.app`)
/// on the calling thread without touching `UNUserNotificationCenter` or AppKit, so it is safe from
/// any thread and before `App::run`.
pub fn available() -> bool {
    #[cfg(target_os = "android")]
    {
        android::available()
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        apple::bundled()
    }
    #[cfg(target_os = "linux")]
    {
        linux::available()
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        web::available()
    }
    #[cfg(target_os = "windows")]
    {
        windows::registered()
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))))]
    {
        false
    }
}

/// Posts `n` now (on macOS and iOS, asking for permission first if the person hasn't been asked).
/// Returns false when the app can't post at all (not `available`), when Windows notifications are
/// disabled or unavailable per `ToastNotifier::Setting()` (treating `ERROR_NOT_FOUND` for a newly
/// registered `AppUserModelID` as allowed), when Windows refused the toast, or on web when
/// `Notification.permission` is not `"granted"` or `new Notification(...)` throws.
///
/// On macOS, both `requestAuthorizationWithOptions:completionHandler:` and the subsequent
/// `addNotificationRequest:withCompletionHandler:` submission are dispatched asynchronously onto
/// `rune-notify`'s dedicated serial background queue (`dev.rune.notify`), returning `true` without
/// blocking the calling thread and preserving FIFO ordering with [`remove`]; any `expires_after`
/// timer triggers [`remove`] on libdispatch's `QOS_CLASS_UTILITY` global queue. Internal generation
/// and category tables are mutex-protected, and the generation lock is never held across
/// `UNUserNotificationCenter` calls.
#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(unused_variables))]
pub fn post(n: &Notification) -> bool {
    if !available() {
        return false;
    }
    #[cfg(target_os = "android")]
    {
        android::post(n)
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        apple::post(n.clone());
        true
    }
    #[cfg(target_os = "linux")]
    {
        linux::post(n)
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        web::post(n)
    }
    #[cfg(target_os = "windows")]
    {
        windows::post(n)
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))))]
    {
        false
    }
}

/// Takes the app's delivered notifications with these ids out of Notification Center (on
/// Windows, removes them from toast history and detaches their in-process `Activated` handlers;
/// on Linux, removes them from the notification server; on web, closes and detaches tracked
/// `Notification` instances matching `ids`).
///
/// On macOS, returns early when `ids` is empty or not [`available`]; otherwise cancels pending
/// expiry timers and in-flight [`post`] generations immediately, then dispatches
/// `removePendingNotificationRequestsWithIdentifiers:` and
/// `removeDeliveredNotificationsWithIdentifiers:` asynchronously onto `rune-notify`'s dedicated
/// serial background queue (`dev.rune.notify`) so the calling thread (including the main thread
/// during `applicationDidFinishLaunching:`) never blocks or self-deadlocks inside
/// `UNUserNotificationServiceConnection`.
pub fn remove(ids: &[&str]) {
    if ids.is_empty() || !available() {
        return;
    }
    #[cfg(target_os = "android")]
    android::remove(ids);
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    apple::remove(ids);
    #[cfg(target_os = "linux")]
    linux::remove(ids);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    web::remove(ids);
    #[cfg(target_os = "windows")]
    windows::remove(ids);
}

/// Lists the app's notifications currently delivered in the system's notification center and
/// passes their metadata to `cb`.
///
/// `cb` may run synchronously on the calling thread or asynchronously on a background thread
/// (wake the app's loop from it). Reports an empty list when not [`available`].
///
/// - **macOS & iOS:** queries `UNUserNotificationCenter::getDeliveredNotificationsWithCompletionHandler:`
///   (dispatched asynchronously onto `dev.rune.notify` on macOS, or directly on the calling thread
///   on iOS). When not [`available`], `cb(Vec::new())` runs synchronously on the calling thread;
///   when `currentNotificationCenter` is null it runs on `dev.rune.notify` (macOS) or the calling
///   thread (iOS); otherwise `cb` runs on `UNUserNotificationCenter`'s completion queue.
/// - **Windows:** queries `ToastNotificationManager::History()::GetHistoryWithId`.
/// - **Android:** queries `NotificationManager.getActiveNotifications()` (API 23+).
/// - **Linux:** returns the active notifications tracked in-process (neither
///   `org.freedesktop.Notifications` nor `org.freedesktop.portal.Notification` exposes a D-Bus
///   listing query).
/// - **Web:** returns tracked page `Notification` handles, merged with
///   `ServiceWorkerRegistration.getNotifications()` when a service worker registration is active.
/// - **Elsewhere:** reports an empty list.
pub fn delivered(cb: impl FnOnce(Vec<DeliveredNotification>) + Send + 'static) {
    if !available() {
        cb(Vec::new());
        return;
    }
    #[cfg(target_os = "android")]
    android::delivered(cb);
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    apple::delivered(cb);
    #[cfg(target_os = "linux")]
    linux::delivered(cb);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    web::delivered(cb);
    #[cfg(target_os = "windows")]
    windows::delivered(cb);
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))))]
    cb(Vec::new());
}

/// Takes all of the app's delivered notifications belonging to `group` (`Notification::group`)
/// out of the system's notification center. Does nothing when `group` is empty or the app is not
/// [`available`].
///
/// - **macOS & iOS:** queries delivered and pending notifications matching `threadIdentifier`
///   (dispatched asynchronously onto `dev.rune.notify` on macOS, or directly on the calling thread
///   on iOS) and removes matching identifiers via [`remove`] from `UNUserNotificationCenter`'s
///   completion callbacks.
/// - **Windows:** calls `ToastNotificationHistory::RemoveGroupWithId` and detaches tracked
///   in-process `Activated` handlers for that group.
/// - **Android:** cancels every active notification whose `Notification.getGroup()` matches
///   `group` (API 23+).
/// - **Linux:** closes/removes all in-process tracked notifications posted with `group`.
/// - **Web:** closes tracked page notifications in `group` (and any matching
///   `ServiceWorkerRegistration` notifications when available).
pub fn remove_group(group: &str) {
    if group.is_empty() || !available() {
        return;
    }
    #[cfg(target_os = "android")]
    android::remove_group(group);
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    apple::remove_group(group);
    #[cfg(target_os = "linux")]
    linux::remove_group(group);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    web::remove_group(group);
    #[cfg(target_os = "windows")]
    windows::remove_group(group);
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))))]
    drop(group);
}

/// The click a notification link stands for, when `url` is one of this app's
/// (`Identity::activation`); `None` for any other link. Delegates to
/// [`click_from_url_with_scheme`] using the process's adopted scheme on Windows; elsewhere a
/// click never arrives as a link and this returns `None`.
pub fn click_from_url(url: &str) -> Option<Click> {
    #[cfg(target_os = "windows")]
    {
        windows::click_from_url(url)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = url;
        None
    }
}

/// Parses a Windows toast protocol-activation link (`<scheme>://notification/<id>?<info>`)
/// against an explicit `scheme`, without reading the process's adopted scheme ([`register`] or
/// [`adopt`]).
///
/// Use this when handling a deep link before identity adoption completes (or when a secondary
/// copy should not mutate process identity). Matches `scheme` and the `notification` host ASCII
/// case-insensitively, allows at most one trailing `/` after the ID, and returns `None` for
/// empty, whitespace, malformed, or standard disallowed schemes (`about`, `blob`, `data`, `file`,
/// `ftp`, `http`, `https`, `javascript`, `mailto`, `vbscript`, `ws`, `wss`), as well as empty
/// IDs, extra path segments, raw or percent-encoded `/` or `\`, `#` fragments, `.` / `..`
/// traversal components (including `%2e` / `%2e%2e`), or control characters (including NUL /
/// `%00`).
///
/// Unlike [`click_from_url`], this helper is a pure, deterministic parser on all targets so
/// callers can share cross-platform tests; on non-Windows platforms where notification clicks
/// never arrive as URLs, gate runtime deep-link dispatch on `#[cfg(target_os = "windows")]` or
/// call [`click_from_url`].
pub fn click_from_url_with_scheme(url: &str, scheme: &str) -> Option<Click> {
    protocol::parse_protocol_click(url, scheme)
}

/// Installs the platform notification delegate early, before a click handler is available.
///
/// - **iOS:** call this before `App::run` if your app cannot call [`on_click`] until `on_ready`.
///   UIKit requires `UNUserNotificationCenter.delegate` to be set before
///   `application:didFinishLaunchingWithOptions:` returns so a tap that cold-launched the app is
///   delivered. Any taps received before [`on_click`] runs are buffered in FIFO order and flushed
///   immediately once [`on_click`] is installed. Does nothing when not [`available`].
/// - **Linux:** spawns the background D-Bus probe and `NameOwnerChanged` observer without blocking
///   so notification readiness is resolved before the first [`post`].
/// - **macOS:** currently a no-op—unlike iOS, it does **not** install
///   `UNUserNotificationCenter.delegate` or buffer early clicks. Call [`on_click`] on the main
///   thread before `App::run` (with a lightweight forwarding closure if needed) to receive a click
///   that launched the app.
/// - **Elsewhere:** does nothing.
pub fn prepare() {
    #[cfg(target_os = "android")]
    if available() {
        android::prepare();
    }
    #[cfg(target_os = "ios")]
    if available() {
        ios::install_delegate();
    }
    #[cfg(target_os = "linux")]
    linux::prepare();
}

/// Calls `f` for every click on one of the app's notifications; `f` may be invoked on any thread
/// (wake the app's loop from it). macOS brings the app forward on a click; call [`bring_to_front`]
/// for the window (on the main thread, not directly inside `f`).
///
/// On macOS, `on_click` replaces the mutex-protected handler and, when [`available`], installs
/// `UNUserNotificationCenter.delegate` once via `std::sync::Once` directly on the calling thread
/// (with no internal thread check or main-queue dispatch; unbundled runs skip delegate
/// installation). Call it on the main thread before `App::run` (before
/// `applicationDidFinishLaunching:` returns) to receive a click that launched the app—deferring it
/// until after the first frame (for example in `on_ready`) still receives later clicks, but may
/// miss the launching click because [`prepare`] is a no-op on macOS and clicks are not buffered.
/// To keep startup light, install a tiny forwarding closure before `App::run` and replace it with
/// a later `on_click` call once ready. `f` runs on `UNUserNotificationCenter`'s delivery queue
/// inside `catch_unwind`. On iOS, install it
/// before `App::run` (or call [`prepare`] before `App::run` if `on_click` is installed inside
/// `on_ready`); taps received before `on_click` drain immediately in FIFO order. On Windows a
/// click arrives while the process that posted the toast runs, unless the identity has an
/// activation scheme: then every click comes as a link (`click_from_url`). On Linux a click
/// arrives while the process that posted runs.
pub fn on_click(f: impl Fn(Click) + Send + Sync + 'static) {
    let f: Handler = Arc::new(f);
    #[cfg(target_os = "android")]
    let queued_android;
    #[cfg(any(target_os = "ios", test))]
    let queued;
    let prev = {
        let mut h = handler().lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(target_os = "android")]
        {
            queued_android = android::drain_pending_clicks();
        }
        #[cfg(any(target_os = "ios", test))]
        {
            queued = pending().lock().unwrap_or_else(|e| e.into_inner()).drain();
        }
        h.replace(f)
    };
    drop(prev);
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    if available() {
        apple::install_delegate();
    }
    #[cfg(target_os = "android")]
    {
        for click in queued_android {
            deliver(click);
        }
        if available() {
            android::inspect_launch_intent();
        }
    }
    #[cfg(any(target_os = "ios", test))]
    for click in queued {
        deliver(click);
    }
}

/// Sets the app icon's badge count (`0` clears it).
///
/// - **iOS:** calls `UNUserNotificationCenter.setBadgeCount:withCompletionHandler:` on iOS 16+
///   and falls back to `UIApplication.sharedApplication.applicationIconBadgeNumber` (dispatched
///   to the main queue when called from a background thread) on iOS 15. Returns `true` when
///   dispatched and `false` when not [`available`]. Badge display requires notification badge
///   authorization (`UNAuthorizationOptionBadge`, requested by [`request_permission`] and
///   [`post`]).
/// - **Elsewhere:** returns `false` and does nothing. On desktop platforms, set taskbar and Dock
///   counts via `rune::WindowHandle::set_taskbar`.
pub fn set_badge(count: u32) -> bool {
    #[cfg(target_os = "ios")]
    {
        ios::set_badge(count)
    }
    #[cfg(not(target_os = "ios"))]
    {
        let _ = count;
        false
    }
}

/// Clears the app icon's badge count (equivalent to `set_badge(0)`).
pub fn clear_badge() -> bool {
    set_badge(0)
}

/// Default number of posted toast handles kept alive on Windows for in-process `Activated` click
/// callbacks when [`set_click_retention`] has not been called.
pub const DEFAULT_CLICK_RETENTION: usize = 256;

/// Upper bound enforced by [`set_click_retention`] so in-process Windows toast handle retention
/// stays bounded.
pub const MAX_CLICK_RETENTION: usize = 4096;

/// Windows: sets the maximum number of posted `ToastNotification` handles kept alive for
/// in-process `Activated` click callbacks (default [`DEFAULT_CLICK_RETENTION`], clamped to
/// `1..=MAX_CLICK_RETENTION`). When full, the oldest tracked toast is evicted and its `Activated`
/// handler is detached. Lowering the limit below the current tracked count immediately evicts and
/// detaches the oldest excess entries. Returns the applied limit on Windows, or `0` elsewhere
/// (where this call does nothing).
pub fn set_click_retention(max: usize) -> usize {
    #[cfg(target_os = "windows")]
    {
        windows::set_click_retention(max)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = max;
        0
    }
}

/// Windows: serves the app's toast activator, COM class `clsid` (`{xxxxxxxx-…}`), in this
/// process from now on, so a click on a toast's button reaches it straight away (no process
/// starts, nothing comes forward). Clicks go to `on_click`'s handler. It takes effect only where
/// the install registered that class for the app (`AppUserModelId\<id>\CustomActivator` and
/// `CLSID\<clsid>\LocalServer32`), which is also what lets a click start the app after it quit
/// (`wait_activation`); without that registration buttons act through the toast's own event,
/// while the app runs. Runs its own thread; call it once, after the first frame. Elsewhere it
/// does nothing.
pub fn serve_activations(clsid: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        windows::serve(clsid, None)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = clsid;
        Ok(())
    }
}

/// Windows: for a process COM started to take a toast's activation (`-ToastActivated` or
/// `-Embedding` on its command line, from the registered `LocalServer32`): serves `clsid` and
/// waits up to `timeout` for the activation, which it returns. Elsewhere None.
///
/// Apps using protocol-activated toasts ([`Identity::activation`]) should call [`adopt`] or
/// [`register`] before calling `wait_activation`; protocol URLs arriving before a scheme is
/// adopted (or with a mismatched/disallowed scheme) are rejected.
pub fn wait_activation(clsid: &str, timeout: std::time::Duration) -> Option<Click> {
    #[cfg(target_os = "windows")]
    {
        windows::wait(clsid, timeout)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (clsid, timeout);
        None
    }
}

/// Whether the app is in front with one of its windows focused, the moment it matters to a
/// notification: one that would show while the person is looking at the app is noise.
///
/// On macOS, reads `NSApplication.sharedApplication`, `isActive`, and `keyWindow` directly on the
/// calling thread with no internal thread check or main-queue dispatch, and is not gated on
/// [`available`]. Call it on the main thread after launch / AppKit initialization.
pub fn app_focused() -> bool {
    #[cfg(target_os = "android")]
    {
        android::app_focused()
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        apple::app_focused()
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        web::app_focused()
    }
    #[cfg(target_os = "windows")]
    {
        windows::app_focused()
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))))]
    {
        false
    }
}

/// Opens the operating system's notification settings page for this app so the person can
/// re-enable notifications when [`permission`] reports [`Permission::Denied`].
///
/// - **macOS 13+:** opens **System Settings › Notifications › `<app>`** via
///   `NSWorkspace.openURL:` with
///   `x-apple.systempreferences:com.apple.Notifications-Settings.extension?id=<bundle_id>`
///   (reading `NSBundle.mainBundle.bundleIdentifier` and falling back to the Notifications pane
///   when unbundled or if the app-specific URL is refused).
/// - **Windows:** opens **Settings › System › Notifications** (`ms-settings:notifications`) via
///   `ShellExecuteW`.
/// - **iOS:** opens the app's notification settings in Settings via UIKit
///   (`UIApplicationOpenNotificationSettingsURLString` on iOS 16+, falling back to
///   `UIApplicationOpenSettingsURLString`).
/// - **Android:** launches `Settings.ACTION_APP_NOTIFICATION_SETTINGS` (API 26+) for the current
///   package via the active `Activity` or `applicationContext` (adding
///   `Intent.FLAG_ACTIVITY_NEW_TASK` when launched from a non-`Activity` context), falling back
///   to `Settings.ACTION_APPLICATION_DETAILS_SETTINGS` (`package:<pkg>`) on API `< 26` or when no
///   activity handles the notification-settings intent.
/// - **Linux, web, and elsewhere:** returns [`OpenSettingsError::Unsupported`] (there is no
///   shared system notification settings page); check [`open_settings_supported`] beforehand to
///   hide the button on unsupported platforms.
/// - **Headless / memory mode** (automatically engaged by any Rune headless run or
///   `App::headless_runtime`, or via [`set_headless`], `RUNE_NOTIFY=memory`, or tests): records the
///   request (readable via [`take_open_settings_requests`]) and returns `Ok(())` without
///   launching system settings.
///
/// Blocks briefly while handing off to the OS; call off the UI thread or from a button action. On
/// macOS it runs `NSWorkspace.sharedWorkspace.openURL:` directly on the calling thread (no
/// internal thread check or main-queue dispatch) and is not gated on [`available`].
pub fn open_settings() -> Result<(), OpenSettingsError> {
    if settings::is_headless() {
        settings::record_open_settings_request();
        return Ok(());
    }
    open_settings_system()
}

fn open_settings_system() -> Result<(), OpenSettingsError> {
    #[cfg(target_os = "macos")]
    {
        mac::open_settings()
    }
    #[cfg(target_os = "windows")]
    {
        windows::open_settings()
    }
    #[cfg(target_os = "ios")]
    {
        ios::open_settings()
    }
    #[cfg(target_os = "android")]
    {
        android::open_settings()
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "ios",
        target_os = "android"
    )))]
    {
        Err(settings::unsupported_for_platform())
    }
}

/// Brings the app's main window forward and focuses it, restoring it if minimized (on macOS,
/// out of the Dock; on web, calls `window.focus()`). Call it on the main thread (from `poll`),
/// say after a click—on macOS it invokes AppKit (`NSApplication.sharedApplication`, `NSWindow`)
/// directly on the calling thread with no internal thread check or main-queue dispatch, and is not
/// gated on [`available`] (never call it directly from inside an [`on_click`] callback).
pub fn bring_to_front() {
    #[cfg(target_os = "macos")]
    mac::bring_to_front();
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    web::bring_to_front();
    #[cfg(target_os = "windows")]
    windows::bring_to_front();
}

#[cfg(test)]
mod android_tests;
#[cfg(test)]
mod image_tests;
#[cfg(test)]
mod interruptions_tests;
#[cfg(test)]
mod ios_tests;
#[cfg(test)]
mod push_tests;
#[cfg(test)]
mod settings_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod web_tests;
