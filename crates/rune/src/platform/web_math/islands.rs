//! Pure-Rust multi-canvas island coordination: shared-state cell (`SharedStateCell<S>`),
//! per-island runtime (`SharedIslandRuntime<S>`), and mounted canvas registry (`IslandRegistry`).
//!
//! Lives in `platform/web_math` so it compiles on both `wasm32` and native `cargo test`.

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app::{IslandHandle, Shared, WebIsland};
use crate::edit::KeyEvent;
use crate::el::Tx;
use crate::runtime::{AppDriver, AppRefMut, Runtime, RuntimeCore, RuntimeHooks};
use crate::text::TextSystem;
use crate::{App, Env, Waker};

static NEXT_GROUP_ID: AtomicU64 = AtomicU64::new(1);

/// Error reported when a web app configures shared-state islands alongside an incompatible mode.
pub(crate) const SHARED_ISLANDS_UNSUPPORTED_ERR: &str =
    "web shared-state islands do not support custom compositors or playground";

/// Single-threaded shared state cell owned by a primary web app and all of its shared-state
/// [`WebIsland<S>`] canvases.
type MutateHook = Box<dyn Fn(u64)>;

pub(crate) struct SharedStateCell<S: 'static> {
    group_id: u64,
    state: RefCell<Option<S>>,
    version: Cell<u64>,
    on_mutate: RefCell<Option<MutateHook>>,
    turn_scope: Cell<Option<crate::app::TurnScope<S>>>,
}

impl<S: 'static> SharedStateCell<S> {
    pub(crate) fn new(state: S) -> Self {
        Self {
            group_id: NEXT_GROUP_ID.fetch_add(1, Ordering::Relaxed),
            state: RefCell::new(Some(state)),
            version: Cell::new(1),
            on_mutate: RefCell::new(None),
            turn_scope: Cell::new(None),
        }
    }

    pub(crate) fn set_turn_scope(&self, scope: Option<crate::app::TurnScope<S>>) {
        self.turn_scope.set(scope);
    }

    pub(crate) fn turn_scope(&self) -> Option<crate::app::TurnScope<S>> {
        self.turn_scope.get()
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn borrow(&self) -> Ref<'_, S> {
        Ref::map(self.state.borrow(), |opt| {
            opt.as_ref().expect("shared island state is currently lent")
        })
    }

    pub(crate) fn borrow_mut(&self) -> RefMut<'_, S> {
        RefMut::map(self.state.borrow_mut(), |opt| {
            opt.as_mut().expect("shared island state is currently lent")
        })
    }

    pub(crate) fn try_borrow_mut(&self) -> Option<RefMut<'_, S>> {
        let guard = self.state.try_borrow_mut().ok()?;
        RefMut::filter_map(guard, Option::as_mut).ok()
    }

    pub(crate) fn take_state(&self) -> S {
        self.state
            .borrow_mut()
            .take()
            .expect("shared island state is currently lent")
    }

    pub(crate) fn restore_state(&self, state: S) {
        *self.state.borrow_mut() = Some(state);
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn group_id(&self) -> u64 {
        self.group_id
    }

    pub(crate) fn version(&self) -> u64 {
        self.version.get()
    }

    /// Installs a host callback invoked whenever shared state `S` mutates so sibling islands
    /// sharing this group invalidate and schedule redraws.
    pub(crate) fn set_on_mutate(&self, f: impl Fn(u64) + 'static) {
        *self.on_mutate.borrow_mut() = Some(Box::new(f));
    }

    /// Records a mutation of `S`, increments the version counter, notifies the host, and returns
    /// the new version.
    pub(crate) fn bump(&self) -> u64 {
        let next = self.version.get().wrapping_add(1).max(1);
        self.version.set(next);
        let cb = self.on_mutate.borrow();
        if let Some(f) = cb.as_deref() {
            f(self.group_id);
        }
        next
    }
}

/// Inherited font and mirror defaults copied from a primary web app to its shared-state islands.
#[derive(Clone)]
pub(crate) struct SharedIslandDefaults {
    pub(crate) fonts: &'static [&'static [u8]],
    pub(crate) families: (&'static str, &'static str),
    pub(crate) srgb_blend: bool,
    pub(crate) test_id_attribute: Option<String>,
    pub(crate) web_automation: bool,
    pub(crate) keep_awake: bool,
    pub(crate) cpu_first: crate::CpuFirst,
}

