//! Deterministic concurrent regression tests for Metal callback dispatch and `PollType::Wait`
//! retirement tracking (`#8632`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;

use super::*;

const BOUND: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(30);

struct Harness {
    state: Mutex<State>,
    lost: Mutex<Lost>,
    tracker: CallbackRetireTracker,
}

impl Harness {
    fn new(retired: u64) -> Arc<Self> {
        let mut st = State::default();
        st.last = retired;
        st.retired = retired;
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
        dispatch_ready(&self.state, &self.lost, &self.tracker);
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
