//! Background work off the UI thread and the [`Completer`] handle that resolves a JS Promise on the
//! next poll, with atomic per-owner binary payload admission limits and generation-scoped reaping.

mod budget;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rune::Waker;

use self::budget::{AtomicBudget, ChargeGuard};
pub use self::budget::{BudgetExceeded, CompleteError, CompletionLimits, CompletionUsage};
use crate::{Data, Script};

/// Minimum retained backing `Vec` slot capacity for idle non-empty or recently drained queues.
const QUEUE_MIN_CAPACITY: usize = 8;

/// Fast-path atomic hint meaning [`Lifecycle::Closed`].
const HINT_CLOSED: u64 = 0;

/// Fast-path atomic hint meaning callers must acquire the queue mutex to inspect [`Lifecycle`].
const HINT_CHECK_LOCK: u64 = u64::MAX;

/// Explicit lifecycle state machine for accepted VM generations on one [`Shared`] queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Lifecycle {
    /// Fresh queue before any VM is staged (standalone callers accept generation `0`).
    #[default]
    Unbound,
    /// First VM generation is booting with no prior live rollback target.
    Starting { staging: u64 },
    /// One VM generation is active; all other generations are rejected as stale.
    Active { live: u64 },
    /// A replacement VM generation is booting while `live` remains valid on startup failure.
    Reloading { live: u64, staging: u64 },
    /// Permanently closed (stopped or dropped); all completions are rejected.
    Closed,
}

impl Lifecycle {
    fn accepts(self, generation: u64) -> bool {
        match self {
            Lifecycle::Unbound => generation == 0,
            Lifecycle::Starting { staging } => generation == staging,
            Lifecycle::Active { live } => generation == live,
            Lifecycle::Reloading { live, staging } => generation == live || generation == staging,
            Lifecycle::Closed => false,
        }
    }

    #[cfg(test)]
    fn current_generation(self) -> u64 {
        match self {
            Lifecycle::Unbound | Lifecycle::Closed => 0,
            Lifecycle::Starting { staging } => staging,
            Lifecycle::Active { live } | Lifecycle::Reloading { live, .. } => live,
        }
    }

