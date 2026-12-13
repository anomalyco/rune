use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::memo::retained::MAX_CLEANUPS_PER_MOUNT;
use crate::{
    Color, Cx, El, Env, GrowthSpec, RetainedFallbackReason, RetainedRegion, Runtime, ScrollSpec,
    col, el, memo, region, row, text,
};

fn find_live<'a>(els: &'a [crate::ElementInfo], key: &str) -> Option<&'a crate::ElementInfo> {
    els.iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

struct NestedState {
    outer_val: u32,
    inner_val: u32,
    outer: RetainedRegion,
    inner: RetainedRegion,
    outer_builds: Arc<AtomicUsize>,
    inner_builds: Arc<AtomicUsize>,
    root_views: Arc<AtomicUsize>,
}

fn nested_view(s: &NestedState, _: &mut Cx<NestedState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let ob = Arc::clone(&s.outer_builds);
    let ib = Arc::clone(&s.inner_builds);
    col().size(300.0, 120.0).child(
        s.outer
            .view("outer", move |s: &NestedState, _| {
                ob.fetch_add(1, Ordering::Relaxed);
                let ib2 = Arc::clone(&ib);
                col()
                    .key("outer-body")
                    .size(300.0, 80.0)
                    .child(text(format!("o={}", s.outer_val)).key("outer-text").size(300.0, 24.0))
                    .child(
                        s.inner
                            .view("inner", move |s: &NestedState, _| {
                                ib2.fetch_add(1, Ordering::Relaxed);
                                text(format!("i={}", s.inner_val)).key("inner-text").size(300.0, 24.0)
                            })
                            .size(300.0, 32.0),
                    )
            })
            .size(300.0, 80.0),
    )
}

#[test]
fn nested_retained_region_expands_once_with_single_child() {
    let outer_builds = Arc::new(AtomicUsize::new(0));
    let inner_builds = Arc::new(AtomicUsize::new(0));
    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        NestedState {
            outer_val: 1,
            inner_val: 2,
            outer: RetainedRegion::new(),
            inner: RetainedRegion::new(),
            outer_builds: Arc::clone(&outer_builds),
            inner_builds: Arc::clone(&inner_builds),
            root_views: Arc::clone(&root_views),
        },
        nested_view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(outer_builds.load(Ordering::Relaxed), 1, "outer must expand exactly once");
    assert_eq!(inner_builds.load(Ordering::Relaxed), 1, "inner must expand exactly once");
    assert_eq!(rt.retained_stats().mounted, 2);

    let els = rt.elements();
    let outer_bodies = els
        .iter()
        .filter(|e| e.key.as_deref() == Some("outer-body") && !e.exiting)
        .count();
    let inner_texts = els
        .iter()
        .filter(|e| e.key.as_deref() == Some("inner-text") && !e.exiting)
        .count();
    assert_eq!(outer_bodies, 1, "must not push duplicate outer child");
    assert_eq!(inner_texts, 1, "must not push duplicate inner child");

    // Invalidating the inner leaf splices cleanly without running root `view()` or outer builder.
    rt.update_retained(|s, tx| {
        s.inner_val = 9;
        tx.instant();
        s.inner.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 1);
    assert_eq!(outer_builds.load(Ordering::Relaxed), 1);
    assert_eq!(inner_builds.load(Ordering::Relaxed), 2);
    assert_eq!(
        find_live(&rt.elements(), "inner-text").and_then(|e| e.text.as_deref()),
        Some("i=9")
    );

    // Invalidating the outer enclosing region falls back cleanly with `NestedRetained`.
    rt.update_retained(|s, tx| {
        s.outer_val = 5;
        tx.instant();
        s.outer.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), 2);
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(RetainedFallbackReason::NestedRetained)
    );
    assert_eq!(outer_builds.load(Ordering::Relaxed), 2);
    assert_eq!(inner_builds.load(Ordering::Relaxed), 3);
}

struct VirtualRegionState {
    row0: RetainedRegion,
    row40: RetainedRegion,
    row0_builds: Arc<AtomicUsize>,
    row40_builds: Arc<AtomicUsize>,
    root_views: Arc<AtomicUsize>,
    rows: usize,
    tick: u32,
}

