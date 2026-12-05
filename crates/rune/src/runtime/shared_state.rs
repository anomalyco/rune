//! Single-threaded UI-thread shared state for multiple native/headless windows over one `S`.
//!
//! A primary window starts as [`HostRuntime::Owned`] with zero overhead and promotes to
//! [`HostRuntime::Shared`] on demand (at startup when [`App::shared_window`](crate::App::shared_window)
//! is registered, or at runtime when [`Tx::open_shared_window`](crate::Tx::open_shared_window) or
//! [`AppHandle::open_shared_window`](crate::AppHandle::open_shared_window) runs).
//!
//! Every window sharing `S` owns its own [`RuntimeCore`] (retained tree, layout, scene, focus,
//! clocks, AccessKit tree) and subscribes to the shared [`SharedState<S>`] revision counter.
//! Whenever any window mutates `S`, [`SharedState::bump_and_wake_others`] bumps the revision and
//! wakes every other peer so all windows stay live-synced on the next frame.

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::num::NonZeroU64;
use std::rc::{Rc, Weak};

mod headless;
mod headless_lifecycle;
pub(crate) use headless::HeadlessSharedState;
pub(crate) use headless_lifecycle::HeadlessLifecycle;
#[cfg(test)]
#[path = "shared_state/turn_scope_tests.rs"]
mod turn_scope_tests;

use super::{AppDriver, AppRefMut, Env, KeyEvent, Runtime, RuntimeCore, RuntimeHooks, Tx, Waker};
use crate::SharedWindowSpec;
use crate::text::TextSystem;

/// App-level defaults inherited by shared secondary windows from the primary [`App<S>`](crate::App).
#[derive(Clone)]
pub(crate) struct SharedWindowDefaults {
    pub(crate) fonts: &'static [&'static [u8]],
    pub(crate) families: (&'static str, &'static str),
    pub(crate) emoji_family: Option<String>,
    pub(crate) font_smoothing: crate::FontSmoothing,
    pub(crate) srgb_blend: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) vsync: bool,
    pub(crate) wheel_glide: bool,
    pub(crate) wheel_curve: crate::WheelCurve,
    pub(crate) wheel_line: Option<f32>,
    pub(crate) trackpad_momentum: Option<bool>,
    pub(crate) in_window_popup_menus: bool,
    pub(crate) tab_visits_controls: bool,
    pub(crate) max_native_materials: usize,
    pub(crate) reveal_fps: f32,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) ambient_period: Option<std::time::Duration>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) unfocused_period: Option<std::time::Duration>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) prewarm_effects: crate::PrewarmEffects,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) gpu_loss_policy: crate::GpuLossPolicy,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) gpu_loss_latch: Option<std::sync::Arc<crate::render::loss_latch::GpuLossLatch>>,
    pub(crate) recover_panics: bool,
}

impl Default for SharedWindowDefaults {
    fn default() -> Self {
        Self {
            fonts: &[],
            families: ("", ""),
            emoji_family: None,
            font_smoothing: crate::FontSmoothing::default(),
            srgb_blend: true,
            vsync: true,
            wheel_glide: true,
            wheel_curve: crate::WheelCurve::Chromium,
            wheel_line: None,
            trackpad_momentum: None,
            in_window_popup_menus: false,
            tab_visits_controls: false,
            max_native_materials: crate::MAX_NATIVE_MATERIALS,
            reveal_fps: 0.0,
            ambient_period: None,
            unfocused_period: None,
            prewarm_effects: crate::PrewarmEffects::NONE,
            gpu_loss_policy: crate::GpuLossPolicy::Recover,
            #[cfg(not(target_arch = "wasm32"))]
            gpu_loss_latch: None,
            recover_panics: false,
        }
    }
}

impl SharedWindowDefaults {
    pub(crate) fn from_app<S: 'static>(app: &crate::App<S>) -> Self {
        Self {
            fonts: app.spec.fonts,
            families: app.spec.families,
            emoji_family: app.runtime.emoji_family.clone(),
            font_smoothing: app.runtime.font_smoothing,
            srgb_blend: app.runtime.srgb_blend,
            vsync: app.vsync,
            wheel_glide: app.runtime.wheel_glide,
            wheel_curve: app.runtime.wheel_curve,
            wheel_line: app.runtime.wheel_line,
            trackpad_momentum: app.runtime.trackpad_momentum,
            in_window_popup_menus: app.runtime.in_window_popup_menus,
            tab_visits_controls: app.runtime.tab_visits_controls,
            max_native_materials: app.runtime.max_native_materials,
            reveal_fps: app.runtime.reveal_fps,
            ambient_period: app.ambient_period,
            unfocused_period: app.unfocused_period,
            prewarm_effects: app.prewarm_effects,
            gpu_loss_policy: app.gpu_loss_policy,
            #[cfg(not(target_arch = "wasm32"))]
            gpu_loss_latch: app.gpu_loss_latch.clone(),
            recover_panics: app.runtime.recover_panics,
        }
    }
}

