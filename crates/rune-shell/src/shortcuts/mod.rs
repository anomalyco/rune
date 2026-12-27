//! System-wide shortcuts. Native registrations belong to the app's event-loop thread.
//! Nothing connects to the desktop until the first registration.
#[doc(hidden)] pub use rune_el::shortcuts::double_tap;
#[doc(hidden)] pub use rune_el::shortcuts::hold;
#[doc(hidden)] pub use rune_el::shortcuts::parse;
#[doc(hidden)] pub use rune_el::shortcuts::keys;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)] pub mod layout_macos;
#[cfg(all(feature = "desktop-shell", any(test, feature = "test-hooks"), target_os = "macos"))]
#[doc(hidden)] pub use layout_macos::force as force_layout;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod layout_windows;
pub use keys::{PhysicalKeyCode, keyboard_layout_generation, modifier_keycaps};
#[cfg(any(test, feature = "test-hooks", target_arch = "wasm32", all(target_os = "windows", feature = "desktop-shell"), all(unix, not(target_os = "android"))))] #[doc(hidden)] pub use keys::us_char;
#[doc(hidden)] pub mod service;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)] pub mod macos;
#[cfg(all(feature = "desktop-shell", target_os = "windows"))]
#[doc(hidden)] pub mod windows;
#[cfg(all(feature = "desktop-shell", target_os = "linux", feature = "x11"))]
#[doc(hidden)] pub mod x11;
#[cfg(all(feature = "desktop-shell", any(all(target_os = "linux", feature = "x11"), test, feature = "test-hooks")))]
#[doc(hidden)] pub mod x11_repeat;
#[cfg(all(feature = "desktop-shell", target_os = "linux", feature = "dbus"))]
#[doc(hidden)] pub mod wayland;
#[cfg(all(feature = "desktop-shell", any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks")))]
#[doc(hidden)] pub mod wayland_session;

pub use double_tap::{DEFAULT_DOUBLE_PRESS_INTERVAL, DoublePress, ShortcutModifier};
pub use hold::{GlobalShortcutEvent, ShortcutPhase};
pub use parse::Shortcut;
#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::shell_hooks::ShortcutsGuard as Guard;
#[doc(hidden)] pub use service::{HubCore, core_new, guard_attach, hub_new, register_shortcuts};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use service::ShortcutsHubExt;
use service::{Hub, ShortcutHandler, ShortcutsCoreExt};
use std::sync::Arc;

pub use rune_el::shortcuts::{ShortcutError, ShortcutId};
#[doc(hidden)] pub use rune_el::shortcuts::Trigger;

/// Optional desktop metadata and phase preference for a global shortcut registration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ShortcutDetails {
    #[doc(hidden)] pub id: Option<String>,
    #[doc(hidden)] pub description: Option<String>,
    /// True when the caller asked for release events (hold-to-talk). Backends that need an
    /// extra hook for releases (Windows `WH_KEYBOARD_LL`) only install it when this is true.
    #[doc(hidden)] pub wants_release: bool,
}

impl ShortcutDetails {
    #[doc(hidden)] pub fn named(id: impl Into<String>, description: impl Into<String>) -> Self {
        let trim = |s: String| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        Self { id: trim(id.into()), description: trim(description.into()), wants_release: false }
    }

    #[doc(hidden)] pub fn hold() -> Self {
        Self { id: None, description: None, wants_release: true }
    }

    #[doc(hidden)] pub fn named_hold(id: impl Into<String>, description: impl Into<String>) -> Self {
        let mut details = Self::named(id, description);
        details.wants_release = true;
        details
    }

    #[cfg(any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn portal_id(&self, shortcut: &Shortcut) -> String {
        self.id.clone().unwrap_or_else(|| shortcut.to_string())
    }

    #[cfg(any(all(target_os = "linux", feature = "dbus"), test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn portal_description(&self, shortcut: &Shortcut) -> String {
        self.description.clone().unwrap_or_else(|| format!("Shortcut {shortcut}"))
    }
}

#[doc(hidden)] pub type Sink = Arc<dyn Fn(ShortcutId, ShortcutPhase, Option<String>) + Send + Sync>;
#[doc(hidden)] pub trait Backend {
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
#[doc(hidden)] pub type NativeBackend = Box<dyn Backend + Send>;
#[cfg(not(target_os = "linux"))]
#[doc(hidden)] pub type NativeBackend = Box<dyn Backend>;

