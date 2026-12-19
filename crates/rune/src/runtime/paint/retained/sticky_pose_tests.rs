//! `.sticky_top` `PoseOnly` `ScrollThresholdBounds` and stationary-span tests:
//! - Admits `PoseOnly` while strictly unstuck (`y < y_stick`), strictly clamped (`(y_min, y_max)`
//!   with >= 1 device-pixel padding or `[0, y_max)` when flush-top), and strictly pushed (`y > y_push`).
//! - Exits cleanly via `OutsidePaintedCoverage` + same-gesture re-arm across `y_stick` / `y_push`,
//!   and fails closed on `ClampedBoundary` (including inside `SHADOW_RAMP`) while keeping re-arm.
//! - Rejects intermediate clipping ancestors, `> POSE_MAX_STATIONARY_SPANS` clamped headers, and
//!   `stuck_fade`; keeps clamped hit targets stationary during `PoseOnly` scrolling.

use std::cell::Cell;
use std::rc::Rc;

use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::{
    Color, Cx, El, Env, GesturePhase, GrowthSpec, Runtime, ScrollSpec, Shadow, WheelEvent, col, el,
};

const BG: Color = Color {
    r: 0.07,
    g: 0.09,
    b: 0.12,
    a: 1.0,
};
const CARD_A: Color = Color {
    r: 0.16,
    g: 0.21,
    b: 0.29,
    a: 1.0,
};
const CARD_B: Color = Color {
    r: 0.22,
    g: 0.29,
    b: 0.39,
    a: 1.0,
};
const STUCK_SHADOW: Shadow = Shadow {
    x: 0.0,
    y: 4.0,
    blur: 10.0,
    spread: 0.0,
    color: Color {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.35,
    },
    inset: false,
};

#[derive(Clone, Copy)]
enum StickyMode {
    Plain,
    WithShadow,
    WithFade,
}

struct StickyState {
    views: Rc<Cell<u64>>,
    mode: StickyMode,
}

fn sticky_view(s: &StickyState, _: &mut Cx<StickyState>) -> El {
    s.views.set(s.views.get() + 1);
    let mut hdr = el()
        .key("hdr")
        .size(180.0, 30.0)
        .fill(CARD_B)
        .sticky_top(10.0);
    match s.mode {
        StickyMode::Plain => {}
        StickyMode::WithShadow => hdr = hdr.stuck_shadow(STUCK_SHADOW),
        StickyMode::WithFade => hdr = hdr.stuck_fade(4.0, 12.0),
    }
    let spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 900.0),
        0.0,
    ));
    el().w_full().h_full().fill(BG).child(
        col()
            .key("sticky-scroll")
            .absolute(10.0, 10.0)
            .size(200.0, 150.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            // T_0 = 100, h = 30, B_0 = 300, inset = 10 -> y_stick = 90, y_push = 260.
            .child(el().key("lead").size(180.0, 100.0).fill(CARD_A))
            .child(
                col()
                    .key("sec")
                    .size(180.0, 200.0)
                    .child(hdr)
                    .child(el().key("body").size(180.0, 170.0).fill(CARD_A)),
            )
            .child(el().key("tail").size(180.0, 600.0).fill(CARD_B))
            .retained_layer(spec),
    )
}

fn settle<S>(rt: &mut Runtime<S>) {
    let _ = rt.frame(0.0);
    for _ in 0..16 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
}

fn wheel_y<S>(rt: &mut Runtime<S>, dy: f32, phase: GesturePhase) {
    rt.wheel_event(
        WheelEvent::new(0.0, dy)
            .at(100.0, 80.0)
            .phase(phase)
            .precise(true)
            .notch(false),
    );
}