/// One web island's retained `RuntimeCore` coupled to a shared `Rc<SharedStateCell<S>>`.
pub(crate) struct SharedIslandRuntime<S: 'static> {
    core: Option<RuntimeCore>,
    pub(crate) state: Rc<SharedStateCell<S>>,
    seen_version: u64,
    poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
    on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    hooks: Option<RuntimeHooks<S>>,
    shared: Option<Arc<Shared<S>>>,
    defaults: SharedIslandDefaults,
    #[cfg(debug_assertions)]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    dev_state: Option<crate::app::DevState<S>>,
}

impl<S: 'static> SharedIslandRuntime<S> {
    /// Converts a started primary `Runtime<S>` into a shared-state island host so sibling
    /// `WebIsland<S>` canvases can share the same `S`.
    pub(crate) fn from_primary(
        rt: Runtime<S>,
        shared: Arc<Shared<S>>,
        defaults: SharedIslandDefaults,
        #[cfg(debug_assertions)] dev_state: Option<crate::app::DevState<S>>,
    ) -> Self {
        let (core, state, poll, on_key, hooks) = rt.into_parts();
        let state = Rc::new(SharedStateCell::new(state));
        state.set_turn_scope(hooks.turn_scope);
        let seen_version = state.version();
        Self {
            core: Some(core),
            state,
            seen_version,
            poll,
            on_key,
            on_quit: None,
            on_rest: None,
            on_active_trim: None,
            hooks: Some(hooks),
            shared: Some(shared),
            defaults,
            #[cfg(debug_assertions)]
            dev_state,
        }
    }

    /// Returns the shared state handle and inherited defaults needed to build a sibling island
    /// later without borrowing `self`.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn sibling_blueprint(&self) -> (Rc<SharedStateCell<S>>, SharedIslandDefaults) {
        (Rc::clone(&self.state), self.defaults.clone())
    }

    /// Builds a sibling island runtime from a shared state handle and defaults.
    pub(crate) fn new_sibling(
        state: Rc<SharedStateCell<S>>,
        defaults: SharedIslandDefaults,
        island: &WebIsland<S>,
        viewport: (f32, f32),
        env: Env,
        live_wake: Waker,
    ) -> Self {
        let text = TextSystem::for_window(defaults.fonts, defaults.families);
        let mut rt = Runtime::with_text((), |_, _| crate::el(), viewport, env, text);
        rt.core_mut().enable_motion_needs_cause();
        rt.set_live_waker(live_wake);
        let (mut core, _, _, _, _) = rt.into_parts();
        core.set_window_key(Some(&island.canvas_id));
        core.set_srgb_blend(defaults.srgb_blend);
        core.host.test_id_attribute = defaults.test_id_attribute.clone();
        core.set_subtree_capture_hosted(true);
        core.set_touch_hold_policy(crate::runtime::TouchHoldPolicy::ConfirmingTimer);
        core.transparent = island.transparent;
        core.set_preserve_host_focus(island.preserve_host_focus);
        core.host.keep_awake = defaults.keep_awake;
        core.host.web_automation = defaults.web_automation;
        core.host.set_fit_height(island.fit_content_height);
        let mut hooks = RuntimeHooks::new(island.view);
        hooks.on_focus = island.on_focus;
        hooks.on_focus_exit = island.on_focus_exit;
        hooks.turn_scope = state.turn_scope();
        let seen_version = state.version();
        Self {
            core: Some(core),
            state,
            seen_version,
            poll: None,
            on_key: island.on_key,
            on_quit: None,
            on_rest: None,
            on_active_trim: None,
            hooks: Some(hooks),
            shared: None,
            defaults,
            #[cfg(debug_assertions)]
            dev_state: None,
        }
    }

    /// Builds a sibling island runtime sharing this island's `Rc<SharedStateCell<S>>` with its
    /// own independent retained tree, layout, focus, scroll, and animation clock.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn spawn_sibling(
        &self,
        island: &WebIsland<S>,
        viewport: (f32, f32),
        env: Env,
        live_wake: Waker,
    ) -> Self {
        let (state, defaults) = self.sibling_blueprint();
        Self::new_sibling(state, defaults, island, viewport, env, live_wake)
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn state_group(&self) -> u64 {
        self.state.group_id()
    }

    pub(crate) fn set_on_mutate(&self, f: impl Fn(u64) + 'static) {
        self.state.set_on_mutate(f);
    }

    pub(crate) fn rt(&self) -> &RuntimeCore {
        self.core
            .as_ref()
            .expect("shared island core is lent to a temporary Runtime<S>")
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn rt_mut(&mut self) -> &mut RuntimeCore {
        self.core
            .as_mut()
            .expect("shared island core is lent to a temporary Runtime<S>")
    }

    /// Temporarily reassembles a `Runtime<S>` for APIs that require `&Runtime<S>`
    /// (`App::on_frame_drawn`, `WebIsland::on_frame_drawn`) without allocating or building a
    /// placeholder `TextSystem`, restoring `core`, `hooks`, and `state` even if `f` unwinds.
    pub(crate) fn with_runtime_temporarily<R>(&mut self, f: impl FnOnce(&Runtime<S>) -> R) -> R {
        struct Guard<'a, S: 'static> {
            slot: &'a mut SharedIslandRuntime<S>,
            rt: Option<Runtime<S>>,
        }
        impl<S: 'static> Drop for Guard<'_, S> {
            fn drop(&mut self) {
                if let Some(rt) = self.rt.take() {
                    let (core, state, poll, on_key, hooks) = rt.into_parts();
                    self.slot.core = Some(core);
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
        let core = self.core.take().expect("shared island core is already lent");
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
    #[inline(always)]
    fn in_turn_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.hooks.as_ref().is_none_or(|h| h.turn_scope.is_none() || h.turn_scope_open) {
            return f(self);
        }
        self.in_turn_scope_cold(f)
    }

    #[cold]
    fn in_turn_scope_cold<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let Some(scope) = self.hooks.as_ref().and_then(|h| h.turn_scope) else {
            return f(self);
        };
        let key = self.core.as_ref().and_then(RuntimeCore::window_key_rc);
        self.run_turn_scope_hook(scope, key.as_deref(), true);
        struct Guard<'a, S: 'static> {
            rt: &'a mut SharedIslandRuntime<S>,
            scope: crate::app::TurnScope<S>,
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
        f(guard.rt)
    }

    fn run_turn_scope_hook(&mut self, scope: crate::app::TurnScope<S>, key: Option<&str>, enter: bool) {
        let invoke = |state: &mut S| {
            if enter {
                scope.enter(state, key);
            } else {
                scope.leave(state, key);
            }
        };
        let (recover, capture_loc) = self
            .core
            .as_ref()
            .map_or((false, false), |c| (c.panic_recovery_enabled(), c.panic_location_capture_enabled()));
        if recover {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(capture_loc);
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                invoke(&mut self.state.borrow_mut());
            }));
            if let Err(payload) = res {
                let mut payload = Some(payload);
                self.with_driver_unscoped(&mut |core, driver| {
                    if let Some(p) = payload.take() {
                        core.handle_caught_panic(driver, crate::PanicPhase::Update, p);
                    }
                });
            }
        } else {
            invoke(&mut self.state.borrow_mut());
        }
    }

    pub(crate) fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.in_turn_scope(|rt| rt.with_driver_unscoped(f));
    }

    fn with_driver_unscoped(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        let mut mutated = false;
        {
            let core = self
                .core
                .as_mut()
                .expect("shared island core is lent to a temporary Runtime<S>");
            let hooks = self
                .hooks
                .as_mut()
                .expect("shared island hooks are lent to a temporary Runtime<S>");
            let mut state = self.state.borrow_mut();
            let mut driver = AppRefMut {
                state: &mut *state,
                poll: self.poll,
                on_key: self.on_key,
                hooks,
                state_mutated: Some(&mut mutated),
            };
            f(core, &mut driver);
        }
        if mutated {
            self.seen_version = self.state.bump();
        }
    }

    /// Drains `AppHandle::update` / `update_if` closures against the shared state `S`.
    /// Bumps the shared version when any update mutates shared state without `Tx::local_only` /
    /// `Tx::live_only`.
    pub(crate) fn drain_updates(&mut self) -> bool {
        self.drain_updates_checked().0
    }

    /// Drains `AppHandle::update` / `update_if` closures and returns `(had_updates, any_stale)`.
    pub(crate) fn drain_updates_checked(&mut self) -> (bool, bool) {
        let Some(shared) = self.shared.as_ref() else { return (false, false) };
        let updates = shared.take_updates();
        if updates.is_empty() {
            return (false, false);
        }
        (true, self.in_turn_scope(|rt| rt.drain_updates_unscoped(updates)))
    }

    fn drain_updates_unscoped(&mut self, updates: Vec<crate::app::Update<S>>) -> bool {
        let mut any_changed = false;
        let mut any_stale = false;
        let core = self
            .core
            .as_mut()
            .expect("shared island core is lent to a temporary Runtime<S>");
        let hooks = self
            .hooks
            .as_mut()
            .expect("shared island hooks are lent to a temporary Runtime<S>");
        for update in updates {
            let mut state = self.state.borrow_mut();
            let mut mutated = false;
            let mut app = AppRefMut {
                state: &mut *state,
                poll: self.poll,
                on_key: self.on_key,
                hooks: &mut *hooks,
                state_mutated: Some(&mut mutated),
            };
            let (mut one, stall) = core.begin_update(&app);
            let changed = if core.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(core.panic_location_capture_enabled());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| update(app.state, &mut one))) {
                    Ok(changed) => {
                        core.finish_update(&mut app, stall, one, changed, false);
                        changed
                    }
                    Err(payload) => {
                        drop(one);
                        stall.end_named("an `update` closure");
                        core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
                        mutated = true;
                        true
                    }
                }
            } else {
                let changed = update(app.state, &mut one);
                core.finish_update(&mut app, stall, one, changed, false);
                changed
            };
            if mutated {
                any_changed = true;
            }
            any_stale |= changed || mutated;
        }
        if any_changed {
            self.seen_version = self.state.bump();
        }
        any_stale
    }

    /// Invokes `App::on_panic` with `&mut S` and a fresh `Tx` when configured and when `S` is
    /// not currently borrowed on the panicking call stack. Returns `true` if the callback ran.
    pub(crate) fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool {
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
    pub(crate) fn sync_from_shared(&mut self) -> bool {
        let cur = self.state.version();
        if self.seen_version == cur {
            return false;
        }
        self.seen_version = cur;
        self.rt_mut().invalidate();
        true
    }

    pub(crate) fn with_on_quit(mut self, f: Option<fn(&mut S, &mut Tx)>) -> Self { self.on_quit = f; self }
    pub(crate) fn with_on_rest(mut self, f: Option<fn(&mut S, &mut Tx) -> bool>) -> Self { self.on_rest = f; self }
    pub(crate) fn with_on_active_trim(mut self, f: Option<fn(&mut S, &mut Tx) -> bool>) -> Self { self.on_active_trim = f; self }
    pub(crate) fn run_on_rest(&mut self) -> bool { self.on_rest.is_some_and(|f| self.in_turn_scope(|rt| rt.run_update_if_hook("an `on_rest` hook", f))) }
    pub(crate) fn run_on_active_trim(&mut self) -> bool { self.on_active_trim.is_some_and(|f| self.in_turn_scope(|rt| rt.run_update_if_hook("an `on_active_trim` hook", f))) }

    fn run_update_if_hook(&mut self, name: &'static str, f: fn(&mut S, &mut Tx) -> bool) -> bool {
        let mut mutated = false;
        let stale = {
            let core = self.core.as_mut().expect("shared island core is lent to a temporary Runtime<S>");
            let hooks = self.hooks.as_mut().expect("shared island hooks are lent to a temporary Runtime<S>");
            let mut state = self.state.borrow_mut();
            let mut app = AppRefMut { state: &mut *state, poll: self.poll, on_key: self.on_key, hooks, state_mutated: Some(&mut mutated) };
            let (mut one, stall) = core.begin_update(&app);
            if core.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(core.panic_location_capture_enabled());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(app.state, &mut one))) {
                    Ok(changed) => { core.finish_update(&mut app, stall, one, changed, false); changed }
                    Err(payload) => { drop(one); stall.end_named(name); core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload); mutated = true; true }
                }
            } else {
                let changed = f(app.state, &mut one);
                core.finish_update(&mut app, stall, one, changed, false);
                changed
            }
        };
        if mutated { self.seen_version = self.state.bump(); }
        stale || mutated
    }

    /// Runs the primary app's [`App::on_quit`](crate::App::on_quit) hook synchronously under a
    /// scoped quitting state so `rune::quitting()` is true during the callback and clears on
    /// return (safe if the page is later restored from bfcache).
    pub(crate) fn run_on_quit(&mut self) -> bool {
        let Some(f) = self.on_quit else { return false };
        self.in_turn_scope(|rt| rt.run_on_quit_unscoped(f))
    }

    fn run_on_quit_unscoped(&mut self, f: fn(&mut S, &mut Tx)) -> bool {
        let mut mutated = false;
        {
            let core = self
                .core
                .as_mut()
                .expect("shared island core is lent to a temporary Runtime<S>");
            let hooks = self
                .hooks
                .as_mut()
                .expect("shared island hooks are lent to a temporary Runtime<S>");
            let state_cell = &self.state;
            let poll = self.poll;
            let on_key = self.on_key;
            crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Quitting(crate::QuitReason::User), || {
                let mut state = state_cell.borrow_mut();
                let mut app = AppRefMut {
                    state: &mut *state,
                    poll,
                    on_key,
                    hooks,
                    state_mutated: Some(&mut mutated),
                };
                let (mut one, stall) = core.begin_update(&app);
                if core.panic_recovery_enabled() {
                    let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(core.panic_location_capture_enabled());
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(app.state, &mut one))) {
                        Ok(()) => { core.finish_update(&mut app, stall, one, true, false); }
                        Err(payload) => {
                            drop(one);
                            stall.end_named("an `on_quit` hook");
                            core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
                            mutated = true;
                        }
                    }
                } else {
                    f(app.state, &mut one);
                    core.finish_update(&mut app, stall, one, true, false);
                }
            });
        }
        if mutated {
            self.seen_version = self.state.bump();
        }
        true
    }

    pub(crate) fn take_queued_islands(&self) -> Vec<(WebIsland<S>, IslandHandle)> {
        self.shared.as_ref().map_or_else(Vec::new, |s| s.take_web_islands())
    }

    #[cfg(debug_assertions)]
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn save_dev_state(&mut self) -> Option<Vec<u8>> {
        self.dev_state.as_ref()?;
        if self.state.try_borrow_mut().is_none() {
            return None;
        }
        self.in_turn_scope(|rt| {
            let state = rt.state.try_borrow_mut()?;
            rt.dev_state.as_ref().map(|ds| ds.save(&*state))
        })
    }
}

