use std::sync::{
    Arc, Barrier, Mutex, Weak,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::thread::ThreadId;

use super::super::pinned::compile_slots;
use super::{PinnedCoordinator, PinnedKey, PinnedWork, PublishOutcome, SubmitOutcome};

#[test]
fn concurrent_renderers_same_key_compile_once_on_one_worker_and_share_result() {
    let coord = Arc::new(PinnedCoordinator::<Vec<Option<usize>>>::new());
    let cache = Arc::new(Mutex::new(Vec::<(PinnedKey, Vec<Option<usize>>)>::new()));
    let key = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };

    let compile_calls = Arc::new(AtomicUsize::new(0));
    let flush_calls = Arc::new(AtomicUsize::new(0));
    let worker_ids = Arc::new(Mutex::new(Vec::<ThreadId>::new()));

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let cache_get = |c: &Arc<Mutex<Vec<(PinnedKey, Vec<Option<usize>>)>>>, k: PinnedKey| {
        c.lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(entry_k, _)| *entry_k == k)
            .map(|(_, v)| v.clone())
    };

    let c_pub = Arc::clone(&cache);
    let cc = Arc::clone(&compile_calls);
    let fc = Arc::clone(&flush_calls);
    let wids = Arc::clone(&worker_ids);
    let first = coord.submit(
        key,
        || cache_get(&cache, key),
        move || PinnedWork {
            build: Box::new(move |cancel| {
                cc.fetch_add(1, Ordering::AcqRel);
                wids.lock().unwrap_or_else(|e| e.into_inner()).push(std::thread::current().id());
                started_tx.send(()).ok();
                release_rx.recv().ok();
                compile_slots(7, cancel, |index| Some(index + 10))
            }),
            publish: Box::new(move |value| {
                c_pub.lock().unwrap_or_else(|e| e.into_inner()).push((key, value));
                PublishOutcome::Published(None)
            }),
            post_publish: Box::new(move || {
                fc.fetch_add(1, Ordering::AcqRel);
            }),
        },
    );
    let SubmitOutcome::InFlight(j1) = first else {
        panic!("first submit on empty cache must start an in-flight build");
    };
    started_rx.recv().expect("worker entered build");

    // Second renderer on the same thread attaches without invoking `make_work`.
    let second = coord.submit(
        key,
        || cache_get(&cache, key),
        || panic!("second concurrent renderer must attach instead of building duplicate work"),
    );
    let SubmitOutcome::InFlight(j2) = second else {
        panic!("second concurrent submit must attach to the in-flight build");
    };

    // Third renderer racing from another thread also attaches to the same job.
    let coord_t3 = Arc::clone(&coord);
    let cache_t3 = Arc::clone(&cache);
    let barrier = Arc::new(Barrier::new(2));
    let b3 = Arc::clone(&barrier);
    let t3 = std::thread::spawn(move || {
        b3.wait();
        let out = coord_t3.submit(
            key,
            || cache_get(&cache_t3, key),
            || panic!("third concurrent renderer must attach instead of building duplicate work"),
        );
        match out {
            SubmitOutcome::InFlight(job) => job,
            _ => panic!("third concurrent submit must attach to the in-flight build"),
        }
    });
    barrier.wait();
    let j3 = t3.join().expect("third submitter joined");

    assert!(j1.try_take().is_none(), "renderer 1 uses general shader while build runs");
    assert!(j2.try_take().is_none(), "renderer 2 uses general shader while build runs");
    assert!(j3.try_take().is_none(), "renderer 3 uses general shader while build runs");

    release_tx.send(()).ok();

    let expected = vec![Some(10), Some(11), Some(12), Some(13), Some(14), Some(15), Some(16)];
    assert_eq!(j1.wait(), Some(expected.clone()));
    assert_eq!(j2.wait(), Some(expected.clone()));
    assert_eq!(j3.wait(), Some(expected.clone()));

    coord.detach_waiter(&j1, false);
    coord.detach_waiter(&j2, false);
    coord.detach_waiter(&j3, false);
    coord.join_if_idle();

    assert!(coord.is_idle(), "coordinator must be idle after single worker exits and joins");
    assert_eq!(compile_calls.load(Ordering::Acquire), 1, "pinned set must compile exactly once");
    assert_eq!(flush_calls.load(Ordering::Acquire), 1, "disk pipeline cache must flush once");
    assert_eq!(
        worker_ids.lock().unwrap_or_else(|e| e.into_inner()).len(),
        1,
        "only one worker build may execute",
    );

    // Later renderer hits the published cache directly without touching the worker.
    let fourth = coord.submit(
        key,
        || cache_get(&cache, key),
        || panic!("post-completion submit must hit cache"),
    );
    match fourth {
        SubmitOutcome::Hit(cached) => assert_eq!(cached, expected),
        _ => panic!("post-completion submit must return SubmitOutcome::Hit"),
    }
    assert_eq!(compile_calls.load(Ordering::Acquire), 1);
}

