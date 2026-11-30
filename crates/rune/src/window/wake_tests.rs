//! Atomic wake coalescing and lost-wake concurrency tests for `WakeGate`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use super::WakeGate;

#[test]
fn burst_of_1000_concurrent_wakes_emits_exactly_one_event() {
    let gate = WakeGate::new();
    let sent = Arc::new(AtomicUsize::new(0));
    let sent_c = Arc::clone(&sent);
    let waker = gate.waker(move || {
        sent_c.fetch_add(1, Ordering::AcqRel);
        true
    });

    const THREADS: usize = 8;
    const PER_THREAD: usize = 125;
    assert_eq!(THREADS * PER_THREAD, 1_000);

    let barrier = Arc::new(Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|_| {
            let barrier = Arc::clone(&barrier);
            let waker = Arc::clone(&waker);
            thread::spawn(move || {
                barrier.wait();
                for _ in 0..PER_THREAD {
                    waker();
                }
            })
        })
        .collect();

    for handle in handles {
        handle.join().expect("producer thread panicked");
    }

    assert!(gate.is_pending(), "pending flag must remain set until consumer clears it");
    assert_eq!(
        sent.load(Ordering::Acquire),
        1,
        "1,000 concurrent wakes before drain must emit exactly one wake event",
    );
}

#[test]
fn clear_before_drain_rearms_for_fresh_wake() {
    let gate = WakeGate::new();
    let sent = Arc::new(AtomicUsize::new(0));
    let sent_a = Arc::clone(&sent);
    let waker_a = gate.waker(move || {
        sent_a.fetch_add(1, Ordering::AcqRel);
        true
    });
    let sent_b = Arc::clone(&sent);
    let waker_b = gate.waker(move || {
        sent_b.fetch_add(1, Ordering::AcqRel);
        true
    });

    assert!(!gate.is_pending());

    // Two wakers sharing the same WakeGate coalesce onto one event.
    waker_a();
    waker_b();
    waker_a();
    assert!(gate.is_pending());
    assert_eq!(sent.load(Ordering::Acquire), 1);

    // Consumer clears before draining; next wake emits a fresh event.
    gate.clear();
    assert!(!gate.is_pending());

    waker_b();
    assert!(gate.is_pending());
    assert_eq!(sent.load(Ordering::Acquire), 2);

    // Another burst before clear still coalesces.
    for _ in 0..64 {
        waker_a();
        waker_b();
    }
    assert_eq!(sent.load(Ordering::Acquire), 2);

    gate.clear();
    assert!(!gate.is_pending());
    waker_a();
    assert_eq!(sent.load(Ordering::Acquire), 3);
}

#[test]
fn failed_send_resets_pending_flag_so_retry_succeeds() {
    let gate = WakeGate::new();
    let allow_send = Arc::new(AtomicBool::new(false));
    let attempts = Arc::new(AtomicUsize::new(0));
    let delivered = Arc::new(AtomicUsize::new(0));

    let allow_c = Arc::clone(&allow_send);
    let attempts_c = Arc::clone(&attempts);
    let delivered_c = Arc::clone(&delivered);
    let waker = gate.waker(move || {
        attempts_c.fetch_add(1, Ordering::AcqRel);
        if allow_c.load(Ordering::Acquire) {
            delivered_c.fetch_add(1, Ordering::AcqRel);
            true
        } else {
            false
        }
    });

    // First send fails: pending flag must reset to false so future wakes are not wedged.
    waker();
    assert_eq!(attempts.load(Ordering::Acquire), 1);
    assert_eq!(delivered.load(Ordering::Acquire), 0);
    assert!(!gate.is_pending(), "failed send must clear the pending flag");

    // Second send also fails: still retries cleanly without wedging.
    waker();
    assert_eq!(attempts.load(Ordering::Acquire), 2);
    assert_eq!(delivered.load(Ordering::Acquire), 0);
    assert!(!gate.is_pending());

    // Once send succeeds, pending stays true and subsequent wakes coalesce.
    allow_send.store(true, Ordering::Release);
    waker();
    waker();
    waker();
    assert_eq!(attempts.load(Ordering::Acquire), 3);
    assert_eq!(delivered.load(Ordering::Acquire), 1);
    assert!(gate.is_pending());
}