#[test]
fn sticky_top_admits_pose_only_while_unstuck_or_pushed_and_exits_at_clamped_edges() {
    let mut rt = Runtime::new(
        StickyState {
            views: Rc::new(Cell::new(0)),
            mode: StickyMode::Plain,
        },
        sticky_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // 1. Strictly unstuck at y = 0 < y_stick = 90: threshold_bounds is (-inf, 90).
    let content = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("unstuck sticky_top scrollport must capture eligible retained content");
    let tb = content.painted_coverage.threshold_bounds;
    assert_eq!(tb.max_pt, 90.0);
    assert!(!tb.max_inclusive);
    assert_eq!(tb.min_pt, f64::NEG_INFINITY);

    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("unstuck sticky_top scrollport must arm PoseOnly");
    let views0 = rt.state.views.get();

    // 0 -> 30 -> 80 stay strictly < 90 and step PoseOnly with zero view rebuilds.
    for dy in [-30.0f32, -50.0] {
        wheel_y(&mut rt, dy, GesturePhase::Moved);
        let _ = rt
            .present_step_pose_headless([240, 190])
            .expect("unstuck range (< 90) must stay on PoseOnly");
    }
    assert_eq!(rt.state.views.get(), views0);

    // 2. Crossing y_stick = 90 (80 -> 110) exits cleanly via OutsidePaintedCoverage + re-arm.
    let rej_before = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::OutsidePaintedCoverage);
    wheel_y(&mut rt, -30.0, GesturePhase::Moved);
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::OutsidePaintedCoverage),
        rej_before + 1,
        "crossing y_stick must reject via OutsidePaintedCoverage"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "crossing y_stick must request same-gesture re-arm"
    );

    // While strictly clamped (y = 110 inside (92, 258) at 1x), PoseOnly captures with 1 stationary
    // span and steps across the interior with zero view rebuilds.
    let _ = rt.frame(1.0 / 120.0);
    let clamped = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("strictly clamped sticky_top header must capture eligible retained content");
    assert_eq!(clamped.stationary_span_count, 1);
    let tb_clamp = clamped.painted_coverage.threshold_bounds;
    assert_eq!(tb_clamp.min_pt, 92.0);
    assert!(!tb_clamp.min_inclusive);
    assert_eq!(tb_clamp.max_pt, 258.0);
    assert!(!tb_clamp.max_inclusive);
    let clamp_plan = rt
        .present_arm_pose_headless([240, 190])
        .expect("strictly clamped sticky_top header must arm PoseOnly");
    assert_eq!(clamp_plan.stationary_span_count, 1);
    assert!(clamp_plan.has_valid_stationary_spans());
    let views_clamped = rt.state.views.get();
    for dy in [-50.0f32, -40.0] {
        wheel_y(&mut rt, dy, GesturePhase::Moved);
        let step_plan = rt
            .present_step_pose_headless([240, 190])
            .expect("strictly clamped range (92, 258) must stay on PoseOnly");
        assert_eq!(step_plan.stationary_span_count, 1);
    }
    assert_eq!(rt.state.views.get(), views_clamped);

    // Landing on the boundary pixel y = 260 (ClampedBoundary) exits via OutsidePaintedCoverage,
    // refuses to arm, and preserves same-gesture re-arm across the fallback commit.
    wheel_y(&mut rt, -60.0, GesturePhase::Moved);
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.present_layer_content(RetainedLayerId(1)).is_none(),
        "ClampedBoundary sticky_top header must route to fallback"
    );
    assert!(
        rt.present_arm_pose_headless([240, 190]).is_err(),
        "ClampedBoundary sticky_top header must fail closed"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "same-gesture re-arm must survive ClampedBoundary fallback frames"
    );

    // 3. Continuing the SAME continuous scroll gesture directly past y_push = 260 (260 -> 300)
    //    captures on the VERY FIRST pushed frame and keeps same-gesture re-arm ready!
    wheel_y(&mut rt, -40.0, GesturePhase::Moved);
    let _ = rt.frame(1.0 / 120.0);
    let pushed = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("first pushed frame after direct jump from clamped must capture immediately");
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "same-gesture re-arm must remain pending into the first pushed capture"
    );
    assert!(
        rt.core().wants_pending_pose_arm(),
        "host must see pending same-gesture re-arm ready on the first pushed frame"
    );
    let tb_push = pushed.painted_coverage.threshold_bounds;
    assert_eq!(tb_push.min_pt, 260.0);
    assert!(!tb_push.min_inclusive);
    assert_eq!(tb_push.max_pt, f64::INFINITY);

    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("strictly pushed sticky_top scrollport must arm PoseOnly");
    let views_pushed = rt.state.views.get();

    // 300 -> 340 -> 290 stay strictly > 260 and step PoseOnly with zero view rebuilds.
    for dy in [-40.0f32, 50.0] {
        wheel_y(&mut rt, dy, GesturePhase::Moved);
        let _ = rt
            .present_step_pose_headless([240, 190])
            .expect("pushed range (> 260) must stay on PoseOnly");
    }
    assert_eq!(rt.state.views.get(), views_pushed);

    // Crossing back across y_push = 260 (290 -> 250) exits via OutsidePaintedCoverage + re-arm.
    let rej_push = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::OutsidePaintedCoverage);
    wheel_y(&mut rt, 40.0, GesturePhase::Moved);
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::OutsidePaintedCoverage),
        rej_push + 1,
        "crossing y_push back into clamped state must reject via OutsidePaintedCoverage"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "crossing y_push must request same-gesture re-arm"
    );
}