fn virtual_region_view(s: &VirtualRegionState, _: &mut Cx<VirtualRegionState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let r0b = Arc::clone(&s.row0_builds);
    let r40b = Arc::clone(&s.row40_builds);
    region("vlist-wrap", || {
        col()
            .key("vp")
            .size(300.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(col().key("list").w(300.0).growth(GrowthSpec::default()).virtual_rows(
                s.rows,
                40.0,
                |_: &VirtualRegionState, i| Cow::Owned(format!("row-{i}")),
                move |s: &VirtualRegionState, i| match i {
                    0 => {
                        let b = Arc::clone(&r0b);
                        s.row0
                            .view("vr-0", move |s: &VirtualRegionState, _| {
                                b.fetch_add(1, Ordering::Relaxed);
                                text(format!("r0:{}", s.tick)).key("vr0-txt").size(300.0, 40.0)
                            })
                            .size(300.0, 40.0)
                    }
                    40 => {
                        let b = Arc::clone(&r40b);
                        s.row40
                            .view("vr-40", move |s: &VirtualRegionState, _| {
                                b.fetch_add(1, Ordering::Relaxed);
                                text(format!("r40:{}", s.tick)).key("vr40-txt").size(300.0, 40.0)
                            })
                            .size(300.0, 40.0)
                    }
                    _ => el()
                        .size(300.0, 40.0)
                        .child(text(format!("plain-{i}"))),
                },
            ))
    })
}

#[test]
fn retained_region_inside_virtual_rows_falls_back_from_remount_and_unmounts() {
    let row0_builds = Arc::new(AtomicUsize::new(0));
    let row40_builds = Arc::new(AtomicUsize::new(0));
    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        VirtualRegionState {
            row0: RetainedRegion::new(),
            row40: RetainedRegion::new(),
            row0_builds: Arc::clone(&row0_builds),
            row40_builds: Arc::clone(&row40_builds),
            root_views: Arc::clone(&root_views),
            rows: 60,
            tick: 0,
        },
        virtual_region_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.state.row0.is_mounted());
    assert!(!rt.state.row40.is_mounted());
    assert_eq!(row0_builds.load(Ordering::Relaxed), 1, "virtual row region must expand once");

    let r0_unmounted = Arc::new(AtomicUsize::new(0));
    let flag = Arc::clone(&r0_unmounted);
    let _ = rt.state.row0.on_unmount(move || {
        flag.fetch_add(1, Ordering::Relaxed);
    });
    let rebuilds_before = rt.stats.rebuilds;

    // Scroll far past row 0 to row 40: must fall back from `CommitKind::Remount` to full rebuild
    // so row 0 unmounts its subscription and row 40 expands and mounts its retained region.
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 1560.0);
        false
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    assert!(
        rt.stats.rebuilds > rebuilds_before,
        "virtual list containing RetainedRegion must fall back to full Rebuild on scroll"
    );
    assert!(!rt.state.row0.is_mounted(), "culled row 0 region must disconnect");
    assert_eq!(r0_unmounted.load(Ordering::Relaxed), 1);
    assert!(rt.state.row40.is_mounted(), "entering row 40 region must expand and mount");
    let vr40_count = rt
        .elements()
        .iter()
        .filter(|e| e.key.as_deref() == Some("vr40-txt") && !e.exiting)
        .count();
    assert_eq!(vr40_count, 1, "entering row 40 child must be expanded exactly once");
}

struct ScrolledSiblingState {
    status_tick: u32,
    status: RetainedRegion,
    root_views: Arc<AtomicUsize>,
}

