//! Cross-platform session lock API (`ext_session_lock_v1` on Wayland).
//!
//! Call [`AppHandle::lock_session`](crate::AppHandle::lock_session) to lock the desktop session,
//! then open one [`WaylandSurface::SessionLock`](crate::WaylandSurface::SessionLock) overlay per
//! connected [`Display`](crate::Display) (and for any display announced later by
//! [`App::on_displays`](crate::App::on_displays)). Call
//! [`AppHandle::unlock_session`](crate::AppHandle::unlock_session) or [`SessionLockHandle::unlock`]
//! once the user has authenticated, and wait for [`SessionLockEvent::Unlocked`] before exiting.
//!
//! Dropping a [`SessionLockHandle`], closing a lock overlay, panicking, or exiting without
//! calling unlock leaves the session locked (fail-closed by protocol design).

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, OnceLock};

/// Lifecycle events delivered to the callback passed to
/// [`AppHandle::lock_session`](crate::AppHandle::lock_session).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionLockEvent {
    /// The compositor confirmed the session is locked (`ext_session_lock_v1.locked`).
    ///
    /// Normal windows are hidden and only lock surfaces created for this lock are shown.
    /// Watch [`App::on_displays`](crate::App::on_displays) to create lock overlays for any
    /// output hot-plugged while locked.
    Locked,
    /// The compositor processed `ext_session_lock_v1.unlock_and_destroy` and answered the
    /// follow-up `wl_display.sync` roundtrip; it is now safe to close lock surfaces or exit.
    Unlocked,
    /// The compositor rejected or ended the lock (`ext_session_lock_v1.finished`).
    ///
    /// Before [`Self::Locked`] this means the lock was refused. After [`Self::Locked`] Rune
    /// answers with `ext_session_lock_v1.unlock_and_destroy` as required by the protocol, and the
    /// session is unlocked.
    Finished,
    /// The Wayland display connection failed while this lock was being requested, held, or
    /// released, or was already lost when the lock was requested.
    ///
    /// Per `ext_session_lock_v1`, the compositor keeps a held lock when its client disconnects, so
    /// the session may still be locked and this process can no longer change its state.
    /// [`SessionLockHandle::is_locked`] becomes `false`; a lock screen that must fail closed
    /// should keep its record of the lock on `ConnectionLost` instead of treating the session as
    /// unlocked.
    ConnectionLost,
    /// Session locking is unavailable on this platform or compositor (for example off Wayland or
    /// when the compositor does not advertise `ext_session_lock_manager_v1`), or another session
    /// lock is already active in this app.
    Unsupported(String),
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use crate::window::shell_hooks::{HandleState, HubCommand, OnSessionLockEvent};

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[derive(Default)]
pub(crate) struct HandleState {
    locked: AtomicBool,
}

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
impl HandleState {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn set_locked(&self, locked: bool) {
        self.locked.store(locked, Ordering::Release);
    }

    pub(crate) fn is_locked(&self) -> bool {
        self.locked.load(Ordering::Acquire)
    }
}

/// Handle returned by [`AppHandle::lock_session`](crate::AppHandle::lock_session).
///
/// Dropping this handle **never** unlocks the session; only an explicit [`Self::unlock`] or
/// [`AppHandle::unlock_session`](crate::AppHandle::unlock_session) unlocks once
/// [`SessionLockEvent::Locked`] has been received.
#[derive(Clone)]
pub struct SessionLockHandle {
    state: Arc<HandleState>,
}

impl SessionLockHandle {
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android"), allow(dead_code))]
    pub(crate) fn new(state: Arc<HandleState>) -> Self {
        Self { state }
    }

    /// Returns a disconnected handle whose [`Self::is_locked`] is always `false`.
    #[cfg_attr(not(any(target_arch = "wasm32", target_os = "android")), allow(dead_code))]
    pub(crate) fn disconnected() -> Self {
        Self { state: Arc::new(HandleState::default()) }
    }

