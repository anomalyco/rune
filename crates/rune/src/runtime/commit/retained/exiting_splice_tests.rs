//! Regression tests verifying that isolated `RetainedRegion` splices continue while unrelated
//! exterior elements animate out, and still fail closed with `ExitingNodesActive` when an exiting
//! node overlaps the dirty region, collapses along its ancestor spine, or participates in
//! matched-geometry / flight motion.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::{
    Color, Cx, El, Env, RetainedFallbackReason, RetainedRegion, Runtime, Transition, col, el, row,
    text,
};
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

const DT: f64 = 1.0 / 60.0;

fn assert_instances_bit_identical(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(ia.rect.map(f32::to_bits), ib.rect.map(f32::to_bits), "{label}[{idx}].rect");
        assert_eq!(ia.radii.map(f32::to_bits), ib.radii.map(f32::to_bits), "{label}[{idx}].radii");
        assert_eq!(ia.fill.map(f32::to_bits), ib.fill.map(f32::to_bits), "{label}[{idx}].fill");
        assert_eq!(
            ia.border.map(f32::to_bits),
            ib.border.map(f32::to_bits),
            "{label}[{idx}].border"
        );
        assert_eq!(
            ia.params.map(f32::to_bits),
            ib.params.map(f32::to_bits),
            "{label}[{idx}].params"
        );
        assert_eq!(ia.uv.map(f32::to_bits), ib.uv.map(f32::to_bits), "{label}[{idx}].uv");
        assert_eq!(ia.clip.map(f32::to_bits), ib.clip.map(f32::to_bits), "{label}[{idx}].clip");
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
        assert_eq!(ia.kind(), ib.kind(), "{label}[{idx}].kind");
    }
}

fn assert_frame_parity<S: 'static>(rt_iso: &Runtime<S>, rt_full: &Runtime<S>, label: &str) {
    assert_eq!(
        rt_iso.core().tree.has_exiting(),
        rt_full.core().tree.has_exiting(),
        "{label}: exiting presence diverged"
    );
    assert_eq!(
        rt_iso.core().tree.exiting_count(),
        rt_full.core().tree.exiting_count(),
        "{label}: exiting count diverged"
    );
    assert_eq!(
        rt_iso.core().commit.layout.live_count(),
        rt_iso.core().tree.present_count(),
        "{label}: layout live_count drifted from present_count"
    );
    assert_eq!(rt_iso.paint_keep_mismatches(), 0, "{label}: rt_iso PaintKeep mismatch");
    assert_eq!(rt_full.paint_keep_mismatches(), 0, "{label}: rt_full PaintKeep mismatch");
    assert_instances_bit_identical(rt_iso.instances(), rt_full.instances(), label);
}

