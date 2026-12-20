use super::{AdapterLuidSlot, pack_luid, unpack_luid};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, Weak, mpsc};
use std::thread;
use std::time::Duration;

fn publish(slot: &AdapterLuidSlot, high: i32, low: u32) -> bool {
    let ((), pending) = slot.commit(high, low, || {}, || {});
    match pending {
        Some(pending) => {
            pending.dispatch();
            true
        }
        None => false,
    }
}

fn wait_until_notify_initialized(slot: &AdapterLuidSlot) {
    let started = rune_core::time::now();
    while slot.notify.get().is_none() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "timed out waiting for waiter to enter slow path",
        );
        thread::yield_now();
    }
}

#[test]
fn pack_and_unpack_round_trip_and_zero_sentinel() {
    assert_eq!(pack_luid(0, 0), 0);
    assert_eq!(unpack_luid(0), None);
    for (high, low) in [
        (0, 1),
        (1, 0),
        (-1, 0),
        (-1, u32::MAX),
        (i32::MIN, 0x1234_5678),
        (i32::MAX, u32::MAX),
    ] {
        let packed = pack_luid(high, low);
        assert_ne!(packed, 0);
        assert_eq!(unpack_luid(packed), Some((high, low)));
    }
}

#[test]
fn public_api_exports_and_signatures() {
    let get: fn() -> Option<(i32, u32)> = crate::native_surface::windows::adapter_luid;
    let wait: fn(Duration) -> Option<(i32, u32)> =
        crate::native_surface::windows::wait_adapter_luid;
    let on: fn(fn((i32, u32))) = crate::native_surface::windows::on_adapter_luid;
    let _ = (get, wait, on);
}

#[test]
fn publish_notifies_deduplicates_and_ignores_zero() {
    let slot = AdapterLuidSlot::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    slot.subscribe(Arc::new(move |luid: (i32, u32)| {
        seen_cb.lock().unwrap().push(luid);
    }));

    assert_eq!(slot.get(), None);
    assert!(!publish(&slot, 0, 0));
    assert_eq!(slot.get(), None);
    assert!(seen.lock().unwrap().is_empty());

    assert!(publish(&slot, -1, 42));
    assert_eq!(slot.get(), Some((-1, 42)));
    assert!(!publish(&slot, -1, 42));
    assert!(!publish(&slot, 0, 0));
    assert_eq!(slot.get(), Some((-1, 42)));
    assert_eq!(*seen.lock().unwrap(), [(-1, 42)]);

    assert!(publish(&slot, 2, 99));
    assert!(publish(&slot, -1, 42));
    assert_eq!(*seen.lock().unwrap(), [(-1, 42), (2, 99), (-1, 42)]);
}

#[test]
fn late_subscriber_fires_immediately_and_tracks_changes() {
    let slot = AdapterLuidSlot::new();
    // No listeners registered yet, so commit yields no deferred callback batch.
    assert!(!publish(&slot, 7, 11));
    assert_eq!(slot.get(), Some((7, 11)));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    slot.subscribe(Arc::new(move |luid: (i32, u32)| {
        seen_cb.lock().unwrap().push(luid);
    }));
    assert_eq!(*seen.lock().unwrap(), [(7, 11)]);

    assert!(!publish(&slot, 7, 11));
    assert!(publish(&slot, 8, 12));
    assert_eq!(*seen.lock().unwrap(), [(7, 11), (8, 12)]);
}

