use super::*;
use crate::el::{col, el, row};
use crate::runtime::scroll_touch::{HOST_REBOUND_OMEGA, StretchCurve, TouchHold, TouchScroll, rebound_with};
use crate::{Cx, Direction, El, Env, GesturePhase, OverscrollBehavior, Runtime, ScrollSpec, WheelEvent};

const DT: f64 = 1.0 / 60.0;

fn scroll_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("missing scroll node")
        .id
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let st = &rt.scroll.scrolls[&scroll_id(rt, key)];
    (st.offset, st.x.offset)
}

fn scroll_max<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let st = &rt.scroll.scrolls[&scroll_id(rt, key)];
    (st.max, st.x.max)
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    for i in 1..=max_frames {
        if !rt.frame(DT) {
            return i;
        }
    }
    panic!("host trackpad scroll never settled within {max_frames} frames");
}

fn list_view(behavior: &OverscrollBehavior, _: &mut Cx<OverscrollBehavior>) -> El {
    col().size(300.0, 300.0).child(
        col()
            .key("list")
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .overscroll_behavior(*behavior)
            .child(el().w_full().h(1500.0)),
    )
}

fn host_rt(behavior: OverscrollBehavior) -> Runtime<OverscrollBehavior> {
    let mut rt = Runtime::new(behavior, list_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(true);
    rt.core_mut().set_host_trackpad_momentum(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    rt
}

fn wheel(dx: f32, dy: f32, phase: GesturePhase) -> WheelEvent {
    WheelEvent::new(dx, dy).at(150.0, 150.0).phase(phase).precise(true)
}

#[test]
fn host_trackpad_120pt_pull_stretches_6pt_and_catch_preserves_inverse_curve() {
    let mut rt = host_rt(OverscrollBehavior::Auto);
    let max = scroll_max(&rt, "list").0;
    assert_eq!(max, 1200.0);

    // Pull 120 pt past top in one delta -> exactly -6.0 pt (120 / 20).
    rt.wheel_event(wheel(0.0, 120.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - (-6.0)).abs() < 1e-6);
    assert!(!rt.frame(DT), "held stretched pan must not animate before lift");
    assert!((scroll_offset(&rt, "list").0 - (-6.0)).abs() < 1e-6);

    // Lift stationary -> launches rebound; advance past MOMENTUM_GAP (50 ms) so a new finger
    // touch starts a fresh finger phase, catch mid-rebound, and pull 40 pt further outward.
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    for _ in 0..4 {
        assert!(rt.frame(DT), "lifting while stretched must rebound");
    }
    let caught_at = scroll_offset(&rt, "list").0;
    assert!(caught_at < -2.0 && caught_at > -6.0, "expected mid-rebound offset, got {caught_at}");

    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Began));
    rt.wheel_event(wheel(0.0, 40.0, GesturePhase::Moved));
    let expected_after = caught_at - 40.0 / 20.0;
    assert!(
        (scroll_offset(&rt, "list").0 - expected_after).abs() < 1e-5,
        "catching must invert 20x stretch cleanly: expected {expected_after}, got {}",
        scroll_offset(&rt, "list").0
    );
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);

    // Same 120 pt pull past bottom -> max + 6.0 pt.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, max as f32));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -120.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - (max + 6.0)).abs() < 1e-6);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "list").0, max);
}

#[test]
fn host_trackpad_pan_and_momentum_enforce_10pt_dead_zone() {
    let mut rt = host_rt(OverscrollBehavior::Auto);

    // Pan dead zone at top: 4 + 5 = 9 pt stays at 0.0; +1 pt crosses 10 pt and applies all 10 -> -0.5 pt.
    rt.wheel_event(wheel(0.0, 4.0, GesturePhase::Began));
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 5.0, GesturePhase::Moved));
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 1.0, GesturePhase::Moved));
    assert!((scroll_offset(&rt, "list").0 - (-0.5)).abs() < 1e-6);
    rt.wheel_event(wheel(0.0, 110.0, GesturePhase::Moved));
    assert!((scroll_offset(&rt, "list").0 - (-6.0)).abs() < 1e-6);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);

    // Momentum dead zone across deltas: < 10 pt stays clamped with no bounce; >= 10 pt triggers bounce.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 20.0));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 10.0, GesturePhase::Began));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 10.0, GesturePhase::Moved));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    assert!(!rt.frame(DT), "in-bounds lift must not start synthesized coast");

    // AppKit momentumPhase starts within MOMENTUM_GAP: 4 pt + 5 pt = 9 pt -> still clamped, no bounce.
    rt.wheel_event(wheel(0.0, 4.0, GesturePhase::Began));
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    assert!(!rt.frame(DT));
    rt.wheel_event(wheel(0.0, 5.0, GesturePhase::Moved));
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    assert!(!rt.frame(DT), "9 pt momentum excess must stay inside 10 pt dead zone");

    // Next 2 pt delta crosses 10 pt (total 11 pt) -> launches bounce.
    rt.wheel_event(wheel(0.0, 2.0, GesturePhase::Moved));
    assert!(rt.frame(DT), "clearing 10 pt momentum dead zone must launch bounce");
    assert!(scroll_offset(&rt, "list").0 < 0.0);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
}

