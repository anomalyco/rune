//! Demand-driven, off-UI-thread process memory sampling and bounded process history.

use std::sync::Arc;

use rune::time::Instant;

pub use history::ProcessHistory;

/// Capacity of the lazily allocated process memory export ring (~4 min at 1 Hz).
pub const EXPORT_MEMORY_CAPACITY: usize = 240;

/// One point-in-time process memory reading stamped at acquisition time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemorySample {
    pub at: Instant,
    pub usage: procwatch::Usage,
    pub heap_live_bytes: Option<i64>,
}

impl MemorySample {
    /// Reads OS memory counters and counted live heap bytes synchronously.
    ///
    /// Performs blocking I/O on Linux and Android (`/proc/self/status`): invoke from a background
    /// worker thread, never on the UI thread hot path. Uses [`procwatch::memory_usage`] so macOS
    /// skips `PROC_PIDLISTFDS` FD enumeration/allocation and Windows/Linux/Android skip CPU-time
    /// syscalls;
    /// consequently `usage.fds` and `usage.cpu_time` (and projected `MemoryPoint.fds` /
    /// `MemoryPoint.cpu_secs`) are always `None` for samples acquired via `read()`. Callers
    /// needing open FD counts or process CPU time should call [`procwatch::usage`] directly.
    /// Performs no OS calls on `wasm32`.
    pub fn read() -> Self {
        #[cfg(target_arch = "wasm32")]
        {
            Self {
                at: rune::time::now(),
                usage: procwatch::Usage::default(),
                heap_live_bytes: procwatch::alloc::live_bytes(),
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let usage = procwatch::memory_usage();
            let heap_live_bytes = procwatch::alloc::live_bytes();
            Self {
                at: rune::time::now(),
                usage,
                heap_live_bytes,
            }
        }
    }
}

/// Signed before/after resident byte delta recorded around a bracketed rest reclaim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestReclaim {
    pub at: Instant,
    /// `before_rss - after_rss`: positive means RSS dropped, negative means RSS grew.
    pub delta_bytes: i128,
}

mod history;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod native;

#[cfg(target_arch = "wasm32")]
mod web {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::MemorySample;

    #[derive(Default)]
    pub(super) struct Inner {
        subscribers: AtomicUsize,
    }

    impl Inner {
        pub(super) fn subscribe(&self) {
            self.subscribers.fetch_add(1, Ordering::Relaxed);
        }
        pub(super) fn unsubscribe(&self) {
            let mut cur = self.subscribers.load(Ordering::Relaxed);
            while cur > 0 {
                match self.subscribers.compare_exchange_weak(
                    cur,
                    cur - 1,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return,
                    Err(actual) => cur = actual,
                }
            }
        }
        pub(super) fn subscribers(&self) -> usize {
            self.subscribers.load(Ordering::Relaxed)
        }
        pub(super) fn request(self: &Arc<Self>) {}
        pub(super) fn latest(&self) -> Option<MemorySample> {
            None
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
use native::Inner;
#[cfg(target_arch = "wasm32")]
use web::Inner;

/// Shared, demand-driven process memory sampler.
#[derive(Clone, Default)]
pub struct ProcessSampler {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ProcessSampler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessSampler").finish_non_exhaustive()
    }
}

impl ProcessSampler {
    /// Subscribes a visible window/view to process sampling. Dropping the returned
    /// [`SamplingLease`] cancels this subscription; when the last lease drops, cached data is
    /// cleared and the native worker exits without timers.
    pub fn subscribe(&self) -> SamplingLease {
        self.inner.subscribe();
        SamplingLease {
            inner: Arc::clone(&self.inner),
        }
    }

    /// Returns the number of currently active [`SamplingLease`] handles subscribed to this sampler.
    ///
    /// Returns `0` when every performance panel is hidden, frozen, or closed.
    pub fn active_leases(&self) -> usize {
        self.inner.subscribers()
    }

    /// Returns the most recently acquired [`MemorySample`] (cheap copy, never blocks on OS I/O).
    pub fn latest(&self) -> Option<MemorySample> {
        self.inner.latest()
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn generation(&self) -> u64 {
        self.inner.generation()
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn complete_read_for_test(&self, read_gen: u64, sample: MemorySample) {
        let _ = self.inner.complete_read(read_gen, sample);
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn step_request_for_test(&self) -> Option<u64> {
        self.inner.step_request_for_test()
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn worker_state_for_test(&self) -> native::WorkerState {
        self.inner.worker_state()
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn set_worker_state_for_test(&self, worker: native::WorkerState) {
        self.inner.set_worker_state_for_test(worker);
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn exit_guard_for_test(&self, worker_gen: u64) -> native::WorkerExitGuard<'_> {
        self.inner.exit_guard_for_test(worker_gen)
    }
}

/// Active subscription handle for [`ProcessSampler`]. Cancels subscription and clears cached
/// sample when the last lease drops.
pub struct SamplingLease {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SamplingLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SamplingLease").finish_non_exhaustive()
    }
}

impl SamplingLease {
    /// Requests one off-thread memory sample. Coalesces while a sample is already in flight and
    /// queues at most one follow-up read; never triggers a redraw on completion. No-op on `wasm32`.
    pub fn request(&self) {
        self.inner.request();
    }
}

impl Drop for SamplingLease {
    fn drop(&mut self) {
        self.inner.unsubscribe();
    }
}
