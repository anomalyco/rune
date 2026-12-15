use super::gpu_tests::Gpu;
use super::pipeline::completion::ReadWorker;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const WAIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
struct DeviceWitness(Arc<AtomicBool>);

impl Drop for DeviceWitness {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn read_worker_idle_joins_and_releases_device_on_drop() {
    let released = Arc::new(AtomicBool::new(false));
    let waits = Arc::new(AtomicUsize::new(0));
    let witness = DeviceWitness(released.clone());
    let waits_for = waits.clone();
    let worker = ReadWorker::<u32>::spawn("test-dmabuf-read", move |_| {
        let _ = &witness;
        waits_for.fetch_add(1, Ordering::SeqCst);
        ControlFlow::Continue(())
    })
    .unwrap();
    assert!(!released.load(Ordering::SeqCst));
    drop(worker);
    assert!(
        released.load(Ordering::SeqCst),
        "worker must release its device before drop returns"
    );
    assert_eq!(
        waits.load(Ordering::SeqCst),
        0,
        "idle worker should never wait"
    );
}

#[test]
fn read_worker_drop_waits_for_in_flight_wait_and_skips_queued_items() {
    let released = Arc::new(AtomicBool::new(false));
    let waits = Arc::new(AtomicUsize::new(0));
    let skipped_a = Arc::new(AtomicBool::new(false));
    let skipped_b = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let waits_for = waits.clone();
    let worker = ReadWorker::spawn(
        "test-dmabuf-read",
        move |(id, _item): (u32, DeviceWitness)| {
            let _ = &witness;
            waits_for.fetch_add(1, Ordering::SeqCst);
            if id == 1 {
                entered_tx.send(()).ok();
                release_rx.recv().ok();
            }
            ControlFlow::Continue(())
        },
    )
    .unwrap();

    let first_dropped = Arc::new(AtomicBool::new(false));
    let stop_probe = worker.stop_probe();
    worker.send((1, DeviceWitness(first_dropped))).unwrap();
    entered_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker entered wait");
    // Enqueue two more items while the first wait is blocked in flight.
    worker.send((2, DeviceWitness(skipped_a.clone()))).unwrap();
    worker.send((3, DeviceWitness(skipped_b.clone()))).unwrap();

    let (dropped_tx, dropped_rx) = mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(worker);
        dropped_tx.send(()).ok();
    });

    // Wait for `drop(worker)` to transition the queue out of `Running` before checking that drop
    // blocks on the in-flight wait and releasing item 1.
    stop_probe.wait_stopping();
    assert!(
        dropped_rx.recv_timeout(Duration::from_millis(20)).is_err(),
        "drop must wait for the in-flight wait to finish"
    );
    release_tx.send(()).ok();
    drop(release_tx);
    dropped_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("drop finishes once wait returns");
    dropper.join().expect("dropper thread");

    assert!(
        released.load(Ordering::SeqCst),
        "device witness must drop before join returns"
    );
    assert_eq!(
        waits.load(Ordering::SeqCst),
        1,
        "worker must not wait on queued items after stop"
    );
    assert!(
        skipped_a.load(Ordering::SeqCst) && skipped_b.load(Ordering::SeqCst),
        "unpolled queued items must be dropped on stop"
    );
}

#[test]
fn read_worker_lost_device_exits_releases_device_and_rejects_further_sends() {
    let released = Arc::new(AtomicBool::new(false));
    let waits = Arc::new(AtomicUsize::new(0));
    let queued_dropped = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let waits_for = waits.clone();
    let worker = ReadWorker::spawn(
        "test-dmabuf-read",
        move |(id, _item): (u32, DeviceWitness)| {
            let _ = &witness;
            waits_for.fetch_add(1, Ordering::SeqCst);
            if id == 1 {
                entered_tx.send(()).ok();
                release_rx.recv().ok();
            }
            ControlFlow::Break(())
        },
    )
    .unwrap();

    worker
        .send((1, DeviceWitness(Arc::new(AtomicBool::new(false)))))
        .unwrap();
    entered_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker entered wait");
    worker
        .send((2, DeviceWitness(queued_dropped.clone())))
        .unwrap();
    release_tx.send(()).ok();
    worker.wait_stopped();

    assert!(
        released.load(Ordering::SeqCst),
        "lost device must exit worker and release device before drop"
    );
    assert!(
        queued_dropped.load(Ordering::SeqCst),
        "queued items after lost device must be dropped"
    );
    assert!(
        worker
            .send((3, DeviceWitness(Arc::new(AtomicBool::new(false)))))
            .is_err(),
        "sends after exit must fail"
    );
    drop(worker);
    assert_eq!(waits.load(Ordering::SeqCst), 1);
}

