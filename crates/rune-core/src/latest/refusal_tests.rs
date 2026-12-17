use super::*;
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

fn counter() -> (Waker, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    (
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }),
        wakes,
    )
}

fn eventually(what: &str, done: impl Fn() -> bool) {
    let deadline = crate::time::now() + Duration::from_secs(5);
    while !done() {
        assert!(crate::time::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[derive(Clone)]
struct KeyDropProbe {
    id: u32,
    track_drop: bool,
    inner: Weak<Inner<u32>>,
    drops: Arc<AtomicUsize>,
    locked_drops: Arc<AtomicUsize>,
}

impl PartialEq for KeyDropProbe {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Drop for KeyDropProbe {
    fn drop(&mut self) {
        if !self.track_drop {
            return;
        }
        self.drops.fetch_add(1, Ordering::SeqCst);
        if self
            .inner
            .upgrade()
            .is_some_and(|inner| inner.slot.try_lock().is_err())
        {
            self.locked_drops.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[test]
fn refused_request_if_changed_clears_key_and_drops_outside_slot_lock() {
    let limiter = Limiter::new(1);
    limiter.refuse_workers(true);
    let (waker, wakes) = counter();
    let search = Latest::on(limiter.clone(), Some(waker));
    let drops = Arc::new(AtomicUsize::new(0));
    let locked_drops = Arc::new(AtomicUsize::new(0));
    let probe = KeyDropProbe {
        id: 7,
        track_drop: true,
        inner: Arc::downgrade(&search.inner),
        drops: Arc::clone(&drops),
        locked_drops: Arc::clone(&locked_drops),
    };

    search.request_if_changed(&probe, |k| k.id * 2);
    assert!(!search.is_pending() && !search.has_ready() && !search.is_busy());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert!(guard(&search.inner.slot).key.is_none());
    assert!(matches!(guard(&search.inner.slot).schedule, Schedule::Idle));
    // Both the cloned input captured by the closure and the stored deduplication key must drop
    // immediately outside the slot mutex.
    assert_eq!(drops.load(Ordering::SeqCst), 2);
    assert_eq!(locked_drops.load(Ordering::SeqCst), 0);

    limiter.refuse_workers(false);
    search.request_if_changed(&probe, |k| k.id * 3);
    eventually("same key runs after refusal clears it", || {
        wakes.load(Ordering::SeqCst) == 1
    });
    assert_eq!(search.take(), Some(21));
}

#[test]
fn refused_debounce_and_drive_reschedule_settle_slot_to_idle() {
    let limiter = Limiter::new(1);
    limiter.refuse_workers(true);
    let search = Latest::<String>::on(limiter.clone(), None).debounce(Duration::from_secs(60));
    let key = String::from("alpha");
    search.request_if_changed(&key, |q| q);
    assert!(!search.is_pending() && !search.has_ready() && !search.is_busy());
    assert!(guard(&search.inner.slot).key.is_none());

    limiter.refuse_workers(false);
    search.request_if_changed(&key, |q| q);
    assert!(search.is_pending(), "cleared key must allow the same debounced query to re-arm");
    search.cancel();

    limiter.refuse_workers(true);
    let on_debounce_slot = Latest::<u32>::on(limiter.clone(), None);
    let future = crate::time::now() + Duration::from_secs(60);
    let epoch = {
        let mut slot = guard(&on_debounce_slot.inner.slot);
        let _old = slot.wait(future, Box::new(|| Some(1)));
        let epoch = slot.next_epoch();
        slot.schedule = Schedule::Debouncing { epoch, due: future };
        epoch
    };
    Drive::on_debounce(Arc::clone(&on_debounce_slot.inner), epoch, &limiter);
    assert!(!on_debounce_slot.is_pending() && !on_debounce_slot.has_ready());
    assert!(matches!(guard(&on_debounce_slot.inner.slot).schedule, Schedule::Idle));

    let drive_slot = Latest::<u32>::on(limiter.clone(), None);
    {
        let mut slot = guard(&drive_slot.inner.slot);
        let _old = slot.wait(future, Box::new(|| Some(2)));
        let epoch = slot.next_epoch();
        slot.schedule = Schedule::Queued { epoch };
    }
    Drive::drive(Arc::clone(&drive_slot.inner), &limiter);
    assert!(!drive_slot.is_pending() && !drive_slot.has_ready());
    assert!(matches!(guard(&drive_slot.inner.slot).schedule, Schedule::Idle));
}

#[test]
fn stale_queued_epoch_failure_does_not_clear_newer_queued_request() {
    let limiter = Limiter::new(1);
    limiter.refuse_workers(true);
    let search = Latest::<u32>::on(limiter.clone(), None);
    let (attempt1, epoch1, epoch2) = {
        let mut slot = guard(&search.inner.slot);
        let _old = slot.wait(crate::time::now(), Box::new(|| Some(1)));
        let attempt1 = slot.seq.current();
        let epoch1 = slot.next_epoch();
        let _old2 = slot.wait(crate::time::now(), Box::new(|| Some(2)));
        let epoch2 = slot.next_epoch();
        slot.schedule = Schedule::Queued { epoch: epoch2 };
        (attempt1, epoch1, epoch2)
    };

    search.inner.handle_submit_failure(epoch1, Some(attempt1), &limiter);
    assert!(search.is_pending());
    assert!(matches!(
        guard(&search.inner.slot).schedule,
        Schedule::Queued { epoch } if epoch == epoch2
    ));
}

#[test]
fn piggybacked_enqueue_retries_once_and_settles_if_retry_also_fails() {
    struct DropCount(Arc<AtomicUsize>);
    impl Drop for DropCount {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    // Retry succeeds when the limiter is open again.
    let open = Limiter::new(1);
    let (waker, wakes) = counter();
    let search = Latest::<u32>::on(open.clone(), Some(waker));
    let (attempt1, epoch1) = {
        let mut slot = guard(&search.inner.slot);
        let now = crate::time::now();
        let _old = slot.wait(now, Box::new(|| Some(1)));
        let attempt1 = slot.seq.current();
        let epoch1 = slot.next_epoch();
        slot.schedule = Schedule::Queued { epoch: epoch1 };
        let _old2 = slot.wait(now, Box::new(|| Some(99)));
        (attempt1, epoch1)
    };
    search.inner.handle_submit_failure(epoch1, Some(attempt1), &open);
    eventually("piggybacked retry lands", || wakes.load(Ordering::SeqCst) == 1);
    assert_eq!(search.take(), Some(99));

    // Retry also fails (both immediate and debounced): settles once without double-drop.
    let closed = Limiter::new(1);
    closed.refuse_workers(true);
    for delay in [Duration::ZERO, Duration::from_secs(60)] {
        let refused = Latest::<u32>::on(closed.clone(), None);
        let drops = Arc::new(AtomicUsize::new(0));
        let token = DropCount(Arc::clone(&drops));
        let (attempt1, epoch1) = {
            let mut slot = guard(&refused.inner.slot);
            let now = crate::time::now();
            let _old = slot.wait(now, Box::new(|| Some(1)));
            let attempt1 = slot.seq.current();
            let epoch1 = slot.next_epoch();
            slot.schedule = Schedule::Queued { epoch: epoch1 };
            slot.key = Some(Box::new(42u32));
            let _old2 = slot.wait(
                now + delay,
                Box::new(move || {
                    let _keep = &token;
                    Some(2)
                }),
            );
            (attempt1, epoch1)
        };
        refused.inner.handle_submit_failure(epoch1, Some(attempt1), &closed);
        assert!(!refused.is_pending() && !refused.has_ready() && !refused.is_busy());
        assert!(guard(&refused.inner.slot).key.is_none());
        assert!(matches!(guard(&refused.inner.slot).schedule, Schedule::Idle));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn drain_guard_aborts_queued_tasks_when_respawn_refused_and_catches_abort_panic() {
    struct GatedPanicDrive {
        started: Arc<AtomicBool>,
        release: Mutex<Option<mpsc::Receiver<()>>>,
    }
    impl Drive for GatedPanicDrive {
        fn drive(self: Arc<Self>, _: &Arc<Limiter>) {
            self.started.store(true, Ordering::SeqCst);
            if let Some(rx) = self.release.lock().unwrap_or_else(|e| e.into_inner()).take() {
                rx.recv().ok();
            }
            panic!("intentional unwind with refused respawn");
        }
        fn on_debounce(self: Arc<Self>, _: u64, _: &Arc<Limiter>) {}
        fn abort_queued(self: Arc<Self>) {}
    }

    struct PanicAbortDrive(Arc<AtomicUsize>);
    impl Drive for PanicAbortDrive {
        fn drive(self: Arc<Self>, _: &Arc<Limiter>) {}
        fn on_debounce(self: Arc<Self>, _: u64, _: &Arc<Limiter>) {}
        fn abort_queued(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
            panic!("abort hook panic must not abort drain guard");
        }
    }

    let limiter = Limiter::new(1);
    let started = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    assert!(limiter.submit_now(1, Arc::new(GatedPanicDrive {
        started: Arc::clone(&started),
        release: Mutex::new(Some(rx)),
    })));
    eventually("blocker drive starts", || started.load(Ordering::SeqCst));

    let panic_aborts = Arc::new(AtomicUsize::new(0));
    assert!(limiter.submit_now(2, Arc::new(PanicAbortDrive(Arc::clone(&panic_aborts)))));

    let (waker, wakes) = counter();
    let search = Latest::<u32>::on(limiter.clone(), Some(waker));
    search.request_if_changed(&String::from("queued"), |_| 55);
    assert!(search.is_pending());

    limiter.refuse_workers(true);
    tx.send(()).unwrap();

    eventually("queued task aborted after refused respawn", || {
        !search.is_pending() && limiter.active() == 0
    });
    assert!(!search.has_ready() && !search.is_busy());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert_eq!(panic_aborts.load(Ordering::SeqCst), 1);
    assert!(guard(&search.inner.slot).key.is_none());
    assert!(matches!(guard(&search.inner.slot).schedule, Schedule::Idle));

    limiter.refuse_workers(false);
    search.request_if_changed(&String::from("queued"), |_| 77);
    eventually("same key recovers after respawn refusal", || {
        wakes.load(Ordering::SeqCst) == 1
    });
    assert_eq!(search.take(), Some(77));
}

#[test]
fn abort_queued_ignores_idle_debouncing_and_settled_slots() {
    let limiter = Limiter::new(1);
    let search = Latest::<u32>::on(limiter, None);
    let future = crate::time::now() + Duration::from_secs(60);
    let epoch = {
        let mut slot = guard(&search.inner.slot);
        let _old = slot.wait(future, Box::new(|| Some(1)));
        let epoch = slot.next_epoch();
        slot.schedule = Schedule::Debouncing { epoch, due: future };
        epoch
    };
    Drive::abort_queued(Arc::clone(&search.inner));
    assert!(search.is_pending());
    assert!(matches!(
        guard(&search.inner.slot).schedule,
        Schedule::Debouncing { epoch: g, .. } if g == epoch
    ));

    // A queued schedule with an already-settled answer resets to Idle without dropping the answer.
    {
        let mut slot = guard(&search.inner.slot);
        let _old = std::mem::replace(&mut slot.request, Request::Settled(Some(12)));
        let epoch = slot.next_epoch();
        slot.schedule = Schedule::Queued { epoch };
    }
    Drive::abort_queued(Arc::clone(&search.inner));
    assert!(matches!(guard(&search.inner.slot).schedule, Schedule::Idle));
    assert_eq!(search.take(), Some(12));
}

#[test]
fn failed_spawn_rollback_does_not_claim_newer_epoch_for_same_slot() {
    struct AbortCount(Arc<AtomicUsize>);
    impl Drive for AbortCount {
        fn drive(self: Arc<Self>, _: &Arc<Limiter>) {}
        fn on_debounce(self: Arc<Self>, _: u64, _: &Arc<Limiter>) {}
        fn abort_queued(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    // Epoch 1 was already consumed and epoch 2 for the same slot is queued with no live drainer
    // left once `running` drops 1 -> 0: rollback for epoch 1 returns `true` (does not claim
    // epoch 2 as its own failed submission) and aborts the orphaned epoch 2 task.
    let limiter = Limiter::new(2);
    let aborts = Arc::new(AtomicUsize::new(0));
    let task: Arc<dyn Drive> = Arc::new(AbortCount(Arc::clone(&aborts)));
    limiter.seed_queued(2, 1, Arc::clone(&task));
    assert!(limiter.rollback_failed_spawn(1, &task));
    assert_eq!(aborts.load(Ordering::SeqCst), 1);
    assert_eq!(limiter.active(), 0);

    // Same scenario with a real `Latest` slot settles the orphaned epoch 2 instead of stranding.
    let limiter = Limiter::new(2);
    let search = Latest::<u32>::on(limiter.clone(), None);
    {
        let mut slot = guard(&search.inner.slot);
        let _old = slot.wait(crate::time::now(), Box::new(|| Some(42)));
        slot.schedule = Schedule::Queued { epoch: 2 };
    }
    let task: Arc<dyn Drive> = search.inner.clone();
    limiter.seed_queued(2, 1, Arc::clone(&task));
    assert!(limiter.rollback_failed_spawn(1, &task));
    assert!(!search.is_pending() && !search.has_ready() && !search.is_busy());
    assert!(matches!(guard(&search.inner.slot).schedule, Schedule::Idle));

    // When another drainer remains active (`running` drops 2 -> 1), epoch 2 stays queued.
    let limiter = Limiter::new(2);
    let aborts = Arc::new(AtomicUsize::new(0));
    let task: Arc<dyn Drive> = Arc::new(AbortCount(Arc::clone(&aborts)));
    limiter.seed_queued(2, 2, Arc::clone(&task));
    assert!(limiter.rollback_failed_spawn(1, &task));
    assert_eq!(aborts.load(Ordering::SeqCst), 0);
    assert_eq!(limiter.active(), 1);

    // Matching epoch 1 is removed directly and returned as `false` for `handle_submit_failure`.
    let limiter = Limiter::new(1);
    let aborts = Arc::new(AtomicUsize::new(0));
    let task: Arc<dyn Drive> = Arc::new(AbortCount(Arc::clone(&aborts)));
    limiter.seed_queued(1, 1, Arc::clone(&task));
    assert!(!limiter.rollback_failed_spawn(1, &task));
    assert_eq!(aborts.load(Ordering::SeqCst), 0);
    assert_eq!(limiter.active(), 0);
}
