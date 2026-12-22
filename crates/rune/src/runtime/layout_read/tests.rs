use crate::{Env, Runtime, col, el};

#[derive(Default)]
struct S { screen: Vec<[f32; 4]>, local: Vec<[f32; 4]> }

fn view(_: &S, _: &mut crate::Cx<S>) -> crate::El {
    col().w_full().h_full().padding(10.0).child(el().key("card").w(100.0).h(40.0)
        .on_layout(|s: &mut S, r| s.local.push(r))
        .on_screen_layout(|s: &mut S, r| s.screen.push(r)))
}

fn frames(rt: &mut Runtime<S>, n: usize) {
    for _ in 0..n { rt.frame(1.0 / 120.0); }
}

#[test]
fn reads_of_one_key_count_once_per_function_and_once_for_the_whole_rect() {
    use super::{LayoutRead, Same, note_read, size};
    let mut reads: Vec<LayoutRead> = Vec::new();
    for _ in 0..3 { note_read(&mut reads, "a", Some(Same::new(size))); }
    assert!(matches!(reads[..], [LayoutRead { same: Some(Same::Static(..)), .. }]), "no allocation, one dependency");
    let top = 3.0;
    note_read(&mut reads, "a", Some(Same::new(move |r: [f32; 4]| r[1] < top)));
    assert!(matches!(reads[1].same, Some(Same::Shared(_))));
    note_read(&mut reads, "b", Some(Same::new(size)));
    note_read(&mut reads, "a", None);
    note_read(&mut reads, "a", Some(Same::new(size)));
    let kept: Vec<_> = reads.iter().map(|r| (r.key.as_str(), r.same.is_some())).collect();
    assert_eq!(kept, [("a", true), ("a", true), ("b", true), ("a", false)], "a whole-rect read keeps the value reads");
}

#[test]
fn a_screen_rect_is_the_laid_out_rect_plus_the_window_origin() {
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 2.0));
    assert!(!rt.set_window_origin((400.0, 250.0)), "nothing laid out yet");
    rt.frame(0.0);
    frames(&mut rt, 4);
    assert_eq!(rt.state.local, [[10.0, 10.0, 100.0, 40.0]]);
    assert_eq!(rt.state.screen, [[410.0, 260.0, 100.0, 40.0]], "first layout, origin added");
}

#[test]
fn moving_the_window_reports_screen_rects_without_a_relayout() {
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 2.0));
    rt.set_window_origin((400.0, 250.0));
    rt.frame(0.0);
    frames(&mut rt, 4);
    let commits = rt.stats.commits;

    // A move draws a frame that delivers the new rect; on_layout hears nothing.
    assert!(rt.set_window_origin((1700.0, -80.0)), "queued, so the host draws");
    frames(&mut rt, 2);
    assert_eq!(rt.state.screen.last(), Some(&[1710.0, -70.0, 100.0, 40.0]));
    assert_eq!(rt.state.local.len(), 1, "on_layout is window points: unmoved");

    // Below half a point it waits, and the drift adds up until it counts.
    assert!(!rt.set_window_origin((1700.3, -80.0)));
    assert!(rt.set_window_origin((1700.6, -80.0)));
    frames(&mut rt, 2);
    assert_eq!(rt.state.screen.len(), 3, "{:?}", rt.state.screen);
    assert!((rt.state.screen[2][0] - 1710.6).abs() < 1e-3, "{:?}", rt.state.screen);

    // A drag's moves between two frames deliver only the latest.
    rt.set_window_origin((1800.0, 0.0));
    rt.set_window_origin((1900.0, 0.0));
    frames(&mut rt, 2);
    assert_eq!(&rt.state.screen[3..], [[1910.0, 10.0, 100.0, 40.0]]);
    assert!(rt.stats.commits > commits, "handlers changed state");

    // Settled: nothing more runs.
    let (screen, commits) = (rt.state.screen.len(), rt.stats.commits);
    frames(&mut rt, 10);
    assert_eq!((rt.state.screen.len(), rt.stats.commits), (screen, commits));
}

