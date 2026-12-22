//! Unit and integration tests for `El::anchored_fit` / `El::anchored_rect_fit` zoom round-trips,
//! zero-length overlays in exhausted room, and `LayoutBoundary` admission alongside zoomed or
//! overflow-suppressed exterior overlays.

use std::borrow::Cow;

use super::{cross_fit_bound, fit_bound, is_suppressed_tree, unzoom_fit_bound};
use crate::el::{Align, Anchor, GrowthSpec, Side, col, el, row};
use crate::runtime::{MRect, Runtime};
use crate::{Color, Cx, El, Env, ScrollSpec};

const DT: f64 = 1.0 / 120.0;

fn test_anchor(side: Side, gap: f32) -> Anchor {
    Anchor {
        key: String::new(),
        rect: None,
        side,
        align: Align::Start,
        gap,
        margin: Anchor::DEFAULT_MARGIN,
        fit: true,
        unscaled: false,
        round: false,
        backdrop: false,
        flip: true,
        flip_align: true,
        shift: true,
    }
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.core()
        .tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn rect_bits(r: MRect) -> [u32; 4] {
    [r.x.to_bits(), r.y.to_bits(), r.w.to_bits(), r.h.to_bits()]
}

fn assert_nodes_bit_exact<S: 'static>(rt_cand: &Runtime<S>, rt_ref: &Runtime<S>, label: &str) {
    let cand_core = rt_cand.core();
    let ref_core = rt_ref.core();
    let cand_tree = &cand_core.tree;
    let ref_tree = &ref_core.tree;
    assert_eq!(cand_tree.live_len(), ref_tree.live_len(), "{label}: node count mismatch");
    for (i, ((sa, a), (sb, b))) in cand_tree.walk_nodes().zip(ref_tree.walk_nodes()).enumerate() {
        let p = a.path.as_str();
        assert_eq!(p, b.path.as_str(), "{label}: path mismatch at {i}");
        assert_eq!(a.key, b.key, "{label}: key mismatch at {i} ({p:?})");
        assert_eq!(
            a.parent().and_then(|pp| cand_tree.get_node(pp)).map(|n| n.path.as_str()),
            b.parent().and_then(|pp| ref_tree.get_node(pp)).map(|n| n.path.as_str()),
            "{label}: parent mismatch at {i} ({p:?})"
        );
        assert_eq!(
            rect_bits(cand_core.node_local(sa)),
            rect_bits(ref_core.node_local(sb)),
            "{label}: local mismatch at {i} ({p:?})"
        );
        assert_eq!(
            cand_core.node_target(sa).map(f32::to_bits),
            ref_core.node_target(sb).map(f32::to_bits),
            "{label}: target mismatch at {i} ({p:?})"
        );
        let ra = a.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.resolved_anchor);
        let rb = b.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.resolved_anchor);
        assert_eq!(ra, rb, "{label}: resolved_anchor mismatch at {i} ({p:?})");
    }
    assert_eq!(
        cand_core.commit.reuse.above_fit_styles.len(),
        ref_core.commit.reuse.above_fit_styles.len(),
        "{label}: above_fit_styles len mismatch"
    );
}

