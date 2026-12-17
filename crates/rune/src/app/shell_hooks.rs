//! Lazy `OnceLock` hook table and shared POD/callback aliases decoupling `crate::app` from
//! desktop-shell modules (`power`, `spotlight`, `desktop_pointer`, `session_lock`, `open_url`,
//! `shortcuts`, and `native_menu`).
//!
//! `PowerEvent`, `OnPower`, `OnSpotlightOpen`, `OnOpenArgs`, and the four `AppHandle` URL-scheme
//! futures live here (re-exported verbatim from `crate::app`, `crate::power`, `crate::spotlight`,
//! and `crate::open_url::scheme`) because `app/handle.rs` and `app/requests/shared.rs` stay
//! private. While `app` and the shell modules live in the same crate, the first call invokes the
//! lazy initializer installed via [`register_bootstrap`] (falling back to `crate::ensure_el_hooks()`
//! on targets without a pre-main constructor or when called before one runs); once `rune-shell`
//! splits out above `rune-host`, the facade installs the bootstrap callback (or calls [`register`]
//! directly, or leaves the table unregistered for lean builds).

#![forbid(unsafe_code)]

use std::future::Future;
use std::pin::Pin;
#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use rune_el::open_url::scheme::{
    Slot, UrlSchemeError, UrlSchemeRestore, UrlSchemeRestoreToken, UrlSchemeStatus, poll_slot,
};

// Temporary type-preserving bridge re-exports while these items remain in `session_lock`,
// `shortcuts`, and `native_menu` (outside `app`/`input` prep slices); replace with lowered PODs
// and type-erased handles once `session_lock.rs`, `shortcuts/service/**`, `Shared::shortcuts`,
// and `Shared::menus` callers switch over.
pub(crate) use crate::native_menu::{
    app_menu_item as menu_app_item, app_menu_title as menu_app_title,
    handle_set_app_menu_title as menu_set_app_menu_title, handle_set_menu as menu_set,
    handle_take_errors as menu_errors,
};
pub(crate) use crate::shortcuts::{
    Hub as ShortcutsHub, app_allow_unmodified as shortcut_allow_unmodified,
    app_pending_phase as shortcut_pending_phase, app_pending_press as shortcut_pending_press,
    handle_errors as shortcut_errors, handle_owner as shortcut_owner,
    handle_register_phase as shortcut_register_phase,
    handle_register_press as shortcut_register_press, handle_unregister as shortcut_unregister,
};
use crate::window::desktop_pointer_types::{
    DesktopPointerError, DesktopPointerEvent, DesktopPointerSubscription,
};
pub(crate) use crate::{SessionLockEvent, SessionLockHandle};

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

/// [`App::on_open_args`](crate::App::on_open_args)'s hook.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type OnOpenArgs<S> = Box<dyn Fn(&mut S, crate::LaunchArgs, &mut crate::Tx)>;

/// The answer to [`AppHandle::register_url_scheme`](crate::AppHandle::register_url_scheme).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "the scheme is claimed either way; await this to learn whether it worked"]
pub struct RegisterUrlScheme {
    pub(super) slot: Arc<Mutex<Slot<()>>>,
}

impl Future for RegisterUrlScheme {
    type Output = Result<(), UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

/// The answer to [`AppHandle::url_scheme_status`](crate::AppHandle::url_scheme_status).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "await this to read the URL scheme's default-handler status"]
pub struct UrlSchemeStatusFuture {
    pub(super) slot: Arc<Mutex<Slot<UrlSchemeStatus>>>,
}

impl Future for UrlSchemeStatusFuture {
    type Output = Result<UrlSchemeStatus, UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

/// The answer to [`AppHandle::claim_url_scheme`](crate::AppHandle::claim_url_scheme).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "the scheme is claimed either way; await this to get the restore token or error"]
pub struct ClaimUrlScheme {
    pub(super) slot: Arc<Mutex<Slot<UrlSchemeRestoreToken>>>,
}

impl Future for ClaimUrlScheme {
    type Output = Result<UrlSchemeRestoreToken, UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

/// The answer to [`AppHandle::restore_url_scheme`](crate::AppHandle::restore_url_scheme) and
/// [`AppHandle::unregister_url_scheme`](crate::AppHandle::unregister_url_scheme).
/// Await it from any executor; it doesn't need the UI thread.
#[must_use = "await this to learn whether the URL scheme handler was restored"]
pub struct RestoreUrlScheme {
    pub(super) slot: Arc<Mutex<Slot<UrlSchemeRestore>>>,
}

impl Future for RestoreUrlScheme {
    type Output = Result<UrlSchemeRestore, UrlSchemeError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        poll_slot(&self.slot, cx)
    }
}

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
        fn(Box<dyn FnMut(SessionLockEvent) + Send + 'static>) -> SessionLockHandle,

    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    pub(crate) session_lock_push_unlock: fn(),
}

#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
static HOOKS: OnceLock<AppShellHooks> = OnceLock::new();

#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
static BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy app-shell hook bootstrap callback. The first registration wins.
#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
pub(crate) fn register_bootstrap(boot: fn()) {
    BOOTSTRAP.get_or_init(|| boot);
}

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
    if BOOTSTRAP.get().is_none() {
        crate::ensure_el_hooks();
    }
    if let Some(boot) = BOOTSTRAP.get() {
        boot();
    }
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

#[inline]
pub(crate) fn session_lock_push_lock(
    on_event: Box<dyn FnMut(SessionLockEvent) + Send + 'static>,
) -> SessionLockHandle {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    if let Some(hooks) = get() {
        return (hooks.session_lock_push_lock)(on_event);
    }
    let mut on_event = on_event;
    on_event(SessionLockEvent::Unsupported(
        "session lock requires Wayland (ext_session_lock_v1)".into(),
    ));
    SessionLockHandle::disconnected()
}

#[inline]
pub(crate) fn session_lock_push_unlock() {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    if let Some(hooks) = get() {
        (hooks.session_lock_push_unlock)();
    }
}
