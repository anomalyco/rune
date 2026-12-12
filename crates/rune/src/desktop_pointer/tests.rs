use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

use super::*;

#[derive(Default)]
struct MockState {
    installs: AtomicUsize,
    teardowns: AtomicUsize,
    shutdown_calls: AtomicUsize,
    fail_next: Mutex<Option<DesktopPointerError>>,
    sink: Mutex<Option<SampleSink>>,
}

struct MockDirectBackend(Arc<MockState>);

impl PointerBackend for MockDirectBackend {
    type Handle = u64;
    const MODE: DispatchMode = DispatchMode::Direct;

    fn start(
        &self,
        generation: u64,
        on_sample: SampleSink,
    ) -> Result<Self::Handle, DesktopPointerError> {
        if let Some(err) = self.0.fail_next.lock().unwrap().take() {
            return Err(err);
        }
        self.0.installs.fetch_add(1, Ordering::SeqCst);
        *self.0.sink.lock().unwrap() = Some(on_sample);
        Ok(generation)
    }

    fn stop(&self, _handle: Self::Handle) {
        *self.0.sink.lock().unwrap() = None;
        self.0.teardowns.fetch_add(1, Ordering::SeqCst);
    }

    fn shutdown_backend(&self) {
        self.0.shutdown_calls.fetch_add(1, Ordering::SeqCst);
    }
}

struct MockQueuedBackend(Arc<MockState>);

impl PointerBackend for MockQueuedBackend {
    type Handle = u64;
    const MODE: DispatchMode = DispatchMode::Queued;

    fn start(
        &self,
        generation: u64,
        on_sample: SampleSink,
    ) -> Result<Self::Handle, DesktopPointerError> {
        if let Some(err) = self.0.fail_next.lock().unwrap().take() {
            return Err(err);
        }
        self.0.installs.fetch_add(1, Ordering::SeqCst);
        *self.0.sink.lock().unwrap() = Some(on_sample);
        Ok(generation)
    }

    fn stop(&self, _handle: Self::Handle) {
        *self.0.sink.lock().unwrap() = None;
        self.0.teardowns.fetch_add(1, Ordering::SeqCst);
    }

    fn shutdown_backend(&self) {
        self.0.shutdown_calls.fetch_add(1, Ordering::SeqCst);
    }
}

fn emit_mock(state: &MockState, event: DesktopPointerEvent) {
    let sink = state.sink.lock().unwrap().clone().expect("backend must be running");
    sink(event);
}

fn stamped(seq: u64, event: DesktopPointerEvent) -> StampedEvent {
    StampedEvent { seq, event }
}

#[test]
fn event_helpers_and_negative_coordinates() {
    let mv = DesktopPointerEvent::move_to(-120.5, -45.25);
    assert_eq!(mv.position(), (-120.5, -45.25));
    assert_eq!(mv.button(), None);
    assert_eq!(mv.kind, DesktopPointerKind::Move);

    let dn = DesktopPointerEvent::down(10.0, 20.0, PointerButton::Secondary);
    assert_eq!(dn.position(), (10.0, 20.0));
    assert_eq!(dn.button(), Some(PointerButton::Secondary));
    assert_eq!(dn.kind, DesktopPointerKind::Down(PointerButton::Secondary));

    let up = DesktopPointerEvent::up(10.0, 20.0, PointerButton::Back);
    assert_eq!(up.button(), Some(PointerButton::Back));
    assert_eq!(up.kind, DesktopPointerKind::Up(PointerButton::Back));
}

