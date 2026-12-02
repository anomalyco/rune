//! Host-testable lifetime gate and reentrant event pump for `RuneView`.
//!
//! Compiled on iOS and on every host test target so cross-thread wake liveness, monotonic
//! teardown phases (`Live -> Destroying -> Deallocating`), and FIFO reentrant event deferral
//! (for `rune_ios_view_destroy` or `didMoveToWindow` firing inside an active frame or focus
//! callback) are verified off-device.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};

use super::machine::Event;

const PHASE_LIVE: u8 = 0;
const PHASE_DESTROYING: u8 = 1;
const PHASE_DEALLOCATING: u8 = 2;

/// Monotonic atomic lifecycle gate shared across threads for one `RuneView`.
///
/// Transitions only advance forward:
/// - `Live` (`0`): normal operation; queued wakes and strong retains are both allowed.
/// - `Destroying` (`1`): `Event::Destroy` has been accepted or deferred; async wakes, timers,
///   display-link ticks, and notification observers are blocked immediately so teardown cannot
///   re-enter, while UIKit overrides may still safely retain the `UIView` until `dealloc`.
/// - `Deallocating` (`2`): Objective-C `dealloc` has begun; neither wakes nor `objc_retain`
///   are allowed, preventing resurrection of a deallocating object.
pub(crate) struct ViewGate {
    phase: AtomicU8,
}

impl Default for ViewGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewGate {
    pub(crate) const fn new() -> Self {
        Self {
            phase: AtomicU8::new(PHASE_LIVE),
        }
    }

    /// Returns `true` while the view has not entered teardown (`Destroy` or `dealloc`).
    #[inline]
    pub(crate) fn is_wake_alive(&self) -> bool {
        self.phase.load(Ordering::Acquire) == PHASE_LIVE
    }

    /// Returns `true` while it is safe to call `objc_retain` on the view (before `dealloc`).
    #[inline]
    pub(crate) fn can_retain(&self) -> bool {
        self.phase.load(Ordering::Acquire) < PHASE_DEALLOCATING
    }

    /// Marks teardown started (`Destroy` accepted or deferred). Never downgrades `Deallocating`.
    #[inline]
    pub(crate) fn mark_destroying(&self) {
        self.phase.fetch_max(PHASE_DESTROYING, Ordering::AcqRel);
    }

    /// Marks Objective-C `dealloc` started, blocking both wakes and any further `objc_retain`.
    #[inline]
    pub(crate) fn mark_deallocating(&self) {
        self.phase.fetch_max(PHASE_DEALLOCATING, Ordering::AcqRel);
    }
}

/// Single-threaded reentrant event queue for `RuneView`.
///
/// When an app callback (`on_ready`, focus loss, touch handler, or a synchronous UIKit hook)
/// re-enters `step_view` while an outer event holds a mutable borrow of `ViewInner`, the nested
/// event is queued in FIFO order and drained by the active outer call once the current event
/// finishes, instead of panicking on a `RefCell` double-borrow or silently dropping teardown or
/// detach events.
#[derive(Default)]
pub(crate) struct EventPump {
    active: Cell<bool>,
    destroyed: Cell<bool>,
    destroy_queued: Cell<bool>,
    deferred: RefCell<VecDeque<Event>>,
}

struct ActiveGuard<'a> {
    active: &'a Cell<bool>,
    destroy_queued: &'a Cell<bool>,
    deferred: &'a RefCell<VecDeque<Event>>,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.active.set(false);
        // If `handle` unwound with deferred events still queued, drop them and allow a later
        // `Destroy` (for example from `dealloc`) to complete teardown.
        let mut deferred = self.deferred.borrow_mut();
        if !deferred.is_empty() {
            deferred.clear();
            self.destroy_queued.set(false);
        }
    }
}

impl EventPump {
    pub(crate) const fn new() -> Self {
        Self {
            active: Cell::new(false),
            destroyed: Cell::new(false),
            destroy_queued: Cell::new(false),
            deferred: RefCell::new(VecDeque::new()),
        }
    }

    /// Dispatches `event` immediately if idle, or defers it to the active outer dispatch if
    /// called reentrantly. Events arriving after `Event::Destroy` has been accepted are dropped.
    pub(crate) fn dispatch(&self, event: Event, mut handle: impl FnMut(Event)) {
        if self.destroyed.get() || self.destroy_queued.get() {
            return;
        }
        if self.active.get() {
            if matches!(event, Event::Destroy) {
                self.destroy_queued.set(true);
            }
            self.deferred.borrow_mut().push_back(event);
            return;
        }

        self.active.set(true);
        let _guard = ActiveGuard {
            active: &self.active,
            destroy_queued: &self.destroy_queued,
            deferred: &self.deferred,
        };

        let mut run = |ev: Event| {
            if self.destroyed.get() {
                return;
            }
            if matches!(ev, Event::Destroy) {
                self.destroyed.set(true);
                self.destroy_queued.set(false);
            }
            handle(ev);
        };

        run(event);
        loop {
            let next = self.deferred.borrow_mut().pop_front();
            let Some(next) = next else {
                break;
            };
            run(next);
        }
    }
}
