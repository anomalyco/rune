use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::{
    Color, Cx, Direction, El, Env, RetainedFallbackReason, RetainedRegion, Runtime, TextEdit,
    TextStyle, col, el, row, text, text_input,
};

const DT: f64 = 1.0 / 60.0;

fn assert_layout_parity<S: 'static>(rt_iso: &Runtime<S>, rt_full: &Runtime<S>, label: &str) {
    let iso_nodes = &rt_iso.core().tree.nodes;
    let full_nodes = &rt_full.core().tree.nodes;
    assert_eq!(
        iso_nodes.len(),
        full_nodes.len(),
        "{label}: node count mismatch ({} vs {})",
        iso_nodes.len(),
        full_nodes.len()
    );
    for (i, (a, b)) in iso_nodes.iter().zip(full_nodes.iter()).enumerate() {
        assert_eq!(a.path.as_str(), b.path.as_str(), "{label}: path mismatch at node {i}");
        let (la, lb) = (rt_iso.node_local(i), rt_full.node_local(i));
        assert_eq!(
            [la.x.to_bits(), la.y.to_bits(), la.w.to_bits(), la.h.to_bits()],
            [lb.x.to_bits(), lb.y.to_bits(), lb.w.to_bits(), lb.h.to_bits()],
            "{label}: local rect mismatch at node {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            la,
            lb,
        );
        let (ta, tb) = (rt_iso.node_target(i), rt_full.node_target(i));
        assert_eq!(
            ta.map(f32::to_bits),
            tb.map(f32::to_bits),
            "{label}: target rect mismatch at node {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            ta,
            tb,
        );
        let (a_ins, b_ins) = (rt_iso.core().node_inset(a), rt_full.core().node_inset(b));
        assert_eq!(
            a_ins.map(f32::to_bits),
            b_ins.map(f32::to_bits),
            "{label}: inset mismatch at node {i} ({:?}): {:?} vs {:?}",
            a.path.as_str(),
            a_ins,
            b_ins,
        );
        assert_eq!(
            a.text_layout().is_some(),
            b.text_layout().is_some(),
            "{label}: text_layout presence mismatch at node {i} ({:?})",
            a.path.as_str(),
        );
    }

    let iso_els = rt_iso.elements();
    let full_els = rt_full.elements();
    assert_eq!(iso_els.len(), full_els.len(), "{label}: element info count mismatch");
    for (i, (a, b)) in iso_els.iter().zip(full_els.iter()).enumerate() {
        assert_eq!(a.path, b.path, "{label}: element path mismatch at {i}");
        assert_eq!(a.key, b.key, "{label}: element key mismatch at {i}");
        assert_eq!(a.text, b.text, "{label}: element text mismatch at {i}");
        assert_eq!(
            a.rect.map(f32::to_bits),
            b.rect.map(f32::to_bits),
            "{label}: element rect mismatch at {i} ({:?})",
            a.path,
        );
        assert_eq!(
            a.target.map(f32::to_bits),
            b.target.map(f32::to_bits),
            "{label}: element target mismatch at {i} ({:?})",
            a.path,
        );
    }
}

