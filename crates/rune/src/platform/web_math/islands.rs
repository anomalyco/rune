//! Pure-Rust multi-canvas island coordination: shared-state cell (`SharedStateCell<S>`),
//! per-island runtime (`SharedIslandRuntime<S>`), and mounted canvas registry (`IslandRegistry`).
//!
//! Lives in `platform/web_math` so it compiles on both `wasm32` and native `cargo test`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::app::{IslandHandle, Shared, WebIsland};
use crate::edit::KeyEvent;
use crate::el::Tx;
use crate::runtime::{AppDriver, AppRefMut, Runtime, RuntimeCore, RuntimeHooks};
use crate::text::TextSystem;
use crate::{Env, Waker};

static NEXT_GROUP_ID: AtomicU64 = AtomicU64::new(1);

/// Single-threaded shared state cell owned by a primary web app and all of its shared-state
/// [`WebIsland<S>`] canvases.
type MutateHook = Box<dyn Fn(u64)>;

pub(crate) struct SharedStateCell<S: 'static> {
    group_id: u64,
    pub(crate) state: RefCell<S>,
    version: Cell<u64>,
    on_mutate: RefCell<Option<MutateHook>>,
}

impl<S: 'static> SharedStateCell<S> {
    pub(crate) fn new(state: S) -> Self {
        Self {
            group_id: NEXT_GROUP_ID.fetch_add(1, Ordering::Relaxed),
            state: RefCell::new(state),
            version: Cell::new(1),
            on_mutate: RefCell::new(None),
        }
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
    pub(crate) whole_frames: bool,
}

