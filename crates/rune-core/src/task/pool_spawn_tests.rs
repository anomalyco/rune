use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use super::{KEEP_IDLE_EXIT, KeepPolicy, Pool, PoolHandle, TidyHook, spawn_worker_thread};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

fn test_pool(keep: usize, linger: Duration) -> PoolHandle {
    PoolHandle::Owned(Arc::new(Pool::new(
        KeepPolicy::Explicit { keep },
        linger,
        Some(KEEP_IDLE_EXIT),
        super::super::IDLE,
        super::super::IDLE_MIN_GAP,
        TidyHook::Custom(None),
    )))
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
    fn join_result(mut self, label: &str) -> std::thread::Result<T> {
        let outcome = self
            .done
            .recv_timeout(TEST_TIMEOUT)
            .unwrap_or_else(|_| panic!("{label}: thread did not finish within {TEST_TIMEOUT:?}"));
        if let Some(handle) = self.handle.take() {
            // The worker already sent its final outcome as its last statement.
            handle.join().expect("timed helper catches panics internally");
        }
        outcome
    }

    fn join(self, label: &str) -> T {
        match self.join_result(label) {
            Ok(val) => val,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

#[test]
fn concurrent_cold_spawns_overlap_without_holding_pool_mutex() {
    let pool = test_pool(0, Duration::from_millis(20));
    let entered = TestGate::new(4);
    let release = TestLatch::new();
    let _entered_guard = entered.guard();
    let _release_guard = release.guard();
    let (done_tx, done_rx) = mpsc::channel();

    let submitters: Vec<_> = (0..3usize)
        .map(|i| {
            let pool = pool.clone();
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let done_tx = done_tx.clone();
            spawn_timed(move || {
                let res = pool.try_run_with(
                    format!("cold-{i}").into(),
                    Box::new(move || {
                        done_tx.send(i).unwrap();
                    }),
                    move |handle| {
                        // Reaching this gate proves all three spawns execute concurrently
                        // without serializing on `pool.state`.
                        entered.wait("cold spawn entered");
                        release.wait("cold spawn release");
                        spawn_worker_thread(handle)
                    },
                );
                assert!(res.is_ok(), "cold spawn {i} should succeed");
            })
        })
        .collect();

    entered.wait("main waiting for 3 concurrent spawns");
    assert!(
        pool.state.try_lock().is_ok(),
        "pool.state must remain unlocked while worker threads are spawning",
    );
    assert_eq!(pool.counts(), (0, 3, 3, 0));
    release.open();

    for (i, submitter) in submitters.into_iter().enumerate() {
        submitter.join(&format!("cold submitter {i}"));
    }

    let mut finished = [
        done_rx.recv_timeout(TEST_TIMEOUT).unwrap(),
        done_rx.recv_timeout(TEST_TIMEOUT).unwrap(),
        done_rx.recv_timeout(TEST_TIMEOUT).unwrap(),
    ];
    finished.sort_unstable();
    assert_eq!(finished, [0, 1, 2]);
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn first_worker_runs_while_second_spawn_is_in_flight() {
    let pool = test_pool(0, Duration::from_millis(20));
    let (handle_tx, handle_rx) = mpsc::channel();
    let (first_tx, first_rx) = mpsc::channel();
    let (second_tx, second_rx) = mpsc::channel();

    let res = pool.try_run_with(
        "first".into(),
        Box::new(move || {
            first_tx.send(()).unwrap();
        }),
        move |handle| {
            handle_tx.send(handle).unwrap();
            Ok(())
        },
    );
    assert!(res.is_ok());
    let first_handle = handle_rx.recv_timeout(TEST_TIMEOUT).unwrap();

    let entered = TestLatch::new();
    let release = TestLatch::new();
    let _release_guard = release.guard();
    let submitter = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        spawn_timed(move || {
            let res = pool.try_run_with(
                "second".into(),
                Box::new(move || {
                    second_tx.send(()).unwrap();
                }),
                move |handle| {
                    entered.open();
                    release.wait("second spawn release");
                    spawn_worker_thread(handle)
                },
            );
            assert!(res.is_ok());
        })
    };

    entered.wait("second spawn entered");
    // Start the first worker while the second caller is parked inside its spawn callback.
    let first_worker = spawn_timed(move || first_handle.worker(true));
    first_rx
        .recv_timeout(TEST_TIMEOUT)
        .expect("first worker must acquire pool.state and run while second spawn is in flight");

    release.open();
    submitter.join("second submitter");
    second_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    first_worker.join("first worker");
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn concurrent_cold_spawn_failures_return_each_callers_own_job_and_strand_none() {
    let pool = test_pool(0, Duration::from_millis(20));
    let entered = TestGate::new(3);
    let release_a = TestLatch::new();
    let _entered_guard = entered.guard();
    let _release_guard = release_a.guard();
    let ran = Arc::new(AtomicUsize::new(0));

    let submit_a = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let release_a = Arc::clone(&release_a);
        let ran = Arc::clone(&ran);
        spawn_timed(move || {
            pool.try_run_with(
                "job-a".into(),
                Box::new(move || {
                    ran.fetch_add(1, Ordering::SeqCst);
                }),
                move |_handle| {
                    entered.wait("job-a entered");
                    release_a.wait("job-a release");
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "spawn a failed"))
                },
            )
        })
    };
    let submit_b = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let ran = Arc::clone(&ran);
        spawn_timed(move || {
            pool.try_run_with(
                "job-b".into(),
                Box::new(move || {
                    ran.fetch_add(1, Ordering::SeqCst);
                }),
                move |_handle| {
                    entered.wait("job-b entered");
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "spawn b failed"))
                },
            )
        })
    };

    entered.wait("both failing spawns entered");
    assert!(
        wait_until(TEST_TIMEOUT, || pool.counts() == (0, 1, 2, 1)),
        "expected failed sibling spawn to wait for in-flight spawn, got {:?}",
        pool.counts(),
    );
    release_a.open();

    let (err_a, (name_a, _)) = submit_a.join("submit_a").expect_err("job-a should fail");
    let (err_b, (name_b, _)) = submit_b.join("submit_b").expect_err("job-b should fail");
    assert_eq!(err_a.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(err_b.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(name_a.as_str(), "job-a");
    assert_eq!(name_b.as_str(), "job-b");
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert_eq!(pool.counts(), (0, 0, 0, 0));

    let (tx, rx) = mpsc::channel();
    pool.run("after-fail".into(), Box::new(move || tx.send(1u8).unwrap()))
        .unwrap();
    assert_eq!(rx.recv_timeout(TEST_TIMEOUT).unwrap(), 1);
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn failed_cold_spawn_succeeds_when_sibling_in_flight_spawn_starts() {
    let pool = test_pool(0, Duration::from_millis(20));
    let entered = TestGate::new(3);
    let release_a = TestLatch::new();
    let _entered_guard = entered.guard();
    let _release_guard = release_a.guard();
    let completed = Arc::new(AtomicUsize::new(0));

    let submit_a = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let release_a = Arc::clone(&release_a);
        let completed = Arc::clone(&completed);
        spawn_timed(move || {
            let res = pool.try_run_with(
                "job-a".into(),
                Box::new(move || {
                    completed.fetch_add(1, Ordering::SeqCst);
                }),
                move |handle| {
                    entered.wait("job-a entered");
                    release_a.wait("job-a release");
                    spawn_worker_thread(handle)
                },
            );
            assert!(res.is_ok());
        })
    };
    let submit_b = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let completed = Arc::clone(&completed);
        spawn_timed(move || {
            let res = pool.try_run_with(
                "job-b".into(),
                Box::new(move || {
                    completed.fetch_add(1, Ordering::SeqCst);
                }),
                move |_handle| {
                    entered.wait("job-b entered");
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "spawn b failed"))
                },
            );
            assert!(res.is_ok(), "job-b should stay queued once sibling worker starts");
        })
    };

    entered.wait("both sibling spawns entered");
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 1, 2, 1)));
    release_a.open();

    submit_a.join("submit_a");
    submit_b.join("submit_b");
    assert!(wait_until(TEST_TIMEOUT, || completed.load(Ordering::SeqCst) == 2));
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn failed_spawn_with_live_worker_keeps_job_queued_without_blocking() {
    let pool = test_pool(0, Duration::from_millis(20));
    let started = TestLatch::new();
    let release = TestLatch::new();
    let _release_guard = release.guard();
    let (done_tx, done_rx) = mpsc::channel();

    {
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        pool.run(
            "busy".into(),
            Box::new(move || {
                started.open();
                release.wait("busy worker release");
            }),
        )
        .unwrap();
    }
    started.wait("busy worker started");

    let res = pool.try_run_with(
        "queued".into(),
        Box::new(move || {
            done_tx.send(99u8).unwrap();
        }),
        |_handle| Err(io::Error::new(io::ErrorKind::WouldBlock, "no extra worker")),
    );
    assert!(res.is_ok());

    release.open();
    assert_eq!(done_rx.recv_timeout(TEST_TIMEOUT).unwrap(), 99);
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn panicking_spawn_rolls_back_reservation_and_drops_job_outside_mutex() {
    struct DropProbe {
        pool: PoolHandle,
        unlocked: Arc<AtomicBool>,
    }

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.unlocked
                .store(self.pool.state.try_lock().is_ok(), Ordering::SeqCst);
        }
    }

    let pool = test_pool(0, Duration::from_millis(20));
    let unlocked = Arc::new(AtomicBool::new(false));
    let probe = DropProbe {
        pool: pool.clone(),
        unlocked: Arc::clone(&unlocked),
    };

    let outcome = catch_unwind(AssertUnwindSafe(|| {
        pool.try_run_with("panic-job".into(), Box::new(move || drop(probe)), |_| {
            panic!("simulated spawn panic");
        })
        .is_ok()
    }));
    assert!(outcome.is_err());
    assert!(
        unlocked.load(Ordering::SeqCst),
        "orphaned job must be dropped after releasing pool.state",
    );
    assert_eq!(pool.counts(), (0, 0, 0, 0));

    let (tx, rx) = mpsc::channel();
    pool.run("after-panic".into(), Box::new(move || tx.send(7u8).unwrap()))
        .unwrap();
    assert_eq!(rx.recv_timeout(TEST_TIMEOUT).unwrap(), 7);
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn detached_replacement_spawn_runs_unlocked_and_rolls_back() {
    let pool = test_pool(0, Duration::from_millis(15));

    pool.lock().spawning += 1;
    let check_pool = pool.clone();
    pool.spawn_reserved_detached_with(move |_handle| {
        assert!(check_pool.state.try_lock().is_ok());
        Err(io::Error::new(io::ErrorKind::WouldBlock, "replacement failed"))
    });
    assert_eq!(pool.counts(), (0, 0, 0, 0));

    pool.lock().spawning += 1;
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        pool.spawn_reserved_detached_with(|_handle| panic!("replacement panic"));
    }));
    assert!(panicked.is_err());
    assert_eq!(pool.counts(), (0, 0, 0, 0));

    pool.lock().spawning += 1;
    pool.spawn_reserved_detached_with(spawn_worker_thread);
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn startup_panic_in_sole_worker_spawns_replacement_for_accepted_job() {
    let pool = test_pool(0, Duration::from_millis(20));
    let (handle_tx, handle_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();

    let res = pool.try_run_with(
        "accepted".into(),
        Box::new(move || {
            done_tx.send(42u8).unwrap();
        }),
        move |handle| {
            handle_tx.send(handle).unwrap();
            Ok(())
        },
    );
    assert!(res.is_ok());
    let handle = handle_rx.recv_timeout(TEST_TIMEOUT).unwrap();

    let panicked = spawn_timed(move || {
        handle.worker_with_startup(true, || panic!("simulated startup panic"));
    });
    panicked
        .join_result("panicked startup worker")
        .expect_err("expected simulated startup panic");

    assert_eq!(
        done_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("replacement worker must execute already-accepted job"),
        42,
    );
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn startup_panic_in_replacement_worker_does_not_loop_and_wakes_waiter() {
    let pool = test_pool(0, Duration::from_millis(20));
    let (handle_tx, handle_rx) = mpsc::channel();
    let (a_tx, a_rx) = mpsc::channel();

    let res = pool.try_run_with(
        "job-a".into(),
        Box::new(move || {
            a_tx.send(1u8).unwrap();
        }),
        move |handle| {
            handle_tx.send(handle).unwrap();
            Ok(())
        },
    );
    assert!(res.is_ok());
    let handle_a = handle_rx.recv_timeout(TEST_TIMEOUT).unwrap();

    let submit_b = {
        let pool = pool.clone();
        spawn_timed(move || {
            pool.try_run_with("job-b".into(), Box::new(|| {}), |_handle| {
                Err(io::Error::new(io::ErrorKind::WouldBlock, "b failed"))
            })
        })
    };
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 1, 2, 1)));

    let panicked = spawn_timed(move || {
        handle_a.worker_with_startup(false, || panic!("persistent startup panic"));
    });
    panicked
        .join_result("replacement startup worker")
        .expect_err("expected persistent startup panic");

    let (err_b, (name_b, _)) = submit_b.join("submit_b").expect_err("job-b should wake and fail");
    assert_eq!(err_b.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(name_b.as_str(), "job-b");
    assert_eq!(pool.counts(), (0, 0, 1, 0));

    // Confirm a subsequent healthy submission drains both the remaining job and itself.
    let (drain_tx, drain_rx) = mpsc::channel();
    pool.run("drain".into(), Box::new(move || drain_tx.send(2u8).unwrap()))
        .unwrap();
    assert_eq!(a_rx.recv_timeout(TEST_TIMEOUT).unwrap(), 1);
    assert_eq!(drain_rx.recv_timeout(TEST_TIMEOUT).unwrap(), 2);
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn dependent_job_spawns_and_completes_when_prior_in_flight_spawn_fails() {
    let pool = test_pool(0, Duration::from_millis(20));
    let w0_started = TestLatch::new();
    let w0_release = TestLatch::new();
    let a_spawn_entered = TestLatch::new();
    let a_spawn_release = TestLatch::new();
    let a_submitted_b = TestLatch::new();
    let _w0_guard = w0_release.guard();
    let _a_guard = a_spawn_release.guard();
    let b_spawned = Arc::new(AtomicBool::new(false));
    let (b_handle_tx, b_handle_rx) = mpsc::channel();
    let (a_done_tx, a_done_rx) = mpsc::channel();

    {
        let started = Arc::clone(&w0_started);
        let release = Arc::clone(&w0_release);
        pool.run(
            "w0".into(),
            Box::new(move || {
                started.open();
                release.wait("w0 release");
            }),
        )
        .unwrap();
    }
    w0_started.wait("w0 started");

    let submit_a = {
        let pool = pool.clone();
        let pool_for_a = pool.clone();
        let entered = Arc::clone(&a_spawn_entered);
        let release = Arc::clone(&a_spawn_release);
        let submitted_b = Arc::clone(&a_submitted_b);
        let b_spawned = Arc::clone(&b_spawned);
        spawn_timed(move || {
            pool.try_run_with(
                "job-a".into(),
                Box::new(move || {
                    let (b_done_tx, b_done_rx) = mpsc::channel();
                    let res = pool_for_a.try_run_with(
                        "job-b".into(),
                        Box::new(move || {
                            b_done_tx.send(()).unwrap();
                        }),
                        move |handle| {
                            b_spawned.store(true, Ordering::SeqCst);
                            b_handle_tx.send(handle).unwrap();
                            Ok(())
                        },
                    );
                    assert!(res.is_ok());
                    submitted_b.open();
                    b_done_rx
                        .recv_timeout(TEST_TIMEOUT)
                        .expect("dependent job-b must complete after job-a's spawn fails");
                    a_done_tx.send(()).unwrap();
                }),
                move |_handle| {
                    entered.open();
                    release.wait("job-a spawn release");
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "job-a spawn failed"))
                },
            )
        })
    };

    a_spawn_entered.wait("job-a spawn entered");
    // Release w0 so it steals job-a while job-a's own spawn is still in flight.
    w0_release.open();
    a_submitted_b.wait("job-a submitted dependent job-b");
    assert!(
        b_spawned.load(Ordering::SeqCst),
        "dependent job-b must not skip spawning due to job-a's unconfirmed spawn",
    );

    // Fail job-a's spawn before job-b's worker starts; rollback sees w0 alive and returns Ok.
    a_spawn_release.open();
    assert!(submit_a.join("submit_a").is_ok());

    let b_handle = b_handle_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    let b_worker = spawn_timed(move || b_handle.worker(true));
    a_done_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    b_worker.join("job-b worker");
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn idle_worker_suppresses_spawn_while_cold_unproven_spawn_does_not() {
    // Part A: an already-idle worker suppresses spawning a redundant thread.
    let pool = test_pool(1, Duration::from_millis(20));
    let (warm_tx, warm_rx) = mpsc::channel();
    pool.run("warm".into(), Box::new(move || warm_tx.send(()).unwrap()))
        .unwrap();
    warm_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    assert!(wait_until(TEST_TIMEOUT, || {
        let s = pool.lock();
        s.threads == 1 && s.idle == 1 && s.spawning == 0 && s.jobs.is_empty()
    }));

    let spawned_extra = Arc::new(AtomicBool::new(false));
    let (reuse_tx, reuse_rx) = mpsc::channel();
    {
        let spawned_extra = Arc::clone(&spawned_extra);
        let res = pool.try_run_with(
            "reuse".into(),
            Box::new(move || {
                reuse_tx.send(()).unwrap();
            }),
            move |handle| {
                spawned_extra.store(true, Ordering::SeqCst);
                spawn_worker_thread(handle)
            },
        );
        assert!(res.is_ok());
    }
    reuse_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    assert!(!spawned_extra.load(Ordering::SeqCst));
    pool.set_keep(0);
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));

    // Part B: when `threads == 0`, an unconfirmed in-flight spawn must not suppress a new spawn.
    let cold_pool = test_pool(0, Duration::from_millis(15));
    let entered_a = TestLatch::new();
    let release_a = TestLatch::new();
    let _release_guard = release_a.guard();
    let submit_a = {
        let cold_pool = cold_pool.clone();
        let entered_a = Arc::clone(&entered_a);
        let release_a = Arc::clone(&release_a);
        spawn_timed(move || {
            let res = cold_pool.try_run_with("stolen".into(), Box::new(|| {}), move |_handle| {
                entered_a.open();
                release_a.wait("stolen spawn release");
                Err(io::Error::new(io::ErrorKind::WouldBlock, "unproven failed"))
            });
            assert!(res.is_ok(), "stolen job already ran on another worker");
        })
    };
    entered_a.wait("stolen spawn entered");

    let (helper_tx, helper_rx) = mpsc::channel();
    cold_pool
        .run("helper".into(), Box::new(move || helper_tx.send(()).unwrap()))
        .unwrap();
    helper_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    assert!(wait_until(TEST_TIMEOUT, || cold_pool.counts() == (0, 1, 0, 0)));

    let spawned_c = Arc::new(AtomicBool::new(false));
    let (c_tx, c_rx) = mpsc::channel();
    {
        let spawned_c = Arc::clone(&spawned_c);
        let res = cold_pool.try_run_with(
            "must-spawn".into(),
            Box::new(move || {
                c_tx.send(()).unwrap();
            }),
            move |handle| {
                spawned_c.store(true, Ordering::SeqCst);
                spawn_worker_thread(handle)
            },
        );
        assert!(res.is_ok());
    }
    assert!(spawned_c.load(Ordering::SeqCst));
    c_rx.recv_timeout(TEST_TIMEOUT).unwrap();

    release_a.open();
    submit_a.join("stolen submitter");
    assert!(wait_until(TEST_TIMEOUT, || cold_pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn concurrent_multi_thread_cold_burst_runs_all_jobs_and_drains() {
    let pool = test_pool(2, Duration::from_millis(20));
    let completed = Arc::new(AtomicUsize::new(0));
    let threads = 6usize;
    let per_thread = 12usize;

    let submitters: Vec<_> = (0..threads)
        .map(|t| {
            let pool = pool.clone();
            let completed = Arc::clone(&completed);
            spawn_timed(move || {
                for j in 0..per_thread {
                    let completed = Arc::clone(&completed);
                    pool.run(
                        format!("burst-{t}-{j}").into(),
                        Box::new(move || {
                            completed.fetch_add(1, Ordering::SeqCst);
                        }),
                    )
                    .unwrap();
                }
            })
        })
        .collect();

    for (t, submitter) in submitters.into_iter().enumerate() {
        submitter.join(&format!("burst submitter {t}"));
    }
    let expected = threads * per_thread;
    assert!(
        wait_until(TEST_TIMEOUT, || completed.load(Ordering::SeqCst) == expected),
        "expected {expected} completed jobs, got {}",
        completed.load(Ordering::SeqCst),
    );

    pool.set_keep(0);
    assert!(wait_until(TEST_TIMEOUT, || pool.counts() == (0, 0, 0, 0)));
}