#[test]
fn error_display_and_std_error_impl() {
    for err in [
        DesktopPointerError::Unsupported,
        DesktopPointerError::PermissionDenied,
        DesktopPointerError::NotRunning,
        DesktopPointerError::Backend("hook failed".into()),
    ] {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
    assert!(DesktopPointerError::Backend("boom".into()).to_string().contains("boom"));
}

#[test]
fn sample_ring_preserves_all_moves_below_capacity_and_coalesces_only_at_capacity() {
    let mut ring = SampleRing::with_capacity(4);
    ring.push(stamped(1, DesktopPointerEvent::move_to(1.0, 0.0)));
    ring.push(stamped(2, DesktopPointerEvent::move_to(2.0, 0.0)));
    ring.push(stamped(3, DesktopPointerEvent::move_to(3.0, 0.0)));
    ring.push(stamped(4, DesktopPointerEvent::move_to(4.0, 0.0)));
    assert_eq!(ring.len(), 4);

    // At capacity: consecutive Moves coalesce in place on the tail.
    ring.push(stamped(5, DesktopPointerEvent::move_to(5.0, 0.0)));
    ring.push(stamped(6, DesktopPointerEvent::move_to(6.0, 0.0)));
    assert_eq!(ring.len(), 4);

    let mut out = Vec::new();
    ring.drain_into(&mut out);
    assert_eq!(
        out,
        vec![
            stamped(1, DesktopPointerEvent::move_to(1.0, 0.0)),
            stamped(2, DesktopPointerEvent::move_to(2.0, 0.0)),
            stamped(3, DesktopPointerEvent::move_to(3.0, 0.0)),
            stamped(6, DesktopPointerEvent::move_to(6.0, 0.0)),
        ]
    );
}

#[test]
fn sample_ring_enforces_hard_capacity_bound_and_prefers_button_edges_over_moves() {
    let mut ring = SampleRing::with_capacity(4);
    ring.push(stamped(1, DesktopPointerEvent::move_to(1.0, 0.0)));
    ring.push(stamped(2, DesktopPointerEvent::move_to(2.0, 0.0)));
    ring.push(stamped(3, DesktopPointerEvent::down(2.0, 0.0, PointerButton::Primary)));
    ring.push(stamped(4, DesktopPointerEvent::move_to(3.0, 0.0)));
    assert_eq!(ring.len(), 4);

    // Up at capacity coalesces oldest adjacent Move pair and preserves Down + Up.
    ring.push(stamped(5, DesktopPointerEvent::up(3.0, 0.0, PointerButton::Primary)));
    assert_eq!(ring.len(), 4);

    // More Down/Up evict remaining Moves first while never exceeding capacity.
    ring.push(stamped(6, DesktopPointerEvent::down(4.0, 0.0, PointerButton::Secondary)));
    assert_eq!(ring.len(), 4);
    ring.push(stamped(7, DesktopPointerEvent::up(4.0, 0.0, PointerButton::Secondary)));
    assert_eq!(ring.len(), 4);

    // Now all 4 slots hold Down/Up edges. An incoming Move must be skipped rather than evicting a
    // button edge or growing past capacity.
    ring.push(stamped(8, DesktopPointerEvent::move_to(99.0, 99.0)));
    assert_eq!(ring.len(), 4);

    // Under pure-edge overload (every slot already holds Down/Up), the ring enforces the hard
    // capacity cap by dropping the oldest entry at the front and never allocating past cap.
    ring.push(stamped(9, DesktopPointerEvent::down(5.0, 0.0, PointerButton::Middle)));
    assert_eq!(ring.len(), 4);
    ring.push(stamped(10, DesktopPointerEvent::up(5.0, 0.0, PointerButton::Middle)));
    assert_eq!(ring.len(), 4);

    let mut out = Vec::new();
    ring.drain_into(&mut out);
    assert_eq!(
        out.into_iter().map(|s| s.event).collect::<Vec<_>>(),
        vec![
            DesktopPointerEvent::down(4.0, 0.0, PointerButton::Secondary),
            DesktopPointerEvent::up(4.0, 0.0, PointerButton::Secondary),
            DesktopPointerEvent::down(5.0, 0.0, PointerButton::Middle),
            DesktopPointerEvent::up(5.0, 0.0, PointerButton::Middle),
        ]
    );
}

#[test]
fn hub_lazy_install_teardown_and_not_running_lifecycle() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));

    assert_eq!(hub.subscribe(Box::new(|_| {})).unwrap_err(), DesktopPointerError::NotRunning);
    assert_eq!(state.installs.load(Ordering::SeqCst), 0);

    hub.enter_running(Arc::new(|| true));

    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let seen_a_cb = Arc::clone(&seen_a);
    let sub_a = hub.subscribe(Box::new(move |ev| seen_a_cb.lock().unwrap().push(ev))).unwrap();
    assert_eq!(state.installs.load(Ordering::SeqCst), 1);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 0);

    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let seen_b_cb = Arc::clone(&seen_b);
    let sub_b = hub.subscribe(Box::new(move |ev| seen_b_cb.lock().unwrap().push(ev))).unwrap();
    assert_eq!(state.installs.load(Ordering::SeqCst), 1);

    let ev1 = DesktopPointerEvent::move_to(12.0, 34.0);
    emit_mock(&state, ev1);
    assert_eq!(*seen_a.lock().unwrap(), vec![ev1]);
    assert_eq!(*seen_b.lock().unwrap(), vec![ev1]);

    drop(sub_a);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 0);
    let ev2 = DesktopPointerEvent::down(12.0, 34.0, PointerButton::Primary);
    emit_mock(&state, ev2);
    assert_eq!(*seen_a.lock().unwrap(), vec![ev1]);
    assert_eq!(*seen_b.lock().unwrap(), vec![ev1, ev2]);

    drop(sub_b);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);

    let sub_c = hub.subscribe(Box::new(|_| {})).unwrap();
    assert_eq!(state.installs.load(Ordering::SeqCst), 2);
    drop(sub_c);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 2);

    hub.shutdown();
    assert_eq!(hub.subscribe(Box::new(|_| {})).unwrap_err(), DesktopPointerError::NotRunning);
}