#[test]
fn sticky_top_with_stuck_shadow_admits_unstuck_clamps_before_stick_and_rejects_once_stuck() {
    let mut rt = Runtime::new(
        StickyState {
            views: Rc::new(Cell::new(0)),
            mode: StickyMode::WithShadow,
        },
        sticky_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // 1. Unstuck at y = 0 < y_stick = 90: shadow alpha is 0.0, admitted with travel clamped
    //    strictly before stick onset (max_pt == 90.0, exclusive).
    let hdr_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("hdr"))
        .expect("hdr node");
    assert_eq!(rt.core().stuck_shadow_alpha(hdr_idx), 0.0);

    let content = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("unstuck sticky_top with stuck_shadow must capture eligible retained content");
    let tb = content.painted_coverage.threshold_bounds;
    assert_eq!(tb.max_pt, 90.0);
    assert!(!tb.max_inclusive);
    assert_eq!(tb.min_pt, f64::NEG_INFINITY);

    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("unstuck sticky_top with stuck_shadow must arm PoseOnly");
    let views0 = rt.state.views.get();

    // Scrolling strictly before y_stick = 90 stays on PoseOnly with zero view rebuilds.
    for dy in [-30.0f32, -50.0] {
        wheel_y(&mut rt, dy, GesturePhase::Moved);
        let _ = rt
            .present_step_pose_headless([240, 190])
            .expect("unstuck stuck_shadow range (< 90) must stay on PoseOnly");
    }
    assert_eq!(rt.state.views.get(), views0);

    // 2. Crossing y_stick = 90 into the 8 pt SHADOW_RAMP (80 -> 94) exits cleanly via
    //    OutsidePaintedCoverage + re-arm while the shadow fades in.
    let rej_before = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::OutsidePaintedCoverage);
    wheel_y(&mut rt, -14.0, GesturePhase::Moved);
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::OutsidePaintedCoverage),
        rej_before + 1,
        "crossing y_stick with stuck_shadow must reject via OutsidePaintedCoverage"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "crossing y_stick with stuck_shadow must request same-gesture re-arm"
    );

    // 3a. Inside SHADOW_RAMP (y = 94 in [90, 99]), PoseOnly stays on fallback (`ClampedBoundary`)
    //     while preserving same-gesture re-arm.
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.present_layer_content(RetainedLayerId(1)).is_none(),
        "mid-ramp stuck_shadow must fail closed to fallback"
    );
    assert!(
        rt.present_arm_pose_headless([240, 190]).is_err(),
        "mid-ramp stuck_shadow must refuse PoseOnly arming"
    );
    let hdr_idx_ramp = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("hdr"))
        .expect("hdr node");
    let ramp_alpha = rt.core().stuck_shadow_alpha(hdr_idx_ramp);
    assert!(
        ramp_alpha > 0.0 && ramp_alpha < 1.0,
        "mid-ramp header must render partial stuck_shadow (got {ramp_alpha})"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "same-gesture re-arm must survive mid-ramp stuck_shadow fallback frames"
    );

    // 3b. Past SHADOW_RAMP + 2 px (y = 110 in (100, 258)), stuck_shadow alpha is saturated at 1.0
    //     and PoseOnly admits the clamped span directly.
    wheel_y(&mut rt, -16.0, GesturePhase::Moved);
    let _ = rt.frame(1.0 / 120.0);
    let clamped = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("saturated stuck_shadow clamped header must capture eligible retained content");
    assert_eq!(clamped.stationary_span_count, 1);
    let tb_clamp = clamped.painted_coverage.threshold_bounds;
    assert_eq!(tb_clamp.min_pt, 100.0);
    assert!(!tb_clamp.min_inclusive);
    assert_eq!(tb_clamp.max_pt, 258.0);
    assert!(!tb_clamp.max_inclusive);
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("saturated stuck_shadow clamped header must arm PoseOnly");
    let views_sat = rt.state.views.get();
    wheel_y(&mut rt, -40.0, GesturePhase::Moved);
    let _ = rt
        .present_step_pose_headless([240, 190])
        .expect("saturated stuck_shadow clamped step must stay on PoseOnly");
    assert_eq!(rt.state.views.get(), views_sat);

    // 4. Past y_push = 260 (150 -> 300), sticky shift and shadow alpha are constant again and
    //    PoseOnly captures on the first pushed frame with travel clamped to (260, +inf).
    wheel_y(&mut rt, -150.0, GesturePhase::Moved);
    let _ = rt.frame(1.0 / 120.0);
    let pushed = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("pushed sticky_top with constant stuck_shadow must capture immediately");
    let tb_push = pushed.painted_coverage.threshold_bounds;
    assert_eq!(tb_push.min_pt, 260.0);
    assert!(!tb_push.min_inclusive);
    assert_eq!(tb_push.max_pt, f64::INFINITY);
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("pushed sticky_top with constant stuck_shadow must arm PoseOnly");
}