#[test]
fn listener_reentrancy_and_panic_isolation() {
    let slot = Arc::new(AdapterLuidSlot::new());
    let nested = Arc::new(Mutex::new(Vec::new()));
    let after = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let registered_nested = AtomicBool::new(false);

    slot.subscribe(Arc::new(|_: (i32, u32)| panic!("listener boom")));

    // Hold a Weak reference so the listener does not form a self-referential Arc cycle.
    let slot_cb = Arc::downgrade(&slot);
    let nested_outer = Arc::clone(&nested);
    let observed_cb = Arc::clone(&observed);
    slot.subscribe(Arc::new(move |luid: (i32, u32)| {
        let slot_ref = slot_cb.upgrade().expect("slot alive during dispatch");
        observed_cb
            .lock()
            .unwrap()
            .push((luid, slot_ref.get(), slot_ref.wait(Duration::ZERO)));
        if !registered_nested.swap(true, Ordering::AcqRel) {
            let nested_inner = Arc::clone(&nested_outer);
            slot_ref.subscribe(Arc::new(move |inner_luid: (i32, u32)| {
                nested_inner.lock().unwrap().push(inner_luid);
            }));
        }
    }));

    let after_cb = Arc::clone(&after);
    slot.subscribe(Arc::new(move |luid: (i32, u32)| {
        after_cb.lock().unwrap().push(luid);
    }));

    assert!(publish(&slot, 3, 14));
    assert_eq!(
        *observed.lock().unwrap(),
        [((3, 14), Some((3, 14)), Some((3, 14)))]
    );
    assert_eq!(*nested.lock().unwrap(), [(3, 14)]);
    assert_eq!(*after.lock().unwrap(), [(3, 14)]);

    assert!(publish(&slot, 4, 15));
    assert_eq!(*nested.lock().unwrap(), [(3, 14), (4, 15)]);
    assert_eq!(*after.lock().unwrap(), [(3, 14), (4, 15)]);
    assert_eq!(Arc::strong_count(&slot), 1);
}