#[test]
fn hub_backend_install_failure_cleans_up_slot_and_allows_retry() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    *state.fail_next.lock().unwrap() = Some(DesktopPointerError::PermissionDenied);
    assert_eq!(
        hub.subscribe(Box::new(|_| {})).unwrap_err(),
        DesktopPointerError::PermissionDenied
    );
    assert_eq!(state.installs.load(Ordering::SeqCst), 0);

    let sub = hub.subscribe(Box::new(|_| {})).unwrap();
    assert_eq!(state.installs.load(Ordering::SeqCst), 1);
    drop(sub);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);
}

#[test]
fn hub_reentrant_drop_inside_callback_tombstones_and_tears_down_without_deadlock() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    let slot: Arc<Mutex<Option<DesktopPointerSubscription>>> = Arc::new(Mutex::new(None));
    let slot_cb = Arc::clone(&slot);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);

    let sub = hub
        .subscribe(Box::new(move |_| {
            calls_cb.fetch_add(1, Ordering::SeqCst);
            let own = slot_cb.lock().unwrap().take();
            drop(own);
        }))
        .unwrap();
    *slot.lock().unwrap() = Some(sub);

    emit_mock(&state, DesktopPointerEvent::move_to(5.0, 6.0));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);

    hub.dispatch(DesktopPointerEvent::move_to(7.0, 8.0));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn hub_cross_thread_drop_waits_for_inflight_callback_and_closure_drop() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let callback_finished = Arc::new(AtomicBool::new(false));
    let closure_dropped = Arc::new(AtomicBool::new(false));

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let flag = DropFlag(Arc::clone(&closure_dropped));
    let cb_done = Arc::clone(&callback_finished);
    let sub = hub
        .subscribe(Box::new(move |_| {
            let _ = &flag;
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            cb_done.store(true, Ordering::SeqCst);
        }))
        .unwrap();

    let (drop_returned_tx, drop_returned_rx) = std::sync::mpsc::sync_channel(1);
    let dropper = std::thread::spawn(move || {
        entered_rx.recv().unwrap();
        // Must block until the active callback and its closure Drop both complete.
        drop(sub);
        drop_returned_tx.send(()).unwrap();
    });

    let hub_dispatch = Arc::clone(&hub);
    let dispatch_thread = std::thread::spawn(move || {
        hub_dispatch.dispatch(DesktopPointerEvent::move_to(1.0, 1.0));
    });

    // Give dropper a brief window to enter drop(sub) while callback is blocked.
    assert!(
        drop_returned_rx.recv_timeout(std::time::Duration::from_millis(30)).is_err(),
        "cross-thread drop must not return while callback is still executing"
    );
    assert!(!callback_finished.load(Ordering::SeqCst));

    // Allow the active callback to finish; dropper must now unblock only after completion + drop.
    release_tx.send(()).unwrap();
    drop_returned_rx.recv().unwrap();
    assert!(callback_finished.load(Ordering::SeqCst), "callback must finish before drop returns");
    assert!(closure_dropped.load(Ordering::SeqCst), "closure must drop before drop returns");
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1, "1 -> 0 teardown must finish before drop returns");

    dropper.join().unwrap();
    dispatch_thread.join().unwrap();
}