#[test]
fn host_trackpad_mid_list_lift_starts_no_rune_coast_and_scrolls_1_to_1_during_momentum() {
    let mut rt = host_rt(OverscrollBehavior::Auto);
    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Began));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Moved));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Moved));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!((scroll_offset(&rt, "list").0 - 120.0).abs() < 1e-6);

    // Lifting in-bounds must NOT launch Rune coasting so AppKit drives 1:1 momentum.
    assert!(!rt.frame(DT), "in-bounds lift on macOS host must not coast in Rune");
    assert!((scroll_offset(&rt, "list").0 - 120.0).abs() < 1e-6);

    // AppKit momentumPhase Began arrives within MOMENTUM_GAP (DT = 16.7 ms <= 50 ms) and scrolls 1:1.
    rt.wheel_event(wheel(0.0, -30.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - 150.0).abs() < 1e-6);
    assert!(!rt.frame(DT));
    rt.wheel_event(wheel(0.0, -25.0, GesturePhase::Moved));
    assert!((scroll_offset(&rt, "list").0 - 175.0).abs() < 1e-6);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!(!rt.frame(DT));
    assert!((scroll_offset(&rt, "list").0 - 175.0).abs() < 1e-6);
}

#[test]
fn host_trackpad_momentum_impacts_at_1260_and_3600_pts_bounce_and_ignore_tail() {
    for (delta_per_frame, expected_peak) in [(21.0_f32, 11.495_f64), (60.0_f32, 32.84_f64)] {
        let mut rt = host_rt(OverscrollBehavior::Auto);
        rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 200.0));
        rt.frame(DT);

        // Finger swipe upward, lift in-bounds at offset = 100.
        rt.wheel_event(wheel(0.0, 50.0, GesturePhase::Began));
        rt.frame(DT);
        rt.wheel_event(wheel(0.0, 50.0, GesturePhase::Moved));
        rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
        assert!((scroll_offset(&rt, "list").0 - 100.0).abs() < 1e-6);
        rt.frame(DT);

        // Momentum Began still in-bounds (anchors timestamp), then Moved deltas until top impact.
        rt.wheel_event(wheel(0.0, delta_per_frame, GesturePhase::Began));
        rt.frame(DT);
        let mut impacted = false;
        for _ in 0..10 {
            rt.wheel_event(wheel(0.0, delta_per_frame, GesturePhase::Moved));
            if rt.pointer.touch_scroll().is_some() {
                impacted = true;
                break;
            }
            rt.frame(DT);
        }
        assert!(impacted, "momentum stream at {delta_per_frame}/frame must trigger edge bounce");

        // Feed remaining AppKit momentum tail deltas while stepping: they must be ignored and peak
        // must match 0.31 * v / (12.5 * e) closely without re-triggering after settle.
        let mut max_stretch = 0.0_f64;
        for _ in 0..120 {
            rt.wheel_event(wheel(0.0, delta_per_frame, GesturePhase::Moved));
            let active = rt.frame(DT);
            max_stretch = max_stretch.max(-scroll_offset(&rt, "list").0);
            if !active && scroll_offset(&rt, "list").0 == 0.0 {
                break;
            }
        }
        assert!(
            (max_stretch - expected_peak).abs() < 1.2,
            "delta={delta_per_frame}: expected peak ~{expected_peak:.2} pt, got {max_stretch:.2} pt"
        );
        // Late tail deltas after settle before momentum Ended must remain ignored.
        rt.wheel_event(wheel(0.0, 40.0, GesturePhase::Moved));
        assert_eq!(scroll_offset(&rt, "list").0, 0.0);
        assert!(!rt.frame(DT), "ignored momentum tail must not start a second bounce");
        rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    }
}

