//! Single-threaded UI-thread shared state for multiple native/headless windows over one `S`.
//!
//! A primary window starts as [`HostRuntime::Owned`] with zero overhead and promotes to
//! [`HostRuntime::Shared`] on demand (at startup when [`App::shared_window`](crate::App::shared_window)
//! is registered, or at runtime when [`Tx::open_shared_window`](crate::Tx::open_shared_window) or
//! [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) runs).
//!
//! Every window sharing `S` owns its own [`RuntimeCore`] (retained tree, layout, scene, focus,
//! clocks, AccessKit tree) and subscribes to the shared [`SharedState<S>`] revision counter.
//! Whenever any window mutates `S`, `SharedState` bumps the revision and
//! wakes every other peer so all windows stay live-synced on the next frame.

use std::any::Any;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::num::NonZeroU64;
use std::rc::{Rc, Weak};

mod defaults;
mod headless;
mod headless_lifecycle;
mod host_runtime;
pub(crate) use defaults::SharedWindowDefaults;
pub(crate) use headless::HeadlessSharedState;
pub(crate) use headless_lifecycle::HeadlessLifecycle;
pub(crate) use host_runtime::HostRuntime;
#[cfg(test)]
#[path = "shared_state/turn_scope_tests.rs"]
mod turn_scope_tests;

use super::{AppDriver, AppRefMut, Env, KeyEvent, Runtime, RuntimeCore, RuntimeHooks, Tx, Waker};
use crate::SharedWindowSpec;
use crate::text::TextSystem;

struct SharedPeer {
    id: u64,
    waker: Waker,
}

/// Non-generic coordination core behind [`SharedState<S>`]: revision counter, peer waker registry,
/// and inherited [`SharedWindowDefaults`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct SharedStateCore {
    revision: Cell<u64>,
    peers: RefCell<Vec<SharedPeer>>,
    next_peer_id: Cell<u64>,
    defaults: RefCell<Option<SharedWindowDefaults>>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl SharedStateCore {
    #[inline(never)]
    fn new() -> Rc<Self> {
        Rc::new(Self {
            revision: Cell::new(0),
            peers: RefCell::new(Vec::new()),
            next_peer_id: Cell::new(1),
            defaults: RefCell::new(None),
        })
    }

    #[inline(never)]
    fn set_defaults(&self, defaults: SharedWindowDefaults) {
        *self.defaults.borrow_mut() = Some(defaults);
    }

    #[inline(never)]
    fn defaults(&self) -> SharedWindowDefaults {
        self.defaults.borrow().clone().unwrap_or_default()
    }

    #[inline]
    fn revision(&self) -> u64 {
        self.revision.get()
    }

    #[inline(never)]
    fn subscribe(self: &Rc<Self>, waker: Waker) -> PeerSubscription {
        let id = self.next_peer_id.get();
        self.next_peer_id.set(id + 1);
        self.peers.borrow_mut().push(SharedPeer { id, waker });
        PeerSubscription { id, shared: Rc::downgrade(self) }
    }

    #[inline(never)]
    fn update_peer_waker(&self, id: u64, waker: Waker) {
        if let Some(peer) = self.peers.borrow_mut().iter_mut().find(|p| p.id == id) {
            peer.waker = waker;
        }
    }

    #[inline(never)]
    fn bump_and_wake_others(&self, origin_peer_id: u64) {
        self.revision.set(self.revision.get().wrapping_add(1));
        let wakers: Vec<Waker> = self
            .peers
            .borrow()
            .iter()
            .filter(|p| p.id != origin_peer_id)
            .map(|p| p.waker.clone())
            .collect();
        for wake in wakers {
            wake();
        }
    }

    #[inline(never)]
    fn sync_revision(&self, seen_revision: &Cell<u64>, core: &mut RuntimeCore) -> bool {
        let rev = self.revision.get();
        if seen_revision.get() != rev {
            seen_revision.set(rev);
            core.commit.dirty = true;
            true
        } else {
            false
        }
    }

    #[inline(never)]
    fn note_mutated(&self, peer_id: u64, seen_revision: &Cell<u64>, mutated: bool) {
        if mutated {
            self.bump_and_wake_others(peer_id);
            seen_revision.set(self.revision.get());
        }
    }
}

