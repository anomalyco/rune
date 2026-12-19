//! Standalone runtime wrapper keeping [`RuntimeCore`] inside a [`CoreSlot`] so generic hosts share
//! one non-generic `RuntimeCore` destructor without changing [`Runtime<S>`]'s public flat fields.

#![forbid(unsafe_code)]

use std::rc::Rc;

use super::StateSlot;
use crate::runtime::api::config::configure_parts;
use crate::runtime::api::{RuntimeConfig, TurnScope};
use crate::runtime::shared_state::{
    CoreSlot, catch_unwind_erased, report_caught_update_panic, update_app_unscoped_dyn,
};
use crate::runtime::{
    AppRefMut, Cx, El, KeyEvent, Runtime, RuntimeCore, RuntimeHooks, Tx, Waker,
};

/// Standalone owned runtime whose [`RuntimeCore`] lives in a [`CoreSlot`] and whose state `S` lives
/// in a reusable heap-backed slot.
///
/// Dropping a `SplitRuntime<S>` drops fields in declaration order (`core`, `state`, `hooks`),
/// matching [`Runtime<S>`]. `CoreSlot::drop` forwards teardown to a single
/// `#[cold] #[inline(never)]` non-generic helper so generic adapters (such as web host/overlay/
/// window wrappers) do not duplicate `RuntimeCore`'s drop glue per state type `S` or per codegen
/// unit, while keeping `size_of::<SplitRuntime<S>>()` independent of `S` and leaving
/// [`Runtime<S>`]'s flat public field layout unchanged.
#[doc(hidden)] pub struct SplitRuntime<S: 'static> {
    core: CoreSlot,
    state: StateSlot<S>,
    #[doc(hidden)] pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    hooks: Option<RuntimeHooks<S>>,
}

