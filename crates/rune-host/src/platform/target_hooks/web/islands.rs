//! Pure-Rust multi-canvas island coordination: shared-state cell (`SharedStateCell<S>`),
//! per-island runtime (`SharedIslandRuntime<S>`), and mounted canvas registry (`IslandRegistry`).
//!
//! Lives in `platform/web_math` so it compiles on both `wasm32` and native `cargo test`.

use std::rc::Rc;
use std::sync::Arc;

use crate::app::{IslandHandle, RedrawKey, Shared, WebIsland};
use crate::edit::KeyEvent;
use crate::el::Tx;
use crate::runtime::shared_state::{CoreSlot, report_caught_update_panic};
use crate::runtime::{AppDriver, AppRefMut, Runtime, RuntimeCore, RuntimeHooks, ViewDriver};
use crate::{Env, Waker};

mod erased;
mod registry;
mod shared_window;
mod state;

#[doc(hidden)] pub use registry::*;
#[allow(unused_imports)]
pub(crate) use shared_window::downcast_shared_window_requests;
#[doc(hidden)] pub use shared_window::{shared_window_initial_position, shared_window_initial_size};
#[doc(hidden)] pub use state::*;

/// Error reported when a web app configures shared-state islands alongside an incompatible mode.
#[doc(hidden)] pub const SHARED_ISLANDS_UNSUPPORTED_ERR: &str =
    "web shared-state islands do not support custom compositors or playground";

/// Inherited font and mirror defaults copied from a primary web app to its shared-state islands.
#[derive(Clone)]
#[doc(hidden)] pub struct SharedIslandDefaults {
    #[doc(hidden)] pub fonts: &'static [&'static [u8]],
    #[doc(hidden)] pub families: (&'static str, &'static str),
    #[doc(hidden)] pub srgb_blend: bool,
    #[doc(hidden)] pub test_id_attribute: Option<String>,
    #[doc(hidden)] pub web_automation: bool,
    #[doc(hidden)] pub keep_awake: bool,
    #[doc(hidden)] pub inhibit_shortcuts: bool,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))] #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub web_idle_surface_reconfigure: Option<std::time::Duration>,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))] #[doc(hidden)] pub whole_frames: bool,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
}

struct IslandUpdate<'a, 'b, 'c, S: 'static> {
    app: AppRefMut<'a, S>,
    invoke: &'b mut (dyn FnMut(&mut S, &mut Tx) -> bool + 'c),
    redraw_key: Option<&'a (dyn Fn(&S) -> u64 + Send + 'static)>,
    last_redraw_key: Option<u64>,
}

impl<S: 'static> erased::IslandUpdateHost for IslandUpdate<'_, '_, '_, S> {
    fn view_driver(&self) -> &dyn ViewDriver {
        &self.app
    }

    fn app_driver_mut(&mut self) -> &mut dyn AppDriver {
        &mut self.app
    }

    fn invoke(&mut self, tx: &mut Tx) -> bool {
        (self.invoke)(self.app.state, tx)
    }

    fn redraw_key_unchanged(&self) -> Option<bool> {
        let key_fn = self.redraw_key?;
        Some(self.last_redraw_key.is_some_and(|prev| key_fn(self.app.state) == prev))
    }
}

/// One web island's retained `RuntimeCore` coupled to a shared `Rc<SharedStateCell<S>>`.
#[doc(hidden)] pub struct SharedIslandRuntime<S: 'static> {
    core: CoreSlot,
    #[doc(hidden)] pub state: Rc<SharedStateCell<S>>,
    seen_version: u64,
    poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    on_quit_request: Option<crate::app::QuitRequestHook<S>>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
    on_close: Option<fn(&mut S, &mut Tx)>,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))] on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))] on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    hooks: Option<RuntimeHooks<S>>,
    shared: Option<Arc<Shared<S>>>,
    is_primary: bool,
    defaults: SharedIslandDefaults,
    redraw_key: Option<RedrawKey<S>>,
    last_redraw_key: Option<u64>,
    #[cfg(debug_assertions)]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    dev_state: Option<crate::app::DevState<S>>,
}