#[test]
fn sticky_top_with_stuck_fade_always_fails_closed() {
    let mut rt = Runtime::new(
        StickyState {
            views: Rc::new(Cell::new(0)),
            mode: StickyMode::WithFade,
        },
        sticky_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(
        rt.present_layer_content(RetainedLayerId(1)).is_none(),
        "stuck_fade: dynamic sticky visual effect must not capture eligible retained content"
    );
    assert!(
        rt.present_arm_pose_headless([240, 190]).is_err(),
        "stuck_fade: dynamic sticky visual effect must fail closed even while unstuck"
    );
}

#[test]
fn sticky_top_flush_top_admits_from_zero_and_gates_clipping_ancestor_and_cap() {
    // 1. Flush-top header (t0 = 0, inset = 0, h = 30, b0 = 400, no shadow) -> [0, 368).
    fn flush_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 400.0), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .size(180.0, 400.0)
                        .child(el().key("hdr").size(180.0, 30.0).fill(CARD_B).sticky_top(0.0))
                        .child(el().size(180.0, 370.0).fill(CARD_A)),
                )
                .retained_layer(spec),
        )
    }
    let mut rt = Runtime::new((), flush_view, (240.0, 190.0), Env::new(true, 1.0));
    settle(&mut rt);
    let content = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("flush-top clamped header must capture from y = 0");
    assert_eq!(content.stationary_span_count, 1);
    let tb = content.painted_coverage.threshold_bounds;
    assert_eq!(tb.min_pt, 0.0);
    assert!(tb.min_inclusive);
    assert_eq!(tb.max_pt, 368.0);
    assert!(!tb.max_inclusive);
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("flush-top clamped header must arm PoseOnly at y = 0");

    // 2. Intermediate clipping ancestor forces ClampedBoundary (fail closed).
    fn clipped_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 400.0), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .size(180.0, 400.0)
                        .clip_y()
                        .child(el().key("hdr").size(180.0, 30.0).fill(CARD_B).sticky_top(0.0))
                        .child(el().size(180.0, 370.0).fill(CARD_A)),
                )
                .retained_layer(spec),
        )
    }
    let mut rt_clip = Runtime::new((), clipped_view, (240.0, 190.0), Env::new(true, 1.0));
    settle(&mut rt_clip);
    assert!(
        rt_clip.present_layer_content(RetainedLayerId(1)).is_none(),
        "clamped sticky header under clipping ancestor must fail closed"
    );

    // 3. Up to 4 simultaneous clamped headers are admitted; 5 fail closed.
    fn multi_view(count: &usize, _: &mut Cx<usize>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 800.0), 0.0));
        let mut box_el = col().size(180.0, 800.0).fill(CARD_A);
        for k in 0..*count {
            let key = format!("h-{k}");
            box_el = box_el.child(
                el().key(key)
                    .absolute((k as f32) * 30.0, 40.0 + (k as f32) * 10.0)
                    .size(24.0, 20.0)
                    .fill(CARD_B)
                    .sticky_top((k as f32) * 20.0),
            );
        }
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(box_el)
                .retained_layer(spec),
        )
    }
    let mut rt4 = Runtime::new(4usize, multi_view, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt4);
    wheel_y(&mut rt4, -120.0, GesturePhase::Moved);
    let _ = rt4.frame(1.0 / 120.0);
    let c4 = rt4
        .present_layer_content(RetainedLayerId(1))
        .expect("4 simultaneous clamped headers must capture");
    assert_eq!(c4.stationary_span_count, 4);
    let p4 = rt4
        .present_arm_pose_headless([240, 240])
        .expect("4 simultaneous clamped headers must arm PoseOnly");
    assert_eq!(p4.stationary_span_count, 4);

    let mut rt5 = Runtime::new(5usize, multi_view, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt5);
    wheel_y(&mut rt5, -120.0, GesturePhase::Moved);
    let _ = rt5.frame(1.0 / 120.0);
    assert!(
        rt5.present_layer_content(RetainedLayerId(1)).is_none(),
        "5 simultaneous clamped headers must exceed cap and fail closed"
    );
}

