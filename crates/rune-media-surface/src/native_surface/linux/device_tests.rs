use super::{DeviceUuidSlot, normalize_uuid};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, Weak, mpsc};
use std::thread;
use std::time::Duration;

const UUID_ZERO: [u8; 16] = [0; 16];
const UUID_A: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
const UUID_B: [u8; 16] = [16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1];

fn publish(slot: &DeviceUuidSlot, uuid: Option<[u8; 16]>) -> bool {
    let ((), pending) = slot.commit(uuid, || {});
    match pending {
        Some(pending) => {
            pending.dispatch();
            true
        }
        None => false,
    }
}

#[test]
fn public_api_exports_and_signatures() {
    let get: fn() -> Option<[u8; 16]> = crate::native_surface::linux::device_uuid;
    let on: fn(fn([u8; 16])) = crate::native_surface::linux::on_device_uuid;
    let _ = (get, on);
}

#[test]
fn normalize_uuid_filters_zero() {
    assert_eq!(normalize_uuid(None), None);
    assert_eq!(normalize_uuid(Some(UUID_ZERO)), None);
    assert_eq!(normalize_uuid(Some(UUID_A)), Some(UUID_A));
}

#[test]
fn publish_notifies_deduplicates_and_ignores_unknown_and_zero() {
    let slot = DeviceUuidSlot::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    slot.subscribe(Arc::new(move |uuid: [u8; 16]| {
        seen_cb.lock().unwrap().push(uuid);
    }));

    assert_eq!(slot.get(), None);
    assert!(!publish(&slot, None));
    assert!(!publish(&slot, Some(UUID_ZERO)));
    assert_eq!(slot.get(), None);
    assert!(seen.lock().unwrap().is_empty());

    assert!(publish(&slot, Some(UUID_A)));
    assert_eq!(slot.get(), Some(UUID_A));
    assert!(!publish(&slot, Some(UUID_A)));
    assert_eq!(*seen.lock().unwrap(), [UUID_A]);

    assert!(publish(&slot, Some(UUID_B)));
    assert!(publish(&slot, Some(UUID_A)));
    assert_eq!(*seen.lock().unwrap(), [UUID_A, UUID_B, UUID_A]);

    // Switching to an unknown or all-zero device clears `device_uuid()` without notifying,
    // and returning to a known non-zero UUID notifies again.
    assert!(!publish(&slot, None));
    assert_eq!(slot.get(), None);
    assert!(!publish(&slot, Some(UUID_ZERO)));
    assert_eq!(slot.get(), None);
    assert_eq!(*seen.lock().unwrap(), [UUID_A, UUID_B, UUID_A]);

    assert!(publish(&slot, Some(UUID_A)));
    assert_eq!(slot.get(), Some(UUID_A));
    assert_eq!(*seen.lock().unwrap(), [UUID_A, UUID_B, UUID_A, UUID_A]);
}

#[test]
fn late_subscriber_fires_immediately_when_known_and_tracks_changes() {
    let slot = DeviceUuidSlot::new();
    // No listeners registered yet, so commit yields no deferred callback batch.
    assert!(!publish(&slot, Some(UUID_A)));
    assert_eq!(slot.get(), Some(UUID_A));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    slot.subscribe(Arc::new(move |uuid: [u8; 16]| {
        seen_cb.lock().unwrap().push(uuid);
    }));
    assert_eq!(*seen.lock().unwrap(), [UUID_A]);

    assert!(!publish(&slot, Some(UUID_A)));
    assert!(publish(&slot, Some(UUID_B)));
    assert_eq!(*seen.lock().unwrap(), [UUID_A, UUID_B]);

    // A subscriber joining while the UUID is cleared waits for the next known UUID rather than
    // receiving a stale value, and still hears `UUID_B` if a later window returns to it.
    assert!(!publish(&slot, None));
    let after_clear = Arc::new(Mutex::new(Vec::new()));
    let after_clear_cb = Arc::clone(&after_clear);
    slot.subscribe(Arc::new(move |uuid: [u8; 16]| {
        after_clear_cb.lock().unwrap().push(uuid);
    }));
    assert!(after_clear.lock().unwrap().is_empty());

    assert!(publish(&slot, Some(UUID_B)));
    assert_eq!(*after_clear.lock().unwrap(), [UUID_B]);
}

#[test]
fn listener_reentrancy_and_panic_isolation() {
    let slot = Arc::new(DeviceUuidSlot::new());
    let nested = Arc::new(Mutex::new(Vec::new()));
    let after = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::new(Mutex::new(Vec::new()));
    let registered_nested = AtomicBool::new(false);

    slot.subscribe(Arc::new(|_: [u8; 16]| panic!("listener boom")));

    // Hold a Weak reference so the listener does not form a self-referential Arc cycle.
    let slot_cb = Arc::downgrade(&slot);
    let nested_outer = Arc::clone(&nested);
    let observed_cb = Arc::clone(&observed);
    slot.subscribe(Arc::new(move |uuid: [u8; 16]| {
        let slot_ref = slot_cb.upgrade().expect("slot alive during dispatch");
        observed_cb.lock().unwrap().push((uuid, slot_ref.get()));
        if !registered_nested.swap(true, Ordering::AcqRel) {
            let nested_inner = Arc::clone(&nested_outer);
            slot_ref.subscribe(Arc::new(move |inner_uuid: [u8; 16]| {
                nested_inner.lock().unwrap().push(inner_uuid);
            }));
        }
    }));

    let after_cb = Arc::clone(&after);
    slot.subscribe(Arc::new(move |uuid: [u8; 16]| {
        after_cb.lock().unwrap().push(uuid);
    }));

    assert!(publish(&slot, Some(UUID_A)));
    assert_eq!(*observed.lock().unwrap(), [(UUID_A, Some(UUID_A))]);
    assert_eq!(*nested.lock().unwrap(), [UUID_A]);
    assert_eq!(*after.lock().unwrap(), [UUID_A]);

    assert!(publish(&slot, Some(UUID_B)));
    assert_eq!(*nested.lock().unwrap(), [UUID_A, UUID_B]);
    assert_eq!(*after.lock().unwrap(), [UUID_A, UUID_B]);
    assert_eq!(Arc::strong_count(&slot), 1);
}

