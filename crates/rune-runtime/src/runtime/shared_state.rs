//! Single-threaded UI-thread shared state for multiple native/headless windows over one `S`.
//!
//! A primary window starts as `HostRuntime::Owned` with zero overhead and promotes to
//! `HostRuntime::Shared` on demand (at startup when [`App::shared_window`](crate::App::shared_window)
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


use super::api::TurnScope;
#[doc(hidden)] pub use super::core_prefix::split::SplitRuntime;
use super::{AppDriver, AppRefMut, KeyEvent, Runtime, RuntimeCore, RuntimeHooks, Tx, Waker};

struct SharedPeer {
    #[doc(hidden)] pub id: u64,
    waker: Waker,
}

/// Non-generic coordination core behind [`SharedState<S>`]: revision counter, peer waker registry,
/// and inherited host-supplied window defaults (type-erased so this module stays free of app/GPU
/// types).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct SharedStateCore {
    revision: Cell<u64>,
    peers: RefCell<Vec<SharedPeer>>,
    next_peer_id: Cell<u64>,
    defaults: RefCell<Option<Box<dyn Any>>>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl SharedStateCore {
    #[inline(never)]
    #[doc(hidden)] pub fn new() -> Rc<Self> {
        Rc::new(Self {
            revision: Cell::new(0),
            peers: RefCell::new(Vec::new()),
            next_peer_id: Cell::new(1),
            defaults: RefCell::new(None),
        })
    }

    #[inline(never)]
    fn set_defaults_any(&self, defaults: Box<dyn Any>) {
        let prev = self.defaults.borrow_mut().replace(defaults);
        drop(prev);
    }

    #[inline(never)]
    fn defaults_clone<D: Clone + Default + 'static>(&self) -> D {
        let cloned = {
            let guard = self.defaults.borrow();
            guard.as_deref().map(|any| {
                any.downcast_ref::<D>()
                    .expect("shared-state defaults type mismatch")
                    .clone()
            })
        };
        cloned.unwrap_or_default()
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
            core.commit.note_state_mutated();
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
#[doc(hidden)] pub fn catch_unwind_erased(run: &mut dyn FnMut()) -> Option<Box<dyn Any + Send>> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).err()
}