    fn hint(self) -> u64 {
        match self {
            Lifecycle::Closed => HINT_CLOSED,
            Lifecycle::Active { live } if live != HINT_CLOSED && live != HINT_CHECK_LOCK => live,
            Lifecycle::Unbound
            | Lifecycle::Active { .. }
            | Lifecycle::Starting { .. }
            | Lifecycle::Reloading { .. } => HINT_CHECK_LOCK,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LifecycleEvent {
    BeginStaging(u64),
    Commit(u64),
    AbortStaging(u64),
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetainPolicy {
    KeepAll,
    KeepOnly(u64),
    DropOnly(u64),
    ClearAllAndClose,
}

fn step_lifecycle(state: &mut Lifecycle, event: LifecycleEvent) -> RetainPolicy {
    match (*state, event) {
        (Lifecycle::Closed, _) | (_, LifecycleEvent::Close) => {
            *state = Lifecycle::Closed;
            RetainPolicy::ClearAllAndClose
        }
        (Lifecycle::Unbound, LifecycleEvent::BeginStaging(next)) => {
            *state = Lifecycle::Starting { staging: next };
            RetainPolicy::KeepOnly(next)
        }
        (Lifecycle::Starting { staging: old }, LifecycleEvent::BeginStaging(next)) => {
            *state = Lifecycle::Starting { staging: next };
            if old == next {
                RetainPolicy::KeepAll
            } else {
                RetainPolicy::DropOnly(old)
            }
        }
        (Lifecycle::Active { live }, LifecycleEvent::BeginStaging(next)) => {
            *state = Lifecycle::Reloading {
                live,
                staging: next,
            };
            RetainPolicy::KeepAll
        }
        (Lifecycle::Reloading { live, staging: old }, LifecycleEvent::BeginStaging(next)) => {
            *state = Lifecycle::Reloading {
                live,
                staging: next,
            };
            if old == next {
                RetainPolicy::KeepAll
            } else {
                RetainPolicy::DropOnly(old)
            }
        }
        (_, LifecycleEvent::Commit(next)) => {
            *state = Lifecycle::Active { live: next };
            RetainPolicy::KeepOnly(next)
        }
        (Lifecycle::Starting { staging }, LifecycleEvent::AbortStaging(aborted))
            if staging == aborted =>
        {
            *state = Lifecycle::Unbound;
            RetainPolicy::DropOnly(aborted)
        }
        (Lifecycle::Reloading { live, staging }, LifecycleEvent::AbortStaging(aborted))
            if staging == aborted =>
        {
            *state = Lifecycle::Active { live };
            RetainPolicy::DropOnly(aborted)
        }
        (_, LifecycleEvent::AbortStaging(_)) => RetainPolicy::KeepAll,
    }
}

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

/// Moves entries failing `keep` out of `items` in-place while preserving FIFO order of kept items,
/// so the caller can drop evicted payloads and release charges outside the queue mutex.
fn evict_where(
    items: &mut Vec<QueuedCompletion>,
    mut keep: impl FnMut(&QueuedCompletion) -> bool,
) -> Vec<QueuedCompletion> {
    let len = items.len();
    let mut write = 0;
    for read in 0..len {
        if keep(&items[read]) {
            if write != read {
                items.swap(write, read);
            }
            write += 1;
        }
    }
    if write == len {
        shrink_queue(items);
        return Vec::new();
    }
    if write == 0 {
        return std::mem::take(items);
    }
    let evicted: Vec<QueuedCompletion> = items.drain(write..).collect();
    shrink_queue(items);
    evicted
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

impl StagingGuard {
    pub(crate) fn commit(mut self) {
        self.committed = true;
        self.shared
            .apply_lifecycle(LifecycleEvent::Commit(self.generation));
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if !self.committed {
            self.shared
                .apply_lifecycle(LifecycleEvent::AbortStaging(self.generation));
        }
    }
}

/// State shared between a script on the UI thread and background worker threads.
pub(crate) struct Shared {
    dirty: AtomicBool,
    fast_live: AtomicU64,
    completions: Mutex<QueueState>,
    waker: Mutex<Option<Waker>>,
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
            waker: Mutex::new(None),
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
                Some(waker)
            } else {
                w.replace(waker)
            }
        };
        drop(prev);
    }

    /// Requests a frame so the next [`Script::poll`](crate::Script::poll) runs.
    pub(crate) fn wake(&self) {
        let waker = self
            .waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(waker) = waker {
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

    /// Admits `generation` as a booting VM while preserving any currently active generation until
    /// [`StagingGuard::commit`] is called.
    pub(crate) fn begin_staging(self: &Arc<Self>, generation: u64) -> StagingGuard {
        self.apply_lifecycle(LifecycleEvent::BeginStaging(generation));
        StagingGuard {
            shared: Arc::clone(self),
            generation,
            committed: false,
        }
    }

    /// Activates `generation` directly, dropping all queued payloads belonging to other generations
    /// outside the queue mutex.
    #[cfg(test)]
    pub(crate) fn commit_generation(&self, generation: u64) {
        self.apply_lifecycle(LifecycleEvent::Commit(generation));
    }

    /// Closes the queue permanently: drops all queued payloads, releases binary budget charges,
    /// clears the dirty flag and waker outside mutex locks, and rejects all future completions.
    pub(crate) fn close(&self) {
        self.apply_lifecycle(LifecycleEvent::Close);
    }

    fn apply_lifecycle(&self, event: LifecycleEvent) {
        let (evicted, clear_waker) = {
            let mut q = self
                .completions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let policy = step_lifecycle(&mut q.lifecycle, event);
            self.fast_live.store(q.lifecycle.hint(), Ordering::Release);
            match policy {
                RetainPolicy::KeepAll => (Vec::new(), false),
                RetainPolicy::KeepOnly(keep) => (
                    evict_where(&mut q.items, |item| item.generation == keep),
                    false,
                ),
                RetainPolicy::DropOnly(drop_gen) => (
                    evict_where(&mut q.items, |item| item.generation != drop_gen),
                    false,
                ),
                RetainPolicy::ClearAllAndClose => {
                    self.dirty.store(false, Ordering::Release);
                    (std::mem::take(&mut q.items), true)
                }
            }
        };
        // Drop evicted payloads (and their RAII `ChargeGuard`s) outside the queue mutex.
        drop(evicted);
        if clear_waker {
            let prev = {
                let mut w = self.waker.lock().unwrap_or_else(PoisonError::into_inner);
                w.take()
            };
            drop(prev);
        }
    }

    /// Drains all queued completions for `generation`, dropping any stale entries outside the lock
    /// and resetting the backing `Vec` capacity.
    pub(crate) fn take_completions_for(&self, generation: u64) -> Vec<QueuedCompletion> {
        let taken = {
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
        if taken.iter().all(|item| item.generation == generation) {
            return taken;
        }
        let mut live = Vec::with_capacity(taken.len());
        for item in taken {
            if item.generation == generation {
                live.push(item);
            }
        }
        live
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

    pub(crate) fn accepts_generation(&self, generation: u64) -> bool {
        let hint = self.fast_live.load(Ordering::Acquire);
        if hint == HINT_CLOSED {
            return false;
        }
        if hint != HINT_CHECK_LOCK {
            return hint == generation;
        }
        self.completions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .lifecycle
            .accepts(generation)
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

    fn fast_rejected(&self, generation: u64) -> bool {
        let hint = self.fast_live.load(Ordering::Acquire);
        hint == HINT_CLOSED || (hint != HINT_CHECK_LOCK && hint != generation)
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
    pub fn try_complete(mut self, value: impl Into<Data>) -> Result<(), CompleteError> {
        let CompleterState::Pending {
            id,
            generation,
            shared,
        } = std::mem::replace(&mut self.state, CompleterState::Settled)
        else {
            drop(value.into());
            return Err(CompleteError::Closed);
        };
        match shared.enqueue(id, generation, Ok(value.into())) {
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

#[cfg(not(target_arch = "wasm32"))]
const MAX_WORKERS: usize = 4;

#[cfg(not(target_arch = "wasm32"))]
type Job = Box<dyn FnOnce() + Send>;

#[cfg(not(target_arch = "wasm32"))]
static WORKERS: Mutex<(VecDeque<Job>, usize)> = Mutex::new((VecDeque::new(), 0));

/// Runs `job` off the UI thread on Rune's shared task pool (at most 4 concurrent workers, retiring
/// cleanly when idle, with panics isolated per job).
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_blocking(job: impl FnOnce() + Send + 'static) {
    let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
    q.0.push_back(Box::new(job));
    if q.1 >= MAX_WORKERS {
        return;
    }
    q.1 += 1;
    drop(q);
    if rune::task::spawn("rune-psychoscript-worker", drain_jobs).is_err() {
        let stale = {
            let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
            q.1 -= 1;
            if q.1 == 0 { q.0.pop_back() } else { None }
        };
        drop(stale);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn drain_jobs() {
    struct WorkerGuard {
        active: bool,
    }

    impl Drop for WorkerGuard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let respawn = {
                let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
                if q.0.is_empty() {
                    q.1 -= 1;
                    false
                } else {
                    true
                }
            };
            if respawn && rune::task::spawn("rune-psychoscript-worker", drain_jobs).is_err() {
                let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
                q.1 -= 1;
            }
        }
    }

    let mut guard = WorkerGuard { active: true };
    loop {
        let job = {
            let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(job) = q.0.pop_front() else {
                q.1 -= 1;
                guard.active = false;
                return;
            };
            job
        };
        catch_unwind(AssertUnwindSafe(job)).ok();
    }
}

/// Runs `job` on wasm32 via `rune::task::spawn`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_blocking(job: impl FnOnce() + Send + 'static) {
    rune::task::spawn("rune-psychoscript-worker", move || {
        catch_unwind(AssertUnwindSafe(job)).ok();
    })
    .ok();
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
