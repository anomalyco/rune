//! Demand-driven, off-UI-thread process memory sampling and bounded process history.

use std::sync::Arc;
use std::time::Duration;

use rune::time::Instant;
use rune_perf::live::RssTrend;

const HISTORY_CAPACITY: usize = 24;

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
    /// Performs blocking I/O on Linux (`/proc/self/status`): invoke from a background worker
    /// thread, never on the UI thread hot path. Uses [`procwatch::memory_usage`] so macOS skips
    /// `PROC_PIDLISTFDS` FD enumeration/allocation and Windows/Linux skip CPU-time syscalls;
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

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod native {
    use std::sync::{Arc, Condvar, Mutex};

    use super::MemorySample;

    /// Explicit worker lifecycle state machine (no boolean flag clusters).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) enum WorkerState {
        #[default]
        Stopped,
        Idle,
        Requested,
        Reading {
            queued: bool,
        },
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum RequestEffect {
        NoOp,
        Wake,
        Spawn(u64),
    }

    fn step_request(
        worker: &mut WorkerState,
        worker_gen: &mut u64,
        subscribers: usize,
    ) -> RequestEffect {
        if subscribers == 0 {
            return RequestEffect::NoOp;
        }
        match worker {
            WorkerState::Stopped => {
                *worker_gen = worker_gen.wrapping_add(1);
                *worker = WorkerState::Requested;
                RequestEffect::Spawn(*worker_gen)
            }
            WorkerState::Idle => {
                *worker = WorkerState::Requested;
                RequestEffect::Wake
            }
            WorkerState::Requested => RequestEffect::NoOp,
            WorkerState::Reading { queued } => {
                *queued = true;
                RequestEffect::NoOp
            }
        }
    }

    #[derive(Default)]
    struct State {
        subscribers: usize,
        generation: u64,
        worker_gen: u64,
        worker: WorkerState,
        latest: Option<MemorySample>,
    }

    pub(super) struct Inner {
        state: Mutex<State>,
        wake: Condvar,
    }

    impl Default for Inner {
        fn default() -> Self {
            Self {
                state: Mutex::new(State::default()),
                wake: Condvar::new(),
            }
        }
    }

    impl Inner {
        pub(super) fn subscribe(&self) {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.subscribers += 1;
        }

        pub(super) fn unsubscribe(&self) {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.subscribers = st.subscribers.saturating_sub(1);
            if st.subscribers == 0 {
                st.generation = st.generation.wrapping_add(1);
                st.latest = None;
                if st.worker == WorkerState::Requested {
                    st.worker = WorkerState::Idle;
                }
                self.wake.notify_all();
            }
        }

        pub(super) fn request(self: &Arc<Self>) {
            let effect = {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let st = &mut *guard;
                let effect = step_request(&mut st.worker, &mut st.worker_gen, st.subscribers);
                if effect == RequestEffect::Wake {
                    self.wake.notify_one();
                }
                effect
            };

            if let RequestEffect::Spawn(worker_gen) = effect {
                let inner = Arc::clone(self);
                let spawned = std::thread::Builder::new()
                    .name("rune-perf-memory".into())
                    .spawn(move || worker_loop(inner, worker_gen));
                if spawned.is_err() {
                    self.reset_worker_if_current(worker_gen);
                }
            }
        }

        fn reset_worker_if_current(&self, worker_gen: u64) {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.worker_gen == worker_gen {
                st.worker = WorkerState::Stopped;
            }
        }

        pub(super) fn subscribers(&self) -> usize {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .subscribers
        }

        pub(super) fn latest(&self) -> Option<MemorySample> {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).latest
        }

        #[cfg(test)]
        pub(crate) fn generation(&self) -> u64 {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .generation
        }

        #[cfg(test)]
        pub(crate) fn step_request_for_test(&self) -> Option<u64> {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            match step_request(&mut st.worker, &mut st.worker_gen, st.subscribers) {
                RequestEffect::Spawn(worker_gen) => Some(worker_gen),
                RequestEffect::NoOp | RequestEffect::Wake => None,
            }
        }

        #[cfg(test)]
        pub(crate) fn worker_state(&self) -> WorkerState {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).worker
        }

        #[cfg(test)]
        pub(crate) fn set_worker_state_for_test(&self, worker: WorkerState) {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).worker = worker;
        }

        #[cfg(test)]
        pub(crate) fn exit_guard_for_test(&self, worker_gen: u64) -> WorkerExitGuard<'_> {
            WorkerExitGuard {
                inner: self,
                worker_gen,
            }
        }

        /// Commits a completed read only if `read_gen` still matches the active subscriber
        /// generation, and transitions `worker` to `Requested` (if queued), `Idle`, or `Stopped`.
        pub(crate) fn complete_read(&self, read_gen: u64, sample: MemorySample) -> bool {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.subscribers > 0 && st.generation == read_gen {
                st.latest = Some(sample);
            }
            if st.subscribers == 0 {
                st.worker = WorkerState::Stopped;
                return false;
            }
            st.worker = match st.worker {
                WorkerState::Reading { queued: true } => WorkerState::Requested,
                _ => WorkerState::Idle,
            };
            true
        }
    }

    /// Ensures a panic inside `MemorySample::read()` always marks the worker `Stopped` so
    /// subsequent requests can spawn a fresh worker instead of wedging forever, while ignoring
    /// drops from stale workers superseded by a newer `worker_gen`.
    pub(crate) struct WorkerExitGuard<'a> {
        inner: &'a Inner,
        worker_gen: u64,
    }

    impl Drop for WorkerExitGuard<'_> {
        fn drop(&mut self) {
            self.inner.reset_worker_if_current(self.worker_gen);
        }
    }

    fn worker_loop(inner: Arc<Inner>, worker_gen: u64) {
        let _exit_guard = WorkerExitGuard {
            inner: &inner,
            worker_gen,
        };
        loop {
            let read_gen = {
                let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                while st.subscribers > 0 && st.worker != WorkerState::Requested {
                    st = inner.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                if st.subscribers == 0 {
                    st.worker = WorkerState::Stopped;
                    return;
                }
                st.worker = WorkerState::Reading { queued: false };
                st.generation
            };

            let sample = MemorySample::read();

            if !inner.complete_read(read_gen, sample) {
                return;
            }
        }
    }
}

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