/// Delivers a caught panic from a turn-scope hook into `RuntimeCore::handle_caught_panic`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn report_caught_update_panic(
    core: &mut RuntimeCore,
    driver: &mut dyn AppDriver,
    payload: &mut Option<Box<dyn Any + Send>>,
) {
    if let Some(payload) = payload.take() {
        core.handle_caught_panic(driver, crate::PanicPhase::Update, payload);
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
trait UpdateTarget {
    fn view(&self) -> &dyn super::ViewDriver;
    fn driver_mut(&mut self) -> &mut dyn AppDriver;
    fn run(&mut self, tx: &mut Tx) -> bool;
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct AppUpdateAdapter<'a, 'b, 'f, S: 'static> {
    app: &'a mut AppRefMut<'b, S>,
    f: &'a mut (dyn FnMut(&mut S, &mut Tx) -> bool + 'f),
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl<S: 'static> UpdateTarget for AppUpdateAdapter<'_, '_, '_, S> {
    fn view(&self) -> &dyn super::ViewDriver { self.app }
    fn driver_mut(&mut self) -> &mut dyn AppDriver { self.app }
    fn run(&mut self, tx: &mut Tx) -> bool { (self.f)(self.app.state, tx) }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline(never)]
fn run_update_unscoped(
    core: &mut RuntimeCore,
    target: &mut dyn UpdateTarget,
    ordered: bool,
) -> (bool, Option<NonZeroU64>) {
    let _wd_phase = crate::runtime::watchdog::enter_phase(crate::runtime::watchdog::UiPhase::Update);
    let (mut one, stall) = core.begin_update(target.view());
    if core.panic_recovery_enabled() {
        let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
            core.panic_location_capture_enabled(),
        );
        let mut changed = false;
        match catch_unwind_erased(&mut || {
            changed = target.run(&mut one);
        }) {
            None => core.finish_update(target.driver_mut(), stall, one, changed, ordered),
            Some(payload) => finish_shared_update_panic(core, target.driver_mut(), one, stall, payload),
        }
    } else {
        let changed = target.run(&mut one);
        core.finish_update(target.driver_mut(), stall, one, changed, ordered)
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn update_app_unscoped_dyn<S: 'static>(
    core: &mut RuntimeCore,
    app: &mut AppRefMut<'_, S>,
    f: &mut dyn FnMut(&mut S, &mut Tx) -> bool,
    ordered: bool,
) -> (bool, Option<NonZeroU64>) {
    run_update_unscoped(core, &mut AppUpdateAdapter { app, f }, ordered)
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
#[doc(hidden)] pub struct SharedState<S: 'static> {
    #[doc(hidden)] pub core: Rc<SharedStateCore>,
    #[doc(hidden)] pub state: RefCell<Option<S>>,
    #[doc(hidden)] pub turn_scope: Cell<Option<TurnScope<S>>>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl<S: 'static> SharedState<S> {
    /// Creates an empty late-bound slot populated when the primary window runs `init`/`--scene`.
    #[inline]
    #[doc(hidden)] pub fn empty() -> Rc<Self> {
        Rc::new(Self {
            core: SharedStateCore::new(),
            state: RefCell::new(None),
            turn_scope: Cell::new(None),
        })
    }

    /// Creates a populated shared state slot for runtime promotion.
    #[inline]
    #[doc(hidden)] pub fn new(state: S) -> Rc<Self> {
        Rc::new(Self {
            core: SharedStateCore::new(),
            state: RefCell::new(Some(state)),
            turn_scope: Cell::new(None),
        })
    }

    /// Installs the initialized primary state into a late-bound slot.
    #[inline]
    #[doc(hidden)] pub fn install(&self, state: S) {
        *self.state.borrow_mut() = Some(state);
    }

    /// Stores type-erased host-level window defaults inherited by shared secondary windows.
    #[inline]
    #[doc(hidden)] pub fn set_defaults_any(&self, defaults: Box<dyn Any>) {
        self.core.set_defaults_any(defaults);
    }

    /// Clones the stored host-level window defaults as `D`, or returns `D::default()` when unset.
    #[inline]
    #[doc(hidden)] pub fn defaults_clone<D: Clone + Default + 'static>(&self) -> D {
        self.core.defaults_clone()
    }

    #[inline]
    #[doc(hidden)] pub fn set_turn_scope(&self, scope: Option<TurnScope<S>>) {
        self.turn_scope.set(scope);
    }

    #[inline]
    #[doc(hidden)] pub fn turn_scope(&self) -> Option<TurnScope<S>> {
        self.turn_scope.get()
    }

    #[inline]
    #[doc(hidden)] pub fn revision(&self) -> u64 {
        self.core.revision()
    }

    #[inline]
    #[doc(hidden)] pub fn subscribe(&self, waker: Waker) -> PeerSubscription {
        self.core.subscribe(waker)
    }

    #[inline]
    #[doc(hidden)] pub fn update_peer_waker(&self, id: u64, waker: Waker) {
        self.core.update_peer_waker(id, waker);
    }

    #[inline]
    #[doc(hidden)] pub fn borrow(&self) -> Ref<'_, S> {
        Ref::map(self.state.borrow(), |opt| {
            opt.as_ref().expect("shared app state is not initialized")
        })
    }

    #[inline]
    #[doc(hidden)] pub fn borrow_mut(&self) -> RefMut<'_, S> {
        RefMut::map(self.state.borrow_mut(), |opt| {
            opt.as_mut().expect("shared app state is not initialized")
        })
    }

    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn take_state_for_init(&self) -> S {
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
#[doc(hidden)] pub struct PeerSubscription {
    #[doc(hidden)] pub id: u64,
    #[doc(hidden)] pub shared: Weak<SharedStateCore>,
}

