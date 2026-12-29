use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::el::{Align, Side};
use crate::{
    Color, Cx, El, Env, RetainedFallbackReason, RetainedRegion, Runtime, TextEdit, TextStyle, col,
    el, row, text_input,
};

const DT: f64 = 1.0 / 60.0;

fn assert_layout_parity<S: 'static>(rt_iso: &Runtime<S>, rt_full: &Runtime<S>, label: &str) {
    let iso_tree = &rt_iso.core().tree;
    let full_tree = &rt_full.core().tree;
    assert_eq!(
        iso_tree.live_len(),
        full_tree.live_len(),
        "{label}: node count mismatch"
    );
    for (i, ((ia, a), (ib, b))) in iso_tree.walk_nodes().zip(full_tree.walk_nodes()).enumerate() {
        assert_eq!(
            a.path.as_str(),
            b.path.as_str(),
            "{label}: path mismatch at {i}"
        );
        let (la, lb) = (rt_iso.node_local(ia), rt_full.node_local(ib));
        assert_eq!(
            [la.x.to_bits(), la.y.to_bits(), la.w.to_bits(), la.h.to_bits()],
            [lb.x.to_bits(), lb.y.to_bits(), lb.w.to_bits(), lb.h.to_bits()],
            "{label}: local mismatch at {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            la,
            lb,
        );
        let (ta, tb) = (rt_iso.node_target(ia), rt_full.node_target(ib));
        assert_eq!(
            ta.map(f32::to_bits),
            tb.map(f32::to_bits),
            "{label}: target mismatch at {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            ta,
            tb,
        );
        assert_eq!(
            rt_iso.core().node_inset(a).map(f32::to_bits),
            rt_full.core().node_inset(b).map(f32::to_bits),
            "{label}: inset mismatch at {i} ({:?})",
            a.path.as_str(),
        );
    }
}

