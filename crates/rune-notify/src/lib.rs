//! System notifications for Rune apps: post one with an id, title, body and string user info,
//! take it back out of the system's list, and hear about clicks.
//!
//! - **Android:** platform `NotificationManager`, `NotificationChannel` (API 26+),
//!   `Notification.Builder`, and `PendingIntent` over JNI 1.6 (no AndroidX). Registers silent
//!   and audible default channels, checks/requests `POST_NOTIFICATIONS` on API 33+, posts/replaces/
//!   removes by string `Notification::id` tag, and routes cold-launch and foreground tap `Intent`
//!   extras to `on_click` (with FIFO buffering via `prepare` or `android::handle_intent`).
//! - **macOS & iOS:** `UNUserNotificationCenter`. Only a bundled `.app` can post (`available`);
//!   `permission` reads the current authorization and `request_permission` asks without posting
//!   (otherwise the first post asks, and posts are dropped until allowed). On iOS, call
//!   `prepare` (or `on_click`) before `App::run` to install the delegate before
//!   `application:didFinishLaunchingWithOptions:` returns; early and cold-launch taps buffer until
//!   `on_click` is installed and then drain in FIFO order. `set_badge` / `clear_badge` set and
//!   clear the iOS app icon badge count.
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
//! - **Elsewhere:** `available` is false and every call does nothing.
//!
//! Notifications are silent by default; call `Notification::sound(true)` to opt into the
//! system's default notification sound.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(target_os = "android")]
pub mod android;
#[cfg(any(target_os = "android", test))]
mod android_format;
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
#[cfg(target_os = "windows")]
mod windows;
#[cfg(any(target_os = "windows", test))]
mod windows_format;

/// One notification to post, built with `Notification::new(id, title)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notification {
    id: String,
    title: String,
    body: String,
    info: Vec<(String, String)>,
    #[cfg_attr(not(any(target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
    actions: Vec<Action>,
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
    sound: bool,
}

/// A button on a notification, or a text box with its send button.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(any(target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
enum Action {
    Button { id: String, label: String },
    Reply { id: String, placeholder: String, label: String },
}

/// The user-info key a click on a button carries its id under (`Click::action`).
#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
const ACTION: &str = "rune.action";
/// The prefix of the user-info keys a click carries a text box's words under (`Click::input`).
const INPUT: &str = "rune.input.";
/// The user-info key a click carries its activation token under (`Click::activation_token`).
const TOKEN: &str = "rune.activation_token";

impl Notification {
    /// Posting another notification with the same `id` replaces this one.
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Notification { id: id.into(), title: title.into(), ..Default::default() }
    }

    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = body.into();
        self
    }

    /// A string the click hands back (`Click::info`), such as what to open.
    pub fn info(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.info.push((key.into(), value.into()));
        self
    }

    /// A button: a click on it comes back with `Click::action` = `id`, without the app coming
    /// forward (it acts where it is). Windows shows up to five, in order; macOS up to ten (its
    /// banner shows two, the rest under Options); Linux as many as the notification server does,
    /// none on one without actions. Elsewhere the notification posts without them.
    pub fn action(mut self, id: impl Into<String>, label: impl Into<String>) -> Self {
        self.actions.push(Action::Button { id: id.into(), label: label.into() });
        self
    }

    /// A text box with a send button `label`: sending comes back with `Click::action` = `id`
    /// and the words in `Click::input(id)`. Windows and macOS.
    pub fn reply(mut self, id: impl Into<String>, placeholder: impl Into<String>, label: impl Into<String>) -> Self {
        self.actions.push(Action::Reply { id: id.into(), placeholder: placeholder.into(), label: label.into() });
        self
    }

    /// Whether the notification plays the system's default notification sound. Silent by default
    /// (`false`).
    ///
    /// - **Linux:** outside Flatpak (`org.freedesktop.Notifications`), `false` sends
    ///   `suppress-sound: true` and `true` sends `sound-name: "message-new-instant"`. Inside
    ///   Flatpak (`org.freedesktop.portal.Notification`), portal v2+ sends `sound: "silent"` or
    ///   `sound: "default"`; portal v1 ignores it.
    /// - **Windows:** `false` emits `<audio silent="true"/>`; `true` uses the system toast sound.
    /// - **macOS:** `false` stays silent; `true` requests sound authorization and plays the
    ///   default notification sound.
    pub fn sound(mut self, enabled: bool) -> Self {
        self.sound = enabled;
        self
    }
}

/// A click on one of the app's notifications, or on its default action.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Click {
    pub id: String,
    pub info: Vec<(String, String)>,
}