struct SharedPeer {
    id: u64,
    waker: Waker,
}

/// Single-threaded UI-thread owner of `S` shared across a primary window and its shared
/// secondary windows.
pub(crate) struct SharedState<S: 'static> {
    state: RefCell<Option<S>>,
    revision: Cell<u64>,
    peers: RefCell<Vec<SharedPeer>>,
    next_peer_id: Cell<u64>,
    defaults: RefCell<Option<SharedWindowDefaults>>,
    turn_scope: Cell<Option<crate::app::TurnScope<S>>>,
}

impl<S: 'static> SharedState<S> {
    /// Creates an empty late-bound slot populated when the primary window runs `init`/`--scene`.
    pub(crate) fn empty() -> Rc<Self> {
        Rc::new(Self {
            state: RefCell::new(None),
            revision: Cell::new(0),
            peers: RefCell::new(Vec::new()),
            next_peer_id: Cell::new(1),
            defaults: RefCell::new(None),
            turn_scope: Cell::new(None),
        })
    }

    /// Creates a populated shared state slot for runtime promotion.
    pub(crate) fn new(state: S) -> Rc<Self> {
        Rc::new(Self {
            state: RefCell::new(Some(state)),
            revision: Cell::new(0),
            peers: RefCell::new(Vec::new()),
            next_peer_id: Cell::new(1),
            defaults: RefCell::new(None),
            turn_scope: Cell::new(None),
        })
    }

    /// Installs the initialized primary state into a late-bound slot.
    pub(crate) fn install(&self, state: S) {
        *self.state.borrow_mut() = Some(state);
    }

    pub(crate) fn set_defaults(&self, defaults: SharedWindowDefaults) {
        *self.defaults.borrow_mut() = Some(defaults);
    }

    pub(crate) fn defaults(&self) -> SharedWindowDefaults {
        self.defaults.borrow().clone().unwrap_or_default()
    }

    pub(crate) fn set_turn_scope(&self, scope: Option<crate::app::TurnScope<S>>) {
        self.turn_scope.set(scope);
    }

    pub(crate) fn turn_scope(&self) -> Option<crate::app::TurnScope<S>> {
        self.turn_scope.get()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision.get()
    }

    pub(crate) fn subscribe(self: &Rc<Self>, waker: Waker) -> PeerSubscription<S> {
        let id = self.next_peer_id.get();
        self.next_peer_id.set(id + 1);
        self.peers.borrow_mut().push(SharedPeer { id, waker });
        PeerSubscription { id, shared: Rc::downgrade(self) }
    }

    pub(crate) fn update_peer_waker(&self, id: u64, waker: Waker) {
        if let Some(peer) = self.peers.borrow_mut().iter_mut().find(|p| p.id == id) {
            peer.waker = waker;
        }
    }

    /// Bumps the shared revision and wakes every subscribed window other than `origin_peer_id`.
    pub(crate) fn bump_and_wake_others(&self, origin_peer_id: u64) {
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

    pub(crate) fn borrow(&self) -> Ref<'_, S> {
        Ref::map(self.state.borrow(), |opt| {
            opt.as_ref().expect("shared app state is not initialized")
        })
    }

    pub(crate) fn borrow_mut(&self) -> RefMut<'_, S> {
        RefMut::map(self.state.borrow_mut(), |opt| {
            opt.as_mut().expect("shared app state is not initialized")
        })
    }

    #[cfg(any(target_os = "android", test))]
    pub(crate) fn take_state_for_init(&self) -> S {
        self.take_state()
    }

    fn take_state(&self) -> S {
        self.state
            .borrow_mut()
            .take()
            .expect("shared app state is currently lent or uninitialized")
    }

    fn restore_state(&self, state: S) {
        *self.state.borrow_mut() = Some(state);
    }
}