#[test]
fn hub_resubscription_never_receives_stale_queued_or_mid_drain_events() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockQueuedBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    // 1. Queued events captured before 1 -> 0 teardown are cleared and never reach a new sub.
    let sub_old = hub.subscribe(Box::new(|_| {})).unwrap();
    emit_mock(&state, DesktopPointerEvent::move_to(1.0, 1.0));
    emit_mock(&state, DesktopPointerEvent::down(1.0, 1.0, PointerButton::Primary));
    drop(sub_old);

    let seen_fresh = Arc::new(Mutex::new(Vec::new()));
    let seen_fresh_cb = Arc::clone(&seen_fresh);
    let sub_fresh = hub
        .subscribe(Box::new(move |ev| seen_fresh_cb.lock().unwrap().push(ev)))
        .unwrap();
    hub.drain();
    assert!(seen_fresh.lock().unwrap().is_empty(), "post-teardown sub must see zero stale events");
    drop(sub_fresh);

    // 2. Mid-drain resubscription: even events already popped into drain()'s local batch must not
    // reach a subscriber created while an earlier event in that batch is running.
    let sub_b_holder: Arc<Mutex<Option<DesktopPointerSubscription>>> = Arc::new(Mutex::new(None));
    let sub_b_events = Arc::new(Mutex::new(Vec::new()));
    let sub_a_holder: Arc<Mutex<Option<DesktopPointerSubscription>>> = Arc::new(Mutex::new(None));

    let hub_cb = Arc::clone(&hub);
    let holder_a_cb = Arc::clone(&sub_a_holder);
    let holder_b_cb = Arc::clone(&sub_b_holder);
    let events_b_cb = Arc::clone(&sub_b_events);
    let sub_a = hub
        .subscribe(Box::new(move |_| {
            // Subscribe B while batch [e1, e2, e3] is mid-drain, and drop A.
            let b_seen = Arc::clone(&events_b_cb);
            let sub_b = hub_cb
                .subscribe(Box::new(move |ev| b_seen.lock().unwrap().push(ev)))
                .unwrap();
            *holder_b_cb.lock().unwrap() = Some(sub_b);
            let own = holder_a_cb.lock().unwrap().take();
            drop(own);
        }))
        .unwrap();
    *sub_a_holder.lock().unwrap() = Some(sub_a);

    emit_mock(&state, DesktopPointerEvent::move_to(10.0, 0.0));
    emit_mock(&state, DesktopPointerEvent::move_to(20.0, 0.0));
    emit_mock(&state, DesktopPointerEvent::down(20.0, 0.0, PointerButton::Primary));
    hub.drain();

    assert!(
        sub_b_events.lock().unwrap().is_empty(),
        "mid-drain subscriber must not receive pre-subscription events from the same drain batch"
    );

    // Events emitted AFTER sub_b subscribed DO reach sub_b.
    let after = DesktopPointerEvent::up(20.0, 0.0, PointerButton::Primary);
    emit_mock(&state, after);
    hub.drain();
    assert_eq!(*sub_b_events.lock().unwrap(), vec![after]);
}

