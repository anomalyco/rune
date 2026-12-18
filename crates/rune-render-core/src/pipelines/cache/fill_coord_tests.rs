//! Deterministic tests for gated early fill-pipeline warmup approval, shutdown wakeups, and
//! `Kind::Glyph` specialization fallback.

use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

use super::approval::build_with_glyph_fallback;
use super::{FillApprovalGuard, FillPipelineCoordinator, FillPublishOutcome, FillWork};
use crate::pipelines::cache::UberKey;

struct DropToken(Arc<AtomicBool>);

impl Drop for DropToken {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[derive(Clone)]
struct TrackedPipeline {
    id: usize,
    _token: Arc<DropToken>,
}

impl TrackedPipeline {
    fn new(id: usize, dropped: &Arc<AtomicBool>) -> Self {
        Self {
            id,
            _token: Arc::new(DropToken(Arc::clone(dropped))),
        }
    }
}

fn cache_get<T: Clone>(cache: &Arc<Mutex<HashMap<UberKey, T>>>, key: UberKey) -> Option<T> {
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
}

#[test]
fn gated_submit_overlaps_build_and_publishes_only_after_approve() {
    let coord = FillPipelineCoordinator::<usize>::new();
    let cache = Arc::new(Mutex::new(HashMap::<UberKey, usize>::new()));
    let key = UberKey::Windfoil { precompiled: false };

    let publish_calls = Arc::new(AtomicUsize::new(0));
    let post_publish_calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (published_tx, published_rx) = mpsc::channel();

    let pc = Arc::clone(&publish_calls);
    let ppc = Arc::clone(&post_publish_calls);
    let c_pub = Arc::clone(&cache);
    let guard: FillApprovalGuard = coord
        .submit_gated(
            key,
            || cache_get(&cache, key),
            move || FillWork {
                build: Box::new(move |_cancel| {
                    entered_tx.send(()).expect("signal build entry");
                    release_rx.recv().expect("wait for build release");
                    Some(42)
                }),
                publish: Box::new(move |val| {
                    pc.fetch_add(1, Ordering::AcqRel);
                    let prev = c_pub
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, val);
                    FillPublishOutcome::Published(prev)
                }),
                post_publish: Box::new(move || {
                    ppc.fetch_add(1, Ordering::AcqRel);
                    published_tx.send(()).expect("signal post_publish");
                }),
            },
        )
        .expect("initial gated submit must enqueue warmup");

    entered_rx
        .recv()
        .expect("worker must start build while pending");

    // Duplicate submissions for the same key deduplicate while the speculative build is pending.
    assert!(
        coord
            .submit_gated(
                key,
                || cache_get(&cache, key),
                || { panic!("duplicate gated submit must not create work") }
            )
            .is_none()
    );
    assert!(!coord.submit(
        key,
        || cache_get(&cache, key),
        || { panic!("duplicate pre-approved submit must not create work") }
    ));

    release_tx.send(()).expect("release build");
    guard.wait_until_worker_blocked_for_test();

    assert_eq!(publish_calls.load(Ordering::Acquire), 0);
    assert_eq!(post_publish_calls.load(Ordering::Acquire), 0);
    assert_eq!(cache_get(&cache, key), None);

    guard.approve();
    published_rx
        .recv()
        .expect("post_publish must run after approve");
    assert_eq!(coord.join_or_take(key), Some(42));
    assert_eq!(publish_calls.load(Ordering::Acquire), 1);
    assert_eq!(post_publish_calls.load(Ordering::Acquire), 1);
    assert_eq!(cache_get(&cache, key), Some(42));
}