#[test]
fn sticky_top_clamped_hit_testing_stays_stationary_during_pose_only() {
    #[derive(Default)]
    struct HitState {
        views: Rc<Cell<u64>>,
        hits: Vec<usize>,
    }
    fn view(s: &HitState, _: &mut Cx<HitState>) -> El {
        s.views.set(s.views.get() + 1);
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 2_430.0), 0.0));
        let mut inner = col().size(180.0, 2_430.0).child(
            el().key("hdr")
                .size(180.0, 30.0)
                .fill(CARD_B)
                .sticky_top(0.0)
                .on_press(|s: &mut HitState| s.hits.push(usize::MAX)),
        );
        for i in 0..80usize {
            let key = format!("row-{i}");
            inner = inner.child(
                el().key(key)
                    .size(180.0, 30.0)
                    .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
                    .on_press(move |s: &mut HitState| s.hits.push(i)),
            );
        }
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(inner)
                .retained_layer(spec),
        )
    }
    let mut rt = Runtime::new(HitState::default(), view, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);
    let content = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("flush-top interactive sticky header must capture");
    assert!(content.has_stationary_targets);
    let _ = rt
        .present_arm_pose_headless([240, 240])
        .expect("flush-top interactive sticky header must arm PoseOnly");
    let views0 = rt.state.views.get();
    assert_eq!(rt.element_at(50.0, 25.0).and_then(|p| p.key().map(str::to_owned)).as_deref(), Some("hdr"));
    assert_eq!(rt.element_at(50.0, 55.0).and_then(|p| p.key().map(str::to_owned)).as_deref(), Some("row-0"));

    rt.wheel_event(
        WheelEvent::new(0.0, -90.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true)
            .notch(false),
    );
    let _ = rt
        .present_step_pose_headless([240, 240])
        .expect("PoseOnly scroll with stationary sticky header must succeed");
    assert_eq!(rt.state.views.get(), views0);
    assert_eq!(rt.element_at(50.0, 25.0).and_then(|p| p.key().map(str::to_owned)).as_deref(), Some("hdr"));
    assert_eq!(rt.element_at(50.0, 55.0).and_then(|p| p.key().map(str::to_owned)).as_deref(), Some("row-3"));
}