/// Whether a web `App<S>` should run through `SharedWebApp<S>` so `App::web_island` and
/// `AppHandle::mount_web_island` share live state `S` across sibling canvases.
pub(crate) fn app_uses_shared_islands<S: 'static>(app: &App<S>) -> bool {
    app.compositor.is_none() && app.playground.is_none()
}

/// Human-readable reason an app running on `TypedWebApp<S>` cannot host shared-state islands.
pub(crate) fn unsupported_islands_reason<S: 'static>(app: &App<S>) -> &'static str {
    match (app.compositor.is_some(), app.playground.is_some()) {
        (true, true) => "custom compositor and playground",
        (true, false) => "custom compositor",
        (false, true) => "playground",
        (false, false) => "this app mode",
    }
}

/// Marks every pre-queued shared-state island handle on `app` (both `App::web_island` and
/// pre-startup `AppHandle::mount_web_island`) as failed with `err`.
pub(crate) fn fail_pending_web_islands<S: 'static>(app: &mut App<S>, err: &str) {
    for (_, handle) in &app.web_islands {
        handle.inner.fail(err);
    }
    for (_, handle) in app.shared.take_web_islands() {
        handle.inner.fail(err);
    }
}

/// Validates that `app` can start on web, failing any pre-queued `IslandHandle`s when startup
/// rejects shared-state islands or unsupported window modes.
pub(crate) fn check_pending_web_app<S: 'static>(app: &mut App<S>) -> Result<(), String> {
    let unsupported_window_mode =
        !app.open || app.on_window.is_some() || app.on_window_released.is_some();
    let shared_islands_unsupported =
        (!app.web_islands.is_empty() || app.shared.has_web_islands())
            && !app_uses_shared_islands(app);
    let res: Result<(), String> = if unsupported_window_mode {
        Err("web does not support windowless apps or native window hooks".into())
    } else if shared_islands_unsupported {
        Err(SHARED_ISLANDS_UNSUPPORTED_ERR.into())
    } else {
        Ok(())
    };
    if let Err(err) = &res {
        fail_pending_web_islands(app, err);
    }
    res
}

