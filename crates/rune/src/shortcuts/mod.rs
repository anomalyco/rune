//! System-wide shortcuts. Native registrations belong to the app's event-loop thread.
//! Nothing connects to the desktop until the first registration.
mod double_tap;
mod hold;
mod parse;
mod keys;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
mod layout_macos;
#[cfg(all(feature = "desktop-shell", test, target_os = "macos"))]
pub(crate) use layout_macos::force as force_layout;
pub use keys::{PhysicalKeyCode, modifier_keycaps};
pub(crate) use keys::us_char;
mod service;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
mod macos;
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
mod windows;
#[cfg(all(feature = "desktop-shell", target_os = "linux", x11))]
mod x11;
#[cfg(all(feature = "desktop-shell", any(all(target_os = "linux", x11), test)))]
mod x11_repeat;
#[cfg(all(feature = "desktop-shell", target_os = "linux", feature = "dbus"))]
mod wayland;
#[cfg(all(feature = "desktop-shell", any(all(target_os = "linux", feature = "dbus"), test)))]
mod wayland_session;

pub use double_tap::{DEFAULT_DOUBLE_PRESS_INTERVAL, DoublePress, ShortcutModifier};
pub use hold::{GlobalShortcutEvent, ShortcutPhase};
pub use parse::Shortcut;
pub(crate) use service::{Guard, Hub, register_shortcuts};
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
pub(crate) use service::HubCore;
use service::ShortcutHandler;
use std::sync::Arc;

/// An opaque registration, unique within this process. It is not an accelerator hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShortcutId(u32);

/// Registration failures callers can act on without inspecting platform error strings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutError {
    Conflict,
    Unsupported,
    InvalidAccelerator(String),
    /// Runtime registration requires a running app. Static builders work before run().
    NotRunning,
    UnknownId,
    /// The user declined the portal's shortcut permission dialog.
    PermissionDenied,
    Backend(String),
}

impl std::fmt::Display for ShortcutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict => f.write_str("shortcut is already registered"),
            Self::Unsupported => f.write_str("global shortcuts are unsupported in this desktop session"),
            Self::InvalidAccelerator(s) => write!(f, "invalid accelerator: {s}"),
            Self::NotRunning => f.write_str("the shortcut's app is not running"),
            Self::UnknownId => f.write_str("unknown shortcut registration"),
            Self::PermissionDenied => f.write_str("shortcut permission was declined"),
            Self::Backend(s) => write!(f, "shortcut backend: {s}"),
        }
    }
}
impl std::error::Error for ShortcutError {}

/// What a global shortcut registration listens for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Trigger {
    Chord(Shortcut),
    DoublePress(DoublePress),
}

impl Trigger {
    pub(super) fn conflicts_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Chord(a), Self::Chord(b)) => a == b,
            (Self::DoublePress(a), Self::DoublePress(b)) => a.modifier().conflicts_with(b.modifier()),
            _ => false,
        }
    }
}

/// Optional desktop metadata and phase preference for a global shortcut registration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ShortcutDetails {
    pub(super) id: Option<String>,
    pub(super) description: Option<String>,
    /// True when the caller asked for release events (hold-to-talk). Backends that need an
    /// extra hook for releases (Windows `WH_KEYBOARD_LL`) only install it when this is true.
    pub(super) wants_release: bool,
}

impl ShortcutDetails {
    pub(super) fn named(id: impl Into<String>, description: impl Into<String>) -> Self {
        let trim = |s: String| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        Self { id: trim(id.into()), description: trim(description.into()), wants_release: false }
    }

    pub(super) fn hold() -> Self {
        Self { id: None, description: None, wants_release: true }
    }

    pub(super) fn named_hold(id: impl Into<String>, description: impl Into<String>) -> Self {
        let mut details = Self::named(id, description);
        details.wants_release = true;
        details
    }

    #[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
    pub(super) fn portal_id(&self, shortcut: &Shortcut) -> String {
        self.id.clone().unwrap_or_else(|| shortcut.to_string())
    }