#[test]
fn hub_concurrent_worker_and_main_thread_install_never_deadlocks() {
    struct PendingJob {
        generation: u64,
        sink: SampleSink,
        reply: std::sync::mpsc::SyncSender<Result<u64, DesktopPointerError>>,
    }

    struct MockMainThreadBackend {
        main_tid: ThreadId,
        pending: Mutex<Option<PendingJob>>,
        worker_entered: std::sync::mpsc::SyncSender<()>,
        installs: AtomicUsize,
        teardowns: AtomicUsize,
        sink: Mutex<Option<SampleSink>>,
    }

    impl PointerBackend for MockMainThreadBackend {
        type Handle = u64;
        const MODE: DispatchMode = DispatchMode::Direct;

        fn start(
            &self,
            generation: u64,
            on_sample: SampleSink,
        ) -> Result<Self::Handle, DesktopPointerError> {
            if std::thread::current().id() == self.main_tid {
                self.installs.fetch_add(1, Ordering::SeqCst);
                *self.sink.lock().unwrap() = Some(on_sample);
                return Ok(generation);
            }
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            *self.pending.lock().unwrap() = Some(PendingJob { generation, sink: on_sample, reply: tx });
            self.worker_entered.send(()).ok();
            rx.recv().unwrap_or(Err(DesktopPointerError::NotRunning))
        }

        fn stop(&self, _handle: Self::Handle) {
            *self.sink.lock().unwrap() = None;
            self.teardowns.fetch_add(1, Ordering::SeqCst);
        }

        fn can_drive_pending_start(&self) -> bool {
            std::thread::current().id() == self.main_tid
        }

        fn drive_pending_start(&self) -> bool {
            if std::thread::current().id() != self.main_tid {
                return false;
            }
            let job = self.pending.lock().unwrap().take();
            if let Some(job) = job {
                self.installs.fetch_add(1, Ordering::SeqCst);
                *self.sink.lock().unwrap() = Some(job.sink);
                job.reply.send(Ok(job.generation)).ok();
                true
            } else {
                false
            }
        }

        fn shutdown_backend(&self) {
            if let Some(job) = self.pending.lock().unwrap().take() {
                job.reply.send(Err(DesktopPointerError::NotRunning)).ok();
            }
        }
    }

    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let installs = Arc::new(AtomicUsize::new(0));
    let teardowns = Arc::new(AtomicUsize::new(0));
    struct SharedMainBackend {
        inner: MockMainThreadBackend,
        installs: Arc<AtomicUsize>,
        teardowns: Arc<AtomicUsize>,
    }
    impl PointerBackend for SharedMainBackend {
        type Handle = u64;
        const MODE: DispatchMode = DispatchMode::Direct;
        fn start(&self, g: u64, s: SampleSink) -> Result<Self::Handle, DesktopPointerError> {
            self.inner.start(g, s)
        }
        fn stop(&self, h: Self::Handle) {
            self.inner.stop(h);
            self.teardowns.store(self.inner.teardowns.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        fn can_drive_pending_start(&self) -> bool {
            self.inner.can_drive_pending_start()
        }
        fn drive_pending_start(&self) -> bool {
            let drove = self.inner.drive_pending_start();
            self.installs.store(self.inner.installs.load(Ordering::SeqCst), Ordering::SeqCst);
            drove
        }
        fn shutdown_backend(&self) {
            self.inner.shutdown_backend();
        }
    }
    let backend = SharedMainBackend {
        inner: MockMainThreadBackend {
            main_tid: std::thread::current().id(),
            pending: Mutex::new(None),
            worker_entered: entered_tx,
            installs: AtomicUsize::new(0),
            teardowns: AtomicUsize::new(0),
            sink: Mutex::new(None),
        },
        installs: Arc::clone(&installs),
        teardowns: Arc::clone(&teardowns),
    };
    let hub = Hub::new(backend);
    hub.enter_running(Arc::new(|| true));

    // Worker initiates 0 -> 1 install and waits for main thread.
    let worker_seen = Arc::new(Mutex::new(Vec::new()));
    let worker_seen_cb = Arc::clone(&worker_seen);
    let hub_worker = Arc::clone(&hub);
    let worker = std::thread::spawn(move || {
        hub_worker
            .subscribe(Box::new(move |ev| worker_seen_cb.lock().unwrap().push(ev)))
            .unwrap()
    });

    // Wait until worker is parked waiting on main thread, then subscribe on main thread!
    entered_rx.recv().unwrap();
    let main_seen = Arc::new(Mutex::new(Vec::new()));
    let main_seen_cb = Arc::clone(&main_seen);
    let sub_main = hub
        .subscribe(Box::new(move |ev| main_seen_cb.lock().unwrap().push(ev)))
        .unwrap();
    let sub_worker = worker.join().unwrap();

    let ev = DesktopPointerEvent::down(42.0, 24.0, PointerButton::Primary);
    hub.dispatch(ev);
    assert_eq!(*worker_seen.lock().unwrap(), vec![ev]);
    assert_eq!(*main_seen.lock().unwrap(), vec![ev]);

    assert_eq!(installs.load(Ordering::SeqCst), 1, "shared backend must install exactly once");
    drop(sub_main);
    assert_eq!(teardowns.load(Ordering::SeqCst), 0);
    drop(sub_worker);
    assert_eq!(teardowns.load(Ordering::SeqCst), 1);
}

#[test]
fn hub_shutdown_cancels_pending_install_and_flushes_deferred_teardown() {
    struct PendingJob {
        reply: std::sync::mpsc::SyncSender<Result<u64, DesktopPointerError>>,
    }

    struct DeferredState {
        pending: Mutex<Option<PendingJob>>,
        deferred_monitors_alive: AtomicBool,
        entered_tx: std::sync::mpsc::SyncSender<()>,
    }

    struct DeferredBackend(Arc<DeferredState>);

    impl PointerBackend for DeferredBackend {
        type Handle = u64;
        const MODE: DispatchMode = DispatchMode::Direct;

        fn start(
            &self,
            _generation: u64,
            _on_sample: SampleSink,
        ) -> Result<Self::Handle, DesktopPointerError> {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            *self.0.pending.lock().unwrap() = Some(PendingJob { reply: tx });
            self.0.entered_tx.send(()).ok();
            rx.recv().unwrap_or(Err(DesktopPointerError::NotRunning))
        }

        fn stop(&self, _handle: Self::Handle) {
            // Simulate an off-thread macOS drop leaving deferred monitor cleanup pending.
            self.0.deferred_monitors_alive.store(true, Ordering::SeqCst);
        }

        fn shutdown_backend(&self) {
            if let Some(job) = self.0.pending.lock().unwrap().take() {
                job.reply.send(Err(DesktopPointerError::NotRunning)).ok();
            }
            self.0.deferred_monitors_alive.store(false, Ordering::SeqCst);
        }
    }

    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let state = Arc::new(DeferredState {
        pending: Mutex::new(None),
        deferred_monitors_alive: AtomicBool::new(true),
        entered_tx,
    });
    let hub = Hub::new(DeferredBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    let hub_worker = Arc::clone(&hub);
    let worker = std::thread::spawn(move || hub_worker.subscribe(Box::new(|_| {})));

    entered_rx.recv().unwrap();
    // shutdown() must synchronously cancel the pending install AND clear deferred monitors.
    hub.shutdown();
    assert!(!state.deferred_monitors_alive.load(Ordering::SeqCst));
    assert_eq!(worker.join().unwrap().unwrap_err(), DesktopPointerError::NotRunning);
}

#[test]
fn hub_catch_unwind_isolates_panicking_subscriber_from_siblings() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    let _bad = hub.subscribe(Box::new(|_| panic!("observer boom"))).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let _good = hub.subscribe(Box::new(move |ev| seen_cb.lock().unwrap().push(ev))).unwrap();

    let ev = DesktopPointerEvent::down(50.0, 60.0, PointerButton::Primary);
    emit_mock(&state, ev);
    assert_eq!(*seen.lock().unwrap(), vec![ev]);
}

#[test]
fn hub_queued_mode_coalesces_wakes_and_drains_in_fifo_order() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockQueuedBackend(Arc::clone(&state)));
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    hub.enter_running(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
        true
    }));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let _sub = hub.subscribe(Box::new(move |ev| seen_cb.lock().unwrap().push(ev))).unwrap();

    for i in 0..50 {
        emit_mock(&state, DesktopPointerEvent::move_to(i as f32, 0.0));
    }
    emit_mock(&state, DesktopPointerEvent::down(50.0, 0.0, PointerButton::Primary));
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "burst must coalesce to one WakeEvent");
    assert!(seen.lock().unwrap().is_empty(), "callbacks must wait until event-loop drain");

    hub.drain();
    assert_eq!(seen.lock().unwrap().len(), 51);
    assert_eq!(seen.lock().unwrap()[0], DesktopPointerEvent::move_to(0.0, 0.0));
    assert_eq!(
        seen.lock().unwrap()[50],
        DesktopPointerEvent::down(50.0, 0.0, PointerButton::Primary)
    );

    emit_mock(&state, DesktopPointerEvent::up(50.0, 0.0, PointerButton::Primary));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    hub.drain();
    assert_eq!(seen.lock().unwrap().len(), 52);
}