/// Runs `run` inside `catch_unwind` once per crate instead of monomorphizing landing pads per `S`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(never)]
pub(crate) fn catch_unwind_erased(run: &mut dyn FnMut()) -> Option<Box<dyn Any + Send>> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).err()
}

/// Delivers a caught panic from a turn-scope hook into `RuntimeCore::handle_caught_panic`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[cold]
#[inline(never)]
pub(crate) fn report_caught_update_panic(
    core: &mut RuntimeCore,
    driver: &mut dyn AppDriver,
    payload: &mut Option<Box<dyn Any + Send>>,
) {
    if let Some(payload) = payload.take() {
        core.handle_caught_panic(driver, crate::PanicPhase::Update, payload);
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[cold]
#[inline(never)]
fn finish_shared_update_panic(
    core: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    one: Tx,
    stall: crate::runtime::tooling_hooks::Stall,
    payload: Box<dyn Any + Send>,
) -> (bool, Option<NonZeroU64>) {
    drop(one);
    stall.end_named("an `update` closure");
    core.handle_caught_panic(app, crate::PanicPhase::Update, payload);
    (true, None)
}

/// Single-threaded UI-thread owner of `S` shared across a primary window and its shared
/// secondary windows.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct SharedState<S: 'static> {
    core: Rc<SharedStateCore>,
    state: RefCell<Option<S>>,
    turn_scope: Cell<Option<crate::app::TurnScope<S>>>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl<S: 'static> SharedState<S> {
    /// Creates an empty late-bound slot populated when the primary window runs `init`/`--scene`.
    #[inline]
    pub(crate) fn empty() -> Rc<Self> {
        Rc::new(Self {
            core: SharedStateCore::new(),
            state: RefCell::new(None),
            turn_scope: Cell::new(None),
        })
    }

    /// Creates a populated shared state slot for runtime promotion.
    #[inline]
    pub(crate) fn new(state: S) -> Rc<Self> {
        Rc::new(Self {
            core: SharedStateCore::new(),
            state: RefCell::new(Some(state)),
            turn_scope: Cell::new(None),
        })
    }

    /// Installs the initialized primary state into a late-bound slot.
    #[inline]
    pub(crate) fn install(&self, state: S) {
        *self.state.borrow_mut() = Some(state);
    }

    #[inline]
    pub(crate) fn set_defaults(&self, defaults: SharedWindowDefaults) {
        self.core.set_defaults(defaults);
    }

    #[inline]
    pub(crate) fn defaults(&self) -> SharedWindowDefaults {
        self.core.defaults()
    }

    #[inline]
    pub(crate) fn set_turn_scope(&self, scope: Option<crate::app::TurnScope<S>>) {
        self.turn_scope.set(scope);
    }

    #[inline]
    pub(crate) fn turn_scope(&self) -> Option<crate::app::TurnScope<S>> {
        self.turn_scope.get()
    }

    #[inline]
    pub(crate) fn revision(&self) -> u64 {
        self.core.revision()
    }

    #[inline]
    pub(crate) fn subscribe(&self, waker: Waker) -> PeerSubscription {
        self.core.subscribe(waker)
    }

    #[inline]
    pub(crate) fn update_peer_waker(&self, id: u64, waker: Waker) {
        self.core.update_peer_waker(id, waker);
    }

    #[inline]
    pub(crate) fn borrow(&self) -> Ref<'_, S> {
        Ref::map(self.state.borrow(), |opt| {
            opt.as_ref().expect("shared app state is not initialized")
        })
    }

    #[inline]
    pub(crate) fn borrow_mut(&self) -> RefMut<'_, S> {
        RefMut::map(self.state.borrow_mut(), |opt| {
            opt.as_mut().expect("shared app state is not initialized")
        })
    }

    #[cfg(any(target_os = "android", test))]
    #[inline]
    pub(crate) fn take_state_for_init(&self) -> S {
        self.take_state()
    }

    #[inline]
    fn take_state(&self) -> S {
        self.state
            .borrow_mut()
            .take()
            .expect("shared app state is currently lent or uninitialized")
    }

    #[inline]
    fn restore_state(&self, state: S) {
        *self.state.borrow_mut() = Some(state);
    }
}