#[test]
fn second_caller_submit_and_join_while_pending_waits_for_approve() {
    let coord = Arc::new(FillPipelineCoordinator::<usize>::new());
    let cache = Arc::new(Mutex::new(HashMap::<UberKey, usize>::new()));
    let key = UberKey::Windfoil { precompiled: false };

    let build_calls = Arc::new(AtomicUsize::new(0));
    let publish_calls = Arc::new(AtomicUsize::new(0));
    let post_publish_calls = Arc::new(AtomicUsize::new(0));
    let (second_submitted_tx, second_submitted_rx) = mpsc::channel();

    let bc = Arc::clone(&build_calls);
    let pc = Arc::clone(&publish_calls);
    let ppc = Arc::clone(&post_publish_calls);
    let c_pub = Arc::clone(&cache);
    let guard = coord
        .submit_gated(
            key,
            || cache_get(&cache, key),
            move || FillWork {
                build: Box::new(move |_cancel| {
                    bc.fetch_add(1, Ordering::AcqRel);
                    Some(123)
                }),
                publish: Box::new(move |val| {
                    pc.fetch_add(1, Ordering::AcqRel);
                    let prev = c_pub
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, val);
                    FillPublishOutcome::Published(prev)
                }),
                post_publish: Box::new(move || {
                    ppc.fetch_add(1, Ordering::AcqRel);
                }),
            },
        )
        .expect("initial gated submit must enqueue warmup");

    // Wait until the worker finishes `build` and is parked awaiting approval.
    guard.wait_until_worker_blocked_for_test();
    assert_eq!(build_calls.load(Ordering::Acquire), 1);
    assert_eq!(publish_calls.load(Ordering::Acquire), 0);
    assert_eq!(post_publish_calls.load(Ordering::Acquire), 0);
    assert_eq!(cache_get(&cache, key), None);

    let join_done = Arc::new(AtomicUsize::new(0));

    // First caller joins the pending slot before approval so both callers contend on it.
    let coord1 = Arc::clone(&coord);
    let done1 = Arc::clone(&join_done);
    let first_waiter = std::thread::spawn(move || {
        let got = coord1.join_or_take(key);
        done1.fetch_add(1, Ordering::AcqRel);
        got
    });

    // Second caller attempts duplicate submits for the same key while approval is still pending,
    // then blocks on `join_or_take` without corrupting the in-flight entry.
    let coord2 = Arc::clone(&coord);
    let cache2 = Arc::clone(&cache);
    let done2 = Arc::clone(&join_done);
    let second_waiter = std::thread::spawn(move || {
        assert!(
            coord2
                .submit_gated(
                    key,
                    || cache_get(&cache2, key),
                    || panic!("duplicate gated submit while pending must not create work"),
                )
                .is_none(),
            "duplicate gated submit while pending must return None",
        );
        assert!(
            !coord2.submit(
                key,
                || cache_get(&cache2, key),
                || panic!("duplicate submit while pending must not create work"),
            ),
            "duplicate pre-approved submit while pending must return false",
        );
        second_submitted_tx
            .send(())
            .expect("signal duplicate submits returned");
        let got = coord2.join_or_take(key);
        done2.fetch_add(1, Ordering::AcqRel);
        got
    });

    second_submitted_rx
        .recv()
        .expect("second caller duplicate submits must complete");
    coord.wait_for_waiters_for_test(key, 2);

    assert_eq!(
        join_done.load(Ordering::Acquire),
        0,
        "both callers must remain blocked while approval is pending",
    );
    assert_eq!(build_calls.load(Ordering::Acquire), 1);
    assert_eq!(publish_calls.load(Ordering::Acquire), 0);
    assert_eq!(post_publish_calls.load(Ordering::Acquire), 0);
    assert_eq!(cache_get(&cache, key), None);

    guard.approve();

    assert_eq!(
        first_waiter.join().expect("first waiter must not panic"),
        Some(123),
    );
    assert_eq!(
        second_waiter.join().expect("second waiter must not panic"),
        Some(123),
    );
    assert_eq!(join_done.load(Ordering::Acquire), 2);
    assert_eq!(build_calls.load(Ordering::Acquire), 1);
    assert_eq!(publish_calls.load(Ordering::Acquire), 1);
    assert_eq!(post_publish_calls.load(Ordering::Acquire), 1);
    assert_eq!(cache_get(&cache, key), Some(123));
    assert_eq!(
        coord.join_or_take(key),
        None,
        "tracking entry must be removed after waiters complete",
    );
    assert!(!coord.is_shutdown());
}

