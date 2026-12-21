//! Pure-Rust (`wasm-bindgen`-free) event queue, external-turn deferral counter, and focus-edge
//! deduplication for the Web windowing backend.
//!
//! Separating `staged_user_events` (written by `WebProxy::send_event`) from `ready_user_events`
//! (drained by `RunnerInner::drain_queued`) preserves the `queueMicrotask` delivery contract so a
//! synchronous DOM event cannot prematurely drain a freshly staged user wake on the same stack.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::rc::Rc;

/// Separates synchronous platform events (`events`), microtask-staged proxy user events
/// (`staged_user_events`), and promoted user events ready for dispatch (`ready_user_events`).
#[derive(Debug)]
pub(crate) struct TurnQueue<E, U> {
    events: VecDeque<E>,
    staged_user_events: VecDeque<U>,
    ready_user_events: VecDeque<U>,
}

impl<E, U> Default for TurnQueue<E, U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E, U> TurnQueue<E, U> {
    /// Creates an empty queue with no pending platform or user events.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            events: VecDeque::new(),
            staged_user_events: VecDeque::new(),
            ready_user_events: VecDeque::new(),
        }
    }

    /// Appends a platform event to the back of the synchronous event queue.
    #[inline]
    pub(crate) fn push_event(&mut self, event: E) {
        self.events.push_back(event);
    }

    /// Prepends a platform event ahead of already-queued platform events.
    #[inline]
    pub(crate) fn push_event_front(&mut self, event: E) {
        self.events.push_front(event);
    }

    /// Pops the next queued platform event in FIFO order.
    #[inline]
    pub(crate) fn pop_event(&mut self) -> Option<E> {
        self.events.pop_front()
    }

    /// Stages a proxy user event without exposing it to synchronous `pop_ready_user_event`
    /// drains until [`promote_staged_user_events`](Self::promote_staged_user_events) runs on the
    /// scheduled microtask.
    #[inline]
    pub(crate) fn stage_user_event(&mut self, event: U) {
        self.staged_user_events.push_back(event);
    }

    /// Promotes all staged user events into `ready_user_events` in FIFO order, returning how many
    /// events were promoted.
    pub(crate) fn promote_staged_user_events(&mut self) -> usize {
        let count = self.staged_user_events.len();
        if count == 0 {
            return 0;
        }
        if self.ready_user_events.is_empty() {
            std::mem::swap(&mut self.ready_user_events, &mut self.staged_user_events);
        } else {
            self.ready_user_events.append(&mut self.staged_user_events);
        }
        count
    }

    /// Pops the next promoted user event in FIFO order.
    #[inline]
    pub(crate) fn pop_ready_user_event(&mut self) -> Option<U> {
        self.ready_user_events.pop_front()
    }

    /// Returns `true` when at least one platform event or promoted user event is ready to drain.
    #[inline]
    pub(crate) fn has_ready_work(&self) -> bool {
        !self.events.is_empty() || !self.ready_user_events.is_empty()
    }

    /// Returns `true` when at least one staged user event is still waiting for a microtask.
    #[inline]
    pub(crate) fn has_staged_user_events(&self) -> bool {
        !self.staged_user_events.is_empty()
    }
}

struct DeferredWake {
    key: u64,
    hook: Box<dyn FnOnce()>,
}

thread_local! {
    static EXTERNAL_TURN_DEPTH: Cell<u32> = const { Cell::new(0) };
    static EXTERNAL_TURN_WAKE_HOOKS: RefCell<Vec<DeferredWake>> = const { RefCell::new(Vec::new()) };
}

/// Returns `true` when a synchronous wake must be deferred because the runner is already
/// dispatching a turn, inside an `EventBatchGuard`, or inside an external host callback turn.
#[inline]
pub(crate) const fn should_defer_sync_wake(
    dispatching: bool,
    batch_depth: u32,
    external_turn_depth: u32,
) -> bool {
    dispatching || batch_depth > 0 || external_turn_depth > 0
}