#[test]
fn read_worker_continues_after_non_fatal_wait_error() {
    let (done_tx, done_rx) = mpsc::channel();
    let worker = ReadWorker::spawn("test-dmabuf-read", move |id: u32| {
        done_tx.send(id).ok();
        ControlFlow::Continue(())
    })
    .unwrap();

    worker.send(1).unwrap();
    worker.send(2).unwrap();
    assert_eq!(done_rx.recv_timeout(WAIT_TIMEOUT), Ok(1));
    assert_eq!(done_rx.recv_timeout(WAIT_TIMEOUT), Ok(2));
    drop(worker);
}

#[test]
fn read_worker_panic_releases_device_and_drop_does_not_panic() {
    let released = Arc::new(AtomicBool::new(false));
    let queued_dropped = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let worker = ReadWorker::spawn(
        "test-dmabuf-read",
        move |(_id, _item): (u32, DeviceWitness)| {
            let _ = &witness;
            entered_tx.send(()).ok();
            release_rx.recv().ok();
            panic!("simulated on_read panic");
        },
    )
    .unwrap();

    worker
        .send((1, DeviceWitness(Arc::new(AtomicBool::new(false)))))
        .unwrap();
    entered_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker entered wait");
    worker
        .send((2, DeviceWitness(queued_dropped.clone())))
        .unwrap();
    release_tx.send(()).ok();
    worker.wait_stopped();

    assert!(
        released.load(Ordering::SeqCst),
        "panicking worker must release its device"
    );
    assert!(
        queued_dropped.load(Ordering::SeqCst),
        "panicking worker must drop queued items"
    );
    assert!(
        worker
            .send((3, DeviceWitness(Arc::new(AtomicBool::new(false)))))
            .is_err()
    );
    drop(worker);
}

#[test]
fn read_worker_caller_unwind_joins_worker_without_aborting() {
    let released = Arc::new(AtomicBool::new(false));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let worker = ReadWorker::spawn("test-dmabuf-read", move |(): ()| {
        let _ = &witness;
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        ControlFlow::Continue(())
    })
    .unwrap();

    let stop_probe = worker.stop_probe();
    worker.send(()).unwrap();
    entered_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker entered wait");
    let unblocker = std::thread::spawn(move || {
        stop_probe.wait_stopping();
        release_tx.send(()).ok();
    });

    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _keep = worker;
        panic!("simulated caller panic");
    }));
    unblocker.join().expect("unblocker thread");
    assert!(unwound.is_err());
    assert!(
        released.load(Ordering::SeqCst),
        "unwind drop must join worker and release device"
    );
}

#[test]
fn read_worker_self_drop_from_callback_does_not_deadlock() {
    let released = Arc::new(AtomicBool::new(false));
    let waits = Arc::new(AtomicUsize::new(0));
    let queued_dropped = Arc::new(AtomicBool::new(false));
    type WorkerSlot = Arc<Mutex<Option<ReadWorker<(u32, DeviceWitness)>>>>;
    let slot: WorkerSlot = Arc::new(Mutex::new(None));
    let slot_for = slot.clone();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let witness = DeviceWitness(released.clone());
    let waits_for = waits.clone();
    let worker = ReadWorker::spawn(
        "test-dmabuf-read",
        move |(id, _item): (u32, DeviceWitness)| {
            let _ = &witness;
            waits_for.fetch_add(1, Ordering::SeqCst);
            if id == 1 {
                entered_tx.send(()).ok();
                release_rx.recv().ok();
                // Drop the worker from inside its own callback (e.g. an on_read closure).
                slot_for.lock().unwrap().take();
            }
            ControlFlow::Continue(())
        },
    )
    .unwrap();

    let stop_probe = worker.stop_probe();
    worker
        .send((1, DeviceWitness(Arc::new(AtomicBool::new(false)))))
        .unwrap();
    entered_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker entered wait");
    worker
        .send((2, DeviceWitness(queued_dropped.clone())))
        .unwrap();
    *slot.lock().unwrap() = Some(worker);
    release_tx.send(()).ok();

    stop_probe.wait_stopped();
    assert!(
        released.load(Ordering::SeqCst),
        "worker dropped from its own callback must exit cleanly"
    );
    assert!(
        queued_dropped.load(Ordering::SeqCst),
        "self-drop must discard unpolled items"
    );
    assert_eq!(
        waits.load(Ordering::SeqCst),
        1,
        "worker must not wait again after self-drop"
    );
}

#[test]
fn read_worker_stop_is_idempotent() {
    let released = Arc::new(AtomicBool::new(false));
    let witness = DeviceWitness(released.clone());
    let mut worker = ReadWorker::<()>::spawn("test-dmabuf-read", move |()| {
        let _ = &witness;
        ControlFlow::Continue(())
    })
    .unwrap();
    worker.stop();
    assert!(released.load(Ordering::SeqCst));
    worker.stop();
    drop(worker);
}