#[test]
fn concurrent_submit_barrier_race_compiles_once_without_deadlock() {
    const RENDERERS: usize = 8;
    let coord = Arc::new(PinnedCoordinator::<Vec<Option<usize>>>::new());
    let cache = Arc::new(Mutex::new(Option::<Vec<Option<usize>>>::None));
    let key = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let compile_calls = Arc::new(AtomicUsize::new(0));
    let worker_ids = Arc::new(Mutex::new(Vec::<ThreadId>::new()));
    let barrier = Arc::new(Barrier::new(RENDERERS));

    let mut handles = Vec::with_capacity(RENDERERS);
    for _ in 0..RENDERERS {
        let coord = Arc::clone(&coord);
        let cache = Arc::clone(&cache);
        let compile_calls = Arc::clone(&compile_calls);
        let worker_ids = Arc::clone(&worker_ids);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let cache_read = Arc::clone(&cache);
            let cache_write = Arc::clone(&cache);
            let outcome = coord.submit(
                key,
                || cache_read.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                move || PinnedWork {
                    build: Box::new(move |cancel| {
                        compile_calls.fetch_add(1, Ordering::AcqRel);
                        worker_ids
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(std::thread::current().id());
                        compile_slots(4, cancel, Some)
                    }),
                    publish: Box::new(move |value| {
                        PublishOutcome::Published(
                            cache_write.lock().unwrap_or_else(|e| e.into_inner()).replace(value),
                        )
                    }),
                    post_publish: Box::new(|| {}),
                },
            );
            match outcome {
                SubmitOutcome::Hit(v) => v,
                SubmitOutcome::InFlight(job) => {
                    let v = job.wait().expect("shared build must succeed");
                    coord.detach_waiter(&job, false);
                    v
                }
                SubmitOutcome::Unavailable => panic!("coordinator must not be unavailable"),
            }
        }));
    }

    let expected = vec![Some(0), Some(1), Some(2), Some(3)];
    for h in handles {
        assert_eq!(h.join().expect("submitter thread joined"), expected);
    }
    coord.join_if_idle();

    assert_eq!(compile_calls.load(Ordering::Acquire), 1, "8 concurrent submitters must compile once");
    assert_eq!(worker_ids.lock().unwrap_or_else(|e| e.into_inner()).len(), 1);
    assert!(coord.is_idle());
}

