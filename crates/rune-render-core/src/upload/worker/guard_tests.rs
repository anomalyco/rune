use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use super::{DeferredRegistry, PendingGuard, PendingState};

struct TrackedHandle {
    drops: Arc<AtomicUsize>,
}

impl Drop for TrackedHandle {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Release);
    }
}

fn new_waiting(
    device_key: u64,
    handle: TrackedHandle,
) -> Arc<PendingGuard<TrackedHandle>> {
    Arc::new(PendingGuard {
        device_key,
        state: Mutex::new(PendingState::Waiting(handle)),
    })
}

#[test]
fn waiting_activates_in_fifo_order_and_clears_has_pending() {
    let reg: DeferredRegistry<TrackedHandle, u64> = DeferredRegistry::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let g1 = new_waiting(10, TrackedHandle { drops: Arc::clone(&drops) });
    let g2 = new_waiting(20, TrackedHandle { drops: Arc::clone(&drops) });
    reg.push_pending(&g1);
    reg.push_pending(&g2);
    assert!(reg.has_pending());

    let mut created = Vec::new();
    let mut published = Vec::new();
    let (pruned, any) = reg.activate_all(
        |key, _| {
            created.push(key);
            Some((key, vec![key + 1], Some(key)))
        },
        |key| {
            published.push(key);
            true
        },
        |_| {},
    );
    assert_eq!(created, vec![10, 20]);
    assert_eq!(published, vec![10, 20]);
    assert_eq!(pruned, vec![11, 21]);
    assert!(any);
    assert!(!reg.has_pending());
    assert_eq!(drops.load(Ordering::Acquire), 2);
    assert_eq!(reg.clone_active(10), Some(10));
    assert_eq!(reg.clone_active(20), Some(20));

    assert!(reg.close_guard(&g1));
    assert_eq!(reg.take_active(10), Some(10));
    assert!(reg.close_guard(&g2));
    assert_eq!(reg.take_active(20), Some(20));
}

#[test]
fn concurrent_activation_waits_until_workers_are_published() {
    let reg = Arc::new(DeferredRegistry::<TrackedHandle, u64>::new());
    let drops = Arc::new(AtomicUsize::new(0));
    let g1 = new_waiting(42, TrackedHandle { drops: Arc::clone(&drops) });
    reg.push_pending(&g1);

    let entered_create = Arc::new(Barrier::new(2));
    let release_create = Arc::new(Barrier::new(2));
    let published_flag = Arc::new(AtomicBool::new(false));
    let waiter_done = Arc::new(AtomicBool::new(false));

    let reg1 = Arc::clone(&reg);
    let b_enter = Arc::clone(&entered_create);
    let b_release = Arc::clone(&release_create);
    let pub1 = Arc::clone(&published_flag);
    let t1 = std::thread::spawn(move || {
        reg1.activate_all(
            |key, _| {
                b_enter.wait();
                b_release.wait();
                Some((key, Vec::<()>::new(), Some(key)))
            },
            |_| {
                pub1.store(true, Ordering::Release);
                true
            },
            |_| {},
        );
    });

    entered_create.wait();
    assert!(
        reg.has_pending(),
        "has_pending must remain true while activation is in flight"
    );

    // Pruning/evicting an unrelated key while activation holds the popped guard must not clear
    // `has_pending` either.
    reg.evict_pending_by_key(999);
    assert!(reg.has_pending());

    let waiter_started = Arc::new(Barrier::new(2));
    let reg2 = Arc::clone(&reg);
    let done2 = Arc::clone(&waiter_done);
    let pub2 = Arc::clone(&published_flag);
    let b_started = Arc::clone(&waiter_started);
    let t2 = std::thread::spawn(move || {
        let saw_pending = reg2.has_pending();
        b_started.wait();
        assert!(saw_pending);
        reg2.activate_all(|_, _| Some((0, Vec::<()>::new(), None::<u64>)), |_| false, |_| {});
        assert!(
            pub2.load(Ordering::Acquire),
            "concurrent caller must not return before first activator publishes"
        );
        assert_eq!(reg2.clone_active(42), Some(42));
        done2.store(true, Ordering::Release);
    });

    waiter_started.wait();
    std::thread::sleep(Duration::from_millis(20));
    assert!(!waiter_done.load(Ordering::Acquire));

    release_create.wait();
    t1.join().unwrap();
    t2.join().unwrap();
    assert!(waiter_done.load(Ordering::Acquire));
    assert!(!reg.has_pending());
    assert!(reg.close_guard(&g1));
    assert_eq!(reg.take_active(42), Some(42));
}