#[test]
fn read_worker_device_notifies_on_read_and_drop_joins_in_flight_callback() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let worker = ReadWorker::spawn_device(
        "rune-dmabuf-read",
        gpu.device.clone(),
        Duration::from_secs(10),
    )
    .unwrap();
    let encoder = gpu.device.create_command_encoder(&Default::default());
    let submission = gpu.queue.submit([encoder.finish()]);

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let callback_finished = Arc::new(AtomicBool::new(false));
    let callback_finished_for = callback_finished.clone();
    assert!(
        worker
            .send((
                submission,
                Box::new(move |result| {
                    assert!(result.is_ok(), "submitted copy should succeed: {result:?}");
                    let current = std::thread::current();
                    entered_tx
                        .send((current.id(), current.name().map(str::to_owned)))
                        .ok();
                    release_rx.recv().ok();
                    callback_finished_for.store(true, Ordering::SeqCst);
                }),
            ))
            .is_ok()
    );

    let (worker_tid, worker_name) = gpu
        .wait(&entered_rx, Duration::from_secs(10))
        .expect("on_read ran on worker");
    assert_ne!(
        worker_tid,
        std::thread::current().id(),
        "on_read must run on the worker thread"
    );
    assert_eq!(worker_name.as_deref(), Some("rune-dmabuf-read"));

    let stop_probe = worker.stop_probe();
    let releaser = std::thread::spawn(move || {
        stop_probe.wait_stopping();
        release_tx.send(()).ok();
    });
    drop(worker);
    assert!(
        callback_finished.load(Ordering::SeqCst),
        "ReadWorker::drop returned while the read thread was still running"
    );
    releaser.join().expect("releaser thread");
}

#[test]
fn read_worker_is_idle_tracks_queued_and_in_flight_work() {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let worker = ReadWorker::<()>::spawn("test-dmabuf-read", move |()| {
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        done_tx.send(()).ok();
        ControlFlow::Continue(())
    })
    .expect("spawn ReadWorker");

    assert!(worker.is_idle(), "fresh ReadWorker must start idle");
    assert!(worker.send(()).is_ok());
    entered_rx.recv_timeout(WAIT_TIMEOUT).expect("entered");
    assert!(!worker.is_idle(), "ReadWorker with in-flight item must not be idle");
    release_tx.send(()).ok();
    done_rx.recv_timeout(WAIT_TIMEOUT).expect("done");
    let deadline = rune_core::time::now() + WAIT_TIMEOUT;
    while !worker.is_idle() && rune_core::time::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(worker.is_idle(), "ReadWorker must return to idle after item finishes");
}

#[test]
fn read_worker_retire_when_idle_drains_in_flight_exits_and_fences_stop() {
    // 1. In-flight retire_when_idle detaches the handle and exits automatically once queue drains.
    let released = Arc::new(AtomicBool::new(false));
    let witness = DeviceWitness(released.clone());
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let mut worker = ReadWorker::<()>::spawn("test-dmabuf-read", move |()| {
        let _ = &witness;
        entered_tx.send(()).ok();
        release_rx.recv().ok();
        done_tx.send(()).ok();
        ControlFlow::Continue(())
    })
    .expect("spawn ReadWorker");

    assert!(worker.send(()).is_ok());
    entered_rx.recv_timeout(WAIT_TIMEOUT).expect("entered");
    assert!(!worker.retire_when_idle(), "busy ReadWorker must defer retirement");
    assert!(!worker.has_join_handle(), "busy retire_when_idle must detach handle");
    release_tx.send(()).ok();
    done_rx.recv_timeout(WAIT_TIMEOUT).expect("in-flight item finished");
    worker.wait_stopped();
    assert!(worker.is_stopped());
    assert!(released.load(Ordering::SeqCst), "detached ReadWorker must drop device on exit");
    assert!(worker.retire_when_idle(), "stopped ReadWorker retires immediately");

    // 2. Dropping a detached in-flight ReadWorker still fences until its item and Device drop.
    let released2 = Arc::new(AtomicBool::new(false));
    let witness2 = DeviceWitness(released2.clone());
    let (entered2_tx, entered2_rx) = mpsc::channel();
    let (release2_tx, release2_rx) = mpsc::channel();
    let mut worker2 = ReadWorker::<()>::spawn("test-dmabuf-read", move |()| {
        let _ = &witness2;
        entered2_tx.send(()).ok();
        release2_rx.recv().ok();
        ControlFlow::Continue(())
    })
    .expect("spawn ReadWorker 2");

    let probe = worker2.stop_probe();
    assert!(worker2.send(()).is_ok());
    entered2_rx.recv_timeout(WAIT_TIMEOUT).expect("entered 2");
    assert!(!worker2.retire_when_idle());
    assert!(!worker2.has_join_handle());

    let (dropped_tx, dropped_rx) = mpsc::channel();
    let dropper = std::thread::spawn(move || {
        drop(worker2);
        dropped_tx.send(()).ok();
    });
    probe.wait_stopping();
    assert!(
        dropped_rx.recv_timeout(Duration::from_millis(20)).is_err(),
        "stop() on a detached ReadWorker must wait for the in-flight item"
    );
    assert!(!released2.load(Ordering::SeqCst));
    release2_tx.send(()).ok();
    dropped_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("detached ReadWorker::drop finishes after item returns");
    dropper.join().expect("dropper thread");
    assert!(
        released2.load(Ordering::SeqCst),
        "DeviceWitness must drop before detached ReadWorker::drop returns"
    );
}