#[test]
fn host_trackpad_first_momentum_delta_falls_back_to_lift_velocity() {
    let mut rt = host_rt(OverscrollBehavior::Auto);
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 120.0));
    rt.frame(DT);

    // Fast finger flick (30 pt/frame = 1800 pt/s) stopping at offset = 0.0 in-bounds.
    rt.wheel_event(wheel(0.0, 30.0, GesturePhase::Began));
    for _ in 0..3 {
        rt.frame(DT);
        rt.wheel_event(wheel(0.0, 30.0, GesturePhase::Moved));
    }
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    rt.frame(DT);

    // Phase-switching momentum Began carries a 20 pt delta at the same timestamp (dt = 0) ->
    // falls back to recorded lift_velocity (~-1800 pt/s, peak ~16.4 pt).
    rt.wheel_event(wheel(0.0, 20.0, GesturePhase::Began));
    assert!(rt.pointer.touch_scroll().is_some(), "lift-velocity fallback must launch bounce");
    let mut peak = 0.0_f64;
    for _ in 0..80 {
        let active = rt.frame(DT);
        peak = peak.max(-scroll_offset(&rt, "list").0);
        if !active {
            break;
        }
    }
    assert!(peak > 12.0 && peak < 20.0, "expected ~16.4 pt peak from lift fallback, got {peak:.2}");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
}

#[test]
fn host_trackpad_lift_while_stretched_integrates_exponential_curve_and_ignores_momentum() {
    // Frame-rate independence of rebound_with at HOST_REBOUND_OMEGA (12.5 rad/s).
    let s0 = -6.0;
    let v_offset = -1000.0_f64;
    let v0 = (0.31 * v_offset - HOST_REBOUND_OMEGA * s0) as f32;
    let one = rebound_with(s0, v0, 0.0, 0.25, HOST_REBOUND_OMEGA);
    let mut many = (s0, v0);
    for _ in 0..30 {
        many = rebound_with(many.0, many.1, 0.0, 0.25 / 30.0, HOST_REBOUND_OMEGA);
    }
    assert!((one.0 - many.0).abs() < 1e-3);
    assert!((one.1 - many.1).abs() < 1e-2);
    let analytic = (s0 + 0.31 * v_offset * 0.25) * (-HOST_REBOUND_OMEGA * 0.25).exp();
    assert!((one.0 - analytic).abs() < 1e-4);

    let mut rt = host_rt(OverscrollBehavior::Auto);
    rt.wheel_event(wheel(0.0, 40.0, GesturePhase::Began));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 40.0, GesturePhase::Moved));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 40.0, GesturePhase::Moved));
    assert!((scroll_offset(&rt, "list").0 - (-6.0)).abs() < 1e-6);

    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!(rt.frame(DT), "lifting while stretched must rebound immediately");
    // Trailing AppKit momentumPhase deltas after stretched lift must be ignored.
    rt.wheel_event(wheel(0.0, 60.0, GesturePhase::Began));
    rt.wheel_event(wheel(0.0, 60.0, GesturePhase::Moved));
    let frames = settle(&mut rt, 120);
    assert!(frames > 2 && frames < 60, "expected snappy exponential settle, took {frames} frames");
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
}

#[test]
fn host_trackpad_respects_reduced_motion_and_overscroll_behavior_none() {
    // Reduced motion clamps immediately with zero stretch and zero bounce.
    let mut rt_rm = host_rt(OverscrollBehavior::Auto);
    rt_rm.set_system_reduced_motion(true);
    let _ = rt_rm.frame(0.0);
    assert!(rt_rm.reduced_motion());
    rt_rm.wheel_event(wheel(0.0, 120.0, GesturePhase::Began));
    assert_eq!(scroll_offset(&rt_rm, "list").0, 0.0);
    rt_rm.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!(!rt_rm.frame(DT));

    // Enabling reduced motion mid-stretch clamps cleanly.
    let mut rt_mid = host_rt(OverscrollBehavior::Auto);
    rt_mid.wheel_event(wheel(0.0, 120.0, GesturePhase::Began));
    assert!((scroll_offset(&rt_mid, "list").0 - (-6.0)).abs() < 1e-6);
    rt_mid.set_system_reduced_motion(true);
    rt_mid.frame(DT);
    assert_eq!(scroll_offset(&rt_mid, "list").0, 0.0);

    // OverscrollBehavior::None prevents both pan stretch and momentum bounce.
    let mut rt_none = host_rt(OverscrollBehavior::None);
    rt_none.wheel_event(wheel(0.0, 120.0, GesturePhase::Began));
    assert_eq!(scroll_offset(&rt_none, "list").0, 0.0);
    rt_none.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    assert!(!rt_none.frame(DT));
    rt_none.wheel_event(wheel(0.0, 40.0, GesturePhase::Began));
    assert_eq!(scroll_offset(&rt_none, "list").0, 0.0);
    assert!(!rt_none.frame(DT));
    rt_none.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
}

