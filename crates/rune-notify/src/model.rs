//! The value types of the API: [`Notification`], [`Urgency`], [`DeliveredNotification`],
//! [`Click`] and [`Identity`].

use std::path::PathBuf;
use std::time::Duration;

use crate::image::NotificationImage;

/// How urgently a notification should interrupt the user (Focus / Do Not Disturb, heads-up
/// display, and persistence). Defaults to [`Urgency::Normal`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Urgency {
    /// Low-priority / passive notification: added to the list quietly without interrupting Focus
    /// (macOS/iOS `UNNotificationInterruptionLevelPassive`, Linux FDO urgency `0` / portal
    /// `"low"`, Windows silent audio, Android `IMPORTANCE_LOW` / `PRIORITY_LOW`, Web
    /// `silent: true`).
    Low,
    /// Standard notification (the default): normal system presentation (macOS/iOS
    /// `UNNotificationInterruptionLevelActive`, Linux FDO urgency `1` / portal `"normal"`,
    /// Windows default scenario, Android `IMPORTANCE_LOW`/`IMPORTANCE_DEFAULT` per `sound`, Web
    /// `requireInteraction: false`).
    #[default]
    Normal,
    /// Time-sensitive notification that may break through Focus / Scheduled Summary (macOS/iOS
    /// `UNNotificationInterruptionLevelTimeSensitive`, Linux FDO urgency `2` / portal `"high"`,
    /// Windows `scenario="urgent"`, Android `IMPORTANCE_HIGH` / `PRIORITY_HIGH`, Web
    /// `requireInteraction: true`).
    TimeSensitive,
    /// Critical alert (macOS/iOS `UNNotificationInterruptionLevelCritical`, Linux FDO urgency `2`
    /// / portal `"urgent"`, Windows `scenario="urgent"`, Android `IMPORTANCE_HIGH` /
    /// `PRIORITY_HIGH`, Web `requireInteraction: true`).
    ///
    /// Note: Apple requires the Critical Alerts entitlement for `Critical` to break through
    /// Mute / Do Not Disturb; prefer [`Urgency::TimeSensitive`] unless your app holds that
    /// entitlement.
    Critical,
}

/// Maps [`Urgency`] to Apple's `UNNotificationInterruptionLevel` (`NSUInteger`, macOS 12+ /
/// iOS 15+).
#[cfg(any(target_os = "ios", target_os = "macos", test))]
pub(crate) const fn un_interruption_level(urgency: Urgency) -> usize {
    match urgency {
        Urgency::Low => 0,
        Urgency::Normal => 1,
        Urgency::TimeSensitive => 2,
        Urgency::Critical => 3,
    }
}

/// Metadata for a notification currently delivered in the system's notification center, returned
/// by [`delivered`](crate::delivered).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeliveredNotification {
    /// The notification's identifier (`Notification::new(id, ...)`).
    pub id: String,
    /// The notification's group / thread identifier (`Notification::group`), if set.
    pub group: Option<String>,
    /// The notification's title, when reported by the platform.
    pub title: String,
}

/// One notification to post, built with `Notification::new(id, title)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notification {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) info: Vec<(String, String)>,
    #[cfg_attr(not(any(target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
    pub(crate) actions: Vec<Action>,
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
    pub(crate) sound: bool,
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
    pub(crate) group: Option<String>,
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
    pub(crate) urgency: Urgency,
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
    pub(crate) avatar: Option<NotificationImage>,
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
    pub(crate) image: Option<NotificationImage>,
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows", all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
    pub(crate) expires_after: Option<Duration>,
}

/// A button on a notification, or a text box with its send button.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(any(target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(crate) enum Action {
    Button { id: String, label: String },
    Reply { id: String, placeholder: String, label: String },
}