#[test]
fn retained_region_splices_during_outside_absolute_exit_with_instance_parity() {
    struct State {
        region: RetainedRegion,
        tick: u32,
        show_tip: bool,
        views: Rc<Cell<u32>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let meter = el().key("meter").size(120.0, 24.0).retained(&s.region, |s: &State, _| {
            el()
                .key("bar")
                .w(10.0 + (s.tick % 90) as f32)
                .h(20.0)
                .fill(Color::WHITE)
        });
        let cells = (0..8).map(|i| {
            el().key(format!("c{i}"))
                .size(28.0, 24.0)
                .fill(Color::WHITE.alpha(0.1 + (i % 3) as f32 * 0.1))
        });
        let tip = el()
            .key("tip")
            .absolute(200.0, 80.0)
            .size(100.0, 32.0)
            .fill(Color::WHITE.alpha(0.85))
            .transition(Transition::opacity())
            .child(text("leaving").key("tip-label"));
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(Color::BLACK)
            .child(meter)
            .child(row().key("cells").w_full().children(cells))
            .children(s.show_tip.then_some(tip))
    }

    let make = || {
        let views = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            State { region: RetainedRegion::new(), tick: 0, show_tip: true, views: Rc::clone(&views) },
            view,
            (400.0, 240.0),
            Env::new(true, 2.0),
        );
        rt.set_paint_keep_strict(true);
        for _ in 0..30 {
            rt.frame(DT);
        }
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();

    // Start fading out the unrelated absolute tooltip on both runtimes.
    for rt in [&mut rt_iso, &mut rt_full] {
        rt.update(|s, tx| {
            s.show_tip = false;
            tx.animated();
        });
        rt.frame(DT);
    }
    assert!(rt_iso.core().tree.has_exiting(), "tooltip must still be exiting after first frame");
    assert_frame_parity(&rt_iso, &rt_full, "exit-start");

    let region_id = rt_iso.state.region.id();
    let base_views = views_iso.get();
    let base_stats = rt_iso.retained_stats();
    let mut exiting_frames = 0u64;
    let mut total_frames = 0u64;
    let mut post_exit_frames = 0u64;

    for step in 0..120 {
        let was_exiting = rt_iso.core().tree.has_exiting();
        if was_exiting {
            assert!(
                !rt_iso.core().can_splice_retained_in_place(&rt_iso.transaction(), region_id, &[]),
                "exterior-clean shortcut must stay disabled while exiting nodes exist"
            );
            exiting_frames += 1;
        }
        rt_iso.update(|s, tx| {
            s.tick += 1;
            let token = s.region.token();
            tx.retained_only(token.clone());
            tx.invalidate_region(token);
        });
        rt_full.update(|s, _| {
            s.tick += 1;
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);
        total_frames += 1;

        assert_frame_parity(&rt_iso, &rt_full, &format!("step-{step}"));
        assert_eq!(views_iso.get(), base_views, "step {step}: root view() must not run");
        assert_eq!(
            rt_iso.retained_stats().splices,
            base_stats.splices + total_frames,
            "step {step}: expected isolated splice"
        );
        assert_eq!(
            rt_iso.retained_stats().fallbacks,
            base_stats.fallbacks,
            "step {step}: unexpected fallback {:?}",
            rt_iso.retained_stats().last_fallback
        );

        if !rt_iso.core().tree.has_exiting() {
            post_exit_frames += 1;
            if post_exit_frames >= 3 {
                break;
            }
        }
    }

    assert!(exiting_frames >= 3, "expected multiple exiting frames, saw {exiting_frames}");
    assert!(!rt_iso.core().tree.has_exiting(), "tooltip exit must finish within 120 frames");
}

#[test]
fn retained_region_splices_during_disjoint_pane_collapsing_row_exit() {
    struct State {
        region: RetainedRegion,
        tick: u32,
        show_row: bool,
        views: Rc<Cell<u32>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let sidebar = col()
            .key("sidebar")
            .w(160.0)
            .h_full()
            .children(s.show_row.then(|| {
                el().key("leaving-row")
                    .w_full()
                    .h(28.0)
                    .fill(Color::WHITE.alpha(0.75))
                    .transition(Transition::opacity().hold_layout())
            }))
            .child(el().key("stay-row").w_full().h(28.0).fill(Color::WHITE.alpha(0.35)));
        let main = col().key("main").w(240.0).h_full().child(
            el().key("meter").size(140.0, 24.0).retained(&s.region, |s: &State, _| {
                el()
                    .key("bar")
                    .w(12.0 + (s.tick % 100) as f32)
                    .h(20.0)
                    .fill(Color::WHITE)
            }),
        );
        row().key("root").w_full().h_full().fill(Color::BLACK).child(sidebar).child(main)
    }

    let make = || {
        let views = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            State { region: RetainedRegion::new(), tick: 0, show_row: true, views: Rc::clone(&views) },
            view,
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        for _ in 0..30 {
            rt.frame(DT);
        }
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();

    for rt in [&mut rt_iso, &mut rt_full] {
        rt.update(|s, tx| {
            s.show_row = false;
            tx.animated();
        });
        rt.frame(DT);
    }
    assert!(rt_iso.core().tree.has_exiting(), "sidebar row must be exiting");
    assert!(
        rt_iso.core().tree.exiting_slots_slice().iter().any(|&s| rt_iso.core().tree.node(s).collapsing()),
        "sidebar row must be actively collapsing with hold_layout"
    );
    assert_frame_parity(&rt_iso, &rt_full, "sidebar-exit-start");

    let base_views = views_iso.get();
    let base_splices = rt_iso.retained_stats().splices;
    let mut exiting_frames = 0u64;
    for step in 0..120 {
        if rt_iso.core().tree.has_exiting() {
            exiting_frames += 1;
        }
        rt_iso.update_retained(|s, _| {
            s.tick += 1;
            s.region.invalidate();
        });
        rt_full.update(|s, _| {
            s.tick += 1;
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_frame_parity(&rt_iso, &rt_full, &format!("sidebar-step-{step}"));
        assert_eq!(views_iso.get(), base_views, "step {step}: root view() must not run");
        assert_eq!(rt_iso.retained_stats().splices, base_splices + (step as u64) + 1);
        assert_eq!(rt_iso.retained_stats().fallbacks, 0);
        if !rt_iso.core().tree.has_exiting() {
            break;
        }
    }
    assert!(exiting_frames >= 2, "expected multiple exiting frames, saw {exiting_frames}");
    assert!(!rt_iso.core().tree.has_exiting(), "sidebar row exit must settle");
}

#[test]
fn retained_region_grows_and_shrinks_children_while_outside_element_exits() {
    struct State {
        region: RetainedRegion,
        count: usize,
        show_tip: bool,
        views: Rc<Cell<u32>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let strip = el().key("strip").size(200.0, 24.0).retained(&s.region, |s: &State, _| {
            row().key("inner").w_full().h_full().children((0..s.count).map(|i| {
                el().key(format!("p{i}"))
                    .size(16.0, 16.0)
                    .fill(Color::WHITE.alpha(0.2 + (i % 4) as f32 * 0.2))
            }))
        });
        let tip = el()
            .key("tip")
            .absolute(240.0, 60.0)
            .size(80.0, 30.0)
            .fill(Color::WHITE.alpha(0.65))
            .transition(Transition::opacity());
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(Color::BLACK)
            .child(strip)
            .children(s.show_tip.then_some(tip))
    }

    let make = || {
        let views = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            State { region: RetainedRegion::new(), count: 2, show_tip: true, views: Rc::clone(&views) },
            view,
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        for _ in 0..30 {
            rt.frame(DT);
        }
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();

    for rt in [&mut rt_iso, &mut rt_full] {
        rt.update(|s, tx| {
            s.show_tip = false;
            tx.animated();
        });
        rt.frame(DT);
    }
    assert!(rt_iso.core().tree.has_exiting());

    let base_views = views_iso.get();
    for (idx, next_count) in [5usize, 1, 4, 0, 3].into_iter().enumerate() {
        rt_iso.update_retained(|s, tx| {
            s.count = next_count;
            tx.instant();
            s.region.invalidate();
        });
        rt_full.update(|s, tx| {
            s.count = next_count;
            tx.instant();
        });
        rt_iso.frame(DT);
        rt_full.frame(DT);
        assert_frame_parity(&rt_iso, &rt_full, &format!("resize-{idx}-count-{next_count}"));
        assert_eq!(views_iso.get(), base_views);
        assert_eq!(rt_iso.retained_stats().splices, (idx as u64) + 1);
        assert_eq!(rt_iso.retained_stats().fallbacks, 0);
    }
}

#[test]
fn retained_region_scopes_interior_exit_and_second_exit_during_splice() {
    struct State {
        region_a: RetainedRegion,
        region_b: RetainedRegion,
        show_tip: bool,
        show_badge: bool,
        tick_a: u32,
        tick_b: u32,
        views: Rc<Cell<u32>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let a = el().key("a").size(160.0, 40.0).retained(&s.region_a, |s: &State, _| {
            row()
                .key("a-inner")
                .w_full()
                .h_full()
                .child(el().key("a-bar").w(10.0 + s.tick_a as f32).h(20.0).fill(Color::WHITE))
                .children(s.show_badge.then(|| {
                    el().key("badge")
                        .size(24.0, 20.0)
                        .fill(Color::WHITE.alpha(0.55))
                        .transition(Transition::opacity())
                }))
        });
        let b = el().key("b").size(160.0, 40.0).retained(&s.region_b, |s: &State, _| {
            el().key("b-bar").w(10.0 + s.tick_b as f32).h(20.0).fill(Color::WHITE.alpha(0.45))
        });
        let tip = el()
            .key("tip")
            .absolute(220.0, 20.0)
            .size(80.0, 30.0)
            .fill(Color::WHITE.alpha(0.9))
            .transition(Transition::opacity());
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(Color::BLACK)
            .child(a)
            .child(b)
            .children(s.show_tip.then_some(tip))
    }

    let make = || {
        let views = Rc::new(Cell::new(0));
        let mut rt = Runtime::new(
            State {
                region_a: RetainedRegion::new(),
                region_b: RetainedRegion::new(),
                show_tip: true,
                show_badge: true,
                tick_a: 0,
                tick_b: 0,
                views: Rc::clone(&views),
            },
            view,
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        for _ in 0..30 {
            rt.frame(DT);
        }
        (rt, views)
    };

    let (mut rt_iso, views_iso) = make();
    let (mut rt_full, _) = make();

    // 1. Start outside `tip` exit.
    for rt in [&mut rt_iso, &mut rt_full] {
        rt.update(|s, tx| {
            s.show_tip = false;
            tx.animated();
        });
        rt.frame(DT);
    }
    assert!(rt_iso.core().tree.has_exiting());

    // 2. While `tip` is exiting, splice `region_a` to start a second exit (`badge`) inside it.
    let base_views = views_iso.get();
    rt_iso.update_retained(|s, tx| {
        s.show_badge = false;
        tx.animated();
        s.region_a.invalidate();
    });
    rt_full.update(|s, tx| {
        s.show_badge = false;
        tx.animated();
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_frame_parity(&rt_iso, &rt_full, "second-exit-started");
    assert_eq!(views_iso.get(), base_views);
    assert_eq!(rt_iso.retained_stats().splices, 1);
    assert!(
        rt_iso.elements().iter().any(|e| e.key.as_deref() == Some("badge") && e.exiting),
        "badge must now be exiting inside region_a"
    );

    // 3. Unrelated `region_b` still splices while both `tip` and `region_a/badge` are exiting.
    rt_iso.update_retained(|s, _| {
        s.tick_b += 5;
        s.region_b.invalidate();
    });
    rt_full.update(|s, _| {
        s.tick_b += 5;
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_frame_parity(&rt_iso, &rt_full, "region-b-splices-during-a-exit");
    assert_eq!(views_iso.get(), base_views);
    assert_eq!(rt_iso.retained_stats().splices, 2);
    assert_eq!(rt_iso.retained_stats().fallbacks, 0);

    // 4. Invalidating `region_a` while its own `badge` is exiting must fall back cleanly.
    rt_iso.update_retained(|s, _| {
        s.tick_a += 5;
        s.region_a.invalidate();
    });
    rt_full.update(|s, _| {
        s.tick_a += 5;
    });
    rt_iso.frame(DT);
    rt_full.frame(DT);
    assert_frame_parity(&rt_iso, &rt_full, "region-a-fallback-during-own-exit");
    assert_eq!(rt_iso.retained_stats().splices, 2);
    assert_eq!(rt_iso.retained_stats().fallbacks, 1);
    assert_eq!(
        rt_iso.retained_stats().last_fallback,
        Some(RetainedFallbackReason::ExitingNodesActive)
    );
}

#[test]
fn retained_region_falls_back_for_collapsing_spine_sibling_and_matched_exit() {
    struct SpineState {
        region: RetainedRegion,
        show_row: bool,
        tick: u32,
    }

    fn spine_view(s: &SpineState, _: &mut Cx<SpineState>) -> El {
        col()
            .key("root")
            .w_full()
            .h_full()
            .children(s.show_row.then(|| {
                el().key("row")
                    .w_full()
                    .h(30.0)
                    .fill(Color::WHITE.alpha(0.7))
                    .transition(Transition::opacity().hold_layout())
            }))
            .child(el().key("meter").size(120.0, 20.0).retained(&s.region, |s: &SpineState, _| {
                el().key("bar").w(10.0 + s.tick as f32).h(20.0).fill(Color::WHITE)
            }))
    }

    let mut rt = Runtime::new(
        SpineState { region: RetainedRegion::new(), show_row: true, tick: 0 },
        spine_view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    for _ in 0..30 {
        rt.frame(DT);
    }
    rt.update(|s, tx| {
        s.show_row = false;
        tx.animated();
    });
    rt.frame(DT);
    assert!(rt.core().tree.has_exiting());
    assert!(
        rt.core().tree.exiting_slots_slice().iter().any(|&s| rt.core().tree.node(s).collapsing()),
        "spine sibling must be actively collapsing with hold_layout"
    );

    rt.update_retained(|s, _| {
        s.tick += 1;
        s.region.invalidate();
    });
    rt.frame(DT);
    assert_eq!(rt.retained_stats().splices, 0);
    assert_eq!(rt.retained_stats().fallbacks, 1);
    assert_eq!(
        rt.retained_stats().last_fallback,
        Some(RetainedFallbackReason::ExitingNodesActive)
    );

    // Once the collapsing sibling settles, splicing resumes.
    for _ in 0..120 {
        if !rt.core().tree.has_exiting() {
            break;
        }
        rt.frame(DT);
    }
    assert!(!rt.core().tree.has_exiting());
    rt.update_retained(|s, _| {
        s.tick += 1;
        s.region.invalidate();
    });
    rt.frame(DT);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Exiting matched-geometry element elsewhere must also fail closed.
    struct MatchedState {
        region: RetainedRegion,
        show_hero: bool,
        tick: u32,
    }

    fn matched_view(s: &MatchedState, _: &mut Cx<MatchedState>) -> El {
        col()
            .key("root")
            .w_full()
            .h_full()
            .child(el().key("meter").size(120.0, 20.0).retained(&s.region, |s: &MatchedState, _| {
                el().key("bar").w(10.0 + s.tick as f32).h(20.0).fill(Color::WHITE)
            }))
            .children(s.show_hero.then(|| {
                el().key("hero")
                    .absolute(180.0, 40.0)
                    .size(48.0, 48.0)
                    .fill(Color::WHITE.alpha(0.8))
                    .matched("hero-id")
                    .transition(Transition::opacity())
            }))
    }

    let mut rt_m = Runtime::new(
        MatchedState { region: RetainedRegion::new(), show_hero: true, tick: 0 },
        matched_view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    rt_m.set_paint_keep_strict(true);
    for _ in 0..30 {
        rt_m.frame(DT);
    }
    rt_m.update(|s, tx| {
        s.show_hero = false;
        tx.animated();
    });
    rt_m.frame(DT);
    assert!(rt_m.core().tree.has_exiting());

    rt_m.update_retained(|s, _| {
        s.tick += 1;
        s.region.invalidate();
    });
    rt_m.frame(DT);
    assert_eq!(rt_m.retained_stats().splices, 0);
    assert_eq!(rt_m.retained_stats().fallbacks, 1);
    assert_eq!(
        rt_m.retained_stats().last_fallback,
        Some(RetainedFallbackReason::ExitingNodesActive)
    );
    assert_eq!(rt_m.paint_keep_mismatches(), 0);
}
