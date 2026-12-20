use super::{AdapterLuidSlot, pack_luid, unpack_luid};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;

fn publish(slot: &AdapterLuidSlot, high: i32, low: u32) -> bool {
    match slot.store(high, low) {
        Some(pending) => {
            slot.dispatch(pending);
            true
        }
        None => false,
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
    slot.subscribe(Arc::new(move |luid: (i32, u32)| seen_cb.lock().unwrap().push(luid)));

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
    assert!(publish(&slot, 7, 11));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    slot.subscribe(Arc::new(move |luid: (i32, u32)| seen_cb.lock().unwrap().push(luid)));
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

    let slot_cb = Arc::clone(&slot);
    let nested_outer = Arc::clone(&nested);
    let observed_cb = Arc::clone(&observed);
    slot.subscribe(Arc::new(move |luid: (i32, u32)| {
        observed_cb
            .lock()
            .unwrap()
            .push((luid, slot_cb.get(), slot_cb.wait(Duration::ZERO)));
        if !registered_nested.swap(true, Ordering::AcqRel) {
            let nested_inner = Arc::clone(&nested_outer);
            slot_cb.subscribe(Arc::new(move |inner_luid: (i32, u32)| {
                nested_inner.lock().unwrap().push(inner_luid);
            }));
        }
    }));

    let after_cb = Arc::clone(&after);
    slot.subscribe(Arc::new(move |luid: (i32, u32)| after_cb.lock().unwrap().push(luid)));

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
}

#[test]
fn wait_fast_path_zero_timeout_and_wakeup() {
    let slot = Arc::new(AdapterLuidSlot::new());
    assert_eq!(slot.wait(Duration::ZERO), None);

    let slot_pub = Arc::clone(&slot);
    let publisher = thread::spawn(move || {
        thread::sleep(Duration::from_millis(15));
        publish(&slot_pub, 5, 21);
    });
    assert_eq!(slot.wait(Duration::from_secs(5)), Some((5, 21)));
    publisher.join().unwrap();

    assert_eq!(slot.wait(Duration::ZERO), Some((5, 21)));
    assert_eq!(slot.wait(Duration::MAX), Some((5, 21)));
}

#[test]
fn wait_with_max_duration_wakes_without_overflow() {
    let slot = Arc::new(AdapterLuidSlot::new());
    let slot_pub = Arc::clone(&slot);
    let publisher = thread::spawn(move || {
        thread::sleep(Duration::from_millis(15));
        publish(&slot_pub, 6, 33);
    });
    assert_eq!(slot.wait(Duration::MAX), Some((6, 33)));
    publisher.join().unwrap();
}

#[test]
fn wait_times_out_after_spurious_wakeups() {
    let slot = Arc::new(AdapterLuidSlot::new());
    let _ = slot.state();
    let slot_wake = Arc::clone(&slot);
    let waker = thread::spawn(move || {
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
    slot.subscribe(Arc::new(move |luid: (i32, u32)| seen_cb.lock().unwrap().push(luid)));

    let slot_pub = Arc::clone(&slot);
    let publisher = thread::spawn(move || {
        thread::sleep(Duration::from_millis(10));
        publish(&slot_pub, 11, 22);
    });
    assert_eq!(slot.wait(Duration::from_secs(5)), Some((11, 22)));
    publisher.join().unwrap();

    assert_eq!(slot.get(), Some((11, 22)));
    assert_eq!(slot.wait(Duration::ZERO), Some((11, 22)));
    assert_eq!(*seen.lock().unwrap(), [(11, 22)]);
}