/// RAII subscription keeping one window registered in [`SharedStateCore::peers`] until dropped.
pub(crate) struct PeerSubscription {
    id: u64,
    shared: Weak<SharedStateCore>,
}

impl PeerSubscription {
    #[inline]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for PeerSubscription {
    #[inline(never)]
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            shared.peers.borrow_mut().retain(|p| p.id != self.id);
        }
    }
}

/// One window's retained tree, lent to a temporary `Runtime<S>` only for the synchronous
/// [`SharedRuntime::with_runtime_temporarily_dyn`]. It derefs to the tree, so a host that holds a
/// window keeps reading `window.core.…`, and unwraps to nothing only while lent: a lend moves
/// the tree out and back, so no placeholder `RuntimeCore` (and no `TextSystem`) is built.
pub(crate) struct CoreSlot(Option<RuntimeCore>);

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl CoreSlot {
    #[inline(always)]
    fn new(core: RuntimeCore) -> Self {
        Self(Some(core))
    }

    /// Moves the tree into a temporary `Runtime<S>`; [`Self::put`] hands it back.
    #[inline(always)]
    fn take(&mut self) -> RuntimeCore {
        self.0.take().expect("shared runtime core is already lent")
    }

    #[inline(always)]
    fn put(&mut self, core: RuntimeCore) {
        self.0 = Some(core);
    }
}

impl std::ops::Deref for CoreSlot {
    type Target = RuntimeCore;
    #[inline(always)]
    #[track_caller]
    fn deref(&self) -> &RuntimeCore {
        self.0.as_ref().expect("shared runtime core is lent to a temporary Runtime<S>")
    }
}

impl std::ops::DerefMut for CoreSlot {
    #[inline(always)]
    #[track_caller]
    fn deref_mut(&mut self) -> &mut RuntimeCore {
        self.0.as_mut().expect("shared runtime core is lent to a temporary Runtime<S>")
    }
}