#[test]
fn host_trackpad_mid_stretch_virtual_anchor_shift_preserves_top_and_bottom_stretch() {
    let mut rt = host_rt(OverscrollBehavior::Auto);
    let id = scroll_id(&rt, "list");
    let max = scroll_max(&rt, "list").0;

    // Top overscroll: pulled 120 pt -> -6.0 pt, shift anchor +40 pt -> raw -80 pt -> -4.0 pt.
    rt.wheel_event(wheel(0.0, 120.0, GesturePhase::Began));
    assert_eq!(
        TouchScroll::hold_for(rt.pointer.touch_scroll(), id, false),
        TouchHold::Active(StretchCurve::HostTrackpad)
    );
    scroll_offset::shift_scroll_anchor(
        &mut rt.scroll.scrolls,
        rt.pointer.touch_scroll_mut(),
        id,
        false,
        40.0,
        OverscrollBehavior::Auto,
    );
    assert!((scroll_offset(&rt, "list").0 - (-4.0)).abs() < 1e-5);
    assert!((rt.scroll.scrolls[&id].max - (max + 40.0)).abs() < 1e-5);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    settle(&mut rt, 120);

    // Bottom overscroll: pulled 120 pt -> max + 6.0 pt, shift anchor +40 pt -> (max + 40) + 6.0 pt.
    let max2 = scroll_max(&rt, "list").0;
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, max2 as f32));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -120.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - (max2 + 6.0)).abs() < 1e-5);
    scroll_offset::shift_scroll_anchor(
        &mut rt.scroll.scrolls,
        rt.pointer.touch_scroll_mut(),
        id,
        false,
        40.0,
        OverscrollBehavior::Auto,
    );
    assert!((scroll_offset(&rt, "list").0 - (max2 + 46.0)).abs() < 1e-5);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    settle(&mut rt, 120);
}

