//! Lazy `OnceLock` hook table and shared POD/callback aliases decoupling `crate::app` from
//! desktop-shell modules (`power`, `spotlight`, `desktop_pointer`, and `session_lock`).
//!
//! `PowerEvent`, `OnPower`, and `OnSpotlightOpen` live here (re-exported verbatim from
//! `crate::app`, `crate::power`, and `crate::spotlight`) because `app/requests.rs` keeps its
//! `shared` submodule private. While `app` and the shell modules live in the same crate, the first
//! call lazily invokes `crate::session_lock::ensure_app_shell_hooks()`; once `rune-shell` splits
//! out above `rune-host`, the shell crate calls [`register`] directly (or leaves the table
//! unregistered for lean builds).

#![forbid(unsafe_code)]

#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
use std::sync::OnceLock;

use crate::window::desktop_pointer_types::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerSubscription,
};

/// System power, screen-lock, and user-session transitions delivered to
/// [`App::on_power`](crate::App::on_power) and [`WindowSpec::on_power`](crate::WindowSpec::on_power).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PowerEvent {
    /// The machine is about to enter sleep or suspend.
    WillSleep,
    /// The machine resumed from sleep or suspend.
    ///
    /// `user` is `true` when the wake is interactive (displays awake or user-initiated resume),
    /// and `false` for an automatic background ("dark") wake such as macOS Power Nap before
    /// displays wake or Windows `PBT_APMRESUMEAUTOMATIC` without user presence.
    DidWake { user: bool },
    /// The user's screen or session was locked.
    ScreenLocked,
    /// The user's screen or session was unlocked.
    ScreenUnlocked,
    /// The user's console session became active (for example, returning via Fast User Switching).
    ///
    /// Emitted on macOS via `NSWorkspaceSessionDidBecomeActiveNotification`. Windows and Linux
    /// do not currently emit this event; headless scripts deliver it with
    /// `{"power": "session-active"}`.
    SessionActive,
    /// The user's console session resigned active status (for example, switching away via Fast
    /// User Switching).
    ///
    /// Emitted on macOS via `NSWorkspaceSessionDidResignActiveNotification`. Windows and Linux
    /// do not currently emit this event; headless scripts deliver it with
    /// `{"power": "session-inactive"}`.
    SessionInactive,
}

/// [`App::on_power`](crate::App::on_power)'s hook signature.
pub(crate) type OnPower<S> = fn(&mut S, PowerEvent, &mut crate::Tx);

/// [`App::on_spotlight_open`](crate::App::on_spotlight_open)'s hook.
pub(crate) type OnSpotlightOpen<S> = Box<dyn Fn(&mut S, String, &mut crate::Tx)>;

#[cfg(feature = "desktop-shell")]
pub(crate) type DesktopPointerCallback = Box<dyn FnMut(DesktopPointerEvent) + Send + 'static>;

/// Non-generic callbacks supplied by `desktop_pointer` and `session_lock` (or a future
/// `rune-shell` crate).
#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
pub(crate) struct AppShellHooks {
    #[cfg(feature = "desktop-shell")]
    pub(crate) observe_desktop_pointer:
        fn(DesktopPointerCallback) -> Result<DesktopPointerSubscription, DesktopPointerError>,

    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    pub(crate) session_lock_push_lock:
        fn(Box<dyn FnMut(crate::SessionLockEvent) + Send + 'static>) -> crate::SessionLockHandle,

    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    pub(crate) session_lock_push_unlock: fn(),
}

#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
static HOOKS: OnceLock<AppShellHooks> = OnceLock::new();

/// Registers the app shell callback table. The first registration wins.
#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
pub(crate) fn register(hooks: AppShellHooks) {
    HOOKS.get_or_init(|| hooks);
}

#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
#[inline]
fn get() -> Option<&'static AppShellHooks> {
    if let Some(hooks) = HOOKS.get() {
        return Some(hooks);
    }
    register_default()
}

#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
#[cold]
#[inline(never)]
fn register_default() -> Option<&'static AppShellHooks> {
    crate::session_lock::ensure_app_shell_hooks();
    HOOKS.get()
}

#[inline]
pub(crate) fn observe_desktop_pointer(
    on_event: impl FnMut(DesktopPointerEvent) + Send + 'static,
) -> Result<DesktopPointerSubscription, DesktopPointerError> {
    #[cfg(feature = "desktop-shell")]
    if let Some(hooks) = get() {
        return (hooks.observe_desktop_pointer)(Box::new(on_event));
    }
    #[cfg(not(feature = "desktop-shell"))]
    let _ = on_event;
    Err(DesktopPointerError::Unsupported)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
#[inline]
pub(crate) fn session_lock_push_lock(
    on_event: Box<dyn FnMut(crate::SessionLockEvent) + Send + 'static>,
) -> crate::SessionLockHandle {
    if let Some(hooks) = get() {
        return (hooks.session_lock_push_lock)(on_event);
    }
    let mut on_event = on_event;
    on_event(crate::SessionLockEvent::Unsupported(
        "session lock requires Wayland (ext_session_lock_v1)".into(),
    ));
    crate::SessionLockHandle::disconnected()
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
#[inline]
pub(crate) fn session_lock_push_unlock() {
    if let Some(hooks) = get() {
        (hooks.session_lock_push_unlock)();
    }
}