/// One window's retained tree, hooks, and subscription to a shared [`SharedState<S>`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct SharedRuntime<S: 'static> {
    pub(crate) core: CoreSlot,
    pub(crate) shared: Rc<SharedState<S>>,
    pub(crate) peer: PeerSubscription,
    pub(crate) seen_revision: Cell<u64>,
    pub(crate) poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    pub(crate) on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    /// `Some` except while lent to a temporary `Runtime<S>`, as the tree is.
    hooks: Option<RuntimeHooks<S>>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl<S: 'static> SharedRuntime<S> {
    pub(crate) fn new(
        mut core: RuntimeCore,
        shared: Rc<SharedState<S>>,
        peer: PeerSubscription,
        poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
        on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
        hooks: RuntimeHooks<S>,
    ) -> Self {
        let rev = shared.revision();
        core.commit.dirty = true;
        Self {
            core: CoreSlot::new(core),
            shared,
            peer,
            seen_revision: Cell::new(rev),
            poll,
            on_key,
            hooks: Some(hooks),
        }
    }

    /// This window's retained tree. Panics while [`Self::with_runtime_temporarily_dyn`] has lent it.
    #[inline(always)]
    pub(crate) fn core(&self) -> &RuntimeCore {
        &self.core
    }

    #[cfg(any(target_os = "android", test))]
    #[inline]
    pub(crate) fn has_on_back_gesture(&self) -> bool {
        self.hooks.as_ref().is_some_and(|h| h.on_back_gesture.is_some())
    }

    /// This window's retained tree. Panics while [`Self::with_runtime_temporarily_dyn`] has lent it.
    #[inline(always)]
    pub(crate) fn core_mut(&mut self) -> &mut RuntimeCore {
        &mut self.core
    }

    /// The tree, the shared state, and the hooks a driver needs, borrowed at once.
    #[inline(always)]
    #[track_caller]
    fn parts_mut(&mut self) -> (&mut RuntimeCore, RefMut<'_, S>, &mut RuntimeHooks<S>) {
        let core = &mut *self.core;
        let hooks = self.hooks.as_mut().expect("shared runtime hooks are lent to a temporary Runtime<S>");
        (core, self.shared.borrow_mut(), hooks)
    }

    #[inline]
    pub(crate) fn is_shared_stale(&self) -> bool {
        self.seen_revision.get() != self.shared.revision()
    }

    #[inline]
    pub(crate) fn sync_shared_revision(&mut self) -> bool {
        self.shared.core.sync_revision(&self.seen_revision, &mut self.core)
    }

    #[inline]
    fn note_mutated(&mut self, mutated: bool) {
        self.shared.core.note_mutated(self.peer.id(), &self.seen_revision, mutated);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(crate) fn take_turn_scope(&mut self) -> Option<crate::app::TurnScope<S>> {
        self.hooks.as_mut().and_then(|h| h.turn_scope.take())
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
            rt: &'a mut SharedRuntime<S>,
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
        f(guard.rt);
    }

    #[inline(never)]
    fn run_turn_scope_hook(&mut self, scope: crate::app::TurnScope<S>, key: Option<&str>, enter: bool) {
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
            let mut payload = catch_unwind_erased(&mut || invoke(&mut self.shared.borrow_mut()));
            if payload.is_some() {
                self.with_driver_unscoped(&mut |core, driver| {
                    report_caught_update_panic(core, driver, &mut payload);
                });
            }
        } else {
            invoke(&mut self.shared.borrow_mut());
        }
    }

    #[inline(never)]
    pub(crate) fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.in_turn_scope(|rt| rt.with_driver_unscoped(f));
    }

    #[inline(never)]
    fn with_driver_unscoped(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.sync_shared_revision();
        let (poll, on_key) = (self.poll, self.on_key);
        let mut mutated = false;
        {
            let (core, mut state, hooks) = self.parts_mut();
            let mut driver = AppRefMut {
                state: &mut *state,
                poll,
                on_key,
                hooks,
                state_mutated: Some(&mut mutated),
            };
            f(core, &mut driver);
        }
        self.note_mutated(mutated);
    }

    #[inline(never)]
    pub(super) fn update_inner_dyn(
        &mut self,
        f: &mut dyn FnMut(&mut S, &mut Tx) -> bool,
        ordered: bool,
    ) -> (bool, Option<NonZeroU64>) {
        self.in_turn_scope(|rt| rt.update_inner_unscoped_dyn(f, ordered))
    }

    #[inline(never)]
    fn update_inner_unscoped_dyn(
        &mut self,
        f: &mut dyn FnMut(&mut S, &mut Tx) -> bool,
        ordered: bool,
    ) -> (bool, Option<NonZeroU64>) {
        self.sync_shared_revision();
        let (poll, on_key) = (self.poll, self.on_key);
        let mut mutated = false;
        let out = {
            let (core, mut state, hooks) = self.parts_mut();
            let mut app = AppRefMut {
                state: &mut *state,
                poll,
                on_key,
                hooks,
                state_mutated: Some(&mut mutated),
            };
            let (mut one, stall) = core.begin_update(&app);
            if core.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                    core.panic_location_capture_enabled(),
                );
                let mut changed = false;
                match catch_unwind_erased(&mut || {
                    changed = f(app.state, &mut one);
                }) {
                    None => core.finish_update(&mut app, stall, one, changed, ordered),
                    Some(payload) => finish_shared_update_panic(core, &mut app, one, stall, payload),
                }
            } else {
                let changed = f(app.state, &mut one);
                core.finish_update(&mut app, stall, one, changed, ordered)
            }
        };
        self.note_mutated(mutated);
        out
    }

    /// Temporarily reassembles a `Runtime<S>` for APIs that require `&mut Runtime<S>`
    /// (`Compositor<S>`, `App::on_frame_drawn`) and restores `core`, `hooks`, and `state`
    /// even if `f` unwinds.
    #[cfg(test)]
    #[inline]
    pub(crate) fn with_runtime_temporarily<R>(&mut self, f: impl FnOnce(&mut Runtime<S>) -> R) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.with_runtime_temporarily_dyn(&mut |rt| {
            out = Some(f.take().unwrap()(rt));
        });
        out.unwrap()
    }

    #[inline(never)]
    pub(super) fn with_runtime_temporarily_dyn(&mut self, f: &mut dyn FnMut(&mut Runtime<S>)) {
        struct Guard<'a, S: 'static> {
            slot: &'a mut SharedRuntime<S>,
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
                    self.slot.shared.restore_state(state);
                }
            }
        }
        // A lend moves the tree and hooks out and back: no placeholder core, no text system, and
        // no `RuntimeCore::new`, whose headless clock resets would wipe an active recording.
        // The shared state is another window's too, so it is taken first: a peer's lend makes
        // `take_state` panic, and an unwind there must leave this window's tree and hooks whole.
        assert!(self.core.0.is_some() && self.hooks.is_some(), "shared runtime is already lent");
        let state = self.shared.take_state();
        let core = self.core.take();
        let hooks = self.hooks.take().expect("shared runtime hooks are already lent");
        let rt = Runtime::from_parts(core, state, self.poll, self.on_key, hooks);
        let mut guard = Guard { slot: self, rt: Some(rt) };
        guard.rt.as_mut().expect("temporary runtime present").in_turn_scope(f);
    }
}