#[test]
fn hub_shutdown_drops_closures_tears_down_backend_and_allows_late_sub_drop() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    let closure_dropped = Arc::new(AtomicBool::new(false));
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let flag = DropFlag(Arc::clone(&closure_dropped));
    let sub = hub
        .subscribe(Box::new(move |_| {
            let _ = &flag;
        }))
        .unwrap();

    hub.shutdown();
    assert!(closure_dropped.load(Ordering::SeqCst));
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);
    assert_eq!(state.shutdown_calls.load(Ordering::SeqCst), 1);

    drop(sub);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);
}

#[test]
fn coordinate_flip_and_physical_to_logical_scaling() {
    assert_eq!(flip_appkit_y(0.0, 900.0, 900.0), (0.0, 0.0));
    assert_eq!(flip_appkit_y(1440.0, 0.0, 900.0), (1440.0, 900.0));
    assert_eq!(flip_appkit_y(-320.0, 1050.0, 900.0), (-320.0, -150.0));

    assert_eq!(physical_to_logical(400, 300, (0, 0), 2.0), (200.0, 150.0));
    assert_eq!(physical_to_logical(-300, -150, (0, 0), 1.5), (-200.0, -100.0));
    assert_eq!(physical_to_logical(1920, 0, (1920, 0), 1.0), (0.0, 0.0));
    assert_eq!(physical_to_logical(960, 540, (1920, 0), 1.0), (-960.0, 540.0));
    assert_eq!(physical_to_logical(100, 50, (0, 0), 0.0), (100.0, 50.0));
    assert_eq!(physical_to_logical(100, 50, (0, 0), f64::NAN), (100.0, 50.0));
}