#[test]
fn retired_value_drops_outside_slot_lock() {
    struct DropProbe {
        slot: Weak<DeviceUuidSlot>,
        dropped: Arc<AtomicBool>,
        unlocked: Arc<AtomicBool>,
    }
    impl Drop for DropProbe {
        fn drop(&mut self) {
            if let Some(slot) = self.slot.upgrade() {
                self.unlocked
                    .store(slot.inner.try_lock().is_ok(), Ordering::Release);
            }
            self.dropped.store(true, Ordering::Release);
        }
    }

    let slot = Arc::new(DeviceUuidSlot::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let unlocked = Arc::new(AtomicBool::new(false));
    let (retired, pending) = slot.commit(Some(UUID_A), || DropProbe {
        slot: Arc::downgrade(&slot),
        dropped: Arc::clone(&dropped),
        unlocked: Arc::clone(&unlocked),
    });
    assert!(pending.is_none());
    assert!(!dropped.load(Ordering::Acquire));
    drop(retired);
    assert!(dropped.load(Ordering::Acquire));
    assert!(unlocked.load(Ordering::Acquire));
}

#[test]
fn commit_serializes_metadata_and_defers_callbacks() {
    let slot = Arc::new(DeviceUuidSlot::new());
    let metadata_gen = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let late_seen = Arc::new(Mutex::new(Vec::new()));

    let seen_cb = Arc::clone(&seen);
    let meta_cb = Arc::clone(&metadata_gen);
    slot.subscribe(Arc::new(move |uuid: [u8; 16]| {
        seen_cb
            .lock()
            .unwrap()
            .push((uuid, meta_cb.load(Ordering::Acquire)));
    }));

    let in_commit = Arc::new(Barrier::new(2));
    let (sub_done_tx, sub_done_rx) = mpsc::channel();
    let slot_sub = Arc::clone(&slot);
    let in_commit_sub = Arc::clone(&in_commit);
    let meta_sub = Arc::clone(&metadata_gen);
    let late_cb = Arc::clone(&late_seen);
    let subscriber = thread::spawn(move || {
        in_commit_sub.wait();
        slot_sub.subscribe(Arc::new(move |uuid: [u8; 16]| {
            late_cb
                .lock()
                .unwrap()
                .push((uuid, meta_sub.load(Ordering::Acquire)));
        }));
        sub_done_tx.send(()).ok();
    });

    let ((), pending) = slot.commit(Some(UUID_A), || {
        in_commit.wait();
        assert_eq!(
            sub_done_rx.recv_timeout(Duration::from_millis(15)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "late subscriber must block until commit finishes",
        );
        metadata_gen.store(1, Ordering::Release);
    });

    sub_done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("late subscriber unblocks after commit");
    subscriber.join().unwrap();
    assert_eq!(*late_seen.lock().unwrap(), [(UUID_A, 1)]);

    assert!(seen.lock().unwrap().is_empty());
    pending
        .expect("registered listener produces deferred notify")
        .dispatch();
    assert_eq!(*seen.lock().unwrap(), [(UUID_A, 1)]);
}

#[test]
fn concurrent_publish_and_subscribe_fires_exactly_once() {
    for _ in 0..64 {
        let slot = Arc::new(DeviceUuidSlot::new());
        let barrier = Arc::new(Barrier::new(2));
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));

        let slot_pub = Arc::clone(&slot);
        let barrier_pub = Arc::clone(&barrier);
        let publisher = thread::spawn(move || {
            barrier_pub.wait();
            publish(&slot_pub, Some(UUID_A));
        });

        let count_cb = Arc::clone(&count);
        let seen_cb = Arc::clone(&seen);
        barrier.wait();
        slot.subscribe(Arc::new(move |uuid: [u8; 16]| {
            count_cb.fetch_add(1, Ordering::AcqRel);
            seen_cb.lock().unwrap().push(uuid);
        }));

        publisher.join().unwrap();
        assert_eq!(count.load(Ordering::Acquire), 1);
        assert_eq!(*seen.lock().unwrap(), [UUID_A]);
    }
}

#[test]
fn poisoned_mutex_recovers_cleanly() {
    let slot = Arc::new(DeviceUuidSlot::new());
    let slot_poison = Arc::clone(&slot);
    let panicked = thread::spawn(move || {
        let _guard = slot_poison.inner.lock().unwrap();
        panic!("poison device uuid mutex");
    })
    .join();
    assert!(panicked.is_err());
    assert!(slot.inner.is_poisoned());

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    slot.subscribe(Arc::new(move |uuid: [u8; 16]| {
        seen_cb.lock().unwrap().push(uuid);
    }));

    assert!(publish(&slot, Some(UUID_B)));
    assert_eq!(slot.get(), Some(UUID_B));
    assert_eq!(*seen.lock().unwrap(), [UUID_B]);
}