impl<S: 'static> SharedIslandRuntime<S> {
    /// Converts a started primary `Runtime<S>` into a shared-state island host so sibling
    /// `WebIsland<S>` canvases can share the same `S`.
    #[doc(hidden)] pub fn from_primary(
        rt: Runtime<S>,
        shared: Arc<Shared<S>>,
        defaults: SharedIslandDefaults,
        #[cfg(debug_assertions)] dev_state: Option<crate::app::DevState<S>>,
    ) -> Self {
        let (mut core, state, poll, on_key, hooks) = rt.into_parts();
        core.enable_view_reads();
        let state = Rc::new(SharedStateCell::new(state));
        state.set_turn_scope(hooks.turn_scope);
        state.set_panic_policy(
            core.panic_recovery_enabled(),
            core.panic_location_capture_enabled(),
            hooks.panic_fallback.clone(),
            hooks.on_panic.clone(),
        );
        let seen_version = state.version();
        Self {
            core: CoreSlot::new(core),
            state,
            seen_version,
            poll,
            on_key,
            on_quit_request: None,
            on_quit: None,
            on_close: None,
            on_rest: None,
            on_active_trim: None,
            hooks: Some(hooks),
            shared: Some(shared),
            is_primary: true,
            defaults,
            redraw_key: None,
            last_redraw_key: None,
            #[cfg(debug_assertions)]
            dev_state,
        }
    }

    /// Returns the shared state handle and inherited defaults needed to build a sibling island
    /// later without borrowing `self`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn sibling_blueprint(&self) -> (Rc<SharedStateCell<S>>, SharedIslandDefaults) {
        (Rc::clone(&self.state), self.defaults.clone())
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn shared_handle(&self) -> Option<Arc<Shared<S>>> {
        self.shared.clone()
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn with_shared(mut self, shared: Option<Arc<Shared<S>>>) -> Self {
        self.shared = shared;
        self
    }

    /// Builds a sibling island runtime from a shared state handle and defaults.
    #[doc(hidden)] pub fn new_sibling(
        state: Rc<SharedStateCell<S>>,
        defaults: SharedIslandDefaults,
        island: &WebIsland<S>,
        viewport: (f32, f32),
        env: Env,
        live_wake: Waker,
    ) -> Self {
        let core = erased::init_sibling_core(
            &defaults,
            erased::SiblingCoreOpts {
                canvas_id: &island.canvas_id,
                pointer_hook: island.window_pointer_hook(),
                transparent: island.transparent,
                preserve_host_focus: island.preserve_host_focus,
                fit_content_height: island.fit_content_height,
                recover_panics: state.recover_panics.get(),
                capture_panic_location: state.capture_panic_location.get(),
            },
            viewport,
            env,
            live_wake,
        );
        let mut hooks = RuntimeHooks::new(island.view);
        hooks.on_focus = island.on_focus;
        hooks.on_focus_exit = island.on_focus_exit;
        hooks.turn_scope = state.turn_scope();
        hooks.panic_fallback = state.panic_fallback.borrow().clone();
        hooks.on_panic = state.on_panic.borrow().clone();
        let seen_version = state.version();
        Self {
            core,
            state,
            seen_version,
            poll: None,
            on_key: island.on_key,
            on_quit_request: None,
            on_quit: None,
            on_close: None,
            on_rest: None,
            on_active_trim: None,
            hooks: Some(hooks),
            shared: None,
            is_primary: false,
            defaults,
            redraw_key: None,
            last_redraw_key: None,
            #[cfg(debug_assertions)]
            dev_state: None,
        }
    }

    /// Builds a sibling island runtime and its [`crate::frame::stage::HostObservability`], scoping
    /// startup text setup under `island`'s stage hooks (`seq == None`, `window == Some(canvas_id)`).
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn start_sibling(
        state: Rc<SharedStateCell<S>>, defaults: SharedIslandDefaults, island: &mut WebIsland<S>,
        viewport: (f32, f32), env: Env, live_wake: Waker, redraw_key: Option<RedrawKey<S>>,
    ) -> (Self, crate::frame::stage::HostObservability) {
        let on_window_pointer = island.window_pointer_hook();
        let observability = crate::frame::stage::new_host_observability(
            island.take_window_observability(),
            Some(&island.canvas_id),
        );
        let mut sibling = {
            let _startup = observability.scope_stages(None);
            Self::new_sibling(state, defaults, island, viewport, env, live_wake)
                .with_redraw_key(redraw_key)
        };
        if let Some(cb) = on_window_pointer {
            sibling.rt_mut().set_window_pointer_hook(Some(crate::window::spec::options::wrap_send_window_pointer(cb)));
        }
        (sibling, observability)
    }

    /// Builds a sibling island runtime sharing this island's `Rc<SharedStateCell<S>>` with its
    /// own independent retained tree, layout, focus, scroll, and animation clock.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn spawn_sibling(
        &self,
        island: &WebIsland<S>,
        viewport: (f32, f32),
        env: Env,
        live_wake: Waker,
    ) -> Self {
        let (state, defaults) = self.sibling_blueprint();
        Self::new_sibling(state, defaults, island, viewport, env, live_wake)
            .with_shared(self.shared_handle())
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn state_group(&self) -> u64 {
        self.state.group_id()
    }

    #[doc(hidden)] pub fn set_on_mutate(&self, f: impl Fn(u64) + 'static) {
        self.state.set_on_mutate(f);
    }

    #[doc(hidden)] pub fn rt(&self) -> &RuntimeCore {
        erased::expect_core_ref(&self.core)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn rt_mut(&mut self) -> &mut RuntimeCore {
        erased::expect_core_mut(&mut self.core)
    }

    /// Temporarily reassembles a `Runtime<S>` for APIs that require `&Runtime<S>`
    /// (`App::on_frame_drawn`, `WebIsland::on_frame_drawn`) without allocating or building a
    /// placeholder `TextSystem`, restoring `core`, `hooks`, and `state` even if `f` unwinds.
    #[doc(hidden)] pub fn with_runtime_temporarily<R>(&mut self, f: impl FnOnce(&Runtime<S>) -> R) -> R {
        struct Guard<'a, S: 'static> {
            slot: &'a mut SharedIslandRuntime<S>,
            rt: Option<Runtime<S>>,
        }
        impl<S: 'static> Drop for Guard<'_, S> {
            fn drop(&mut self) {
                if let Some(rt) = self.rt.take() {
                    let (core, state, poll, on_key, hooks) = rt.into_parts();
                    self.slot.core.put(core);
                    self.slot.poll = poll;
                    self.slot.on_key = on_key;
                    self.slot.hooks = Some(hooks);
                    self.slot.state.restore_state(state);
                }
            }
        }
        // Take shared state before moving out this island's core and hooks: if a sibling already
        // lent the shared state, `take_state` panics while leaving this island whole.
        assert!(
            self.core.is_some() && self.hooks.is_some(),
            "shared island runtime is already lent",
        );
        let state = self.state.take_state();
        let core = self.core.try_take().expect("shared island core is already lent");
        let hooks = self.hooks.take().expect("shared island hooks are already lent");
        let rt = Runtime::from_parts(core, state, self.poll, self.on_key, hooks);
        let mut guard = Guard { slot: self, rt: Some(rt) };
        guard
            .rt
            .as_mut()
            .expect("temporary runtime present")
            .in_turn_scope(|rt| f(rt))
    }

    /// Runs `f` inside `turn_scope` when configured and not already entered, matching desktop
    /// `SharedRuntime::in_turn_scope`.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn in_turn_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.hooks.as_ref().is_none_or(|h| h.turn_scope.is_none() || h.turn_scope_open) {
            return f(self);
        }
        let mut f = Some(f);
        let mut out = None;
        self.in_turn_scope_cold_dyn(&mut |rt| {
            out = Some(f.take().expect("turn scope invoked once")(rt));
        });
        out.expect("turn scope produced result")
    }

    #[cold]
    #[inline(never)]
    fn in_turn_scope_cold_dyn(&mut self, f: &mut dyn FnMut(&mut Self)) {
        let Some(scope) = self.hooks.as_ref().and_then(|h| h.turn_scope) else {
            f(self);
            return;
        };
        run_in_turn_scope_cold(&mut IslandTurnScope { rt: self, scope, f });
    }

    #[inline]
    fn note_mutated(&mut self, mutated: bool) {
        if mutated {
            self.seen_version = self.state.bump();
        }
    }

    #[cold]
    #[inline(never)]
    fn run_turn_scope_hook(&mut self, scope: crate::app::TurnScope<S>, key: Option<&str>, enter: bool) {
        let (mut payload, _loc) = erased::run_caught_if_enabled(&self.core, &mut || {
            let state = &mut *self.state.borrow_mut();
            if enter {
                scope.enter(state, key);
            } else {
                scope.leave(state, key);
            }
        });
        if payload.is_some() {
            self.with_driver_unscoped(&mut |core, driver| {
                report_caught_update_panic(core, driver, &mut payload);
            });
        }
    }

    #[doc(hidden)] pub fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.in_turn_scope(|rt| rt.with_driver_unscoped(f));
    }

    #[inline(never)]
    fn with_driver_unscoped(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        let mut mutated = false;
        {
            let core = erased::expect_core_mut(&mut self.core);
            let Some(hooks) = self.hooks.as_mut() else { erased::expect_hooks_lent() };
            let mut state = self.state.borrow_mut();
            let rebuilt = {
                let mut driver = AppRefMut {
                    state: &mut *state,
                    poll: self.poll,
                    on_key: self.on_key,
                    hooks,
                    state_mutated: Some(&mut mutated),
                };
                erased::run_with_driver(core, &mut driver, f)
            };
            if rebuilt && let Some(key_fn) = self.redraw_key.as_deref() {
                self.last_redraw_key = Some(key_fn(&state));
            }
        }
        self.note_mutated(mutated);
    }

    #[inline(never)]
    fn run_update_unscoped(
        &mut self,
        kind: erased::UpdateKind,
        check_redraw: bool,
        invoke: &mut dyn FnMut(&mut S, &mut Tx) -> bool,
    ) -> (bool, bool) {
        let mut mutated = false;
        let outcome = {
            let core = erased::expect_core_mut(&mut self.core);
            let Some(hooks) = self.hooks.as_mut() else { erased::expect_hooks_lent() };
            let mut state = self.state.borrow_mut();
            let mut host = IslandUpdate {
                app: AppRefMut {
                    state: &mut *state,
                    poll: self.poll,
                    on_key: self.on_key,
                    hooks,
                    state_mutated: Some(&mut mutated),
                },
                invoke,
                redraw_key: if check_redraw { self.redraw_key.as_deref() } else { None },
                last_redraw_key: self.last_redraw_key,
            };
            erased::run_island_update(core, &mut host, kind)
        };
        (outcome.stale, mutated || outcome.extra_mutated)
    }

    /// Drains `AppHandle::update` / `update_if` closures against the shared state `S`.
    /// Bumps the shared version when any update mutates shared state without `Tx::local_only` /
    /// `Tx::live_only`.
    #[doc(hidden)] pub fn drain_updates(&mut self) -> bool {
        self.drain_updates_checked().0
    }

    /// Drains `AppHandle::update` / `update_if` closures and returns `(had_updates, any_stale)`.
    #[inline(never)]
    #[doc(hidden)] pub fn drain_updates_checked(&mut self) -> (bool, bool) {
        if !self.is_primary {
            return (false, false);
        }
        let Some(shared) = self.shared.as_ref().map(Arc::clone) else { return (false, false) };
        let updates = shared.take_updates();
        let had_updates = !updates.is_empty();
        let mut any_stale = if had_updates {
            self.in_turn_scope(|rt| {
                let mut iter = updates.into_iter();
                let summary = drain_update_steps(iter.len(), None, &mut || {}, &mut || {
                    iter.next().map(|update| rt.run_single_update_unscoped(update))
                });
                drop(iter);
                rt.note_mutated(summary.any_changed);
                summary.any_stale
            })
        } else {
            false
        };
        let title_changed = shared.menus.sync_app_menu_title(self.rt_mut());
        any_stale |= title_changed;
        (had_updates || title_changed, any_stale)
    }

    /// Drains `AppHandle::update_island` / `update_island_if` closures targeted at `island_id`
    /// against this island's runtime one at a time, re-checking `is_alive` before each callback so
    /// a reentrant `IslandHandle::unmount()` cancels and drops remaining callbacks cleanly.
    /// Returns `(had_updates, any_stale)`.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn drain_island_updates_checked(
        &mut self,
        island_id: u64,
        is_alive: &dyn Fn() -> bool,
    ) -> (bool, bool) {
        let Some(shared) = self.shared.as_ref().map(Arc::clone) else {
            return (false, false);
        };
        if !is_alive() || shared.core.is_closed() {
            shared.purge_island_updates(island_id);
            return (false, false);
        }
        let budget = shared.island_update_len(island_id);
        if budget == 0 {
            return (false, false);
        }
        self.in_turn_scope(|rt| {
            let summary = drain_update_steps(
                budget,
                Some((&shared.core, is_alive)),
                &mut || shared.purge_island_updates(island_id),
                &mut || {
                    shared
                        .pop_island_update(island_id)
                        .map(|update| rt.run_single_update_unscoped(update))
                },
            );
            rt.note_mutated(summary.any_changed);
            (summary.had_updates, summary.any_stale)
        })
    }

    #[inline(never)]
    fn run_single_update_unscoped(&mut self, update: crate::app::Update<S>) -> (bool, bool) {
        let mut update = Some(update);
        self.run_update_unscoped(erased::UpdateKind::Queued, true, &mut |state, tx| {
            update.take().expect("update invoked once")(state, tx)
        })
    }

    /// Invokes `App::on_panic` with `&mut S` and a fresh `Tx` when configured and when `S` is
    /// not currently borrowed on the panicking call stack. Returns `true` if the callback ran.
    #[doc(hidden)] pub fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool {
        if self.core.is_none() || self.hooks.as_ref().is_none_or(|h| h.on_panic.is_none()) {
            return false;
        }
        if self.state.try_borrow_mut().is_none() {
            return false;
        }
        self.in_turn_scope(|rt| {
            let Some(core) = rt.core.as_mut() else {
                return false;
            };
            let Some(hooks) = rt.hooks.as_mut() else {
                return false;
            };
            let Some(mut state) = rt.state.try_borrow_mut() else {
                return false;
            };
            let mut app = AppRefMut {
                state: &mut *state,
                poll: rt.poll,
                on_key: rt.on_key,
                hooks,
                state_mutated: None,
            };
            core.invoke_on_panic(&mut app, report);
            true
        })
    }

    /// Synchronizes this island with mutations performed by sibling islands in the same group.
    /// Returns `true` when this island was invalidated and needs a redraw.
    #[doc(hidden)] pub fn sync_from_shared(&mut self) -> bool {
        let cur = self.state.version();
        if self.seen_version == cur {
            return false;
        }
        self.seen_version = cur;
        if self.shared_update_unchanged() {
            return false;
        }
        self.rt_mut().invalidate();
        true
    }

    fn shared_update_unchanged(&mut self) -> bool {
        if self.redraw_key.is_some() {
            let Some(prev) = self.last_redraw_key else {
                return false;
            };
            return self.in_turn_scope(|rt| {
                let Some(key_fn) = rt.redraw_key.as_deref() else {
                    return false;
                };
                key_fn(&rt.state.borrow()) == prev
            });
        }
        self.rt().view_reads_unchanged()
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn with_on_quit_request(mut self, f: Option<crate::app::QuitRequestHook<S>>) -> Self { self.on_quit_request = f; self }
    #[doc(hidden)] pub fn with_on_quit(mut self, f: Option<fn(&mut S, &mut Tx)>) -> Self { self.on_quit = f; self }
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn has_quit_request(&self) -> bool { self.on_quit_request.is_some() }
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let hook = self.on_quit_request?;
        let mut resp = crate::QuitResponse::Quit;
        self.run_quit_hook(
            crate::quit::ScopedQuit::Request(reason),
            "an `on_quit_request` hook",
            &mut |state, tx| {
                resp = hook.call(state, reason, tx);
                true
            },
        );
        Some(resp)
    }
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))] #[doc(hidden)] pub fn with_on_rest(mut self, f: Option<fn(&mut S, &mut Tx) -> bool>) -> Self { self.on_rest = f; self }
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))] #[doc(hidden)] pub fn with_on_active_trim(mut self, f: Option<fn(&mut S, &mut Tx) -> bool>) -> Self { self.on_active_trim = f; self }
    #[doc(hidden)] pub fn with_redraw_key(mut self, f: Option<RedrawKey<S>>) -> Self { self.redraw_key = f; self }
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))] #[doc(hidden)] pub fn run_on_rest(&mut self) -> bool { self.run_update_if_hook("an `on_rest` hook", self.on_rest) }
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))] #[doc(hidden)] pub fn run_on_active_trim(&mut self) -> bool { self.run_update_if_hook("an `on_active_trim` hook", self.on_active_trim) }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline(never)]
    fn run_update_if_hook(&mut self, name: &'static str, hook: Option<fn(&mut S, &mut Tx) -> bool>) -> bool {
        let Some(mut f) = hook else { return false };
        self.in_turn_scope(|rt| {
            let (stale, mutated) = rt.run_update_unscoped(erased::UpdateKind::Hook(name), false, &mut f);
            rt.note_mutated(mutated);
            stale || mutated
        })
    }

    /// Runs a quit-lifecycle hook synchronously under a scoped quitting state so `rune::quitting()`
    /// reflects `scope` during the callback and clears on return (safe across bfcache restore).
    #[inline(never)]
    fn run_quit_hook(
        &mut self,
        scope: crate::quit::ScopedQuit,
        name: &'static str,
        invoke: &mut dyn FnMut(&mut S, &mut Tx) -> bool,
    ) {
        self.in_turn_scope(|rt| {
            let mut mutated = false;
            erased::run_in_quit_scope(scope, &mut || {
                mutated = rt
                    .run_update_unscoped(erased::UpdateKind::AlwaysChanged(name), false, invoke)
                    .1;
            });
            rt.note_mutated(mutated);
        });
    }

    #[doc(hidden)] pub fn run_on_quit(&mut self) -> bool {
        self.run_on_quit_with_reason(crate::QuitReason::User)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn run_on_quit_with_reason(&mut self, reason: crate::QuitReason) -> bool {
        let Some(f) = self.on_quit else { return false };
        self.run_quit_hook(
            crate::quit::ScopedQuit::Quitting(reason),
            "an `on_quit` hook",
            &mut |state, tx| {
                f(state, tx);
                true
            },
        );
        true
    }

    #[doc(hidden)] pub fn take_queued_islands(&self) -> Vec<(WebIsland<S>, IslandHandle)> {
        if !self.is_primary {
            return Vec::new();
        }
        self.shared.as_ref().map_or_else(Vec::new, |s| s.take_web_islands())
    }

    #[cfg(debug_assertions)]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn save_dev_state(&mut self) -> Option<Vec<u8>> {
        self.dev_state.as_ref()?;
        self.state.try_borrow_mut()?;
        self.in_turn_scope(|rt| {
            let state = rt.state.try_borrow_mut()?;
            rt.dev_state.as_ref().map(|ds| ds.save(&*state))
        })
    }
}