#[test]
fn virtual_rows_pinned_sticky_header_certifies_and_steps_pose_only() {
    struct VState {
        views: Rc<Cell<u64>>,
    }
    fn view(s: &VState, _: &mut Cx<VState>) -> El {
        s.views.set(s.views.get() + 1);
        let list = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                200,
                40.0,
                |_: &VState, i| format!("r-{i}").into(),
                |_: &VState, i| {
                    let mut item = el()
                        .size(180.0, 40.0)
                        .fill(if i % 100 == 0 { CARD_B } else { CARD_A });
                    if i % 100 == 0 {
                        item = item.sticky_top(0.0);
                    }
                    item
                },
            )
            .virtual_sticky_headers([0, 100])
            .virtual_overscan(2.0, 1.0);
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list)
                .retained_layer(spec),
        )
    }
    let mut rt = Runtime::new(
        VState { views: Rc::new(Cell::new(0)) },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    for _ in 0..64 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 1_000.0));
    for _ in 0..64 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    let list_path = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("rows"))
        .expect("rows node")
        .path
        .clone();
    assert_eq!(rt.core().commit.virtuals[list_path.as_str()].pinned_headers.as_slice(), &[0]);
    let content = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("virtual_rows with clamped pinned header must capture eligible content");
    assert_eq!(content.stationary_span_count, 1);
    let cert = content
        .virtual_window
        .as_ref()
        .expect("virtual_rows with clamped pinned header must certify VirtualWindowCertificate");
    assert_eq!(cert.pinned_headers(), &[0]);

    let plan = rt
        .present_arm_pose_headless([240, 200])
        .expect("virtual_rows with clamped pinned header must arm PoseOnly");
    assert_eq!(plan.stationary_span_count, 1);
    let views0 = rt.state.views.get();
    wheel_y(&mut rt, -20.0, GesturePhase::Moved);
    let _ = rt
        .present_step_pose_headless([240, 200])
        .expect("PoseOnly step inside virtual window with pinned header must succeed");
    assert_eq!(rt.state.views.get(), views0);
}

#[test]
fn sticky_top_folded_opacity_ancestor_fails_closed_without_freezing_sibling() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 400.0), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .size(180.0, 400.0)
                        .child(
                            col()
                                .key("wrap")
                                .size(180.0, 100.0)
                                .layer_opacity(0.5)
                                .child(el().key("hdr").size(180.0, 30.0).fill(CARD_B).sticky_top(0.0)),
                        )
                        .child(el().key("after").size(180.0, 300.0).fill(CARD_A)),
                )
                .retained_layer(spec),
        )
    }
    let mut rt = Runtime::new((), view, (240.0, 190.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(
        rt.present_layer_content(RetainedLayerId(1)).is_none(),
        "folded opacity ancestor around clamped sticky header must fail closed to fallback"
    );
    assert!(
        rt.present_arm_pose_headless([240, 190]).is_err(),
        "folded opacity ancestor around clamped sticky header must not arm PoseOnly"
    );
    let y_of = |rt: &Runtime<()>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect[1]
    };
    assert_eq!(y_of(&rt, "hdr"), 10.0);
    assert_eq!(y_of(&rt, "after"), 110.0);
    wheel_y(&mut rt, -40.0, GesturePhase::Moved);
    let _ = rt.frame(1.0 / 120.0);
    assert_eq!(y_of(&rt, "hdr"), 10.0);
    assert_eq!(y_of(&rt, "after"), 70.0);
}