#[test]
fn gated_submit_rejected_on_drop_discards_and_allows_retry() {
    let coord = Arc::new(FillPipelineCoordinator::<TrackedPipeline>::new());
    let cache = Arc::new(Mutex::new(HashMap::<UberKey, TrackedPipeline>::new()));
    let key = UberKey::Windfoil { precompiled: false };

    let publish_calls = Arc::new(AtomicUsize::new(0));
    let post_publish_calls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));

    let pc = Arc::clone(&publish_calls);
    let ppc = Arc::clone(&post_publish_calls);
    let c_pub = Arc::clone(&cache);
    let d_flag = Arc::clone(&dropped);
    let guard = coord
        .submit_gated(
            key,
            || cache_get(&cache, key),
            move || FillWork {
                build: Box::new(move |_cancel| Some(TrackedPipeline::new(11, &d_flag))),
                publish: Box::new(move |val| {
                    pc.fetch_add(1, Ordering::AcqRel);
                    let prev = c_pub
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, val);
                    FillPublishOutcome::Published(prev)
                }),
                post_publish: Box::new(move || {
                    ppc.fetch_add(1, Ordering::AcqRel);
                }),
            },
        )
        .expect("gated submit must enqueue");

    guard.wait_until_worker_blocked_for_test();
    assert!(
        !dropped.load(Ordering::Acquire),
        "built handle must stay live until decided",
    );

    let coord_w = Arc::clone(&coord);
    let waiter = std::thread::spawn(move || coord_w.join_or_take(key));
    coord.wait_for_waiters_for_test(key, 1);

    drop(guard);

    assert!(
        waiter.join().expect("waiter must not panic").is_none(),
        "rejected speculative warmup must return None",
    );
    assert!(
        dropped.load(Ordering::Acquire),
        "rejected pipeline handle must be dropped",
    );
    assert_eq!(publish_calls.load(Ordering::Acquire), 0);
    assert_eq!(post_publish_calls.load(Ordering::Acquire), 0);
    assert!(cache_get(&cache, key).is_none());

    // A later submission for the same key succeeds and publishes cleanly.
    let retry_dropped = Arc::new(AtomicBool::new(false));
    let rd = Arc::clone(&retry_dropped);
    let pc2 = Arc::clone(&publish_calls);
    let ppc2 = Arc::clone(&post_publish_calls);
    let c_pub2 = Arc::clone(&cache);
    let guard2 = coord
        .submit_gated(
            key,
            || cache_get(&cache, key),
            move || FillWork {
                build: Box::new(move |_cancel| Some(TrackedPipeline::new(84, &rd))),
                publish: Box::new(move |val| {
                    pc2.fetch_add(1, Ordering::AcqRel);
                    let prev = c_pub2
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, val);
                    FillPublishOutcome::Published(prev)
                }),
                post_publish: Box::new(move || {
                    ppc2.fetch_add(1, Ordering::AcqRel);
                }),
            },
        )
        .expect("retry after rejection must enqueue");
    guard2.approve();

    assert_eq!(coord.join_or_take(key).map(|v| v.id), Some(84));
    assert_eq!(cache_get(&cache, key).map(|v| v.id), Some(84));
    assert_eq!(publish_calls.load(Ordering::Acquire), 1);
    assert_eq!(post_publish_calls.load(Ordering::Acquire), 1);
    assert!(!retry_dropped.load(Ordering::Acquire));
}

