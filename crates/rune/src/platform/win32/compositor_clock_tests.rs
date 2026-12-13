use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};

use super::*;

#[derive(Default)]
struct FakeBackendState {
    ctrl_signaled: bool,
    park_entries: usize,
    parked_now: bool,
    dcomp_calls: usize,
    scripted: VecDeque<ClockWaitResult>,
}

struct FakeClockBackend {
    state: Mutex<FakeBackendState>,
    cv: Condvar,
}

impl FakeClockBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeBackendState::default()),
            cv: Condvar::new(),
        })
    }

    fn push_result(&self, result: ClockWaitResult) {
        let mut s = self.state.lock().unwrap();
        s.scripted.push_back(result);
        self.cv.notify_all();
    }

    fn wait_until_parked(&self, min_entries: usize) {
        let mut s = self.state.lock().unwrap();
        let (guard, timed_out) = self
            .cv
            .wait_timeout_while(s, Duration::from_secs(3), |st| {
                !st.parked_now || st.park_entries < min_entries
            })
            .unwrap();
        s = guard;
        assert!(
            !timed_out.timed_out(),
            "worker did not park (parked_now={}, entries={})",
            s.parked_now,
            s.park_entries
        );
    }

    fn dcomp_calls(&self) -> usize {
        self.state.lock().unwrap().dcomp_calls
    }
}

impl ClockBackend for Arc<FakeClockBackend> {
    fn reset_control(&self) {
        let mut s = self.state.lock().unwrap();
        s.ctrl_signaled = false;
    }

    fn signal_control(&self) {
        let mut s = self.state.lock().unwrap();
        s.ctrl_signaled = true;
        self.cv.notify_all();
    }

    fn wait_control_infinite(&self) {
        let mut s = self.state.lock().unwrap();
        s.park_entries += 1;
        s.parked_now = true;
        self.cv.notify_all();
        while !s.ctrl_signaled {
            s = self.cv.wait(s).unwrap();
        }
        s.parked_now = false;
    }

    fn wait_compositor_clock(&self, _timeout_ms: u32) -> ClockWaitResult {
        let mut s = self.state.lock().unwrap();
        s.dcomp_calls += 1;
        self.cv.notify_all();
        loop {
            if let Some(res) = s.scripted.pop_front() {
                return res;
            }
            if s.ctrl_signaled {
                return ClockWaitResult::ControlSignaled;
            }
            s = self.cv.wait(s).unwrap();
        }
    }

    fn backoff_after_error(&self, _timeout_ms: u32) {
        let mut s = self.state.lock().unwrap();
        if !s.ctrl_signaled {
            let (guard, _) = self
                .cv
                .wait_timeout_while(s, Duration::from_millis(5), |st| !st.ctrl_signaled)
                .unwrap();
            s = guard;
        }
        drop(s);
    }
}