impl Click {
    /// The user-info value posted under `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.info.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// The button clicked (`Notification::action`, `Notification::reply`); None for a click on
    /// the notification itself.
    pub fn action(&self) -> Option<&str> {
        self.get(ACTION)
    }

    /// What was typed in text box `id` (`Notification::reply`).
    pub fn input(&self, id: &str) -> Option<&str> {
        self.info.iter().find(|(k, _)| k.strip_prefix(INPUT) == Some(id)).map(|(_, v)| v.as_str())
    }

    /// Linux: the XDG activation token the notification server sent with the click, for the app
    /// to raise its window with (on Wayland, a window can't take focus without one). None
    /// elsewhere, or from a server that sends none.
    pub fn activation_token(&self) -> Option<&str> {
        self.get(TOKEN)
    }
}

/// Who the app's notifications come from, built with `Identity::new(id, name)`. Windows shows
/// the name and icon on each toast and in Settings › System › Notifications; macOS takes both
/// from the app's bundle.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Identity {
    id: String,
    name: String,
    icon: Option<PathBuf>,
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    icon_name: Option<String>,
    scheme: Option<String>,
}

impl Identity {
    /// `id` is the app's reverse-DNS identifier (on Windows its `AppUserModelID`, which also
    /// groups its windows on the taskbar); `name` is what people see.
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Identity { id: id.into(), name: name.into(), icon: None, icon_name: None, scheme: None }
    }

    /// An image file (PNG or ICO) for the app's toasts on Windows. On Linux
    /// (`org.freedesktop.Notifications`), accepts a freedesktop themed icon name directly (without
    /// requiring a file on disk), an existing POSIX absolute path, or a local `file:///` URI.
    pub fn icon(mut self, path: impl Into<PathBuf>) -> Self {
        self.icon = Some(path.into());
        self
    }

    /// Linux: a freedesktop themed icon name (such as `com.example.App` or `dialog-information`)
    /// passed as `app_icon` to `org.freedesktop.Notifications.Notify`. Takes precedence over
    /// [`Identity::icon`] on Linux so cross-platform apps can supply both a Windows image file and
    /// a Linux themed icon name. Ignored on other platforms.
    pub fn icon_name(mut self, name: impl Into<String>) -> Self {
        self.icon_name = Some(name.into());
        self
    }

    /// Windows: clicks reach the app as `<scheme>://notification/…` links, so a click on a toast
    /// left in the notification center starts the app after it quit. `register` points the
    /// scheme at this executable (`HKEY_CURRENT_USER\Software\Classes\<scheme>`); the app hands
    /// the links it receives (`rune::App::on_open_url`) to `click_from_url`. With
    /// `rune::single_instance`, a click while the app runs reaches the running process the same
    /// way. Without a scheme a click reaches only the process that posted the toast, while it runs.
    pub fn activation(mut self, scheme: impl Into<String>) -> Self {
        self.scheme = Some(scheme.into());
        self
    }
}

/// Gives this process the app's identity. Call it first thing in `main`, before any window
/// opens, so the taskbar groups the windows under it.
///
/// Windows: sets the process's `AppUserModelID` and registers the name and optional icon for it
/// under `HKEY_CURRENT_USER\Software\Classes\AppUserModelId\<id>`, the identity an app without a
/// package or Start-menu shortcut posts toasts with, and the activation scheme, if any, under
/// `HKEY_CURRENT_USER\Software\Classes\<scheme>`. When `Identity::icon` is omitted, any existing
/// `IconUri` value on the key (for example written by an installer) is preserved. Linux writes
/// nothing: notifications carry the
/// name, and the id as their desktop entry (`<id>.desktop`, where the server finds the app's
/// icon). macOS reads the identity from the bundle, so this does nothing there, nor elsewhere.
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

/// Shared rather than owned, so a click takes its handler out from under the lock instead of
/// running it there: the handler is free to call `on_click` itself.
type Handler = Arc<dyn Fn(Click) + Send + Sync>;
type PermissionHandler = Arc<dyn Fn(Permission) + Send + Sync>;

fn handler() -> &'static Mutex<Option<Handler>> {
    static HANDLER: OnceLock<Mutex<Option<Handler>>> = OnceLock::new();
    HANDLER.get_or_init(|| Mutex::new(None))
}

fn permission_handler() -> &'static Mutex<Option<PermissionHandler>> {
    static HANDLER: OnceLock<Mutex<Option<PermissionHandler>>> = OnceLock::new();
    HANDLER.get_or_init(|| Mutex::new(None))
}