trait IslandTurnScopeHost {
    fn window_key_rc(&self) -> Option<Rc<str>>;
    fn set_open(&mut self, open: bool);
    fn run_hook(&mut self, key: Option<&str>, enter: bool);
    fn run_body(&mut self);
}

const _: Option<&dyn IslandTurnScopeHost> = None;

struct IslandTurnScope<'a, 'f, S: 'static> {
    rt: &'a mut SharedIslandRuntime<S>,
    scope: crate::app::TurnScope<S>,
    f: &'a mut (dyn FnMut(&mut SharedIslandRuntime<S>) + 'f),
}

impl<S: 'static> IslandTurnScopeHost for IslandTurnScope<'_, '_, S> {
    fn window_key_rc(&self) -> Option<Rc<str>> {
        self.rt.core.as_ref().and_then(RuntimeCore::window_key_rc)
    }

    fn set_open(&mut self, open: bool) {
        if let Some(h) = self.rt.hooks.as_mut() {
            h.turn_scope_open = open;
        }
    }

    fn run_hook(&mut self, key: Option<&str>, enter: bool) {
        self.rt.run_turn_scope_hook(self.scope, key, enter);
    }

    fn run_body(&mut self) {
        (self.f)(self.rt);
    }
}

#[cold]
#[inline(never)]
fn run_in_turn_scope_cold(host: &mut dyn IslandTurnScopeHost) {
    let key = host.window_key_rc();
    host.run_hook(key.as_deref(), true);
    struct Guard<'a> {
        host: &'a mut dyn IslandTurnScopeHost,
        key: Option<Rc<str>>,
    }
    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            self.host.set_open(false);
            self.host.run_hook(self.key.as_deref(), false);
        }
    }
    host.set_open(true);
    let guard = Guard { host, key };
    guard.host.run_body();
}

struct DrainSummary {
    had_updates: bool,
    any_stale: bool,
    any_changed: bool,
}

#[inline(never)]
fn drain_update_steps(
    budget: usize,
    alive: Option<(&crate::app::SharedCore, &dyn Fn() -> bool)>,
    purge: &mut dyn FnMut(),
    step: &mut dyn FnMut() -> Option<(bool, bool)>,
) -> DrainSummary {
    let mut summary = DrainSummary {
        had_updates: false,
        any_stale: false,
        any_changed: false,
    };
    for _ in 0..budget {
        if let Some((core, is_alive)) = alive && (!is_alive() || core.is_closed()) {
            purge();
            break;
        }
        let Some((stale, changed)) = step() else {
            break;
        };
        summary.had_updates = true;
        summary.any_stale |= stale;
        summary.any_changed |= changed;
    }
    if let Some((core, is_alive)) = alive && (!is_alive() || core.is_closed()) {
        purge();
    }
    summary
}