    /// True while this lock attempt has been confirmed [`SessionLockEvent::Locked`] by the
    /// compositor and has not yet ended or started unlocking.
    #[inline]
    pub fn is_locked(&self) -> bool {
        self.state.is_locked()
    }

    /// Requests unlocking the session for this lock handle.
    ///
    /// Has effect only while this lock is actively held (`Locked`); an old handle from a
    /// previous lock cycle cannot unlock a later lock, and calling unlock before
    /// [`SessionLockEvent::Locked`] is ignored.
    pub fn unlock(&self) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        hub().push_unlock(Some(Arc::clone(&self.state)));
    }
}

/// Whether the running display session supports Wayland `ext_session_lock_v1` screen locking.
///
/// Returns `true` on Linux/Unix Wayland once the event loop has connected to a compositor that
/// advertises `ext_session_lock_manager_v1`. Returns `false` on Windows, macOS, X11, Android,
/// `wasm32`, headless runs, and Wayland compositors without `ext_session_lock_manager_v1`.
#[inline]
pub fn session_lock_supported() -> bool {
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    {
        hub().is_supported()
    }
    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    {
        false
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) type OnSessionLockEvent = Box<dyn FnMut(SessionLockEvent) + Send + 'static>;

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) enum HubCommand {
    Lock {
        on_event: OnSessionLockEvent,
        handle: Arc<HandleState>,
    },
    Unlock {
        /// `Some` when requested via a specific `SessionLockHandle`; `None` for `AppHandle::unlock_session`.
        target: Option<Arc<HandleState>>,
    },
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct HubInner {
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    pending: VecDeque<HubCommand>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Hub {
    supported: AtomicBool,
    inner: Mutex<HubInner>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Hub {
    fn new() -> Self {
        Self {
            supported: AtomicBool::new(false),
            inner: Mutex::new(HubInner::default()),
        }
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn is_supported(&self) -> bool {
        self.supported.load(Ordering::Acquire)
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn set_supported(&self, supported: bool) {
        self.supported.store(supported, Ordering::Release);
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn connect(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        let should_wake = {
            let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.wake = Some(Arc::clone(&wake));
            !inner.pending.is_empty()
        };
        if should_wake {
            wake();
        }
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn disconnect(&self) {
        self.supported.store(false, Ordering::Release);
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.wake = None;
        inner.pending.clear();
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn push_lock(&self, on_event: OnSessionLockEvent) -> SessionLockHandle {
        let state = Arc::new(HandleState::default());
        let wake = {
            let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.pending.push_back(HubCommand::Lock { on_event, handle: Arc::clone(&state) });
            inner.wake.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
        SessionLockHandle::new(state)
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn push_unlock(&self, target: Option<Arc<HandleState>>) {
        let wake = {
            let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.pending.push_back(HubCommand::Unlock { target });
            inner.wake.clone()
        };
        if let Some(wake) = wake {
            wake();
        }
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(crate) fn drain(&self) -> Vec<HubCommand> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.pending.drain(..).collect()
    }
}

#[cfg(not(target_arch = "wasm32"))]
static HUB: OnceLock<Hub> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn hub() -> &'static Hub {
    HUB.get_or_init(Hub::new)
}

/// Lazily populates [`crate::app::shell_hooks`] on first use by `crate::app`.
#[cfg(any(
    feature = "desktop-shell",
    not(any(target_arch = "wasm32", target_os = "android")),
))]
pub(crate) fn ensure_app_shell_hooks() {
    crate::app::shell_hooks::register(crate::app::shell_hooks::AppShellHooks {
        #[cfg(feature = "desktop-shell")]
        observe_desktop_pointer: crate::desktop_pointer::observe_desktop_pointer_boxed,
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        session_lock_push_lock: |on_event| hub().push_lock(on_event),
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        session_lock_push_unlock: || hub().push_unlock(None),
    });
}

#[cfg(test)]
#[path = "session_lock_tests.rs"]
mod tests;