/// RAII subscription keeping one window registered in [`SharedState::peers`] until dropped.
pub(crate) struct PeerSubscription<S: 'static> {
    id: u64,
    shared: Weak<SharedState<S>>,
}

impl<S: 'static> PeerSubscription<S> {
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
}

impl<S: 'static> Drop for PeerSubscription<S> {
    fn drop(&mut self) {
        if let Some(shared) = self.shared.upgrade() {
            shared.peers.borrow_mut().retain(|p| p.id != self.id);
        }
    }
}

/// One window's retained tree, lent to a temporary `Runtime<S>` only for the synchronous
/// [`SharedRuntime::with_runtime_temporarily`]. It derefs to the tree, so a host that holds a
/// window keeps reading `window.core.…`, and unwraps to nothing only while lent: a lend moves
/// the tree out and back, so no placeholder `RuntimeCore` (and no `TextSystem`) is built.
pub(crate) struct CoreSlot(Option<RuntimeCore>);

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
    fn deref(&self) -> &RuntimeCore {
        self.0.as_ref().expect("shared runtime core is lent to a temporary Runtime<S>")
    }
}

impl std::ops::DerefMut for CoreSlot {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut RuntimeCore {
        self.0.as_mut().expect("shared runtime core is lent to a temporary Runtime<S>")
    }
}

/// One window's retained tree, hooks, and subscription to a shared [`SharedState<S>`].
pub(crate) struct SharedRuntime<S: 'static> {
    pub(crate) core: CoreSlot,
    pub(crate) shared: Rc<SharedState<S>>,
    pub(crate) peer: PeerSubscription<S>,
    pub(crate) seen_revision: Cell<u64>,
    pub(crate) poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    pub(crate) on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    /// `Some` except while lent to a temporary `Runtime<S>`, as the tree is.
    hooks: Option<RuntimeHooks<S>>,
}