/// Drains dynamically queued `WebIsland<S>` requests on an app whose mode (`custom compositor`
/// or `playground`) cannot host shared-state islands, marks each handle failed, and invokes
/// `report(canvas_id, message)` so the host surfaces the error loudly.
pub(crate) fn reject_queued_web_islands<S: 'static>(
    shared: &Shared<S>,
    reason: &str,
    mut report: impl FnMut(&str, &str),
) -> usize {
    let queued = shared.take_web_islands();
    let count = queued.len();
    for (island, handle) in queued {
        let msg = format!(
            "cannot mount web island #{}: web shared-state islands do not support {reason}",
            island.canvas_id,
        );
        handle.inner.fail(msg.clone());
        report(&island.canvas_id, &msg);
    }
    count
}

/// Pure-Rust registry tracking mounted web canvas IDs, duplicate-canvas rejection, and whether
/// the shared browser event loop still has any live canvas keeping it alive.
#[derive(Default)]
pub(crate) struct IslandRegistry {
    primary_canvas: Option<String>,
    primary_alive: bool,
    primary_inline: bool,
    islands: Vec<(u64, String)>,
}

impl IslandRegistry {
    pub(crate) fn new(primary_canvas: Option<String>, primary_alive: bool, primary_inline: bool) -> Self {
        Self {
            primary_canvas,
            primary_alive,
            primary_inline,
            islands: Vec::new(),
        }
    }