#[test]
fn a_window_move_with_no_screen_handler_asks_for_no_frame() {
    let mut rt = Runtime::new(S::default(), |_: &S, _: &mut crate::Cx<S>| {
        el().key("card").w(100.0).h(40.0).on_layout(|s: &mut S, r| s.local.push(r))
    }, (300.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    frames(&mut rt, 2);
    assert!(!rt.set_window_origin((50.0, 50.0)));
    assert_eq!(rt.state.local.len(), 1);
}

#[test]
fn resident_tab_switch_settles_in_one_measure_pass_without_pass2_discard() {
    use std::cell::Cell;

    use crate::{Align, Cx, El, Side, memo, row};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Tab {
        A,
        B,
        Empty,
    }

    struct TabState {
        tab: Tab,
        runs: Cell<usize>,
        memo_builds: Cell<usize>,
        seen_a: Cell<Option<[f32; 4]>>,
        seen_wide_a: Cell<Option<bool>>,
        seen_anchor_a: Cell<Option<(Side, Align)>>,
    }

    fn tab_view(s: &TabState, cx: &mut Cx<TabState>) -> El {
        s.runs.set(s.runs.get() + 1);
        match s.tab {
            Tab::A => {
                s.seen_a.set(cx.layout("header-actions-a"));
                s.seen_wide_a
                    .set(cx.layout_with("header-title-a", |r| r[2] >= 200.0));
                s.seen_anchor_a.set(cx.anchor_placement("menu-a"));
                let memo_builds = &s.memo_builds;
                let header = memo("tab-a-header", 1u8, || {
                    memo_builds.set(memo_builds.get() + 1);
                    let _ = crate::memo::layout("header-actions-a");
                    row()
                        .w_full()
                        .h(40.0)
                        .child(el().key("header-title-a").grow(1.0).h_full())
                        .child(el().key("header-actions-a").w(120.0).h_full())
                });
                col()
                    .size(600.0, 300.0)
                    .child(header)
                    .child(el().key("trigger-a").absolute(40.0, 60.0).size(80.0, 24.0))
                    .child(
                        col()
                            .key("menu-a")
                            .size(100.0, 60.0)
                            .anchored("trigger-a", Side::Bottom, Align::Start, 4.0),
                    )
            }
            Tab::B => {
                let _ = cx.layout("header-actions-b");
                col()
                    .size(600.0, 300.0)
                    .child(el().key("header-actions-b").w(90.0).h(40.0))
            }
            Tab::Empty => col().size(600.0, 300.0).child(el().key("plain").size(100.0, 40.0)),
        }
    }

    let mut rt = Runtime::new(
        TabState {
            tab: Tab::A,
            runs: Cell::new(0),
            memo_builds: Cell::new(0),
            seen_a: Cell::new(None),
            seen_wide_a: Cell::new(None),
            seen_anchor_a: Cell::new(None),
        },
        tab_view,
        (600.0, 300.0),
        Env::new(true, 1.0),
    );

    // Initial Tab A commit runs Pass 1 + Pass 2 to discover layout rects & anchor placement.
    rt.frame(0.0);
    assert!(rt.state.runs.get() >= 2);
    assert_eq!(rt.state.seen_a.get(), Some([480.0, 0.0, 120.0, 40.0]));
    assert_eq!(rt.state.seen_wide_a.get(), Some(true));
    assert_eq!(rt.state.seen_anchor_a.get(), Some((Side::Bottom, Align::Start)));

    // Switch Tab A -> Tab B: Tab A's reads become cold rather than being purged.
    rt.update(|s, tx| {
        tx.instant();
        s.tab = Tab::B;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 2);
    assert_eq!(rt.core().commit.layout_seen.cold_placement_count(), 1);

    // Switch Tab B -> Tab A: cold LayoutSeen preserves Tab A's rects & anchor placement through
    // refresh_layout_seen, so Pass 1 settles directly with 1 view run and a warm memo hit.
    let runs_before = rt.state.runs.get();
    let memo_before = rt.state.memo_builds.get();
    rt.update(|s, tx| {
        tx.instant();
        s.tab = Tab::A;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.runs.get() - runs_before,
        1,
        "resident tab return must settle in 1 measure pass"
    );
    assert_eq!(
        rt.state.memo_builds.get(),
        memo_before,
        "warm memo reading retained layout key must hit on Pass 1"
    );
    assert_eq!(rt.state.seen_a.get(), Some([480.0, 0.0, 120.0, 40.0]));
    assert_eq!(rt.state.seen_wide_a.get(), Some(true));
    assert_eq!(rt.state.seen_anchor_a.get(), Some((Side::Bottom, Align::Start)));

    // Switch Tab A -> Tab Empty (zero layout reads): cold keys must NOT be wiped.
    rt.update(|s, tx| {
        tx.instant();
        s.tab = Tab::Empty;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.core().commit.layout_seen.is_empty());
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 3);
    assert_eq!(rt.core().commit.layout_seen.cold_placement_count(), 1);

    // Switch Tab Empty -> Tab A: still settles in 1 measure pass.
    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.tab = Tab::A;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.runs.get() - runs_before,
        1,
        "returning from a tab with zero layout reads must settle in 1 pass"
    );
    assert_eq!(rt.state.seen_a.get(), Some([480.0, 0.0, 120.0, 40.0]));
}

#[test]
fn resident_tab_return_with_moved_rect_or_viewport_change_triggers_pass2() {
    use std::cell::Cell;

    use crate::{Cx, El, row};

    struct TabState {
        on_a: bool,
        actions_w: f32,
        show_actions: bool,
        runs: Cell<usize>,
        seen_a: Cell<Option<[f32; 4]>>,
    }

    fn tab_view(s: &TabState, cx: &mut Cx<TabState>) -> El {
        s.runs.set(s.runs.get() + 1);
        if s.on_a {
            s.seen_a.set(cx.layout("actions-a"));
            let mut bar = row().w_full().h(40.0).child(el().key("spacer").grow(1.0).h_full());
            if s.show_actions {
                bar = bar.child(el().key("actions-a").w(s.actions_w).h_full());
            }
            col().w_full().h_full().child(bar)
        } else {
            let _ = cx.layout("actions-b");
            col().w_full().h_full().child(el().key("actions-b").w(80.0).h(40.0))
        }
    }

    let mut rt = Runtime::new(
        TabState {
            on_a: true,
            actions_w: 120.0,
            show_actions: true,
            runs: Cell::new(0),
            seen_a: Cell::new(None),
        },
        tab_view,
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.seen_a.get(), Some([480.0, 0.0, 120.0, 40.0]));

    // Switch to Tab B, then mutate Tab A's width before returning: Pass 1 sees stale 120.0,
    // settle_layout_reads detects the real move to 200.0 and runs Pass 2.
    rt.update(|s, tx| {
        tx.instant();
        s.on_a = false;
    });
    rt.frame(1.0 / 60.0);

    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.on_a = true;
        s.actions_w = 200.0;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.runs.get() - runs_before,
        2,
        "moved rect on resident tab return must trigger Pass 2"
    );
    assert_eq!(rt.state.seen_a.get(), Some([400.0, 0.0, 200.0, 40.0]));

    // Switch to Tab B, hide `actions-a`, then return: Some -> None must trigger Pass 2.
    rt.update(|s, tx| {
        tx.instant();
        s.on_a = false;
    });
    rt.frame(1.0 / 60.0);

    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.on_a = true;
        s.show_actions = false;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.runs.get() - runs_before,
        2,
        "disappearing element on resident tab return must trigger Pass 2"
    );
    assert_eq!(rt.state.seen_a.get(), None);

    // Restore `actions-a`, switch to Tab B, resize viewport, then return to Tab A:
    // viewport change invalidates cold coordinates and triggers Pass 2 at the new width.
    rt.update(|s, tx| {
        tx.instant();
        s.show_actions = true;
        s.actions_w = 100.0;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen_a.get(), Some([500.0, 0.0, 100.0, 40.0]));

    rt.update(|s, tx| {
        tx.instant();
        s.on_a = false;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 1);

    rt.set_viewport((480.0, 300.0), 1.0);
    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.on_a = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.runs.get() - runs_before,
        2,
        "viewport resize must invalidate cold LayoutSeen and trigger Pass 2"
    );
    assert_eq!(rt.state.seen_a.get(), Some([380.0, 0.0, 100.0, 40.0]));
}

#[test]
fn cold_layout_seen_caps_lru_and_rest_or_clear_memo_flushes_cold() {
    use std::rc::Rc;

    use super::{
        COLD_LAYOUT_PLACEMENTS_CAP, COLD_LAYOUT_RECTS_CAP, LayoutRead, LayoutSeen, anchor_key,
        seen_placement, seen_rect,
    };
    use crate::{Align, Side};

    let mut seen = LayoutSeen::default();
    let rect = Some([0.0, 0.0, 50.0, 20.0]);
    let total_rects = COLD_LAYOUT_RECTS_CAP + 12;
    for i in 0..total_rects {
        let key = format!("rect-{i:04}");
        seen.rects.insert(key.clone(), rect);
        seen.reads = vec![LayoutRead {
            key,
            same: None,
            at: None,
        }];
        seen.finish_settle((800.0, 600.0), 1.0);
    }
    // Final commit holds 1 live entry (`rect-{total_rects-1}`) and at most COLD_LAYOUT_RECTS_CAP cold entries.
    assert_eq!(seen.cold_rect_count(), COLD_LAYOUT_RECTS_CAP);
    assert_eq!(
        seen_rect(&seen.rects, "rect-0000"),
        None,
        "oldest cold rect must be LRU-evicted"
    );
    assert_eq!(
        seen_rect(&seen.rects, &format!("rect-{:04}", total_rects - 2)),
        rect,
        "newest cold rect must be retained"
    );

    // Same cap verification for anchor placements.
    let total_places = COLD_LAYOUT_PLACEMENTS_CAP + 8;
    for i in 0..total_places {
        let key = format!("place-{i:04}");
        Rc::make_mut(&mut seen.rects.placements)
            .insert(key.clone(), Some((Side::Bottom, Align::Start)));
        seen.reads = vec![LayoutRead {
            key: anchor_key(&key),
            same: None,
            at: None,
        }];
        seen.finish_settle((800.0, 600.0), 1.0);
    }
    assert_eq!(seen.cold_placement_count(), COLD_LAYOUT_PLACEMENTS_CAP);
    assert_eq!(
        seen_placement(&seen.rects, "place-0000"),
        None,
        "oldest cold placement must be LRU-evicted"
    );
    assert_eq!(
        seen_placement(&seen.rects, &format!("place-{:04}", total_places - 2)),
        Some((Side::Bottom, Align::Start)),
        "newest cold placement must be retained"
    );

    let bytes_with_cold = seen.estimated_bytes();
    assert!(bytes_with_cold > 0);
    seen.flush_cold();
    assert_eq!(seen.cold_rect_count(), 0);
    assert_eq!(seen.cold_placement_count(), 0);
    // Live key from the final settle must survive flush_cold.
    assert_eq!(
        seen_placement(&seen.rects, &format!("place-{:04}", total_places - 1)),
        Some((Side::Bottom, Align::Start))
    );
    seen.shrink_tables();
    assert!(
        seen.estimated_bytes() < bytes_with_cold,
        "estimated_bytes must drop after flushing and shrinking cold tables"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cold_layout_seen_trim_unused_rest_and_clear_memo_evict_as_specified() {
    use std::cell::Cell;

    use crate::memo::MemoCache;
    use crate::{Cx, El};

    struct TabState {
        on_a: bool,
        runs: Cell<usize>,
    }

    fn tab_view(s: &TabState, cx: &mut Cx<TabState>) -> El {
        s.runs.set(s.runs.get() + 1);
        if s.on_a {
            let _ = cx.layout("panel-a");
            col()
                .size(400.0, 200.0)
                .child(el().key("panel-a").size(120.0, 40.0))
        } else {
            let _ = cx.layout("panel-b");
            col()
                .size(400.0, 200.0)
                .child(el().key("panel-b").size(90.0, 40.0))
        }
    }

    let mut rt = Runtime::new(
        TabState {
            on_a: true,
            runs: Cell::new(0),
        },
        tab_view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        tx.instant();
        s.on_a = false;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 1);
    let stamped_s = rt.core().now_clock();

    // Subsequent commits never extend an already-stamped cold entry's timestamp.
    rt.core_mut()
        .commit
        .layout_seen
        .stamp_pending_cold(stamped_s + 10.0);

    // Just below COLD_MAX_AGE_SECS: stays warm.
    { let core = rt.core_mut(); core.commit.trim_unused(stamped_s + MemoCache::COLD_MAX_AGE_SECS - 0.001, &mut core.tree, &mut core.scene); }
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 1);

    // At COLD_MAX_AGE_SECS: cold entry expires while live `panel-b` stays intact.
    { let core = rt.core_mut(); core.commit.trim_unused(stamped_s + MemoCache::COLD_MAX_AGE_SECS, &mut core.tree, &mut core.scene); }
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 0);
    assert_eq!(
        super::seen_rect(&rt.core().commit.layout_seen.rects, "panel-b"),
        Some([0.0, 0.0, 90.0, 40.0])
    );

    // Switching back to Tab A after expiry runs Pass 1 + Pass 2 again.
    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.on_a = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.runs.get() - runs_before, 2);

    // Verify `CommitState::rest()` flushes cold entries while keeping live `panel-a`.
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 1);
    { let core = rt.core_mut(); core.commit.rest(&mut core.tree, &mut core.scene); }
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 0);
    assert_eq!(
        super::seen_rect(&rt.core().commit.layout_seen.rects, "panel-a"),
        Some([0.0, 0.0, 120.0, 40.0])
    );

    // Verify `CommitState::clear_memo()` flushes cold entries too.
    rt.update(|s, tx| {
        tx.instant();
        s.on_a = false;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 1);
    { let core = rt.core_mut(); core.commit.clear_memo(&mut core.tree, &mut core.scene); }
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 0);
}
#[test]
fn resize_only_relayout_flushes_cold_layout_seen_before_pass2_conditional_read() {
    use std::cell::RefCell;

    use crate::{Cx, El};

    struct ResizeState {
        on_a: bool,
        observed_conditional: RefCell<Vec<Option<[f32; 4]>>>,
    }

    fn view(s: &ResizeState, cx: &mut Cx<ResizeState>) -> El {
        if s.on_a {
            let _ = cx.layout("shared-panel");
            col()
                .w_full()
                .h_full()
                .child(el().key("shared-panel").w(300.0).h(40.0))
        } else {
            let live_b = cx.layout("live-b");
            if live_b.is_some_and(|r| r[2] < 500.0) {
                s.observed_conditional
                    .borrow_mut()
                    .push(cx.layout("shared-panel"));
            }
            col()
                .w_full()
                .h_full()
                .child(el().key("live-b").w_full().h(40.0))
        }
    }

    let mut rt = Runtime::new(
        ResizeState {
            on_a: true,
            observed_conditional: RefCell::new(Vec::new()),
        },
        view,
        (600.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Switch to Tab B at 600 px: `live-b` is 600 px (>= 500), so `shared-panel` becomes cold.
    rt.update(|s, tx| {
        tx.instant();
        s.on_a = false;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 1);
    assert!(rt.state.observed_conditional.borrow().is_empty());

    // Resize-only (NO state update): `Relayout` moves `live-b` to 400 px and enters Pass 2
    // `measure()`. Cold `shared-panel` must already be flushed so the newly-conditional read
    // never observes stale pre-resize `(600, 300)` coordinates.
    rt.set_viewport((400.0, 300.0), 1.0);
    rt.frame(1.0 / 60.0);
    let observed = rt.state.observed_conditional.borrow();
    assert!(
        !observed.is_empty(),
        "resize-only relayout must run conditional read at 400 px"
    );
    assert!(
        observed.iter().all(Option::is_none),
        "conditional read after resize-only relayout must never see pre-resize cold rect: {observed:?}"
    );
}

#[test]
fn layout_seed_exports_live_entries_only_excluding_cold_tabs() {
    use crate::{Cx, El};

    #[derive(Clone, Copy)]
    enum Tab {
        A,
        B,
        Empty,
    }

    fn view(tab: &Tab, cx: &mut Cx<Tab>) -> El {
        match *tab {
            Tab::A => {
                let _ = cx.layout("tab-a-header");
                col()
                    .size(400.0, 200.0)
                    .child(el().key("tab-a-header").size(120.0, 32.0))
            }
            Tab::B => {
                let _ = cx.layout("tab-b-header");
                col()
                    .size(400.0, 200.0)
                    .child(el().key("tab-b-header").size(90.0, 32.0))
            }
            Tab::Empty => col().size(400.0, 200.0),
        }
    }

    let mut rt = Runtime::new(Tab::A, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let seed_a = rt.core().layout_seed().expect("Tab A has live layout read");
    assert_eq!(
        seed_a.rects.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["tab-a-header"]
    );

    // Switch Tab A -> Tab B: Tab A is retained cold, so `layout_seed()` must export only Tab B.
    rt.update(|t, tx| {
        tx.instant();
        *t = Tab::B;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 1);
    let seed_b = rt.core().layout_seed().expect("Tab B has live layout read");
    assert_eq!(
        seed_b.rects.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["tab-b-header"]
    );

    // Switch Tab B -> Tab Empty: no live reads -> `layout_seed()` is `None` while cold keys remain.
    rt.update(|t, tx| {
        tx.instant();
        *t = Tab::Empty;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.layout_seen.cold_rect_count(), 2);
    assert_eq!(rt.core().layout_seed(), None);
}

#[test]
fn same_id_topo_rebuild_skips_unchanged_observer_gates_and_fires_on_move() {
    use crate::{Color, Cx, El, RetainedRegion};

    struct TopoState {
        tick: u32,
        ret_tick: u32,
        obs_y: f32,
        region: RetainedRegion,
        layouts: Vec<f32>,
        screens: usize,
        drawns: Vec<f32>,
        visibles: Vec<bool>,
    }

    fn view(s: &TopoState, _: &mut Cx<TopoState>) -> El {
        let obs = el()
            .key("obs")
            .absolute(10.0, s.obs_y)
            .size(80.0, 20.0)
            .fill(Color::WHITE)
            .on_layout(|st: &mut TopoState, r| st.layouts.push(r[1]))
            .on_screen_layout(|st: &mut TopoState, _| st.screens += 1)
            .on_drawn_layout(|st: &mut TopoState, r| st.drawns.push(r[1]))
            .on_visible(|st: &mut TopoState, on, _| st.visibles.push(on));
        let label = el()
            .key("label")
            .size(80.0, 20.0)
            .fill(if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK });
        let ret_pane = s
            .region
            .view("ret-pane", |s: &TopoState, _| {
                let c = if s.ret_tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
                el().key("ret-inner").size(80.0, 20.0).fill(c)
            })
            .size(80.0, 20.0);
        col()
            .key("root")
            .size(280.0, 220.0)
            .child(obs)
            .child(label)
            .child(ret_pane)
    }

    let mut rt = Runtime::new(
        TopoState {
            tick: 0,
            ret_tick: 0,
            obs_y: 10.0,
            region: RetainedRegion::new(),
            layouts: Vec::new(),
            screens: 0,
            drawns: Vec::new(),
            visibles: Vec::new(),
        },
        view,
        (280.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.layouts, vec![10.0]);
    assert_eq!(rt.state.drawns, vec![10.0]);
    assert_eq!(rt.state.visibles, vec![true]);

    let passes = |rt: &Runtime<TopoState>| {
        let g = &rt.core().tree.report_gates;
        (g.layout_passes, g.screen_layout_passes, g.drawn_passes, g.visible_passes)
    };

    // 1. Retained splice after `obs` skips both observer passes and VisibleMeta rebuilds.
    let p0 = passes(&rt);
    let m0 = rt.core().tree.report_gates.visible.meta_rebuilds;
    rt.update_retained(|s, tx| {
        s.ret_tick = 1;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(passes(&rt), p0);
    assert_eq!(rt.core().tree.report_gates.visible.meta_rebuilds, m0);

    // 2. Full same_id_topo Rebuild leaving `obs` unchanged skips all 4 observer gate rebuilds.
    let commits0 = rt.core().commit.commits;
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.commits, commits0 + 1);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(passes(&rt), p0);
    assert_eq!(rt.state.layouts, vec![10.0]);
    assert_eq!(rt.state.screens, 1);
    assert_eq!(rt.state.drawns, vec![10.0]);
    assert_eq!(rt.state.visibles, vec![true]);

    // 3. Full same_id_topo Rebuild that moves `obs` off-screen delivers layout, drawn, and visible.
    rt.update(|s, tx| {
        s.obs_y = 400.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.layouts.last(), Some(&400.0));
    assert_eq!(rt.state.drawns.last(), Some(&400.0));
    assert_eq!(rt.state.visibles.last(), Some(&false));

    // 4. Moving `obs` back into view delivers the restored rect and visibility.
    rt.update(|s, tx| {
        s.obs_y = 10.0;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.layouts.last(), Some(&10.0));
    assert_eq!(rt.state.visibles.last(), Some(&true));
}

#[test]
fn same_id_topo_rebuild_fires_layout_and_screen_callbacks_on_sticky_removal() {
    use crate::el::ScrollSpec;
    use crate::{Color, Cx, El};

    struct StickyState {
        sticky: bool,
        tick: u32,
        layouts: Vec<f32>,
        screens: Vec<f32>,
    }

    fn view(s: &StickyState, _: &mut Cx<StickyState>) -> El {
        let mut hdr = col().key("hdr").w_full().h(30.0);
        if s.sticky {
            hdr = hdr.sticky_top(8.0);
        }
        let obs = el()
            .key("obs")
            .size(40.0, 20.0)
            .fill(Color::WHITE)
            .on_layout(|st: &mut StickyState, r| st.layouts.push(r[1]))
            .on_screen_layout(|st: &mut StickyState, r| st.screens.push(r[1]));
        let body_fill = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
        col()
            .key("scroll")
            .size(200.0, 120.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .w_full()
                    .child(el().key("lead").w_full().h(20.0))
                    .child(
                        col()
                            .key("sec")
                            .w_full()
                            .pb(10.0)
                            .child(hdr.child(obs))
                            .child(el().key("body").w_full().h(200.0).fill(body_fill)),
                    )
                    .child(el().key("tail").w_full().h(400.0)),
            )
    }

    let mut rt = Runtime::new(
        StickyState { sticky: true, tick: 0, layouts: Vec::new(), screens: Vec::new() },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_instant("scroll", 0.0, 100.0);
        tx.instant();
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.layouts.last().copied(), Some(8.0));
    assert_eq!(rt.state.screens.last().copied(), Some(8.0));

    let commits0 = rt.core().commit.commits;
    let same_topo0 = rt.core().tree.report_gates.same_topo_rebuilds();
    let g_before = (
        rt.core().tree.report_gates.layout_passes,
        rt.core().tree.report_gates.screen_layout_passes,
    );
    rt.update(|s, tx| {
        s.sticky = false;
        tx.instant();
    });
    // Measure the removal commit before draining queued layout callbacks, whose `ran_layout`
    // feedback triggers a follow-up commit on the next frame.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().commit.commits, commits0 + 1);
    assert_eq!(rt.core().tree.report_gates.same_topo_rebuilds(), same_topo0 + 1);
    assert!(!rt.core().tree.has_sticky);
    assert_eq!(
        (
            rt.core().tree.report_gates.layout_passes,
            rt.core().tree.report_gates.screen_layout_passes,
        ),
        (g_before.0 + 1, g_before.1 + 1)
    );
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.layouts.last().copied(), Some(-80.0));
    assert_eq!(rt.state.screens.last().copied(), Some(-80.0));

    // Once sticky is gone and the gate is refreshed, an unrelated sibling fill rebuild skips again.
    let g0 = (
        rt.core().tree.report_gates.layout_passes,
        rt.core().tree.report_gates.screen_layout_passes,
    );
    let commits1 = rt.core().commit.commits;
    let same_topo1 = rt.core().tree.report_gates.same_topo_rebuilds();
    rt.update(|s, tx| {
        s.tick = 1;
        tx.instant();
    });
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.core().commit.commits, commits1 + 1);
    assert_eq!(rt.core().tree.report_gates.same_topo_rebuilds(), same_topo1 + 1);
    assert_eq!(
        (
            rt.core().tree.report_gates.layout_passes,
            rt.core().tree.report_gates.screen_layout_passes,
        ),
        g0
    );
}

#[test]
fn queued_layout_and_screen_reports_request_delivery_frame_and_settle() {
    use std::cell::Cell;
    use crate::runtime::input::action::Action;
    #[derive(Default)]
    struct IdleS { local: Vec<[f32; 4]>, screen: Vec<[f32; 4]>, opened: bool, done: Cell<bool> }
    fn idle_view(s: &IdleS, _: &mut crate::Cx<IdleS>) -> crate::El {
        s.done.set(s.opened);
        col().w_full().h_full().padding(10.0).child(
            el().key("card").w(100.0).h(40.0)
                .on_layout(|s: &mut IdleS, r| { s.local.push(r); s.opened = r[2] >= 100.0; })
                .on_screen_layout(|s: &mut IdleS, r| s.screen.push(r)),
        )
    }
    let mut rt = Runtime::new(IdleS::default(), idle_view, (300.0, 200.0), Env::new(true, 1.0));
    assert!(!rt.set_window_origin((400.0, 250.0)), "nothing laid out yet");
    assert!(rt.frame(0.0), "queued layout reports must request a delivery frame");
    let commits0 = rt.stats.commits;
    assert!(rt.core().frame.queue.iter().any(|a| matches!(a, Action::Layout(..))));
    assert!(rt.core().frame.queue.iter().any(|a| matches!(a, Action::ScreenLayout(..))));
    let mut steps = 0;
    while rt.frame(1.0 / 60.0) { steps += 1; assert!(steps <= 16, "observer did not settle"); }
    assert_eq!(rt.state.local, [[10.0, 10.0, 100.0, 40.0]]);
    assert_eq!(rt.state.screen, [[410.0, 260.0, 100.0, 40.0]]);
    assert!(rt.state.done.get(), "derived state committed on delivery");
    assert!(rt.stats.commits > commits0);
    assert!(!rt.frame(1.0 / 60.0) && !rt.core().animating);
}

#[test]
fn settled_layout_observer_requests_no_extra_frames() {
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    assert!(rt.frame(0.0));
    let mut steps = 0;
    while rt.frame(1.0 / 60.0) { steps += 1; assert!(steps <= 16); }
    assert_eq!((rt.state.local.len(), rt.state.screen.len()), (1, 1));
    for _ in 0..4 {
        assert!(!rt.frame(1.0 / 60.0) && !rt.core().animating, "settled observer stays idle");
    }
    assert_eq!((rt.state.local.len(), rt.state.screen.len()), (1, 1));
}

#[test]
fn oscillating_layout_handler_stops_at_feedback_echo_budget() {
    #[derive(Default)]
    struct OscS { wide: bool, calls: usize }
    fn osc_view(s: &OscS, _: &mut crate::Cx<OscS>) -> crate::El {
        col().w_full().h_full().child(
            el().key("card").w(if s.wide { 120.0 } else { 80.0 }).h(40.0).on_layout_tx(
                |s: &mut OscS, _, tx| { s.wide = !s.wide; s.calls += 1; tx.instant(); },
            ),
        )
    }
    let mut rt = Runtime::new(OscS::default(), osc_view, (300.0, 200.0), Env::new(true, 1.0));
    assert!(rt.frame(0.0), "initial layout report requests a delivery frame");
    let mut steps = 0;
    while rt.frame(1.0 / 60.0) { steps += 1; assert!(steps <= 16, "echo budget must stop"); }
    assert!(!rt.core().layout_feedback_open(), "4-echo feedback budget closed");
    assert_eq!(rt.state.calls, 4, "echo budget caps oscillating callbacks");
    assert!(!rt.frame(1.0 / 60.0) && !rt.core().animating);
    assert_eq!(rt.state.calls, 4);
}