#[test]
fn primary_display_metrics_extracts_primary_origin_and_scale_together() {
    let displays = vec![
        crate::Display {
            id: None,
            name: Some("Left".into()),
            position: (-1920, 0),
            size: (1920, 1080),
            scale: 1.0,
            primary: false,
        },
        crate::Display {
            id: None,
            name: Some("Primary".into()),
            position: (1920, 100),
            size: (2560, 1440),
            scale: 2.0,
            primary: true,
        },
    ];
    let metrics = crate::window::displays::primary_metrics_from(&displays).unwrap();
    assert_eq!(metrics.origin_px, (1920, 100));
    assert_eq!(metrics.scale, 2.0);
    assert!(crate::window::displays::primary_metrics_from(&[]).is_none());
}

#[test]
fn button_mapping_across_macos_win32_and_x11() {
    assert_eq!(macos_button(0), PointerButton::Primary);
    assert_eq!(macos_button(1), PointerButton::Secondary);
    assert_eq!(macos_button(2), PointerButton::Middle);
    assert_eq!(macos_button(3), PointerButton::Back);
    assert_eq!(macos_button(4), PointerButton::Forward);
    assert_eq!(macos_button(5), PointerButton::Other(5));

    assert!(is_win32_pointer_message(WIN32_WM_MOUSEMOVE));
    assert!(is_win32_pointer_message(WIN32_WM_LBUTTONDOWN));
    assert!(is_win32_pointer_message(WIN32_WM_XBUTTONUP));
    assert!(!is_win32_pointer_message(0x020A));

    assert_eq!(win32_message_kind(WIN32_WM_MOUSEMOVE, 0), Some(DesktopPointerKind::Move));
    assert_eq!(
        win32_message_kind(WIN32_WM_LBUTTONDOWN, 0),
        Some(DesktopPointerKind::Down(PointerButton::Primary))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_LBUTTONUP, 0),
        Some(DesktopPointerKind::Up(PointerButton::Primary))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_RBUTTONDOWN, 0),
        Some(DesktopPointerKind::Down(PointerButton::Secondary))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_RBUTTONUP, 0),
        Some(DesktopPointerKind::Up(PointerButton::Secondary))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_MBUTTONDOWN, 0),
        Some(DesktopPointerKind::Down(PointerButton::Middle))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_MBUTTONUP, 0),
        Some(DesktopPointerKind::Up(PointerButton::Middle))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_XBUTTONDOWN, 1 << 16),
        Some(DesktopPointerKind::Down(PointerButton::Back))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_XBUTTONUP, 2 << 16),
        Some(DesktopPointerKind::Up(PointerButton::Forward))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_XBUTTONDOWN, 3 << 16),
        Some(DesktopPointerKind::Down(PointerButton::Other(3)))
    );
    assert_eq!(win32_message_kind(0x020A, 0), None);

    assert_eq!(x11_button(0), None);
    assert_eq!(x11_button(1), Some(PointerButton::Primary));
    assert_eq!(x11_button(2), Some(PointerButton::Middle));
    assert_eq!(x11_button(3), Some(PointerButton::Secondary));
    for wheel in 4..=7 {
        assert_eq!(x11_button(wheel), None, "wheel button {wheel} must be skipped");
    }
    assert_eq!(x11_button(8), Some(PointerButton::Back));
    assert_eq!(x11_button(9), Some(PointerButton::Forward));
    assert_eq!(x11_button(10), Some(PointerButton::Other(10)));
}

