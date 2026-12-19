use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::el::{Align, Side};
use crate::{
    Color, Cx, El, Env, RetainedFallbackReason, RetainedRegion, Runtime, TextEdit, TextStyle, col,
    el, row, text_input,
};

const DT: f64 = 1.0 / 60.0;

fn assert_layout_parity<S: 'static>(rt_iso: &Runtime<S>, rt_full: &Runtime<S>, label: &str) {
    let iso_nodes = &rt_iso.core().tree.nodes;
    let full_nodes = &rt_full.core().tree.nodes;
    assert_eq!(
        iso_nodes.len(),
        full_nodes.len(),
        "{label}: node count mismatch"
    );
    for (i, (a, b)) in iso_nodes.iter().zip(full_nodes.iter()).enumerate() {
        assert_eq!(
            a.path.as_str(),
            b.path.as_str(),
            "{label}: path mismatch at {i}"
        );
        assert_eq!(
            [
                a.local.x.to_bits(),
                a.local.y.to_bits(),
                a.local.w.to_bits(),
                a.local.h.to_bits()
            ],
            [
                b.local.x.to_bits(),
                b.local.y.to_bits(),
                b.local.w.to_bits(),
                b.local.h.to_bits()
            ],
            "{label}: local mismatch at {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            a.local,
            b.local,
        );
        assert_eq!(
            a.target.map(f32::to_bits),
            b.target.map(f32::to_bits),
            "{label}: target mismatch at {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            a.target,
            b.target,
        );
        assert_eq!(
            rt_iso.core().tree.tables.node_inset(a).map(f32::to_bits),
            rt_full.core().tree.tables.node_inset(b).map(f32::to_bits),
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
            rt_iso.core().tree.nodes.len(),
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
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some("pop"))
            .unwrap()
    };
    let old_pop = pop_idx(&rt_iso);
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
    assert_eq!(new_pop, old_pop + 4);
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

    let total = rt.core().tree.nodes.len();
    assert_eq!(rt.stats.layout_placed_nodes, total + 3);
    let menu = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("menu"))
        .unwrap();
    let i0 = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("i0"))
        .unwrap();
    let i1 = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("i1"))
        .unwrap();
    assert!(menu.local.w <= 240.0 && menu.local.h <= 160.0);
    assert_eq!(i0.target[0], menu.target[0]);
    assert_eq!(i0.target[1], menu.target[1]);
    assert_eq!(i1.target[1], menu.target[1] + 20.0);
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
                rt_iso.core().tree.nodes.len(),
            );
        } else {
            assert_eq!(
                rt_iso.stats.layout_nodes,
                rt_iso.core().tree.nodes.len(),
                "{label}: auto-height parent must fail closed to full root solve",
            );
        }
        let st_iso = rt_iso
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("st"))
            .unwrap();
        let st_full = rt_full
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("st"))
            .unwrap();
        assert_eq!(
            st_iso.local.h.to_bits(),
            st_full.local.h.to_bits(),
            "{label}: stretch height mismatch"
        );
        assert_layout_parity(&rt_iso, &rt_full, label);
    }
}
