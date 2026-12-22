//! Deterministic concurrent regression tests for Metal callback dispatch and `PollType::Wait`
//! retirement tracking (`#8632`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;

use super::*;

const BOUND: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(30);

#[derive(Default)]
struct TestState {
    retired: u64,
    callbacks: VecDeque<(u64, Callback)>,
    running: usize,
    dispatch: Option<(ThreadId, u64)>,
}

impl TestState {
    fn queue_empty(&self) -> bool {
        self.callbacks.is_empty() && self.running == 0 && self.dispatch.is_none()
    }
}

impl DispatchState for TestState {
    fn dispatch_view(&mut self) -> DispatchView<'_> {
        DispatchView {
            retired: self.retired,
            callbacks: &mut self.callbacks,
            running: &mut self.running,
            dispatch: &mut self.dispatch,
        }
    }
}

struct Harness {
    state: Mutex<TestState>,
    lost: Mutex<Lost>,
    tracker: CallbackRetireTracker,
}

impl Harness {
    fn new(retired: u64) -> Arc<Self> {
        let st = TestState {
            retired,
            ..TestState::default()
        };
        Arc::new(Self {
            state: Mutex::new(st),
            lost: Mutex::new(Lost::default()),
            tracker: CallbackRetireTracker::default(),
        })
    }

    fn push_done(&self, at: u64, f: impl FnOnce() + Send + 'static) {
        self.state
            .lock()
            .callbacks
            .push_back((at, Callback::Done(Box::new(f))));
    }

    fn dispatch(&self) {
        dispatch_ready(&self.state, &self.lost, &self.tracker, None);
    }

    fn wait(&self, target: u64, deadline: Option<Instant>) -> bool {
        wait_callbacks_through(&self.state, &self.lost, &self.tracker, target, deadline)
    }
}

