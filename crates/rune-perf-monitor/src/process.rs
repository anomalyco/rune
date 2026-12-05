//! Demand-driven, off-UI-thread process memory sampling and bounded process history.

use std::sync::Arc;
use std::time::Duration;

use rune::time::Instant;
use rune_perf::live::RssTrend;

const HISTORY_CAPACITY: usize = 24;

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
    /// Blocking I/O on Linux (`/proc/self/status`) and allocates FD lists on macOS: invoke from
    /// a background worker thread, never on the UI thread hot path. Performs no OS calls on
    /// `wasm32`.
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
            let usage = procwatch::usage();
            let heap_live_bytes = procwatch::alloc::live_bytes();
            Self { at: rune::time::now(), usage, heap_live_bytes }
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
mod native {
    use std::sync::{Arc, Condvar, Mutex};

    use super::MemorySample;

    #[derive(Default)]
    struct State {
        subscribers: usize,
        worker_running: bool,
        requested: bool,
        in_flight: bool,
        latest: Option<MemorySample>,
    }

    pub(super) struct Inner {
        state: Mutex<State>,
        wake: Condvar,
    }

    impl Default for Inner {
        fn default() -> Self {
            Self { state: Mutex::new(State::default()), wake: Condvar::new() }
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
                st.requested = false;
                st.latest = None;
                self.wake.notify_all();
            }
        }

        pub(super) fn request(self: &Arc<Self>) {
            let spawn_needed = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.subscribers == 0 || st.in_flight || st.requested {
                    return;
                }
                st.requested = true;
                let need_spawn = !st.worker_running;
                if need_spawn {
                    st.worker_running = true;
                }
                self.wake.notify_one();
                need_spawn
            };

            if spawn_needed {
                let inner = Arc::clone(self);
                let spawned = std::thread::Builder::new()
                    .name("rune-perf-memory".into())
                    .spawn(move || worker_loop(inner));
                if spawned.is_err() {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.worker_running = false;
                    st.requested = false;
                }
            }
        }

        pub(super) fn latest(&self) -> Option<MemorySample> {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).latest
        }
    }

    fn worker_loop(inner: Arc<Inner>) {
        loop {
            {
                let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                while st.subscribers > 0 && !st.requested {
                    st = inner.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                }
                if st.subscribers == 0 {
                    st.worker_running = false;
                    return;
                }
                st.requested = false;
                st.in_flight = true;
            }

            let sample = MemorySample::read();

            {
                let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.in_flight = false;
                if st.subscribers > 0 {
                    st.latest = Some(sample);
                }
                if st.subscribers == 0 {
                    st.worker_running = false;
                    return;
                }
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use std::sync::Arc;

    use super::MemorySample;

    #[derive(Default)]
    pub(super) struct Inner;

    impl Inner {
        pub(super) fn subscribe(&self) {}
        pub(super) fn unsubscribe(&self) {}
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
    pub fn subscribe(&self) -> SamplingLease {
        self.inner.subscribe();
        SamplingLease { inner: Arc::clone(&self.inner) }
    }

    pub fn latest(&self) -> Option<MemorySample> {
        self.inner.latest()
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
    pub fn request(&self) {
        self.inner.request();
    }
}

impl Drop for SamplingLease {
    fn drop(&mut self) {
        self.inner.unsubscribe();
    }
}

/// Bounded per-process memory history shared across windows, with OLS resident memory trend and
/// signed rest-reclaim delta tracking.
#[derive(Clone, Debug)]
pub struct ProcessHistory {
    samples: [Option<MemorySample>; HISTORY_CAPACITY],
    head: usize,
    len: usize,
    origin: Option<Instant>,
    trend: RssTrend,
    last_rest: Option<RestReclaim>,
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
        }
    }
}

impl ProcessHistory {
    pub fn push(&mut self, sample: MemorySample) {
        if self.len > 0 {
            let back_idx = (self.head + self.len - 1) % HISTORY_CAPACITY;
            if let Some(last) = self.samples[back_idx] {
                if sample.at < last.at {
                    return;
                }
                if sample.at == last.at {
                    self.samples[back_idx] = Some(sample);
                    if let (Some(origin), Some(rss)) = (self.origin, sample.usage.resident) {
                        self.trend.push(sample.at.saturating_duration_since(origin), rss);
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
        if let Some(rss) = sample.usage.resident {
            self.trend.push(sample.at.saturating_duration_since(origin), rss);
        }
    }

    pub fn samples(&self) -> impl Iterator<Item = &MemorySample> + '_ {
        HistoryIter { history: self, offset: 0 }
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

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
        self.origin = None;
        self.trend.clear();
        self.last_rest = None;
    }
}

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
}