fn scrolled_sibling_view(s: &ScrolledSiblingState, _: &mut Cx<ScrolledSiblingState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    col()
        .size(300.0, 240.0)
        .child(
            s.status
                .view("status", |s: &ScrolledSiblingState, _| {
                    text(format!("tick={}", s.status_tick))
                        .key("tick-txt")
                        .size(300.0, 32.0)
                })
                .size(300.0, 32.0),
        )
        .child(
            col()
                .key("transcript-vp")
                .size(300.0, 208.0)
                .scroll(ScrollSpec::default())
                .child(col().key("transcript").w(300.0).growth(GrowthSpec::default()).virtual_rows(
                    80,
                    28.0, // deliberately differs from actual 44/52 px heights
                    |_: &ScrolledSiblingState, i| Cow::Owned(format!("m-{i}")),
                    |_: &ScrolledSiblingState, i| {
                        let h = if i.is_multiple_of(2) { 44.0 } else { 52.0 };
                        el().size(300.0, h)
                            .fill(Color::WHITE)
                            .child(text(format!("msg {i}")))
                    },
                )),
        )
}

#[test]
fn scrolled_virtual_rows_anchor_does_not_jump_across_isolated_splice() {
    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        ScrolledSiblingState {
            status_tick: 0,
            status: RetainedRegion::new(),
            root_views: Arc::clone(&root_views),
        },
        scrolled_sibling_view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("transcript-vp", 600.0);
        false
    });
    for _ in 0..16 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let y0 = find_live(&rt.elements(), "transcript-vp").unwrap().scrolled[1];
    assert!(y0 > 0.0, "expected scrolled viewport, got {y0}");
    let views0 = root_views.load(Ordering::Relaxed);

    for step in 1..=8 {
        rt.update_retained(|s, tx| {
            s.status_tick = step;
            tx.instant();
            s.status.invalidate();
        });
        rt.frame(1.0 / 60.0);
        let y_now = find_live(&rt.elements(), "transcript-vp").unwrap().scrolled[1];
        assert!(
            (y_now - y0).abs() <= 0.01,
            "isolated splice step {step} shifted scrolled sibling from {y0} to {y_now}"
        );
    }
    assert_eq!(root_views.load(Ordering::Relaxed), views0);
    assert_eq!(rt.retained_stats().splices, 8);
}

struct MidBuildState {
    value: Arc<AtomicUsize>,
    inject_once: Arc<AtomicBool>,
    region: RetainedRegion,
    root_views: Arc<AtomicUsize>,
}

fn mid_build_view(s: &MidBuildState, _: &mut Cx<MidBuildState>) -> El {
    s.root_views.fetch_add(1, Ordering::Relaxed);
    let val = Arc::clone(&s.value);
    let inject = Arc::clone(&s.inject_once);
    let tok = s.region.token();
    col().size(200.0, 60.0).child(
        s.region
            .view("slot", move |_: &MidBuildState, _| {
                let seen = val.load(Ordering::Relaxed);
                if inject.swap(false, Ordering::Relaxed) {
                    // Simulate a concurrent worker publishing a newer value mid-full-rebuild
                    // after `measure_view` drained prior invalidations and before `commit_staged`.
                    val.store(99, Ordering::Relaxed);
                    let _ = tok.invalidate();
                }
                text(format!("v={seen}")).key("slot-txt").size(200.0, 30.0)
            })
            .size(200.0, 30.0),
    )
}