#[test]
fn unzoom_fit_bound_never_rounds_above_window_bound() {
    for (bound, k) in [
        (f32::NAN, 1.4),
        (f32::INFINITY, 1.4),
        (f32::NEG_INFINITY, 1.4),
        (100.0, f32::NAN),
        (100.0, f32::INFINITY),
        (100.0, f32::NEG_INFINITY),
        (100.0, 0.0),
        (100.0, -0.0),
        (100.0, -1.5),
        (f32::MAX, 0.5),
        (f32::MAX, 1e-3),
    ] {
        assert_eq!(
            unzoom_fit_bound(bound, k),
            None,
            "expected None for bound={bound} k={k}"
        );
    }

    for (bound, k) in [
        (0.0, 1.4),
        (-0.0, 1.4),
        (-10.0, 1.4),
        (f32::from_bits(1), 1e6),
    ] {
        let q = unzoom_fit_bound(bound, k)
            .unwrap_or_else(|| panic!("expected Some(0.0) for bound={bound} k={k}"));
        assert_eq!(
            q.to_bits(),
            0.0_f32.to_bits(),
            "expected canonical +0.0 for bound={bound} k={k}, got {q}"
        );
    }

    let zooms: [f32; 21] = [
        f32::from_bits(1),
        f32::MIN_POSITIVE,
        1e-3,
        0.3,
        0.7,
        0.9,
        1.0,
        1.1,
        1.15,
        1.2,
        1.25,
        1.3,
        1.4,
        1.6,
        1.7,
        1.8,
        1.9,
        2.3,
        3.0,
        1e6,
        f32::MAX,
    ];
    let mut bounds: Vec<f32> = (0..=512).map(|v| v as f32).collect();
    bounds.extend_from_slice(&[
        f32::from_bits(1),
        f32::MIN_POSITIVE,
        624.0,
        784.0,
        1024.0,
        1e6,
        1e20,
        f32::MAX,
    ]);

    let mut round_ups = 0usize;
    for &k in &zooms {
        for &bound in &bounds {
            let Some(q) = unzoom_fit_bound(bound, k) else {
                assert!(
                    !(bound / k).is_finite(),
                    "unexpected None when bound/k is finite: bound={bound} k={k}"
                );
                continue;
            };
            assert!(
                q.is_finite() && q >= 0.0,
                "non-finite or negative unzoomed bound: bound={bound} k={k} q={q}"
            );
            assert!(
                q * k <= bound,
                "round-trip exceeded bound: bound={bound} k={k} q={q} q*k={}",
                q * k
            );
            let raw = bound / k;
            if raw.is_finite() && raw * k > bound {
                round_ups += 1;
                assert_eq!(
                    q.to_bits(),
                    raw.next_down().max(0.0).to_bits(),
                    "expected single next_down step for bound={bound} k={k}"
                );
            }
        }
    }
    assert!(round_ups > 0, "expected at least one IEEE-754 division round-up case");

    // Concrete viewport cross-axis ceiling: 480 - 2*8 = 464 rounds up when divided by 1.4.
    let naive = 464.0_f32 / 1.4_f32;
    assert!(naive * 1.4_f32 > 464.0_f32);
    let a = test_anchor(Side::Right, 4.0);
    let win = [0.0, 0.0, 640.0, 480.0];
    assert_eq!(cross_fit_bound(&a, naive * 1.4_f32, win), Some(464.0));
    let safe = unzoom_fit_bound(464.0, 1.4).expect("finite unzoomed bound");
    assert!(safe * 1.4_f32 <= 464.0_f32);
    assert_eq!(cross_fit_bound(&a, safe * 1.4_f32, win), None);
}

