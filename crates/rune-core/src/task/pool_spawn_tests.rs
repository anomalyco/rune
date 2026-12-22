use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;

use super::{KEEP_IDLE_EXIT, KeepPolicy, Pool, PoolHandle, TidyHook, spawn_worker_thread};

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

#[test]
fn concurrent_cold_spawns_overlap_without_holding_pool_mutex() {
    let pool = test_pool(0, Duration::from_millis(20));
    let entered = Arc::new(Barrier::new(4));
    let release = Arc::new(Barrier::new(4));
    let (done_tx, done_rx) = mpsc::channel();

    let submitters: Vec<_> = (0..3usize)
        .map(|i| {
            let pool = pool.clone();
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let done_tx = done_tx.clone();
            std::thread::spawn(move || {
                let res = pool.try_run_with(
                    format!("cold-{i}").into(),
                    Box::new(move || {
                        done_tx.send(i).unwrap();
                    }),
                    move |handle| {
                        // Reaching this barrier proves all three spawns execute concurrently
                        // without serializing on `pool.state`.
                        entered.wait();
                        release.wait();
                        spawn_worker_thread(handle)
                    },
                );
                assert!(res.is_ok(), "cold spawn {i} should succeed");
            })
        })
        .collect();

    entered.wait();
    assert!(
        pool.state.try_lock().is_ok(),
        "pool.state must remain unlocked while worker threads are spawning",
    );
    assert_eq!(pool.counts(), (0, 3, 3, 0));
    release.wait();

    for submitter in submitters {
        submitter.join().unwrap();
    }

    let mut finished = [
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
    ];
    finished.sort_unstable();
    assert_eq!(finished, [0, 1, 2]);
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 0, 0, 0)));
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
    let first_handle = handle_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let submitter = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        std::thread::spawn(move || {
            let res = pool.try_run_with(
                "second".into(),
                Box::new(move || {
                    second_tx.send(()).unwrap();
                }),
                move |handle| {
                    entered.wait();
                    release.wait();
                    spawn_worker_thread(handle)
                },
            );
            assert!(res.is_ok());
        })
    };

    entered.wait();
    // Start the first worker while the second caller is parked inside its spawn callback.
    let first_worker = std::thread::spawn(move || first_handle.worker());
    first_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("first worker must acquire pool.state and run while second spawn is in flight");

    release.wait();
    submitter.join().unwrap();
    second_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    first_worker.join().unwrap();
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn concurrent_cold_spawn_failures_return_each_callers_own_job_and_strand_none() {
    let pool = test_pool(0, Duration::from_millis(20));
    let entered = Arc::new(Barrier::new(3));
    let release_a = Arc::new(Barrier::new(2));
    let ran = Arc::new(AtomicUsize::new(0));

    let submit_a = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let release_a = Arc::clone(&release_a);
        let ran = Arc::clone(&ran);
        std::thread::spawn(move || {
            pool.try_run_with(
                "job-a".into(),
                Box::new(move || {
                    ran.fetch_add(1, Ordering::SeqCst);
                }),
                move |_handle| {
                    entered.wait();
                    release_a.wait();
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "spawn a failed"))
                },
            )
        })
    };
    let submit_b = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let ran = Arc::clone(&ran);
        std::thread::spawn(move || {
            pool.try_run_with(
                "job-b".into(),
                Box::new(move || {
                    ran.fetch_add(1, Ordering::SeqCst);
                }),
                move |_handle| {
                    entered.wait();
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "spawn b failed"))
                },
            )
        })
    };

    entered.wait();
    assert!(
        wait_until(Duration::from_secs(5), || pool.counts() == (0, 1, 2, 1)),
        "expected failed sibling spawn to wait for in-flight spawn, got {:?}",
        pool.counts(),
    );
    release_a.wait();

    let (err_a, (name_a, _)) = submit_a.join().unwrap().expect_err("job-a should fail");
    let (err_b, (name_b, _)) = submit_b.join().unwrap().expect_err("job-b should fail");
    assert_eq!(err_a.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(err_b.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(name_a.as_str(), "job-a");
    assert_eq!(name_b.as_str(), "job-b");
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert_eq!(pool.counts(), (0, 0, 0, 0));

    let (tx, rx) = mpsc::channel();
    pool.run("after-fail".into(), Box::new(move || tx.send(1u8).unwrap()))
        .unwrap();
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn failed_cold_spawn_succeeds_when_sibling_in_flight_spawn_starts() {
    let pool = test_pool(0, Duration::from_millis(20));
    let entered = Arc::new(Barrier::new(3));
    let release_a = Arc::new(Barrier::new(2));
    let completed = Arc::new(AtomicUsize::new(0));

    let submit_a = {
        let pool = pool.clone();
        let entered = Arc::clone(&entered);
        let release_a = Arc::clone(&release_a);
        let completed = Arc::clone(&completed);
        std::thread::spawn(move || {
            let res = pool.try_run_with(
                "job-a".into(),
                Box::new(move || {
                    completed.fetch_add(1, Ordering::SeqCst);
                }),
                move |handle| {
                    entered.wait();
                    release_a.wait();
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
        std::thread::spawn(move || {
            let res = pool.try_run_with(
                "job-b".into(),
                Box::new(move || {
                    completed.fetch_add(1, Ordering::SeqCst);
                }),
                move |_handle| {
                    entered.wait();
                    Err(io::Error::new(io::ErrorKind::WouldBlock, "spawn b failed"))
                },
            );
            assert!(res.is_ok(), "job-b should stay queued once sibling worker starts");
        })
    };

    entered.wait();
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 1, 2, 1)));
    release_a.wait();

    submit_a.join().unwrap();
    submit_b.join().unwrap();
    assert!(wait_until(Duration::from_secs(5), || completed.load(Ordering::SeqCst) == 2));
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn failed_spawn_with_live_worker_keeps_job_queued_without_blocking() {
    let pool = test_pool(0, Duration::from_millis(20));
    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let (done_tx, done_rx) = mpsc::channel();

    {
        let started = Arc::clone(&started);
        let release = Arc::clone(&release);
        pool.run(
            "busy".into(),
            Box::new(move || {
                started.wait();
                release.wait();
            }),
        )
        .unwrap();
    }
    started.wait();

    let res = pool.try_run_with(
        "queued".into(),
        Box::new(move || {
            done_tx.send(99u8).unwrap();
        }),
        |_handle| Err(io::Error::new(io::ErrorKind::WouldBlock, "no extra worker")),
    );
    assert!(res.is_ok());

    release.wait();
    assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 99);
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 0, 0, 0)));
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
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), 7);
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 0, 0, 0)));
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
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 0, 0, 0)));
}