    /// Validates that `canvas_id` is non-empty and not already claimed by any live island.
    pub(crate) fn validate_canvas_id(canvas_id: &str) -> Result<(), String> {
        if canvas_id.trim().is_empty() {
            return Err("web island canvas_id must not be empty".into());
        }
        Ok(())
    }

    pub(crate) fn has_canvas(&self, canvas_id: &str) -> bool {
        (self.primary_alive && self.primary_canvas.as_deref() == Some(canvas_id))
            || self.islands.iter().any(|(_, id)| id == canvas_id)
    }

    /// Registers a new island on `canvas_id`, rejecting blank or duplicate IDs.
    pub(crate) fn register(&mut self, island_id: u64, canvas_id: &str) -> Result<(), String> {
        Self::validate_canvas_id(canvas_id)?;
        if self.has_canvas(canvas_id) {
            return Err(already_mounted(canvas_id));
        }
        self.islands.push((island_id, canvas_id.to_owned()));
        Ok(())
    }

    /// Unregisters an island on unmount, freeing its `canvas_id` for future remounts.
    pub(crate) fn unregister(&mut self, island_id: u64) -> bool {
        let before = self.islands.len();
        self.islands.retain(|(id, _)| *id != island_id);
        self.islands.len() != before
    }

    /// Marks the primary canvas retired (for example when its `AppHandle::quit` runs while
    /// independent sibling islands remain mounted).
    pub(crate) fn retire_primary(&mut self) {
        self.primary_alive = false;
        self.primary_canvas = None;
    }


    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn primary_alive(&self) -> bool {
        self.primary_alive
    }