#[cfg(any(target_os = "ios", test))]
fn pending() -> &'static Mutex<ios_format::ClickInbox> {
    static PENDING: OnceLock<Mutex<ios_format::ClickInbox>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(ios_format::ClickInbox::default()))
}

/// Runs `f`, which a platform callback calls, catching a panic so it never unwinds through the
/// foreign frame that delivered the click; `on_panic` stands in for its answer. `what` names the
/// callback in the one line written to stderr.
#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
fn caught<T>(what: &str, on_panic: T, f: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(_) => {
            eprintln!("rune-notify: {what} panicked");
            on_panic
        }
    }
}

#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
fn deliver(click: Click) {
    // Cloned out and the guard dropped before the handler runs: a handler that calls `on_click`
    // (or anything else that takes this lock) would otherwise wait on the lock this thread holds.
    let handler = handler().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(f) = handler else { return };
    // A click arrives inside a platform callback (`extern "C"` on Apple platforms,
    // `extern "system"` on Windows): a panic must not unwind across it, so it is logged and the
    // click is dropped.
    caught("a click handler", (), || f(click));
}

#[cfg(any(target_os = "linux", test))]
fn deliver_permission(permission: Permission) {
    let handler = permission_handler().lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some(f) = handler else { return };
    caught("a permission-change handler", (), || f(permission));
}

/// Delivers `click` immediately when a handler is registered, or buffers it in FIFO order until
/// `on_click` runs. Always acquires `handler()` before `pending()` (matching `on_click`) so a
/// tap racing with `on_click` is never lost and never deadlocks.
#[cfg(any(target_os = "ios", test))]
fn deliver_or_buffer(click: Click, dedup_key: Option<String>) {
    let target = {
        let h = handler().lock().unwrap_or_else(|e| e.into_inner());
        let mut q = pending().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = dedup_key
            && !q.record_seen(key)
        {
            return;
        }
        match h.as_ref() {
            Some(f) => Some((Arc::clone(f), click)),
            None => {
                q.push_unchecked(click);
                None
            }
        }
    };
    if let Some((f, click)) = target {
        caught("a click handler", (), || f(click));
    }
}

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
    /// The user has not been asked yet (macOS `NotDetermined`); call [`request_permission`] to
    /// ask without posting a notification.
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

/// Whether this process can post: on macOS and iOS it runs from a `.app` bundle with a bundle
/// identifier; on Windows `register` gave it an identity; on Linux a notification server answers
/// on the session bus.
pub fn available() -> bool {
    #[cfg(target_os = "android")]
    {
        android::available()
    }
    #[cfg(target_os = "ios")]
    {
        ios::bundled()
    }
    #[cfg(target_os = "linux")]
    {
        linux::available()
    }
    #[cfg(target_os = "macos")]
    {
        mac::bundled()
    }
    #[cfg(target_os = "windows")]
    {
        windows::registered()
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

/// Reads the system's notification permission for this app and passes it to `cb`, without
/// prompting the user or posting a notification.
///
/// `cb` may run synchronously on the calling thread or asynchronously on a background thread
/// (wake the app's loop from it).
///
/// - **macOS:** queries `UNUserNotificationCenter::getNotificationSettingsWithCompletionHandler:`
///   when `available()`, reporting `NotDetermined`, `Denied`, `Allowed`, or `Provisional`;
///   reports `Unavailable` outside a `.app` bundle.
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
/// - **Elsewhere:** reports `Unavailable`.
pub fn permission(cb: impl FnOnce(Permission) + Send + 'static) {
    #[cfg(target_os = "android")]
    {
        android::permission(cb);
    }
    #[cfg(target_os = "ios")]
    {
        if available() {
            ios::permission(cb);
        } else {
            cb(Permission::Unavailable);
        }
    }
    #[cfg(target_os = "linux")]
    {
        linux::permission(cb);
    }
    #[cfg(target_os = "macos")]
    {
        if available() {
            mac::permission(cb);
        } else {
            cb(Permission::Unavailable);
        }
    }
    #[cfg(target_os = "windows")]
    {
        cb(windows::permission());
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        cb(Permission::Unavailable);
    }
}

/// Asks the user for notification permission without posting a notification, and passes the
/// resulting [`Permission`] to `cb`.
///
/// `cb` may run synchronously on the calling thread or asynchronously on a background thread
/// (wake the app's loop from it).
///
/// - **macOS:** calls `UNUserNotificationCenter::requestAuthorizationWithOptions:` (alert and
///   badge, matching [`post`]'s silent default) when `available()`, prompting the user when the
///   status is `NotDetermined` and reporting `Allowed` or `Denied`. Reports `Unavailable`
///   outside a `.app` bundle.
/// - **Windows & Linux:** there is no system permission prompt; reports the same status as
///   [`permission`] without posting anything.
/// - **Elsewhere:** reports `Unavailable`.
pub fn request_permission(cb: impl FnOnce(Permission) + Send + 'static) {
    #[cfg(target_os = "android")]
    {
        android::request_permission(cb);
    }
    #[cfg(target_os = "ios")]
    {
        if available() {
            ios::request_permission(cb);
        } else {
            cb(Permission::Unavailable);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if available() {
            mac::request_permission(cb);
        } else {
            cb(Permission::Unavailable);
        }
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "macos")))]
    {
        permission(cb);
    }
}