impl<S: 'static> SharedRuntime<S> {
    pub(crate) fn new(
        mut core: RuntimeCore,
        shared: Rc<SharedState<S>>,
        peer: PeerSubscription<S>,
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

    /// This window's retained tree. Panics while [`Self::with_runtime_temporarily`] has lent it.
    #[inline(always)]
    pub(crate) fn core(&self) -> &RuntimeCore {
        &*self.core
    }

    /// This window's retained tree. Panics while [`Self::with_runtime_temporarily`] has lent it.
    #[inline(always)]
    pub(crate) fn core_mut(&mut self) -> &mut RuntimeCore {
        &mut *self.core
    }

    /// The tree, the shared state, and the hooks a driver needs, borrowed at once.
    #[inline(always)]
    fn parts_mut(&mut self) -> (&mut RuntimeCore, RefMut<'_, S>, &mut RuntimeHooks<S>) {
        let core = &mut *self.core;
        let hooks = self.hooks.as_mut().expect("shared runtime hooks are lent to a temporary Runtime<S>");
        (core, self.shared.borrow_mut(), hooks)
    }

    pub(crate) fn is_shared_stale(&self) -> bool {
        self.seen_revision.get() != self.shared.revision()
    }

    pub(crate) fn sync_shared_revision(&mut self) -> bool {
        let rev = self.shared.revision();
        if self.seen_revision.get() != rev {
            self.seen_revision.set(rev);
            self.core_mut().commit.dirty = true;
            true
        } else {
            false
        }
    }

    fn note_mutated(&mut self, mutated: bool) {
        if mutated {
            self.shared.bump_and_wake_others(self.peer.id());
            self.seen_revision.set(self.shared.revision());
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn take_turn_scope(&mut self) -> Option<crate::app::TurnScope<S>> {
        self.hooks.as_mut().and_then(|h| h.turn_scope.take())
    }

    #[inline(always)]
    fn in_turn_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.hooks.as_ref().is_none_or(|h| h.turn_scope.is_none() || h.turn_scope_open) {
            return f(self);
        }
        self.in_turn_scope_cold(f)
    }

    #[cold]
    fn in_turn_scope_cold<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let Some(scope) = self.hooks.as_ref().and_then(|h| h.turn_scope) else { return f(self); };
        let key = self.core.window_key_rc();
        self.run_turn_scope_hook(scope, key.as_deref(), true);
        struct Guard<'a, S: 'static> {
            rt: &'a mut SharedRuntime<S>,
            scope: crate::app::TurnScope<S>,
            key: Option<Rc<str>>,
        }
        impl<S: 'static> Drop for Guard<'_, S> {
            fn drop(&mut self) {
                if let Some(h) = self.rt.hooks.as_mut() { h.turn_scope_open = false; }
                self.rt.run_turn_scope_hook(self.scope, self.key.as_deref(), false);
            }
        }
        if let Some(h) = self.hooks.as_mut() { h.turn_scope_open = true; }
        let guard = Guard { rt: self, scope, key };
        f(guard.rt)
    }

    fn run_turn_scope_hook(&mut self, scope: crate::app::TurnScope<S>, key: Option<&str>, enter: bool) {
        let invoke = |state: &mut S| if enter { scope.enter(state, key) } else { scope.leave(state, key) };
        if self.core.panic_recovery_enabled() {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| invoke(&mut *self.shared.borrow_mut())));
            if let Err(payload) = res {
                let mut payload = Some(payload);
                self.with_driver_unscoped(&mut |core, driver| {
                    if let Some(p) = payload.take() { core.handle_caught_panic(driver, crate::PanicPhase::Update, p); }
                });
            }
        } else {
            invoke(&mut *self.shared.borrow_mut());
        }
    }

    pub(crate) fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.in_turn_scope(|rt| rt.with_driver_unscoped(f));
    }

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

    pub(crate) fn update(&mut self, f: impl FnOnce(&mut S, &mut Tx)) {
        let _ = self.update_inner(move |s, tx| {
            f(s, tx);
            true
        }, false);
    }

    pub(crate) fn update_if(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> bool {
        self.update_inner(f, false).0
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn update_if_ordered(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> (bool, Option<NonZeroU64>) {
        self.update_inner(f, true)
    }

    fn update_inner(
        &mut self,
        f: impl FnOnce(&mut S, &mut Tx) -> bool,
        ordered: bool,
    ) -> (bool, Option<NonZeroU64>) {
        self.in_turn_scope(|rt| rt.update_inner_unscoped(f, ordered))
    }

    fn update_inner_unscoped(
        &mut self,
        f: impl FnOnce(&mut S, &mut Tx) -> bool,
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
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(app.state, &mut one))) {
                    Ok(changed) => core.finish_update(&mut app, stall, one, changed, ordered),
                    Err(payload) => {
                        drop(one);
                        stall.end_named("an `update` closure");
                        core.handle_caught_panic(&mut app, crate::PanicPhase::Update, payload);
                        (true, None)
                    }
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
    pub(crate) fn with_runtime_temporarily<R>(&mut self, f: impl FnOnce(&mut Runtime<S>) -> R) -> R {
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
        guard.rt.as_mut().expect("temporary runtime present").in_turn_scope(f)
    }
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
    let text = TextSystem::for_window(defaults.fonts, defaults.families);
    let mut core = RuntimeCore::new(size, env, text);
    core.motion.enable_motion_needs_cause();
    core.set_window_key(Some(&spec.key));
    core.host.window_title.start(&spec.title);
    core.set_system_contrast(crate::platform::preferences::contrast_preset());
    core.set_system_increased_contrast(crate::platform::preferences::increased_contrast_preset());
    core.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency_preset());
    if let Some(text_scale) = crate::platform::text_scale::preset() {
        core.set_system_text_scale(text_scale);
    }
    core.set_live_waker(waker.clone());
    #[cfg(feature = "hot")]
    if crate::hot::enabled() {
        core.frame.set_hot(crate::hot::Session::connect(waker));
    }
    #[cfg(not(feature = "hot"))]
    let _ = waker;
    core.set_srgb_blend(spec.srgb_blend.unwrap_or(defaults.srgb_blend));
    let smoothing = font_smoothing_override
        .or(spec.font_smoothing)
        .unwrap_or(defaults.font_smoothing);
    core.set_respect_user_font_smoothing(respect_user_font_smoothing);
    core.set_font_smoothing(smoothing);
    if let Some(emoji) = defaults.emoji_family.as_deref() {
        core.set_emoji_family(Some(emoji));
    }
    core.set_wheel_glide(defaults.wheel_glide);
    core.set_wheel_curve(defaults.wheel_curve);
    core.set_wheel_line(defaults.wheel_line);
    if let Some(on) = defaults.trackpad_momentum {
        core.set_trackpad_momentum(on);
    }
    core.set_in_window_popup_menus(defaults.in_window_popup_menus);
    core.set_tab_visits_controls(defaults.tab_visits_controls);
    core.set_max_native_materials(defaults.max_native_materials);
    core.set_reveal_fps(defaults.reveal_fps);
    core.commit.panic.set_enabled(defaults.recover_panics);

    let mut hooks = RuntimeHooks::new(spec.view);
    hooks.on_key_capture = spec.on_key_capture;
    hooks.on_focus = spec.on_focus;
    hooks.on_mods = spec.on_mods;
    hooks.on_visibility = spec.on_visibility;
    hooks.on_ime = spec.on_ime;
    hooks.turn_scope = turn_scope;

    (core, hooks)
}

/// Builds a [`SharedRuntime<S>`] for a shared secondary window described by `spec`.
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

/// Host-side runtime storage: either an owned, boxed [`Runtime<S>`] or a
/// [`SharedRuntime<S>`] borrowing a shared [`SharedState<S>`].
// `Owned` is boxed so the launch moves a pointer, not a runtime holding the app's state;
// `Shared` holds no state, so its size doesn't depend on the app.
#[allow(clippy::large_enum_variant)]
pub(crate) enum HostRuntime<S: 'static> {
    /// Boxed, so hosts move it as a pointer (`tooling::runtime_for_configured`).
    Owned(Box<Runtime<S>>),
    Shared(SharedRuntime<S>),
    #[doc(hidden)]
    Transitioning,
}