#[test]
fn wait_blocks_until_active_callback_finishes() {
    let h = Harness::new(1);
    let done = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let done_cb = Arc::clone(&done);
    h.push_done(1, move || {
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        done_cb.store(true, Ordering::Release);
    });

    let h_a = Arc::clone(&h);
    let t_a = std::thread::spawn(move || h_a.dispatch());
    entered_rx.recv_timeout(BOUND).expect("cb1 entered");

    // Non-blocking dispatch (used by `PollType::Poll`) must return immediately while busy.
    h.dispatch();
    assert!(!h.wait(1, Some(rune_core::time::now())));

    let (wait_tx, wait_rx) = mpsc::channel();
    let h_b = Arc::clone(&h);
    let t_b = std::thread::spawn(move || {
        let ok = h_b.wait(1, None);
        wait_tx.send(ok).ok();
    });

    assert!(matches!(
        wait_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert!(!done.load(Ordering::Acquire));

    release_tx.send(()).expect("release cb1");
    assert!(wait_rx.recv_timeout(BOUND).expect("waiter finished"));
    assert!(done.load(Ordering::Acquire));

    t_a.join().expect("join dispatcher");
    t_b.join().expect("join waiter");
    assert!(h.state.lock().queue_empty());
}

#[test]
fn wait_tracks_serial_zero_callbacks_and_respects_zero_timeout() {
    let h = Harness::new(0);
    let done = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let done_cb = Arc::clone(&done);
    h.push_done(0, move || {
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        done_cb.store(true, Ordering::Release);
    });

    let h_a = Arc::clone(&h);
    let t_a = std::thread::spawn(move || h_a.dispatch());
    entered_rx.recv_timeout(BOUND).expect("cb0 entered");

    assert!(!h.wait(0, Some(rune_core::time::now())));

    let (wait_tx, wait_rx) = mpsc::channel();
    let h_b = Arc::clone(&h);
    let t_b = std::thread::spawn(move || {
        let ok = h_b.wait(0, None);
        wait_tx.send(ok).ok();
    });
    assert!(matches!(
        wait_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    release_tx.send(()).expect("release cb0");
    assert!(wait_rx.recv_timeout(BOUND).expect("waiter finished"));
    assert!(done.load(Ordering::Acquire));

    t_a.join().expect("join dispatcher");
    t_b.join().expect("join waiter");
    assert!(h.state.lock().queue_empty());
}

#[test]
fn wait_wakes_when_dispatch_advances_past_target_serial() {
    let h = Harness::new(2);
    let done1 = Arc::new(AtomicBool::new(false));
    let done2 = Arc::new(AtomicBool::new(false));
    let (enter1_tx, enter1_rx) = mpsc::channel();
    let (rel1_tx, rel1_rx) = mpsc::channel::<()>();
    let (enter2_tx, enter2_rx) = mpsc::channel();
    let (rel2_tx, rel2_rx) = mpsc::channel::<()>();

    let d1 = Arc::clone(&done1);
    h.push_done(1, move || {
        enter1_tx.send(()).ok();
        rel1_rx.recv().ok();
        d1.store(true, Ordering::Release);
    });
    let d2 = Arc::clone(&done2);
    h.push_done(2, move || {
        enter2_tx.send(()).ok();
        rel2_rx.recv().ok();
        d2.store(true, Ordering::Release);
    });

    let h_a = Arc::clone(&h);
    let t_a = std::thread::spawn(move || h_a.dispatch());
    enter1_rx.recv_timeout(BOUND).expect("cb1 entered");

    let (wait1_tx, wait1_rx) = mpsc::channel();
    let h_b = Arc::clone(&h);
    let t_b = std::thread::spawn(move || {
        let ok = h_b.wait(1, None);
        wait1_tx.send(ok).ok();
    });
    assert!(matches!(
        wait1_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    rel1_tx.send(()).expect("release cb1");
    enter2_rx.recv_timeout(BOUND).expect("cb2 entered");

    // Once serial 1 finishes and serial 2 begins, waiters for serial 1 must wake immediately.
    assert!(wait1_rx.recv_timeout(BOUND).expect("wait 1 finished"));
    assert!(done1.load(Ordering::Acquire));
    assert!(!done2.load(Ordering::Acquire));
    assert!(h.wait(1, Some(rune_core::time::now())));

    rel2_tx.send(()).expect("release cb2");
    t_a.join().expect("join dispatcher");
    t_b.join().expect("join waiter");
    assert!(done2.load(Ordering::Acquire));
    assert!(h.state.lock().queue_empty());
}

#[test]
fn queued_callback_during_dispatch_is_drained_without_stranding() {
    let h = Harness::new(1);
    let order = Arc::new(Mutex::new(Vec::new()));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let order1 = Arc::clone(&order);
    h.push_done(1, move || {
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        order1.lock().push(1u32);
    });

    let h_a = Arc::clone(&h);
    let t_a = std::thread::spawn(move || h_a.dispatch());
    entered_rx.recv_timeout(BOUND).expect("cb1 entered");

    let order2 = Arc::clone(&order);
    h.push_done(1, move || order2.lock().push(2u32));
    // Active dispatcher owns the turn; this returns immediately and Thread A must drain cb2.
    h.dispatch();

    let (wait_tx, wait_rx) = mpsc::channel();
    let h_b = Arc::clone(&h);
    let t_b = std::thread::spawn(move || {
        let ok = h_b.wait(1, None);
        wait_tx.send(ok).ok();
    });
    assert!(matches!(
        wait_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    release_tx.send(()).expect("release cb1");
    assert!(wait_rx.recv_timeout(BOUND).expect("waiter finished"));
    assert_eq!(*order.lock(), vec![1, 2]);

    t_a.join().expect("join dispatcher");
    t_b.join().expect("join waiter");
    assert!(h.state.lock().queue_empty());

    // Stress the dispatch-exit boundary: a callback queued concurrently with loop exit must never
    // be stranded between checking `callbacks` and releasing `State::dispatch`.
    for _ in 0..256 {
        let h = Harness::new(1);
        let count = Arc::new(AtomicUsize::new(0));
        let start = Arc::new(Barrier::new(2));

        let c1 = Arc::clone(&count);
        h.push_done(1, move || {
            c1.fetch_add(1, Ordering::AcqRel);
        });

        let h_a = Arc::clone(&h);
        let s_a = Arc::clone(&start);
        let t_a = std::thread::spawn(move || {
            s_a.wait();
            h_a.dispatch();
        });

        start.wait();
        let c2 = Arc::clone(&count);
        h.push_done(1, move || {
            c2.fetch_add(1, Ordering::AcqRel);
        });
        h.dispatch();

        t_a.join().expect("join stress dispatcher");
        assert_eq!(count.load(Ordering::Acquire), 2);
        assert!(h.state.lock().queue_empty());
    }
}

#[test]
fn reentrant_dispatch_and_wait_do_not_deadlock() {
    let h = Harness::new(1);
    let ok = Arc::new(AtomicBool::new(false));
    let h_cb = Arc::clone(&h);
    let ok_cb = Arc::clone(&ok);
    h.push_done(1, move || {
        h_cb.dispatch();
        ok_cb.store(h_cb.wait(1, None), Ordering::Release);
    });

    h.dispatch();
    assert!(ok.load(Ordering::Acquire));
    assert!(h.state.lock().queue_empty());
}

#[test]
fn panic_during_dispatch_releases_turn_and_waiter_drains_remaining() {
    let h = Harness::new(1);
    let cb2_ran = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    h.push_done(1, move || {
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        panic!("intentional callback panic");
    });
    let ran = Arc::clone(&cb2_ran);
    h.push_done(1, move || ran.store(true, Ordering::Release));

    let h_a = Arc::clone(&h);
    let t_a = std::thread::spawn(move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h_a.dispatch())).is_err()
    });
    entered_rx.recv_timeout(BOUND).expect("panicking cb entered");

    let (wait_tx, wait_rx) = mpsc::channel();
    let h_b = Arc::clone(&h);
    let t_b = std::thread::spawn(move || {
        let ok = h_b.wait(1, None);
        wait_tx.send(ok).ok();
    });
    assert!(matches!(
        wait_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    release_tx.send(()).expect("release panicking cb");
    assert!(t_a.join().expect("join panicking dispatcher"));
    assert!(wait_rx.recv_timeout(BOUND).expect("waiter finished"));
    assert!(cb2_ran.load(Ordering::Acquire));
    t_b.join().expect("join waiter");
    assert!(h.state.lock().queue_empty());
}

#[test]
fn priority_zero_lost_callback_behind_higher_serial_blocks_lower_waiter() {
    let h = Harness::new(5);
    let lost_ran = Arc::new(AtomicBool::new(false));
    let map_failed = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    h.push_done(5, move || {
        entered_tx.send(()).ok();
        release_rx.recv().ok();
    });

    let h_a = Arc::clone(&h);
    let t_a = std::thread::spawn(move || h_a.dispatch());
    entered_rx.recv_timeout(BOUND).expect("cb5 entered");

    {
        let mut st = h.state.lock();
        h.lost.lock().message = Some("simulated device loss".to_owned());
        let lost_flag = Arc::clone(&lost_ran);
        st.callbacks.push_front((
            0,
            Callback::Done(Box::new(move || lost_flag.store(true, Ordering::Release))),
        ));
        let map_flag = Arc::clone(&map_failed);
        st.callbacks.push_back((
            10,
            Callback::Map(Box::new(move |res| {
                assert!(res.is_err());
                map_flag.store(true, Ordering::Release);
            })),
        ));
    }
    h.dispatch();

    let (wait_tx, wait_rx) = mpsc::channel();
    let h_b = Arc::clone(&h);
    let t_b = std::thread::spawn(move || {
        let ok = h_b.wait(1, None);
        wait_tx.send(ok).ok();
    });
    assert!(matches!(
        wait_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    release_tx.send(()).expect("release cb5");
    assert!(wait_rx.recv_timeout(BOUND).expect("waiter finished"));
    assert!(lost_ran.load(Ordering::Acquire));

    t_a.join().expect("join dispatcher");
    t_b.join().expect("join waiter");
    assert!(map_failed.load(Ordering::Acquire));
    assert!(h.state.lock().queue_empty());
}

#[test]
fn priority_zero_lost_callback_wakes_lower_waiter_before_next_higher_serial() {
    let h = Harness::new(5);
    let lost_ran = Arc::new(AtomicBool::new(false));
    let done5b = Arc::new(AtomicBool::new(false));
    let (enter5a_tx, enter5a_rx) = mpsc::channel();
    let (rel5a_tx, rel5a_rx) = mpsc::channel::<()>();
    let (enter_lost_tx, enter_lost_rx) = mpsc::channel();
    let (rel_lost_tx, rel_lost_rx) = mpsc::channel::<()>();
    let (enter5b_tx, enter5b_rx) = mpsc::channel();
    let (rel5b_tx, rel5b_rx) = mpsc::channel::<()>();

    h.push_done(5, move || {
        enter5a_tx.send(()).ok();
        rel5a_rx.recv().ok();
    });

    let h_a = Arc::clone(&h);
    let t_a = std::thread::spawn(move || h_a.dispatch());
    enter5a_rx.recv_timeout(BOUND).expect("cb5a entered");

    {
        let mut st = h.state.lock();
        h.lost.lock().message = Some("simulated device loss".to_owned());
        let lost_flag = Arc::clone(&lost_ran);
        st.callbacks.push_front((
            0,
            Callback::Done(Box::new(move || {
                enter_lost_tx.send(()).ok();
                rel_lost_rx.recv().ok();
                lost_flag.store(true, Ordering::Release);
            })),
        ));
        let done5b_flag = Arc::clone(&done5b);
        st.callbacks.push_back((
            5,
            Callback::Done(Box::new(move || {
                enter5b_tx.send(()).ok();
                rel5b_rx.recv().ok();
                done5b_flag.store(true, Ordering::Release);
            })),
        ));
    }

    assert!(!h.wait(1, Some(rune_core::time::now())));

    let (wait_tx, wait_rx) = mpsc::channel();
    let h_b = Arc::clone(&h);
    let t_b = std::thread::spawn(move || {
        let ok = h_b.wait(1, None);
        wait_tx.send(ok).ok();
    });
    assert!(matches!(
        wait_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    rel5a_tx.send(()).expect("release cb5a");
    enter_lost_rx.recv_timeout(BOUND).expect("lost entered");
    assert!(matches!(
        wait_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    rel_lost_tx.send(()).expect("release lost");
    enter5b_rx.recv_timeout(BOUND).expect("cb5b entered");

    // Once priority-0 loss finishes and the next serial-5 callback begins, serial-1 waiters must
    // wake immediately without blocking on cb5b.
    assert!(wait_rx.recv_timeout(BOUND).expect("waiter finished"));
    assert!(lost_ran.load(Ordering::Acquire));
    assert!(!done5b.load(Ordering::Acquire));

    rel5b_tx.send(()).expect("release cb5b");
    t_a.join().expect("join dispatcher");
    t_b.join().expect("join waiter");
    assert!(done5b.load(Ordering::Acquire));
    assert!(h.state.lock().queue_empty());
}

#[test]
fn panic_on_higher_serial_wakes_lower_waiter_for_priority_zero_lost() {
    let h = Harness::new(5);
    let order = Arc::new(Mutex::new(Vec::new()));
    let (enter_tx, enter_rx) = mpsc::channel();
    let (rel_tx, rel_rx) = mpsc::channel::<()>();

    h.push_done(5, move || {
        enter_tx.send(()).ok();
        rel_rx.recv().ok();
        panic!("intentional panic ahead of priority-0 loss");
    });

    let h_a = Arc::clone(&h);
    let t_a = std::thread::spawn(move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h_a.dispatch())).is_err()
    });
    enter_rx.recv_timeout(BOUND).expect("cb5 entered");

    {
        let mut st = h.state.lock();
        h.lost.lock().message = Some("simulated device loss".to_owned());
        let o0 = Arc::clone(&order);
        st.callbacks.push_front((0, Callback::Done(Box::new(move || o0.lock().push(0u64)))));
        let o1 = Arc::clone(&order);
        st.callbacks.push_back((1, Callback::Done(Box::new(move || o1.lock().push(1u64)))));
        let o5 = Arc::clone(&order);
        st.callbacks.push_back((5, Callback::Done(Box::new(move || o5.lock().push(5u64)))));
        let o6 = Arc::clone(&order);
        st.callbacks.push_back((6, Callback::Done(Box::new(move || o6.lock().push(6u64)))));
    }

    let (wait_tx, wait_rx) = mpsc::channel();
    let h_b = Arc::clone(&h);
    let t_b = std::thread::spawn(move || {
        let ok = h_b.wait(1, None);
        wait_tx.send(ok).ok();
    });
    assert!(matches!(
        wait_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    rel_tx.send(()).expect("release cb5");
    assert!(t_a.join().expect("join panicking dispatcher"));
    assert!(wait_rx.recv_timeout(BOUND).expect("waiter finished"));
    t_b.join().expect("join waiter");

    // Recovery drain stops after priority-0 and <= target, leaving later serials queued cleanly.
    assert_eq!(*order.lock(), vec![0, 1]);
    {
        let st = h.state.lock();
        assert_eq!(st.running, 0);
        assert!(st.dispatch.is_none());
        assert_eq!(st.callbacks.len(), 2);
        assert!(!st.queue_empty());
    }

    assert!(h.wait(5, None));
    assert_eq!(*order.lock(), vec![0, 1, 5]);
    assert!(!h.state.lock().queue_empty());

    h.dispatch();
    assert_eq!(*order.lock(), vec![0, 1, 5, 6]);
    assert!(h.state.lock().queue_empty());
}

#[test]
fn poll_until_respects_deadline_and_immediate_completion() {
    let now = rune_core::time::now();
    assert!(poll_until(|| true, now));
    assert!(!poll_until(|| false, now));

    let start = rune_core::time::now();
    let short = start
        .checked_add(Duration::from_millis(5))
        .expect("short deadline");
    assert!(!poll_until(|| false, short));
    assert!(start.elapsed() >= Duration::from_millis(5));
    assert!(start.elapsed() < BOUND);

    let mut polls = 0u32;
    let generous = rune_core::time::now()
        .checked_add(BOUND)
        .expect("generous deadline");
    assert!(poll_until(
        || {
            polls += 1;
            polls >= 3
        },
        generous
    ));
    assert_eq!(polls, 3);
}

#[test]
fn poll_wait_waits_for_concurrent_map_async_callback() {
    use crate::metal::exports;
    use crate::types::{
        BufferDescriptor, BufferUsages, DeviceDescriptor, InstanceDescriptor, MapMode, PollError,
        PollStatus, PollType, RequestAdapterOptions,
    };

    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };
    let Ok((device, queue)) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
    else {
        return;
    };

    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("retire_race_readback"),
        size: 16,
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    queue.on_submitted_work_done(move || {
        entered_tx.send(()).ok();
        release_rx.recv().ok();
    });

    let dev_a = device.clone();
    let t_a = std::thread::spawn(move || {
        dev_a.poll(PollType::Poll).expect("poll a");
    });
    entered_rx.recv_timeout(BOUND).expect("work_done entered");

    buf.slice(..).map_async(MapMode::Read, |_| {});
    assert_eq!(device.poll(PollType::Poll).expect("poll b"), PollStatus::Poll);
    assert!(matches!(
        device.poll(PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::ZERO),
        }),
        Err(PollError::Timeout)
    ));

    let (wait_tx, wait_rx) = mpsc::channel();
    let dev_b = device.clone();
    let t_b = std::thread::spawn(move || {
        let status = dev_b.poll(PollType::wait_indefinitely()).expect("poll wait");
        wait_tx.send(status).ok();
    });
    assert!(matches!(
        wait_rx.recv_timeout(QUIET),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));

    release_tx.send(()).expect("release work_done");
    assert_eq!(
        wait_rx.recv_timeout(BOUND).expect("poll wait finished"),
        PollStatus::QueueEmpty
    );
    let view = buf.slice(..).get_mapped_range().expect("mapped range");
    assert_eq!(view.len(), 16);
    drop(view);
    buf.unmap();

    t_a.join().expect("join poll a");
    t_b.join().expect("join poll b");
}

#[test]
fn device_probe_cache_is_positive_only_runs_unlocked_and_bounds_entries() {
    use crate::features::MetalCapabilities;
    use crate::metal::device::{self, DeviceProbe};

    let caps_a = MetalCapabilities { apple1: true, msl_version: (3, 1), ..MetalCapabilities::default() };
    let caps_b = MetalCapabilities { metal3: true, msl_version: (2, 4), ..MetalCapabilities::default() };
    let cache = Mutex::new(Vec::new());

    // Capabilities-only lookup populates capabilities without confirming `has_shared_event`.
    let mut cap_only_calls = 0usize;
    assert_eq!(
        device::device_capabilities_cached(&cache, 101, || {
            assert!(cache.try_lock().is_some(), "caps probe must run outside the cache mutex");
            cap_only_calls += 1;
            caps_a
        }),
        caps_a
    );
    assert_eq!(
        device::device_capabilities_cached(&cache, 101, || panic!("101 caps must stay cached")),
        caps_a
    );
    assert_eq!(cap_only_calls, 1);
    let entry_101 = cache
        .lock()
        .iter()
        .find_map(|&(id, entry)| (id == 101).then_some(entry))
        .expect("101 cached");
    assert_eq!(entry_101, DeviceProbe { capabilities: caps_a, has_shared_event: false });

    // `has_shared_event = false` is NOT cached: capabilities stay cached while `shared` re-probes
    // until it succeeds (`true`), after which neither closure runs again.
    let mut caps_calls = 0usize;
    let mut shared_calls = 0usize;
    let first = device::device_probe_cached(
        &cache,
        102,
        || {
            assert!(cache.try_lock().is_some(), "caps probe must run outside the cache mutex");
            caps_calls += 1;
            caps_a
        },
        || {
            assert!(cache.try_lock().is_some(), "shared probe must run outside the cache mutex");
            shared_calls += 1;
            false
        },
    );
    assert_eq!(first, DeviceProbe { capabilities: caps_a, has_shared_event: false });
    assert_eq!((caps_calls, shared_calls), (1, 1));

    let second = device::device_probe_cached(
        &cache,
        102,
        || panic!("102 caps must stay cached after false shared-event probe"),
        || {
            shared_calls += 1;
            true
        },
    );
    assert_eq!(second, DeviceProbe { capabilities: caps_a, has_shared_event: true });
    assert_eq!((caps_calls, shared_calls), (1, 2));

    let third = device::device_probe_cached(
        &cache,
        102,
        || panic!("102 caps must stay cached"),
        || panic!("102 positive shared-event result must stay cached"),
    );
    assert_eq!(third, DeviceProbe { capabilities: caps_a, has_shared_event: true });
    assert_eq!((caps_calls, shared_calls), (1, 2));

    // Distinct registry_id probes independently and leaves existing entries intact.
    let other = device::device_probe_cached(&cache, 202, || caps_b, || false);
    assert_eq!(other, DeviceProbe { capabilities: caps_b, has_shared_event: false });
    assert_eq!(
        device::device_capabilities_cached(&cache, 102, || panic!("102 must stay cached")),
        caps_a
    );

    // Concurrent `false` vs `true` merges keep `true` without duplicating in either order.
    let raced_keep_true = device::device_probe_cached(
        &cache,
        303,
        || {
            cache.lock().push((303, DeviceProbe { capabilities: caps_a, has_shared_event: true }));
            caps_b
        },
        || false,
    );
    assert_eq!(raced_keep_true, DeviceProbe { capabilities: caps_a, has_shared_event: true });
    assert_eq!(cache.lock().iter().filter(|&&(id, _)| id == 303).count(), 1);

    let raced_promote_true = device::device_probe_cached(
        &cache,
        404,
        || {
            cache.lock().push((404, DeviceProbe { capabilities: caps_a, has_shared_event: false }));
            caps_b
        },
        || true,
    );
    assert_eq!(raced_promote_true, DeviceProbe { capabilities: caps_a, has_shared_event: true });
    assert_eq!(cache.lock().iter().filter(|&&(id, _)| id == 404).count(), 1);

    // A stale `false` on a warm entry never downgrades a concurrent `true` promotion.
    device::device_capabilities_cached(&cache, 505, || caps_a);
    let raced_false = device::device_probe_cached(
        &cache,
        505,
        || panic!("505 caps must stay cached"),
        || {
            let mut guard = cache.lock();
            if let Some((_, entry)) = guard.iter_mut().find(|(id, _)| *id == 505) {
                entry.has_shared_event = true;
            }
            false
        },
    );
    assert!(!raced_false.has_shared_event);
    assert!(
        device::device_probe_cached(
            &cache,
            505,
            || panic!("505 caps must stay cached"),
            || panic!("505 positive cache must stay warm"),
        )
        .has_shared_event
    );

    // FIFO eviction caps the cache at MAX_DEVICE_PROBES entries.
    let bounded = Mutex::new(Vec::new());
    for i in 0..=device::MAX_DEVICE_PROBES {
        device::device_capabilities_cached(&bounded, i as u64, || caps_a);
    }
    assert_eq!(bounded.lock().len(), device::MAX_DEVICE_PROBES);
    assert!(!bounded.lock().iter().any(|&(id, _)| id == 0));
    assert!(bounded.lock().iter().any(|&(id, _)| id == device::MAX_DEVICE_PROBES as u64));
}

#[test]
fn device_probe_is_consistent_across_repeated_calls_on_first_enumerated_device() {
    use crate::metal::{self, device};

    // Exercises the first enumerated device (falling back to the system default device if empty).
    let Some(raw) = metal::devices()
        .into_iter()
        .next()
        .or_else(rune_objc::metal::create_system_default_device)
    else {
        return;
    };
    let first = device::probe(&raw);
    let second = device::probe(&raw);
    assert_eq!(first.capabilities, second.capabilities);
    assert_eq!(device::capabilities(&raw), first.capabilities);
    if first.has_shared_event {
        assert!(second.has_shared_event);
        assert!(metal::has_shared_event_device());
    }
    for info in metal::adapter_infos() {
        assert_eq!(info.driver, "rune metal");
    }
}
