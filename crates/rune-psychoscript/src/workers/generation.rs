//! Tracks staging, commit, and rollback of VM generations and reaps their queued completions.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use super::{QueuedCompletion, Shared, StagingGuard, shrink_queue};

/// Fast-path atomic hint meaning [`Lifecycle::Closed`].
pub(super) const HINT_CLOSED: u64 = 0;

/// Fast-path atomic hint meaning callers must acquire the queue mutex to inspect [`Lifecycle`].
pub(super) const HINT_CHECK_LOCK: u64 = u64::MAX;

/// Explicit lifecycle state machine for accepted VM generations on one [`Shared`] queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Lifecycle {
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
    pub(super) fn accepts(self, generation: u64) -> bool {
        match self {
            Lifecycle::Unbound => generation == 0,
            Lifecycle::Starting { staging } => generation == staging,
            Lifecycle::Active { live } => generation == live,
            Lifecycle::Reloading { live, staging } => generation == live || generation == staging,
            Lifecycle::Closed => false,
        }
    }

    #[cfg(test)]
    pub(super) fn current_generation(self) -> u64 {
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

impl Shared {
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
                std::mem::take(&mut *w)
            };
            drop(prev);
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

    pub(super) fn fast_rejected(&self, generation: u64) -> bool {
        let hint = self.fast_live.load(Ordering::Acquire);
        hint == HINT_CLOSED || (hint != HINT_CHECK_LOCK && hint != generation)
    }
}