#[test]
fn dropping_first_waiter_keeps_shared_build_running_for_second_waiter() {
    let coord = Arc::new(PinnedCoordinator::<Vec<Option<usize>>>::new());
    let key = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let cancelled_during_build = Arc::new(AtomicBool::new(false));
    let cancel_seen = Arc::clone(&cancelled_during_build);

    let SubmitOutcome::InFlight(j1) = coord.submit(
        key,
        || None,
        move || PinnedWork {
            build: Box::new(move |cancel| {
                started_tx.send(()).ok();
                release_rx.recv().ok();
                cancel_seen.store(cancel.load(Ordering::Acquire), Ordering::Release);
                compile_slots(3, cancel, Some)
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight");
    };
    started_rx.recv().expect("worker entered build");

    let SubmitOutcome::InFlight(j2) = coord.submit(
        key,
        || None,
        || panic!("second waiter must attach to existing build"),
    ) else {
        panic!("expected shared InFlight");
    };

    // Renderer 1 drops/cancels while renderer 2 is still alive: must neither cancel nor stall.
    coord.detach_waiter(&j1, true);
    coord.join_if_idle();

    // Release the worker; renderer 2 still receives the full compiled set.
    release_tx.send(()).ok();
    assert_eq!(j2.wait(), Some(vec![Some(0), Some(1), Some(2)]));
    assert!(
        !cancelled_during_build.load(Ordering::Acquire),
        "cancelling one of two waiters must not cancel the shared build",
    );

    coord.detach_waiter(&j2, false);
    coord.join_if_idle();
    assert!(coord.is_idle());
}

#[test]
fn dropping_all_waiters_cancels_shared_build_and_joins_worker() {
    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let coord = Arc::new(PinnedCoordinator::<Vec<Option<usize>>>::new());
    let key = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let (started_tx, started_rx) = mpsc::channel();
    let built_slots = Arc::new(AtomicUsize::new(0));
    let flush_called = Arc::new(AtomicBool::new(false));
    let worker_exited = Arc::new(AtomicBool::new(false));

    let slots_w = Arc::clone(&built_slots);
    let flush_w = Arc::clone(&flush_called);
    let exited_w = Arc::clone(&worker_exited);

    let SubmitOutcome::InFlight(j1) = coord.submit(
        key,
        || None,
        move || PinnedWork {
            build: Box::new(move |cancel| {
                let _mark = ExitMark(exited_w);
                compile_slots(7, cancel, |index| {
                    slots_w.fetch_add(1, Ordering::AcqRel);
                    if index == 0 {
                        started_tx.send(()).ok();
                        while !cancel.load(Ordering::Acquire) {
                            std::thread::yield_now();
                        }
                    }
                    Some(index)
                })
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(move || {
                flush_w.store(true, Ordering::Release);
            }),
        },
    ) else {
        panic!("expected InFlight");
    };
    started_rx.recv().expect("worker entered slot 0");

    let SubmitOutcome::InFlight(j2) = coord.submit(
        key,
        || None,
        || panic!("second waiter must attach"),
    ) else {
        panic!("expected shared InFlight");
    };

    coord.detach_waiter(&j1, true);
    coord.join_if_idle();
    assert!(!worker_exited.load(Ordering::Acquire), "worker stays alive while waiter 2 remains");

    coord.detach_waiter(&j2, true);
    coord.join_if_idle();
    assert!(worker_exited.load(Ordering::Acquire), "last waiter must cancel and join worker");
    assert_eq!(built_slots.load(Ordering::Acquire), 1, "cancel must abort before slots 1..7");
    assert!(!flush_called.load(Ordering::Acquire), "cancelled build must not flush disk cache");
    assert!(coord.is_idle());
}

#[test]
fn distinct_formats_serialize_onto_single_worker_thread() {
    let coord = Arc::new(PinnedCoordinator::<Vec<Option<usize>>>::new());
    let key_a = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let key_b = PinnedKey { format: rune_gpu::TextureFormat::Rgba16Float, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let active_now = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let thread_ids = Arc::new(Mutex::new(Vec::<ThreadId>::new()));

    let a_now = Arc::clone(&active_now);
    let a_max = Arc::clone(&max_active);
    let a_ids = Arc::clone(&thread_ids);
    let SubmitOutcome::InFlight(ja) = coord.submit(
        key_a,
        || None,
        move || PinnedWork {
            build: Box::new(move |_cancel| {
                let cur = a_now.fetch_add(1, Ordering::AcqRel) + 1;
                a_max.fetch_max(cur, Ordering::AcqRel);
                a_ids.lock().unwrap_or_else(|e| e.into_inner()).push(std::thread::current().id());
                started_tx.send(()).ok();
                release_rx.recv().ok();
                a_now.fetch_sub(1, Ordering::AcqRel);
                Some(vec![Some(1)])
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight for key A");
    };
    started_rx.recv().expect("worker entered key A");

    let b_now = Arc::clone(&active_now);
    let b_max = Arc::clone(&max_active);
    let b_ids = Arc::clone(&thread_ids);
    let SubmitOutcome::InFlight(jb) = coord.submit(
        key_b,
        || None,
        move || PinnedWork {
            build: Box::new(move |_cancel| {
                let cur = b_now.fetch_add(1, Ordering::AcqRel) + 1;
                b_max.fetch_max(cur, Ordering::AcqRel);
                b_ids.lock().unwrap_or_else(|e| e.into_inner()).push(std::thread::current().id());
                b_now.fetch_sub(1, Ordering::AcqRel);
                Some(vec![Some(2)])
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight for key B");
    };

    release_tx.send(()).ok();
    assert_eq!(ja.wait(), Some(vec![Some(1)]));
    assert_eq!(jb.wait(), Some(vec![Some(2)]));

    coord.detach_waiter(&ja, false);
    coord.detach_waiter(&jb, false);
    coord.join_if_idle();

    let ids = thread_ids.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(ids.len(), 2, "both distinct formats must build");
    assert_eq!(ids[0], ids[1], "distinct formats must serialize on one worker thread");
    assert_eq!(max_active.load(Ordering::Acquire), 1, "builds must never overlap concurrently");
    assert!(coord.is_idle());
}

#[test]
fn cancelling_queued_job_drops_work_without_running_on_worker() {
    struct DropMark(Arc<AtomicBool>);
    impl Drop for DropMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let coord = Arc::new(PinnedCoordinator::<Vec<Option<usize>>>::new());
    let key_a = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let key_b = PinnedKey { format: rune_gpu::TextureFormat::Rgba16Float, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let SubmitOutcome::InFlight(ja) = coord.submit(
        key_a,
        || None,
        move || PinnedWork {
            build: Box::new(move |_cancel| {
                started_tx.send(()).ok();
                release_rx.recv().ok();
                Some(vec![Some(1)])
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight for key A");
    };
    started_rx.recv().expect("worker entered key A");

    let work_dropped = Arc::new(AtomicBool::new(false));
    let ran_b = Arc::new(AtomicBool::new(false));
    let drop_flag = Arc::clone(&work_dropped);
    let ran_flag = Arc::clone(&ran_b);
    let SubmitOutcome::InFlight(jb) = coord.submit(
        key_b,
        || None,
        move || {
            let mark = DropMark(drop_flag);
            PinnedWork {
                build: Box::new(move |_cancel| {
                    let _keep = mark;
                    ran_flag.store(true, Ordering::Release);
                    Some(vec![Some(2)])
                }),
                publish: Box::new(|_| PublishOutcome::Published(None)),
                post_publish: Box::new(|| {}),
            }
        },
    ) else {
        panic!("expected InFlight for key B");
    };

    // Cancel queued key B while key A is still running.
    coord.detach_waiter(&jb, true);
    assert!(work_dropped.load(Ordering::Acquire), "cancelled queued work must drop immediately");
    assert_eq!(jb.try_take(), Some(None), "cancelled queued job must transition to aborted");

    release_tx.send(()).ok();
    assert_eq!(ja.wait(), Some(vec![Some(1)]));
    coord.detach_waiter(&ja, false);
    coord.join_if_idle();

    assert!(!ran_b.load(Ordering::Acquire), "cancelled queued job must never execute");
    assert!(coord.is_idle());
}

#[test]
fn shared_worker_panic_aborts_active_and_queued_waiters_without_hanging() {
    let coord = Arc::new(PinnedCoordinator::<Vec<Option<usize>>>::new());
    let key_a = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let key_b = PinnedKey { format: rune_gpu::TextureFormat::Rgba16Float, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let SubmitOutcome::InFlight(j1) = coord.submit(
        key_a,
        || None,
        move || PinnedWork {
            build: Box::new(move |_cancel| {
                started_tx.send(()).ok();
                release_rx.recv().ok();
                panic!("simulated shared pinned-pipeline panic");
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight");
    };
    started_rx.recv().expect("worker started");

    let SubmitOutcome::InFlight(j2) = coord.submit(
        key_a,
        || None,
        || panic!("second waiter must attach"),
    ) else {
        panic!("expected shared InFlight");
    };
    let SubmitOutcome::InFlight(j3) = coord.submit(
        key_b,
        || None,
        || PinnedWork {
            build: Box::new(|_| Some(vec![Some(9)])),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected queued InFlight");
    };

    release_tx.send(()).ok();

    assert!(j1.wait().is_none(), "active waiter 1 must wake with None on panic");
    assert!(j2.wait().is_none(), "active waiter 2 must wake with None on panic");
    assert!(j3.wait().is_none(), "queued waiter must wake with None on worker panic");
    coord.join_if_idle();
    assert!(coord.is_idle());
}

#[test]
fn shutdown_cancels_active_and_queued_jobs_and_rejects_new_submissions() {
    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let coord = Arc::new(PinnedCoordinator::<Vec<Option<usize>>>::new());
    let key_a = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let key_b = PinnedKey { format: rune_gpu::TextureFormat::Rgba16Float, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let (started_tx, started_rx) = mpsc::channel();
    let exited = Arc::new(AtomicBool::new(false));
    let ran_b = Arc::new(AtomicBool::new(false));

    let exited_w = Arc::clone(&exited);
    let SubmitOutcome::InFlight(ja) = coord.submit(
        key_a,
        || None,
        move || PinnedWork {
            build: Box::new(move |cancel| {
                let _mark = ExitMark(exited_w);
                started_tx.send(()).ok();
                while !cancel.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                None
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight for key A");
    };
    started_rx.recv().expect("worker entered key A");

    let ran_b_w = Arc::clone(&ran_b);
    let SubmitOutcome::InFlight(jb) = coord.submit(
        key_b,
        || None,
        move || PinnedWork {
            build: Box::new(move |_| {
                ran_b_w.store(true, Ordering::Release);
                Some(vec![Some(2)])
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight for key B");
    };

    coord.shutdown_and_join();

    assert!(exited.load(Ordering::Acquire), "shutdown_and_join must join active worker");
    assert!(!ran_b.load(Ordering::Acquire), "shutdown must skip queued jobs");
    assert_eq!(ja.try_take(), Some(None), "active job must finish as aborted");
    assert_eq!(jb.try_take(), Some(None), "queued job must finish as aborted");
    assert!(coord.is_idle());

    assert!(
        matches!(
            coord.submit(key_a, || None, || panic!("shutdown coordinator must not build")),
            SubmitOutcome::Unavailable
        ),
        "submissions after shutdown must return Unavailable",
    );
}

#[test]
fn eviction_during_publish_rejects_write_aborts_waiters_and_drops_handles_outside_lock() {
    #[derive(Clone)]
    struct TrackedHandle {
        id: usize,
        coord: Weak<PinnedCoordinator<TrackedHandle>>,
        dropped_under_lock: Arc<AtomicBool>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for TrackedHandle {
        fn drop(&mut self) {
            if self.coord.upgrade().is_some_and(|c| c.state.try_lock().is_err()) {
                self.dropped_under_lock.store(true, Ordering::Release);
            }
            self.drops.fetch_add(1, Ordering::AcqRel);
        }
    }

    let coord = Arc::new(PinnedCoordinator::<TrackedHandle>::new());
    let key = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };

    let evicted = Arc::new(AtomicBool::new(false));
    let dropped_under_lock = Arc::new(AtomicBool::new(false));
    let drops = Arc::new(AtomicUsize::new(0));
    let post_publish_called = Arc::new(AtomicBool::new(false));

    let (built_tx, built_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    // 1. Race window between `DevicePipelineCache::evict` storing `evicted = true` and calling
    // `pinned_coordinator.mark_shutdown()`: worker finishes building, enters `publish` while
    // `shutdown` and `cancel` are still false, and cache rejects publication due to eviction.
    let evicted_p = Arc::clone(&evicted);
    let coord_w = Arc::downgrade(&coord);
    let under_lock_b = Arc::clone(&dropped_under_lock);
    let drops_b = Arc::clone(&drops);
    let post_p = Arc::clone(&post_publish_called);

    let SubmitOutcome::InFlight(j1) = coord.submit(
        key,
        || None,
        move || PinnedWork {
            build: Box::new(move |_cancel| {
                let handle = TrackedHandle {
                    id: 42,
                    coord: coord_w,
                    dropped_under_lock: under_lock_b,
                    drops: drops_b,
                };
                built_tx.send(()).ok();
                release_rx.recv().ok();
                Some(handle)
            }),
            publish: Box::new(move |value| {
                if evicted_p.load(Ordering::Acquire) {
                    PublishOutcome::Rejected(value)
                } else {
                    PublishOutcome::Published(None)
                }
            }),
            post_publish: Box::new(move || {
                post_p.store(true, Ordering::Release);
            }),
        },
    ) else {
        panic!("expected InFlight");
    };
    built_rx.recv().expect("worker finished build");

    let SubmitOutcome::InFlight(j2) = coord.submit(
        key,
        || None,
        || panic!("second waiter must attach to active build"),
    ) else {
        panic!("expected shared InFlight");
    };

    // Flip `evicted = true` BEFORE `mark_shutdown()`, then let the worker proceed into `publish`.
    evicted.store(true, Ordering::Release);
    release_tx.send(()).ok();

    assert!(j1.wait().is_none(), "waiter 1 must never receive evicted pipelines as success");
    assert!(j2.wait().is_none(), "waiter 2 must never receive evicted pipelines as success");
    coord.detach_waiter(&j1, false);
    coord.detach_waiter(&j2, false);
    coord.mark_shutdown();
    coord.join_if_idle();

    assert!(
        !post_publish_called.load(Ordering::Acquire),
        "rejected publish must skip post_publish (disk cache flush)",
    );
    assert!(
        !dropped_under_lock.load(Ordering::Acquire),
        "uninserted handles must drop outside coordinator state lock",
    );
    assert_eq!(
        drops.load(Ordering::Acquire),
        2,
        "both the worker's handle and rejected clone must be dropped cleanly",
    );
    assert!(coord.is_idle());

    // 2. Contrast with normal displacement (`PublishOutcome::Published(Some(old))`): old handle
    // drops outside the lock, `post_publish` runs, and waiters receive the new handle as success.
    let coord2 = Arc::new(PinnedCoordinator::<TrackedHandle>::new());
    let under_lock2 = Arc::new(AtomicBool::new(false));
    let drops2 = Arc::new(AtomicUsize::new(0));
    let post_pub2 = Arc::new(AtomicBool::new(false));

    let prior = TrackedHandle {
        id: 1,
        coord: Arc::downgrade(&coord2),
        dropped_under_lock: Arc::clone(&under_lock2),
        drops: Arc::clone(&drops2),
    };
    let cache = Arc::new(Mutex::new(Some(prior)));
    let cache_p = Arc::clone(&cache);
    let coord2_w = Arc::downgrade(&coord2);
    let under_lock2_b = Arc::clone(&under_lock2);
    let drops2_b = Arc::clone(&drops2);
    let post_pub2_p = Arc::clone(&post_pub2);

    let SubmitOutcome::InFlight(j3) = coord2.submit(
        key,
        || None,
        move || PinnedWork {
            build: Box::new(move |_cancel| {
                Some(TrackedHandle {
                    id: 2,
                    coord: coord2_w,
                    dropped_under_lock: under_lock2_b,
                    drops: drops2_b,
                })
            }),
            publish: Box::new(move |value| {
                PublishOutcome::Published(
                    cache_p.lock().unwrap_or_else(|e| e.into_inner()).replace(value),
                )
            }),
            post_publish: Box::new(move || {
                post_pub2_p.store(true, Ordering::Release);
            }),
        },
    ) else {
        panic!("expected InFlight for displaced publish");
    };

    let got = j3.wait().expect("displaced publish must still succeed for waiters");
    assert_eq!(got.id, 2);
    coord2.detach_waiter(&j3, false);
    coord2.join_if_idle();

    assert!(post_pub2.load(Ordering::Acquire), "successful displaced publish must run post_publish");
    assert!(
        !under_lock2.load(Ordering::Acquire),
        "displaced handle must drop outside coordinator state lock",
    );
    assert_eq!(drops2.load(Ordering::Acquire), 1, "displaced prior handle must drop once");
    assert!(coord2.is_idle());
}
