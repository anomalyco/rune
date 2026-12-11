//! The value types of the API: [`Notification`], [`Click`] and [`Identity`].

use std::path::PathBuf;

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
    pub fn activation(mut self, scheme: impl Into<String>) -> Self {
        self.scheme = Some(scheme.into());
        self
    }
}