#[test]
fn sticky_top_fractional_dpi_padding_at_least_one_device_pixel() {
    use crate::runtime::scroll::sticky::StickyTopPhase;
    for scale in [1.1f32, 1.25] {
        let mut rt = Runtime::new(
            StickyState { views: Rc::new(Cell::new(0)), mode: StickyMode::Plain },
            sticky_view,
            (240.0, 190.0),
            Env::new(true, scale),
        );
        settle(&mut rt);
        rt.update(|_, tx| tx.scroll_to_instant("sticky-scroll", 0.0, 120.0));
        settle(&mut rt);
        let content = rt
            .present_layer_content(RetainedLayerId(1))
            .unwrap_or_else(|| panic!("scale={scale}: clamped header at y=120 must capture"));
        let tb = content.painted_coverage.threshold_bounds;
        let s = f64::from(scale);
        assert!(!tb.min_inclusive && !tb.max_inclusive);
        assert!((tb.min_pt - 90.0) * s >= 1.0, "scale={scale}: min_pt={} < 1px past 90", tb.min_pt);
        assert!((260.0 - tb.max_pt) * s >= 1.0, "scale={scale}: max_pt={} < 1px before 260", tb.max_pt);
        assert!((f64::from(tb.min_pt as f32) - 90.0) * s >= 1.0, "scale={scale}: f32 min_pt pad < 1px");
        assert!((260.0 - f64::from(tb.max_pt as f32)) * s >= 1.0, "scale={scale}: f32 max_pt pad < 1px");
        let vp_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("sticky-scroll")).unwrap();
        let hdr_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("hdr")).unwrap();
        assert_eq!(
            rt.core().sticky_top_phase_for_node(vp_idx, hdr_idx, 90.0 + 0.5 / s, None),
            Ok(StickyTopPhase::ClampedBoundary),
            "scale={scale}: +0.5px past y_stick must stay ClampedBoundary"
        );
        assert_eq!(
            rt.core().sticky_top_phase_for_node(vp_idx, hdr_idx, 260.0 - 0.5 / s, None),
            Ok(StickyTopPhase::ClampedBoundary),
            "scale={scale}: -0.5px before y_push must stay ClampedBoundary"
        );
    }
}