#[test]
fn covered_in_flight_spawn_requires_live_worker_to_skip_extra_spawn() {
    // Part A: when a live worker exists, an already-spawning slot covers a newly pushed job after
    // the live worker steals the first job.
    let pool = test_pool(0, Duration::from_millis(15));
    let w0_started = Arc::new(Barrier::new(2));
    let w0_release = Arc::new(Barrier::new(2));
    let a_started = Arc::new(Barrier::new(2));
    let a_release = Arc::new(Barrier::new(2));
    let (handle_tx, handle_rx) = mpsc::channel();
    let (b_tx, b_rx) = mpsc::channel();

    {
        let started = Arc::clone(&w0_started);
        let release = Arc::clone(&w0_release);
        pool.run(
            "w0".into(),
            Box::new(move || {
                started.wait();
                release.wait();
            }),
        )
        .unwrap();
    }
    w0_started.wait();

    {
        let started = Arc::clone(&a_started);
        let release = Arc::clone(&a_release);
        let res = pool.try_run_with(
            "job-a".into(),
            Box::new(move || {
                started.wait();
                release.wait();
            }),
            move |handle| {
                handle_tx.send(handle).unwrap();
                Ok(())
            },
        );
        assert!(res.is_ok());
    }
    let handle_a = handle_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    // Release w0 so it steals `job-a`, leaving `threads == 1, spawning == 1, jobs == 0`.
    w0_release.wait();
    a_started.wait();
    assert_eq!(pool.counts(), (1, 1, 0, 0));

    let spawned_extra = Arc::new(AtomicBool::new(false));
    {
        let spawned_extra = Arc::clone(&spawned_extra);
        let res = pool.try_run_with(
            "job-b".into(),
            Box::new(move || {
                b_tx.send(()).unwrap();
            }),
            move |handle| {
                spawned_extra.store(true, Ordering::SeqCst);
                spawn_worker_thread(handle)
            },
        );
        assert!(res.is_ok());
    }
    assert!(!spawned_extra.load(Ordering::SeqCst));
    assert_eq!(pool.counts(), (1, 1, 1, 0));

    let worker_a = std::thread::spawn(move || handle_a.worker());
    a_release.wait();
    b_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker_a.join().unwrap();
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 0, 0, 0)));

    // Part B: when `threads == 0`, a newly submitted job must NOT skip spawning due to an unproven
    // sibling in-flight spawn, otherwise the sibling failing later would strand the job.
    let cold_pool = test_pool(0, Duration::from_millis(15));
    let entered_a = Arc::new(Barrier::new(2));
    let release_a = Arc::new(Barrier::new(2));
    let submit_a = {
        let cold_pool = cold_pool.clone();
        let entered_a = Arc::clone(&entered_a);
        let release_a = Arc::clone(&release_a);
        std::thread::spawn(move || {
            let res = cold_pool.try_run_with("stolen".into(), Box::new(|| {}), move |_handle| {
                entered_a.wait();
                release_a.wait();
                Err(io::Error::new(io::ErrorKind::WouldBlock, "unproven failed"))
            });
            assert!(res.is_ok(), "stolen job already ran on another worker");
        })
    };
    entered_a.wait();

    let (helper_tx, helper_rx) = mpsc::channel();
    cold_pool
        .run("helper".into(), Box::new(move || helper_tx.send(()).unwrap()))
        .unwrap();
    helper_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(wait_until(Duration::from_secs(5), || cold_pool.counts() == (0, 1, 0, 0)));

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
    c_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    release_a.wait();
    submit_a.join().unwrap();
    assert!(wait_until(Duration::from_secs(5), || cold_pool.counts() == (0, 0, 0, 0)));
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
            std::thread::spawn(move || {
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

    for submitter in submitters {
        submitter.join().unwrap();
    }
    let expected = threads * per_thread;
    assert!(
        wait_until(Duration::from_secs(5), || completed.load(Ordering::SeqCst) == expected),
        "expected {expected} completed jobs, got {}",
        completed.load(Ordering::SeqCst),
    );

    pool.set_keep(0);
    assert!(wait_until(Duration::from_secs(5), || pool.counts() == (0, 0, 0, 0)));
}