struct SharedWindowCoreParams<'a> {
    key: &'a str,
    title: &'a str,
    srgb_blend: Option<bool>,
    font_smoothing: Option<crate::FontSmoothing>,
    defaults: &'a SharedWindowDefaults,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    font_smoothing_override: Option<crate::FontSmoothing>,
    respect_user_font_smoothing: bool,
}

#[inline(never)]
fn build_shared_window_core(p: SharedWindowCoreParams<'_>) -> RuntimeCore {
    let text = TextSystem::for_window(p.defaults.fonts, p.defaults.families);
    let mut core = RuntimeCore::new(p.size, p.env, text);
    core.motion.enable_motion_needs_cause();
    core.set_window_key(Some(p.key));
    core.host.window_title.start(p.title);
    core.set_system_contrast(crate::platform::preferences::contrast_preset());
    core.set_system_increased_contrast(crate::platform::preferences::increased_contrast_preset());
    core.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency_preset());
    if let Some(text_scale) = crate::platform::text_scale::preset() {
        core.set_system_text_scale(text_scale);
    }
    core.set_live_waker(p.waker.clone());
    #[cfg(feature = "hot")]
    if crate::hot::enabled() {
        core.frame.set_hot(crate::hot::Session::connect(p.waker));
    }
    #[cfg(not(feature = "hot"))]
    let _ = p.waker;
    core.set_srgb_blend(p.srgb_blend.unwrap_or(p.defaults.srgb_blend));
    let smoothing = p
        .font_smoothing_override
        .or(p.font_smoothing)
        .unwrap_or(p.defaults.font_smoothing);
    core.set_respect_user_font_smoothing(p.respect_user_font_smoothing);
    core.set_font_smoothing(smoothing);
    if let Some(emoji) = p.defaults.emoji_family.as_deref() {
        core.set_emoji_family(Some(emoji));
    }
    core.set_wheel_glide(p.defaults.wheel_glide);
    core.set_wheel_curve(p.defaults.wheel_curve);
    core.set_wheel_line(p.defaults.wheel_line);
    if let Some(on) = p.defaults.trackpad_momentum {
        core.set_trackpad_momentum(on);
    }
    core.set_in_window_popup_menus(p.defaults.in_window_popup_menus);
    core.set_tab_visits_controls(p.defaults.tab_visits_controls);
    core.set_max_native_materials(p.defaults.max_native_materials);
    core.set_reveal_fps(p.defaults.reveal_fps);
    core.commit.panic.set_enabled(p.defaults.recover_panics);
    core.commit.panic.set_capture_location(p.defaults.capture_panic_location);
    core
}