/// The user-info key a click on a button carries its id under (`Click::action`).
#[cfg_attr(not(any(target_os = "android", target_os = "ios", target_os = "linux", target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(crate) const ACTION: &str = "rune.action";
/// The prefix of the user-info keys a click carries a text box's words under (`Click::input`).
pub(crate) const INPUT: &str = "rune.input.";
/// The user-info key a click carries its activation token under (`Click::activation_token`).
pub(crate) const TOKEN: &str = "rune.activation_token";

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

    /// Groups this notification with others sharing the same `group` key so the system stacks or
    /// organizes them together and [`remove_group`](crate::remove_group) can dismiss them as a
    /// unit. Passing an empty string clears the group.
    ///
    /// - **macOS & iOS:** sets `UNMutableNotificationContent.threadIdentifier`.
    /// - **Windows:** sets `ToastNotification.Group` (hashed when longer than 64 characters).
    /// - **Android:** sets `Notification.Builder.setGroup(String)` (API 20+).
    /// - **Linux:** sets the FDO `category` and `x-canonical-private-synchronous` hints (and
    ///   portal v2 `category` inside Flatpak).
    /// - **Web:** maps to `NotificationOptions.tag` (falling back to `id` when unset).
    pub fn group(mut self, group: impl Into<String>) -> Self {
        let group = group.into();
        self.group = (!group.is_empty()).then_some(group);
        self
    }

    /// Sets how urgently this notification interrupts the user (Focus / Do Not Disturb, heads-up
    /// presentation, and persistence). Defaults to [`Urgency::Normal`].
    pub fn urgency(mut self, urgency: Urgency) -> Self {
        self.urgency = urgency;
        self
    }

    /// A sender portrait or icon override shown alongside the notification (circular crop hint
    /// where supported).
    ///
    /// - **Windows:** `<image placement="appLogoOverride" hint-crop="circle" src="file:///..."/>`.
    /// - **macOS & iOS:** `UNNotificationAttachment` thumbnail.
    /// - **Linux:** `image-path` / `image-data` hint (or `app_icon` when paired with `image`).
    /// - **Android:** `Notification.Builder.setLargeIcon(Bitmap)`.
    /// - **Web:** `NotificationOptions.icon` (via a `Blob` object URL revoked on close).
    pub fn avatar(mut self, image: NotificationImage) -> Self {
        self.avatar = Some(image);
        self
    }

    /// An inline or hero image attached to the notification body.
    ///
    /// - **Windows:** `<image placement="hero" src="file:///..."/>`.
    /// - **macOS & iOS:** `UNNotificationAttachment`.
    /// - **Linux:** `image-path` / `image-data` hint.
    /// - **Android:** `Notification.BigPictureStyle`.
    /// - **Web:** `NotificationOptions.image` (via a `Blob` object URL revoked on close).
    pub fn image(mut self, image: NotificationImage) -> Self {
        self.image = Some(image);
        self
    }

    /// Auto-expires the notification after `duration`, removing it from the system list without
    /// the app calling [`remove`](crate::remove). `Duration::ZERO` disables expiry.
    ///
    /// - **Windows:** sets `ToastNotification::SetExpirationTime`.
    /// - **macOS & iOS:** schedules a libdispatch removal timer cancelled on replace/remove.
    /// - **Linux:** passes `expire_timeout` (clamped to `1..=i32::MAX` ms) to FDO `Notify`.
    /// - **Android:** sets `Notification.Builder.setTimeoutAfter(ms)` on API 26+.
    /// - **Web:** closes the `Notification` via `setTimeout` (cleared on close/click/remove).
    pub fn expires_after(mut self, duration: Duration) -> Self {
        self.expires_after = Some(duration);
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
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) icon: Option<PathBuf>,
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) icon_name: Option<String>,
    pub(crate) scheme: Option<String>,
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
    ///
    /// Standard schemes (`about`, `blob`, `data`, `file`, `ftp`, `http`, `https`, `javascript`,
    /// `mailto`, `vbscript`, `ws`, `wss`) are rejected by [`register`](crate::register) and
    /// [`adopt`](crate::adopt) as well as
    /// [`click_from_url_with_scheme`](crate::click_from_url_with_scheme).
    pub fn activation(mut self, scheme: impl Into<String>) -> Self {
        self.scheme = Some(scheme.into());
        self
    }
}
