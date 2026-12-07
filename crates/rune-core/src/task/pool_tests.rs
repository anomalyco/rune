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
    test_pool_with_cap(keep, WorkerCap::Default, linger, tidy_idle, tidy_min_gap, tidy)
}

fn test_pool_with_cap(
    keep: usize,
    max_workers: WorkerCap,
    linger: Duration,
    tidy_idle: Duration,
    tidy_min_gap: Duration,
    tidy: Option<Arc<dyn Fn() + Send + Sync>>,
) -> PoolHandle {
    PoolHandle::Owned(Arc::new(Pool::new(
        keep,
        max_workers,
        linger,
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
        pool.run(format!("burst-1-{i}"), Box::new(move || {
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
        pool.run(format!("work-{i}"), Box::new(move || {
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
        pool.run(format!("load-{i}"), Box::new(move || {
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
fn burst_of_64_jobs_respects_worker_cap_and_completes_all() {
    let default_cap = default_max_workers();
    assert!((MIN_MAX_WORKERS..=MAX_MAX_WORKERS).contains(&default_cap));

    let cap = 6;
    let pool = test_pool_with_cap(
        0,
        WorkerCap::Fixed(cap),
        Duration::from_millis(40),
        super::super::IDLE,
        super::super::IDLE_MIN_GAP,
        None,
    );

    let active = Arc::new(AtomicUsize::new(0));
    let peak_active = Arc::new(AtomicUsize::new(0));
    let peak_threads = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));

    for i in 0..64 {
        let active = Arc::clone(&active);
        let peak_active = Arc::clone(&peak_active);
        let peak_threads_job = Arc::clone(&peak_threads);
        let done = Arc::clone(&done);
        let pool_ref = pool.clone();
        pool.run(format!("burst-{i}"), Box::new(move || {
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak_active.fetch_max(cur, Ordering::SeqCst);
            peak_threads_job.fetch_max(pool_ref.threads(), Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(8));
            active.fetch_sub(1, Ordering::SeqCst);
            done.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap();
        peak_threads.fetch_max(pool.threads(), Ordering::SeqCst);
    }

    assert!(
        wait_until(Duration::from_secs(5), || done.load(Ordering::SeqCst) == 64),
        "expected all 64 queued jobs to complete, got {}",
        done.load(Ordering::SeqCst),
    );
    assert!(
        peak_threads.load(Ordering::SeqCst) <= cap,
        "pool exceeded cap {cap}: peak threads = {}",
        peak_threads.load(Ordering::SeqCst),
    );
    assert!(
        peak_active.load(Ordering::SeqCst) <= cap,
        "concurrent active jobs exceeded cap {cap}: peak active = {}",
        peak_active.load(Ordering::SeqCst),
    );
    assert!(
        wait_until(Duration::from_secs(2), || pool.threads() == 0),
        "expected zero-keep pool to drain after burst, got {}",
        pool.threads(),
    );
}

#[test]
fn burst_of_64_jobs_respects_default_max_workers() {
    let cap = default_max_workers();
    let pool = test_pool(
        0,
        Duration::from_millis(40),
        super::super::IDLE,
        super::super::IDLE_MIN_GAP,
        None,
    );

    let peak_threads = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicUsize::new(0));
    for i in 0..64 {
        let peak_threads_job = Arc::clone(&peak_threads);
        let done = Arc::clone(&done);
        let pool_ref = pool.clone();
        pool.run(format!("default-burst-{i}"), Box::new(move || {
            peak_threads_job.fetch_max(pool_ref.threads(), Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(10));
            done.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap();
        peak_threads.fetch_max(pool.threads(), Ordering::SeqCst);
    }

    assert!(wait_until(Duration::from_secs(5), || done.load(Ordering::SeqCst) == 64));
    assert!(
        peak_threads.load(Ordering::SeqCst) <= cap,
        "default pool exceeded cap {cap}: peak threads = {}",
        peak_threads.load(Ordering::SeqCst),
    );
    assert!(wait_until(Duration::from_secs(2), || pool.threads() == 0));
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
        pool.run_after(format!("later-{i}"), Duration::from_millis(120), Box::new(move || {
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
fn timer_action_state_machine_transitions() {
    let t0 = crate::time::now();
    let linger = t0 + Duration::from_secs(10);

    // No pending timers: wait until linger, then stop.
    assert_eq!(next_timer_action(None, t0, linger), TimerAction::Wait(Duration::from_secs(10)));
    assert_eq!(next_timer_action(None, linger, linger), TimerAction::Stop);

    // Pending timer in the future overrides linger even if linger already elapsed.
    let due = linger + Duration::from_secs(5);
    assert_eq!(next_timer_action(Some(due), linger, linger), TimerAction::Wait(Duration::from_secs(5)));

    // Due or overdue pending timer dispatches immediately.
    assert_eq!(next_timer_action(Some(due), due, linger), TimerAction::Dispatch);
    assert_eq!(
        next_timer_action(Some(due), due + Duration::from_millis(1), linger),
        TimerAction::Dispatch,
    );
}