impl<S: 'static> From<Runtime<S>> for HostRuntime<S> {
    fn from(rt: Runtime<S>) -> Self {
        Self::Owned(Box::new(rt))
    }
}

impl<S: 'static> HostRuntime<S> {
    /// Installs `rt.state` into a late-bound `shared` slot (created by [`App::shared_window`])
    /// and returns a [`HostRuntime::Shared`] subscribed with `waker`.
    // The host's boxed runtime (`HostRuntime::Owned`), passed on as a pointer.
    #[allow(clippy::boxed_local)]
    pub(crate) fn from_owned_with_shared(
        rt: Box<Runtime<S>>,
        shared: Rc<SharedState<S>>,
        waker: Waker,
        defaults: SharedWindowDefaults,
    ) -> Self {
        let (core, state, poll, on_key, hooks) = rt.into_parts();
        shared.install(state);
        shared.set_defaults(defaults);
        shared.set_turn_scope(hooks.turn_scope);
        let peer = shared.subscribe(waker);
        Self::Shared(SharedRuntime::new(core, shared, peer, poll, on_key, hooks))
    }

    /// Promotes an owned runtime to shared on demand and returns its [`SharedState<S>`].
    pub(crate) fn promote_to_shared(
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
                    shared.set_defaults(d.clone());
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
    pub(crate) fn take_turn_scope(&mut self) -> Option<crate::app::TurnScope<S>> {
        match self {
            Self::Owned(rt) => rt.hooks.turn_scope.take(),
            Self::Shared(rt) => rt.take_turn_scope(),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_shared_turn_scope(&mut self, scope: crate::app::TurnScope<S>) {
        if let Self::Shared(rt) = self {
            rt.shared.set_turn_scope(Some(scope));
        }
    }

    pub(crate) fn core(&self) -> &RuntimeCore {
        match self {
            Self::Owned(rt) => rt.core(),
            Self::Shared(rt) => rt.core(),
            Self::Transitioning => unreachable!(),
        }
    }

    pub(crate) fn core_mut(&mut self) -> &mut RuntimeCore {
        match self {
            Self::Owned(rt) => rt.core_mut(),
            Self::Shared(rt) => rt.core_mut(),
            Self::Transitioning => unreachable!(),
        }
    }

    pub(crate) fn is_shared_stale(&self) -> bool {
        match self {
            Self::Owned(_) => false,
            Self::Shared(rt) => rt.is_shared_stale(),
            Self::Transitioning => unreachable!(),
        }
    }

    pub(crate) fn sync_shared_revision(&mut self) -> bool {
        match self {
            Self::Owned(_) => false,
            Self::Shared(rt) => rt.sync_shared_revision(),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn update_peer_waker(&mut self, waker: Waker) {
        if let Self::Shared(rt) = self {
            rt.shared.update_peer_waker(rt.peer.id(), waker);
        }
    }

    pub(crate) fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        match self {
            Self::Owned(rt) => rt.with_scoped_driver(|core, driver| f(core, driver)),
            Self::Shared(rt) => rt.with_driver(f),
            Self::Transitioning => unreachable!(),
        }
    }

    pub(crate) fn update(&mut self, f: impl FnOnce(&mut S, &mut Tx)) {
        match self {
            Self::Owned(rt) => rt.update(f),
            Self::Shared(rt) => rt.update(f),
            Self::Transitioning => unreachable!(),
        }
    }

    pub(crate) fn update_if(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> bool {
        match self {
            Self::Owned(rt) => rt.update_if(f),
            Self::Shared(rt) => rt.update_if(f),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn update_if_ordered(
        &mut self,
        f: impl FnOnce(&mut S, &mut Tx) -> bool,
    ) -> (bool, Option<NonZeroU64>) {
        match self {
            Self::Owned(rt) => rt.update_if_ordered(f),
            Self::Shared(rt) => rt.update_if_ordered(f),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_state_ref<R>(&self, f: impl FnOnce(&S) -> R) -> R {
        match self {
            Self::Owned(rt) => f(&rt.state),
            Self::Shared(rt) => {
                let state = rt.shared.borrow();
                f(&*state)
            }
            Self::Transitioning => unreachable!(),
        }
    }

    pub(crate) fn with_scoped_state_ref<R>(&mut self, f: impl FnOnce(&S) -> R) -> R {
        match self {
            Self::Owned(rt) => rt.in_turn_scope(|rt| f(&rt.state)),
            Self::Shared(rt) => rt.in_turn_scope(|rt| f(&*rt.shared.borrow())),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_state_mut<R>(&mut self, f: impl FnOnce(&mut S) -> R) -> R {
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
    pub(crate) fn text_idle_owed(&self) -> bool {
        Tx::prepare_owed::<S>()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn text_idle_turn(&mut self) -> bool {
        if Tx::prepare_owed::<S>() {
            self.with_runtime_mut(Runtime::text_idle_turn)
        } else {
            false
        }
    }

    pub(crate) fn with_runtime_mut<R>(&mut self, f: impl FnOnce(&mut Runtime<S>) -> R) -> R {
        match self {
            Self::Owned(rt) => rt.in_turn_scope(f),
            Self::Shared(rt) => rt.with_runtime_temporarily(f),
            Self::Transitioning => unreachable!(),
        }
    }

    /// Drains any pending shared window opens queued through [`Tx::open_shared_window`] or
    /// [`AppHandle::open_shared_window`], promoting this host to shared state if needed.
    pub(crate) fn take_pending_shared_windows(
        &mut self,
        waker: Waker,
        defaults: Option<&SharedWindowDefaults>,
        from_handle: Vec<(SharedWindowSpec<S>, crate::WindowHandle)>,
    ) -> Vec<crate::AnyWindowSpec> {
        let from_tx = std::mem::take(&mut self.core_mut().host.pending_shared_windows);
        if from_tx.is_empty() && from_handle.is_empty() {
            return Vec::new();
        }
        let mut specs: Vec<(SharedWindowSpec<S>, crate::WindowHandle)> = from_handle;
        for req in from_tx {
            let Some(boxed) = req.take() else { continue };
            match boxed.downcast::<(SharedWindowSpec<S>, crate::WindowHandle)>() {
                Ok(pair) => specs.push(*pair),
                Err(_) => {
                    #[cfg(debug_assertions)]
                    eprintln!(
                        "rune: Tx::open_shared_window state type mismatch (expected {})",
                        std::any::type_name::<S>()
                    );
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

    #[cfg(test)]
    pub(crate) fn as_owned(&self) -> &Runtime<S> {
        match self {
            Self::Owned(rt) => rt,
            Self::Shared(_) => panic!("expected owned Runtime<S>, found SharedRuntime<S>"),
            Self::Transitioning => unreachable!(),
        }
    }

    #[cfg(test)]
    pub(crate) fn as_owned_mut(&mut self) -> &mut Runtime<S> {
        match self {
            Self::Owned(rt) => rt,
            Self::Shared(_) => panic!("expected owned Runtime<S>, found SharedRuntime<S>"),
            Self::Transitioning => unreachable!(),
        }
    }
}

#[cfg(test)]
impl<S: 'static> std::ops::Deref for HostRuntime<S> {
    type Target = Runtime<S>;
    fn deref(&self) -> &Runtime<S> {
        self.as_owned()
    }
}

#[cfg(test)]
impl<S: 'static> std::ops::DerefMut for HostRuntime<S> {
    fn deref_mut(&mut self) -> &mut Runtime<S> {
        self.as_owned_mut()
    }
}

#[cfg(test)]
mod tests;