#[derive(Clone, Debug)]
struct ExportMemoryRing {
    samples: Vec<MemorySample>,
    head: usize,
    len: usize,
}

impl ExportMemoryRing {
    fn try_new() -> Option<Self> {
        let mut samples = Vec::new();
        samples.try_reserve_exact(EXPORT_MEMORY_CAPACITY).ok()?;
        Some(Self {
            samples,
            head: 0,
            len: 0,
        })
    }

    fn push(&mut self, sample: MemorySample) {
        if self.len > 0 {
            let back_idx = (self.head + self.len - 1) % self.samples.len();
            let last = self.samples[back_idx];
            if sample.at < last.at {
                return;
            }
            if sample.at == last.at {
                self.samples[back_idx] = sample;
                return;
            }
        }
        if self.samples.len() < EXPORT_MEMORY_CAPACITY {
            self.samples.push(sample);
            self.len = self.samples.len();
        } else {
            self.samples[self.head] = sample;
            self.head = (self.head + 1) % EXPORT_MEMORY_CAPACITY;
            self.len = EXPORT_MEMORY_CAPACITY;
        }
    }
}

#[derive(Clone, Debug, Default)]
enum ExportMemoryState {
    #[default]
    Inactive,
    Active(Box<ExportMemoryRing>),
}

/// Bounded per-process memory history shared across windows, with OLS resident memory trend,
/// signed rest-reclaim delta tracking, and an opt-in lazily allocated 240-sample export ring.
///
/// The export ring starts [`ExportMemoryState::Inactive`] (zero heap bytes) until enabled via
/// [`Self::set_export_recording`].
#[derive(Clone, Debug)]
pub struct ProcessHistory {
    samples: [Option<MemorySample>; HISTORY_CAPACITY],
    head: usize,
    len: usize,
    origin: Option<Instant>,
    trend: RssTrend,
    last_rest: Option<RestReclaim>,
    export: ExportMemoryState,
}

impl Default for ProcessHistory {
    fn default() -> Self {
        Self {
            samples: [None; HISTORY_CAPACITY],
            head: 0,
            len: 0,
            origin: None,
            trend: RssTrend::new(Duration::from_secs(30), Duration::from_secs(2)),
            last_rest: None,
            export: ExportMemoryState::Inactive,
        }
    }
}

impl ProcessHistory {
    /// Enables (`active == true`) or disables (`active == false`) the lazily allocated 240-sample
    /// export memory ring. Disabling frees its heap storage immediately; enabling uses fallible
    /// `try_reserve_exact`. Subsequent [`Self::push`] calls never allocate while inactive.
    pub fn set_export_recording(&mut self, active: bool) {
        if active {
            if matches!(self.export, ExportMemoryState::Inactive)
                && let Some(ring) = ExportMemoryRing::try_new()
            {
                self.export = ExportMemoryState::Active(Box::new(ring));
            }
        } else {
            self.export = ExportMemoryState::Inactive;
        }
    }