    /// Returns `true` once neither the primary canvas nor any island remains mounted.
    pub(crate) fn should_exit_loop(&self) -> bool {
        !self.primary_alive && self.islands.is_empty()
    }

    /// Decides whether an incoming `App::try_run()` call can attach as an inline island on the
    /// currently running event loop instead of returning `BUSY`.
    pub(crate) fn can_attach_inline_app(
        &self,
        canvas_id: Option<&str>,
        embedded: bool,
        document: bool,
    ) -> Result<bool, String> {
        if !embedded || document {
            return Ok(false);
        }
        if self.primary_alive && !self.primary_inline {
            return Ok(false);
        }
        let Some(id) = canvas_id else {
            return Ok(false);
        };
        Self::validate_canvas_id(id)?;
        if self.has_canvas(id) {
            return Err(already_mounted(id));
        }
        Ok(true)
    }
}

/// Whether closing a web island should mark its `SharedCore` invisible (`set_visible(false)`).
///
/// A shared-state `WebIsland<S>` (or a sub-island spawned by an independent island) shares its
/// owner's `Arc<SharedCore>`, so unmounting one sibling must leave `SharedCore` visible while the
/// owning primary canvas or any other mounted slot sharing that `SharedCore` remains alive.
pub(crate) const fn should_mark_shared_invisible_on_close(
    other_slots_sharing_core: bool,
    shares_primary_core: bool,
    primary_alive: bool,
) -> bool {
    !other_slots_sharing_core && !(shares_primary_core && primary_alive)
}

/// The duplicate-canvas rejection, outlined so `register` and `can_attach_inline_app` keep
/// their formatting machinery off the success path.
#[cold]
#[inline(never)]
fn already_mounted(canvas_id: &str) -> String {
    format!("canvas #{canvas_id} is already mounted by a Rune island")
}

#[cfg(test)]
#[path = "islands_tests.rs"]
mod tests;