#[test]
fn host_trackpad_horizontal_ltr_and_rtl_overscroll_and_momentum_impact() {
    for rtl in [false, true] {
        fn strip_view(rtl: &bool, _: &mut Cx<bool>) -> El {
            let tiles = (0..12).fold(row(), |r, _| r.child(el().w(100.0).h(100.0)));
            let mut strip = col().key("strip").size(300.0, 100.0).scroll_x().child(tiles);
            if *rtl {
                strip = strip.dir(Direction::Rtl);
            }
            col().size(300.0, 100.0).child(strip)
        }
        let mut rt = Runtime::new(rtl, strip_view, (300.0, 100.0), Env::new(true, 1.0));
        rt.set_trackpad_momentum(true);
        rt.core_mut().set_host_trackpad_momentum(true);
        rt.frame(0.0);
        rt.pointer_move(150.0, 50.0);
        let max_x = scroll_max(&rt, "strip").1;
        assert_eq!(max_x, 900.0);

        // Physical dx that pulls past logical start (offset 0.0): +dx in LTR, -dx in RTL.
        let pull_start = if rtl { -1.0_f32 } else { 1.0_f32 };
        let at_strip = |dx: f32, phase: GesturePhase| {
            WheelEvent::new(dx, 0.0).at(150.0, 50.0).phase(phase).precise(true)
        };

        // 120 pt pull past start -> -6.0 pt, rebounds on lift.
        rt.wheel_event(at_strip(120.0 * pull_start, GesturePhase::Began));
        assert!(
            (scroll_offset(&rt, "strip").1 - (-6.0)).abs() < 1e-5,
            "rtl={rtl}: expected -6.0 pt, got {}",
            scroll_offset(&rt, "strip").1
        );
        rt.wheel_event(at_strip(0.0, GesturePhase::Ended));
        settle(&mut rt, 120);
        assert_eq!(scroll_offset(&rt, "strip").1, 0.0);

        // Momentum edge impact at logical start from offset = 30.0.
        rt.update(|_, tx| tx.scroll_to_instant("strip", 30.0, 0.0));
        rt.frame(DT);
        rt.wheel_event(at_strip(10.0 * pull_start, GesturePhase::Began));
        rt.frame(DT);
        rt.wheel_event(at_strip(0.0, GesturePhase::Ended));
        rt.frame(DT);
        rt.wheel_event(at_strip(10.0 * pull_start, GesturePhase::Began));
        rt.frame(DT);
        rt.wheel_event(at_strip(25.0 * pull_start, GesturePhase::Moved));
        assert!(rt.frame(DT), "rtl={rtl}: horizontal momentum impact must bounce");
        assert!(scroll_offset(&rt, "strip").1 < 0.0, "rtl={rtl}: must bounce past start");
        rt.wheel_event(at_strip(0.0, GesturePhase::Ended));
        settle(&mut rt, 120);
        assert_eq!(scroll_offset(&rt, "strip").1, 0.0);
    }
}
#[test]
fn host_trackpad_rebound_on_list_a_does_not_steal_new_gesture_on_list_b() {
    fn two_lists(_: &(), _: &mut Cx<()>) -> El {
        row()
            .size(300.0, 300.0)
            .child(
                col()
                    .key("list_a")
                    .size(150.0, 300.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(1500.0)),
            )
            .child(
                col()
                    .key("list_b")
                    .size(150.0, 300.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(1500.0)),
            )
    }

    for move_pointer in [true, false] {
        let mut rt = Runtime::new((), two_lists, (300.0, 300.0), Env::new(true, 1.0));
        rt.set_trackpad_momentum(true);
        rt.core_mut().set_host_trackpad_momentum(true);
        rt.frame(0.0);
        rt.pointer_move(75.0, 150.0);

        // Stretch list_a past top and lift so list_a begins rebounding.
        rt.wheel_event(WheelEvent::new(0.0, 120.0).at(75.0, 150.0).phase(GesturePhase::Began).precise(true));
        assert!((scroll_offset(&rt, "list_a").0 - (-6.0)).abs() < 1e-6);
        rt.wheel_event(WheelEvent::new(0.0, 0.0).at(75.0, 150.0).phase(GesturePhase::Ended).precise(true));
        for _ in 0..4 {
            assert!(rt.frame(DT));
        }
        let a_mid = scroll_offset(&rt, "list_a").0;
        assert!(a_mid < -2.0 && a_mid > -6.0, "move_pointer={move_pointer}: list_a must be mid-rebound: {a_mid}");

        // Start a brand-new gesture over list_b: list_b must scroll while list_a finishes rebounding.
        if move_pointer {
            rt.pointer_move(225.0, 150.0);
        }
        rt.wheel_event(WheelEvent::new(0.0, -40.0).at(225.0, 150.0).phase(GesturePhase::Began).precise(true));
        assert!(
            (scroll_offset(&rt, "list_b").0 - 40.0).abs() < 1e-5,
            "move_pointer={move_pointer}: list_b must receive the new gesture, got {}",
            scroll_offset(&rt, "list_b").0
        );
        assert!(
            (scroll_offset(&rt, "list_a").0 - a_mid).abs() < 1e-5,
            "move_pointer={move_pointer}: list_a must not be mutated by list_b's delta"
        );
        rt.wheel_event(WheelEvent::new(0.0, 0.0).at(225.0, 150.0).phase(GesturePhase::Ended).precise(true));
        settle(&mut rt, 120);
        assert_eq!(scroll_offset(&rt, "list_a").0, 0.0, "list_a must finish rebounding cleanly");
        assert!((scroll_offset(&rt, "list_b").0 - 40.0).abs() < 1e-5, "list_b must stay at 40 pt");
    }
}

#[test]
fn host_trackpad_programmatic_scroll_keeps_suppressing_trailing_momentum_tail() {
    // 1. Interrupting an active bounce (MomentumAnimated) with programmatic scroll_to_instant.
    let mut rt = host_rt(OverscrollBehavior::Auto);
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 200.0));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 50.0, GesturePhase::Began));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 50.0, GesturePhase::Moved));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 60.0, GesturePhase::Began));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, 60.0, GesturePhase::Moved));
    assert!(rt.frame(DT), "impact must launch rebound");
    assert!(scroll_offset(&rt, "list").0 < 0.0);

    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 500.0));
    let _ = rt.frame(0.0);
    assert!((scroll_offset(&rt, "list").0 - 500.0).abs() < 1e-5);

    // Trailing AppKit momentum deltas must stay ignored until momentum Ended.
    rt.wheel_event(wheel(0.0, 60.0, GesturePhase::Moved));
    rt.wheel_event(wheel(0.0, 40.0, GesturePhase::Moved));
    assert!(
        (scroll_offset(&rt, "list").0 - 500.0).abs() < 1e-5,
        "trailing momentum tail must not override programmatic destination, got {}",
        scroll_offset(&rt, "list").0
    );
    assert!(!rt.frame(DT));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));

    // Next finger gesture works normally.
    rt.wheel_event(wheel(0.0, -40.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - 540.0).abs() < 1e-5);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));

    // 2. Interrupting in-bounds AppKit momentum with programmatic scroll also suppresses its tail.
    for _ in 0..4 {
        rt.frame(DT);
    }
    rt.wheel_event(wheel(0.0, -30.0, GesturePhase::Began));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -30.0, GesturePhase::Moved));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -25.0, GesturePhase::Began));
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 700.0));
    let _ = rt.frame(0.0);
    assert!((scroll_offset(&rt, "list").0 - 700.0).abs() < 1e-5);
    rt.wheel_event(wheel(0.0, -25.0, GesturePhase::Moved));
    assert!((scroll_offset(&rt, "list").0 - 700.0).abs() < 1e-5);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));
}

