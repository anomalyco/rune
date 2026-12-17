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
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, OnceLock};

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use crate::app::shell_hooks::HandleState;
pub use crate::app::shell_hooks::{SessionLockEvent, SessionLockHandle};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use crate::window::shell_hooks::{HubCommand, OnSessionLockEvent};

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
#[doc(hidden)] pub type OnSessionLockEvent = Box<dyn FnMut(SessionLockEvent) + Send + 'static>;

#[cfg(any(target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub enum HubCommand {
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
#[doc(hidden)] pub struct HubInner {
    #[doc(hidden)] pub wake: Option<Arc<dyn Fn() + Send + Sync>>,
    #[doc(hidden)] pub pending: VecDeque<HubCommand>,
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct Hub {
    #[doc(hidden)] pub supported: AtomicBool,
    #[doc(hidden)] pub inner: Mutex<HubInner>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Hub {
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            supported: AtomicBool::new(false),
            inner: Mutex::new(HubInner::default()),
        }
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    #[doc(hidden)] pub fn is_supported(&self) -> bool {
        self.supported.load(Ordering::Acquire)
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    #[doc(hidden)] pub fn set_supported(&self, supported: bool) {
        self.supported.store(supported, Ordering::Release);
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    #[doc(hidden)] pub fn connect(&self, wake: Arc<dyn Fn() + Send + Sync>) {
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
    #[doc(hidden)] pub fn disconnect(&self) {
        self.supported.store(false, Ordering::Release);
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.wake = None;
        inner.pending.clear();
    }

    #[cfg_attr(target_os = "android", allow(dead_code))]
    #[doc(hidden)] pub fn push_lock(&self, on_event: OnSessionLockEvent) -> SessionLockHandle {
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
    #[doc(hidden)] pub fn push_unlock(&self, target: Option<Arc<HandleState>>) {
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
    #[doc(hidden)] pub fn drain(&self) -> Vec<HubCommand> {
        let mut inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.pending.drain(..).collect()
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub static HUB: OnceLock<Hub> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn hub() -> &'static Hub {
    HUB.get_or_init(Hub::new)
}

/// Lazily populates [`crate::app::shell_hooks`] on first use by `crate::app`.
#[doc(hidden)] pub fn ensure_app_shell_hooks() {
    crate::app::shell_hooks::register(crate::app::shell_hooks::AppShellHooks {
        #[cfg(feature = "desktop-shell")]
        observe_desktop_pointer: crate::desktop_pointer::observe_desktop_pointer_boxed,
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        session_lock_push_lock: |on_event| hub().push_lock(on_event),
        #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
        session_lock_push_unlock: |target| hub().push_unlock(target),
        menu_new_core: crate::native_menu::core_new,
        menu_set_app_menu_title: crate::native_menu::core_set_app_menu_title,
        menu_take_errors: crate::native_menu::core_take_errors,
        menu_sync_app_menu_title: crate::native_menu::core_sync_app_menu_title,
        menu_attach: crate::native_menu::attach_erased,
        #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
        menu_push_playground: crate::native_menu::core_push_playground,
        shortcut_new_core: crate::shortcuts::core_new,
        shortcut_new_hub: crate::shortcuts::hub_new,
        shortcut_pending: crate::shortcuts::hub_pending,
        shortcut_register: crate::shortcuts::hub_register,
        shortcut_unregister: crate::shortcuts::hub_unregister,
        shortcut_allow_unmodified: crate::shortcuts::core_allow_unmodified,
        shortcut_owner: crate::shortcuts::core_owner,
        shortcut_errors: crate::shortcuts::core_errors,
        shortcut_attach: crate::shortcuts::guard_attach,
    });
}