/// Builds the per-window [`RuntimeCore`] and [`RuntimeHooks<S>`] for a shared secondary window
/// described by `spec`, applying app-level `defaults` and window-level overrides.
#[allow(clippy::too_many_arguments)]
pub(crate) fn shared_window_parts<S: 'static>(
    spec: &SharedWindowSpec<S>,
    defaults: &SharedWindowDefaults,
    turn_scope: Option<crate::app::TurnScope<S>>,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    font_smoothing_override: Option<crate::FontSmoothing>,
    respect_user_font_smoothing: bool,
) -> (RuntimeCore, RuntimeHooks<S>) {
    let mut core = build_shared_window_core(SharedWindowCoreParams {
        key: &spec.key,
        title: &spec.title,
        srgb_blend: spec.srgb_blend,
        font_smoothing: spec.font_smoothing,
        defaults,
        size,
        env,
        waker,
        font_smoothing_override,
        respect_user_font_smoothing,
    });

    let mut hooks = RuntimeHooks::new(spec.view);
    hooks.on_key_capture = spec.on_key_capture;
    hooks.on_key_up_capture = spec.on_key_up_capture;
    core.set_has_on_key_up_capture(spec.on_key_up_capture.is_some());
    hooks.on_focus = spec.on_focus;
    hooks.on_mods = spec.on_mods;
    hooks.on_visibility = spec.on_visibility;
    hooks.on_network_change = spec.on_network_change;
    core.host.has_on_network_change = spec.on_network_change.is_some();
    hooks.on_clock_change = spec.on_clock_change;
    core.host.has_on_clock_change = spec.on_clock_change.is_some();
    hooks.on_frame_landed = spec.on_frame_landed.as_ref().map(|f| {
        let f = std::sync::Arc::clone(f);
        std::rc::Rc::new(move |s: &mut S, landed: crate::FrameLanded, tx: &mut Tx| f(s, landed, tx)) as crate::app::OnFrameLanded<S>
    });
    core.host.has_on_frame_landed = hooks.on_frame_landed.is_some();
    hooks.on_ime = spec.on_ime;
    hooks.on_back_gesture = spec.on_back_gesture;
    hooks.turn_scope = turn_scope;

    (core, hooks)
}

/// Builds a [`SharedRuntime<S>`] for a shared secondary window described by `spec`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn shared_runtime_for_spec<S: 'static>(
    spec: &SharedWindowSpec<S>,
    shared: Rc<SharedState<S>>,
    size: (f32, f32),
    env: Env,
    waker: Waker,
    font_smoothing_override: Option<crate::FontSmoothing>,
    respect_user_font_smoothing: bool,
) -> SharedRuntime<S> {
    let defaults = shared.defaults();
    let (core, hooks) = shared_window_parts(
        spec,
        &defaults,
        shared.turn_scope(),
        size,
        env,
        waker.clone(),
        font_smoothing_override,
        respect_user_font_smoothing,
    );
    let peer = shared.subscribe(waker);
    SharedRuntime::new(core, shared, peer, spec.poll, spec.on_key, hooks)
}

#[cfg(test)]
mod tests;