    #[cfg(any(all(target_os = "linux", feature = "dbus"), test))]
    pub(super) fn portal_description(&self, shortcut: &Shortcut) -> String {
        self.description.clone().unwrap_or_else(|| format!("Shortcut {shortcut}"))
    }
}

type Sink = Arc<dyn Fn(ShortcutId, ShortcutPhase, Option<String>) + Send + Sync>;
trait Backend {
    fn register(&mut self, id: ShortcutId, shortcut: &Shortcut) -> Result<(), ShortcutError>;
    fn register_with(&mut self, id: ShortcutId, shortcut: &Shortcut, _details: &ShortcutDetails) -> Result<(), ShortcutError> {
        self.register(id, shortcut)
    }
    fn register_batch(&mut self, items: &[(ShortcutId, Shortcut, ShortcutDetails)]) -> Vec<Result<(), ShortcutError>> {
        items.iter().map(|(id, shortcut, details)| self.register_with(*id, shortcut, details)).collect()
    }
    fn register_double_press(&mut self, _id: ShortcutId, _trigger: DoublePress, _wants_release: bool) -> Result<(), ShortcutError> {
        Err(ShortcutError::Unsupported)
    }
    fn unregister(&mut self, id: ShortcutId) -> Result<(), ShortcutError>;
}

#[cfg(target_os = "linux")]
type NativeBackend = Box<dyn Backend + Send>;
#[cfg(not(target_os = "linux"))]
type NativeBackend = Box<dyn Backend>;

/// Linux session environment used to choose between the GlobalShortcuts portal and X11 grabs.
#[cfg(any(test, target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LinuxEnv<'a> {
    /// Whether the app's own event loop is connected to Wayland (false on X11 and XWayland).
    wayland: bool,
    session_type: Option<&'a str>,
    wayland_display: Option<&'a str>,
    display: Option<&'a str>,
    dbus: bool,
}

#[cfg(any(test, target_os = "linux"))]
impl LinuxEnv<'_> {
    /// True when the desktop session is Wayland, including an XWayland app whose own event loop
    /// is X11. Explicit `XDG_SESSION_TYPE=x11` keeps X11 even if a stale `WAYLAND_DISPLAY` is
    /// present; an unset or other session type falls back to a non-empty `WAYLAND_DISPLAY`.
    fn wayland_session(self) -> bool {
        if self.wayland { return true; }
        match self.session_type.map(str::trim) {
            Some(t) if t.eq_ignore_ascii_case("wayland") => true,
            Some(t) if t.eq_ignore_ascii_case("x11") => false,
            _ => self.wayland_display.is_some_and(|d| !d.trim().is_empty()),
        }
    }

    fn has_x11_display(self) -> bool {
        self.display.is_some_and(|d| !d.trim().is_empty())
    }
}

/// Chooses and opens the Linux global shortcuts backend for `env`. Native Wayland apps require
/// the GlobalShortcuts portal; an XWayland app in a Wayland session tries the portal first so
/// shortcuts fire while native Wayland windows have focus, falling back to X11 grabs when the
/// portal is unavailable or `dbus` is disabled. Real X11 sessions open X11 directly. Without the
/// `x11` feature there are no X11 grabs: opening X11 returns `ShortcutError::Unsupported`.
#[cfg(any(test, target_os = "linux"))]
fn open_linux_backend<T>(
    env: LinuxEnv<'_>,
    open_portal: impl FnOnce() -> Result<T, ShortcutError>,
    open_x11: impl FnOnce() -> Result<T, ShortcutError>,
) -> Result<T, ShortcutError> {
    if env.wayland_session() {
        if env.dbus {
            match open_portal() {
                Ok(portal) => return Ok(portal),
                Err(error) if env.wayland || !env.has_x11_display() => return Err(error),
                Err(_) => {}
            }
        } else if env.wayland {
            return Err(ShortcutError::Unsupported);
        }
    }
    if env.has_x11_display() { open_x11() } else { Err(ShortcutError::Unsupported) }
}