#[test]
fn host_trackpad_zero_velocity_momentum_impact_waits_for_measurable_delta() {
    let mut rt = host_rt(OverscrollBehavior::Auto);
    // Synthetic momentum Began at edge with no prior lift velocity and dt == 0.0 clears 10 pt
    // dead zone with v_impact == 0.0: must NOT latch MomentumAnimated so the next timed delta bounces.
    rt.wheel_event(wheel(0.0, 20.0, GesturePhase::Began).momentum(true));
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
    assert!(!rt.frame(DT));

    rt.wheel_event(wheel(0.0, 21.0, GesturePhase::Moved).momentum(true));
    assert!(rt.frame(DT), "subsequent measurable momentum delta must launch rebound");
    assert!(scroll_offset(&rt, "list").0 < 0.0);
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended).momentum(true));
    settle(&mut rt, 120);
    assert_eq!(scroll_offset(&rt, "list").0, 0.0);
}

#[test]
fn host_trackpad_small_15pt_slow_lift_pulls_rebound_smoothly_at_top_and_bottom() {
    let mut rt = host_rt(OverscrollBehavior::Auto);
    let max = scroll_max(&rt, "list").0;

    // 1. Top 15 pt pull (-0.75 pt stretch) with slow stationary lift rebounds across >= 5 monotonic frames.
    rt.wheel_event(wheel(0.0, 15.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - (-0.75)).abs() < 1e-6);
    assert!(!rt.frame(DT), "held stretched pan stays stationary before lift");
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));

    let mut top_trace = vec![scroll_offset(&rt, "list").0];
    for _ in 0..60 {
        let active = rt.frame(DT);
        top_trace.push(scroll_offset(&rt, "list").0);
        if !active {
            break;
        }
    }
    assert_eq!(*top_trace.last().unwrap(), 0.0, "top pull must settle at 0.0");
    let top_frames = top_trace.len() - 1;
    assert!(top_frames >= 5, "15 pt top slow-lift pull must rebound across >= 5 frames, got {top_frames}: {top_trace:?}");
    for w in top_trace.windows(2) {
        assert!(w[1] > w[0] && w[1] <= 0.0, "top rebound must be strictly monotonic toward 0.0: {top_trace:?}");
    }

    // 2. Bottom 15 pt pull (max + 0.75 pt stretch) with slow stationary lift rebounds across >= 5 monotonic frames.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, max as f32));
    rt.frame(DT);
    rt.wheel_event(wheel(0.0, -15.0, GesturePhase::Began));
    assert!((scroll_offset(&rt, "list").0 - (max + 0.75)).abs() < 1e-6);
    assert!(!rt.frame(DT));
    rt.wheel_event(wheel(0.0, 0.0, GesturePhase::Ended));

    let mut bot_trace = vec![scroll_offset(&rt, "list").0];
    for _ in 0..60 {
        let active = rt.frame(DT);
        bot_trace.push(scroll_offset(&rt, "list").0);
        if !active {
            break;
        }
    }
    assert_eq!(*bot_trace.last().unwrap(), max, "bottom pull must settle at max");
    let bot_frames = bot_trace.len() - 1;
    assert!(bot_frames >= 5, "15 pt bottom slow-lift pull must rebound across >= 5 frames, got {bot_frames}: {bot_trace:?}");
    for w in bot_trace.windows(2) {
        assert!(w[1] < w[0] && w[1] >= max, "bottom rebound must be strictly monotonic toward max: {bot_trace:?}");
    }
}