#[test]
fn concurrent_invalidation_arriving_mid_build_is_not_erased_by_commit_staged() {
    let value = Arc::new(AtomicUsize::new(1));
    let inject_once = Arc::new(AtomicBool::new(false));
    let root_views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        MidBuildState {
            value: Arc::clone(&value),
            inject_once: Arc::clone(&inject_once),
            region: RetainedRegion::new(),
            root_views: Arc::clone(&root_views),
        },
        mid_build_view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(
        find_live(&rt.elements(), "slot-txt").and_then(|e| e.text.as_deref()),
        Some("v=1")
    );

    // Trigger a full rebuild during which a concurrent invalidation fires mid-build.
    inject_once.store(true, Ordering::Relaxed);
    rt.update(|_, tx| {
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        find_live(&rt.elements(), "slot-txt").and_then(|e| e.text.as_deref()),
        Some("v=1")
    );
    assert!(rt.stale(), "mid-build worker invalidation must survive commit_staged");

    // Next frame drains the surviving invalidation via isolated splice (no root `view()`).
    let views_before = root_views.load(Ordering::Relaxed);
    rt.frame(1.0 / 60.0);
    assert_eq!(root_views.load(Ordering::Relaxed), views_before);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(
        find_live(&rt.elements(), "slot-txt").and_then(|e| e.text.as_deref()),
        Some("v=99")
    );
}

struct DualMemoState {
    left_label: &'static str,
    right_label: &'static str,
    left: RetainedRegion,
    right: RetainedRegion,
}

fn dual_memo_view(s: &DualMemoState, _: &mut Cx<DualMemoState>) -> El {
    row()
        .size(400.0, 40.0)
        .child(
            s.left
                .view("left", |s: &DualMemoState, _| {
                    // Both regions intentionally reuse the exact same memo id ("header") and version (1).
                    memo("header", 1u64, || {
                        el().size(200.0, 40.0)
                            .child(text(s.left_label).key("left-txt").size(200.0, 40.0))
                    })
                })
                .size(200.0, 40.0),
        )
        .child(
            s.right
                .view("right", |s: &DualMemoState, _| {
                    memo("header", 1u64, || {
                        el().size(200.0, 40.0)
                            .child(text(s.right_label).key("right-txt").size(200.0, 40.0))
                    })
                })
                .size(200.0, 40.0),
        )
}

#[test]
fn cross_region_memo_ids_are_isolated() {
    let mut rt = Runtime::new(
        DualMemoState {
            left_label: "LEFT",
            right_label: "RIGHT",
            left: RetainedRegion::new(),
            right: RetainedRegion::new(),
        },
        dual_memo_view,
        (400.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let els = rt.elements();
    assert_eq!(
        find_live(&els, "left-txt").and_then(|e| e.text.as_deref()),
        Some("LEFT"),
        "left region must keep its own memo entry"
    );
    assert_eq!(
        find_live(&els, "right-txt").and_then(|e| e.text.as_deref()),
        Some("RIGHT"),
        "right region must not collide with left region's memo id"
    );
}

struct SharedHandleState {
    label: &'static str,
    region: Arc<RetainedRegion>,
}

fn shared_handle_view(s: &SharedHandleState, _: &mut Cx<SharedHandleState>) -> El {
    col().size(200.0, 50.0).child(
        s.region
            .view("shared", |s: &SharedHandleState, _| {
                text(s.label).key("shared-txt").size(200.0, 30.0)
            })
            .size(200.0, 30.0),
    )
}

#[test]
fn cleanup_cap_dual_window_guard_and_coalesced_root_update_diagnostics() {
    let shared = Arc::new(RetainedRegion::new());
    let mut rt1 = Runtime::new(
        SharedHandleState { label: "w1", region: Arc::clone(&shared) },
        shared_handle_view,
        (200.0, 50.0),
        Env::new(true, 1.0),
    );
    rt1.frame(0.0);
    let gen1 = shared.generation();
    assert_eq!(gen1, 1);

    // Coalescing a region invalidation with a normal root `update()` does NOT inflate `fallbacks`.
    rt1.update(|s, tx| {
        s.label = "w1-root";
        tx.instant();
        s.region.invalidate();
    });
    rt1.frame(1.0 / 60.0);
    assert_eq!(rt1.retained_stats().fallbacks, 0);
    assert_eq!(
        find_live(&rt1.elements(), "shared-txt").and_then(|e| e.text.as_deref()),
        Some("w1-root")
    );

    // Mounting the same handle in a second live window keeps window 1's generation & subscriptions
    // intact (no ping-pong), while window 2 still renders the builder's subtree normally.
    let mut rt2 = Runtime::new(
        SharedHandleState { label: "w2", region: Arc::clone(&shared) },
        shared_handle_view,
        (200.0, 50.0),
        Env::new(true, 1.0),
    );
    rt2.frame(0.0);
    assert_eq!(shared.generation(), gen1, "second live window must not steal mount");
    assert_eq!(rt1.retained_stats().mounted, 1);
    assert_eq!(rt2.retained_stats().mounted, 0);
    assert_eq!(
        find_live(&rt2.elements(), "shared-txt").and_then(|e| e.text.as_deref()),
        Some("w2")
    );

    // `on_unmount` cleanups are bounded at `MAX_CLEANUPS_PER_MOUNT`.
    let fired = Arc::new(AtomicUsize::new(0));
    let mut subs = Vec::new();
    for _ in 0..MAX_CLEANUPS_PER_MOUNT {
        let f = Arc::clone(&fired);
        let sub = shared.on_unmount(move || { f.fetch_add(1, Ordering::Relaxed); });
        assert!(sub.is_some());
        subs.push(sub.unwrap());
    }
    let overflow_ran = Arc::new(AtomicBool::new(false));
    let ov = Arc::clone(&overflow_ran);
    assert!(
        shared.on_unmount(move || { ov.store(true, Ordering::Relaxed); }).is_none(),
        "cleanups past MAX_CLEANUPS_PER_MOUNT must be rejected"
    );
    assert!(!overflow_ran.load(Ordering::Relaxed));
    assert!(subs.pop().unwrap().cancel());
    let f = Arc::clone(&fired);
    assert!(shared.on_unmount(move || { f.fetch_add(1, Ordering::Relaxed); }).is_some());

    // Dropping window 1 disconnects cleanly and lets window 2 adopt on its next full rebuild.
    drop(rt1);
    assert_eq!(fired.load(Ordering::Relaxed), MAX_CLEANUPS_PER_MOUNT);
    assert_eq!(shared.live_subscriptions(), 0);
    rt2.update(|_, tx| tx.instant());
    rt2.frame(1.0 / 60.0);
    assert_eq!(rt2.retained_stats().mounted, 1);
    assert!(shared.generation() > gen1 && shared.generation() & 1 == 1);
}

#[test]
fn nested_region_preserves_first_read_selector_order_across_misses_and_hits() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use crate::{Selector, Tracked};

    let items = Rc::new(Tracked::new(RefCell::new(vec![42u32])));
    let idx = Rc::new(Tracked::new(Cell::new(0usize)));
    let tail = Rc::new(Tracked::new(Cell::new(1u32)));

    // Allocate `item` BEFORE `valid` so `item.id() < valid.id()`.
    let it_ref = Rc::clone(&items);
    let idx_item = Rc::clone(&idx);
    let item = Selector::computed_named("nested-item", move || {
        let i = idx_item.get();
        it_ref.borrow()[i]
    });

    let it_len = Rc::clone(&items);
    let idx_valid = Rc::clone(&idx);
    let valid = Selector::computed_named("nested-valid", move || {
        idx_valid.get() < it_len.borrow().len()
    });
    assert!(item.id() < valid.id());

    let t_ref = Rc::clone(&tail);
    let after = Selector::computed_named("nested-after", move || t_ref.get());

    let run = |cache: super::MemoCache| {
        let guard = super::derived_tests::scope(cache);
        let built = region("outer-guard", || {
            if *valid.read() {
                let inner = region("inner-guarded", || el().w(*item.read() as f32));
                el().child(inner).h(*after.read() as f32)
            } else {
                el().h(*after.read() as f32)
            }
        });
        (guard.finish().0, built)
    };

    // Cold build: outer must record `[valid, item, after]`, never `[item, valid, after]`.
    let (mut cache, _) = run(super::MemoCache::default());
    assert_eq!(cache.builds, 2);
    assert_eq!(item.evaluations(), 1);

    // Mutate `after` so `outer` rebuilds while `inner` hits cache: `[valid, item, after]` order
    // must still hold after a warm inner-region hit.
    tail.set(2);
    Tracked::touch(&tail);
    let (next, _) = run(cache);
    cache = next;
    assert_eq!(cache.builds, 3, "outer rebuilds while inner stays cached");
    assert_eq!(item.evaluations(), 1);

    // Move index out of bounds: `outer` must validate `valid` BEFORE `item`, short-circuit when
    // `valid` flips `true -> false`, and rebuild without evaluating `item` (no OOB panic!).
    idx.set(1);
    Tracked::touch(&idx);
    let (next, _) = run(cache);
    cache = next;
    assert_eq!(cache.builds, 4);
    assert_eq!(item.evaluations(), 1, "guarded inner selector must not run after guard turns false");

    // Same ordering check through an intervening plain `memo`.
    items.borrow_mut().push(84);
    Tracked::touch(&items);
    let run_with_memo = |cache: super::MemoCache| {
        let guard = super::derived_tests::scope(cache);
        let built = region("outer-memo-guard", || {
            if *valid.read() {
                let mid = memo("mid-wrap", 1u64, || {
                    region("inner-under-memo", || el().w(*item.read() as f32))
                });
                el().child(mid)
            } else {
                el()
            }
        });
        (guard.finish().0, built)
    };
    let (cache, _) = run_with_memo(cache);
    assert_eq!(item.evaluations(), 2);
    idx.set(2);
    Tracked::touch(&idx);
    let _ = run_with_memo(cache);
    assert_eq!(item.evaluations(), 2, "guard must still precede inner selector under plain memo");
}

struct DualClickState {
    count: u32,
    region: Arc<RetainedRegion>,
}

fn dual_click_view(s: &DualClickState, _: &mut Cx<DualClickState>) -> El {
    col().size(200.0, 60.0).child(
        s.region
            .view("shared-bar", |s: &DualClickState, _| {
                el().key("shared-btn")
                    .size(160.0, 32.0)
                    .fill(Color::WHITE)
                    .on_press(|s: &mut DualClickState, tx: &mut crate::Tx| {
                        s.count += 1;
                        tx.instant();
                        tx.retained_only(s.region.token());
                    })
                    .child(text(format!("n={}", s.count)).key("shared-count"))
            })
            .size(200.0, 40.0),
    )
}

#[test]
fn dual_window_retained_only_and_update_retained_redraw_second_window() {
    let shared = Arc::new(RetainedRegion::new());
    let mut rt1 = Runtime::new(
        DualClickState { count: 0, region: Arc::clone(&shared) },
        dual_click_view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    let mut rt2 = Runtime::new(
        DualClickState { count: 0, region: Arc::clone(&shared) },
        dual_click_view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt1.frame(0.0);
    rt2.frame(0.0);
    assert_eq!(rt1.retained_stats().mounted, 1);
    assert_eq!(rt2.retained_stats().mounted, 0, "window 1 owns the single mount");

    // Clicking a `retained_only` button in Window 2 must NOT drop Window 2's redraw.
    rt2.click("shared-btn");
    rt2.frame(1.0 / 60.0);
    assert_eq!(
        find_live(&rt2.elements(), "shared-count").and_then(|e| e.text.as_deref()),
        Some("n=1"),
        "window 2 must fall back to full rebuild and redraw after retained_only click"
    );
    // Window 1's sink was also invalidated by latching the token.
    assert!(rt1.stale());
    rt1.frame(1.0 / 60.0);

    // Calling `update_retained` in Window 2 (which does not own `shared`) must also dirty and redraw Window 2.
    let stale2 = rt2.update_retained(|s, tx| {
        s.count = 5;
        tx.instant();
        let _ = s.region.invalidate();
    });
    assert!(stale2);
    rt2.frame(1.0 / 60.0);
    assert_eq!(
        find_live(&rt2.elements(), "shared-count").and_then(|e| e.text.as_deref()),
        Some("n=5"),
        "window 2 must redraw after update_retained when region is owned by window 1"
    );
}

struct PortalRegionState {
    open: bool,
    label: &'static str,
    pop_region: RetainedRegion,
    builds: Arc<AtomicUsize>,
}

const TEST_POPOVERS: crate::OverlayTarget = crate::OverlayTarget::new("test-popovers");

fn portal_region_view(s: &PortalRegionState, _: &mut Cx<PortalRegionState>) -> El {
    let builds = Arc::clone(&s.builds);
    let mut trigger = el().key("trigger").size(80.0, 28.0);
    if s.open {
        trigger = trigger.portal(
            TEST_POPOVERS,
            s.pop_region
                .view("pop-region", move |s: &PortalRegionState, _| {
                    builds.fetch_add(1, Ordering::Relaxed);
                    text(format!("pop:{}", s.label))
                        .key("pop-txt")
                        .size(120.0, 24.0)
                })
                .size(120.0, 24.0),
        );
    }
    col()
        .size(300.0, 200.0)
        .child(trigger)
        .child(el().key("pop-layer").size(300.0, 200.0).overlay_target(TEST_POPOVERS))
}

#[test]
fn retained_region_inside_el_portal_expands_mounts_at_portal_path_and_updates() {
    let builds = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        PortalRegionState {
            open: true,
            label: "v1",
            pop_region: RetainedRegion::new(),
            builds: Arc::clone(&builds),
        },
        portal_region_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert_eq!(builds.load(Ordering::Relaxed), 1, "portal retained builder must run once");
    assert!(rt.state.pop_region.is_mounted(), "portal retained region must be mounted");
    let els = rt.elements();
    let host = find_live(&els, "pop-region").expect("portal retained host mounted");
    assert!(
        host.path.contains("/#p") && host.path.ends_with("/pop-region"),
        "expected resolved portal path ending in /pop-region, got {}",
        host.path
    );
    assert_eq!(
        find_live(&els, "pop-txt").and_then(|e| e.text.as_deref()),
        Some("pop:v1"),
        "portal retained child content must not be blank"
    );

    // Invalidating a portal-root retained region falls back cleanly and updates rendered content.
    let unmounted = Arc::new(AtomicUsize::new(0));
    let u = Arc::clone(&unmounted);
    let _ = rt.state.pop_region.on_unmount(move || {
        u.fetch_add(1, Ordering::Relaxed);
    });
    rt.update_retained(|s, tx| {
        s.label = "v2";
        tx.instant();
        let _ = s.pop_region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        find_live(&rt.elements(), "pop-txt").and_then(|e| e.text.as_deref()),
        Some("pop:v2")
    );
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(RetainedFallbackReason::UnsupportedSubtree)
    );
    assert_eq!(unmounted.load(Ordering::Relaxed), 0, "same portal path keeps mount generation");

    // Closing the portal disconnects the mounted region immediately.
    rt.update(|s, tx| {
        s.open = false;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.pop_region.is_mounted());
    assert_eq!(unmounted.load(Ordering::Relaxed), 1);
}

#[test]
fn cloned_and_moved_prebuilt_retained_region_mounts_without_virtual_rows() {
    use std::cell::Cell;

    struct State {
        show_cached: bool,
        use_moved: bool,
        tick: u32,
        cached_region: RetainedRegion,
        moved_region: RetainedRegion,
        cached: El,
        moved: Cell<Option<El>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(240.0, 120.0);
        if s.show_cached {
            root = root.child(s.cached.clone());
        }
        if s.use_moved && let Some(el) = s.moved.take() {
            root = root.child(el);
        }
        root
    }

    let cached_region = RetainedRegion::new();
    let cached = col().key("cached-wrap").size(240.0, 40.0).child(
        cached_region
            .view("pre-reg", |s: &State, _| text(format!("pre:{}", s.tick)).key("pre-txt").size(240.0, 40.0))
            .size(240.0, 40.0),
    );
    let moved_region = RetainedRegion::new();
    let moved = col().key("moved-wrap").size(240.0, 40.0).child(
        moved_region
            .view("mv-reg", |s: &State, _| text(format!("mv:{}", s.tick)).key("mv-txt").size(240.0, 40.0))
            .size(240.0, 40.0),
    );

    let mut rt = Runtime::new(
        State {
            show_cached: false,
            use_moved: false,
            tick: 0,
            cached_region,
            moved_region,
            cached,
            moved: Cell::new(Some(moved)),
        },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.state.cached_region.is_mounted() && !rt.state.moved_region.is_mounted());

    // Conditional mount of a prebuilt cloned El with no other RetainedRegion in view().
    rt.update(|s, tx| { s.show_cached = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.cached_region.is_mounted(), "cloned prebuilt region must expand and mount");
    assert_eq!(find_live(&rt.elements(), "pre-txt").and_then(|e| e.text.as_deref()), Some("pre:0"));

    // Isolated splice on the mounted cloned region must succeed without rebuilding.
    let rb = rt.stats.rebuilds;
    rt.update_retained(|s, tx| { s.tick = 1; tx.instant(); let _ = s.cached_region.invalidate(); });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.rebuilds, rb, "isolated splice on prebuilt region must not rebuild");
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(find_live(&rt.elements(), "pre-txt").and_then(|e| e.text.as_deref()), Some("pre:1"));

    // Moving a prebuilt El directly into view() (no clone during commit) must also mount.
    rt.update(|s, tx| { s.show_cached = false; s.use_moved = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.cached_region.is_mounted());
    assert!(rt.state.moved_region.is_mounted(), "moved prebuilt region must expand and mount");
    assert_eq!(find_live(&rt.elements(), "mv-txt").and_then(|e| e.text.as_deref()), Some("mv:1"));
}

#[test]
fn cloned_prebuilt_retained_region_mounts_in_virtual_items_and_portal_virtual_rows() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use crate::VirtualItems;

    struct PrebuiltItems {
        version: Cell<u64>,
        keys: RefCell<Vec<String>>,
        cached_item: El,
    }
    impl VirtualItems for PrebuiltItems {
        fn version(&self) -> u64 { self.version.get() }
        fn keys(&self) -> Vec<String> { self.keys.borrow().clone() }
        fn build(&self, key: &str) -> El {
            if key == "r-item" { self.cached_item.clone() } else { el().size(200.0, 32.0).child(text(key.to_owned())) }
        }
    }

    struct State {
        tick: u32,
        open_portal: bool,
        item_region: RetainedRegion,
        portal_row_region: RetainedRegion,
        items: Rc<PrebuiltItems>,
        cached_portal_row: El,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut trigger = el().key("trigger").size(80.0, 28.0);
        if s.open_portal {
            trigger = trigger.portal(
                TEST_POPOVERS,
                col().key("pop-vp").size(200.0, 80.0).scroll(ScrollSpec::default()).child(
                    col().key("pop-list").w(200.0).growth(GrowthSpec::default()).virtual_rows(
                        4,
                        32.0,
                        |_: &State, i| Cow::Owned(format!("pr-{i}")),
                        |s: &State, i| {
                            if i == 0 { s.cached_portal_row.clone() } else { el().size(200.0, 32.0).child(text(format!("plain-{i}"))) }
                        },
                    ),
                ),
            );
        }
        col()
            .size(300.0, 200.0)
            .child(col().key("vitems").size(200.0, 80.0).virtual_items(Rc::clone(&s.items) as Rc<dyn VirtualItems>))
            .child(trigger)
            .child(el().key("pop-layer").size(300.0, 200.0).overlay_target(TEST_POPOVERS))
    }

    let item_region = RetainedRegion::new();
    let cached_item = col().size(200.0, 32.0).child(
        item_region.view("vi-reg", |s: &State, _| text(format!("vi:{}", s.tick)).key("vi-txt").size(200.0, 32.0)).size(200.0, 32.0),
    );
    let portal_row_region = RetainedRegion::new();
    let cached_portal_row = col().size(200.0, 32.0).child(
        portal_row_region.view("pv-reg", |s: &State, _| text(format!("pv:{}", s.tick)).key("pv-txt").size(200.0, 32.0)).size(200.0, 32.0),
    );
    let items = Rc::new(PrebuiltItems { version: Cell::new(1), keys: RefCell::new(vec!["plain-0".to_owned()]), cached_item });
    let mut rt = Runtime::new(
        State { tick: 0, open_portal: false, item_region, portal_row_region, items, cached_portal_row },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.state.item_region.is_mounted() && !rt.state.portal_row_region.is_mounted());

    rt.update_if(|s, tx| { s.items.keys.borrow_mut().push("r-item".to_owned()); s.items.version.set(2); tx.instant(); false });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.item_region.is_mounted(), "cloned virtual_items region must expand and mount");
    assert_eq!(find_live(&rt.elements(), "vi-txt").and_then(|e| e.text.as_deref()), Some("vi:0"));

    rt.update(|s, tx| { s.open_portal = true; tx.instant(); });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.portal_row_region.is_mounted(), "cloned RetainedRegion inside portal virtual_rows must expand and mount");
    assert_eq!(find_live(&rt.elements(), "pv-txt").and_then(|e| e.text.as_deref()), Some("pv:0"));
}