/// Number of keycodes to request from X11 `GetKeyboardMapping` without `u8` overflow or
/// underflow when a server reports degenerate bounds (`min_keycode == 0 && max_keycode == 255` or
/// `max_keycode < min_keycode`).
#[cfg(any(test, all(target_os = "linux", x11)))]
pub(super) fn x11_keyboard_mapping_count(min_keycode: u8, max_keycode: u8) -> u8 {
    if max_keycode < min_keycode {
        return 0;
    }
    let span = u16::from(max_keycode) - u16::from(min_keycode) + 1;
    u8::try_from(span).unwrap_or(u8::MAX)
}

/// Keycodes mapped to `XK_Num_Lock` (`0xff7f`) in an X11 `GetKeyboardMapping` reply, guarding
/// against `keysyms_per_keycode == 0` (`chunks(0)` panic) and `u8` keycode addition overflow.
#[cfg(any(test, all(target_os = "linux", x11)))]
pub(super) fn x11_numlock_keycodes(
    min_keycode: u8,
    keysyms_per_keycode: u8,
    keysyms: &[u32],
) -> Vec<u8> {
    const XK_NUM_LOCK: u32 = 0xff7f;
    let per = usize::from(keysyms_per_keycode);
    if per == 0 {
        return Vec::new();
    }
    let mut numcodes = Vec::new();
    for (index, syms) in keysyms.chunks(per).enumerate() {
        let Some(code) = usize::from(min_keycode)
            .checked_add(index)
            .and_then(|c| u8::try_from(c).ok())
        else {
            break;
        };
        if syms.contains(&XK_NUM_LOCK) {
            numcodes.push(code);
        }
    }
    numcodes
}

/// Modifier mask bits for any of the 8 X11 modifier rows containing a NumLock keycode, guarding
/// against `keycodes_per_modifier == 0` and shift overflow on malformed server replies.
#[cfg(any(test, all(target_os = "linux", x11)))]
pub(super) fn x11_numlock_mask(
    numcodes: &[u8],
    keycodes_per_modifier: u8,
    keycodes: &[u8],
) -> u16 {
    let per = usize::from(keycodes_per_modifier);
    if per == 0 {
        return 0;
    }
    let mut numlock = 0u16;
    for (index, keys) in keycodes.chunks(per).take(8).enumerate() {
        if keys.iter().any(|k| numcodes.contains(k)) {
            numlock |= 1u16 << index;
        }
    }
    numlock
}

#[cfg(target_os = "linux")]
struct CachedLinuxEnv {
    session_type: Option<Box<str>>,
    wayland_display: Option<Box<str>>,
    display: Option<Box<str>>,
}

#[cfg(target_os = "linux")]
fn cached_linux_env() -> &'static CachedLinuxEnv {
    static ENV: std::sync::OnceLock<CachedLinuxEnv> = std::sync::OnceLock::new();
    ENV.get_or_init(|| CachedLinuxEnv {
        session_type: crate::env::var("XDG_SESSION_TYPE").map(String::into_boxed_str),
        wayland_display: crate::env::var("WAYLAND_DISPLAY").map(String::into_boxed_str),
        display: crate::env::var("DISPLAY").map(String::into_boxed_str),
    })
}

#[cfg(target_os = "linux")]
#[cfg_attr(not(all(feature = "desktop-shell", any(x11, feature = "dbus"))), allow(unused_variables))]
fn linux_backend(wayland: bool, sink: Sink) -> Result<NativeBackend, ShortcutError> {
    let cached = cached_linux_env();
    let env = LinuxEnv {
        wayland,
        session_type: cached.session_type.as_deref(),
        wayland_display: cached.wayland_display.as_deref(),
        display: cached.display.as_deref(),
        dbus: cfg!(feature = "dbus"),
    };
    open_linux_backend(
        env,
        || {
            #[cfg(all(feature = "desktop-shell", feature = "dbus"))]
            { Ok(Box::new(wayland::Native::new(sink.clone())?) as NativeBackend) }
            #[cfg(not(all(feature = "desktop-shell", feature = "dbus")))]
            { Err(ShortcutError::Unsupported) }
        },
        || {
            #[cfg(all(feature = "desktop-shell", x11))]
            { Ok(Box::new(x11::Native::new(sink.clone())?) as NativeBackend) }
            #[cfg(not(all(feature = "desktop-shell", x11)))]
            { Err(ShortcutError::Unsupported) }
        },
    )
}