#[test]
fn gated_submit_dropped_while_queued_skips_build() {
    let coord = FillPipelineCoordinator::<usize>::new();
    let key_a = UberKey::Windfoil { precompiled: false };
    let key_b = UberKey::Classic { precompiled: false };

    let (a_started_tx, a_started_rx) = mpsc::channel();
    let (a_release_tx, a_release_rx) = mpsc::channel();
    assert!(coord.submit(
        key_a,
        || None,
        move || FillWork {
            build: Box::new(move |_| {
                a_started_tx.send(()).expect("key_a started");
                a_release_rx.recv().expect("key_a released");
                Some(1)
            }),
            publish: Box::new(|_| FillPublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ));
    a_started_rx.recv().expect("worker busy on key_a");

    let b_builds = Arc::new(AtomicUsize::new(0));
    let bb = Arc::clone(&b_builds);
    let guard_b = coord
        .submit_gated(
            key_b,
            || None,
            move || FillWork {
                build: Box::new(move |_| {
                    bb.fetch_add(1, Ordering::AcqRel);
                    Some(2)
                }),
                publish: Box::new(|_| FillPublishOutcome::Published(None)),
                post_publish: Box::new(|| {}),
            },
        )
        .expect("key_b queued behind key_a");

    drop(guard_b);
    a_release_tx.send(()).expect("release key_a");
    assert_eq!(coord.join_or_take(key_a), Some(1));
    assert_eq!(coord.join_or_take(key_b), None);
    assert_eq!(
        b_builds.load(Ordering::Acquire),
        0,
        "already-rejected queued warmup must skip build",
    );
}

#[test]
fn gated_submit_approved_before_build_finishes_publishes_without_blocking() {
    let coord = FillPipelineCoordinator::<usize>::new();
    let cache = Arc::new(Mutex::new(HashMap::<UberKey, usize>::new()));
    let key = UberKey::Windfoil { precompiled: false };

    let publish_calls = Arc::new(AtomicUsize::new(0));
    let post_publish_calls = Arc::new(AtomicUsize::new(0));
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let pc = Arc::clone(&publish_calls);
    let ppc = Arc::clone(&post_publish_calls);
    let c_pub = Arc::clone(&cache);
    let guard = coord
        .submit_gated(
            key,
            || cache_get(&cache, key),
            move || FillWork {
                build: Box::new(move |_cancel| {
                    entered_tx.send(()).expect("entered build");
                    release_rx.recv().expect("released build");
                    Some(77)
                }),
                publish: Box::new(move |val| {
                    pc.fetch_add(1, Ordering::AcqRel);
                    let prev = c_pub
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(key, val);
                    FillPublishOutcome::Published(prev)
                }),
                post_publish: Box::new(move || {
                    ppc.fetch_add(1, Ordering::AcqRel);
                }),
            },
        )
        .expect("gated submit must enqueue");

    entered_rx.recv().expect("worker entered build");
    guard.approve();
    release_tx.send(()).expect("release build");

    assert_eq!(coord.join_or_take(key), Some(77));
    assert_eq!(cache_get(&cache, key), Some(77));
    assert_eq!(publish_calls.load(Ordering::Acquire), 1);
    assert_eq!(post_publish_calls.load(Ordering::Acquire), 1);
}

#[test]
fn shutdown_and_drop_wake_worker_blocked_on_pending_approval() {
    let key = UberKey::Windfoil { precompiled: false };

    // Case 1: explicit `mark_shutdown()` wakes worker and waiter while guard remains pending.
    let coord = Arc::new(FillPipelineCoordinator::<TrackedPipeline>::new());
    let publish_calls = Arc::new(AtomicUsize::new(0));
    let dropped = Arc::new(AtomicBool::new(false));
    let pc = Arc::clone(&publish_calls);
    let d_flag = Arc::clone(&dropped);
    let guard = coord
        .submit_gated(
            key,
            || None,
            move || FillWork {
                build: Box::new(move |_| Some(TrackedPipeline::new(5, &d_flag))),
                publish: Box::new(move |v| {
                    pc.fetch_add(1, Ordering::AcqRel);
                    FillPublishOutcome::Published(Some(v))
                }),
                post_publish: Box::new(|| {}),
            },
        )
        .expect("gated submit must enqueue");

    guard.wait_until_worker_blocked_for_test();
    let coord_w = Arc::clone(&coord);
    let waiter = std::thread::spawn(move || coord_w.join_or_take(key));
    coord.wait_for_waiters_for_test(key, 1);

    coord.mark_shutdown();
    assert!(waiter.join().expect("waiter must not panic").is_none());
    coord.shutdown_and_join();
    assert!(dropped.load(Ordering::Acquire));
    assert_eq!(publish_calls.load(Ordering::Acquire), 0);
    // Dropping the guard after shutdown is a safe no-op.
    drop(guard);

    // Case 2: `Drop` joins a worker blocked on pending approval without hanging.
    let coord2 = FillPipelineCoordinator::<usize>::new();
    let publish_calls2 = Arc::new(AtomicUsize::new(0));
    let pc2 = Arc::clone(&publish_calls2);
    let guard2 = coord2
        .submit_gated(
            key,
            || None,
            move || FillWork {
                build: Box::new(|_| Some(9)),
                publish: Box::new(move |v| {
                    pc2.fetch_add(1, Ordering::AcqRel);
                    FillPublishOutcome::Published(Some(v))
                }),
                post_publish: Box::new(|| {}),
            },
        )
        .expect("second gated submit must enqueue");

    guard2.wait_until_worker_blocked_for_test();
    drop(coord2);
    assert_eq!(publish_calls2.load(Ordering::Acquire), 0);
    // Approving a stale guard after coordinator teardown is also a safe no-op.
    guard2.approve();
}

#[test]
fn gated_submit_returns_none_when_cached_or_shutdown() {
    let coord = FillPipelineCoordinator::<usize>::new();
    let key = UberKey::Windfoil { precompiled: false };
    assert!(
        coord
            .submit_gated(
                key,
                || Some(12),
                || { panic!("cached hit must not create work") }
            )
            .is_none()
    );

    coord.mark_shutdown();
    assert!(
        coord
            .submit_gated(
                key,
                || None,
                || { panic!("shutdown coordinator must not create work") }
            )
            .is_none()
    );
}

#[test]
fn glyph_fallback_prefers_specialized_and_honors_cancel() {
    let cancel = AtomicBool::new(false);

    // Specialized succeeds: general fallback never runs.
    let mut general_ran = false;
    let res = build_with_glyph_fallback(
        &cancel,
        Some("glyph wgsl".to_owned()),
        |src| -> Result<usize, &'static str> {
            assert_eq!(src, "glyph wgsl");
            Ok(10)
        },
        || {
            general_ran = true;
            Ok(99)
        },
    );
    assert_eq!(res, Some(10));
    assert!(!general_ran);

    // Specialized returns Err while uncancelled: falls back to general.
    let mut general_ran = false;
    let res = build_with_glyph_fallback(
        &cancel,
        Some("glyph wgsl".to_owned()),
        |_| -> Result<usize, &'static str> { Err("rejected") },
        || {
            general_ran = true;
            Ok(20)
        },
    );
    assert_eq!(res, Some(20));
    assert!(general_ran);

    // Specialized unavailable (`None`) while uncancelled: falls back to general.
    let mut general_ran = false;
    let res = build_with_glyph_fallback(
        &cancel,
        None,
        |_| -> Result<usize, &'static str> { panic!("must not call specialized when None") },
        || {
            general_ran = true;
            Ok(30)
        },
    );
    assert_eq!(res, Some(30));
    assert!(general_ran);

    // Both specialized and general fail: returns None.
    let res = build_with_glyph_fallback(
        &cancel,
        Some("glyph wgsl".to_owned()),
        |_| -> Result<usize, &'static str> { Err("spec err") },
        || Err("gen err"),
    );
    assert_eq!(res, None);

    // Cancelled during specialized attempt: skips general fallback.
    let cancel_mid = AtomicBool::new(false);
    let mut general_ran = false;
    let res = build_with_glyph_fallback(
        &cancel_mid,
        Some("glyph wgsl".to_owned()),
        |_| -> Result<usize, &'static str> {
            cancel_mid.store(true, Ordering::Release);
            Err("aborted")
        },
        || {
            general_ran = true;
            Ok(40)
        },
    );
    assert_eq!(res, None);
    assert!(!general_ran);

    // Already cancelled before start: neither closure runs.
    let cancel_pre = AtomicBool::new(true);
    let mut spec_ran = false;
    let mut general_ran = false;
    let res = build_with_glyph_fallback(
        &cancel_pre,
        Some("glyph wgsl".to_owned()),
        |_| -> Result<usize, &'static str> {
            spec_ran = true;
            Ok(50)
        },
        || {
            general_ran = true;
            Ok(60)
        },
    );
    assert_eq!(res, None);
    assert!(!spec_ran);
    assert!(!general_ran);
}

