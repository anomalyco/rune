use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};

fn test_pool(
    keep: usize,
    linger: Duration,
    tidy_idle: Duration,
    tidy_min_gap: Duration,
    tidy: Option<Arc<dyn Fn() + Send + Sync>>,
) -> PoolHandle {
    PoolHandle::Owned(Arc::new(Pool::new(
        KeepPolicy::Explicit { keep },
        linger,
        Some(KEEP_IDLE_EXIT),
        tidy_idle,
        tidy_min_gap,
        TidyHook::Custom(tidy),
    )))
}

fn test_pool_with_hibernate(
    keep: usize,
    linger: Duration,
    keep_idle_exit: Duration,
    tidy_idle: Duration,
    tidy_min_gap: Duration,
    tidy: Option<Arc<dyn Fn() + Send + Sync>>,
) -> PoolHandle {
    PoolHandle::Owned(Arc::new(Pool::new(
        KeepPolicy::Default { keep },
        linger,
        Some(keep_idle_exit),
        tidy_idle,
        tidy_min_gap,
        TidyHook::Custom(tidy),
    )))
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = crate::time::now() + timeout;
    while !pred() {
        if crate::time::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

#[test]
fn zero_kept_workers_drains_and_accepts_more_work() {
    let pool = test_pool(0, Duration::from_millis(40), super::super::IDLE, super::super::IDLE_MIN_GAP, None);

    // First burst: two concurrent jobs scale the pool to two workers.
    let start = Arc::new(Barrier::new(3));
    let release = Arc::new(Barrier::new(3));
    let done = Arc::new(AtomicUsize::new(0));
    for i in 0..2 {
        let s = Arc::clone(&start);
        let r = Arc::clone(&release);
        let d = Arc::clone(&done);
        pool.run(format!("burst-1-{i}").into(), Box::new(move || {
            s.wait();
            r.wait();
            d.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap();
    }
    start.wait();
    assert_eq!(pool.threads(), 2);
    release.wait();
    assert!(wait_until(Duration::from_secs(2), || done.load(Ordering::SeqCst) == 2));

    // With keep == 0, every worker retires after linger.
    assert!(
        wait_until(Duration::from_secs(2), || pool.threads() == 0),
        "expected zero-keep pool to drain all workers, got {}",
        pool.threads(),
    );

    // Pool accepts new work on demand after draining completely, then drains again.
    let (tx, rx) = mpsc::channel();
    pool.run("after-drain".into(), Box::new(move || {
        tx.send(42usize).unwrap();
    }))
    .unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 42);
    assert!(
        wait_until(Duration::from_secs(2), || pool.threads() == 0),
        "expected pool to drain again after follow-up job, got {}",
        pool.threads(),
    );
}

#[test]
fn retiring_worker_runs_tidy_with_one_kept_worker() {
    let tidies = Arc::new(AtomicUsize::new(0));
    let (tidy_tx, tidy_rx) = mpsc::channel();
    let hook: Arc<dyn Fn() + Send + Sync> = {
        let tidies = Arc::clone(&tidies);
        Arc::new(move || {
            tidies.fetch_add(1, Ordering::SeqCst);
            tidy_tx.send(()).ok();
        })
    };

    // tidy_idle is 10s (far beyond the 40ms linger), so tidy is NOT due by timer when retiring.
    let pool = test_pool(
        1,
        Duration::from_millis(40),
        Duration::from_secs(10),
        Duration::from_secs(180),
        Some(hook),
    );

    let start = Arc::new(Barrier::new(3));
    let release = Arc::new(Barrier::new(3));
    for i in 0..2 {
        let s = Arc::clone(&start);
        let r = Arc::clone(&release);
        pool.run(format!("work-{i}").into(), Box::new(move || {
            s.wait();
            r.wait();
        }))
        .unwrap();
    }
    start.wait();
    assert_eq!(pool.threads(), 2);
    release.wait();

    // Overflow worker retires and runs its tidy even though tidy_idle (10s) is not due.
    tidy_rx.recv_timeout(Duration::from_secs(2)).expect("retiring overflow worker should run tidy");
    assert!(wait_until(Duration::from_secs(2), || pool.threads() == 1));
    assert_eq!(tidies.load(Ordering::SeqCst), 1);

    // The one kept worker stays alive past another linger without retiring.
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(pool.threads(), 1);
    assert_eq!(tidies.load(Ordering::SeqCst), 1);

    // Lowering keep to 0 retires the remaining worker and runs its tidy on the way out.
    pool.set_keep(0);
    tidy_rx.recv_timeout(Duration::from_secs(2)).expect("retiring kept worker should run tidy");
    assert!(wait_until(Duration::from_secs(2), || pool.threads() == 0));
    assert_eq!(tidies.load(Ordering::SeqCst), 2);
}

#[test]
fn retiring_worker_runs_tidy_with_zero_kept_workers() {
    let tidies = Arc::new(AtomicUsize::new(0));
    let (tidy_tx, tidy_rx) = mpsc::channel();
    let hook: Arc<dyn Fn() + Send + Sync> = {
        let tidies = Arc::clone(&tidies);
        Arc::new(move || {
            tidies.fetch_add(1, Ordering::SeqCst);
            tidy_tx.send(()).ok();
        })
    };

    // tidy_idle is 10s >> 40ms linger, so tidy runs solely because the worker is retiring after work.
    let pool = test_pool(
        0,
        Duration::from_millis(40),
        Duration::from_secs(10),
        Duration::from_secs(180),
        Some(hook),
    );

    let (done_tx, done_rx) = mpsc::channel();
    pool.run("solo".into(), Box::new(move || {
        done_tx.send(()).unwrap();
    }))
    .unwrap();
    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    tidy_rx.recv_timeout(Duration::from_secs(2)).expect("retiring worker should run tidy");
    assert!(wait_until(Duration::from_secs(2), || pool.threads() == 0));
    assert_eq!(tidies.load(Ordering::SeqCst), 1);
}

#[test]
fn scale_up_under_load_and_scale_down_to_configured_floor() {
    let pool = test_pool(2, Duration::from_millis(40), super::super::IDLE, super::super::IDLE_MIN_GAP, None);

    let start = Arc::new(Barrier::new(5));
    let release = Arc::new(Barrier::new(5));
    for i in 0..4 {
        let s = Arc::clone(&start);
        let r = Arc::clone(&release);
        pool.run(format!("load-{i}").into(), Box::new(move || {
            s.wait();
            r.wait();
        }))
        .unwrap();
    }
    start.wait();
    assert_eq!(pool.threads(), 4);
    release.wait();

    assert!(
        wait_until(Duration::from_secs(2), || pool.threads() == 2),
        "expected pool to scale down to floor 2, got {}",
        pool.threads(),
    );
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(pool.threads(), 2);

    // Clean up test threads.
    pool.set_keep(0);
    assert!(wait_until(Duration::from_secs(2), || pool.threads() == 0));
}

#[test]
fn linger_counts_from_last_task_not_last_wake() {
    let pool = test_pool(0, Duration::from_millis(120), super::super::IDLE, super::super::IDLE_MIN_GAP, None);

    let (done_tx, done_rx) = mpsc::channel();
    pool.run("once".into(), Box::new(move || {
        done_tx.send(()).unwrap();
    }))
    .unwrap();
    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    // Repeatedly wake the idle worker faster than `linger` (both raw notify and keep toggles).
    // If wakes restarted the linger timer, the worker would never retire during this loop.
    let deadline = crate::time::now() + Duration::from_secs(2);
    let mut step = 0usize;
    while pool.threads() > 0 {
        assert!(
            crate::time::now() < deadline,
            "worker never retired despite elapsed linger; wakes must not restart linger",
        );
        if step.is_multiple_of(2) {
            pool.wake_all();
        } else {
            pool.set_keep(1);
            pool.set_keep(0);
        }
        step += 1;
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(pool.threads(), 0);
}

#[test]
fn retiring_worker_skips_tidy_if_already_tidied_and_tidies_before_min_gap_after_new_work() {
    let tidies = Arc::new(AtomicUsize::new(0));
    let (tidy_tx, tidy_rx) = mpsc::channel();
    let hook: Arc<dyn Fn() + Send + Sync> = {
        let tidies = Arc::clone(&tidies);
        Arc::new(move || {
            tidies.fetch_add(1, Ordering::SeqCst);
            tidy_tx.send(()).ok();
        })
    };

    let pool = test_pool(
        1,
        Duration::from_millis(60),
        Duration::from_millis(20),
        Duration::from_secs(60),
        Some(hook),
    );

    // Part A: run work, let idle tidy fire while kept, then lower keep to 0 after linger.
    // Because no work ran after the idle tidy, retiring must NOT run tidy a second time.
    let (done_tx, done_rx) = mpsc::channel();
    pool.run("job-a".into(), Box::new(move || {
        done_tx.send(()).unwrap();
    }))
    .unwrap();
    done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    tidy_rx.recv_timeout(Duration::from_secs(2)).expect("idle tidy should run while kept");
    assert_eq!(tidies.load(Ordering::SeqCst), 1);

    std::thread::sleep(Duration::from_millis(80));
    pool.set_keep(0);
    assert!(wait_until(Duration::from_secs(2), || pool.threads() == 0));
    assert_eq!(tidies.load(Ordering::SeqCst), 1);

    // Part B: run job 1 -> idle tidy runs -> run job 2 (now suppressed by 60s min_gap) ->
    // lower keep to 0 -> retiring worker MUST tidy on exit even though min_gap has not elapsed.
    pool.set_keep(1);
    let (tx1, rx1) = mpsc::channel();
    pool.run("job-b1".into(), Box::new(move || {
        tx1.send(()).unwrap();
    }))
    .unwrap();
    rx1.recv_timeout(Duration::from_secs(2)).unwrap();
    tidy_rx.recv_timeout(Duration::from_secs(2)).expect("idle tidy after job-b1");
    assert_eq!(tidies.load(Ordering::SeqCst), 2);

    let (tx2, rx2) = mpsc::channel();
    pool.run("job-b2".into(), Box::new(move || {
        tx2.send(()).unwrap();
    }))
    .unwrap();
    rx2.recv_timeout(Duration::from_secs(2)).unwrap();

    pool.set_keep(0);
    tidy_rx.recv_timeout(Duration::from_secs(2)).expect("retiring worker must tidy despite min_gap");
    assert!(wait_until(Duration::from_secs(2), || pool.threads() == 0));
    assert_eq!(tidies.load(Ordering::SeqCst), 3);
}

#[test]
fn tidy_state_machine_transitions() {
    use super::super::Tidy;

    let t0 = crate::time::now();
    let mut tidy = Tidy::new();

    // Fresh worker: no timer, no exit tidy.
    assert_eq!(tidy.wait(t0, true), None);
    assert!(!tidy.take_due(t0, true));
    assert!(!tidy.take_on_exit(true));

    // After work: without a hook no timer arms and no exit tidy runs; with a hook timer arms.
    let idle = Duration::from_secs(10);
    let min_gap = Duration::from_secs(180);
    tidy = tidy.on_work_with(t0, idle, min_gap);
    assert_eq!(tidy.wait(t0, false), None);
    assert!(!tidy.take_on_exit(false));
    assert_eq!(tidy.wait(t0, true), Some(idle));
    assert!(!tidy.take_due(t0 + Duration::from_secs(9), true));

    // At due time: take_due fires once and returns to Idle.
    let t1 = t0 + idle;
    assert!(tidy.take_due(t1, true));
    assert_eq!(tidy.wait(t1, true), None);
    assert!(!tidy.take_on_exit(true));

    // Second work respects min_gap for scheduled tidy, yet take_on_exit still fires immediately.
    let t2 = t1 + Duration::from_secs(5);
    tidy = tidy.on_work_with(t2, idle, min_gap);
    assert_eq!(tidy.wait(t2, true), Some(min_gap - Duration::from_secs(5)));
    assert!(!tidy.take_due(t2 + idle, true));
    assert!(tidy.take_on_exit(true));
    assert!(!tidy.take_on_exit(true));
}

#[test]
fn spawn_after_uses_single_lazy_timer_thread_without_parking_workers() {
    let pool = test_pool(
        0,
        Duration::from_millis(50),
        super::super::IDLE,
        super::super::IDLE_MIN_GAP,
        None,
    );

    // Zero-delay skips the timer thread entirely.
    let (z_tx, z_rx) = mpsc::channel();
    pool.run_after("zero".into(), Duration::ZERO, Box::new(move || {
        z_tx.send(()).unwrap();
    }))
    .unwrap();
    z_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(!pool.timer_running());
    assert!(wait_until(Duration::from_secs(2), || pool.threads() == 0));

    // Queue 16 pending delayed jobs: no pool worker thread should be started while waiting.
    let fired = Arc::new(AtomicUsize::new(0));
    for i in 0..16 {
        let fired = Arc::clone(&fired);
        pool.run_after(format!("later-{i}").into(), Duration::from_millis(120), Box::new(move || {
            fired.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap();
    }
    assert!(pool.timer_running());
    assert_eq!(pool.pending_timers(), 16);
    assert_eq!(
        pool.threads(),
        0,
        "pending timers must not park pool worker threads",
    );

    assert!(
        wait_until(Duration::from_secs(3), || fired.load(Ordering::SeqCst) == 16),
        "expected all 16 delayed jobs to fire, got {}",
        fired.load(Ordering::SeqCst),
    );
    assert!(
        wait_until(Duration::from_secs(2), || !pool.timer_running() && pool.threads() == 0),
        "expected both timer thread and zero-keep workers to retire after linger",
    );
    assert_eq!(pool.lock_timer().pending.capacity(), 0);
}

#[test]
fn spawn_after_wakes_early_when_sooner_timer_inserted() {
    let pool = test_pool(
        0,
        Duration::from_millis(40),
        super::super::IDLE,
        super::super::IDLE_MIN_GAP,
        None,
    );

    let (tx, rx) = mpsc::channel();
    let tx_late = tx.clone();
    let started = crate::time::now();
    pool.run_after("late".into(), Duration::from_millis(600), Box::new(move || {
        tx_late.send(("late", started.elapsed())).unwrap();
    }))
    .unwrap();

    // Give the timer thread a moment to enter wait_timeout on the 600ms entry.
    std::thread::sleep(Duration::from_millis(20));

    let early_start = crate::time::now();
    pool.run_after("early".into(), Duration::from_millis(30), Box::new(move || {
        tx.send(("early", early_start.elapsed())).unwrap();
    }))
    .unwrap();

    let (first, first_elapsed) = rx
        .recv_timeout(Duration::from_millis(400))
        .expect("early timer must wake timer thread before 600ms");
    assert_eq!(first, "early");
    assert!(
        first_elapsed < Duration::from_millis(350),
        "expected early timer to fire promptly, took {first_elapsed:?}",
    );

    let (second, _) = rx.recv_timeout(Duration::from_secs(2)).expect("late timer should still fire");
    assert_eq!(second, "late");
    assert!(wait_until(Duration::from_secs(2), || !pool.timer_running() && pool.threads() == 0));
}

#[test]
fn spawn_after_overflowing_delay_returns_invalid_input() {
    let pool = test_pool(
        0,
        Duration::from_millis(40),
        super::super::IDLE,
        super::super::IDLE_MIN_GAP,
        None,
    );
    let err = pool
        .run_after("overflow".into(), Duration::MAX, Box::new(|| {}))
        .expect_err("Duration::MAX should overflow Instant and return InvalidInput");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(!pool.timer_running());
    assert_eq!(pool.pending_timers(), 0);
    assert_eq!(pool.threads(), 0);
}

#[test]
fn delayed_job_orders_by_due_then_fifo_seq() {
    let t0 = crate::time::now();
    let t1 = t0 + Duration::from_millis(10);
    let mut heap = BinaryHeap::new();
    for (due, seq, label) in [
        (t1, 0, "t1-0"),
        (t0, 2, "t0-2"),
        (t0, 0, "t0-0"),
        (t1, 1, "t1-1"),
        (t0, 1, "t0-1"),
    ] {
        heap.push(DelayedJob {
            due,
            seq,
            job: (TaskName::from(label), Box::new(|| {})),
        });
    }
    let popped: Vec<String> = std::iter::from_fn(|| heap.pop().map(|d| d.job.0.as_str().to_owned())).collect();
    assert_eq!(popped, vec!["t0-0", "t0-1", "t0-2", "t1-0", "t1-1"]);
}

#[test]
fn worker_guard_decrements_threads_when_tidy_panics() {
    let panicked = Arc::new(AtomicUsize::new(0));
    let hook: Arc<dyn Fn() + Send + Sync> = {
        let panicked = Arc::clone(&panicked);
        Arc::new(move || {
            if panicked.fetch_add(1, Ordering::SeqCst) == 0 {
                panic!("simulated tidy panic");
            }
        })
    };
    let pool = test_pool(
        1,
        Duration::from_millis(80),
        Duration::from_millis(15),
        Duration::from_secs(60),
        Some(hook),
    );
    let (tx, rx) = mpsc::channel();
    pool.run("before-tidy-panic".into(), Box::new(move || tx.send(()).unwrap()))
        .unwrap();
    rx.recv_timeout(Duration::from_secs(2)).unwrap();

    // After the kept worker's periodic tidy panics, WorkerGuard decrements `threads` back to 0.
    assert!(
        wait_until(Duration::from_secs(2), || panicked.load(Ordering::SeqCst) == 1 && pool.threads() == 0),
        "expected WorkerGuard to reset thread count after tidy panic, got {}",
        pool.threads(),
    );

    // Subsequent work still spawns a healthy worker cleanly.
    pool.set_keep(0);
    let (tx2, rx2) = mpsc::channel();
    pool.run("after-tidy-panic".into(), Box::new(move || tx2.send(7usize).unwrap()))
        .unwrap();
    assert_eq!(rx2.recv_timeout(Duration::from_secs(2)).unwrap(), 7);
    assert!(wait_until(Duration::from_secs(2), || pool.threads() == 0));
}

#[test]
fn timer_action_state_machine_transitions() {
    let t0 = crate::time::now();
    let linger = Some(t0 + Duration::from_secs(10));

    // No pending timers: wait until linger, then stop.
    assert_eq!(next_timer_action(None, t0, linger), TimerAction::Wait(Duration::from_secs(10)));
    assert_eq!(next_timer_action(None, t0 + Duration::from_secs(10), linger), TimerAction::Stop);
    // Overflowed linger deadline waits `LINGER` rather than stopping early or panicking.
    assert_eq!(next_timer_action(None, t0, None), TimerAction::Wait(LINGER));

    // Pending timer in the future overrides linger even if linger already elapsed.
    let at_linger = t0 + Duration::from_secs(10);
    let due = at_linger + Duration::from_secs(5);
    assert_eq!(
        next_timer_action(Some(due), at_linger, linger),
        TimerAction::Wait(Duration::from_secs(5)),
    );

    // Due or overdue pending timer dispatches immediately.
    assert_eq!(next_timer_action(Some(due), due, linger), TimerAction::Dispatch);
    assert_eq!(
        next_timer_action(Some(due), due + Duration::from_millis(1), linger),
        TimerAction::Dispatch,
    );
}

#[test]
fn worker_action_state_machine_two_tier_transitions() {
    let t0 = crate::time::now();
    let linger = Duration::from_secs(10);
    let hibernate = Duration::from_secs(60);

    // Overflow workers (> keep) retire after `linger` under both Default and Explicit policies.
    let overflow_default = worker_exit_due(3, KeepPolicy::Default { keep: 2 }, t0, linger, Some(hibernate));
    let overflow_explicit = worker_exit_due(3, KeepPolicy::Explicit { keep: 2 }, t0, linger, Some(hibernate));
    assert_eq!(overflow_default, Some(t0 + linger));
    assert_eq!(overflow_explicit, Some(t0 + linger));

    // Baseline workers (<= keep) hibernate after `keep_idle_exit` under Default, never under Explicit.
    let kept_default = worker_exit_due(2, KeepPolicy::Default { keep: 2 }, t0, linger, Some(hibernate));
    let kept_explicit = worker_exit_due(2, KeepPolicy::Explicit { keep: 2 }, t0, linger, Some(hibernate));
    assert_eq!(kept_default, Some(t0 + hibernate));
    assert_eq!(kept_explicit, None);

    // Default baseline worker waits past `linger` and exits at `keep_idle_exit`.
    assert_eq!(
        next_worker_action(kept_default, None, t0 + linger),
        WorkerAction::Wait(Some(hibernate - linger)),
    );
    assert_eq!(
        next_worker_action(kept_default, None, t0 + hibernate),
        WorkerAction::Exit,
    );

    // Explicit baseline worker with no tidy waits untimed forever.
    assert_eq!(next_worker_action(kept_explicit, None, t0 + hibernate), WorkerAction::Wait(None));

    // Periodic tidy runs before deep-idle hibernation; Exit wins when both are due simultaneously.
    let tidy_due = Some(t0 + Duration::from_secs(15));
    assert_eq!(
        next_worker_action(kept_default, tidy_due, t0 + Duration::from_secs(5)),
        WorkerAction::Wait(Some(Duration::from_secs(10))),
    );
    assert_eq!(
        next_worker_action(kept_default, tidy_due, t0 + Duration::from_secs(15)),
        WorkerAction::Tidy,
    );
    assert_eq!(
        next_worker_action(kept_default, Some(t0 + hibernate), t0 + hibernate),
        WorkerAction::Exit,
    );
}

#[test]
fn default_policy_burst_reuse_deep_idle_hibernate_and_respawn() {
    let tidies = Arc::new(AtomicUsize::new(0));
    let hook: Arc<dyn Fn() + Send + Sync> = {
        let tidies = Arc::clone(&tidies);
        Arc::new(move || {
            tidies.fetch_add(1, Ordering::SeqCst);
        })
    };

    // tidy_idle is 10s (far beyond linger and keep_idle_exit), so tidy fires solely on worker exit.
    let pool = test_pool_with_hibernate(
        2,
        Duration::from_millis(50),
        Duration::from_millis(500),
        Duration::from_secs(10),
        Duration::from_secs(180),
        Some(hook),
    );

    // Burst of 4 concurrent tasks scales up to 4 workers.
    let start = Arc::new(Barrier::new(5));
    let release = Arc::new(Barrier::new(5));
    for i in 0..4 {
        let s = Arc::clone(&start);
        let r = Arc::clone(&release);
        pool.run(format!("burst-{i}").into(), Box::new(move || {
            s.wait();
            r.wait();
        }))
        .unwrap();
    }
    start.wait();
    assert_eq!(pool.threads(), 4);
    release.wait();

    // After `linger` (50ms), the 2 overflow workers retire (running tidy) while the 2 default-kept
    // workers stay warm.
    assert!(
        wait_until(Duration::from_secs(5), || pool.threads() == 2 && tidies.load(Ordering::SeqCst) == 2),
        "expected overflow workers to retire down to 2, got threads={} tidies={}",
        pool.threads(),
        tidies.load(Ordering::SeqCst),
    );

    // Still past another `linger` (with >350ms headroom before 500ms `keep_idle_exit`), kept
    // workers stay warm and reuse an existing thread for a follow-up task without spawning one.
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(pool.threads(), 2);
    let (tx, rx) = mpsc::channel();
    pool.run("reuse-warm".into(), Box::new(move || {
        tx.send(11usize).unwrap();
    }))
    .unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 11);
    assert!(pool.threads() <= 2);

    // After `keep_idle_exit` (500ms) with zero tasks, all kept workers hibernate down to 0 and run
    // their `on_idle` tidy hook before exiting.
    assert!(
        wait_until(Duration::from_secs(5), || pool.threads() == 0 && tidies.load(Ordering::SeqCst) == 4),
        "expected kept workers to hibernate to 0 with exit tidies, got threads={} tidies={}",
        pool.threads(),
        tidies.load(Ordering::SeqCst),
    );

    // Next `spawn` lazily respawns a fresh worker, runs the job, and hibernates cleanly back to 0.
    let (tx2, rx2) = mpsc::channel();
    pool.run("after-hibernate".into(), Box::new(move || {
        tx2.send(99usize).unwrap();
    }))
    .unwrap();
    assert_eq!(rx2.recv_timeout(Duration::from_secs(5)).unwrap(), 99);
    assert!(
        wait_until(Duration::from_secs(5), || pool.threads() == 0 && tidies.load(Ordering::SeqCst) == 5),
        "expected respawned worker to hibernate back to 0, got threads={} tidies={}",
        pool.threads(),
        tidies.load(Ordering::SeqCst),
    );
}

#[test]
fn explicit_set_keep_disables_default_hibernation() {
    let pool = test_pool_with_hibernate(
        2,
        Duration::from_millis(30),
        Duration::from_millis(120),
        Duration::from_secs(10),
        Duration::from_secs(180),
        None,
    );

    // Explicitly configuring a floor switches from Default to Explicit permanent retention.
    pool.set_keep(1);

    let start = Arc::new(Barrier::new(3));
    let release = Arc::new(Barrier::new(3));
    for i in 0..2 {
        let s = Arc::clone(&start);
        let r = Arc::clone(&release);
        pool.run(format!("explicit-{i}").into(), Box::new(move || {
            s.wait();
            r.wait();
        }))
        .unwrap();
    }
    start.wait();
    assert_eq!(pool.threads(), 2);
    release.wait();

    assert!(wait_until(Duration::from_secs(5), || pool.threads() == 1));

    // Stays pinned at 1 well past `keep_idle_exit` (120ms) because the floor was explicitly set.
    std::thread::sleep(Duration::from_millis(240));
    assert_eq!(pool.threads(), 1);

    pool.set_keep(0);
    assert!(wait_until(Duration::from_secs(5), || pool.threads() == 0));
}

#[test]
fn explicit_set_keep_matching_default_count_disables_hibernation() {
    let pool = test_pool_with_hibernate(
        DEFAULT_KEEP,
        Duration::from_millis(40),
        Duration::from_millis(140),
        Duration::from_secs(10),
        Duration::from_secs(180),
        None,
    );

    // Warm DEFAULT_KEEP workers so they are parked on the default hibernation timer.
    let start = Arc::new(Barrier::new(DEFAULT_KEEP + 1));
    let release = Arc::new(Barrier::new(DEFAULT_KEEP + 1));
    for i in 0..DEFAULT_KEEP {
        let s = Arc::clone(&start);
        let r = Arc::clone(&release);
        pool.run(format!("default-floor-{i}").into(), Box::new(move || {
            s.wait();
            r.wait();
        }))
        .unwrap();
    }
    start.wait();
    assert_eq!(pool.threads(), DEFAULT_KEEP);
    release.wait();

    // Explicitly setting the same numeric count (DEFAULT_KEEP) must still switch Default ->
    // Explicit and wake parked workers off their hibernation timer.
    pool.set_keep(DEFAULT_KEEP);
    assert_eq!(pool.keep(), DEFAULT_KEEP);

    std::thread::sleep(Duration::from_millis(260));
    assert_eq!(
        pool.threads(),
        DEFAULT_KEEP,
        "explicit set_keep(DEFAULT_KEEP) must disable 60s default hibernation",
    );

    pool.set_keep(0);
    assert!(wait_until(Duration::from_secs(5), || pool.threads() == 0));
}

#[test]
fn hibernation_ignores_spurious_wakes_and_never_strands_tasks() {
    // Part A: spurious wakes must not reset the deep-idle hibernation clock.
    let pool = test_pool_with_hibernate(
        1,
        Duration::from_millis(30),
        Duration::from_millis(120),
        Duration::from_secs(10),
        Duration::from_secs(180),
        None,
    );
    let (tx, rx) = mpsc::channel();
    pool.run("wake-check".into(), Box::new(move || {
        tx.send(()).unwrap();
    }))
    .unwrap();
    rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let deadline = crate::time::now() + Duration::from_secs(5);
    while pool.threads() > 0 {
        assert!(
            crate::time::now() < deadline,
            "kept worker never hibernated; spurious wakes must not reset keep_idle_exit",
        );
        pool.wake_all();
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(pool.threads(), 0);

    // Part B: submitting tasks right on top of the hibernation boundary must never strand a task
    // with zero workers.
    let race_pool = test_pool_with_hibernate(
        1,
        Duration::from_millis(10),
        Duration::from_millis(20),
        Duration::from_secs(10),
        Duration::from_secs(180),
        None,
    );
    let completed = Arc::new(AtomicUsize::new(0));
    let rounds = 25usize;
    let per_round = 2usize;
    for round in 0..rounds {
        for j in 0..per_round {
            let done = Arc::clone(&completed);
            race_pool
                .run(format!("race-{round}-{j}").into(), Box::new(move || {
                    done.fetch_add(1, Ordering::SeqCst);
                }))
                .unwrap();
        }
        // Sleep right around the 20ms hibernation deadline to exercise exit-vs-enqueue races.
        std::thread::sleep(Duration::from_millis(16 + (round % 9) as u64));
    }
    let expected = rounds * per_round;
    assert!(
        wait_until(Duration::from_secs(5), || completed.load(Ordering::SeqCst) == expected),
        "stranded task detected: completed {}/{expected}",
        completed.load(Ordering::SeqCst),
    );
    assert!(
        wait_until(Duration::from_secs(5), || race_pool.threads() == 0),
        "expected race pool to hibernate cleanly to 0, got {}",
        race_pool.threads(),
    );
}

#[test]
fn spawn_accepts_non_static_str_and_long_names() {
    let short_local = format!("local-{}", 7);
    let long_local = "x".repeat(64);
    let (tx, rx) = mpsc::channel();
    let tx2 = tx.clone();
    crate::task::spawn(short_local.as_str(), move || { tx.send(1u8).ok(); }).expect("short &str");
    crate::task::spawn(long_local.as_str(), move || { tx2.send(2u8).ok(); }).expect("long &str");
    drop(short_local);
    drop(long_local);
    let mut got = vec![
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
    ];
    got.sort_unstable();
    assert_eq!(got, vec![1, 2]);
}