/// Linux session environment used to choose between the GlobalShortcuts portal and X11 grabs.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct LinuxEnv<'a> {
    /// Whether the app's own event loop is connected to Wayland (false on X11 and XWayland).
    #[doc(hidden)] pub wayland: bool,
    #[doc(hidden)] pub session_type: Option<&'a str>,
    #[doc(hidden)] pub wayland_display: Option<&'a str>,
    #[doc(hidden)] pub display: Option<&'a str>,
    #[doc(hidden)] pub dbus: bool,
}

#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
impl LinuxEnv<'_> {
    /// True when the desktop session is Wayland, including an XWayland app whose own event loop
    /// is X11. Explicit `XDG_SESSION_TYPE=x11` keeps X11 even if a stale `WAYLAND_DISPLAY` is
    /// present; an unset or other session type falls back to a non-empty `WAYLAND_DISPLAY`.
    #[doc(hidden)] pub fn wayland_session(self) -> bool {
        if self.wayland { return true; }
        match self.session_type.map(str::trim) {
            Some(t) if t.eq_ignore_ascii_case("wayland") => true,
            Some(t) if t.eq_ignore_ascii_case("x11") => false,
            _ => self.wayland_display.is_some_and(|d| !d.trim().is_empty()),
        }
    }

    #[doc(hidden)] pub fn has_x11_display(self) -> bool {
        self.display.is_some_and(|d| !d.trim().is_empty())
    }
}

/// Chooses and opens the Linux global shortcuts backend for `env`. Native Wayland apps require
/// the GlobalShortcuts portal; an XWayland app in a Wayland session tries the portal first so
/// shortcuts fire while native Wayland windows have focus, falling back to X11 grabs when the
/// portal is unavailable or `dbus` is disabled. Real X11 sessions open X11 directly. Without the
/// `x11` feature there are no X11 grabs: opening X11 returns `ShortcutError::Unsupported`.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn open_linux_backend<T>(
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
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "x11")))]
#[doc(hidden)] pub fn x11_keyboard_mapping_count(min_keycode: u8, max_keycode: u8) -> u8 {
    if max_keycode < min_keycode {
        return 0;
    }
    let span = u16::from(max_keycode) - u16::from(min_keycode) + 1;
    u8::try_from(span).unwrap_or(u8::MAX)
}

/// Keycodes mapped to `XK_Num_Lock` (`0xff7f`) in an X11 `GetKeyboardMapping` reply, guarding
/// against `keysyms_per_keycode == 0` (`chunks(0)` panic) and `u8` keycode addition overflow.
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "x11")))]
#[doc(hidden)] pub fn x11_numlock_keycodes(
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
#[cfg(any(test, feature = "test-hooks", all(target_os = "linux", feature = "x11")))]
#[doc(hidden)] pub fn x11_numlock_mask(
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
#[doc(hidden)] pub struct CachedLinuxEnv {
    #[doc(hidden)] pub session_type: Option<Box<str>>,
    #[doc(hidden)] pub wayland_display: Option<Box<str>>,
    #[doc(hidden)] pub display: Option<Box<str>>,
}

#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn cached_linux_env() -> &'static CachedLinuxEnv {
    static ENV: std::sync::OnceLock<CachedLinuxEnv> = std::sync::OnceLock::new();
    ENV.get_or_init(|| CachedLinuxEnv {
        session_type: crate::env::var("XDG_SESSION_TYPE").map(String::into_boxed_str),
        wayland_display: crate::env::var("WAYLAND_DISPLAY").map(String::into_boxed_str),
        display: crate::env::var("DISPLAY").map(String::into_boxed_str),
    })
}

#[cfg(target_os = "linux")]
#[cfg_attr(not(all(feature = "desktop-shell", any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), feature = "dbus"))), allow(unused_variables))]
#[doc(hidden)] pub fn linux_backend(wayland: bool, sink: Sink) -> Result<NativeBackend, ShortcutError> {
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
            #[cfg(all(feature = "desktop-shell", unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            { Ok(Box::new(x11::Native::new(sink.clone())?) as NativeBackend) }
            #[cfg(not(all(feature = "desktop-shell", unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
            { Err(ShortcutError::Unsupported) }
        },
    )
}