#[test]
fn retired_value_drops_outside_notify_lock() {
    struct DropProbe {
        slot: Weak<AdapterLuidSlot>,
        dropped: Arc<AtomicBool>,
        unlocked: Arc<AtomicBool>,
    }
    impl Drop for DropProbe {
        fn drop(&mut self) {
            if let Some(slot) = self.slot.upgrade() {
                self.unlocked
                    .store(slot.state().inner.try_lock().is_ok(), Ordering::Release);
            }
            self.dropped.store(true, Ordering::Release);
        }
    }

    let slot = Arc::new(AdapterLuidSlot::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let unlocked = Arc::new(AtomicBool::new(false));
    let (retired, pending) = slot.commit(
        1,
        2,
        || DropProbe {
            slot: Arc::downgrade(&slot),
            dropped: Arc::clone(&dropped),
            unlocked: Arc::clone(&unlocked),
        },
        || {},
    );
    assert!(pending.is_none());
    assert!(!dropped.load(Ordering::Acquire));
    drop(retired);
    assert!(dropped.load(Ordering::Acquire));
    assert!(unlocked.load(Ordering::Acquire));
}

#[test]
fn commit_serializes_device_luid_generation_and_defers_callbacks() {
    let slot = Arc::new(AdapterLuidSlot::new());
    let device_val = Arc::new(AtomicUsize::new(0));
    let generation = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let late_seen = Arc::new(Mutex::new(Vec::new()));

    let seen_cb = Arc::clone(&seen);
    let dev_cb = Arc::clone(&device_val);
    let gen_cb = Arc::clone(&generation);
    slot.subscribe(Arc::new(move |luid: (i32, u32)| {
        seen_cb.lock().unwrap().push((
            luid,
            dev_cb.load(Ordering::Acquire),
            gen_cb.load(Ordering::Acquire),
        ));
    }));

    let in_commit = Arc::new(Barrier::new(2));
    let (sub_done_tx, sub_done_rx) = mpsc::channel();
    let slot_sub = Arc::clone(&slot);
    let in_commit_sub = Arc::clone(&in_commit);
    let dev_sub = Arc::clone(&device_val);
    let gen_sub = Arc::clone(&generation);
    let late_cb = Arc::clone(&late_seen);
    let subscriber = thread::spawn(move || {
        in_commit_sub.wait();
        slot_sub.subscribe(Arc::new(move |luid: (i32, u32)| {
            late_cb.lock().unwrap().push((
                luid,
                dev_sub.load(Ordering::Acquire),
                gen_sub.load(Ordering::Acquire),
            ));
        }));
        sub_done_tx.send(()).ok();
    });

    let waiter_ready = Arc::new(Barrier::new(2));
    let (wait_done_tx, wait_done_rx) = mpsc::channel();
    let slot_wait = Arc::clone(&slot);
    let gen_wait = Arc::clone(&generation);
    let waiter_ready_w = Arc::clone(&waiter_ready);
    let waiter = thread::spawn(move || {
        waiter_ready_w.wait();
        let got = slot_wait.wait(Duration::from_secs(5));
        let seen_gen = gen_wait.load(Ordering::Acquire);
        wait_done_tx.send((got, seen_gen)).ok();
    });
    waiter_ready.wait();

    let ((), pending) = slot.commit(
        10,
        20,
        || {
            device_val.store(1, Ordering::Release);
            in_commit.wait();
            assert_eq!(
                sub_done_rx.recv_timeout(Duration::from_millis(15)),
                Err(mpsc::RecvTimeoutError::Timeout),
                "late subscriber must block until commit finishes",
            );
        },
        || {
            assert_eq!(slot.get(), Some((10, 20)));
            assert_eq!(device_val.load(Ordering::Acquire), 1);
            generation.fetch_add(1, Ordering::AcqRel);
        },
    );

    sub_done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("late subscriber unblocks after commit");
    subscriber.join().unwrap();
    assert_eq!(*late_seen.lock().unwrap(), [((10, 20), 1, 1)]);

    assert_eq!(
        wait_done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("waiter wakes before deferred dispatch"),
        (Some((10, 20)), 1),
    );
    waiter.join().unwrap();

    assert!(seen.lock().unwrap().is_empty());
    pending
        .expect("registered listener produces deferred notify")
        .dispatch();
    assert_eq!(*seen.lock().unwrap(), [((10, 20), 1, 1)]);
}

#[test]
fn wait_fast_path_waits_for_post_generation_commit() {
    let slot = Arc::new(AdapterLuidSlot::new());
    let generation = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::sync_channel::<()>(0);
    let (release_tx, release_rx) = mpsc::sync_channel::<()>(0);

    let slot_pub = Arc::clone(&slot);
    let gen_pub = Arc::clone(&generation);
    let publisher = thread::spawn(move || {
        let ((), pending) = slot_pub.commit(
            12,
            34,
            || {},
            || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                gen_pub.fetch_add(1, Ordering::AcqRel);
            },
        );
        assert!(pending.is_none());
    });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("commit paused between luid store and generation bump");
    assert_eq!(slot.get(), Some((12, 34)));
    assert_eq!(generation.load(Ordering::Acquire), 0);
    assert_eq!(slot.wait(Duration::ZERO), None);

    let ready = Arc::new(Barrier::new(2));
    let (done_tx, done_rx) = mpsc::channel();
    let slot_wait = Arc::clone(&slot);
    let gen_wait = Arc::clone(&generation);
    let ready_wait = Arc::clone(&ready);
    let waiter = thread::spawn(move || {
        ready_wait.wait();
        let got = slot_wait.wait(Duration::from_secs(5));
        let seen_gen = gen_wait.load(Ordering::Acquire);
        done_tx.send((got, seen_gen)).ok();
    });

    ready.wait();
    assert_eq!(
        done_rx.recv_timeout(Duration::from_millis(15)),
        Err(mpsc::RecvTimeoutError::Timeout),
        "wait must not return before generation increments and committed is stored",
    );

    release_tx.send(()).unwrap();
    assert_eq!(
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("waiter returns once committed"),
        (Some((12, 34)), 1),
    );
    publisher.join().unwrap();
    waiter.join().unwrap();
    assert_eq!(slot.wait(Duration::ZERO), Some((12, 34)));
}

#[test]
fn wait_fast_path_zero_timeout_and_wakeup() {
    let slot = Arc::new(AdapterLuidSlot::new());
    assert_eq!(slot.wait(Duration::ZERO), None);

    let slot_pub = Arc::clone(&slot);
    let publisher = thread::spawn(move || {
        wait_until_notify_initialized(&slot_pub);
        thread::yield_now();
        publish(&slot_pub, 5, 21);
    });
    assert_eq!(slot.wait(Duration::from_secs(5)), Some((5, 21)));
    publisher.join().unwrap();

    assert_eq!(slot.wait(Duration::ZERO), Some((5, 21)));
    assert_eq!(slot.wait(Duration::MAX), Some((5, 21)));
}