#[test]
fn read_worker_send_or_respawn_recovers_from_stopping_and_stopped_races() {
    struct BlockingDropWitness {
        dropping_tx: mpsc::Sender<()>,
        release_rx: mpsc::Receiver<()>,
        dropped: Arc<AtomicBool>,
    }
    impl Drop for BlockingDropWitness {
        fn drop(&mut self) {
            self.dropping_tx.send(()).ok();
            self.release_rx.recv().ok();
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    // 1. Race against `QueueState::Stopping`: worker 1 drained after `retire_when_idle`, entered
    //    `Stopping`, and is still dropping its closure/device (so `is_stopped()` is still false).
    //    `send_or_respawn` must respawn worker 2, execute item 2 on worker 2 without error, and
    //    fence worker 1's drop before returning.
    let dropped1 = Arc::new(AtomicBool::new(false));
    let (dropping_tx, dropping_rx) = mpsc::channel();
    let (drop_release_tx, drop_release_rx) = mpsc::channel();
    let witness1 = BlockingDropWitness {
        dropping_tx,
        release_rx: drop_release_rx,
        dropped: dropped1.clone(),
    };
    let (entered1_tx, entered1_rx) = mpsc::channel();
    let (release1_tx, release1_rx) = mpsc::channel();
    let mut worker = ReadWorker::<u32>::spawn("test-dmabuf-read", move |id| {
        let _ = &witness1;
        assert_eq!(id, 1);
        entered1_tx.send(()).ok();
        release1_rx.recv().ok();
        ControlFlow::Continue(())
    })
    .expect("spawn worker 1");

    assert!(worker.send(1).is_ok());
    entered1_rx.recv_timeout(WAIT_TIMEOUT).expect("entered 1");
    assert!(!worker.retire_when_idle());
    release1_tx.send(()).ok();
    dropping_rx
        .recv_timeout(WAIT_TIMEOUT)
        .expect("worker 1 entered Stopping and began dropping its closure");
    assert!(
        !worker.is_stopped(),
        "worker 1 must still be in Stopping (not Stopped) when send_or_respawn races it"
    );

    let (ran_tx, ran_rx) = mpsc::channel();
    let respawns = Arc::new(AtomicUsize::new(0));
    let respawns_c = respawns.clone();
    let ran_tx_2 = ran_tx.clone();
    let drop_release_tx = Mutex::new(Some(drop_release_tx));
    let send_res = worker.send_or_respawn(2, move || {
        respawns_c.fetch_add(1, Ordering::SeqCst);
        ReadWorker::spawn("test-dmabuf-read", move |id| {
            ran_tx_2.send(id).ok();
            // Unblock worker 1's drop only after worker 2 has actively received item 2.
            if let Some(tx) = drop_release_tx.lock().unwrap().take() {
                tx.send(()).ok();
            }
            ControlFlow::Continue(())
        })
    });
    assert!(send_res.is_ok(), "send_or_respawn must recover cleanly from Stopping");
    assert_eq!(respawns.load(Ordering::SeqCst), 1);
    assert_eq!(ran_rx.recv_timeout(WAIT_TIMEOUT), Ok(2));
    assert!(
        dropped1.load(Ordering::SeqCst),
        "retiring worker 1 must finish dropping before send_or_respawn returns"
    );

    // 2. Race against `QueueState::Stopped`: after worker 2 retires and reaches `Stopped`,
    //    `send_or_respawn` spawns worker 3 cleanly.
    if !worker.retire_when_idle() {
        worker.wait_stopped();
    }
    assert!(worker.is_stopped());
    let respawns_c2 = respawns.clone();
    let send_res2 = worker.send_or_respawn(3, move || {
        respawns_c2.fetch_add(1, Ordering::SeqCst);
        ReadWorker::spawn("test-dmabuf-read", move |id| {
            ran_tx.send(id).ok();
            ControlFlow::Continue(())
        })
    });
    assert!(send_res2.is_ok(), "send_or_respawn must recover cleanly from Stopped");
    assert_eq!(respawns.load(Ordering::SeqCst), 2);
    assert_eq!(ran_rx.recv_timeout(WAIT_TIMEOUT), Ok(3));
}