fn backend(wayland: bool, sink: Sink) -> Result<NativeBackend, ShortcutError> {
    let _ = wayland;
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    return Ok(Box::new(macos::Native::new(sink)?));
    #[cfg(all(feature = "desktop-shell", target_os = "windows"))]
    return Ok(Box::new(windows::Native::new(sink)?));
    #[cfg(target_os = "linux")]
    return linux_backend(wayland, sink);
    #[cfg(not(any(target_os = "linux", all(feature = "desktop-shell", any(target_os = "macos", target_os = "windows")))))]
    { let _ = sink; Err(ShortcutError::Unsupported) }
}

/// The desktop's own claim on a chord. Only macOS publishes one (its symbolic hotkeys).
fn system_owner(shortcut: &Shortcut) -> Option<String> {
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    return macos::system_owner(shortcut);
    #[cfg(not(all(feature = "desktop-shell", target_os = "macos")))]
    { let _ = shortcut; None }
}

// Keep native status mapping pure so tests can inject failures without grabbing the desktop.
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
fn native_status(code: i64, conflict: i64) -> Result<(), ShortcutError> {
    match code {
        0 => Ok(()),
        c if c == conflict => Err(ShortcutError::Conflict),
        c => Err(ShortcutError::Backend(format!("native status {c}"))),
    }
}