#[test]
fn definite_size_retained_splice_uses_subtree_layout_and_matches_root_solve_bit_for_bit() {
    struct State {
        phase: u8,
        region: RetainedRegion,
        edit: TextEdit,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let status = s
            .region
            .view("status", |s: &State, _| match s.phase {
                0 => row()
                    .key("body")
                    .w_full()
                    .h_full()
                    .gap(6.0)
                    .child(text("Idle").key("lbl").font(TextStyle::new(13.0, 400.0)).color(Color::WHITE)),
                1 => row()
                    .key("body")
                    .w_full()
                    .h_full()
                    .gap(8.0)
                    .child(el().key("dot").size(10.0, 10.0).fill(Color::WHITE))
                    .child(
                        text("Running multi-badge status check")
                            .key("lbl")
                            .font(TextStyle::new(13.0, 400.0))
                            .color(Color::WHITE)
                            .wrap(),
                    )
                    .child(el().key("badge").size(44.0, 18.0).fill(Color::WHITE)),
                _ => col()
                    .key("body")
                    .w_full()
                    .h_full()
                    .gap(2.0)
                    .child(text("Done").key("lbl").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
                    .child(el().key("bar").w_full().h(6.0).fill(Color::WHITE)),
            })
            .size(320.0, 44.0)
            .padding(6.0)
            .border(1.0, Color::WHITE);

        let mut list = col()
            .size(400.0, 800.0)
            .child(status)
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("composer")
                    .size(320.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.edit),
            );
        for i in 0..500 {
            list = list.child(
                row()
                    .key(format!("row-{i}"))
                    .size(320.0, 12.0)
                    .child(el().key(format!("cell-{i}")).size(12.0, 10.0).fill(Color::WHITE)),
            );
        }
        list
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                phase: 0,
                region: RetainedRegion::new(),
                edit: TextEdit::new("unchanged sibling input"),
                root_views: Arc::clone(&views),
            },
            view,
            (400.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    assert!(rt_iso.core().tree.nodes.len() > 1000, "test view must exceed 1,000 nodes");
    assert_layout_parity(&rt_iso, &rt_full, "initial");

    for phase in [1u8, 2, 0] {
        rt_iso.stats.layout_nodes = 0;
        rt_iso.update_retained(|s, tx| {
            s.phase = phase;
            tx.instant();
            s.region.invalidate();
        });
        rt_full.update(|s, tx| {
            s.phase = phase;
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);

        assert_eq!(views_iso.load(Ordering::Relaxed), 1, "phase {phase}: root view must not re-run");
        assert_eq!(rt_iso.retained_stats().fallbacks, 0, "phase {phase}: no fallback expected");
        if rt_iso.core().commit.layout.supports_subtree_layout() {
            let last_computed = rt_iso.core().commit.layout.last_computed_nodes();
            assert!(
                last_computed > 0 && last_computed <= 24,
                "phase {phase}: expected subtree-bounded last_computed_nodes, got {last_computed} of {}",
                rt_iso.core().tree.nodes.len()
            );
            assert_eq!(
                rt_iso.stats.layout_nodes, last_computed,
                "phase {phase}: stats.layout_nodes must report subtree computed nodes"
            );
        }
        assert_layout_parity(&rt_iso, &rt_full, &format!("phase {phase}"));
    }

    // Subsequent viewport relayout must stay 100% consistent with full rebuild after subtree splices.
    rt_iso.set_viewport((460.0, 840.0), 1.0);
    rt_full.set_viewport((460.0, 840.0), 1.0);
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_layout_parity(&rt_iso, &rt_full, "post-splice relayout");
}

#[test]
fn multiple_definite_retained_regions_including_rtl_splice_via_subtree_layout() {
    struct State {
        step: u8,
        left: RetainedRegion,
        right: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let left_box = s
            .left
            .view("left", |s: &State, _| {
                row()
                    .key("l-body")
                    .w_full()
                    .h_full()
                    .gap(4.0)
                    .child(el().key("l-a").size(20.0 + f32::from(s.step) * 10.0, 16.0).fill(Color::WHITE))
                    .child(text(format!("L{}", s.step)).key("l-txt").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
            })
            .size(160.0, 36.0)
            .padding(4.0);

        let right_box = s
            .right
            .view("right", |s: &State, _| {
                row()
                    .key("r-body")
                    .w_full()
                    .h_full()
                    .gap(6.0)
                    .child(el().key("r-a").size(16.0 + f32::from(s.step) * 8.0, 14.0).fill(Color::WHITE))
                    .child(text(format!("R{}", s.step)).key("r-txt").font(TextStyle::new(12.0, 400.0)).color(Color::WHITE))
            })
            .size(160.0, 36.0)
            .padding(4.0)
            .dir(Direction::Rtl);

        let mut root = col()
            .size(400.0, 600.0)
            .child(row().key("header").size(400.0, 44.0).gap(12.0).child(left_box).child(right_box));
        for i in 0..300 {
            root = root.child(
                row()
                    .key(format!("s-{i}"))
                    .size(300.0, 10.0)
                    .child(el().key(format!("sc-{i}")).size(10.0, 8.0).fill(Color::WHITE)),
            );
        }
        root
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            State {
                step: 0,
                left: RetainedRegion::new(),
                right: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (400.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();

    rt_iso.stats.layout_nodes = 0;
    rt_iso.update_retained(|s, tx| {
        s.step = 2;
        tx.instant();
        s.left.invalidate();
        s.right.invalidate();
    });
    rt_full.update(|s, tx| {
        s.step = 2;
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);

    assert_eq!(views_iso.load(Ordering::Relaxed), 1);
    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().regions_rebuilt, 2);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    if rt_iso.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_iso.stats.layout_nodes > 0 && rt_iso.stats.layout_nodes <= 32,
            "expected two small subtrees solved, got {} of {}",
            rt_iso.stats.layout_nodes,
            rt_iso.core().tree.nodes.len()
        );
        assert!(
            rt_iso.core().commit.layout.last_computed_nodes() <= 16,
            "last_computed_nodes must reflect single subtree, got {}",
            rt_iso.core().commit.layout.last_computed_nodes()
        );
    }
    assert_layout_parity(&rt_iso, &rt_full, "dual definite + RTL");
}

#[test]
fn non_definite_percentage_and_shrink_containers_fall_back_to_root_solve_safely() {
    #[derive(Clone, Copy)]
    enum ContainerMode {
        ShrinkWrapAutoHeight,
        PercentageWidth,
        FlexShrinkNarrowParent,
    }

    struct State {
        mode: ContainerMode,
        child_w: f32,
        child_h: f32,
        region: RetainedRegion,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let host = s.region.view("host", |s: &State, _| {
            el().key("inner").size(s.child_w, s.child_h).fill(Color::WHITE)
        });
        let styled_host = match s.mode {
            ContainerMode::ShrinkWrapAutoHeight => host.w(300.0),
            ContainerMode::PercentageWidth => host.w_full().h(40.0),
            ContainerMode::FlexShrinkNarrowParent => host.size(200.0, 60.0).shrink(),
        };
        let top = match s.mode {
            ContainerMode::FlexShrinkNarrowParent => col().key("short").size(200.0, 40.0).child(styled_host),
            _ => styled_host,
        };
        let mut root = col().size(400.0, 400.0).child(top);
        for i in 0..80 {
            root = root.child(el().key(format!("sib-{i}")).size(200.0, 10.0).fill(Color::WHITE));
        }
        root
    }

    for (label, mode, init_w, init_h, next_w, next_h, expect_subtree, expect_fallback) in [
        ("shrink-wrap same height", ContainerMode::ShrinkWrapAutoHeight, 120.0, 30.0, 180.0, 30.0, true, false),
        ("shrink-wrap grows", ContainerMode::ShrinkWrapAutoHeight, 120.0, 30.0, 120.0, 64.0, false, true),
        ("percentage width", ContainerMode::PercentageWidth, 120.0, 20.0, 220.0, 24.0, true, false),
        ("flex-shrink short column", ContainerMode::FlexShrinkNarrowParent, 200.0, 60.0, 200.0, 20.0, false, true),
    ] {
        let make = || {
            let mut rt = Runtime::new(
                State {
                    mode,
                    child_w: init_w,
                    child_h: init_h,
                    region: RetainedRegion::new(),
                },
                view,
                (400.0, 400.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt
        };
        let mut rt_iso = make();
        let mut rt_full = make();

        rt_iso.stats.layout_nodes = 0;
        rt_iso.update_retained(|s, tx| {
            s.child_w = next_w;
            s.child_h = next_h;
            tx.instant();
            s.region.invalidate();
        });
        rt_full.update(|s, tx| {
            s.child_w = next_w;
            s.child_h = next_h;
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);

        if expect_subtree && rt_iso.core().commit.layout.supports_subtree_layout() {
            assert!(rt_iso.stats.layout_nodes > 0 && rt_iso.stats.layout_nodes <= 16, "{label}: expected subtree solve, got {}", rt_iso.stats.layout_nodes);
        } else {
            assert_eq!(rt_iso.stats.layout_nodes, rt_iso.core().tree.nodes.len(), "{label}: container must run full root solve");
        }
        if expect_fallback {
            assert_eq!(
                rt_iso.retained_stats().last_fallback,
                Some(RetainedFallbackReason::LayoutBoundsChanged),
                "{label}: box shift must trigger LayoutBoundsChanged fallback"
            );
        } else {
            assert_eq!(rt_iso.retained_stats().splices, 1, "{label}: splice should commit");
        }
        assert_layout_parity(&rt_iso, &rt_full, label);
    }
}

#[test]
fn baseline_ancestor_and_external_above_span_y_aspect_fit_fall_back_to_root_solve() {
    // 1. `items_baseline` ancestor: changing text font size inside a fixed-size RetainedRegion
    // shifts the container's first baseline and moves its sibling text in the baseline row.
    {
        struct BaselineState {
            big: bool,
            region: RetainedRegion,
        }
        fn baseline_view(s: &BaselineState, _: &mut Cx<BaselineState>) -> El {
            let mut root = col().size(400.0, 300.0).child(
                row()
                    .key("base-row")
                    .size(400.0, 64.0)
                    .items_baseline()
                    .child(
                        s.region
                            .view("base-region", |s: &BaselineState, _| {
                                let size = if s.big { 28.0 } else { 12.0 };
                                text("Alpha").key("reg-txt").font(TextStyle::new(size, 400.0)).color(Color::WHITE)
                            })
                            .size(160.0, 48.0),
                    )
                    .child(
                        text("Sibling")
                            .key("sib-txt")
                            .font(TextStyle::new(14.0, 400.0))
                            .color(Color::WHITE),
                    ),
            );
            for i in 0..60 {
                root = root.child(el().key(format!("b-{i}")).size(100.0, 6.0).fill(Color::WHITE));
            }
            root
        }

        let make = || {
            let mut rt = Runtime::new(
                BaselineState { big: false, region: RetainedRegion::new() },
                baseline_view,
                (400.0, 300.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt
        };
        let mut rt_iso = make();
        let mut rt_full = make();
        rt_iso.update_retained(|s, tx| {
            s.big = true;
            tx.instant();
            s.region.invalidate();
        });
        rt_full.update(|s, tx| {
            s.big = true;
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_eq!(rt_iso.stats.layout_nodes, rt_iso.core().tree.nodes.len());
        assert_layout_parity(&rt_iso, &rt_full, "items_baseline ancestor");
    }

    // 2. External `above`, `span_y_of`, and `aspect_fit` dependencies must fall back to root solve.
    #[derive(Clone, Copy)]
    enum DepKind {
        Above,
        SpanY,
        AspectFit,
    }
    struct DepState {
        kind: DepKind,
        shift: f32,
        region: RetainedRegion,
    }
    fn dep_view(s: &DepState, _: &mut Cx<DepState>) -> El {
        let region_box = s
            .region
            .view("dep-region", |s: &DepState, _| {
                col()
                    .key("dep-body")
                    .w_full()
                    .h_full()
                    .child(el().key("spacer").size(40.0, s.shift))
                    .child(el().key("anchor").size(60.0, 16.0).fill(Color::WHITE))
            })
            .size(200.0, 80.0);

        let mut root = col().size(400.0, 300.0).child(region_box);
        root = match s.kind {
            DepKind::Above => root.child(
                el().key("tip").size(48.0, 16.0).fill(Color::WHITE).above("anchor", 4.0),
            ),
            DepKind::SpanY => root.child(
                el().key("band")
                    .pin(Some(0.0), Some(0.0), Some(0.0), None)
                    .span_y_of("anchor")
                    .fill(Color::WHITE),
            ),
            DepKind::AspectFit => root.child(
                col().size(160.0, 90.0).child(el().key("pic").aspect_fit(16.0 / 9.0).fill(Color::WHITE)),
            ),
        };
        for i in 0..60 {
            root = root.child(el().key(format!("d-{i}")).size(100.0, 6.0).fill(Color::WHITE));
        }
        root
    }

    for (label, kind) in [
        ("external above", DepKind::Above),
        ("external span_y_of", DepKind::SpanY),
        ("external aspect_fit", DepKind::AspectFit),
    ] {
        let make = || {
            let mut rt = Runtime::new(
                DepState { kind, shift: 8.0, region: RetainedRegion::new() },
                dep_view,
                (400.0, 300.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt
        };
        let mut rt_iso = make();
        let mut rt_full = make();
        rt_iso.update_retained(|s, tx| {
            s.shift = 32.0;
            tx.instant();
            s.region.invalidate();
        });
        rt_full.update(|s, tx| {
            s.shift = 32.0;
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_eq!(
            rt_iso.stats.layout_nodes,
            rt_iso.core().tree.nodes.len(),
            "{label}: external layout dependency must fall back to root solve"
        );
        assert_layout_parity(&rt_iso, &rt_full, label);
    }
}

#[test]
fn focused_input_in_fixed_retained_region_splices_with_full_parity() {
    struct ComposerState {
        edit: TextEdit,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn view(s: &ComposerState, _: &mut Cx<ComposerState>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let composer = s
            .region
            .view("composer-region", |s: &ComposerState, _| {
                row()
                    .key("composer-row")
                    .w_full()
                    .h_full()
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("composer")
                            .single_line()
                            .size(280.0, 28.0)
                            .on_edit(|a: &mut ComposerState| &mut a.edit),
                    )
            })
            .size(300.0, 36.0);
        let mut root = col().key("root").size(360.0, 220.0).child(composer);
        for i in 0..40 {
            root = root.child(el().key(format!("row-{i}")).size(300.0, 4.0).fill(Color::WHITE));
        }
        root
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            ComposerState {
                edit: TextEdit::new("hel"),
                region: RetainedRegion::new(),
                root_views: Arc::clone(&views),
            },
            view,
            (360.0, 220.0),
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

    // 1. Typing characters + caret/selection updates inside the fixed-height region splice cleanly.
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
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views, "typing must skip root view()");
    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    assert_layout_parity(&rt_iso, &rt_full, "focused input retained insert");
    assert_eq!(
        rt_iso.core().focused_input().map(|i| i.edit.text.as_str()),
        Some("hello")
    );
    assert_eq!(
        rt_iso.core().focused_input().map(|i| (i.edit.anchor, i.edit.focus)),
        rt_full.core().focused_input().map(|i| (i.edit.anchor, i.edit.focus)),
    );
    assert_eq!(rt_iso.core().ime_area, rt_full.core().ime_area);

    // 2. Selection + undo stay bit-identical across retained splices.
    rt_iso.update_retained(|s, tx| {
        s.edit.anchor = 0;
        s.edit.focus = s.edit.text.len();
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.anchor = 0;
        s.edit.focus = s.edit.text.len();
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views);
    assert_eq!(rt_iso.retained_stats().splices, 2);
    assert_eq!(
        rt_iso.core().focused_input().map(|i| (i.edit.anchor, i.edit.focus)),
        rt_full.core().focused_input().map(|i| (i.edit.anchor, i.edit.focus)),
    );

    rt_iso.update_retained(|s, tx| {
        s.edit.undo();
        tx.instant();
        s.region.invalidate();
    });
    rt_full.update(|s, tx| {
        s.edit.undo();
        tx.instant();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), base_views);
    assert_eq!(rt_iso.retained_stats().splices, 3);
    assert_eq!(
        rt_iso.core().focused_input().map(|i| i.edit.text.as_str()),
        rt_full.core().focused_input().map(|i| i.edit.text.as_str()),
    );
    assert_layout_parity(&rt_iso, &rt_full, "focused input retained undo");
}

#[test]
fn focused_input_retained_region_falls_back_on_wrap_growth_secure_and_focus_change() {
    // 1. Auto-height multiline input: same-line edit splices, 2nd-line wrap falls back via LayoutBoundsChanged.
    struct WrapState {
        edit: TextEdit,
        swap_model: bool,
        other_edit: TextEdit,
        hide_input: bool,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn wrap_view(s: &WrapState, _: &mut Cx<WrapState>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let box_el = s
            .region
            .view("auto-composer", |s: &WrapState, _| {
                if s.hide_input {
                    el().key("empty").size(200.0, 20.0)
                } else if s.swap_model {
                    text_input(&s.other_edit, TextStyle::new(14.0, 400.0))
                        .key("composer-b")
                        .w(200.0)
                        .on_edit(|a: &mut WrapState| &mut a.other_edit)
                } else {
                    text_input(&s.edit, TextStyle::new(14.0, 400.0))
                        .key("composer")
                        .w(200.0)
                        .on_edit(|a: &mut WrapState| &mut a.edit)
                }
            })
            .w(220.0);
        col()
            .key("root")
            .size(300.0, 200.0)
            .child(box_el)
            .child(el().key("below").size(220.0, 24.0).fill(Color::WHITE))
    }

    let views = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        WrapState {
            edit: TextEdit::new("a"),
            swap_model: false,
            other_edit: TextEdit::new("b"),
            hide_input: false,
            region: RetainedRegion::new(),
            root_views: Arc::clone(&views),
        },
        wrap_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.click("composer");
    rt.frame(DT);
    let base_views = views.load(Ordering::Relaxed);

    // Same-line insert keeps container height fixed -> CommitKind::Retained succeeds.
    rt.update_retained(|s, tx| {
        s.edit.insert("b");
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(DT);
    assert_eq!(views.load(Ordering::Relaxed), base_views);
    assert_eq!(rt.retained_stats().splices, 1);

    // Newline grows auto-height container -> LayoutBoundsChanged fallback rebuilds cleanly.
    rt.update_retained(|s, tx| {
        s.edit.insert("\nline 2");
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(DT);
    assert_eq!(views.load(Ordering::Relaxed), base_views + 1);
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(RetainedFallbackReason::LayoutBoundsChanged),
    );

    // Moving focus to a different key ("composer" -> "composer-b") fails closed via FocusOrIme.
    let v_before_swap = views.load(Ordering::Relaxed);
    rt.update_retained(|s, tx| {
        s.other_edit.focused = true;
        s.swap_model = true;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(DT);
    assert_eq!(views.load(Ordering::Relaxed), v_before_swap + 1);
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(RetainedFallbackReason::FocusOrIme),
    );

    // Removing the focused TextInput from the region fails closed via FocusOrIme.
    let v_before_hide = views.load(Ordering::Relaxed);
    rt.update_retained(|s, tx| {
        s.hide_input = true;
        tx.instant();
        s.region.invalidate();
    });
    rt.frame(DT);
    assert_eq!(views.load(Ordering::Relaxed), v_before_hide + 1);
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(RetainedFallbackReason::FocusOrIme),
    );

    // 2. Secure input (`is_secure()`) always fails closed via FocusOrIme.
    struct SecState {
        secret: TextEdit,
        region: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }
    fn sec_view(s: &SecState, _: &mut Cx<SecState>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        col().size(280.0, 120.0).child(
            s.region
                .view("sec-region", |s: &SecState, _| {
                    text_input(&s.secret, TextStyle::new(14.0, 400.0))
                        .key("pw")
                        .single_line()
                        .size(220.0, 28.0)
                        .on_edit(|a: &mut SecState| &mut a.secret)
                })
                .size(240.0, 36.0),
        )
    }
    let sec_views = Arc::new(AtomicUsize::new(0));
    let mut rt_sec = Runtime::new(
        SecState {
            secret: TextEdit::new("pw").secure(),
            region: RetainedRegion::new(),
            root_views: Arc::clone(&sec_views),
        },
        sec_view,
        (280.0, 120.0),
        Env::new(true, 1.0),
    );
    rt_sec.frame(0.0);
    rt_sec.click("pw");
    rt_sec.frame(DT);
    let sec_base = sec_views.load(Ordering::Relaxed);
    rt_sec.update_retained(|s, tx| {
        s.secret.insert("x");
        tx.instant();
        s.region.invalidate();
    });
    rt_sec.frame(DT);
    assert_eq!(sec_views.load(Ordering::Relaxed), sec_base + 1);
    assert_eq!(rt_sec.retained_stats().splices, 0);
    assert_eq!(
        rt_sec.retained_stats().last_fallback,
        Some(RetainedFallbackReason::UnsupportedSubtree),
    );
}

fn assert_node_index_exact<S: 'static>(rt: &Runtime<S>, label: &str) {
    let tree = &rt.core().tree;
    assert_eq!(tree.node_index.len(), tree.nodes.len(), "{label}: node_index len mismatch");
    assert!(tree.node_index.is_synced_len(tree.nodes.len()), "{label}: node_index must be synced");
    for (i, n) in tree.nodes.iter().enumerate() {
        assert_eq!(tree.node_index.get(&n.id).copied(), Some(i), "{label}: mismatch at {i}");
    }
}

#[test]
fn retained_splice_keeps_node_index_exact_across_same_size_grow_shrink_and_fallback() {
    struct State {
        a_keys: &'static [&'static str],
        b_keys: &'static [&'static str],
        a_w: f32,
        a: RetainedRegion,
        b: RetainedRegion,
        fb_h: f32,
        fb_keys: &'static [&'static str],
        fb: RetainedRegion,
        root_views: Arc<AtomicUsize>,
    }

    fn mk_row(keys: &[&str], w: f32, body_key: &'static str) -> El {
        let mut r = row().key(body_key).w_full().h_full().gap(2.0);
        for &k in keys {
            r = r.child(el().key(k).size(w, 12.0).fill(Color::WHITE));
        }
        r
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.root_views.fetch_add(1, Ordering::Relaxed);
        let mut root = col().key("root").size(360.0, 500.0);
        for i in 0..4 {
            root = root.child(el().key(format!("pre-{i}")).size(100.0, 4.0).padding(1.0));
        }
        root = root
            .child(s.a.view("reg-a", |st: &State, _| mk_row(st.a_keys, st.a_w, "a-body")).size(260.0, 32.0).padding(4.0))
            .child(el().key("mid-0").size(100.0, 4.0).padding(1.0))
            .child(el().key("mid-1").size(100.0, 4.0).padding(1.0))
            .child(s.b.view("reg-b", |st: &State, _| mk_row(st.b_keys, 12.0, "b-body")).size(260.0, 32.0).padding(4.0))
            .child(
                s.fb.view("reg-fb", |st: &State, _| {
                    let mut r = row().key("fb-body").gap(2.0);
                    for &k in st.fb_keys {
                        r = r.child(el().key(k).size(12.0, st.fb_h).fill(Color::WHITE));
                    }
                    r
                })
                .w(260.0),
            );
        for i in 0..4 {
            root = root.child(el().key(format!("tail-{i}")).size(100.0, 4.0).padding(2.0));
        }
        root
    }

    let make = || {
        let views = Arc::new(AtomicUsize::new(0));
        let state = State {
            a_keys: &["a1", "a2"],
            b_keys: &["b1", "b2", "b3"],
            a_w: 10.0,
            a: RetainedRegion::new(),
            b: RetainedRegion::new(),
            fb_h: 14.0,
            fb_keys: &["f1", "f2"],
            fb: RetainedRegion::new(),
            root_views: Arc::clone(&views),
        };
        let mut rt = Runtime::new(state, view, (360.0, 500.0), Env::new(true, 1.0));
        rt.frame(0.0);
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();
    let id_of = |rt: &Runtime<State>, k: &str| {
        rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(k)).unwrap().id
    };
    let (a1_id, a2_id, b1_id, b2_id, b3_id, f2_id) = (
        id_of(&rt_iso, "a1"),
        id_of(&rt_iso, "a2"),
        id_of(&rt_iso, "b1"),
        id_of(&rt_iso, "b2"),
        id_of(&rt_iso, "b3"),
        id_of(&rt_iso, "f2"),
    );
    assert_node_index_exact(&rt_iso, "init");

    type Step = (&'static str, &'static [&'static str], &'static [&'static str], f32, bool, bool);
    const GROWN: &[&str] = &["a3", "a4", "a5", "a6", "a7", "a8", "a9", "a10", "a11", "a12", "a13"];
    let steps: &[Step] = &[
        ("same-size same-ids", &["a1", "a2"], &["b1", "b2", "b3"], 14.0, true, false),
        ("same-size swap-id", &["a1", "a3"], &["b1", "b2", "b3"], 14.0, true, false),
        ("grow within pow2", &["a1", "a3", "a4"], &["b1", "b2", "b3"], 14.0, true, false),
        ("grow past pow2", GROWN, &["b1", "b2", "b3"], 14.0, true, false),
        ("shrink within hysteresis", &["a13"], &["b1", "b2", "b3"], 14.0, true, false),
        ("dual opposite shift", &["a13", "a14", "a15"], &["b3"], 14.0, true, true),
    ];
    let mut a3_id = None;
    let mut a13_id = None;
    for &(label, ak, bk, aw, inv_a, inv_b) in steps {
        rt_iso.update_retained(|s, tx| {
            (s.a_keys, s.b_keys, s.a_w) = (ak, bk, aw);
            tx.instant();
            if inv_a { s.a.invalidate(); }
            if inv_b { s.b.invalidate(); }
        });
        rt_full.update(|s, tx| { (s.a_keys, s.b_keys, s.a_w) = (ak, bk, aw); tx.instant(); });
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_eq!(views_iso.load(Ordering::Relaxed), 1, "{label}: root view must not re-run");
        assert_eq!(rt_iso.retained_stats().fallbacks, 0, "{label}: unexpected fallback");
        assert_node_index_exact(&rt_iso, label);
        assert_layout_parity(&rt_iso, &rt_full, label);
        let idx = &rt_iso.core().tree.node_index;
        match label {
            "same-size swap-id" => {
                assert!(!idx.contains_key(&a2_id) && idx.contains_key(&a1_id));
                a3_id = Some(id_of(&rt_iso, "a3"));
            }
            "grow past pow2" => {
                assert!(idx.contains_key(&a3_id.unwrap()) && !idx.contains_key(&a1_id));
                a13_id = Some(id_of(&rt_iso, "a13"));
            }
            "shrink within hysteresis" => {
                assert!(!idx.contains_key(&a3_id.unwrap()) && idx.contains_key(&a13_id.unwrap()));
            }
            "dual opposite shift" => {
                assert!(!idx.contains_key(&b1_id) && !idx.contains_key(&b2_id));
                assert!(idx.contains_key(&b3_id) && idx.contains_key(&a13_id.unwrap()));
            }
            _ => {}
        }
    }

    // Auto-height definite-width container takes optimistic subtree solve at constant height; growing height triggers full rebuild.
    rt_iso.stats.layout_nodes = 0;
    rt_iso.update_retained(|s, tx| { s.fb_keys = &["f1", "f3"]; tx.instant(); s.fb.invalidate(); });
    rt_full.update(|s, tx| { s.fb_keys = &["f1", "f3"]; tx.instant(); });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert!(rt_iso.stats.layout_nodes > 0 && rt_iso.stats.layout_nodes <= 16);
    assert!(!rt_iso.core().tree.node_index.contains_key(&f2_id));
    assert_node_index_exact(&rt_iso, "root-solve fallback same height");
    assert_layout_parity(&rt_iso, &rt_full, "root-solve fallback same height");

    rt_iso.update_retained(|s, tx| { s.fb_h = 36.0; tx.instant(); s.fb.invalidate(); });
    rt_full.update(|s, tx| { s.fb_h = 36.0; tx.instant(); });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_eq!(views_iso.load(Ordering::Relaxed), 2);
    assert_eq!(rt_iso.retained_stats().last_fallback, Some(RetainedFallbackReason::LayoutBoundsChanged));
    assert_node_index_exact(&rt_iso, "layout-bounds fallback");
    assert_layout_parity(&rt_iso, &rt_full, "layout-bounds fallback");
}