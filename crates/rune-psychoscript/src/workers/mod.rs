//! Background work off the UI thread and the [`Completer`] handle that resolves a JS Promise on the
//! next poll, with atomic per-owner binary payload admission limits and generation-scoped reaping.

mod budget;
mod generation;
mod pool;

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rune::Waker;

use self::budget::{AtomicBudget, ChargeGuard};
pub use self::budget::{BudgetExceeded, CompleteError, CompletionLimits, CompletionUsage};
use self::generation::{HINT_CHECK_LOCK, HINT_CLOSED, Lifecycle};
#[cfg(all(test, not(target_arch = "wasm32")))]
use self::pool::MAX_WORKERS;
pub use self::pool::spawn_blocking;
use crate::{Data, Script};

/// Minimum retained backing `Vec` slot capacity for idle non-empty or recently drained queues.
const QUEUE_MIN_CAPACITY: usize = 8;

/// Outcome queued from any thread for a pending host async Promise.
///
/// Carries an optional RAII [`ChargeGuard`] only when `outcome` contains at least one
/// [`Data::Bytes`] payload (zero extra heap work for scalar or text completions).
pub(crate) struct QueuedCompletion {
    pub(crate) id: u64,
    pub(crate) generation: u64,
    pub(crate) outcome: Result<Data, String>,
    _charge: Option<ChargeGuard>,
}

#[derive(Default)]
struct QueueState {
    lifecycle: Lifecycle,
    items: Vec<QueuedCompletion>,
}

enum EnqueueError {
    Closed,
    BudgetExceeded(BudgetExceeded),
}

/// Shrinks `items` with 2x hysteresis so bursts release backing capacity once drained or reaped
/// without oscillating on small steady-state queues.
fn shrink_queue(items: &mut Vec<QueuedCompletion>) {
    if items.is_empty() {
        if items.capacity() > QUEUE_MIN_CAPACITY {
            items.shrink_to(0);
        }
        return;
    }
    let target = items.len().saturating_mul(2).max(QUEUE_MIN_CAPACITY);
    let threshold = target.saturating_mul(2);
    if items.capacity() > threshold {
        items.shrink_to(target);
    }
}

/// RAII rollback guard returned by [`Shared::begin_staging`].
///
/// Dropping it without calling [`StagingGuard::commit`] aborts the staging VM generation, immediately
/// releasing any completions that the failed boot enqueued while preserving the prior live VM.
pub(crate) struct StagingGuard {
    shared: Arc<Shared>,
    generation: u64,
    committed: bool,
}

/// State shared between a script on the UI thread and background worker threads.
pub(crate) struct Shared {
    dirty: AtomicBool,
    fast_live: AtomicU64,
    completions: Mutex<QueueState>,
    waker: Mutex<Vec<Waker>>,
    next_job: AtomicU64,
    budget: Arc<AtomicBudget>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new(CompletionLimits::DEFAULT)
    }
}

impl Shared {
    pub(crate) fn new(limits: CompletionLimits) -> Self {
        Self {
            dirty: AtomicBool::new(false),
            fast_live: AtomicU64::new(HINT_CHECK_LOCK),
            completions: Mutex::new(QueueState::default()),
            waker: Mutex::new(Vec::new()),
            next_job: AtomicU64::new(0),
            budget: Arc::new(AtomicBudget::new(limits)),
        }
    }

    pub(crate) fn usage(&self) -> CompletionUsage {
        self.budget.usage()
    }

    #[cfg(test)]
    pub(crate) fn limits(&self) -> CompletionLimits {
        self.budget.limits()
    }

    #[cfg(test)]
    pub(crate) fn queue_capacity(&self) -> usize {
        self.completions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .items
            .capacity()
    }

    #[cfg(test)]
    pub(crate) fn queue_len(&self) -> usize {
        self.completions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .items
            .len()
    }

    pub(crate) fn set_waker(&self, waker: Waker) {
        if self.fast_live.load(Ordering::Acquire) == HINT_CLOSED {
            drop(waker);
            return;
        }
        let prev = {
            let mut w = self.waker.lock().unwrap_or_else(PoisonError::into_inner);
            if self.fast_live.load(Ordering::Acquire) == HINT_CLOSED {
                vec![waker]
            } else {
                std::mem::replace(&mut *w, vec![waker])
            }
        };
        drop(prev);
    }