impl<S: 'static> crate::App<S> {
    /// Register when the app starts, on the same thread and state as its windows.
    /// Errors are reported once to stderr and retained by `AppHandle::take_shortcut_errors`.
    /// Headless scripts register virtually, without connecting to the desktop.
    ///
    /// On Wayland, all startup shortcuts bind together in one GlobalShortcuts portal session.
    /// Each shortcut defaults to its canonical accelerator string as its portal id and
    /// `"Shortcut <chord>"` as its description; use [`Self::global_shortcut_named`] to give it
    /// a custom stable id and user-facing description.
    pub fn global_shortcut(self, accelerator: &str, handler: fn(&mut S, &mut crate::Tx)) -> Self {
        self.shared.shortcuts.pending(accelerator.parse().map(Trigger::Chord), ShortcutDetails::default(), ShortcutHandler::Press(Arc::new(handler)));
        self
    }

    /// Register a startup global shortcut with a stable desktop `id` and a user-facing
    /// `description` shown in Wayland's GlobalShortcuts consent dialog and desktop Settings.
    ///
    /// A blank `id` falls back to the canonical accelerator string; a blank `description` falls
    /// back to `"Shortcut <chord>"`. Other platforms ignore `id` and `description`.
    pub fn global_shortcut_named(
        self,
        accelerator: &str,
        id: impl Into<String>,
        description: impl Into<String>,
        handler: fn(&mut S, &mut crate::Tx),
    ) -> Self {
        self.shared.shortcuts.pending(accelerator.parse().map(Trigger::Chord), ShortcutDetails::named(id, description), ShortcutHandler::Press(Arc::new(handler)));
        self
    }

    /// Register a startup global shortcut that reports both press and release phases (for
    /// hold-to-talk). Unregistering while held synthesizes a clean `ShortcutPhase::Released`.
    pub fn global_shortcut_hold(
        self,
        accelerator: &str,
        handler: fn(&mut S, GlobalShortcutEvent, &mut crate::Tx),
    ) -> Self {
        self.shared.shortcuts.pending(accelerator.parse().map(Trigger::Chord), ShortcutDetails::hold(), ShortcutHandler::Phase(Arc::new(handler)));
        self
    }

    /// Like [`Self::global_shortcut_hold`], with a stable desktop `id` and user-facing
    /// `description` for Wayland's GlobalShortcuts portal.
    pub fn global_shortcut_hold_named(
        self,
        accelerator: &str,
        id: impl Into<String>,
        description: impl Into<String>,
        handler: fn(&mut S, GlobalShortcutEvent, &mut crate::Tx),
    ) -> Self {
        self.shared.shortcuts.pending(accelerator.parse().map(Trigger::Chord), ShortcutDetails::named_hold(id, description), ShortcutHandler::Phase(Arc::new(handler)));
        self
    }

    /// Register a startup modifier double-press shortcut (for example `ShortcutModifier::Alt`
    /// or `DoublePress::new(ShortcutModifier::RightAlt).within(Duration::from_millis(300))`).
    ///
    /// Fires when the modifier is tapped twice within its interval without any intervening key.
    /// Wayland's GlobalShortcuts portal has no modifier-only API and reports
    /// `ShortcutError::Unsupported` via `take_shortcut_errors`.
    pub fn global_double_press(
        self,
        trigger: impl Into<DoublePress>,
        handler: fn(&mut S, &mut crate::Tx),
    ) -> Self {
        self.shared.shortcuts.pending(Ok(Trigger::DoublePress(trigger.into())), ShortcutDetails::default(), ShortcutHandler::Press(Arc::new(handler)));
        self
    }

    /// Like [`Self::global_double_press`], delivering [`ShortcutPhase::Pressed`] when the second
    /// tap starts and [`ShortcutPhase::Released`] when the modifier is released (hold-to-talk
    /// after double-tap).
    pub fn global_double_press_hold(
        self,
        trigger: impl Into<DoublePress>,
        handler: fn(&mut S, GlobalShortcutEvent, &mut crate::Tx),
    ) -> Self {
        self.shared.shortcuts.pending(Ok(Trigger::DoublePress(trigger.into())), ShortcutDetails::hold(), ShortcutHandler::Phase(Arc::new(handler)));
        self
    }

    /// Let `global_shortcut` and `register_shortcut` take a chord without ⌘, ⌃ or ⌥ (Ctrl, Alt
    /// or Super elsewhere), such as Space or ⇧A, which then can't be typed in any app. By
    /// default those fail with `InvalidAccelerator`; F1–F24 and Print Screen are always allowed
    /// alone.
    pub fn allow_unmodified_shortcuts(self) -> Self {
        register_shortcuts(); self.shared.shortcuts.allow_unmodified();
        self
    }
}