impl PeerSubscription {
    #[inline]
    #[doc(hidden)] pub fn id(&self) -> u64 {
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

/// Drops a boxed [`RuntimeCore`] slot inside one non-generic, non-inlined function so generic
/// owners ([`CoreSlot`], [`SharedRuntime<S>`], [`SplitRuntime<S>`], `SharedIslandRuntime<S>`)
/// share a single copy of `RuntimeCore`'s field drop glue across all state types `S` and codegen
/// units.
#[cold]
#[inline(never)]
fn drop_boxed_core(slot: Option<Box<Option<RuntimeCore>>>) {
    drop(slot);
}

/// Drops a live [`RuntimeCore`] in place inside one non-generic, non-inlined function when
/// [`CoreSlot::put`] overwrites an occupied slot, retaining its backing heap box.
#[cold]
#[inline(never)]
fn clear_core(slot: &mut Option<RuntimeCore>) {
    *slot = None;
}

/// One window's retained tree, held in `Option<Box<Option<RuntimeCore>>>` so dropping a generic
/// owner clears the outer null-pointer niche and forwards teardown to [`drop_boxed_core`] instead
/// of duplicating `RuntimeCore`'s drop glue per `S`. Temporary lends empty only the inner
/// `Option<RuntimeCore>`, retaining the heap allocation across [`Self::take`] / [`Self::put`]
/// without reallocating. It derefs to the tree, so a host that holds a window keeps reading
/// `window.core.…`, and builds no placeholder `RuntimeCore` (and no `TextSystem`) while lent.
#[doc(hidden)] pub struct CoreSlot(Option<Box<Option<RuntimeCore>>>);

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl CoreSlot {
    #[inline(never)]
    #[doc(hidden)] pub fn new(core: RuntimeCore) -> Self {
        Self(Some(Box::new(Some(core))))
    }

    /// Moves a heap-allocated [`RuntimeCore`] into a new slot inside one non-generic frame so
    /// generic callers (such as [`SplitRuntime::from_boxed_runtime`]) do not place `RuntimeCore`
    /// on `S`-generic stack frames.
    #[inline(never)]
    #[doc(hidden)] pub fn from_boxed(core: Box<RuntimeCore>) -> Self {
        Self(Some(Box::new(Some(*core))))
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_some(&self) -> bool {
        self.as_ref().is_some()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_none(&self) -> bool {
        self.as_ref().is_none()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn as_ref(&self) -> Option<&RuntimeCore> {
        self.0.as_deref().and_then(Option::as_ref)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn as_mut(&mut self) -> Option<&mut RuntimeCore> {
        self.0.as_deref_mut().and_then(Option::as_mut)
    }

    /// Moves the tree into a temporary `Runtime<S>` while retaining its heap allocation;
    /// [`Self::put`] hands it back into the same box.
    #[inline(always)]
    #[doc(hidden)] pub fn take(&mut self) -> RuntimeCore {
        self.try_take().expect("shared runtime core is already lent")
    }

    /// Takes the tree if present, returning `None` while already lent and retaining its heap
    /// allocation for the subsequent [`Self::put`].
    #[inline(always)]
    #[doc(hidden)] pub fn try_take(&mut self) -> Option<RuntimeCore> {
        self.0.as_deref_mut().and_then(Option::take)
    }

    /// Restores `core` into the retained heap box without reallocating; if the slot is already
    /// occupied, drops the previous [`RuntimeCore`] in place via [`clear_core`] and reuses the
    /// same allocation.
    #[inline(never)]
    #[doc(hidden)] pub fn put(&mut self, core: RuntimeCore) {
        if let Some(slot) = self.0.as_deref_mut() {
            if slot.is_some() {
                clear_core(slot);
            }
            *slot = Some(core);
        } else {
            self.0 = Some(Box::new(Some(core)));
        }
    }
}

impl Drop for CoreSlot {
    #[inline(always)]
    fn drop(&mut self) {
        drop_boxed_core(self.0.take());
    }
}