/// Maximum consecutive pending-drain callbacks scheduled via `window.queueMicrotask` before
/// yielding to a `setTimeout(..., 0)` macrotask so browser tasks (`fetch`, `IndexedDB`, `rAF`,
/// and DevTools evaluation) cannot be starved by synchronous re-wakes.
pub(crate) const MAX_CONSECUTIVE_MICROTASK_DRAINS: u8 = 4;

/// Scheduling lane selected for the next pending-drain callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DrainSchedule {
    /// Keep single-turn wake latency sub-millisecond inside the current microtask checkpoint.
    Microtask,
    /// Yield to the next browser macrotask after [`MAX_CONSECUTIVE_MICROTASK_DRAINS`] in a row.
    Macrotask,
}

/// Counts consecutive microtask drains so unbounded synchronous re-wakes yield to a macrotask.
#[derive(Debug, Default)]
pub(crate) struct MicrotaskDrainBudget {
    consecutive_microtasks: Cell<u8>,
}

impl MicrotaskDrainBudget {
    /// Selects the scheduling lane for a newly queued drain, incrementing the counter while below
    /// [`MAX_CONSECUTIVE_MICROTASK_DRAINS`] and yielding to [`DrainSchedule::Macrotask`] once the
    /// cap is reached.
    #[inline]
    pub(crate) fn next_schedule(&self) -> DrainSchedule {
        let count = self.consecutive_microtasks.get();
        if count < MAX_CONSECUTIVE_MICROTASK_DRAINS {
            self.consecutive_microtasks.set(count + 1);
            DrainSchedule::Microtask
        } else {
            DrainSchedule::Macrotask
        }
    }

    /// Resets the consecutive microtask counter once a macrotask starts or a drain completes with
    /// no follow-up drain scheduled.
    #[inline]
    pub(crate) fn reset(&self) {
        self.consecutive_microtasks.set(0);
    }
}

/// Updates `has_focus` to `next` and returns `true` only when the focus state actually changed.
#[inline]
pub(crate) fn dedup_focus_change(has_focus: &Cell<bool>, next: bool) -> bool {
    has_focus.replace(next) != next
}

/// Browser page-lifecycle events that reconcile per-canvas occlusion state on Web.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebVisibilitySource {
    /// `document` `visibilitychange` carrying `document.visibilityState === "visible"`.
    VisibilityChange { visible: bool },
    /// `document` `freeze` (page entering frozen state).
    Freeze,
    /// `document` `resume` carrying `document.visibilityState === "visible"`.
    Resume { visible: bool },
    /// `window` `pagehide` with `event.persisted == true` (entering BFCache).
    PageHidePersisted,
    /// `window` `pageshow` with `event.persisted == true` and `document.visibilityState === "visible"`.
    PageShowPersisted { visible: bool },
}

/// Resolves whether a browser page-lifecycle event should update canvas occlusion given the
/// runner's BFCache `suspended` flag, returning `Some(visible)` for [`WebOcclusionState::on_visibility`].
#[inline]
pub(crate) const fn resolve_web_visibility_event(
    suspended: bool,
    source: WebVisibilitySource,
) -> Option<bool> {
    match source {
        WebVisibilitySource::VisibilityChange { visible }
        | WebVisibilitySource::Resume { visible } => {
            if suspended { None } else { Some(visible) }
        }
        WebVisibilitySource::Freeze => {
            if suspended { None } else { Some(false) }
        }
        WebVisibilitySource::PageHidePersisted => Some(false),
        WebVisibilitySource::PageShowPersisted { visible } => Some(visible),
    }
}

/// Tracks `IntersectionObserver` overlap and the last emitted `WindowEvent::Occluded` edge for
/// one web canvas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WebOcclusionState {
    is_intersecting: Option<bool>,
    emitted_occluded: Option<bool>,
}

impl WebOcclusionState {
    #[inline]
    fn emit(&mut self, occluded: bool) -> Option<bool> {
        if self.emitted_occluded == Some(occluded) {
            None
        } else {
            self.emitted_occluded = Some(occluded);
            Some(occluded)
        }
    }