impl<S: 'static> SplitRuntime<S> {
    /// Wraps an already-constructed [`RuntimeCore`], state, and view function without building an
    /// intermediate [`Runtime<S>`].
    #[doc(hidden)] pub fn new(
        core: RuntimeCore,
        state: S,
        view: fn(&S, &mut Cx<S>) -> El,
    ) -> Self {
        Self {
            core: CoreSlot::new(core),
            state: StateSlot::new(state),
            poll: None,
            on_key: None,
            hooks: Some(RuntimeHooks::new(view)),
        }
    }

    /// Splits a [`Runtime<S>`] into its [`CoreSlot`] and `S`-dependent tail fields.
    #[doc(hidden)] pub fn from_runtime(rt: Runtime<S>) -> Self {
        let (core, state, poll, on_key, hooks) = rt.into_parts();
        Self {
            core: CoreSlot::new(core),
            state: StateSlot::new(state),
            poll,
            on_key,
            hooks: Some(hooks),
        }
    }

    /// Splits a heap-allocated [`Runtime<S>`] into its [`CoreSlot`] and heap-backed tail without
    /// placing `S`, `RuntimeCore`, or `Runtime<S>` on `S`-generic stack frames.
    #[doc(hidden)] pub fn from_boxed_runtime(rt: Box<Runtime<S>>) -> Self {
        let (core, state, poll, on_key, hooks) = rt.into_boxed_parts();
        Self {
            core: CoreSlot::from_boxed(core),
            state: StateSlot::from_boxed(state),
            poll,
            on_key,
            hooks: Some(hooks),
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn core(&self) -> &RuntimeCore {
        &self.core
    }

    #[inline(always)]
    #[doc(hidden)] pub fn core_mut(&mut self) -> &mut RuntimeCore {
        &mut self.core
    }

    #[doc(hidden)] pub fn configure(&mut self, config: RuntimeConfig<S>) {
        let hooks = self.hooks.as_mut().expect("split runtime hooks are lent");
        configure_parts(&mut self.core, hooks, config);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_live_waker(&mut self, waker: Waker) {
        self.core.set_live_waker(waker);
    }

    #[inline]
    #[doc(hidden)] pub fn set_live_visible(&mut self, visible: bool) {
        self.with_scoped_driver(|core, app| core.set_live_visible(app, visible));
    }

    #[inline(always)]
    #[doc(hidden)] pub fn in_turn_scope_state<R>(&mut self, f: impl FnOnce(&mut S) -> R) -> R {
        self.in_turn_scope(|rt| f(rt.state.as_mut().expect("split runtime state is lent")))
    }

    #[inline(always)]
    #[doc(hidden)] pub fn with_scoped_driver<R>(
        &mut self,
        f: impl FnOnce(&mut RuntimeCore, &mut AppRefMut<'_, S>) -> R,
    ) -> R {
        self.in_turn_scope(|rt| {
            let (core, mut app) = rt.split_mut();
            f(core, &mut app)
        })
    }

    #[inline(always)]
    #[doc(hidden)] pub fn update(&mut self, f: impl FnOnce(&mut S, &mut Tx)) {
        self.update_if(|s, tx| {
            f(s, tx);
            true
        });
    }

    #[inline]
    #[doc(hidden)] pub fn update_if(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> bool {
        let mut f = Some(f);
        self.update_if_dyn(&mut |s, tx| f.take().unwrap()(s, tx))
    }

    /// Temporarily reassembles a [`Runtime<S>`] for APIs that take `&mut Runtime<S>` or
    /// `&Runtime<S>` (custom compositors and `App::on_frame_drawn`), restoring all parts even if
    /// `f` unwinds.
    #[inline]
    #[doc(hidden)] pub fn with_runtime_temporarily<R>(
        &mut self,
        f: impl FnOnce(&mut Runtime<S>) -> R,
    ) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.with_runtime_temporarily_dyn(&mut |rt| {
            out = Some(f.take().unwrap()(rt));
        });
        out.unwrap()
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn with_runtime_temporarily_dyn(
        &mut self,
        f: &mut dyn FnMut(&mut Runtime<S>),
    ) {
        struct Guard<'a, S: 'static> {
            slot: &'a mut SplitRuntime<S>,
            rt: Option<Runtime<S>>,
        }
        impl<S: 'static> Drop for Guard<'_, S> {
            fn drop(&mut self) {
                if let Some(rt) = self.rt.take() {
                    let (core, state, poll, on_key, hooks) = rt.into_parts();
                    self.slot.core.put(core);
                    self.slot.state.put(state);
                    self.slot.poll = poll;
                    self.slot.on_key = on_key;
                    self.slot.hooks = Some(hooks);
                }
            }
        }
        assert!(
            self.core.is_some() && self.state.is_some() && self.hooks.is_some(),
            "split runtime is already lent",
        );
        let core = self.core.take();
        let state = self.state.take();
        let hooks = self.hooks.take().expect("split runtime hooks are already lent");
        let rt = Runtime::from_parts(core, state, self.poll, self.on_key, hooks);
        let mut guard = Guard { slot: self, rt: Some(rt) };
        guard.rt.as_mut().expect("temporary runtime present").in_turn_scope(f);
    }

    #[inline(always)]
    fn split_mut(&mut self) -> (&mut RuntimeCore, AppRefMut<'_, S>) {
        let core = &mut *self.core;
        let state = self.state.as_mut().expect("split runtime state is lent");
        let hooks = self.hooks.as_mut().expect("split runtime hooks are lent");
        let app = AppRefMut {
            state,
            poll: self.poll,
            on_key: self.on_key,
            hooks,
            state_mutated: None,
        };
        (core, app)
    }

    #[inline(always)]
    fn in_turn_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.hooks.as_ref().is_none_or(|h| h.turn_scope.is_none() || h.turn_scope_open) {
            return f(self);
        }
        let mut f = Some(f);
        let mut out = None;
        self.in_turn_scope_cold_dyn(&mut |rt| {
            out = Some(f.take().unwrap()(rt));
        });
        out.unwrap()
    }

    #[cold]
    #[inline(never)]
    fn in_turn_scope_cold_dyn(&mut self, f: &mut dyn FnMut(&mut Self)) {
        let Some(scope) = self.hooks.as_ref().and_then(|h| h.turn_scope) else {
            f(self);
            return;
        };
        let key = self.core.window_key_rc();
        self.run_turn_scope_hook(scope, key.as_deref(), true);
        struct Guard<'a, S: 'static> {
            rt: &'a mut SplitRuntime<S>,
            scope: TurnScope<S>,
            key: Option<Rc<str>>,
        }
        impl<S: 'static> Drop for Guard<'_, S> {
            fn drop(&mut self) {
                if let Some(h) = self.rt.hooks.as_mut() {
                    h.turn_scope_open = false;
                }
                self.rt.run_turn_scope_hook(self.scope, self.key.as_deref(), false);
            }
        }
        if let Some(h) = self.hooks.as_mut() {
            h.turn_scope_open = true;
        }
        let guard = Guard { rt: self, scope, key };
        f(guard.rt);
    }

    #[inline(never)]
    fn run_turn_scope_hook(&mut self, scope: TurnScope<S>, key: Option<&str>, enter: bool) {
        let invoke = |state: &mut S| {
            if enter {
                scope.enter(state, key);
            } else {
                scope.leave(state, key);
            }
        };
        if self.core.panic_recovery_enabled() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                self.core.panic_location_capture_enabled(),
            );
            let mut payload = catch_unwind_erased(&mut || {
                invoke(self.state.as_mut().expect("split runtime state is lent"));
            });
            if payload.is_some() {
                let (core, mut app) = self.split_mut();
                report_caught_update_panic(core, &mut app, &mut payload);
            }
        } else {
            invoke(self.state.as_mut().expect("split runtime state is lent"));
        }
    }

    #[inline(never)]
    fn update_if_dyn(&mut self, f: &mut dyn FnMut(&mut S, &mut Tx) -> bool) -> bool {
        self.in_turn_scope(|rt| {
            let (core, mut app) = rt.split_mut();
            update_app_unscoped_dyn(core, &mut app, f, false).0
        })
    }
}