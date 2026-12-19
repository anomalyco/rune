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

#[cfg(target_arch = "wasm32")]
mod lean_web {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, Weak};

    use crate::app::shell_hooks::{
        AppShellHooks, ErasedShellCore, MenuError, MenuGuard, NativeMenuGuardHost,
    };
    use crate::runtime::RuntimeCore;

    use super::lean_shortcuts;

    #[derive(Default)]
    struct LeanMenuTitle {
        title: Mutex<Option<String>>,
        generation: AtomicU64,
    }

    struct LeanMenuGuard {
        core: Weak<LeanMenuTitle>,
        synced_generation: u64,
    }

    impl NativeMenuGuardHost for LeanMenuGuard {
        #[inline]
        fn has_native_menubar(&self) -> bool {
            false
        }

        fn sync_app_menu_title(&mut self, runtime_core: &mut RuntimeCore) -> bool {
            let Some(core) = self.core.upgrade() else {
                return false;
            };
            let current = core.generation.load(Ordering::Acquire);
            if current == self.synced_generation {
                return false;
            }
            let title = {
                let guard = crate::sync::lock_unpoisoned(&core.title);
                self.synced_generation = core.generation.load(Ordering::Acquire);
                guard.clone()
            };
            let before = runtime_core.needs_commit();
            runtime_core.set_app_menu_title(title.as_deref());
            !before && runtime_core.needs_commit()
        }

        #[inline]
        fn fire(&self, _selector: &str) -> Result<(), MenuError> {
            Err(MenuError::Unsupported)
        }

        #[cfg(any(
            feature = "tooling",
            feature = "devtools",
            all(debug_assertions, feature = "json"),
            test,
            feature = "test-hooks",
        ))]
        #[inline]
        fn drain(&mut self) {}
    }

    fn new_menu_core() -> ErasedShellCore {
        Arc::new(LeanMenuTitle::default())
    }

    fn set_app_menu_title(core: &ErasedShellCore, title: Option<String>) -> bool {
        let Some(core) = core.downcast_ref::<LeanMenuTitle>() else {
            return false;
        };
        let next = rune_el::runtime_pods::native_menu::normalize_app_menu_title(title.as_deref())
            .map(str::to_owned);
        let mut slot = crate::sync::lock_unpoisoned(&core.title);
        if *slot == next {
            return false;
        }
        *slot = next;
        core.generation.fetch_add(1, Ordering::Release);
        true
    }

    fn sync_app_menu_title(core: &ErasedShellCore, runtime_core: &mut RuntimeCore) -> bool {
        let Some(core) = core.downcast_ref::<LeanMenuTitle>() else {
            return false;
        };
        if core.generation.load(Ordering::Acquire) == 0 && runtime_core.app_menu_title().is_none() {
            return false;
        }
        let title = crate::sync::lock_unpoisoned(&core.title).clone();
        let before = runtime_core.needs_commit();
        runtime_core.set_app_menu_title(title.as_deref());
        !before && runtime_core.needs_commit()
    }

    fn attach_menu(core: &ErasedShellCore, _headless: bool) -> MenuGuard {
        let weak = Arc::clone(core)
            .downcast::<LeanMenuTitle>()
            .map(|typed| Arc::downgrade(&typed))
            .unwrap_or_default();
        MenuGuard::from_host(Box::new(LeanMenuGuard { core: weak, synced_generation: 0 }))
    }

    pub(super) fn register() {
        crate::app::shell_hooks::register(AppShellHooks {
            #[cfg(feature = "desktop-shell")]
            observe_desktop_pointer: |_| {
                Err(crate::window::desktop_pointer_types::DesktopPointerError::Unsupported)
            },
            menu_new_core: new_menu_core,
            menu_set_app_menu_title: set_app_menu_title,
            menu_take_errors: |_| Vec::new(),
            menu_sync_app_menu_title: sync_app_menu_title,
            menu_attach: attach_menu,
            #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
            menu_push_playground: |_, _, _| {},
            shortcut_new_core: lean_shortcuts::new_core,
            shortcut_new_hub: lean_shortcuts::new_hub,
            shortcut_pending: lean_shortcuts::pending,
            shortcut_register: lean_shortcuts::register,
            shortcut_unregister: |_, _| Err(rune_el::shortcuts::ShortcutError::Unsupported),
            shortcut_allow_unmodified: lean_shortcuts::allow_unmodified,
            shortcut_owner: |_, _| None,
            shortcut_errors: lean_shortcuts::errors,
            shortcut_attach: lean_shortcuts::attach,
        });
    }
}

#[cfg(any(target_arch = "wasm32", test))]
mod lean_shortcuts {
    use std::any::Any;
    use std::borrow::Cow;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    #[cfg(any(test, feature = "test-hooks"))]
    use rune_el::shortcuts::ShortcutModifier;
    use rune_el::shortcuts::{Shortcut, ShortcutError, ShortcutId, ShortcutPhase, Trigger};