    pub fn push(&mut self, sample: MemorySample) {
        if self.len > 0 {
            let back_idx = (self.head + self.len - 1) % HISTORY_CAPACITY;
            if let Some(last) = self.samples[back_idx] {
                if sample.at < last.at {
                    return;
                }
                if sample.at == last.at {
                    self.samples[back_idx] = Some(sample);
                    if let ExportMemoryState::Active(exp) = &mut self.export {
                        exp.push(sample);
                    }
                    if let (Some(origin), Some(rss)) = (self.origin, sample.usage.resident) {
                        self.trend
                            .push(sample.at.saturating_duration_since(origin), rss);
                    }
                    return;
                }
            }
        }
        let origin = *self.origin.get_or_insert(sample.at);
        if self.len == HISTORY_CAPACITY {
            self.samples[self.head] = Some(sample);
            self.head = (self.head + 1) % HISTORY_CAPACITY;
        } else {
            let idx = (self.head + self.len) % HISTORY_CAPACITY;
            self.samples[idx] = Some(sample);
            self.len += 1;
        }
        if let ExportMemoryState::Active(exp) = &mut self.export {
            exp.push(sample);
        }
        if let Some(rss) = sample.usage.resident {
            self.trend
                .push(sample.at.saturating_duration_since(origin), rss);
        }
    }

    pub fn samples(&self) -> impl Iterator<Item = &MemorySample> + '_ {
        HistoryIter {
            history: self,
            offset: 0,
        }
    }

    /// Chronological iterator over the opt-in 240-sample export history ring (empty when inactive).
    pub fn export_samples(&self) -> impl Iterator<Item = &MemorySample> + '_ {
        let ring = match &self.export {
            ExportMemoryState::Active(r) => Some(r.as_ref()),
            ExportMemoryState::Inactive => None,
        };
        ExportHistoryIter { ring, offset: 0 }
    }

    /// Number of deduplicated samples currently retained in the export history ring.
    pub fn export_sample_count(&self) -> usize {
        match &self.export {
            ExportMemoryState::Active(r) => r.len,
            ExportMemoryState::Inactive => 0,
        }
    }

    /// Whether the opt-in export memory history ring currently holds allocated heap memory.
    pub fn is_export_history_allocated(&self) -> bool {
        matches!(self.export, ExportMemoryState::Active(_))
    }

    /// Transitions the export memory ring to inactive and frees its heap storage while leaving the
    /// 24-sample live sparkline intact. Subsequent [`Self::push`] calls will not re-allocate until
    /// [`Self::set_export_recording(true)`] is called again.
    pub fn release_export_history(&mut self) {
        self.export = ExportMemoryState::Inactive;
    }

    pub fn rss_bytes_per_second(&self) -> Option<f64> {
        self.trend.bytes_per_second()
    }

    pub fn record_rest_reclaim(&mut self, at: Instant, before_rss: u64, after_rss: u64) {
        let delta_bytes = i128::from(before_rss) - i128::from(after_rss);
        self.last_rest = Some(RestReclaim { at, delta_bytes });
    }

    pub fn last_rest_reclaim(&self) -> Option<RestReclaim> {
        self.last_rest
    }

    pub fn last_rest_rss_drop_bytes(&self) -> Option<i128> {
        self.last_rest.map(|r| r.delta_bytes)
    }

    /// Clears retained samples, trend, and rest-reclaim state across both the live sparkline and
    /// export ring, preserving whether export recording is currently active (matching
    /// [`crate::WindowMonitor::control`] with [`crate::Control::Clear`]).
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.origin = None;
        self.trend.clear();
        self.last_rest = None;
        if let ExportMemoryState::Active(exp) = &mut self.export {
            exp.samples.clear();
            exp.head = 0;
            exp.len = 0;
        }
    }
}

struct ExportHistoryIter<'a> {
    ring: Option<&'a ExportMemoryRing>,
    offset: usize,
}

impl<'a> Iterator for ExportHistoryIter<'a> {
    type Item = &'a MemorySample;

    fn next(&mut self) -> Option<Self::Item> {
        let ring = self.ring?;
        if self.offset >= ring.len {
            return None;
        }
        let idx = (ring.head + self.offset) % ring.samples.len();
        self.offset += 1;
        Some(&ring.samples[idx])
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.ring.map_or(0, |r| r.len.saturating_sub(self.offset));
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for ExportHistoryIter<'_> {}

struct HistoryIter<'a> {
    history: &'a ProcessHistory,
    offset: usize,
}

impl<'a> Iterator for HistoryIter<'a> {
    type Item = &'a MemorySample;

    fn next(&mut self) -> Option<Self::Item> {
        while self.offset < self.history.len {
            let idx = (self.history.head + self.offset) % HISTORY_CAPACITY;
            self.offset += 1;
            if let Some(item) = self.history.samples[idx].as_ref() {
                return Some(item);
            }
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.history.len.saturating_sub(self.offset);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for HistoryIter<'_> {}