#[cfg(target_os = "windows")]
#[test]
fn win32_message_constants_match_windows_sys() {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    assert_eq!(WIN32_WM_MOUSEMOVE, WM_MOUSEMOVE);
    assert_eq!(WIN32_WM_LBUTTONDOWN, WM_LBUTTONDOWN);
    assert_eq!(WIN32_WM_LBUTTONUP, WM_LBUTTONUP);
    assert_eq!(WIN32_WM_RBUTTONDOWN, WM_RBUTTONDOWN);
    assert_eq!(WIN32_WM_RBUTTONUP, WM_RBUTTONUP);
    assert_eq!(WIN32_WM_MBUTTONDOWN, WM_MBUTTONDOWN);
    assert_eq!(WIN32_WM_MBUTTONUP, WM_MBUTTONUP);
    assert_eq!(WIN32_WM_XBUTTONDOWN, WM_XBUTTONDOWN);
    assert_eq!(WIN32_WM_XBUTTONUP, WM_XBUTTONUP);
}

#[test]
fn linux_session_env_rejects_wayland_and_xwayland_and_accepts_pure_x11() {
    assert!(
        !LinuxSessionEnv {
            wayland_loop: true,
            session_type: Some("x11"),
            wayland_display: None,
            display: Some(":0"),
        }
        .x11_supported()
    );
    assert!(
        !LinuxSessionEnv {
            wayland_loop: false,
            session_type: Some("wayland"),
            wayland_display: Some("wayland-0"),
            display: Some(":0"),
        }
        .x11_supported()
    );
    assert!(
        !LinuxSessionEnv {
            wayland_loop: false,
            session_type: None,
            wayland_display: Some("wayland-0"),
            display: Some(":0"),
        }
        .x11_supported()
    );
    assert!(
        LinuxSessionEnv {
            wayland_loop: false,
            session_type: Some("x11"),
            wayland_display: Some("stale"),
            display: Some(":0"),
        }
        .x11_supported()
    );
    assert!(
        !LinuxSessionEnv {
            wayland_loop: false,
            session_type: Some("x11"),
            wayland_display: None,
            display: None,
        }
        .x11_supported()
    );
}

#[test]
fn public_api_rejects_calls_when_event_loop_not_running() {
    let expected = if desktop_pointer_supported() {
        DesktopPointerError::NotRunning
    } else {
        DesktopPointerError::Unsupported
    };
    assert_eq!(observe_desktop_pointer(|_| {}).unwrap_err(), expected);

    let app = crate::App::new(crate::AppSpec::new("Pointer", (100.0, 100.0), || (), |_, _| crate::el()));
    let handle = app.handle();
    assert_eq!(handle.observe_desktop_pointer(|_| {}).unwrap_err(), DesktopPointerError::NotRunning);
}