    use crate::app::shell_hooks::{
        ErasedShellCore, ErasedShortcutHandler, QueueStateUpdate, ShortcutsCore, ShortcutsCoreHost,
        ShortcutsGuard, ShortcutsGuardHost, ShortcutsReceiving,
    };
    use crate::runtime::Waker;

    #[derive(Default)]
    struct LeanShortcutsCore {
        errors: Mutex<Vec<ShortcutError>>,
        unmodified: AtomicBool,
    }

    impl ShortcutsCoreHost for LeanShortcutsCore {
        fn as_any(&self) -> &dyn Any {
            self
        }

        fn fire(&self, _shortcut: &Shortcut) -> Result<(), ShortcutError> {
            Err(ShortcutError::NotRunning)
        }

        fn fire_phase(
            &self,
            _shortcut: &Shortcut,
            _phase: ShortcutPhase,
        ) -> Result<(), ShortcutError> {
            Err(ShortcutError::NotRunning)
        }

        #[cfg(any(test, feature = "test-hooks"))]
        fn fire_double_press(
            &self,
            _modifier: ShortcutModifier,
            _phase: ShortcutPhase,
        ) -> Result<(), ShortcutError> {
            Err(ShortcutError::NotRunning)
        }

        fn named(&self, _title: Cow<'static, str>) {}
    }

    struct LeanShortcutsHub {
        core: Arc<ShortcutsCore>,
        pending: Mutex<Vec<Result<Trigger, ShortcutError>>>,
    }

    struct NoopShortcutsGuard;

    impl ShortcutsGuardHost for NoopShortcutsGuard {
        #[inline]
        fn drain(&self) {}

        #[inline]
        fn receiving(&self) -> ShortcutsReceiving {
            ShortcutsReceiving::none()
        }
    }

    fn validate_trigger(trigger: &Trigger, allow_unmodified: bool) -> Result<(), ShortcutError> {
        match trigger {
            Trigger::Chord(shortcut) => {
                if !allow_unmodified {
                    shortcut.require_modifier()?;
                }
                Ok(())
            }
            Trigger::DoublePress(double_press) => double_press.validate(),
        }
    }

    pub(super) fn new_core() -> Arc<ShortcutsCore> {
        Arc::new(ShortcutsCore::from_host(Box::new(
            LeanShortcutsCore::default(),
        )))
    }

    pub(super) fn new_hub(core: Arc<ShortcutsCore>) -> ErasedShellCore {
        Arc::new(LeanShortcutsHub {
            core,
            pending: Mutex::default(),
        })
    }

    pub(super) fn pending(
        hub: &ErasedShellCore,
        trigger: Result<Trigger, ShortcutError>,
        _named: Option<(String, String)>,
        _handler: ErasedShortcutHandler,
    ) {
        if let Some(hub) = hub.downcast_ref::<LeanShortcutsHub>() {
            crate::sync::lock_unpoisoned(&hub.pending).push(trigger);
        }
    }

