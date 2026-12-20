use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::{Cx, El, Env, RetainedRegion, Runtime, col, text};

fn find_live<'a>(els: &'a [crate::ElementInfo], key: &str) -> Option<&'a crate::ElementInfo> {
    els.iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn run_on_worker<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::thread::spawn(f).join().expect("worker thread panicked")
    }
    #[cfg(target_arch = "wasm32")]
    {
        f()
    }
}

struct MoveState {
    moved: bool,
    pinned_token: bool,
    value: Arc<AtomicUsize>,
    inject_once: Arc<AtomicBool>,
    region: RetainedRegion,
    root_views: Arc<AtomicUsize>,
}

fn move_view(s: &MoveState, _: &mut Cx<MoveState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let slot = s
        .region
        .view("slot", |st: &MoveState, _| {
            let seen = st.value.load(Ordering::Acquire);
            if st.inject_once.swap(false, Ordering::AcqRel) {
                let tok = if st.pinned_token {
                    st.region.mount_token().expect("region mounted before commit_staged")
                } else {
                    st.region.token()
                };
                let val = Arc::clone(&st.value);
                let accepted = run_on_worker(move || {
                    val.store(99, Ordering::Release);
                    tok.invalidate()
                });
                assert!(accepted, "mid-build worker invalidation must be accepted");
            }
            text(format!("v={seen}")).key("slot-txt").size(200.0, 30.0)
        })
        .size(200.0, 30.0);
    let wrap_key = if s.moved { "wrap-b" } else { "wrap-a" };
    col()
        .size(200.0, 60.0)
        .child(col().key(wrap_key).size(200.0, 30.0).child(slot))
}