impl<S: 'static> crate::AppHandle<S> {
    /// Register a shortcut and return the actual backend result. On the app thread this is
    /// immediate; on macOS/Windows other threads wait for the loop to process the request.
    /// Do not join such callers from the app thread. Linux registrations can run off-thread;
    /// use a worker for Wayland consent dialogs to keep the UI responsive. Portal consent is
    /// bounded to two minutes and the user may choose a different trigger.
    pub fn register_shortcut(&self, shortcut: Shortcut, handler: impl Fn(&mut S, &mut crate::Tx) + Send + Sync + 'static) -> Result<ShortcutId, ShortcutError> {
        self.shared.shortcuts.register(Trigger::Chord(shortcut), ShortcutDetails::default(), ShortcutHandler::Press(Arc::new(handler)))
    }

    /// Register a shortcut at runtime with a stable desktop `id` and user-facing `description`
    /// for Wayland's GlobalShortcuts portal. A blank `id` falls back to the canonical chord and
    /// a blank `description` falls back to `"Shortcut <chord>"`.
    pub fn register_shortcut_named(
        &self,
        shortcut: Shortcut,
        id: impl Into<String>,
        description: impl Into<String>,
        handler: impl Fn(&mut S, &mut crate::Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        self.shared.shortcuts.register(Trigger::Chord(shortcut), ShortcutDetails::named(id, description), ShortcutHandler::Press(Arc::new(handler)))
    }

    /// Register a global shortcut that delivers both [`ShortcutPhase::Pressed`] on key-down and
    /// [`ShortcutPhase::Released`] on key-up (for hold-to-talk). Unregistering while held
    /// synthesizes a clean `Released` event.
    pub fn register_hold_shortcut(
        &self,
        shortcut: Shortcut,
        handler: impl Fn(&mut S, GlobalShortcutEvent, &mut crate::Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        self.shared.shortcuts.register(Trigger::Chord(shortcut), ShortcutDetails::hold(), ShortcutHandler::Phase(Arc::new(handler)))
    }

    /// Like [`Self::register_hold_shortcut`], with a stable desktop `id` and user-facing
    /// `description` for Wayland's GlobalShortcuts portal.
    pub fn register_hold_shortcut_named(
        &self,
        shortcut: Shortcut,
        id: impl Into<String>,
        description: impl Into<String>,
        handler: impl Fn(&mut S, GlobalShortcutEvent, &mut crate::Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        self.shared.shortcuts.register(Trigger::Chord(shortcut), ShortcutDetails::named_hold(id, description), ShortcutHandler::Phase(Arc::new(handler)))
    }

    /// Register a global modifier double-press shortcut (default 350 ms interval, configurable
    /// via [`DoublePress::within`]). Cancelled if another key is pressed in between.
    /// Returns `ShortcutError::Unsupported` on Wayland's GlobalShortcuts portal.
    pub fn register_double_press(
        &self,
        trigger: impl Into<DoublePress>,
        handler: impl Fn(&mut S, &mut crate::Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        self.shared.shortcuts.register(Trigger::DoublePress(trigger.into()), ShortcutDetails::default(), ShortcutHandler::Press(Arc::new(handler)))
    }

    /// Like [`Self::register_double_press`], delivering [`ShortcutPhase::Pressed`] on the second
    /// modifier press and [`ShortcutPhase::Released`] when that modifier is released (hold-to-talk
    /// after double-tap).
    pub fn register_double_press_hold(
        &self,
        trigger: impl Into<DoublePress>,
        handler: impl Fn(&mut S, GlobalShortcutEvent, &mut crate::Tx) + Send + Sync + 'static,
    ) -> Result<ShortcutId, ShortcutError> {
        self.shared.shortcuts.register(Trigger::DoublePress(trigger.into()), ShortcutDetails::hold(), ShortcutHandler::Phase(Arc::new(handler)))
    }

    /// Release a registration owned by this app. Already queued activations become no-ops.
    pub fn unregister_shortcut(&self, id: ShortcutId) -> Result<(), ShortcutError> {
        register_shortcuts(); self.shared.shortcuts.unregister(id)
    }

    /// Who holds `shortcut`, when Rune or the desktop can say: this App or another Rune App in
    /// the process (its title), or on macOS a system shortcut ("Spotlight", "Mission Control",
    /// "macOS" for others). None when unknown, including other apps' Carbon, Win32, X11 and
    /// portal grabs, before the app runs and for chords headless runs didn't register.
    /// Ask after `ShortcutError::Conflict` to name the owner in a message.
    pub fn shortcut_owner(&self, shortcut: &Shortcut) -> Option<String> {
        register_shortcuts(); self.shared.shortcuts.owner(shortcut)
    }

    /// Drain startup registration failures. Runtime methods return their errors directly.
    pub fn take_shortcut_errors(&self) -> Vec<ShortcutError> {
        register_shortcuts(); self.shared.shortcuts.errors()
    }
}

impl crate::Tx {
    /// Wayland's compositor-issued token for this shortcut activation. Forward it to
    /// `AppHandle::activate(token)` to show and focus the quick panel. None on other backends.
    pub fn activation_token(&self) -> Option<&str> { self.cold().and_then(|cold| cold.shortcut_activation_token.as_deref()) }
}

#[cfg(test)]
pub(crate) use service::shortcuts_hook_registered;

#[cfg(test)]
mod tests;