#[test]
fn wait_with_max_duration_wakes_without_overflow() {
    assert!(rune_core::time::now().checked_add(Duration::MAX).is_none());
    let slot = Arc::new(AdapterLuidSlot::new());
    let (done_tx, done_rx) = mpsc::channel();

    let slot_wait = Arc::clone(&slot);
    let waiter = thread::spawn(move || {
        done_tx.send(slot_wait.wait(Duration::MAX)).ok();
    });

    wait_until_notify_initialized(&slot);
    thread::yield_now();
    publish(&slot, 6, 33);

    // Guard against hanging forever on a missed wakeup by bounding the receive on this thread.
    let got = done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Duration::MAX waiter must wake promptly");
    assert_eq!(got, Some((6, 33)));
    waiter.join().unwrap();
}

#[test]
fn wait_times_out_after_spurious_wakeups() {
    let slot = Arc::new(AdapterLuidSlot::new());
    let slot_wake = Arc::clone(&slot);
    let waker = thread::spawn(move || {
        wait_until_notify_initialized(&slot_wake);
        for _ in 0..2 {
            thread::sleep(Duration::from_millis(15));
            slot_wake.state().cv.notify_all();
        }
    });
    let started = rune_core::time::now();
    assert_eq!(slot.wait(Duration::from_millis(80)), None);
    let elapsed = started.elapsed();
    waker.join().unwrap();
    assert!(elapsed >= Duration::from_millis(40), "elapsed {elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "elapsed {elapsed:?}");
}

#[test]
fn concurrent_publish_and_subscribe_fires_exactly_once() {
    for _ in 0..64 {
        let slot = Arc::new(AdapterLuidSlot::new());
        let barrier = Arc::new(Barrier::new(2));
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));

        let slot_pub = Arc::clone(&slot);
        let barrier_pub = Arc::clone(&barrier);
        let publisher = thread::spawn(move || {
            barrier_pub.wait();
            publish(&slot_pub, 9, 77);
        });

        let count_cb = Arc::clone(&count);
        let seen_cb = Arc::clone(&seen);
        barrier.wait();
        slot.subscribe(Arc::new(move |luid: (i32, u32)| {
            count_cb.fetch_add(1, Ordering::AcqRel);
            seen_cb.lock().unwrap().push(luid);
        }));

        publisher.join().unwrap();
        assert_eq!(count.load(Ordering::Acquire), 1);
        assert_eq!(*seen.lock().unwrap(), [(9, 77)]);
    }
}

#[test]
fn poisoned_mutex_recovers_cleanly() {
    let slot = Arc::new(AdapterLuidSlot::new());
    let slot_poison = Arc::clone(&slot);
    let panicked = thread::spawn(move || {
        let _guard = slot_poison.state().inner.lock().unwrap();
        panic!("poison notify mutex");
    })
    .join();
    assert!(panicked.is_err());
    assert!(slot.state().inner.is_poisoned());

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    slot.subscribe(Arc::new(move |luid: (i32, u32)| {
        seen_cb.lock().unwrap().push(luid);
    }));

    let ready = Arc::new(Barrier::new(2));
    let slot_pub = Arc::clone(&slot);
    let ready_pub = Arc::clone(&ready);
    let publisher = thread::spawn(move || {
        ready_pub.wait();
        thread::yield_now();
        publish(&slot_pub, 11, 22);
    });
    ready.wait();
    assert_eq!(slot.wait(Duration::from_secs(5)), Some((11, 22)));
    publisher.join().unwrap();

    assert_eq!(slot.get(), Some((11, 22)));
    assert_eq!(slot.wait(Duration::ZERO), Some((11, 22)));
    assert_eq!(*seen.lock().unwrap(), [(11, 22)]);
}