struct TestHub {
    backend: Arc<FakeClockBackend>,
    inner: Arc<HubInner<Arc<FakeClockBackend>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestHub {
    fn start() -> Self {
        let backend = FakeClockBackend::new();
        let inner = HubInner::new(Arc::clone(&backend));
        let worker_inner = Arc::clone(&inner);
        let thread = std::thread::Builder::new()
            .name("test-dcomp-clock".into())
            .spawn(move || run_clock_loop(worker_inner, COMPOSITOR_WAIT_TIMEOUT_MS))
            .expect("spawn test clock thread");
        Self {
            backend,
            inner,
            thread: Some(thread),
        }
    }
}

impl Drop for TestHub {
    fn drop(&mut self) {
        self.inner.shutdown();
        if let Some(handle) = self.thread.take() {
            handle.join().expect("join test clock thread");
        }
    }
}

#[test]
fn build_gate_rejects_windows_10_and_accepts_windows_11() {
    assert!(!build_supports_compositor_clock(None));
    assert!(!build_supports_compositor_clock(Some(10_240)));
    assert!(!build_supports_compositor_clock(Some(19_045)));
    assert!(!build_supports_compositor_clock(Some(21_999)));
    assert!(build_supports_compositor_clock(Some(22_000)));
    assert!(build_supports_compositor_clock(Some(22_621)));
    assert!(build_supports_compositor_clock(Some(26_100)));
}

#[test]
fn classify_dcomp_wait_result_maps_win32_codes_and_timeout_bounds() {
    assert_eq!(
        classify_dcomp_wait_result(WAIT_OBJECT_0),
        ClockWaitResult::ControlSignaled
    );
    assert_eq!(
        classify_dcomp_wait_result(WAIT_OBJECT_0 + 1),
        ClockWaitResult::VblankTick
    );
    assert_eq!(
        classify_dcomp_wait_result(WAIT_TIMEOUT),
        ClockWaitResult::Timeout
    );
    assert_eq!(classify_dcomp_wait_result(u32::MAX), ClockWaitResult::Error);
    assert_eq!(
        classify_dcomp_wait_result(WAIT_OBJECT_0 + 2),
        ClockWaitResult::Error
    );
    assert!(
        (40..=100).contains(&COMPOSITOR_WAIT_TIMEOUT_MS),
        "timeout must stay bounded in 40..=100 ms"
    );
}

#[test]
fn subscriber_zero_to_one_to_zero_parks_and_wakes_with_zero_idle_dcomp_calls() {
    let hub = TestHub::start();
    // Starts with 0 subscribers -> immediately parks with 0 DComp calls.
    hub.backend.wait_until_parked(1);
    assert_eq!(hub.backend.dcomp_calls(), 0);

    // Subscribe 0 -> 1 wakes the thread and delivers vblank ticks.
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    let sub_id = hub.inner.subscribe(Arc::new(move || {
        wakes_clone.fetch_add(1, Ordering::Release);
    }));
    assert_eq!(hub.inner.active_subscribers(), 1);

    hub.backend.push_result(ClockWaitResult::VblankTick);
    hub.backend.push_result(ClockWaitResult::VblankTick);

    let deadline = crate::time::now() + Duration::from_secs(3);
    while wakes.load(Ordering::Acquire) < 2 && crate::time::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(wakes.load(Ordering::Acquire), 2);
    assert_eq!(hub.inner.counters().tick_seq, 2);

    // Unsubscribe 1 -> 0 wakes the in-flight DComp wait and parks the thread cleanly.
    hub.inner.unsubscribe(sub_id);
    assert_eq!(hub.inner.active_subscribers(), 0);
    hub.backend.wait_until_parked(2);
    let calls_at_park = hub.backend.dcomp_calls();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(
        hub.backend.dcomp_calls(),
        calls_at_park,
        "parked hub must make zero DComp calls while idle"
    );
}

#[test]
fn fanout_runs_outside_mutex_and_isolates_panicking_subscribers() {
    let hub = TestHub::start();
    hub.backend.wait_until_parked(1);

    // Subscriber 1 panics when woken; Subscriber 2 re-entrantly unsubscribes itself (would
    // deadlock if fanout held the mutex!) and records its wake.
    let _panic_sub = hub.inner.subscribe(Arc::new(|| {
        panic!("intentional subscriber wake panic");
    }));

    let healthy_woke = Arc::new(AtomicBool::new(false));
    let healthy_flag = Arc::clone(&healthy_woke);
    let inner_for_cb = Arc::clone(&hub.inner);
    let self_id = Arc::new(AtomicU64::new(0));
    let self_id_cb = Arc::clone(&self_id);
    let id2 = hub.inner.subscribe(Arc::new(move || {
        healthy_flag.store(true, Ordering::Release);
        let id = self_id_cb.load(Ordering::Acquire);
        if id != 0 {
            inner_for_cb.unsubscribe(id);
        }
    }));
    self_id.store(id2, Ordering::Release);

    hub.backend.push_result(ClockWaitResult::VblankTick);
    let deadline = crate::time::now() + Duration::from_secs(3);
    while !healthy_woke.load(Ordering::Acquire) && crate::time::now() < deadline {
        std::thread::yield_now();
    }
    assert!(
        healthy_woke.load(Ordering::Acquire),
        "healthy subscriber must still be woken after an earlier subscriber panicked"
    );
    // Subscriber 2 unsubscribed itself inside its own waker without deadlocking.
    let deadline = crate::time::now() + Duration::from_secs(3);
    while hub.inner.active_subscribers() != 1 && crate::time::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(hub.inner.active_subscribers(), 1);

    // Timeout and error results increment their respective counters and wake subscribers.
    hub.backend.push_result(ClockWaitResult::Timeout);
    hub.backend.push_result(ClockWaitResult::Error);
    let deadline = crate::time::now() + Duration::from_secs(3);
    while hub.inner.counters().error_seq < 1 && crate::time::now() < deadline {
        std::thread::yield_now();
    }
    let counters = hub.inner.counters();
    assert_eq!(counters.tick_seq, 1);
    assert_eq!(counters.timeout_seq, 1);
    assert_eq!(counters.error_seq, 1);
}