#[test]
fn sticky_top_pose_only_syncs_stuck_state_and_reveal_cover() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::vertical(0.0, 630.0), 0.0));
        let mut inner = col()
            .size(180.0, 630.0)
            .child(el().key("hdr").size(180.0, 30.0).fill(CARD_B).sticky_top(0.0));
        for i in 0..20usize {
            inner = inner.child(el().key(format!("row-{i}")).size(180.0, 30.0).fill(CARD_A));
        }
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(inner)
                .retained_layer(spec),
        )
    }
    let mut rt = Runtime::new((), view, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);
    let _ = rt.present_arm_pose_headless([240, 240]).expect("flush-top header must arm at y=0");
    let sc_path = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("scroll")).unwrap().path.clone();
    let hdr_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("hdr")).unwrap();
    let hdr_stuck = |rt: &Runtime<()>| {
        let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap();
        (info.stuck, info.stuck_xy)
    };
    assert_eq!(hdr_stuck(&rt), (0.0, [0.0, 0.0]));
    assert!(!rt.core().scroll.sticky_nodes.painted.contains(&hdr_idx));
    assert_eq!(rt.core().stuck_cover(&sc_path, None, "row-10"), Some(0.0));

    for (dy, exp_stuck, exp_cover) in [
        (-90.0f32, 90.0f32, 30.0f64),
        (90.0, 0.0, 0.0),
        (-50.0, 50.0, 30.0),
    ] {
        wheel_y(&mut rt, dy, GesturePhase::Moved);
        let _ = rt.present_step_pose_headless([240, 240]).expect("PoseOnly step must succeed");
        let (stuck, stuck_xy) = hdr_stuck(&rt);
        assert!((stuck - exp_stuck).abs() < 1e-3, "expected stuck={exp_stuck}, got {stuck}");
        assert!((stuck_xy[1] - exp_stuck).abs() < 1e-3 && stuck_xy[0] == 0.0);
        assert_eq!(
            rt.core().scroll.sticky_nodes.painted.iter().filter(|&&i| i == hdr_idx).count(),
            usize::from(exp_stuck > 0.0),
        );
        assert_eq!(rt.core().stuck_cover(&sc_path, None, "row-10"), Some(exp_cover));
    }

    // Fractional capture (logical 90.25 pt with snapped 90.0 pt base_scroll_offset.y) must leave
    // zero residual stuck shift and drop the header from sticky_nodes.painted on return to 0.0,
    // then re-add it when scrolling > 0 again.
    let mut frac = Runtime::new((), view, (240.0, 240.0), Env::new(true, 1.0));
    settle(&mut frac);
    wheel_y(&mut frac, -90.25, GesturePhase::Began);
    settle(&mut frac);
    let frac_content =
        frac.present_layer_content(RetainedLayerId(1)).expect("fractional capture must succeed");
    assert_eq!(frac_content.base_scroll_offset.y, 90.0);
    assert_eq!(frac_content.stationary_targets.y_stick(0), 0.0);
    let frac_sc_path = frac
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("scroll"))
        .unwrap()
        .path
        .clone();
    let frac_hdr_idx =
        frac.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("hdr")).unwrap();
    assert_eq!(hdr_stuck(&frac), (90.25, [0.0, 90.25]));
    assert!(frac.core().scroll.sticky_nodes.painted.contains(&frac_hdr_idx));
    let _ = frac
        .present_arm_pose_headless([240, 240])
        .expect("flush-top header captured at 90.25 must arm PoseOnly");

    wheel_y(&mut frac, 90.25, GesturePhase::Moved);
    let _ = frac
        .present_step_pose_headless([240, 240])
        .expect("PoseOnly return to y=0.0 must succeed");
    assert_eq!(hdr_stuck(&frac), (0.0, [0.0, 0.0]));
    assert!(!frac.core().scroll.sticky_nodes.painted.contains(&frac_hdr_idx));
    assert_eq!(frac.core().stuck_cover(&frac_sc_path, None, "row-10"), Some(0.0));

    wheel_y(&mut frac, -40.0, GesturePhase::Moved);
    let _ = frac
        .present_step_pose_headless([240, 240])
        .expect("PoseOnly re-scroll past 0.0 must succeed");
    assert_eq!(hdr_stuck(&frac), (40.0, [0.0, 40.0]));
    assert_eq!(
        frac.core().scroll.sticky_nodes.painted.iter().filter(|&&i| i == frac_hdr_idx).count(),
        1,
    );
    assert_eq!(frac.core().stuck_cover(&frac_sc_path, None, "row-10"), Some(30.0));

    // Non-flush-top header (y_stick = 90.0) captured at logical 120.25 pt (snapped 120.0 pt) must
    // compute exact (sample.snapped_scroll_offset.y - 90.0) without carrying the 0.25 pt residual.
    let mut non_flush = Runtime::new(
        StickyState { views: Rc::new(Cell::new(0)), mode: StickyMode::Plain },
        sticky_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle(&mut non_flush);
    wheel_y(&mut non_flush, -120.25, GesturePhase::Began);
    settle(&mut non_flush);
    let nf_content = non_flush
        .present_layer_content(RetainedLayerId(1))
        .expect("non-flush fractional capture must succeed");
    assert_eq!(nf_content.base_scroll_offset.y, 120.0);
    assert_eq!(nf_content.stationary_targets.y_stick(0), 90.0);
    let _ = non_flush
        .present_arm_pose_headless([240, 190])
        .expect("non-flush clamped header at 120.25 must arm PoseOnly");
    wheel_y(&mut non_flush, -30.0, GesturePhase::Moved);
    let _ = non_flush
        .present_step_pose_headless([240, 190])
        .expect("non-flush PoseOnly step must succeed");
    let nf_hdr =
        non_flush.elements().into_iter().find(|e| e.key.as_deref() == Some("hdr")).unwrap();
    assert_eq!((nf_hdr.stuck, nf_hdr.stuck_xy), (60.0, [0.0, 60.0]));
}