    pub(crate) fn add_waker(&self, waker: Waker) {
        if self.fast_live.load(Ordering::Acquire) == HINT_CLOSED {
            drop(waker);
            return;
        }
        let rejected = {
            let mut w = self.waker.lock().unwrap_or_else(PoisonError::into_inner);
            if self.fast_live.load(Ordering::Acquire) == HINT_CLOSED {
                Some(waker)
            } else {
                w.push(waker);
                None
            }
        };
        drop(rejected);
    }

    /// Requests a frame so the next [`Script::poll`](crate::Script::poll) runs.
    pub(crate) fn wake(&self) {
        let wakers = {
            let w = self.waker.lock().unwrap_or_else(PoisonError::into_inner);
            if w.is_empty() {
                return;
            }
            w.clone()
        };
        for waker in wakers {
            catch_unwind(AssertUnwindSafe(|| waker())).ok();
        }
    }

    pub(crate) fn mark(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    /// Whether anything arrived since the last check.
    pub(crate) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    /// Drains all queued completions for `generation`, dropping any stale entries outside the lock
    /// and resetting the backing `Vec` capacity.
    pub(crate) fn take_completions_for(&self, generation: u64) -> Vec<QueuedCompletion> {
        let mut taken = {
            let mut q = self
                .completions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if q.items.is_empty() {
                shrink_queue(&mut q.items);
                return Vec::new();
            }
            std::mem::take(&mut q.items)
        };
        taken.retain(|item| item.generation == generation);
        taken
    }

    #[cfg(test)]
    pub(crate) fn take_completions(&self) -> Vec<QueuedCompletion> {
        let mut q = self
            .completions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if q.items.is_empty() {
            shrink_queue(&mut q.items);
            return Vec::new();
        }
        std::mem::take(&mut q.items)
    }

    /// Shrinks idle queue backing capacity during rest cleanup.
    pub(crate) fn trim(&self) {
        let mut q = self
            .completions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if q.items.is_empty() {
            q.items.shrink_to(0);
        } else {
            shrink_queue(&mut q.items);
        }
    }

    /// Allocates a [`Completer`] bound to `generation` (typically `HostCtx::vm_id()`).
    pub(crate) fn job_for(self: &Arc<Self>, generation: u64) -> Completer {
        Completer {
            state: CompleterState::Pending {
                id: self.next_job.fetch_add(1, Ordering::Relaxed) + 1,
                generation,
                shared: Arc::clone(self),
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn job(self: &Arc<Self>) -> Completer {
        let generation = self
            .completions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lifecycle
            .current_generation();
        self.job_for(generation)
    }

    fn enqueue(
        &self,
        id: u64,
        generation: u64,
        outcome: Result<Data, String>,
    ) -> Result<(), EnqueueError> {
        if self.fast_rejected(generation) {
            drop(outcome);
            return Err(EnqueueError::Closed);
        }

        // Count binary payload bytes outside the queue mutex.
        let binary_bytes = outcome.as_ref().ok().and_then(Data::binary_payload);

        let rejected = {
            let mut q = self
                .completions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !q.lifecycle.accepts(generation) {
                Some((outcome, EnqueueError::Closed))
            } else if let Some(bytes) = binary_bytes {
                match self.budget.try_reserve(bytes) {
                    Ok(guard) => {
                        q.items.push(QueuedCompletion {
                            id,
                            generation,
                            outcome,
                            _charge: Some(guard),
                        });
                        None
                    }
                    Err(reason) => Some((outcome, EnqueueError::BudgetExceeded(reason))),
                }
            } else {
                q.items.push(QueuedCompletion {
                    id,
                    generation,
                    outcome,
                    _charge: None,
                });
                None
            }
        };

        if let Some((payload, err)) = rejected {
            // Drop rejected/stale payload outside the queue mutex.
            drop(payload);
            return Err(err);
        }

        self.mark();
        self.wake();
        Ok(())
    }
}

enum CompleterState {
    Pending {
        id: u64,
        generation: u64,
        shared: Arc<Shared>,
    },
    Settled,
}

/// Settles one call of a host async function: the JS `Promise` resolves (or rejects) on the next
/// [`Script::poll`](crate::Script::poll). `Send`, so any thread can settle it.
///
/// Dropping it unfinished resolves the Promise with `null` while the owning VM generation is live,
/// or does nothing if the VM was reloaded or stopped.
pub struct Completer {
    state: CompleterState,
}

impl fmt::Debug for Completer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.state {
            CompleterState::Pending { id, generation, .. } => f
                .debug_struct("Completer")
                .field("id", id)
                .field("generation", generation)
                .field("settled", &false)
                .finish(),
            CompleterState::Settled => f.debug_struct("Completer").field("settled", &true).finish(),
        }
    }
}

impl Completer {
    pub(crate) fn id(&self) -> u64 {
        match &self.state {
            CompleterState::Pending { id, .. } => *id,
            CompleterState::Settled => 0,
        }
    }

    /// Returns `true` if this completer is unsettled and its owning VM generation is still active.
    ///
    /// Background workers can check this before allocating or reading large binary payloads to
    /// cancel stale work early after hot reload or teardown.
    pub fn is_live(&self) -> bool {
        match &self.state {
            CompleterState::Pending {
                generation, shared, ..
            } => shared.accepts_generation(*generation),
            CompleterState::Settled => false,
        }
    }

    /// Attempts to resolve the JS Promise with `value`, enforcing the owning script's
    /// [`CompletionLimits`] and VM generation lifecycle before enqueue.
    ///
    /// - Returns `Ok(())` when queued for delivery on the next [`Script::poll`].
    /// - Returns `Err(CompleteError::Closed)` if the owning VM generation was reloaded, stopped,
    ///   or dropped (`value` is dropped immediately and nothing is queued).
    /// - Returns `Err(CompleteError::BudgetExceeded { completer, reason })` if `value` contains
    ///   [`Data::Bytes`] payloads (including nested bytes inside objects or arrays) that exceed
    ///   the entry or byte limit (`value` is dropped immediately and the unsettled `completer` is
    ///   returned so the caller can complete with a lightweight non-binary fallback or reject).
    #[inline]
    pub fn try_complete(self, value: impl Into<Data>) -> Result<(), CompleteError> {
        self.try_complete_data(value.into())
    }

    fn try_complete_data(mut self, value: Data) -> Result<(), CompleteError> {
        let CompleterState::Pending {
            id,
            generation,
            shared,
        } = std::mem::replace(&mut self.state, CompleterState::Settled)
        else {
            drop(value);
            return Err(CompleteError::Closed);
        };
        match shared.enqueue(id, generation, Ok(value)) {
            Ok(()) => Ok(()),
            Err(EnqueueError::Closed) => Err(CompleteError::Closed),
            Err(EnqueueError::BudgetExceeded(reason)) => {
                self.state = CompleterState::Pending {
                    id,
                    generation,
                    shared,
                };
                Err(CompleteError::BudgetExceeded {
                    completer: self,
                    reason,
                })
            }
        }
    }

    /// Resolves the JS Promise with `value`.
    ///
    /// If the owning VM generation has been reloaded or stopped, `value` is dropped immediately.
    /// If `value` contains [`Data::Bytes`] payloads exceeding [`CompletionLimits`], `value` is
    /// dropped immediately and the Promise is rejected with a budget error. Use
    /// [`Completer::try_complete`] to resolve with a custom fallback value instead.
    pub fn complete(self, value: impl Into<Data>) {
        if let Err(CompleteError::BudgetExceeded { completer, reason }) = self.try_complete(value) {
            completer.reject(reason.to_string());
        }
    }

    /// Rejects the JS Promise with an `Error(message)`.
    ///
    /// Does nothing if the owning VM generation has already been reloaded or stopped.
    pub fn reject(mut self, message: impl Into<String>) {
        let CompleterState::Pending {
            id,
            generation,
            shared,
        } = std::mem::replace(&mut self.state, CompleterState::Settled)
        else {
            return;
        };
        shared.enqueue(id, generation, Err(message.into())).ok();
    }
}

impl Drop for Completer {
    fn drop(&mut self) {
        let CompleterState::Pending {
            id,
            generation,
            shared,
        } = std::mem::replace(&mut self.state, CompleterState::Settled)
        else {
            return;
        };
        shared.enqueue(id, generation, Ok(Data::Nil)).ok();
    }
}

impl Script {
    /// Current retained binary async completion entries and bytes for this script.
    pub fn completion_usage(&self) -> CompletionUsage {
        self.inner.shared.usage()
    }

    /// Detaches and drops all queued async completions, releases their binary budget charges,
    /// clears the waker, and rejects all further completions from this script's workers.
    ///
    /// Called automatically when [`Script`] is dropped; hosts may invoke it earlier during
    /// window or plugin teardown while the [`Script`] value is still held.
    pub fn close_completions(&self) {
        self.inner.shared.close();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