#[test]
fn negative_and_sub_half_room_do_not_reclamp_zero_length_overlays() {
    let bounds = [0.0, 0.0, 100.0, 100.0];
    for side in [Side::Top, Side::Bottom, Side::Left, Side::Right] {
        let a = test_anchor(side, 4.0);

        // Negative room (-12 on both sides).
        let full_target = [0.0, 0.0, 100.0, 100.0];
        assert_eq!(fit_bound(&a, full_target, 0.0, bounds), None, "{side:?} neg 0.0");
        assert_eq!(fit_bound(&a, full_target, -0.0, bounds), None, "{side:?} neg -0.0");
        assert_eq!(fit_bound(&a, full_target, -1.0, bounds), None, "{side:?} neg -1.0");
        assert_eq!(fit_bound(&a, full_target, 10.0, bounds), Some(0.0), "{side:?} neg 10.0");

        // Slightly negative room (-0.25 on both sides).
        let a_tight = test_anchor(side, 0.5);
        let neg_quarter = [8.25, 8.25, 91.75, 91.75];
        assert_eq!(fit_bound(&a_tight, neg_quarter, 0.0, bounds), None, "{side:?} -0.25 0.0");
        assert_eq!(
            fit_bound(&a_tight, neg_quarter, 0.25, bounds),
            Some(0.0),
            "{side:?} -0.25 0.25"
        );

        // Exact zero room (0.0 on both sides).
        let zero_target = [12.0, 12.0, 88.0, 88.0];
        assert_eq!(fit_bound(&a, zero_target, 0.0, bounds), None, "{side:?} zero 0.0");
        assert_eq!(fit_bound(&a, zero_target, 1.0, bounds), Some(0.0), "{side:?} zero 1.0");

        // Sub-half room (0.25 on both sides -> (0.25 - 0.5).floor().max(0.0) == 0.0).
        let sub_half = [12.25, 12.25, 87.75, 87.75];
        assert_eq!(fit_bound(&a, sub_half, 0.0, bounds), None, "{side:?} sub-half 0.0");
        assert_eq!(fit_bound(&a, sub_half, 0.25, bounds), None, "{side:?} sub-half 0.25");
        assert_eq!(fit_bound(&a, sub_half, 0.5, bounds), Some(0.0), "{side:?} sub-half 0.5");

        // Cross-axis negative (-6.0) and sub-half (0.25) room.
        let tiny_bounds = [0.0, 0.0, 10.0, 10.0];
        assert_eq!(cross_fit_bound(&a, 0.0, tiny_bounds), None, "{side:?} cross neg 0.0");
        assert_eq!(cross_fit_bound(&a, -0.0, tiny_bounds), None, "{side:?} cross neg -0.0");
        assert_eq!(cross_fit_bound(&a, 10.0, tiny_bounds), Some(0.0), "{side:?} cross neg 10.0");

        let sub_bounds = [0.0, 0.0, 16.25, 16.25];
        assert_eq!(cross_fit_bound(&a, 0.0, sub_bounds), None, "{side:?} cross sub 0.0");
        assert_eq!(cross_fit_bound(&a, 0.25, sub_bounds), None, "{side:?} cross sub 0.25");
        assert_eq!(cross_fit_bound(&a, 0.5, sub_bounds), Some(0.0), "{side:?} cross sub 0.5");
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let zero_neg = el()
            .key("zero-neg")
            .size(10.0, 0.0)
            .anchored_rect_fit([0.0, 0.0, 200.0, 200.0], Side::Bottom, Align::Start, 4.0);
        let zero_sub = el()
            .key("zero-sub")
            .size(10.0, 0.0)
            .anchored_rect_fit([0.0, 12.25, 200.0, 175.5], Side::Bottom, Align::Start, 4.0);
        let zero_cross = el()
            .key("zero-cross")
            .size(0.0, 0.0)
            .anchored_rect_fit([0.0, 0.0, 200.0, 200.0], Side::Bottom, Align::Start, 4.0)
            .anchored_margin(120.0);
        let pos_neg = el()
            .key("pos-neg")
            .size(10.0, 40.0)
            .anchored_rect_fit([0.0, 0.0, 200.0, 200.0], Side::Bottom, Align::Start, 4.0);
        let pos_sub = el()
            .key("pos-sub")
            .size(10.0, 0.5)
            .anchored_rect_fit([0.0, 12.25, 200.0, 175.5], Side::Bottom, Align::Start, 4.0);
        col()
            .size(200.0, 200.0)
            .children([zero_neg, zero_sub, zero_cross, pos_neg, pos_sub])
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let saved = &rt.core().commit.reuse.above_fit_styles;
    for key in ["zero-neg", "zero-sub", "zero-cross"] {
        let idx = node_idx(&rt, key);
        assert!(
            !saved.iter().any(|&(i, _)| i == idx),
            "zero-length overlay {key:?} must not be clamped or recorded in above_fit_styles"
        );
    }
    for key in ["pos-neg", "pos-sub"] {
        let idx = node_idx(&rt, key);
        assert_eq!(rt.core().node_local(idx).h, 0.0, "{key:?} must clamp to 0.0");
        assert!(
            saved.iter().any(|&(i, _)| i == idx),
            "positive-length overlay {key:?} must be recorded in above_fit_styles"
        );
    }
}

#[test]
fn zoomed_and_overflow_suppressed_sibling_fit_popovers_admit_bounded_remounts() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let sibling = col()
            .key("sibling-pane")
            .w(120.0)
            .h_full()
            .scale(1.4)
            .origin(0.0, 0.0)
            .child(
                el().key("sib-btn")
                    .absolute(10.0, 20.0)
                    .size(40.0, 24.0)
                    .fill(Color::WHITE),
            );
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                400,
                28.0,
                |_: &(), i| Cow::Owned(format!("r-{i}")),
                |_: &(), i| {
                    row()
                        .w_full()
                        .h(if i % 3 == 0 { 38.0 } else { 28.0 })
                        .child(el().size(40.0, 12.0))
                },
            );
        let main = col()
            .key("main-pane")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .child(row().key("hdr").w_full().h(32.0).child(el().size(40.0, 12.0)))
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list),
            );
        // Cross-axis room is 480 - 16 = 464; 464.0_f32 / 1.4_f32 rounds up when re-multiplied.
        let zoomed_pop = col()
            .key("sib-pop-zoomed")
            .size(80.0, 800.0)
            .min_h(0.0)
            .fill(Color::WHITE)
            .anchored_fit("sib-btn", Side::Right, Align::Start, 4.0)
            .child(el().key("sib-pop-inner").size(10.0, 10.0));
        // Placement overflows f32 (2e38 + 2e38 = inf) and is suppressed via clear_resolved_anchor.
        let overflow_pop = el()
            .key("sib-pop-overflow")
            .size(10.0, 10.0)
            .anchored_rect_fit([0.0, 0.0, 2e38, 20.0], Side::Right, Align::Start, 2e38);
        // Negative main-axis room clamps height to 0.0 on initial solve and must stay quiescent.
        let zero_room_pop = el()
            .key("sib-pop-zero-room")
            .size(10.0, 40.0)
            .anchored_rect_fit([0.0, 0.0, 640.0, 480.0], Side::Bottom, Align::Start, 4.0);
        row()
            .size(640.0, 480.0)
            .children([sibling, main, zoomed_pop, overflow_pop, zero_room_pop])
    }

    assert!((464.0_f32 / 1.4_f32) * 1.4_f32 > 464.0_f32);
    let want_h = unzoom_fit_bound(464.0, 1.4).expect("finite unzoomed bound");

    let make = || {
        let mut rt = Runtime::new((), view, (640.0, 480.0), Env::new(true, 1.0));
        rt.set_wheel_glide(false);
        rt
    };
    let mut rt_cand = make();
    let mut rt_ref = make();
    rt_ref.set_remount_layout_boundary(false);
    rt_cand.frame(0.0);
    rt_ref.frame(0.0);
    for _ in 0..120 {
        if !(rt_cand.frame(DT) | rt_ref.frame(DT)) {
            break;
        }
    }

    let zoomed_idx = node_idx(&rt_cand, "sib-pop-zoomed");
    let overflow_idx = node_idx(&rt_cand, "sib-pop-overflow");
    let zero_idx = node_idx(&rt_cand, "sib-pop-zero-room");
    let got_h = rt_cand.core().node_local(zoomed_idx).h;
    assert_eq!(got_h.to_bits(), want_h.to_bits(), "zoomed popover must use unzoomed ceiling");
    assert!(got_h * 1.4_f32 <= 464.0_f32, "re-zoomed height must stay <= window bound");
    assert!(!is_suppressed_tree(zoomed_idx, &rt_cand.core().tree, rt_cand.core().geom()));
    assert!(
        rt_cand
            .core()
            .commit
            .reuse
            .above_fit_styles
            .iter()
            .any(|&(i, _)| i == zoomed_idx),
        "zoomed popover must be recorded in above_fit_styles"
    );
    assert!(
        is_suppressed_tree(overflow_idx, &rt_cand.core().tree, rt_cand.core().geom()),
        "overflowing anchored_rect_fit popover must be suppressed"
    );
    assert_eq!(
        rt_cand.core().node_local(zero_idx).h, 0.0,
        "negative-room popover must clamp to 0.0"
    );

    rt_cand.stats.bounded_remounts = 0;
    rt_cand.stats.remount_cross_boundary_reasons = Default::default();
    let remounts0 = rt_cand.stats.remounts;

    for step in 0..16 {
        let bounded_before = rt_cand.stats.bounded_remounts;
        rt_cand.wheel(500.0, 260.0, -140.0);
        rt_ref.wheel(500.0, 260.0, -140.0);
        rt_cand.frame(DT);
        rt_ref.frame(DT);
        if rt_cand.stats.bounded_remounts > bounded_before {
            assert_eq!(rt_cand.stats.layout_commit_kind, Some("remount_bounded"));
        }
        assert_nodes_bit_exact(&rt_cand, &rt_ref, &format!("zoomed-and-overflow step {step}"));
    }

    assert!(rt_cand.stats.remounts > remounts0, "expected virtual list remounts");
    if rt_cand.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt_cand.stats.bounded_remounts > 0,
            "zoomed, overflow-suppressed, and zero-room exterior popovers must admit bounded remounts: {:?}",
            rt_cand.stats
        );
        assert_eq!(
            rt_cand.stats.remount_boundary_blocked_total(),
            0,
            "unexpected LayoutBoundary fallback: {:?}",
            rt_cand.stats
        );
    }
}
