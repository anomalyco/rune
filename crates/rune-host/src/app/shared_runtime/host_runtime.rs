//! [`HostRuntime`]: a host window's runtime, either owned outright or sharing `S` with its
//! peer windows through a [`SharedRuntime`].

#[cfg(not(target_arch = "wasm32"))]
use std::num::NonZeroU64;
use std::rc::Rc;

use super::SharedWindowDefaults;
use crate::runtime::shared_state::{SharedRuntime, SharedState};
use crate::runtime::{AppDriver, Runtime, RuntimeCore, Waker};
use crate::{SharedWindowSpec, Tx};

#[cfg(debug_assertions)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[cold]
#[inline(never)]
fn log_shared_window_type_mismatch(expected: &'static str) {
    eprintln!("rune: Tx::open_shared_window state type mismatch (expected {expected})");
}

/// Host-side runtime storage: either an owned, boxed [`Runtime<S>`] or a
/// [`SharedRuntime<S>`] borrowing a shared [`SharedState<S>`].
// `Owned` is boxed so the launch moves a pointer, not a runtime holding the app's state;
// `Shared` holds no state, so its size doesn't depend on the app.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::large_enum_variant)]
#[doc(hidden)] pub enum HostRuntime<S: 'static> {
    /// Boxed, so hosts move it as a pointer (`tooling::runtime_for_configured`).
    Owned(Box<Runtime<S>>),
    Shared(SharedRuntime<S>),
    #[doc(hidden)]
    Transitioning,
}