    /// Records an `IntersectionObserver` callback and returns any `Occluded(bool)` edge to emit.
    #[inline]
    pub(crate) fn on_intersection(&mut self, intersecting: bool, doc_visible: bool) -> Option<bool> {
        let prev = self.is_intersecting.replace(intersecting);
        if doc_visible && (prev != Some(intersecting) || (!intersecting && prev.is_none())) {
            self.emit(!intersecting)
        } else {
            None
        }
    }

    /// Records a page-visibility update (`visibilitychange`, `freeze`, `resume`, or persisted
    /// `pagehide`/`pageshow`) and returns any `Occluded(bool)` edge to emit.
    ///
    /// Balances hiding on `(visible = false, is_intersecting = None)` by emitting
    /// `Occluded(false)` on `(visible = true, is_intersecting = None)` only when the last emitted
    /// edge was `Occluded(true)`, while keeping confirmed offscreen canvases
    /// (`is_intersecting == Some(false)`) occluded.
    #[inline]
    pub(crate) fn on_visibility(&mut self, visible: bool) -> Option<bool> {
        let fire = matches!(
            (visible, self.is_intersecting),
            (false, Some(true) | None) | (true, Some(true))
        ) || (visible && self.is_intersecting.is_none() && self.emitted_occluded == Some(true));
        if fire { self.emit(!visible) } else { None }
    }
}

/// Returns the current nesting depth of active [`ExternalTurnGuard`] scopes on this thread.
#[inline]
pub(crate) fn external_turn_depth() -> u32 {
    EXTERNAL_TURN_DEPTH.with(Cell::get)
}

/// Registers a one-shot wake hook keyed by `key` (typically `RunnerCore::loop_id`) to run once
/// the outermost [`ExternalTurnGuard`] exits without unwinding.
///
/// Returns `false` if a hook for `key` is already registered or no external turn is active.
/// Registered hooks must only schedule asynchronous work (such as `queueMicrotask`) and must
/// never synchronously re-enter `ApplicationHandler`.
pub(crate) fn register_external_turn_wake_hook(
    key: u64,
    hook: impl FnOnce() + 'static,
) -> bool {
    if external_turn_depth() == 0 {
        debug_assert!(false, "deferred wake hook registered outside an external turn");
        return false;
    }
    let mut hook = Some(hook);
    let registered = EXTERNAL_TURN_WAKE_HOOKS.with(|cell| {
        let mut hooks = cell.borrow_mut();
        if hooks.iter().any(|entry| entry.key == key) {
            return false;
        }
        if let Some(cb) = hook.take() {
            hooks.push(DeferredWake { key, hook: Box::new(cb) });
        }
        true
    });
    drop(hook);
    registered
}

/// Thread-local, `!Send` RAII scope tracking an active external host/DOM callback turn.
#[derive(Debug)]
pub(crate) struct ExternalTurnGuard {
    _not_send: PhantomData<Rc<()>>,
}

/// Enters an external host/DOM callback turn on the current thread.
#[inline]
pub(crate) fn enter_external_turn() -> ExternalTurnGuard {
    EXTERNAL_TURN_DEPTH.with(|depth| depth.set(depth.get().saturating_add(1)));
    ExternalTurnGuard { _not_send: PhantomData }
}

impl Drop for ExternalTurnGuard {
    fn drop(&mut self) {
        let reached_zero = EXTERNAL_TURN_DEPTH
            .try_with(|depth| {
                let current = depth.get();
                debug_assert!(current > 0, "external turn depth underflow");
                let next = current.saturating_sub(1);
                depth.set(next);
                next == 0
            })
            .unwrap_or(false);
        if !reached_zero {
            return;
        }
        let hooks = EXTERNAL_TURN_WAKE_HOOKS
            .try_with(|cell| {
                let Ok(mut hooks) = cell.try_borrow_mut() else {
                    return Vec::new();
                };
                std::mem::take(&mut *hooks)
            })
            .unwrap_or_default();
        if std::thread::panicking() {
            drop(hooks);
            return;
        }
        for entry in hooks {
            (entry.hook)();
        }
    }
}
