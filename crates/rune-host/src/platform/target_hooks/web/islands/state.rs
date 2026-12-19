//! Single-threaded shared state cell (`SharedStateCell<S>`) and standalone-runtime targeted
//! island update draining, shared across a primary web app and its sibling [`WebIsland<S>`]s.

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::el::Tx;

static NEXT_GROUP_ID: AtomicU64 = AtomicU64::new(1);

#[doc(hidden)] pub type MutateHook = Box<dyn Fn(u64)>;
#[doc(hidden)] pub type SharedPanicFallback<S> = Rc<dyn Fn(&S, &crate::PanicReport, &mut crate::Cx<S>) -> crate::El>;
#[doc(hidden)] pub type SharedOnPanic<S> = Rc<dyn Fn(&mut S, &crate::PanicReport, &mut Tx)>;

/// Single-threaded shared state cell owned by a primary web app and all of its shared-state
/// [`crate::WebIsland<S>`] canvases.
#[doc(hidden)] pub struct SharedStateCell<S: 'static> {
    group_id: u64,
    state: RefCell<Option<S>>,
    version: Cell<u64>,
    on_mutate: RefCell<Option<MutateHook>>,
    turn_scope: Cell<Option<crate::app::TurnScope<S>>>,
    #[doc(hidden)] pub recover_panics: Cell<bool>,
    #[doc(hidden)] pub capture_panic_location: Cell<bool>,
    #[doc(hidden)] pub panic_fallback: RefCell<Option<SharedPanicFallback<S>>>,
    #[doc(hidden)] pub on_panic: RefCell<Option<SharedOnPanic<S>>>,
}

impl<S: 'static> SharedStateCell<S> {
    #[doc(hidden)] pub fn new(state: S) -> Self {
        Self {
            group_id: NEXT_GROUP_ID.fetch_add(1, Ordering::Relaxed),
            state: RefCell::new(Some(state)),
            version: Cell::new(1),
            on_mutate: RefCell::new(None),
            turn_scope: Cell::new(None),
            recover_panics: Cell::new(false),
            capture_panic_location: Cell::new(false),
            panic_fallback: RefCell::new(None),
            on_panic: RefCell::new(None),
        }
    }

    #[doc(hidden)] pub fn set_turn_scope(&self, scope: Option<crate::app::TurnScope<S>>) {
        self.turn_scope.set(scope);
    }

    #[doc(hidden)] pub fn turn_scope(&self) -> Option<crate::app::TurnScope<S>> {
        self.turn_scope.get()
    }

    #[doc(hidden)] pub fn set_panic_policy(
        &self,
        recover: bool,
        capture_location: bool,
        fallback: Option<SharedPanicFallback<S>>,
        on_panic: Option<SharedOnPanic<S>>,
    ) {
        self.recover_panics.set(recover);
        self.capture_panic_location.set(capture_location);
        *self.panic_fallback.borrow_mut() = fallback;
        *self.on_panic.borrow_mut() = on_panic;
    }

    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn borrow(&self) -> Ref<'_, S> {
        Ref::map(self.state.borrow(), |opt| {
            opt.as_ref().expect("shared island state is currently lent")
        })
    }

    #[doc(hidden)] pub fn borrow_mut(&self) -> RefMut<'_, S> {
        RefMut::map(self.state.borrow_mut(), |opt| {
            opt.as_mut().expect("shared island state is currently lent")
        })
    }

    #[doc(hidden)] pub fn try_borrow_mut(&self) -> Option<RefMut<'_, S>> {
        let guard = self.state.try_borrow_mut().ok()?;
        RefMut::filter_map(guard, Option::as_mut).ok()
    }

    #[doc(hidden)] pub fn take_state(&self) -> S {
        self.state
            .borrow_mut()
            .take()
            .expect("shared island state is currently lent")
    }

    #[doc(hidden)] pub fn restore_state(&self, state: S) {
        *self.state.borrow_mut() = Some(state);
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub fn group_id(&self) -> u64 {
        self.group_id
    }

    #[doc(hidden)] pub fn version(&self) -> u64 {
        self.version.get()
    }

    /// Installs a host callback invoked whenever shared state `S` mutates so sibling islands
    /// sharing this group invalidate and schedule redraws.
    #[doc(hidden)] pub fn set_on_mutate(&self, f: impl Fn(u64) + 'static) {
        *self.on_mutate.borrow_mut() = Some(Box::new(f));
    }

    /// Records a mutation of `S`, increments the version counter, notifies the host, and returns
    /// the new version.
    #[doc(hidden)] pub fn bump(&self) -> u64 {
        let next = self.version.get().wrapping_add(1).max(1);
        self.version.set(next);
        let cb = self.on_mutate.borrow();
        if let Some(f) = cb.as_deref() {
            f(self.group_id);
        }
        next
    }
}

/// Drains queued `AppHandle::update_island` / `update_island_if` closures for `island_id` into a
/// standalone `Runtime<S>` (for independent islands running on `TypedWebApp<S>`) one at a time,
/// re-checking `is_alive` before each callback so a reentrant unmount cancels remaining updates.
/// Returns `(had_updates, any_changed)`.
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
fn drain_island_updates_with<S: 'static>(
    shared: &crate::app::Shared<S>,
    island_id: u64,
    is_alive: &dyn Fn() -> bool,
    mut apply: impl FnMut(crate::app::Update<S>) -> bool,
) -> (bool, bool) {
    if !is_alive() || shared.core.is_closed() {
        shared.purge_island_updates(island_id);
        return (false, false);
    }
    let budget = shared.island_update_len(island_id);
    if budget == 0 {
        return (false, false);
    }
    let mut had_updates = false;
    let mut any_changed = false;
    for _ in 0..budget {
        if !is_alive() || shared.core.is_closed() {
            shared.purge_island_updates(island_id);
            break;
        }
        let Some(update) = shared.pop_island_update(island_id) else {
            break;
        };
        had_updates = true;
        any_changed |= apply(update);
    }
    if !is_alive() || shared.core.is_closed() {
        shared.purge_island_updates(island_id);
    }
    (had_updates, any_changed)
}

#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn drain_runtime_island_updates_checked<S: 'static>(
    rt: &mut crate::Runtime<S>,
    shared: &crate::app::Shared<S>,
    island_id: u64,
    is_alive: &dyn Fn() -> bool,
) -> (bool, bool) {
    drain_island_updates_with(shared, island_id, is_alive, |update| rt.update_if(update))
}

#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn drain_split_runtime_island_updates_checked<S: 'static>(
    rt: &mut crate::runtime::shared_state::SplitRuntime<S>,
    shared: &crate::app::Shared<S>,
    island_id: u64,
    is_alive: &dyn Fn() -> bool,
) -> (bool, bool) {
    drain_island_updates_with(shared, island_id, is_alive, |update| rt.update_if(update))
}