impl<S: 'static> From<Runtime<S>> for HostRuntime<S> {
    #[inline]
    fn from(rt: Runtime<S>) -> Self {
        Self::Owned(Box::new(rt))
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl<S: 'static> HostRuntime<S> {
    /// Installs `rt.state` into a late-bound `shared` slot (created by [`App::shared_window`])
    /// and returns a [`HostRuntime::Shared`] subscribed with `waker`.
    // The host's boxed runtime (`HostRuntime::Owned`), passed on as a pointer.
    #[allow(clippy::boxed_local)]
    #[inline(never)]
    #[doc(hidden)] pub fn from_owned_with_shared(
        rt: Box<Runtime<S>>,
        shared: Rc<SharedState<S>>,
        waker: Waker,
        defaults: SharedWindowDefaults,
    ) -> Self {
        let (core, state, poll, on_key, hooks) = rt.into_parts();
        shared.install(state);
        shared.set_defaults_any(Box::new(defaults));
        shared.set_turn_scope(hooks.turn_scope);
        let peer = shared.subscribe(waker);
        Self::Shared(SharedRuntime::new(core, shared, peer, poll, on_key, hooks))
    }

    /// Promotes an owned runtime to shared on demand and returns its [`SharedState<S>`].
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn promote_to_shared(
        &mut self,
        waker: Waker,
        defaults: Option<&SharedWindowDefaults>,
    ) -> Rc<SharedState<S>> {
        match self {
            Self::Shared(s) => Rc::clone(&s.shared),
            Self::Owned(_) => {
                let Self::Owned(rt) = std::mem::replace(self, Self::Transitioning) else {
                    unreachable!()
                };
                let (core, state, poll, on_key, hooks) = rt.into_parts();
                let shared = SharedState::new(state);
                if let Some(d) = defaults {
                    shared.set_defaults_any(Box::new(d.clone()));
                }
                shared.set_turn_scope(hooks.turn_scope);
                let peer = shared.subscribe(waker);
                *self = Self::Shared(SharedRuntime::new(core, Rc::clone(&shared), peer, poll, on_key, hooks));
                shared
            }
            Self::Transitioning => unreachable!("HostRuntime::Transitioning is transient"),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn take_turn_scope(&mut self) -> Option<crate::app::TurnScope<S>> {
        match self {
            Self::Owned(rt) => rt.hooks.turn_scope.take(),
            Self::Shared(rt) => rt.take_turn_scope(),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn set_shared_turn_scope(&mut self, scope: crate::app::TurnScope<S>) {
        if let Self::Shared(rt) = self {
            rt.shared.set_turn_scope(Some(scope));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn core(&self) -> &RuntimeCore {
        match self {
            Self::Owned(rt) => rt.core(),
            Self::Shared(rt) => rt.core(),
            Self::Transitioning => unreachable!(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn core_mut(&mut self) -> &mut RuntimeCore {
        match self {
            Self::Owned(rt) => rt.core_mut(),
            Self::Shared(rt) => rt.core_mut(),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn has_on_back_gesture(&self) -> bool {
        match self {
            Self::Owned(rt) => rt.hooks.on_back_gesture.is_some(),
            Self::Shared(rt) => rt.has_on_back_gesture(),
            Self::Transitioning => false,
        }
    }

    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn device_signal_mask(&self) -> i32 {
        let (shake, shot) = match self {
            Self::Owned(rt) => (rt.hooks.on_shake.is_some(), rt.hooks.on_screenshot.is_some()),
            Self::Shared(rt) => (rt.has_on_shake(), rt.has_on_screenshot()),
            Self::Transitioning => (false, false),
        };
        i32::from(shake) | (i32::from(shot) << 1)
    }

    #[inline]
    #[doc(hidden)] pub fn is_shared_stale(&self) -> bool {
        match self {
            Self::Owned(_) => false,
            Self::Shared(rt) => rt.is_shared_stale(),
            Self::Transitioning => unreachable!(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn sync_shared_revision(&mut self) -> bool {
        match self {
            Self::Owned(_) => false,
            Self::Shared(rt) => rt.sync_shared_revision(),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn update_peer_waker(&mut self, waker: Waker) {
        if let Self::Shared(rt) = self {
            rt.shared.update_peer_waker(rt.peer.id(), waker);
        }
    }

    #[inline(never)]
    #[doc(hidden)] pub fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        match self {
            Self::Owned(rt) => rt.with_scoped_driver(|core, driver| f(core, driver)),
            Self::Shared(rt) => rt.with_driver(f),
            Self::Transitioning => unreachable!(),
        }
    }

    /// Dismisses any open popups on this window's attached `PopupHost` before `on_close` runs.
    #[inline]
    #[doc(hidden)] pub fn close_shared_popups(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.core().has_shared_popup_focus() {
            self.with_driver(&mut |core, app| core.close_shared_popups(app));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn update(&mut self, f: impl FnOnce(&mut S, &mut Tx)) {
        let mut f = Some(f);
        let _ = self.update_if_dyn(&mut |s, tx| {
            f.take().unwrap()(s, tx);
            true
        });
    }

    #[inline]
    #[doc(hidden)] pub fn update_if(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> bool {
        let mut f = Some(f);
        self.update_if_dyn(&mut |s, tx| f.take().unwrap()(s, tx))
    }

    #[inline(never)]
    fn update_if_dyn(&mut self, f: &mut dyn FnMut(&mut S, &mut Tx) -> bool) -> bool {
        match self {
            Self::Owned(rt) => rt.update_if(f),
            Self::Shared(rt) => rt.update_inner_dyn(f, false).0,
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn update_if_ordered(
        &mut self,
        f: impl FnOnce(&mut S, &mut Tx) -> bool,
    ) -> (bool, Option<NonZeroU64>) {
        let mut f = Some(f);
        self.update_if_ordered_dyn(&mut |s, tx| f.take().unwrap()(s, tx))
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn update_if_ordered_dyn(
        &mut self,
        f: &mut dyn FnMut(&mut S, &mut Tx) -> bool,
    ) -> (bool, Option<NonZeroU64>) {
        match self {
            Self::Owned(rt) => rt.update_if_ordered(f),
            Self::Shared(rt) => rt.update_inner_dyn(f, true),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", all(debug_assertions, not(target_os = "android")))))]
    #[inline]
    #[doc(hidden)] pub fn with_state_ref<R>(&self, f: impl FnOnce(&S) -> R) -> R {
        match self {
            Self::Owned(rt) => f(&rt.state),
            Self::Shared(rt) => {
                let state = rt.shared.borrow();
                f(&*state)
            }
            Self::Transitioning => unreachable!(),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn with_scoped_state_ref<R>(&mut self, f: impl FnOnce(&S) -> R) -> R {
        match self {
            Self::Owned(rt) => rt.in_turn_scope(|rt| f(&rt.state)),
            Self::Shared(rt) => rt.in_turn_scope(|rt| f(&*rt.shared.borrow())),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn with_state_mut<R>(&mut self, f: impl FnOnce(&mut S) -> R) -> R {
        match self {
            Self::Owned(rt) => f(&mut rt.state),
            Self::Shared(rt) => {
                let mut state = rt.shared.borrow_mut();
                f(&mut *state)
            }
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn text_idle_owed(&self) -> bool {
        Tx::prepare_owed::<S>()
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    #[doc(hidden)] pub fn text_idle_turn(&mut self) -> bool {
        if Tx::prepare_owed::<S>() {
            self.with_runtime_mut(Runtime::text_idle_turn)
        } else {
            false
        }
    }

    #[inline]
    #[doc(hidden)] pub fn with_runtime_mut<R>(&mut self, f: impl FnOnce(&mut Runtime<S>) -> R) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.with_runtime_mut_dyn(&mut |rt| {
            out = Some(f.take().unwrap()(rt));
        });
        out.unwrap()
    }

    #[inline(never)]
    fn with_runtime_mut_dyn(&mut self, f: &mut dyn FnMut(&mut Runtime<S>)) {
        match self {
            Self::Owned(rt) => rt.in_turn_scope(f),
            Self::Shared(rt) => rt.with_runtime_temporarily_dyn(f),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    #[doc(hidden)] pub fn inspect_runtime(&mut self, f: crate::app::requests::Inspect<S>) -> bool {
        let changed = self.with_runtime_mut(|rt| crate::app::requests::run_inspect(rt, f));
        if changed && let Self::Shared(rt) = self {
            rt.note_mutated(true);
        }
        changed
    }

    /// Drains any pending shared window opens queued through [`Tx::open_shared_window`] or
    /// [`AppHandle::open_shared_window`], promoting this host to shared state if needed.
    #[inline]
    #[doc(hidden)] pub fn take_pending_shared_windows(
        &mut self,
        waker: Waker,
        defaults: Option<&SharedWindowDefaults>,
        from_handle: Vec<(SharedWindowSpec<S>, crate::WindowHandle)>,
    ) -> Vec<crate::AnyWindowSpec> {
        if self.core().host.pending_shared_windows.is_empty() && from_handle.is_empty() {
            return Vec::new();
        }
        self.take_pending_shared_windows_cold(waker, defaults, from_handle)
    }

    #[cold]
    #[inline(never)]
    fn take_pending_shared_windows_cold(
        &mut self,
        waker: Waker,
        defaults: Option<&SharedWindowDefaults>,
        from_handle: Vec<(SharedWindowSpec<S>, crate::WindowHandle)>,
    ) -> Vec<crate::AnyWindowSpec> {
        let from_tx = std::mem::take(&mut self.core_mut().host.pending_shared_windows);
        let mut specs: Vec<(SharedWindowSpec<S>, crate::WindowHandle)> = from_handle;
        for req in from_tx {
            let Some((boxed, handle)) = crate::window::spec::take_shared_window_request(&req) else { continue };
            match boxed.downcast::<SharedWindowSpec<S>>() {
                Ok(spec) => specs.push((*spec, handle)),
                Err(_) => {
                    handle.mark_closed(Some(format!(
                        "Tx::open_shared_window state type mismatch (expected {})",
                        std::any::type_name::<S>()
                    )));
                    #[cfg(debug_assertions)]
                    log_shared_window_type_mismatch(std::any::type_name::<S>());
                }
            }
        }
        if specs.is_empty() {
            return Vec::new();
        }
        let shared = self.promote_to_shared(waker, defaults);
        specs
            .into_iter()
            .map(|(spec, handle)| crate::AnyWindowSpec::shared_secondary(spec, Rc::clone(&shared), handle))
            .collect()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn as_owned(&self) -> &Runtime<S> {
        match self {
            Self::Owned(rt) => rt,
            Self::Shared(_) => panic!("expected owned Runtime<S>, found SharedRuntime<S>"),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn as_owned_mut(&mut self) -> &mut Runtime<S> {
        match self {
            Self::Owned(rt) => rt,
            Self::Shared(_) => panic!("expected owned Runtime<S>, found SharedRuntime<S>"),
            Self::Transitioning => unreachable!(),
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl<S: 'static> std::ops::Deref for HostRuntime<S> {
    type Target = Runtime<S>;
    fn deref(&self) -> &Runtime<S> {
        self.as_owned()
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl<S: 'static> std::ops::DerefMut for HostRuntime<S> {
    fn deref_mut(&mut self) -> &mut Runtime<S> {
        self.as_owned_mut()
    }
}