#[test]
fn distinct_uber_keys_deduplicate_and_join_independently() {
    let coord = FillPipelineCoordinator::<usize>::new();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let keys = [
        (UberKey::Windfoil { precompiled: false }, 10usize),
        (UberKey::Windfoil { precompiled: true }, 20usize),
        (UberKey::Classic { precompiled: false }, 30usize),
        (UberKey::Classic { precompiled: true }, 40usize),
    ];

    assert!(coord.submit(
        keys[0].0,
        || None,
        move || FillWork {
            build: Box::new(move |_cancel| {
                entered_tx.send(()).expect("entered first build");
                release_rx.recv().expect("released first build");
                Some(10)
            }),
            publish: Box::new(|_| FillPublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ));
    entered_rx.recv().expect("worker started first build");

    assert!(!coord.submit(keys[0].0, || None, || panic!("duplicate active key")));
    for &(key, val) in &keys[1..] {
        assert!(coord.submit(
            key,
            || None,
            move || FillWork {
                build: Box::new(move |_cancel| Some(val)),
                publish: Box::new(|_| FillPublishOutcome::Published(None)),
                post_publish: Box::new(|| {}),
            },
        ));
        assert!(!coord.submit(key, || None, || panic!("duplicate queued key")));
    }

    release_tx.send(()).expect("release first build");
    for &(key, val) in &keys {
        assert_eq!(coord.join_or_take(key), Some(val));
        assert_eq!(coord.join_or_take(key), None);
    }
    coord.shutdown_and_join();
}