#[test]
fn close_guard_waits_until_activation_drops_pending_handle() {
    let reg = Arc::new(DeferredRegistry::<TrackedHandle, u64>::new());
    let drops = Arc::new(AtomicUsize::new(0));
    let g1 = new_waiting(7, TrackedHandle { drops: Arc::clone(&drops) });
    reg.push_pending(&g1);

    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let reg1 = Arc::clone(&reg);
    let b_enter = Arc::clone(&entered);
    let b_release = Arc::clone(&release);
    let t1 = std::thread::spawn(move || {
        reg1.activate_all(
            |key, _| {
                b_enter.wait();
                b_release.wait();
                Some((key, Vec::<()>::new(), Some(key)))
            },
            |_| true,
            |_| {},
        );
    });

    entered.wait();

    let reg2 = Arc::clone(&reg);
    let g2 = Arc::clone(&g1);
    let drops2 = Arc::clone(&drops);
    let t2 = std::thread::spawn(move || {
        let was_active = reg2.close_guard(&g2);
        assert!(was_active);
        assert_eq!(
            drops2.load(Ordering::Acquire),
            1,
            "pending device/queue clone must already be dropped when close_guard returns"
        );
        assert_eq!(reg2.take_active(7), Some(7));
    });

    std::thread::sleep(Duration::from_millis(20));
    release.wait();
    t1.join().unwrap();
    t2.join().unwrap();
}

#[test]
fn register_eager_rolls_back_active_worker_on_panic() {
    let reg: DeferredRegistry<TrackedHandle, u64> = DeferredRegistry::new();
    let pending = PendingGuard { device_key: 55, state: Mutex::new(PendingState::Closed) };
    let shutdown_keys = Arc::new(Mutex::new(Vec::new()));
    let sk = Arc::clone(&shutdown_keys);

    let res = catch_unwind(AssertUnwindSafe(|| {
        reg.register_eager(
            &pending,
            || (55u64, Vec::<()>::new(), Some(55u64)),
            |_, _| panic!("simulated registration callback panic"),
            move |key| sk.lock().unwrap().push(key),
        );
    }));
    assert!(res.is_err());
    assert_eq!(reg.take_active(55), None, "leaked worker must be removed on unwind");
    assert_eq!(*shutdown_keys.lock().unwrap(), vec![55]);
    assert!(matches!(*pending.state.lock().unwrap(), PendingState::Closed));
}

#[test]
fn pending_deque_preserves_fifo_across_eviction_drop_and_wraparound() {
    let reg: DeferredRegistry<TrackedHandle, u64> = DeferredRegistry::new();
    let drops = Arc::new(AtomicUsize::new(0));

    // Wave 1: drain 8 entries to advance the VecDeque head index.
    let wave1: Vec<_> = (1..=8u64)
        .map(|k| new_waiting(k, TrackedHandle { drops: Arc::clone(&drops) }))
        .collect();
    for g in &wave1 {
        reg.push_pending(g);
    }
    let mut seen1 = Vec::new();
    let (_, any1) = reg.activate_all(
        |key, _| {
            seen1.push(key);
            Some((key, Vec::<()>::new(), Some(key)))
        },
        |_| true,
        |_| {},
    );
    assert!(any1);
    assert_eq!(seen1, (1..=8u64).collect::<Vec<_>>());
    assert!(!reg.has_pending());

    // Wave 2: exercise wrap-around with a dropped weak guard, a duplicate key evicted once, and a
    // late enqueue from `publish` (after `pg.state` is released, respecting lock order).
    let g10 = new_waiting(10, TrackedHandle { drops: Arc::clone(&drops) });
    let g_dead = new_waiting(20, TrackedHandle { drops: Arc::clone(&drops) });
    let g30_first = new_waiting(30, TrackedHandle { drops: Arc::clone(&drops) });
    let g30_second = new_waiting(30, TrackedHandle { drops: Arc::clone(&drops) });
    let g40 = new_waiting(40, TrackedHandle { drops: Arc::clone(&drops) });
    let g50 = new_waiting(50, TrackedHandle { drops: Arc::clone(&drops) });
    for g in [&g10, &g_dead, &g30_first, &g30_second, &g40] {
        reg.push_pending(g);
    }
    drop(g_dead);
    reg.evict_pending_by_key(30);
    assert!(matches!(*g30_first.state.lock().unwrap(), PendingState::Closed));
    assert!(matches!(*g30_second.state.lock().unwrap(), PendingState::Waiting(_)));

    let mut seen2 = Vec::new();
    let mut pushed_late = false;
    let (_, any2) = reg.activate_all(
        |key, _| {
            seen2.push(key);
            Some((key, Vec::<()>::new(), Some(key)))
        },
        |_| {
            if !pushed_late {
                pushed_late = true;
                reg.push_pending(&g50);
            }
            true
        },
        |_| {},
    );
    assert!(any2);
    assert_eq!(seen2, vec![10, 30, 40, 50]);
    assert!(!reg.has_pending());
    assert_eq!(drops.load(Ordering::Acquire), 14);
}