#[test]
fn composer_w_full_auto_height_uses_subtree_layout_and_fails_closed_on_wrap() {
    struct State {
        edit: TextEdit,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let composer_host = s
            .region
            .view("composer-host", |s: &State, _| {
                col().key("composer-inner").w_full().child(
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("composer")
                        .w_full()
                        .on_edit(|a: &mut State| &mut a.edit),
                )
            })
            .w_full()
            .padding(8.0);
        let mut messages = col().key("messages").w_full().grow(1.0).min_h(0.0);
        for i in 0..200 {
            messages = messages.child(el().key(format!("msg-{i}")).w_full().h(12.0));
        }
        row()
            .key("shell")
            .w_full()
            .h_full()
            .child(col().key("sidebar").w(180.0).h_full())
            .child(
                col()
                    .key("main")
                    .grow(1.0)
                    .min_w(0.0)
                    .h_full()
                    .child(messages)
                    .child(col().key("composer-wrap").w_full().child(composer_host)),
            )
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                edit: TextEdit::new("hel"),
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (800.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.click("composer");
        rt.frame(DT);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    let base_views = views_iso.load(Ordering::Relaxed);
    assert!(rt_iso.core().focused_input().is_some());

    // Same-line insert keeps composer height constant -> optimistic subtree-only solve succeeds.
    rt_iso.stats.layout_nodes = 0;
    rt_iso.update_retained(|s, tx| {
        s.edit.insert("lo");
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.insert("lo");
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views);
    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    if rt_iso.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_iso.stats.layout_nodes > 0 && rt_iso.stats.layout_nodes <= 24,
            "expected subtree-only layout, got {} of {}",
            rt_iso.stats.layout_nodes,
            rt_iso.core().tree.live_len(),
        );
    }
    assert_layout_parity(&rt_iso, &rt_full, "composer same-line insert");

    // Wrapping to a second line grows composer height -> fails closed via LayoutBoundsChanged.
    rt_iso.update_retained(|s, tx| {
        s.edit.insert("\nline 2");
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.insert("\nline 2");
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views + 1);
    assert_eq!(
        rt_iso.retained_stats().last_fallback,
        Some(RetainedFallbackReason::LayoutBoundsChanged),
    );
    assert_layout_parity(&rt_iso, &rt_full, "composer newline growth");

    // Post-splice viewport resize stays bit-exact with restored authored style.
    rt_iso.set_viewport((920.0, 680.0), 1.0);
    rt_full.set_viewport((920.0, 680.0), 1.0);
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_layout_parity(&rt_iso, &rt_full, "composer post-splice resize");
}

#[test]
fn unrelated_clamped_anchored_fit_allows_retained_subtree_and_dependent_anchor_falls_back() {
    struct State {
        count: usize,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let host = s
            .region
            .view("composer", |s: &State, _| {
                row()
                    .key("c-body")
                    .w_full()
                    .children((0..s.count).map(|i| el().key(format!("t-{i}")).size(12.0, 12.0)))
            })
            .w_full()
            .h(32.0);
        let mut root = col().size(320.0, 180.0).child(host);
        for i in 0..80 {
            root = root.child(el().key(format!("r-{i}")).size(100.0, 1.0));
        }
        root.child(el().key("btn").size(60.0, 24.0).fill(Color::WHITE))
            .child(
                col()
                    .key("pop")
                    .size(400.0, 300.0)
                    .fill(Color::WHITE)
                    .anchored_fit("btn", Side::Bottom, Align::Start, 4.0),
            )
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                count: 1,
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (320.0, 180.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    let pop_idx = |rt: &Runtime<State>| {
        rt.core()
            .tree
            .find_slot(|n| n.key.as_deref() == Some("pop"))
            .unwrap()
    };
    let old_pop = pop_idx(&rt_iso);
    let old_pop_dfs = rt_iso.core().tree.walk_present().position(|s| s == old_pop).unwrap();
    assert!(
        rt_iso
            .core()
            .commit
            .reuse
            .above_fit_styles
            .iter()
            .any(|&(i, _)| i == old_pop)
    );

    rt_iso.stats.layout_nodes = 0;
    rt_iso.update_retained(|s, tx| {
        s.count = 5;
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.count = 5;
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), 1);
    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    if rt_iso.core().commit.layout.supports_subtree_layout() {
        assert!(rt_iso.stats.layout_nodes > 0 && rt_iso.stats.layout_nodes <= 32);
    }
    let new_pop = pop_idx(&rt_iso);
    assert_eq!(new_pop, old_pop, "stable SlotId keeps pop at its slot across retained splice");
    let new_pop_dfs = rt_iso.core().tree.walk_present().position(|s| s == new_pop).unwrap();
    assert_eq!(new_pop_dfs, old_pop_dfs + 4, "retained splice inserts 4 nodes ahead of pop in DFS order");
    assert!(
        rt_iso
            .core()
            .commit
            .reuse
            .above_fit_styles
            .iter()
            .any(|&(i, _)| i == new_pop)
    );
    assert_layout_parity(&rt_iso, &rt_full, "unrelated clamped anchored_fit");

    // Enlarging the viewport restores the preserved unclamped style and clears `above_fit_styles`.
    rt_iso.set_viewport((600.0, 500.0), 1.0);
    rt_full.set_viewport((600.0, 500.0), 1.0);
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert!(rt_iso.core().commit.reuse.above_fit_styles.is_empty());
    assert_layout_parity(&rt_iso, &rt_full, "post-splice anchored_fit unclamp");

    // An `anchored_fit` popover anchored inside the dirty region still fails closed when it moves.
    struct DepState {
        shift: f32,
        region: RetainedRegion,
    }
    fn dep_view(s: &DepState, _: &mut Cx<DepState>) -> El {
        let host = s
            .region
            .view("dep", |s: &DepState, _| {
                col()
                    .key("dep-body")
                    .w_full()
                    .child(el().key("sp").size(40.0, s.shift))
                    .child(el().key("inner-anchor").size(60.0, 16.0).fill(Color::WHITE))
            })
            .size(200.0, 80.0);
        col().size(320.0, 180.0).child(host).child(
            col()
                .key("dep-pop")
                .size(400.0, 300.0)
                .fill(Color::WHITE)
                .anchored_fit("inner-anchor", Side::Bottom, Align::Start, 4.0),
        )
    }
    let make_dep = || {
        let mut rt = Runtime::new(
            DepState {
                shift: 8.0,
                region: RetainedRegion::new(),
            },
            dep_view,
            (320.0, 180.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };
    let (mut d_iso, mut d_full) = (make_dep(), make_dep());
    d_iso.update_retained(|s, tx| {
        s.shift = 32.0;
        tx.instant();
        s.region.invalidate();
    });
    d_full.update(|s, tx| {
        s.shift = 32.0;
        tx.instant();
    });
    d_iso.frame(DT);
    d_full.frame(DT);
    assert_eq!(d_iso.retained_stats().splices, 0);
    assert_eq!(
        d_iso.retained_stats().last_fallback,
        Some(RetainedFallbackReason::UnsupportedSubtree)
    );
    assert_layout_parity(&d_iso, &d_full, "dependent anchored_fit fallback");
}

#[test]
fn clamped_anchored_fit_refit_replaces_only_overlay_subtree() {
    struct State {
        open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col()
            .size(240.0, 160.0)
            .child(el().key("trigger").size(60.0, 24.0).fill(Color::WHITE));
        for i in 0..120 {
            root = root.child(el().key(format!("r-{i}")).size(100.0, 1.0));
        }
        if s.open {
            root = root.child(
                col()
                    .key("menu")
                    .size(400.0, 300.0)
                    .fill(Color::WHITE)
                    .child(el().key("i0").size(80.0, 20.0))
                    .child(el().key("i1").size(80.0, 20.0))
                    .anchored_fit("trigger", Side::Bottom, Align::Start, 4.0),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { open: false },
        view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.open = true;
        tx.instant();
    });
    rt.frame(DT);

    let total = rt.core().tree.live_len();
    assert_eq!(rt.stats.layout_placed_nodes, total + 3);
    let idx_of = |k: &str| rt.core().tree.find_slot(|n| n.key.as_deref() == Some(k)).unwrap();
    let (mi, i0i, i1i) = (idx_of("menu"), idx_of("i0"), idx_of("i1"));
    let (mw, mh) = rt.node_size(rt.core().tree.node(mi)); assert!(mw <= 240.0 && mh <= 160.0);
    let (mt, t0, t1) = (rt.node_target(mi), rt.node_target(i0i), rt.node_target(i1i));
    assert_eq!(t0[0], mt[0]);
    assert_eq!(t0[1], mt[1]);
    assert_eq!(t1[1], mt[1] + 20.0);
}

#[test]
fn stretch_height_child_inside_auto_height_retained_host_matches_root_solve() {
    use rune_layout::prelude::Dimension;

    struct State {
        step: f32,
        wrap_auto: bool,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let host = col()
            .key("stretch-host")
            .retained(&s.region, |s: &State, _| {
                let mut child = el().key("st").w(80.0 + s.step).fill(Color::WHITE);
                child.style.set_height(Dimension::STRETCH);
                child
            })
            .w_full()
            .min_h(100.0);
        let top = if s.wrap_auto {
            col().key("wrap").w_full().child(host)
        } else {
            host
        };
        let mut root = col().size(320.0, 240.0).child(top);
        for i in 0..60 {
            root = root.child(el().key(format!("f-{i}")).size(100.0, 1.0));
        }
        root
    }

    for (label, wrap_auto) in [("definite parent", false), ("auto parent", true)] {
        let make = || {
            let views = Arc::new(AtomicUsize::new(0));
            let mut rt = Runtime::new(
                State {
                    step: 0.0,
                    wrap_auto,
                    region: RetainedRegion::new(),
                    root_views: Arc::clone(&views),
                },
                view,
                (320.0, 240.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            (rt, views)
        };
        let (mut rt_iso, views_iso) = make();
        let (mut rt_full, _) = make();

        rt_iso.stats.layout_nodes = 0;
        rt_iso.update_retained(|s, tx| {
            s.step = 20.0;
            tx.instant();
            s.region.invalidate();
        });
        rt_full.update(|s, tx| {
            s.step = 20.0;
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);

        assert_eq!(
            views_iso.load(Ordering::Relaxed),
            1,
            "{label}: root view must not re-run"
        );
        assert_eq!(
            rt_iso.retained_stats().splices,
            1,
            "{label}: splice should commit"
        );
        assert_eq!(
            rt_iso.retained_stats().fallbacks,
            0,
            "{label}: unexpected fallback"
        );
        if !wrap_auto && rt_iso.core().commit.layout.supports_subtree_layout() {
            assert!(
                rt_iso.stats.layout_nodes > 0 && rt_iso.stats.layout_nodes <= 16,
                "{label}: expected two-pass subtree solve, got {} of {}",
                rt_iso.stats.layout_nodes,
                rt_iso.core().tree.live_len(),
            );
        } else {
            assert_eq!(
                rt_iso.stats.layout_nodes,
                rt_iso.core().tree.live_len(),
                "{label}: auto-height parent must fail closed to full root solve",
            );
        }
        let st_iso = rt_iso
            .core()
            .tree
            .iter_nodes()
            .find(|n| n.key.as_deref() == Some("st"))
            .unwrap();
        let st_full = rt_full
            .core()
            .tree
            .iter_nodes()
            .find(|n| n.key.as_deref() == Some("st"))
            .unwrap();
        assert_eq!(
            rt_iso.geom().h(st_iso).to_bits(),
            rt_full.geom().h(st_full).to_bits(),
            "{label}: stretch height mismatch"
        );
        assert_layout_parity(&rt_iso, &rt_full, label);
    }
}

#[test]
fn composer_retained_growth_moves_bottom_pinned_sibling_overlay() {
    use crate::{Live, Spring, region_with, text};

    const GAP: f32 = 10.0;
    const CHIP_H: f32 = 32.0;

    struct State {
        edit: TextEdit,
        editor_region: RetainedRegion,
        jump_region: RetainedRegion,
        lane_lift: Live<[f32; 2]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let has_newline = s.edit.text.contains('\n');
        let timeline = region_with("session-content", 1u64, || {
            col()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .w_full()
                .child(el().key("msg-0").w_full().h(40.0))
        });
        let jump_controls = col()
            .key("session-jump-controls")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .retained(&s.jump_region, |s: &State, _| {
                let pills = region_with("session-pills", 1u64, || {
                    row().key("session-pills").shrink().min_w(0.0).center_y().child(
                        row()
                            .key("activity-chip")
                            .h(CHIP_H)
                            .px(10.0)
                            .center_y()
                            .fill(Color::WHITE)
                            .child(text("1 subagent").font(TextStyle::new(13.0, 500.0))),
                    )
                });
                let activity = row()
                    .key("activity-lane")
                    .w_full()
                    .min_h(CHIP_H)
                    .center_y()
                    .animate_layout()
                    .animated_changes()
                    .motion(Spring::new(0.2, 0.0))
                    .child(pills);
                let lane = row()
                    .key("jump-lane")
                    .pin(Some(0.0), None, Some(0.0), Some(GAP))
                    .live_offset(s.lane_lift.smooth_with(Spring::new(0.2, 0.0)))
                    .child(activity);
                col()
                    .key("session-jump-controls-inner")
                    .w_full()
                    .h_full()
                    .child(lane)
            });
        let timeline_stack = col()
            .key("timeline-stack")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .w_full()
            .child(
                col()
                    .key("timeline-width-frame")
                    .grow(1.0)
                    .shrink()
                    .min_h(0.0)
                    .w_full()
                    .child(
                        col()
                            .key("session-body")
                            .grow(1.0)
                            .shrink()
                            .min_h(0.0)
                            .w_full()
                            .child(timeline)
                            .child(jump_controls),
                    ),
            );
        let composer_body = region_with("composer-body", has_newline, || {
            let host = s
                .editor_region
                .view("composer-host", |s: &State, _| {
                    col().key("editor-pad").w_full().child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0).lh(22.0))
                            .key("prompt")
                            .w_full()
                            .animate_edit_layout()
                            .on_edit(|a: &mut State| &mut a.edit),
                    )
                })
                .w_full();
            col().w_full().child(host)
        });
        let dock = col()
            .key("composer-dock")
            .w_full()
            .pb(12.0)
            .child(composer_body);
        col()
            .key("session")
            .w_full()
            .h_full()
            .child(timeline_stack)
            .child(dock)
    }

    let make = || {
        let mut rt = Runtime::new(
            State {
                edit: TextEdit::new("asdfasdf"),
                editor_region: RetainedRegion::new(),
                jump_region: RetainedRegion::new(),
                lane_lift: Live::new([0.0, 0.0]),
            },
            view,
            (800.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt.click("prompt");
        rt.frame(DT);
        rt
    };

    let assert_chip_clears_dock = |rt: &Runtime<State>, label: &str| {
        let chip = rt.presented("activity-chip").expect("activity-chip presented").0;
        let dock = rt.presented("composer-dock").expect("composer-dock presented").0;
        let gap = dock[1] - (chip[1] + chip[3]);
        assert!(
            (gap - GAP).abs() < 0.5,
            "{label}: expected {GAP}pt gap above composer-dock, got {gap} (chip={chip:?}, dock={dock:?})",
        );
    };

    for instant in [true, false] {
        let (mut rt_iso, mut rt_full) = (make(), make());
        let settle = |a: &mut Runtime<State>, b: &mut Runtime<State>| {
            let steps = if instant { 1 } else { 40 };
            for _ in 0..steps {
                a.frame(DT);
                b.frame(DT);
            }
        };

        // Line 1 -> 2: direct full commit (mirrors `has_newline` flipping false -> true).
        rt_iso.update(|s, tx| {
            s.edit.insert("\n");
            if instant { tx.instant(); } else { tx.follow_edge(); }
        });
        rt_full.update(|s, tx| {
            s.edit.insert("\n");
            if instant { tx.instant(); } else { tx.follow_edge(); }
        });
        settle(&mut rt_iso, &mut rt_full);
        assert_layout_parity(&rt_iso, &rt_full, "line 1 -> 2");
        assert_chip_clears_dock(&rt_iso, "line 1 -> 2");

        // Line 2 -> 3, 3 -> 4, and 4 -> 2 via `tx.retained_only`, forcing `LayoutBoundsChanged`
        // fallback after a speculative root solve inside `PartialFlattening`.
        for (label, next_text) in [
            ("line 2 -> 3", "asdfasdf\n\n"),
            ("line 3 -> 4", "asdfasdf\n\n\n"),
            ("line 4 -> 2", "asdfasdf\n"),
        ] {
            rt_iso.update_retained(|s, tx| {
                let len = s.edit.text.len();
                s.edit.set_selection(0, len);
                s.edit.insert(next_text);
                if instant { tx.instant(); } else { tx.follow_edge(); }
                tx.retained_only(s.editor_region.token());
            });
            rt_full.update(|s, tx| {
                let len = s.edit.text.len();
                s.edit.set_selection(0, len);
                s.edit.insert(next_text);
                if instant { tx.instant(); } else { tx.follow_edge(); }
            });
            settle(&mut rt_iso, &mut rt_full);
            assert_eq!(
                rt_iso.retained_stats().last_fallback,
                Some(RetainedFallbackReason::LayoutBoundsChanged),
                "{label} (instant={instant}): expected LayoutBoundsChanged fallback",
            );
            assert_layout_parity(&rt_iso, &rt_full, label);
            assert_chip_clears_dock(&rt_iso, label);
        }
    }
}