#[test]
fn mid_build_worker_invalidation_survives_same_window_move_matrix() {
    for path_changed in [false, true] {
        for pinned_token in [false, true] {
            let value = Arc::new(AtomicUsize::new(1));
            let inject_once = Arc::new(AtomicBool::new(false));
            let root_views = Arc::new(AtomicUsize::new(0));
            let mut rt = Runtime::new(
                MoveState {
                    moved: false,
                    pinned_token,
                    value: Arc::clone(&value),
                    inject_once: Arc::clone(&inject_once),
                    region: RetainedRegion::new(),
                    root_views: Arc::clone(&root_views),
                },
                move_view,
                (200.0, 60.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            assert!(rt.state.region.is_mounted());
            assert_eq!(rt.state.region.generation(), 1);
            assert_eq!(
                find_live(&rt.elements(), "slot-txt").and_then(|e| e.text.as_deref()),
                Some("v=1"),
                "path_changed={path_changed}, pinned_token={pinned_token}",
            );

            inject_once.store(true, Ordering::Release);
            rt.update(|s, tx| {
                s.moved = path_changed;
                tx.instant();
            });
            rt.frame(1.0 / 60.0);
            assert!(!inject_once.load(Ordering::Acquire), "builder must have injected");
            assert_eq!(
                rt.state.region.generation(),
                if path_changed { 3 } else { 1 },
                "path_changed={path_changed}, pinned_token={pinned_token}",
            );
            assert_eq!(
                find_live(&rt.elements(), "slot-txt").and_then(|e| e.text.as_deref()),
                Some("v=1"),
                "path_changed={path_changed}, pinned_token={pinned_token}",
            );
            assert!(
                rt.stale(),
                "accepted mid-build invalidation must survive commit_staged \
                 (path_changed={path_changed}, pinned_token={pinned_token})",
            );

            let views_before = root_views.load(Ordering::Relaxed);
            rt.frame(1.0 / 60.0);
            assert_eq!(root_views.load(Ordering::Relaxed), views_before);
            let stats = rt.retained_stats();
            assert_eq!(
                stats.splices, 1,
                "path_changed={path_changed}, pinned_token={pinned_token}",
            );
            assert_eq!(
                stats.stale_dropped, 0,
                "path_changed={path_changed}, pinned_token={pinned_token}",
            );
            assert_eq!(
                find_live(&rt.elements(), "slot-txt").and_then(|e| e.text.as_deref()),
                Some("v=99"),
                "path_changed={path_changed}, pinned_token={pinned_token}",
            );
        }
    }
}

#[test]
fn pinned_mount_token_expires_and_on_unmount_fires_once_on_same_window_move() {
    let mut rt = Runtime::new(
        MoveState {
            moved: false,
            pinned_token: true,
            value: Arc::new(AtomicUsize::new(1)),
            inject_once: Arc::new(AtomicBool::new(false)),
            region: RetainedRegion::new(),
            root_views: Arc::new(AtomicUsize::new(0)),
        },
        move_view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.region.generation(), 1);

    let prev = rt.state.region.mount_token().expect("mounted");
    assert!(prev.is_live());
    assert_eq!(prev.key().map(|k| k.generation()), Some(1));

    let unmounted = Arc::new(AtomicUsize::new(0));
    let u = Arc::clone(&unmounted);
    let sub = rt
        .state
        .region
        .on_unmount(move || {
            u.fetch_add(1, Ordering::Relaxed);
        })
        .expect("on_unmount armed");
    assert!(sub.is_active());

    rt.update(|s, tx| {
        s.moved = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    assert!(rt.state.region.is_mounted());
    assert_eq!(rt.state.region.generation(), 3);
    assert!(!prev.is_live());
    assert!(prev.key().is_none());
    assert!(prev.run_if_live(|| ()).is_none());
    assert!(!prev.invalidate());
    assert!(!rt.stale());
    assert!(!sub.is_active());
    assert_eq!(unmounted.load(Ordering::Relaxed), 1);

    // Follow-up same-path rebuild and idle frame must not re-fire cleanup or revive `prev`.
    rt.update(|_, tx| tx.instant());
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(unmounted.load(Ordering::Relaxed), 1);
    assert!(!prev.is_live());
    assert!(!prev.invalidate());
    assert!(!rt.stale());
    assert_eq!(rt.retained_stats().stale_dropped, 0);
}

struct OrderState {
    moved_a: bool,
    region_b: RetainedRegion,
    region_a: RetainedRegion,
    val_a: Arc<AtomicUsize>,
    val_b: Arc<AtomicUsize>,
    b_builds: Arc<AtomicUsize>,
    inject_once: Arc<AtomicBool>,
    root_views: Arc<AtomicUsize>,
}

fn order_view(s: &OrderState, _: &mut Cx<OrderState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    // Place `region_b` ahead of `region_a` in tree/staged order (and allocate its id first) so
    // invalidating A before B only splices as `[A, B]` when rebinding preserves A's `seq`.
    let slot_b = s
        .region_b
        .view("slot-b", |st: &OrderState, _| {
            st.b_builds.fetch_add(1, Ordering::Release);
            let seen = st.val_b.load(Ordering::Acquire);
            text(format!("b={seen}")).key("txt-b").size(200.0, 30.0)
        })
        .size(200.0, 30.0);
    let slot_a = s
        .region_a
        .view("slot-a", |st: &OrderState, _| {
            let seen = st.val_a.load(Ordering::Acquire);
            if st.inject_once.swap(false, Ordering::AcqRel) {
                assert_eq!(
                    st.b_builds.load(Ordering::Acquire),
                    2,
                    "region B must already have built on the moving frame",
                );
                let tok_a = st.region_a.mount_token().expect("A mounted before commit_staged");
                let tok_b = st.region_b.mount_token().expect("B mounted before commit_staged");
                let va = Arc::clone(&st.val_a);
                let vb = Arc::clone(&st.val_b);
                let (ok_a, ok_b) = run_on_worker(move || {
                    va.store(10, Ordering::Release);
                    vb.store(20, Ordering::Release);
                    (tok_a.invalidate(), tok_b.invalidate())
                });
                assert!(ok_a && ok_b);
            }
            text(format!("a={seen}")).key("txt-a").size(200.0, 30.0)
        })
        .size(200.0, 30.0);
    let wrap_a = if s.moved_a { "wrap-a2" } else { "wrap-a1" };
    col()
        .size(200.0, 80.0)
        .child(slot_b)
        .child(col().key(wrap_a).size(200.0, 30.0).child(slot_a))
}

#[test]
fn rebind_preserves_deterministic_ingress_seq_order_across_move() {
    let region_b = RetainedRegion::new();
    let region_a = RetainedRegion::new();
    let id_b = region_b.id();
    let id_a = region_a.id();
    assert!(id_b < id_a);

    let inject_once = Arc::new(AtomicBool::new(false));
    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        OrderState {
            moved_a: false,
            region_b,
            region_a,
            val_a: Arc::new(AtomicUsize::new(1)),
            val_b: Arc::new(AtomicUsize::new(2)),
            b_builds: Arc::new(AtomicUsize::new(0)),
            inject_once: Arc::clone(&inject_once),
            root_views: Arc::clone(&root_views),
        },
        order_view,
        (200.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.region_a.generation(), 1);
    assert_eq!(rt.state.region_b.generation(), 1);

    inject_once.store(true, Ordering::Release);
    rt.update(|s, tx| {
        s.moved_a = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(!inject_once.load(Ordering::Acquire));
    assert_eq!(rt.state.region_a.generation(), 3);
    assert_eq!(rt.state.region_b.generation(), 1);
    assert!(rt.stale());

    let views_before = root_views.load(Ordering::Relaxed);
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), views_before);
    let stats = rt.retained_stats();
    assert_eq!(stats.splices, 1);
    assert_eq!(stats.regions_rebuilt, 2);
    assert_eq!(stats.stale_dropped, 0);
    assert_eq!(rt.last_retained_splice_order(), [id_a, id_b].as_slice());
    let els = rt.elements();
    assert_eq!(find_live(&els, "txt-a").and_then(|e| e.text.as_deref()), Some("a=10"));
    assert_eq!(find_live(&els, "txt-b").and_then(|e| e.text.as_deref()), Some("b=20"));
    assert!(!rt.stale());
}

struct UnmountState {
    mounted: bool,
    inject_once: Arc<AtomicBool>,
    region: RetainedRegion,
}

fn unmount_view(s: &UnmountState, _: &mut Cx<UnmountState>) -> El {
    if !s.mounted && s.inject_once.swap(false, Ordering::AcqRel) {
        // Runs after `measure_view` calls `clear_pending` and before `commit_staged` disconnects.
        let pinned = s.region.mount_token().expect("still mounted before commit_staged");
        let unpinned = s.region.token();
        let (ok_pinned, ok_unpinned) =
            run_on_worker(move || (pinned.invalidate(), unpinned.invalidate()));
        assert!(ok_pinned && ok_unpinned);
    }
    let mut root = col().size(200.0, 60.0).child(text("sibling").key("sib").size(200.0, 20.0));
    if s.mounted {
        root = root.child(
            s.region
                .view("ephemeral", |_: &UnmountState, _| {
                    text("live").key("eph-txt").size(200.0, 30.0)
                })
                .size(200.0, 30.0),
        );
    }
    root
}

#[test]
fn mid_build_invalidation_during_logical_unmount_purges_cleanly() {
    let inject_once = Arc::new(AtomicBool::new(false));
    let mut rt = Runtime::new(
        UnmountState {
            mounted: true,
            inject_once: Arc::clone(&inject_once),
            region: RetainedRegion::new(),
        },
        unmount_view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.region.is_mounted());
    assert_eq!(rt.state.region.generation(), 1);

    let old_pinned = rt.state.region.mount_token().expect("mounted");
    let unmounted = Arc::new(AtomicUsize::new(0));
    let u = Arc::clone(&unmounted);
    let _ = rt
        .state
        .region
        .on_unmount(move || {
            u.fetch_add(1, Ordering::Relaxed);
        })
        .expect("on_unmount armed");

    inject_once.store(true, Ordering::Release);
    rt.update(|s, tx| {
        s.mounted = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    assert!(!inject_once.load(Ordering::Acquire));
    assert!(!rt.state.region.is_mounted());
    assert!(!rt.stale());
    assert_eq!(unmounted.load(Ordering::Relaxed), 1);
    assert_eq!(rt.retained_stats().mounted, 0);
    assert_eq!(rt.retained_stats().stale_dropped, 0);
    assert!(!old_pinned.is_live());
    assert!(!old_pinned.invalidate());

    // Remounting must not revive the old pinned token or replay the purged invalidation.
    rt.update(|s, tx| {
        s.mounted = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.region.is_mounted());
    assert_eq!(rt.state.region.generation(), 3);
    assert!(!old_pinned.is_live());
    assert!(old_pinned.key().is_none());
    assert!(old_pinned.run_if_live(|| ()).is_none());
    assert!(!old_pinned.invalidate());
    assert!(!rt.stale());
    assert_eq!(rt.retained_stats().splices, 0);
    assert_eq!(rt.retained_stats().stale_dropped, 0);
}