impl std::ops::Deref for CoreSlot {
    type Target = RuntimeCore;
    #[inline(always)]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn deref(&self) -> &RuntimeCore {
        self.as_ref().expect("shared runtime core is lent to a temporary Runtime<S>")
    }
}

impl std::ops::DerefMut for CoreSlot {
    #[inline(always)]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn deref_mut(&mut self) -> &mut RuntimeCore {
        self.as_mut().expect("shared runtime core is lent to a temporary Runtime<S>")
    }
}

/// One window's retained tree, hooks, and subscription to a shared [`SharedState<S>`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct SharedRuntime<S: 'static> {
    #[doc(hidden)] pub core: CoreSlot,
    #[doc(hidden)] pub shared: Rc<SharedState<S>>,
    #[doc(hidden)] pub peer: PeerSubscription,
    #[doc(hidden)] pub seen_revision: Cell<u64>,
    #[doc(hidden)] pub poll: Option<fn(&mut S, f64, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_key: Option<fn(&mut S, &KeyEvent, &mut Tx) -> bool>,
    /// `Some` except while lent to a temporary `Runtime<S>`, as the tree is.
    hooks: Option<RuntimeHooks<S>>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl<S: 'static> SharedRuntime<S> {
    #[doc(hidden)] pub fn new(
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
    #[doc(hidden)] pub fn core(&self) -> &RuntimeCore {
        &self.core
    }

    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn has_on_back_gesture(&self) -> bool {
        self.hooks.as_ref().is_some_and(|h| h.on_back_gesture.is_some())
    }

    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn has_on_shake(&self) -> bool {
        self.hooks.as_ref().is_some_and(|h| h.on_shake.is_some())
    }

    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn has_on_screenshot(&self) -> bool {
        self.hooks.as_ref().is_some_and(|h| h.on_screenshot.is_some())
    }

    /// This window's retained tree. Panics while [`Self::with_runtime_temporarily_dyn`] has lent it.
    #[inline(always)]
    #[doc(hidden)] pub fn core_mut(&mut self) -> &mut RuntimeCore {
        &mut self.core
    }

    /// The tree, the shared state, and the hooks a driver needs, borrowed at once.
    #[inline(always)]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn parts_mut(&mut self) -> (&mut RuntimeCore, RefMut<'_, S>, &mut RuntimeHooks<S>) {
        let core = &mut *self.core;
        let hooks = self.hooks.as_mut().expect("shared runtime hooks are lent to a temporary Runtime<S>");
        (core, self.shared.borrow_mut(), hooks)
    }

    #[inline]
    #[doc(hidden)] pub fn is_shared_stale(&self) -> bool {
        self.seen_revision.get() != self.shared.revision()
    }

    #[inline]
    #[doc(hidden)] pub fn sync_shared_revision(&mut self) -> bool {
        self.shared.core.sync_revision(&self.seen_revision, &mut self.core)
    }

    #[inline]
    #[doc(hidden)] pub fn note_mutated(&mut self, mutated: bool) {
        self.shared.core.note_mutated(self.peer.id(), &self.seen_revision, mutated);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    #[doc(hidden)] pub fn take_turn_scope(&mut self) -> Option<TurnScope<S>> {
        self.hooks.as_mut().and_then(|h| h.turn_scope.take())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn in_turn_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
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
        run_in_turn_scope_cold(&mut SharedTurnScopeHost { rt: self, scope, f });
    }

    #[inline(never)]
    fn with_app_unscoped(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut AppRefMut<'_, S>)) {
        self.sync_shared_revision();
        let (poll, on_key) = (self.poll, self.on_key);
        let mut mutated = false;
        {
            let (core, mut state, hooks) = self.parts_mut();
            let mut app = AppRefMut {
                state: &mut *state,
                poll,
                on_key,
                hooks,
                state_mutated: Some(&mut mutated),
            };
            f(core, &mut app);
        }
        self.note_mutated(mutated);
    }

    #[inline(never)]
    #[doc(hidden)] pub fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.in_turn_scope(|rt| rt.with_driver_unscoped(f));
    }

    #[inline(never)]
    fn with_driver_unscoped(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.with_app_unscoped(&mut |core, app| f(core, app));
    }

    #[inline(never)]
    #[doc(hidden)] pub fn update_inner_dyn(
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
        let mut out = (false, None);
        self.with_app_unscoped(&mut |core, app| {
            out = update_app_unscoped_dyn(core, app, f, ordered);
        });
        out
    }

    /// Temporarily reassembles a `Runtime<S>` for APIs that require `&mut Runtime<S>`
    /// (`Compositor<S>`, `App::on_frame_drawn`) and restores `core`, `hooks`, and `state`
    /// even if `f` unwinds.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn with_runtime_temporarily<R>(&mut self, f: impl FnOnce(&mut Runtime<S>) -> R) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.with_runtime_temporarily_dyn(&mut |rt| {
            out = Some(f.take().unwrap()(rt));
        });
        out.unwrap()
    }

    #[inline(never)]
    #[doc(hidden)] pub fn with_runtime_temporarily_dyn(&mut self, f: &mut dyn FnMut(&mut Runtime<S>)) {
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
        assert!(self.core.is_some() && self.hooks.is_some(), "shared runtime is already lent");
        let state = self.shared.take_state();
        let core = self.core.take();
        let hooks = self.hooks.take().expect("shared runtime hooks are already lent");
        let rt = Runtime::from_parts(core, state, self.poll, self.on_key, hooks);
        let mut guard = Guard { slot: self, rt: Some(rt) };
        guard.rt.as_mut().expect("temporary runtime present").in_turn_scope(f);
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
trait TurnScopeHost {
    fn panic_capture_location(&self) -> Option<bool>;
    fn window_key_rc(&self) -> Option<Rc<str>>;
    fn set_open(&mut self, open: bool);
    fn invoke(&mut self, key: Option<&str>, enter: bool);
    fn with_driver_unscoped(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));
    fn run_body(&mut self);
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct SharedTurnScopeHost<'a, 'f, S: 'static> {
    rt: &'a mut SharedRuntime<S>,
    scope: TurnScope<S>,
    f: &'a mut (dyn FnMut(&mut SharedRuntime<S>) + 'f),
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl<S: 'static> TurnScopeHost for SharedTurnScopeHost<'_, '_, S> {
    fn panic_capture_location(&self) -> Option<bool> {
        self.rt.core.panic_recovery_enabled().then(|| self.rt.core.panic_location_capture_enabled())
    }
    fn window_key_rc(&self) -> Option<Rc<str>> { self.rt.core.window_key_rc() }
    fn set_open(&mut self, open: bool) {
        if let Some(h) = self.rt.hooks.as_mut() { h.turn_scope_open = open; }
    }
    fn invoke(&mut self, key: Option<&str>, enter: bool) {
        let mut state = self.rt.shared.borrow_mut();
        if enter { self.scope.enter(&mut state, key); } else { self.scope.leave(&mut state, key); }
    }
    fn with_driver_unscoped(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_driver_unscoped(f);
    }
    fn run_body(&mut self) { (self.f)(self.rt); }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl dyn TurnScopeHost + '_ {
    #[cold]
    #[inline(never)]
    fn run_hook(&mut self, key: Option<&str>, enter: bool) {
        if let Some(capture_loc) = self.panic_capture_location() {
            let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(capture_loc);
            let mut payload = catch_unwind_erased(&mut || self.invoke(key, enter));
            if payload.is_some() {
                self.with_driver_unscoped(&mut |core, driver| {
                    report_caught_update_panic(core, driver, &mut payload);
                });
            }
        } else {
            self.invoke(key, enter);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[cold]
#[inline(never)]
fn run_in_turn_scope_cold(host: &mut dyn TurnScopeHost) {
    let key = host.window_key_rc();
    host.run_hook(key.as_deref(), true);
    struct Guard<'a> {
        host: &'a mut dyn TurnScopeHost,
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