    pub(super) fn allow_unmodified(core: &Arc<ShortcutsCore>) {
        if let Some(core) = core.as_any().downcast_ref::<LeanShortcutsCore>() {
            core.unmodified.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn register(
        hub: &ErasedShellCore,
        trigger: Trigger,
        _named: Option<(String, String)>,
        _handler: ErasedShortcutHandler,
    ) -> Result<ShortcutId, ShortcutError> {
        let unmodified = hub
            .downcast_ref::<LeanShortcutsHub>()
            .and_then(|hub| hub.core.as_any().downcast_ref::<LeanShortcutsCore>())
            .is_some_and(|core| core.unmodified.load(Ordering::Relaxed));
        validate_trigger(&trigger, unmodified)?;
        Err(ShortcutError::Unsupported)
    }

    pub(super) fn errors(core: &Arc<ShortcutsCore>) -> Vec<ShortcutError> {
        let Some(core) = core.as_any().downcast_ref::<LeanShortcutsCore>() else {
            return Vec::new();
        };
        std::mem::take(&mut *crate::sync::lock_unpoisoned(&core.errors))
    }

    pub(super) fn attach(
        hub: &ErasedShellCore,
        _queue_update: QueueStateUpdate,
        _wake: Waker,
        _headless: bool,
        _wayland: bool,
    ) -> ShortcutsGuard {
        if let Some(hub) = hub.downcast_ref::<LeanShortcutsHub>()
            && let Some(core) = hub.core.as_any().downcast_ref::<LeanShortcutsCore>()
        {
            let pending = std::mem::take(&mut *crate::sync::lock_unpoisoned(&hub.pending));
            if !pending.is_empty() {
                let unmodified = core.unmodified.load(Ordering::Relaxed);
                let mut accepted: Vec<Trigger> = Vec::new();
                let mut recorded = Vec::with_capacity(pending.len());
                for item in pending {
                    let error = match item.and_then(|trigger| {
                        validate_trigger(&trigger, unmodified).map(|()| trigger)
                    }) {
                        Err(error) => error,
                        Ok(trigger) => {
                            if accepted
                                .iter()
                                .any(|existing| existing.conflicts_with(&trigger))
                            {
                                ShortcutError::Conflict
                            } else {
                                accepted.push(trigger);
                                ShortcutError::Unsupported
                            }
                        }
                    };
                    eprintln!("rune: {error}");
                    recorded.push(error);
                }
                crate::sync::lock_unpoisoned(&core.errors).extend(recorded);
            }
        }
        ShortcutsGuard::from_host(Box::new(NoopShortcutsGuard))
    }
}

/// Lean `wasm32` bootstrap for [`crate::app::shell_hooks`] that preserves
/// `App::app_menu_title` / `AppHandle::set_app_menu_title` syncing (used by in-window fallback
/// menu bars) and startup shortcut error reporting while omitting the full native menu and
/// shortcut services when `headless` and `desktop-shell` are disabled.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn ensure_lean_web_app_shell_hooks() {
    lean_web::register();
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::Arc;
    use std::time::Duration;

    use rune_el::shortcuts::{
        DoublePress, Shortcut, ShortcutError, ShortcutModifier, ShortcutPhase, Trigger,
    };

    use crate::app::shell_hooks::ErasedShortcutHandler;

    use super::lean_shortcuts;

    fn noop_handler() -> ErasedShortcutHandler {
        ErasedShortcutHandler::Press(Arc::new(|_, _| {}))
    }

    #[test]
    fn lean_shortcuts_preserves_validates_and_drains_startup_errors() {
        let core = lean_shortcuts::new_core();
        core.named(Cow::Borrowed("LeanApp"));
        let hub = lean_shortcuts::new_hub(Arc::clone(&core));

        lean_shortcuts::pending(
            &hub,
            "not-a-valid-key".parse::<Shortcut>().map(Trigger::Chord),
            None,
            noop_handler(),
        );
        lean_shortcuts::pending(
            &hub,
            "space".parse::<Shortcut>().map(Trigger::Chord),
            None,
            noop_handler(),
        );
        lean_shortcuts::pending(
            &hub,
            Ok(Trigger::DoublePress(
                DoublePress::new(ShortcutModifier::Alt).within(Duration::ZERO),
            )),
            None,
            noop_handler(),
        );
        lean_shortcuts::pending(
            &hub,
            "ctrl+shift+k".parse::<Shortcut>().map(Trigger::Chord),
            None,
            noop_handler(),
        );
        lean_shortcuts::pending(
            &hub,
            "ctrl+shift+k".parse::<Shortcut>().map(Trigger::Chord),
            None,
            noop_handler(),
        );

        assert!(
            lean_shortcuts::errors(&core).is_empty(),
            "startup errors wait until attach, matching the full hub",
        );

        let guard = lean_shortcuts::attach(&hub, Arc::new(|_| {}), Arc::new(|| {}), false, false);
        guard.drain();
        drop(guard.receiving());

        let reported = lean_shortcuts::errors(&core);
        assert_eq!(reported.len(), 5, "unexpected errors: {reported:?}");
        assert!(matches!(reported[0], ShortcutError::InvalidAccelerator(_)));
        assert!(matches!(reported[1], ShortcutError::InvalidAccelerator(_)));
        assert!(matches!(reported[2], ShortcutError::InvalidAccelerator(_)));
        assert_eq!(reported[3], ShortcutError::Unsupported);
        assert_eq!(reported[4], ShortcutError::Conflict);
        assert!(
            lean_shortcuts::errors(&core).is_empty(),
            "errors must drain on take",
        );

        let chord: Shortcut = "ctrl+shift+k".parse().unwrap();
        assert_eq!(core.fire(&chord), Err(ShortcutError::NotRunning));
        assert_eq!(
            core.fire_phase(&chord, ShortcutPhase::Pressed),
            Err(ShortcutError::NotRunning),
        );
        assert_eq!(
            core.fire_double_press(ShortcutModifier::Alt, ShortcutPhase::Pressed),
            Err(ShortcutError::NotRunning),
        );
        let bare: Shortcut = "space".parse().unwrap();
        assert!(matches!(
            lean_shortcuts::register(&hub, Trigger::Chord(bare.clone()), None, noop_handler()),
            Err(ShortcutError::InvalidAccelerator(_)),
        ));
        assert_eq!(
            lean_shortcuts::register(&hub, Trigger::Chord(chord), None, noop_handler()),
            Err(ShortcutError::Unsupported),
        );

        let core_unmod = lean_shortcuts::new_core();
        let hub_unmod = lean_shortcuts::new_hub(Arc::clone(&core_unmod));
        lean_shortcuts::pending(&hub_unmod, Ok(Trigger::Chord(bare.clone())), None, noop_handler());
        lean_shortcuts::allow_unmodified(&core_unmod);
        let _guard =
            lean_shortcuts::attach(&hub_unmod, Arc::new(|_| {}), Arc::new(|| {}), false, false);
        assert_eq!(
            lean_shortcuts::errors(&core_unmod),
            vec![ShortcutError::Unsupported],
        );
        assert_eq!(
            lean_shortcuts::register(&hub_unmod, Trigger::Chord(bare), None, noop_handler()),
            Err(ShortcutError::Unsupported),
        );
    }
}
