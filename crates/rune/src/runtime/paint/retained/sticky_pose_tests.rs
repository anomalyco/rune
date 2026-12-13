//! Phase-A `.sticky_top` `PoseOnly` `ScrollThresholdBounds` tests:
//! - Admits `PoseOnly` while strictly unstuck (`y < y_stick`) and while strictly pushed
//!   (`y > y_push`).
//! - Exits cleanly via `OutsidePaintedCoverage` + same-gesture re-arm on crossing `y_stick` or
//!   `y_push` into clamped state, and refuses to arm while clamped.
//! - Admits `stuck_shadow` while strictly unstuck (clamped before `y_stick`) or pushed, and fails
//!   closed once stuck (`Clamped`); `stuck_fade` still always fails closed.

use std::cell::Cell;
use std::rc::Rc;

use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::{Color, Cx, El, Env, GesturePhase, Runtime, ScrollSpec, Shadow, WheelEvent, col, el};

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

    // While clamped (y = 110 in [90, 260]), PoseOnly must stay declined while preserving
    // same-gesture re-arm across the clamped fallback commit.
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.present_layer_content(RetainedLayerId(1)).is_none(),
        "clamped sticky_top header must route to fallback"
    );
    assert!(
        rt.present_arm_pose_headless([240, 190]).is_err(),
        "actively clamped sticky_top header must fail closed"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "same-gesture re-arm must survive clamped fallback frames"
    );

    // 3. Continuing the SAME continuous scroll gesture directly past y_push = 260 (110 -> 300)
    //    captures on the VERY FIRST pushed frame (using previewed current drawn_y, not stale
    //    clamped st.drawn) and keeps same-gesture re-arm ready without a new gesture!
    wheel_y(&mut rt, -190.0, GesturePhase::Moved);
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

    // 2. Crossing y_stick = 90 (80 -> 110) exits cleanly via OutsidePaintedCoverage + re-arm
    //    right before the shadow appears.
    let rej_before = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::OutsidePaintedCoverage);
    wheel_y(&mut rt, -30.0, GesturePhase::Moved);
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

    // 3. Once stuck (y = 110 in [90, 260]), PoseOnly is rejected and normal paint draws the shadow.
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.present_layer_content(RetainedLayerId(1)).is_none(),
        "stuck sticky_top with stuck_shadow must fail closed to fallback"
    );
    assert!(
        rt.present_arm_pose_headless([240, 190]).is_err(),
        "stuck sticky_top with stuck_shadow must refuse PoseOnly arming"
    );
    let hdr_idx_stuck = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("hdr"))
        .expect("hdr node");
    assert!(
        rt.core().stuck_shadow_alpha(hdr_idx_stuck) > 0.0,
        "stuck header must render its stuck_shadow on normal paint"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "same-gesture re-arm must survive clamped stuck_shadow fallback frames"
    );

    // 4. Past y_push = 260 (110 -> 300), sticky shift and shadow alpha are constant again and
    //    PoseOnly captures on the first pushed frame with travel clamped to (260, +inf).
    wheel_y(&mut rt, -190.0, GesturePhase::Moved);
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