#[doc(hidden)] pub fn backend(wayland: bool, sink: Sink) -> Result<NativeBackend, ShortcutError> {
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
#[doc(hidden)] pub fn system_owner(shortcut: &Shortcut) -> Option<String> {
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    return macos::system_owner(shortcut);
    #[cfg(not(all(feature = "desktop-shell", target_os = "macos")))]
    { let _ = shortcut; None }
}

// Keep native status mapping pure so tests can inject failures without grabbing the desktop.
#[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows"))]
#[doc(hidden)] pub fn native_status(code: i64, conflict: i64) -> Result<(), ShortcutError> {
    match code {
        0 => Ok(()),
        c if c == conflict => Err(ShortcutError::Conflict),
        c => Err(ShortcutError::Backend(format!("native status {c}"))),
    }
}

#[doc(hidden)] pub fn downcast_hub(hub: &crate::app::shell_hooks::ErasedShellCore) -> &Hub {
    hub.downcast_ref::<Hub>().expect("ShortcutsHub backing type")
}

#[doc(hidden)] pub fn details_for(named: Option<(String, String)>, hold: bool) -> ShortcutDetails {
    match (named, hold) {
        (Some((id, description)), false) => ShortcutDetails::named(id, description),
        (Some((id, description)), true) => ShortcutDetails::named_hold(id, description),
        (None, false) => ShortcutDetails::default(),
        (None, true) => ShortcutDetails::hold(),
    }
}

#[doc(hidden)] pub fn hub_pending(
    hub: &crate::app::shell_hooks::ErasedShellCore,
    trigger: Result<Trigger, ShortcutError>,
    named: Option<(String, String)>,
    handler: crate::app::shell_hooks::ErasedShortcutHandler,
) {
    let hold = matches!(handler, crate::app::shell_hooks::ErasedShortcutHandler::Phase(_));
    let details = details_for(named, hold);
    downcast_hub(hub).pending(trigger, details, ShortcutHandler::from(handler));
}

#[doc(hidden)] pub fn hub_register(
    hub: &crate::app::shell_hooks::ErasedShellCore,
    trigger: Trigger,
    named: Option<(String, String)>,
    handler: crate::app::shell_hooks::ErasedShortcutHandler,
) -> Result<ShortcutId, ShortcutError> {
    let hold = matches!(handler, crate::app::shell_hooks::ErasedShortcutHandler::Phase(_));
    let details = details_for(named, hold);
    downcast_hub(hub).register(trigger, details, ShortcutHandler::from(handler))
}

#[doc(hidden)] pub fn hub_unregister(
    hub: &crate::app::shell_hooks::ErasedShellCore,
    id: ShortcutId,
) -> Result<(), ShortcutError> {
    register_shortcuts();
    downcast_hub(hub).unregister(id)
}

#[doc(hidden)] pub fn core_allow_unmodified(hub: &Arc<HubCore>) {
    register_shortcuts();
    hub.inner().allow_unmodified();
}

#[doc(hidden)] pub fn core_owner(hub: &Arc<HubCore>, shortcut: &Shortcut) -> Option<String> {
    register_shortcuts();
    hub.inner().owner(shortcut)
}

#[doc(hidden)] pub fn core_errors(hub: &Arc<HubCore>) -> Vec<ShortcutError> {
    register_shortcuts();
    hub.inner().errors()
}


#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use service::shortcuts_hook_registered;



#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)] pub fn macos_shortcut_label(shortcut: &Shortcut, name: &str) -> Option<String> {
    rune_host::app::ensure_host_hooks();
    macos::keycode(name).and_then(|key| layout_macos::label(key, macos::carbon_mods(shortcut)))
}

/// Registers platform keyboard-layout translation and change-counter hooks with `rune-el`.
#[doc(hidden)] pub fn register_layout_hooks() {
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    rune_el::hooks::register_shortcut_label(macos_shortcut_label);
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android", target_os = "redox")),
    ))]
    {
        rune_el::hooks::register_shortcut_label(|shortcut, _| {
            winit::unix::xkb::active_key_label(shortcut.physical_key())
        });
        rune_el::hooks::register_keyboard_layout_generation(
            winit::unix::xkb::active_layout_generation,
        );
    }
    #[cfg(target_os = "windows")]
    {
        rune_el::hooks::register_shortcut_label(|shortcut, _| {
            layout_windows::label(shortcut.physical_key())
        });
        rune_el::hooks::register_keyboard_layout_generation(layout_windows::generation);
    }
}