#[test]
fn concurrent_producer_consumer_stress_loses_zero_wakes() {
    const PRODUCERS: usize = 4;
    const ITEMS_PER_PRODUCER: u64 = 5_000;
    const TOTAL_ITEMS: u64 = (PRODUCERS as u64) * ITEMS_PER_PRODUCER;
    // Sum of 1..=TOTAL_ITEMS
    const EXPECTED_SUM: u64 = TOTAL_ITEMS * (TOTAL_ITEMS + 1) / 2;

    let gate = WakeGate::new();
    let queue: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let sent = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel::<()>();

    let sent_c = Arc::clone(&sent);
    let waker = gate.waker(move || {
        sent_c.fetch_add(1, Ordering::AcqRel);
        tx.send(()).is_ok()
    });

    let start = Arc::new(Barrier::new(PRODUCERS + 1));

    let consumer_gate = gate.clone();
    let consumer_queue = Arc::clone(&queue);
    let consumer_start = Arc::clone(&start);
    let consumer = thread::spawn(move || {
        consumer_start.wait();
        let mut drained_count: u64 = 0;
        let mut drained_sum: u64 = 0;
        while drained_count < TOTAL_ITEMS {
            rx.recv_timeout(Duration::from_secs(10))
                .expect("lost wake: consumer timed out waiting for remaining items");
            // Critical ordering: clear pending BEFORE draining the queue so any producer
            // racing concurrently either lands in this drain or posts a fresh wake event.
            consumer_gate.clear();
            let batch = std::mem::take(&mut *consumer_queue.lock().unwrap());
            drained_count += batch.len() as u64;
            drained_sum += batch.into_iter().sum::<u64>();
        }
        // Drain any trailing wake that raced with the last batch.
        while rx.try_recv().is_ok() {
            consumer_gate.clear();
            let batch = std::mem::take(&mut *consumer_queue.lock().unwrap());
            drained_count += batch.len() as u64;
            drained_sum += batch.into_iter().sum::<u64>();
        }
        (drained_count, drained_sum)
    });

    let producers: Vec<_> = (0..PRODUCERS)
        .map(|p| {
            let start = Arc::clone(&start);
            let queue = Arc::clone(&queue);
            let waker = Arc::clone(&waker);
            thread::spawn(move || {
                start.wait();
                let base = (p as u64) * ITEMS_PER_PRODUCER;
                for i in 1..=ITEMS_PER_PRODUCER {
                    queue.lock().unwrap().push(base + i);
                    waker();
                }
            })
        })
        .collect();

    for producer in producers {
        producer.join().expect("producer thread panicked");
    }
    let (drained_count, drained_sum) = consumer.join().expect("consumer thread panicked");

    assert_eq!(drained_count, TOTAL_ITEMS, "every enqueued item must be drained");
    assert_eq!(drained_sum, EXPECTED_SUM, "drained item checksum must match");
    assert!(queue.lock().unwrap().is_empty(), "queue must be empty after final drain");
    assert!(!gate.is_pending(), "pending flag must be clear after draining trailing wakes");
    assert!(
        sent.load(Ordering::Acquire) < TOTAL_ITEMS as usize,
        "burst load should coalesce wakes instead of posting one event per item",
    );
}

#[test]
fn shared_core_burst_coalesces_through_wake_gate_and_rearms() {
    let gate = WakeGate::new();
    let sent = Arc::new(AtomicUsize::new(0));
    let sent_c = Arc::clone(&sent);
    let waker = gate.waker(move || {
        sent_c.fetch_add(1, Ordering::AcqRel);
        true
    });

    let shared = crate::app::SharedCore::default();
    shared.connect(waker);
    assert_eq!(sent.load(Ordering::Acquire), 1, "connect emits the initial wake");

    for _ in 0..1_000 {
        shared.wake_app();
    }
    assert_eq!(
        sent.load(Ordering::Acquire),
        1,
        "1,000 SharedCore::wake_app calls before drain must coalesce into the in-flight wake",
    );
    assert!(gate.is_pending());

    // Simulate Host::handle_user_event clearing app_woken before draining SharedCore.
    gate.clear();
    let requests = shared.take_window();
    assert!(requests.woken);
    assert!(!gate.is_pending());

    shared.wake_app();
    assert_eq!(sent.load(Ordering::Acquire), 2, "next wake after clear emits a fresh event");
    assert!(gate.is_pending());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn overlay_wake_gate_coalesces_update_burst_and_rearms() {
    use std::rc::Rc;

    use crate::overlay::{AppOverlayDefaults, OverlayHost, PendingOverlay};
    use crate::tooling::AppSpec;
    use crate::{OverlayOptions, OverlaySpec};

    fn view(_: &usize, _: &mut crate::Cx<usize>) -> crate::El { crate::el() }

    let app = AppSpec::new("wake-coalesce", (40.0, 20.0), || 0usize, view);
    let spec = OverlaySpec::new("wake-coalesce", app.size, view).options(OverlayOptions::default());
    let (mut host, handle) = OverlayHost::new(spec, 0usize, &app, AppOverlayDefaults::default());

    let gate = WakeGate::new();
    let sent = Arc::new(AtomicUsize::new(0));
    let sent_c = Arc::clone(&sent);
    let wake = gate.waker(move || {
        sent_c.fetch_add(1, Ordering::AcqRel);
        true
    });

    host.set_app_wake_gate(gate.clone());
    host.connect(wake, Arc::new(|| {}), Arc::new(|| {}), Rc::default());
    assert_eq!(sent.load(Ordering::Acquire), 1, "connect posts one initial WakeEvent::App");

    for _ in 0..1_000 {
        handle.update(|n, _| *n += 1);
    }
    assert_eq!(
        sent.load(Ordering::Acquire),
        1,
        "1,000 overlay updates before drain must coalesce onto the single in-flight wake",
    );

    // Consumer clears the gate before syncing; the next update posts a fresh wake.
    gate.clear();
    assert!(!gate.is_pending());
    handle.update(|n, _| *n += 1);
    assert_eq!(sent.load(Ordering::Acquire), 2);
    assert!(gate.is_pending());
}