/// One web island's retained `RuntimeCore` coupled to a shared `Rc<SharedStateCell<S>>`.
pub(crate) struct SharedIslandRuntime<S: 'static> {
    pub(crate) core: RuntimeCore,
    pub(crate) state: Rc<SharedStateCell<S>>,
    seen_version: u64,
    poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    on_quit: Option<fn(&mut S, &mut Tx)>,
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    on_rest: Option<fn(&mut S, &mut Tx) -> bool>,
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    hooks: RuntimeHooks<S>,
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
        let seen_version = state.version();
        Self {
            core,
            state,
            seen_version,
            poll,
            on_key,
            on_quit: None,
            on_rest: None,
            on_active_trim: None,
            hooks,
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
        core.host.keep_awake = defaults.keep_awake;
        core.host.web_automation = defaults.web_automation;
        core.host.set_fit_height(island.fit_content_height);
        let mut hooks = RuntimeHooks::new(island.view);
        hooks.on_focus = island.on_focus;
        let seen_version = state.version();
        Self {
            core,
            state,
            seen_version,
            poll: None,
            on_key: island.on_key,
            on_quit: None,
            on_rest: None,
            on_active_trim: None,
            hooks,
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
        &self.core
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn rt_mut(&mut self) -> &mut RuntimeCore {
        &mut self.core
    }

    pub(crate) fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        let mut mutated = false;
        {
            let mut state = self.state.state.borrow_mut();
            let mut driver = AppRefMut {
                state: &mut *state,
                poll: self.poll,
                on_key: self.on_key,
                hooks: &mut self.hooks,
                state_mutated: Some(&mut mutated),
            };
            f(&mut self.core, &mut driver);
        }
        if mutated {
            self.seen_version = self.state.bump();
        }
    }

    /// Drains `AppHandle::update` / `update_if` closures against the shared state `S`.
    /// Bumps the shared version when any update mutates shared state without `Tx::local_only` /
    /// `Tx::live_only`.
    pub(crate) fn drain_updates(&mut self) -> bool {
        let Some(shared) = self.shared.as_ref() else { return false };
        let updates = shared.take_updates();
        if updates.is_empty() {
            return false;
        }
        let mut any_changed = false;
        for update in updates {
            let mut state = self.state.state.borrow_mut();
            let mut mutated = false;
            let mut app = AppRefMut {
                state: &mut *state,
                poll: self.poll,
                on_key: self.on_key,
                hooks: &mut self.hooks,
                state_mutated: Some(&mut mutated),
            };
            let (mut one, stall) = self.core.begin_update(&app);
            if self.core.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.core.panic_location_capture_enabled());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| update(app.state, &mut one))) {
                    Ok(changed) => { self.core.finish_update(&mut app, stall, one, changed, false); }
                    Err(payload) => {
                        drop(one);
                        stall.end_named("an `update` closure");
                        self.core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
                        mutated = true;
                    }
                }
            } else {
                let changed = update(app.state, &mut one);
                self.core.finish_update(&mut app, stall, one, changed, false);
            }
            if mutated {
                any_changed = true;
            }
        }
        if any_changed {
            self.seen_version = self.state.bump();
        }
        true
    }

    /// Invokes `App::on_panic` with `&mut S` and a fresh `Tx` when configured and when `S` is
    /// not currently borrowed on the panicking call stack. Returns `true` if the callback ran.
    pub(crate) fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool {
        if self.hooks.on_panic.is_none() {
            return false;
        }
        let Ok(mut state) = self.state.state.try_borrow_mut() else {
            return false;
        };
        let mut app = AppRefMut {
            state: &mut *state,
            poll: self.poll,
            on_key: self.on_key,
            hooks: &mut self.hooks,
            state_mutated: None,
        };
        self.core.invoke_on_panic(&mut app, report);
        true
    }

    /// Synchronizes this island with mutations performed by sibling islands in the same group.
    /// Returns `true` when this island was invalidated and needs a redraw.
    pub(crate) fn sync_from_shared(&mut self) -> bool {
        let cur = self.state.version();
        if self.seen_version == cur {
            return false;
        }
        self.seen_version = cur;
        self.core.invalidate();
        true
    }

    pub(crate) fn with_on_quit(mut self, on_quit: Option<fn(&mut S, &mut Tx)>) -> Self {
        self.on_quit = on_quit;
        self
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn with_on_rest(mut self, on_rest: Option<fn(&mut S, &mut Tx) -> bool>) -> Self {
        self.on_rest = on_rest;
        self
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn with_on_active_trim(
        mut self,
        on_active_trim: Option<fn(&mut S, &mut Tx) -> bool>,
    ) -> Self {
        self.on_active_trim = on_active_trim;
        self
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    fn run_bool_hook(
        &mut self,
        f: fn(&mut S, &mut Tx) -> bool,
        panic_label: &'static str,
    ) -> bool {
        let mut mutated = false;
        let stale = {
            let mut state = self.state.state.borrow_mut();
            let mut app = AppRefMut {
                state: &mut *state,
                poll: self.poll,
                on_key: self.on_key,
                hooks: &mut self.hooks,
                state_mutated: Some(&mut mutated),
            };
            let (mut one, stall) = self.core.begin_update(&app);
            if self.core.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                    self.core.panic_location_capture_enabled(),
                );
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    f(app.state, &mut one)
                })) {
                    Ok(changed) => self.core.finish_update(&mut app, stall, one, changed, false).0,
                    Err(payload) => {
                        drop(one);
                        stall.end_named(panic_label);
                        self.core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
                        mutated = true;
                        true
                    }
                }
            } else {
                let changed = f(app.state, &mut one);
                self.core.finish_update(&mut app, stall, one, changed, false).0
            }
        };
        if mutated {
            self.seen_version = self.state.bump();
        }
        stale
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn run_on_rest(&mut self) -> bool {
        let Some(f) = self.on_rest else { return false };
        self.run_bool_hook(f, "an `on_rest` hook")
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn run_on_active_trim(&mut self) -> bool {
        let Some(f) = self.on_active_trim else { return false };
        self.run_bool_hook(f, "an `on_active_trim` hook")
    }

    /// Runs the primary app's [`App::on_quit`](crate::App::on_quit) hook synchronously under a
    /// scoped quitting state so `rune::quitting()` is true during the callback and clears on
    /// return (safe if the page is later restored from bfcache).
    pub(crate) fn run_on_quit(&mut self) -> bool {
        let Some(f) = self.on_quit else { return false };
        let mut mutated = false;
        crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Quitting(crate::QuitReason::User), || {
            let mut state = self.state.state.borrow_mut();
            let mut app = AppRefMut {
                state: &mut *state,
                poll: self.poll,
                on_key: self.on_key,
                hooks: &mut self.hooks,
                state_mutated: Some(&mut mutated),
            };
            let (mut one, stall) = self.core.begin_update(&app);
            if self.core.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.core.panic_location_capture_enabled());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(app.state, &mut one))) {
                    Ok(()) => { self.core.finish_update(&mut app, stall, one, true, false); }
                    Err(payload) => {
                        drop(one);
                        stall.end_named("an `on_quit` hook");
                        self.core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
                        mutated = true;
                    }
                }
            } else {
                f(app.state, &mut one);
                self.core.finish_update(&mut app, stall, one, true, false);
            }
        });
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
    pub(crate) fn save_dev_state(&self) -> Option<Vec<u8>> {
        self.dev_state.as_ref().map(|ds| ds.save(&self.state.state.borrow()))
    }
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
