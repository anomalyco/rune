use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError, mpsc};
use std::time::Duration;

use super::super::{KEEP_IDLE_EXIT, KeepPolicy, Pool, PoolHandle, TaskName, TidyHook};
use super::{
    TimerGuard, TimerGuardState, TimerState, TimerThread, push_delayed, spawn_timer_thread_with,
};

const TEST_TIMEOUT: Duration = Duration::from_secs(3);

fn test_pool(linger: Duration) -> PoolHandle {
    PoolHandle::Owned(Arc::new(Pool::new(
        KeepPolicy::Explicit { keep: 0 },
        linger,
        Some(KEEP_IDLE_EXIT),
        crate::task::IDLE,
        crate::task::IDLE_MIN_GAP,
        TidyHook::Custom(None),
    )))
}

fn try_lock_timer(pool: &PoolHandle) -> Option<MutexGuard<'_, TimerState>> {
    match pool.timer.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = crate::time::now() + timeout;
    while !pred() {
        if crate::time::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

struct TestLatch {
    open: Mutex<bool>,
    cond: Condvar,
}

struct LatchGuard(Arc<TestLatch>);

impl Drop for LatchGuard {
    fn drop(&mut self) {
        self.0.open();
    }
}

impl TestLatch {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            open: Mutex::new(false),
            cond: Condvar::new(),
        })
    }

    fn guard(self: &Arc<Self>) -> LatchGuard {
        LatchGuard(Arc::clone(self))
    }

    fn open(&self) {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        *open = true;
        drop(open);
        self.cond.notify_all();
    }

    fn wait(&self, label: &str) {
        let deadline = crate::time::now() + TEST_TIMEOUT;
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        while !*open {
            let now = crate::time::now();
            if now >= deadline {
                panic!("{label}: timed out after {TEST_TIMEOUT:?}");
            }
            let rem = deadline.saturating_duration_since(now);
            open = self
                .cond
                .wait_timeout(open, rem)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

struct GateState {
    arrived: usize,
    aborted: bool,
}

struct TestGate {
    total: usize,
    state: Mutex<GateState>,
    cond: Condvar,
}

struct GateGuard(Arc<TestGate>);

impl Drop for GateGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl TestGate {
    fn new(total: usize) -> Arc<Self> {
        Arc::new(Self {
            total,
            state: Mutex::new(GateState {
                arrived: 0,
                aborted: false,
            }),
            cond: Condvar::new(),
        })
    }

    fn guard(self: &Arc<Self>) -> GateGuard {
        GateGuard(Arc::clone(self))
    }

    fn abort(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.aborted = true;
        drop(s);
        self.cond.notify_all();
    }

    fn wait(&self, label: &str) {
        let deadline = crate::time::now() + TEST_TIMEOUT;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.arrived += 1;
        if s.arrived >= self.total {
            drop(s);
            self.cond.notify_all();
            return;
        }
        while s.arrived < self.total && !s.aborted {
            let now = crate::time::now();
            if now >= deadline {
                s.aborted = true;
                drop(s);
                self.cond.notify_all();
                panic!("{label}: timed out after {TEST_TIMEOUT:?}");
            }
            let rem = deadline.saturating_duration_since(now);
            s = self
                .cond
                .wait_timeout(s, rem)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

struct TimedHandle<T> {
    handle: Option<std::thread::JoinHandle<()>>,
    done: mpsc::Receiver<std::thread::Result<T>>,
}

fn spawn_timed<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> TimedHandle<T> {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        tx.send(catch_unwind(AssertUnwindSafe(f))).ok();
    });
    TimedHandle {
        handle: Some(handle),
        done: rx,
    }
}

impl<T> TimedHandle<T> {
    fn join(mut self, label: &str) -> T {
        let outcome = self
            .done
            .recv_timeout(TEST_TIMEOUT)
            .unwrap_or_else(|_| panic!("{label}: thread did not finish within {TEST_TIMEOUT:?}"));
        if let Some(handle) = self.handle.take() {
            handle.join().expect("timed helper catches panics internally");
        }
        match outcome {
            Ok(val) => val,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

struct DropProbe {
    pool: PoolHandle,
    unlocked: Arc<AtomicBool>,
    observed_state: Arc<Mutex<Option<TimerThread>>>,
}

impl Drop for DropProbe {
    fn drop(&mut self) {
        if let Some(t) = try_lock_timer(&self.pool) {
            self.unlocked.store(true, Ordering::SeqCst);
            *self
                .observed_state
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(t.thread);
        }
    }
}

#[test]
fn cold_run_after_spawns_unlocked_and_respawns_after_linger() {
    let pool = test_pool(Duration::from_millis(15));

    for round in 0..2u8 {
        let (tx, rx) = mpsc::channel();
        let saw_unlocked = Arc::new(AtomicBool::new(false));
        let saw_spawning = Arc::new(AtomicBool::new(false));
        let check_pool = pool.clone();
        let check_unlocked = Arc::clone(&saw_unlocked);
        let check_spawning = Arc::clone(&saw_spawning);

        pool.run_after_with(
            format!("cold-{round}").into(),
            Duration::from_millis(5),
            Box::new(move || {
                tx.send(round).ok();
            }),
            move |handle, allow_replace| {
                assert!(allow_replace);
                if let Some(t) = try_lock_timer(&check_pool) {
                    check_unlocked.store(true, Ordering::SeqCst);
                    check_spawning.store(t.thread == TimerThread::Spawning, Ordering::SeqCst);
                }
                spawn_timer_thread_with(handle, allow_replace)
            },
        )
        .expect("cold run_after should succeed");

        assert!(saw_unlocked.load(Ordering::SeqCst));
        assert!(saw_spawning.load(Ordering::SeqCst));
        assert!(pool.timer_running());
        assert_eq!(rx.recv_timeout(TEST_TIMEOUT).unwrap(), round);
        assert!(
            wait_until(TEST_TIMEOUT, || {
                pool.lock_timer().thread == TimerThread::Stopped && pool.threads() == 0
            }),
            "timer thread and pool workers should retire after linger on round {round}",
        );
        assert_eq!(pool.lock_timer().pending.capacity(), 0);
    }
}

#[test]
fn concurrent_burst_during_spawning_enqueues_unlocked_and_spawns_once() {
    const BURST: usize = 16;
    let pool = test_pool(Duration::from_millis(15));
    let spawn_entered = TestLatch::new();
    let spawn_release = TestLatch::new();
    let _entered_guard = spawn_entered.guard();
    let _release_guard = spawn_release.guard();
    let spawn_count = Arc::new(AtomicUsize::new(0));
    let fired = Arc::new(AtomicUsize::new(0));

    let first = {
        let pool = pool.clone();
        let entered = Arc::clone(&spawn_entered);
        let release = Arc::clone(&spawn_release);
        let spawn_count = Arc::clone(&spawn_count);
        let fired = Arc::clone(&fired);
        spawn_timed(move || {
            // Give the first caller a later deadline than every burst caller so committing
            // `Running` must wake the worker even when this job is not the earliest in the heap.
            pool.run_after_with(
                "first-late".into(),
                Duration::from_millis(25),
                Box::new(move || {
                    fired.fetch_add(1, Ordering::SeqCst);
                }),
                move |handle, allow_replace| {
                    spawn_count.fetch_add(1, Ordering::SeqCst);
                    entered.open();
                    release.wait("release initial timer spawn");
                    spawn_timer_thread_with(handle, allow_replace)
                },
            )
        })
    };

    spawn_entered.wait("initial spawn entered");

    let gate = TestGate::new(BURST + 1);
    let _gate_guard = gate.guard();
    let waiters: Vec<_> = (0..BURST)
        .map(|i| {
            let pool = pool.clone();
            let gate = Arc::clone(&gate);
            let spawn_count = Arc::clone(&spawn_count);
            let fired = Arc::clone(&fired);
            spawn_timed(move || {
                gate.wait("burst start gate");
                pool.run_after_with(
                    format!("burst-{i}").into(),
                    Duration::from_millis(u64::try_from(i % 5 + 1).unwrap()),
                    Box::new(move || {
                        fired.fetch_add(1, Ordering::SeqCst);
                    }),
                    move |_, _| {
                        spawn_count.fetch_add(1, Ordering::SeqCst);
                        Err(io::Error::other("unexpected concurrent timer spawn"))
                    },
                )
            })
        })
        .collect();

    gate.wait("main opens burst gate");
    for (i, waiter) in waiters.into_iter().enumerate() {
        waiter
            .join(&format!("burst caller {i}"))
            .expect("concurrent caller during Spawning should enqueue without spawning");
    }

    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
    assert_eq!(pool.pending_timers(), BURST);
    assert_eq!(pool.lock_timer().thread, TimerThread::Spawning);

    spawn_release.open();
    first
        .join("initial caller")
        .expect("initial caller should commit after spawn release");

    assert!(
        wait_until(TEST_TIMEOUT, || fired.load(Ordering::SeqCst) == BURST + 1),
        "expected all {} delayed jobs to fire, got {}",
        BURST + 1,
        fired.load(Ordering::SeqCst),
    );
    assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
    assert!(wait_until(TEST_TIMEOUT, || {
        pool.lock_timer().thread == TimerThread::Stopped && pool.threads() == 0
    }));
}

#[test]
fn timer_worker_stays_parked_while_spawning_even_past_linger() {
    let pool = test_pool(Duration::from_millis(5));
    let worker_started = TestLatch::new();
    let (worker_tx, worker_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let check_pool = pool.clone();

    pool.run_after_with(
        "after-park".into(),
        Duration::from_millis(5),
        Box::new(move || {
            done_tx.send(()).ok();
        }),
        move |handle, allow_replace| {
            let started = Arc::clone(&worker_started);
            let worker = spawn_timed(move || {
                let _started_guard = started.guard();
                handle.timer_worker_with_startup(allow_replace, move || started.open());
            });
            worker_started.wait("timer worker entered startup");
            // Wait well past the 5 ms linger while `t.thread` stays `Spawning`.
            std::thread::sleep(Duration::from_millis(25));
            assert_eq!(check_pool.lock_timer().thread, TimerThread::Spawning);
            assert!(
                worker.done.try_recv().is_err(),
                "timer worker must stay parked instead of exiting while Spawning",
            );
            worker_tx.send(worker).expect("send worker handle");
            Ok(())
        },
    )
    .expect("run_after_with should commit parked worker");

    done_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("parked timer worker should wake and fire job after Running");
    let worker = worker_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("receive worker handle");
    worker.join("timer worker retires after linger");
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
    assert!(wait_until(TEST_TIMEOUT, || pool.threads() == 0));
}

#[test]
fn spawn_failure_drops_work_outside_mutex_and_allows_reentrant_enqueue() {
    let pool = test_pool(Duration::from_millis(15));
    let unlocked = Arc::new(AtomicBool::new(false));
    let observed = Arc::new(Mutex::new(None));
    let probe = DropProbe {
        pool: pool.clone(),
        unlocked: Arc::clone(&unlocked),
        observed_state: Arc::clone(&observed),
    };

    let err = pool
        .run_after_with(
            "fail-empty".into(),
            Duration::from_millis(5),
            Box::new(move || drop(probe)),
            |_, _| Err(io::Error::new(io::ErrorKind::WouldBlock, "no threads")),
        )
        .expect_err("spawn failure should return error");
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert!(unlocked.load(Ordering::SeqCst));
    assert_eq!(
        *observed.lock().unwrap_or_else(|e| e.into_inner()),
        Some(TimerThread::Spawning),
    );
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
    assert_eq!(pool.pending_timers(), 0);

    // A rejected closure's `Drop` may re-entrantly call `run_after` without deadlocking; the
    // enqueued job is picked up by the single unlocked handoff spawn.
    struct ReentrantDrop {
        pool: PoolHandle,
        tx: Option<mpsc::Sender<u8>>,
    }
    impl Drop for ReentrantDrop {
        fn drop(&mut self) {
            if let Some(tx) = self.tx.take() {
                self.pool
                    .run_after(
                        "reentrant".into(),
                        Duration::from_millis(3),
                        Box::new(move || {
                            tx.send(9).ok();
                        }),
                    )
                    .expect("re-entrant run_after while Spawning should enqueue");
            }
        }
    }

    let (re_tx, re_rx) = mpsc::channel();
    let reentrant = ReentrantDrop {
        pool: pool.clone(),
        tx: Some(re_tx),
    };
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_in_spawn = Arc::clone(&attempts);
    let check_pool = pool.clone();

    let err = pool
        .run_after_with(
            "fail-reentrant".into(),
            Duration::from_millis(5),
            Box::new(move || drop(reentrant)),
            move |handle, allow_replace| {
                let n = attempts_in_spawn.fetch_add(1, Ordering::SeqCst);
                assert!(try_lock_timer(&check_pool).is_some());
                if n == 0 {
                    assert!(allow_replace);
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "transient"))
                } else {
                    assert!(!allow_replace);
                    spawn_timer_thread_with(handle, allow_replace)
                }
            },
        )
        .expect_err("outer call still returns its own spawn error");
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(re_rx.recv_timeout(TEST_TIMEOUT).unwrap(), 9);
    assert!(wait_until(TEST_TIMEOUT, || {
        pool.lock_timer().thread == TimerThread::Stopped && pool.threads() == 0
    }));
}

#[test]
fn spawn_failure_with_concurrent_caller_retries_handoff_at_most_once() {
    let pool = test_pool(Duration::from_millis(15));
    let (concurrent_tx, concurrent_rx) = mpsc::channel();
    let first_ran = Arc::new(AtomicBool::new(false));
    let first_ran_in_job = Arc::clone(&first_ran);
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_in_spawn = Arc::clone(&attempts);
    let check_pool = pool.clone();

    // Part A: handoff succeeds after transient initial failure.
    let err = pool
        .run_after_with(
            "transient-first".into(),
            Duration::from_millis(5),
            Box::new(move || {
                first_ran_in_job.store(true, Ordering::SeqCst);
            }),
            move |handle, allow_replace| {
                let n = attempts_in_spawn.fetch_add(1, Ordering::SeqCst);
                assert!(try_lock_timer(&check_pool).is_some());
                if n == 0 {
                    let tx = concurrent_tx.clone();
                    check_pool
                        .run_after(
                            "concurrent-ok".into(),
                            Duration::from_millis(3),
                            Box::new(move || {
                                tx.send(1u8).ok();
                            }),
                        )
                        .expect("concurrent enqueue during Spawning succeeds");
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "first failed"))
                } else {
                    assert!(!allow_replace);
                    spawn_timer_thread_with(handle, allow_replace)
                }
            },
        )
        .expect_err("initial caller receives spawn failure");
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(!first_ran.load(Ordering::SeqCst));
    assert_eq!(concurrent_rx.recv_timeout(TEST_TIMEOUT).unwrap(), 1);
    assert!(wait_until(TEST_TIMEOUT, || {
        pool.lock_timer().thread == TimerThread::Stopped && pool.threads() == 0
    }));

    // Part B: handoff also fails — bounded to one retry and resets cleanly to `Stopped`; the next
    // caller spawns a worker that drains the retained pending job alongside its own.
    let (done_tx, done_rx) = mpsc::channel();
    let done_tx_in_spawn = done_tx.clone();
    let fail_attempts = Arc::new(AtomicUsize::new(0));
    let fail_attempts_in_spawn = Arc::clone(&fail_attempts);
    let check_pool = pool.clone();

    let err = pool
        .run_after_with(
            "persistent-fail".into(),
            Duration::from_millis(5),
            Box::new(|| {}),
            move |_, _| {
                let n = fail_attempts_in_spawn.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let tx = done_tx_in_spawn.clone();
                    check_pool
                        .run_after(
                            "retained".into(),
                            Duration::from_millis(3),
                            Box::new(move || {
                                tx.send(2u8).ok();
                            }),
                        )
                        .expect("enqueue during Spawning");
                }
                Err(io::Error::new(io::ErrorKind::WouldBlock, "still full"))
            },
        )
        .expect_err("persistent failure returns error");
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(fail_attempts.load(Ordering::SeqCst), 2);
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
    assert_eq!(pool.pending_timers(), 1);

    pool.run_after(
        "recovery".into(),
        Duration::from_millis(5),
        Box::new(move || {
            done_tx.send(3u8).ok();
        }),
    )
    .expect("subsequent run_after should respawn");
    let mut got = vec![
        done_rx.recv_timeout(TEST_TIMEOUT).unwrap(),
        done_rx.recv_timeout(TEST_TIMEOUT).unwrap(),
    ];
    got.sort_unstable();
    assert_eq!(got, vec![2, 3]);
    assert!(wait_until(TEST_TIMEOUT, || {
        pool.lock_timer().thread == TimerThread::Stopped && pool.threads() == 0
    }));
}

#[test]
fn panicking_spawn_resets_spawning_and_drops_work_outside_mutex() {
    let pool = test_pool(Duration::from_millis(15));
    let unlocked = Arc::new(AtomicBool::new(false));
    let observed = Arc::new(Mutex::new(None));
    let probe = DropProbe {
        pool: pool.clone(),
        unlocked: Arc::clone(&unlocked),
        observed_state: Arc::clone(&observed),
    };

    let outcome = catch_unwind(AssertUnwindSafe(|| {
        pool.run_after_with(
            "panic-spawn".into(),
            Duration::from_millis(5),
            Box::new(move || drop(probe)),
            |_, _| panic!("simulated timer spawn panic"),
        )
        .is_ok()
    }));
    assert!(outcome.is_err());
    assert!(unlocked.load(Ordering::SeqCst));
    assert_eq!(
        *observed.lock().unwrap_or_else(|e| e.into_inner()),
        Some(TimerThread::Stopped),
    );
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
    assert_eq!(pool.pending_timers(), 0);

    let (tx, rx) = mpsc::channel();
    pool.run_after(
        "after-panic".into(),
        Duration::from_millis(3),
        Box::new(move || {
            tx.send(4u8).ok();
        }),
    )
    .expect("pool timer should recover after panicking spawn");
    assert_eq!(rx.recv_timeout(TEST_TIMEOUT).unwrap(), 4);
    assert!(wait_until(TEST_TIMEOUT, || {
        pool.lock_timer().thread == TimerThread::Stopped && pool.threads() == 0
    }));
}

#[test]
fn early_worker_unwind_during_spawning_retries_once_without_aba() {
    let pool = test_pool(Duration::from_millis(15));
    let (tx, rx) = mpsc::channel();
    let tx_in_spawn = tx.clone();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_in_spawn = Arc::clone(&attempts);
    let check_pool = pool.clone();

    // Part A: first worker unwinds before commit (`SpawnExited`); a concurrent caller queues
    // without spawning (no ABA), and the single bounded replacement executes both timers.
    pool.run_after_with(
        "primary".into(),
        Duration::from_millis(5),
        Box::new(move || {
            tx.send(10u8).ok();
        }),
        move |handle, allow_replace| {
            let n = attempts_in_spawn.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                assert!(allow_replace);
                let unwound = catch_unwind(AssertUnwindSafe(|| {
                    handle.timer_worker_with_startup(allow_replace, || {
                        panic!("simulated startup unwind");
                    });
                }));
                assert!(unwound.is_err());
                assert_eq!(check_pool.lock_timer().thread, TimerThread::SpawnExited);
                let concurrent_tx = tx_in_spawn.clone();
                check_pool
                    .run_after_with(
                        "during-spawn-exited".into(),
                        Duration::from_millis(3),
                        Box::new(move || {
                            concurrent_tx.send(11u8).ok();
                        }),
                        |_, _| Err(io::Error::other("must not spawn during SpawnExited")),
                    )
                    .expect("caller during SpawnExited enqueues without spawning");
                Ok(())
            } else {
                assert!(!allow_replace);
                assert!(try_lock_timer(&check_pool).is_some());
                spawn_timer_thread_with(handle, allow_replace)
            }
        },
    )
    .expect("replacement worker should complete run_after_with");

    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let mut got = vec![
        rx.recv_timeout(TEST_TIMEOUT).unwrap(),
        rx.recv_timeout(TEST_TIMEOUT).unwrap(),
    ];
    got.sort_unstable();
    assert_eq!(got, vec![10, 11]);
    assert!(wait_until(TEST_TIMEOUT, || {
        pool.lock_timer().thread == TimerThread::Stopped && pool.threads() == 0
    }));

    // Part B: both initial and replacement workers unwind before commit — stop after 2 attempts
    // and drop the rejected job outside `self.timer`.
    let unlocked = Arc::new(AtomicBool::new(false));
    let observed = Arc::new(Mutex::new(None));
    let probe = DropProbe {
        pool: pool.clone(),
        unlocked: Arc::clone(&unlocked),
        observed_state: Arc::clone(&observed),
    };
    let double_attempts = Arc::new(AtomicUsize::new(0));
    let double_attempts_in_spawn = Arc::clone(&double_attempts);

    let err = pool
        .run_after_with(
            "double-unwind".into(),
            Duration::from_millis(5),
            Box::new(move || drop(probe)),
            move |handle, allow_replace| {
                double_attempts_in_spawn.fetch_add(1, Ordering::SeqCst);
                let unwound = catch_unwind(AssertUnwindSafe(|| {
                    handle.timer_worker_with_startup(allow_replace, || {
                        panic!("persistent startup unwind");
                    });
                }));
                assert!(unwound.is_err());
                Ok(())
            },
        )
        .expect_err("double startup unwind should return error");
    assert_eq!(err.kind(), io::ErrorKind::Other);
    assert_eq!(double_attempts.load(Ordering::SeqCst), 2);
    assert!(unlocked.load(Ordering::SeqCst));
    assert_eq!(
        *observed.lock().unwrap_or_else(|e| e.into_inner()),
        Some(TimerThread::Stopped),
    );
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
}

#[test]
fn timer_guard_drop_respawns_unlocked_and_respects_allow_replace() {
    let pool = test_pool(Duration::from_millis(15));
    let (tx, rx) = mpsc::channel();
    {
        let mut t = pool.lock_timer();
        t.thread = TimerThread::Running;
        push_delayed(
            &mut t,
            crate::time::now() + Duration::from_millis(3),
            (
                TaskName::from("guard-pending"),
                Box::new(move || {
                    tx.send(77u8).ok();
                }),
            ),
        );
    }

    // Armed with `allow_replace = true`: spawn runs unlocked with `Spawning` and `false` flag;
    // failure rolls back to `Stopped`.
    let check_pool = pool.clone();
    let mut guard = TimerGuard {
        pool: pool.clone(),
        state: TimerGuardState::Armed {
            allow_replace: true,
        },
    };
    guard.drop_with(move |_, allow_replace| {
        assert!(!allow_replace);
        let t = try_lock_timer(&check_pool)
            .expect("TimerGuard respawn must drop self.timer before spawning");
        assert_eq!(t.thread, TimerThread::Spawning);
        Err(io::Error::new(io::ErrorKind::WouldBlock, "respawn failed"))
    });
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);

    // Succeeding respawn drains the pending job and retires cleanly.
    pool.lock_timer().thread = TimerThread::Running;
    let mut guard = TimerGuard {
        pool: pool.clone(),
        state: TimerGuardState::Armed {
            allow_replace: true,
        },
    };
    guard.drop_with(spawn_timer_thread_with);
    assert_eq!(rx.recv_timeout(TEST_TIMEOUT).unwrap(), 77);
    assert!(wait_until(TEST_TIMEOUT, || {
        pool.lock_timer().thread == TimerThread::Stopped && pool.threads() == 0
    }));

    // Armed with `allow_replace = false` and a pending job: never respawns.
    {
        let mut t = pool.lock_timer();
        t.thread = TimerThread::Running;
        push_delayed(
            &mut t,
            crate::time::now() + Duration::from_secs(10),
            (TaskName::from("no-replace"), Box::new(|| {})),
        );
    }
    let mut guard = TimerGuard {
        pool: pool.clone(),
        state: TimerGuardState::Armed {
            allow_replace: false,
        },
    };
    guard.drop_with(|_, _| panic!("must not respawn when allow_replace is false"));
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);

    // Panicking respawn resets `Spawning` back to `Stopped` via `TimerSpawnGuard`.
    pool.lock_timer().thread = TimerThread::Running;
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        let mut guard = TimerGuard {
            pool: pool.clone(),
            state: TimerGuardState::Armed {
                allow_replace: true,
            },
        };
        guard.drop_with(|_, _| panic!("simulated guard respawn panic"));
    }));
    assert!(panicked.is_err());
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);
    pool.lock_timer().pending.clear();

    // Armed with empty `pending`: never respawns.
    pool.lock_timer().thread = TimerThread::Running;
    let mut guard = TimerGuard {
        pool: pool.clone(),
        state: TimerGuardState::Armed {
            allow_replace: true,
        },
    };
    guard.drop_with(|_, _| panic!("must not respawn when pending is empty"));
    assert_eq!(pool.lock_timer().thread, TimerThread::Stopped);

    // Disarmed guard leaves state untouched.
    pool.lock_timer().thread = TimerThread::Running;
    let mut guard = TimerGuard {
        pool: pool.clone(),
        state: TimerGuardState::Disarmed,
    };
    guard.drop_with(|_, _| panic!("disarmed guard must not spawn"));
    assert_eq!(pool.lock_timer().thread, TimerThread::Running);
    pool.lock_timer().thread = TimerThread::Stopped;
}