/// Posts `n` now (on macOS and iOS, asking for permission first if the person hasn't been asked).
/// Returns false when the app can't post at all (not `available`), when Windows notifications are
/// disabled or unavailable per `ToastNotifier::Setting()` (treating `ERROR_NOT_FOUND` for a newly
/// registered `AppUserModelID` as allowed), or when Windows refused the toast.
#[cfg_attr(not(any(target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(unused_variables))]
pub fn post(n: &Notification) -> bool {
    if !available() {
        return false;
    }
    #[cfg(target_os = "android")]
    {
        android::post(n)
    }
    #[cfg(target_os = "ios")]
    {
        ios::post(n.clone());
        true
    }
    #[cfg(target_os = "linux")]
    {
        linux::post(n)
    }
    #[cfg(target_os = "macos")]
    {
        mac::post(n.clone());
        true
    }
    #[cfg(target_os = "windows")]
    {
        windows::post(n)
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

/// Takes the app's delivered notifications with these ids out of Notification Center (on
/// Windows, removes them from toast history and detaches their in-process `Activated` handlers;
/// on Linux, removes them from the notification server).
pub fn remove(ids: &[&str]) {
    if ids.is_empty() || !available() {
        return;
    }
    #[cfg(target_os = "android")]
    android::remove(ids);
    #[cfg(target_os = "ios")]
    ios::remove(ids);
    #[cfg(target_os = "linux")]
    linux::remove(ids);
    #[cfg(target_os = "macos")]
    mac::remove(ids);
    #[cfg(target_os = "windows")]
    windows::remove(ids);
}

/// The click a notification link stands for, when `url` is one of this app's
/// (`Identity::activation`); None for any other link. Windows only: elsewhere a click never
/// arrives as a link.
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

/// Installs the platform notification delegate early, before a click handler is available.
///
/// - **iOS:** call this before `App::run` if your app cannot call [`on_click`] until `on_ready`.
///   UIKit requires `UNUserNotificationCenter.delegate` to be set before
///   `application:didFinishLaunchingWithOptions:` returns so a tap that cold-launched the app is
///   delivered. Any taps received before [`on_click`] runs are buffered in FIFO order and flushed
///   immediately once [`on_click`] is installed. Does nothing when not [`available`].
/// - **Linux:** spawns the background D-Bus probe and `NameOwnerChanged` observer without blocking
///   so notification readiness is resolved before the first [`post`].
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
    linux::prepare();
}

/// Calls `f` for every click on one of the app's notifications, from any thread (wake the app's
/// loop from it). macOS brings the app forward on a click; call `bring_to_front` for the window.
/// Install it at launch: on macOS a click that launched the app arrives too. On iOS, install it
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
    #[cfg(target_os = "ios")]
    if available() {
        ios::install_delegate();
    }
    #[cfg(target_os = "macos")]
    if available() {
        mac::install_delegate();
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
pub fn app_focused() -> bool {
    #[cfg(target_os = "android")]
    {
        android::app_focused()
    }
    #[cfg(target_os = "ios")]
    {
        ios::app_focused()
    }
    #[cfg(target_os = "macos")]
    {
        mac::app_focused()
    }
    #[cfg(target_os = "windows")]
    {
        windows::app_focused()
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "macos", target_os = "windows")))]
    {
        false
    }
}

/// Brings the app's main window forward and focuses it, restoring it if minimized (on macOS,
/// out of the Dock). Call it on the main thread (from `poll`), say after a click.
pub fn bring_to_front() {
    #[cfg(target_os = "macos")]
    mac::bring_to_front();
    #[cfg(target_os = "windows")]
    windows::bring_to_front();
}

#[cfg(test)]
mod android_tests;
#[cfg(test)]
mod ios_tests;
#[cfg(test)]
mod tests;
