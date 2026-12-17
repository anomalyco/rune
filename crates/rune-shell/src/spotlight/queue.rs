//! Serial FIFO queue and two-phase replacement state machine for asynchronous Spotlight
//! indexing operations.
//!
//! CoreSpotlight's `CSSearchableIndex` executes each `delete*` and `indexSearchableItems:` call
//! asynchronously. Without serialization, deleting a domain followed by indexing its replacement
//! items (or two back-to-back domain refreshes) can reorder or overlap inside `corespotlightd`.
//! [`SerialQueue`] keeps at most one platform step in flight at a time and advances
//! [`Op::ReplaceDomain`] from `DeleteDomain` to `Index` only after deletion succeeds.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use super::SpotlightError;

/// Asynchronous completion callback invoked once an operation finishes.
#[doc(hidden)] pub type Completion = Box<dyn FnOnce(Result<(), SpotlightError>) + Send + 'static>;

/// High-level Spotlight operation submitted to [`SerialQueue`].
#[doc(hidden)] pub enum Op<Items> {
    Index {
        items: Items,
        on_done: Completion,
    },
    DeleteIds {
        ids: Vec<String>,
        on_done: Completion,
    },
    DeleteDomain {
        domain: String,
        on_done: Completion,
    },
    DeleteAll {
        on_done: Completion,
    },
    ReplaceDomain {
        domain: String,
        /// `None` when the replacement item slice is empty (delete-only, no follow-up index).
        items: Option<Items>,
        on_done: Completion,
    },
}

/// One low-level platform operation emitted by [`SerialQueue`] for dispatch.
#[doc(hidden)] pub enum Step<Items> {
    Index(Items),
    DeleteIds(Vec<String>),
    DeleteDomain(String),
    DeleteAll,
}

enum Phase<Items> {
    /// Single-step operation (`Index`, `DeleteIds`, `DeleteDomain`, or `DeleteAll`).
    Single { on_done: Completion },
    /// Phase 1 of `ReplaceDomain`: domain deletion is in flight.
    ReplacingDelete { items: Option<Items>, on_done: Completion },
    /// Phase 2 of `ReplaceDomain`: deletion succeeded and replacement indexing is in flight.
    ReplacingIndex { on_done: Completion },
}

struct InFlight<Items> {
    step_id: u64,
    phase: Phase<Items>,
}

struct QueueState<Items> {
    next_step_id: u64,
    active: Option<InFlight<Items>>,
    pending: VecDeque<Op<Items>>,
}

struct StepCompletion<Items> {
    completed: Option<(Completion, Result<(), SpotlightError>)>,
    next: Option<(u64, Step<Items>)>,
}

impl<Items> StepCompletion<Items> {
    fn none() -> Self {
        Self { completed: None, next: None }
    }
}

impl<Items> QueueState<Items> {
    fn new() -> Self {
        Self { next_step_id: 0, active: None, pending: VecDeque::new() }
    }

    fn alloc_step_id(&mut self) -> u64 {
        self.next_step_id = self.next_step_id.wrapping_add(1);
        if self.next_step_id == 0 {
            self.next_step_id = 1;
        }
        self.next_step_id
    }

    fn activate(&mut self, op: Op<Items>) -> (u64, Step<Items>) {
        let step_id = self.alloc_step_id();
        let (phase, step) = match op {
            Op::Index { items, on_done } => (Phase::Single { on_done }, Step::Index(items)),
            Op::DeleteIds { ids, on_done } => (Phase::Single { on_done }, Step::DeleteIds(ids)),
            Op::DeleteDomain { domain, on_done } => {
                (Phase::Single { on_done }, Step::DeleteDomain(domain))
            }
            Op::DeleteAll { on_done } => (Phase::Single { on_done }, Step::DeleteAll),
            Op::ReplaceDomain { domain, items, on_done } => {
                (Phase::ReplacingDelete { items, on_done }, Step::DeleteDomain(domain))
            }
        };
        self.active = Some(InFlight { step_id, phase });
        (step_id, step)
    }

    fn activate_next_pending(&mut self) -> Option<(u64, Step<Items>)> {
        self.pending.pop_front().map(|op| self.activate(op))
    }

    fn enqueue(&mut self, op: Op<Items>) -> Option<(u64, Step<Items>)> {
        if self.active.is_some() {
            self.pending.push_back(op);
            None
        } else {
            Some(self.activate(op))
        }
    }

    fn finish_step(
        &mut self,
        step_id: u64,
        outcome: Result<(), SpotlightError>,
    ) -> StepCompletion<Items> {
        match self.active.as_ref() {
            Some(active) if active.step_id == step_id => {}
            _ => return StepCompletion::none(),
        }
        let Some(active) = self.active.take() else {
            return StepCompletion::none();
        };
        match active.phase {
            Phase::Single { on_done } | Phase::ReplacingIndex { on_done } => StepCompletion {
                completed: Some((on_done, outcome)),
                next: self.activate_next_pending(),
            },
            Phase::ReplacingDelete { items, on_done } => match (outcome, items) {
                (Ok(()), Some(items)) => {
                    let next_id = self.alloc_step_id();
                    self.active = Some(InFlight {
                        step_id: next_id,
                        phase: Phase::ReplacingIndex { on_done },
                    });
                    StepCompletion { completed: None, next: Some((next_id, Step::Index(items))) }
                }
                (result, _) => StepCompletion {
                    completed: Some((on_done, result)),
                    next: self.activate_next_pending(),
                },
            },
        }
    }
}

/// Ensures the next queued step still dispatches even if a user `on_done` callback panics.
struct DispatchGuard<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for DispatchGuard<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            if std::thread::panicking() {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
                    eprintln!("rune: spotlight queued dispatch panicked during unwind");
                }
            } else {
                f();
            }
        }
    }
}

type DispatchFn<Items> = Box<dyn Fn(&Arc<SerialQueue<Items>>, u64, Step<Items>) + Send + Sync>;

/// FIFO serial queue coordinating asynchronous Spotlight index steps.
#[doc(hidden)] pub struct SerialQueue<Items> {
    state: Mutex<QueueState<Items>>,
    dispatch: DispatchFn<Items>,
}

impl<Items> SerialQueue<Items> {
    #[doc(hidden)] pub fn new<F>(dispatch: F) -> Arc<Self>
    where
        F: Fn(&Arc<Self>, u64, Step<Items>) + Send + Sync + 'static,
    {
        Arc::new(Self {
            state: Mutex::new(QueueState::new()),
            dispatch: Box::new(dispatch),
        })
    }

    #[doc(hidden)] pub fn enqueue(self: &Arc<Self>, op: Op<Items>) {
        let to_dispatch = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.enqueue(op)
        };
        if let Some((step_id, step)) = to_dispatch {
            (self.dispatch)(self, step_id, step);
        }
    }

    #[doc(hidden)] pub fn complete(self: &Arc<Self>, step_id: u64, outcome: Result<(), SpotlightError>) {
        let StepCompletion { completed, next } = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.finish_step(step_id, outcome)
        };
        let _dispatch_next = DispatchGuard(next.map(|(next_id, next_step)| {
            let queue = Arc::clone(self);
            move || (queue.dispatch)(&queue, next_id, next_step)
        }));
        if let Some((on_done, result)) = completed {
            on_done(result);
        }
    }
}
