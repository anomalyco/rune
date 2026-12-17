#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::runtime::input::touch_machine::TOUCH_MIN_FLING_VEL;
use crate::runtime::scroll::snap::{fling_distance, fling_distance_to};
use crate::runtime::scroll::touch::{
    DEFAULT_END_COAST_VEL, TOUCH_END_COAST_VEL, TOUCH_REBOUND_OMEGA, TouchScroll, rebound,
};
use crate::runtime::{SCROLL_DECAY, TouchPhase};
use crate::{
    Color, Cx, Direction, El, Env, GesturePhase, Runtime, ScrollSnapAlign, ScrollSnapType,
    ScrollSpec, WheelEvent, col, el, row,
};

const FRAME: f64 = 1.0 / 60.0;

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> rune_motion::NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("missing scroll node")
        .id
}

fn vertical_list_view(_: &(), _: &mut Cx<()>) -> El {
    let rows = (0..200usize).fold(col().w_full(), |c, i| {
        c.child(el().key(format!("r{i}")).w_full().h(40.0))
    });
    col()
        .key("list")
        .size(300.0, 300.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(rows)
}

fn horizontal_strip_view(rtl: &bool, _: &mut Cx<bool>) -> El {
    let tiles = (0..120usize).fold(row(), |r, i| {
        r.child(el().key(format!("t{i}")).size(60.0, 100.0))
    });
    let mut vp = col().key("strip").size(300.0, 100.0).scroll_x().child(tiles);
    if *rtl {
        vp = vp.dir(Direction::Rtl);
    }
    vp
}

/// Steady ~100 Hz touch pan along Y with exact constant velocity `vel_y` (finger coordinates,
/// pt/s), lifting 5 ms after the final move so `VelocityTrack` measures `vel_y` inside its window.
fn swipe_y_at_vel<S: 'static>(
    rt: &mut Runtime<S>,
    id: u64,
    x: f32,
    y0: f32,
    vel_y: f32,
    duration_s: f64,
    t0: f64,
) {
    let steps = ((duration_s / 0.01).round() as usize).max(4);
    let total_dy = vel_y * duration_s as f32;
    rt.touch(id, TouchPhase::Started, x, y0, t0);
    for i in 1..=steps {
        let frac = i as f64 / steps as f64;
        rt.touch(
            id,
            TouchPhase::Moved,
            x,
            y0 + total_dy * frac as f32,
            t0 + duration_s * frac,
        );
    }
    rt.touch(id, TouchPhase::Ended, x, y0 + total_dy, t0 + duration_s + 0.005);
}

/// Steady ~100 Hz touch pan along X with exact constant velocity `vel_x` (finger coordinates, pt/s).
fn swipe_x_at_vel<S: 'static>(
    rt: &mut Runtime<S>,
    id: u64,
    x0: f32,
    y: f32,
    vel_x: f32,
    duration_s: f64,
    t0: f64,
) {
    let steps = ((duration_s / 0.01).round() as usize).max(4);
    let total_dx = vel_x * duration_s as f32;
    rt.touch(id, TouchPhase::Started, x0, y, t0);
    for i in 1..=steps {
        let frac = i as f64 / steps as f64;
        rt.touch(
            id,
            TouchPhase::Moved,
            x0 + total_dx * frac as f32,
            y,
            t0 + duration_s * frac,
        );
    }
    rt.touch(id, TouchPhase::Ended, x0 + total_dx, y, t0 + duration_s + 0.005);
}

fn settle_frames<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    let mut frames = 0usize;
    while frames < max_frames {
        if !rt.frame(FRAME) {
            return frames;
        }
        frames += 1;
    }
    panic!("touch coast did not settle within {max_frames} frames");
}

#[test]
fn slow_touch_lifts_below_min_fling_vel_stop_without_coasting() {
    assert_eq!(TOUCH_MIN_FLING_VEL, 250.0);
    assert_eq!(TOUCH_END_COAST_VEL, 10.0);

    // 1. Vertical slow drags in both directions across 200..249 pt/s produce 0 coast frames & 0 pt drift.
    let mut rt = Runtime::new((), vertical_list_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let list = node_id(&rt, "list");
    rt.scroll.scrolls.get_mut(&list).unwrap().offset = 2000.0;

    let mut tid = 1u64;
    let mut t = 0.0;
    for speed in [200.0_f32, 220.0, 240.0, 249.0] {
        for sign in [-1.0_f32, 1.0] {
            let dur = 0.08; // total travel >= 16 pt (> TOUCH_SLOP = 8 pt)
            swipe_y_at_vel(&mut rt, tid, 150.0, 150.0, sign * speed, dur, t);
            let lift_offset = rt.scroll.scrolls[&list].offset;
            assert_eq!(
                rt.scroll.scrolls[&list].coast(),
                0.0,
                "vertical speed {speed} below TOUCH_MIN_FLING_VEL must not start coast"
            );
            assert!(
                !rt.frame(FRAME),
                "vertical speed {speed} must produce 0 coast frames"
            );
            assert_eq!(
                rt.scroll.scrolls[&list].offset, lift_offset,
                "vertical speed {speed} must have 0.0 pt coast drift"
            );
            assert!(rt.pointer.touch_scroll().is_none());
            tid += 1;
            t += 0.5;
        }
    }

    // 2. Horizontal LTR and RTL slow drags (< 250 pt/s) also stop crisply with 0 coast frames.
    for rtl in [false, true] {
        let mut rt_x = Runtime::new(rtl, horizontal_strip_view, (300.0, 100.0), Env::new(true, 1.0));
        rt_x.frame(0.0);
        let strip = node_id(&rt_x, "strip");
        rt_x.scroll.scrolls.get_mut(&strip).unwrap().x.offset = 2000.0;

        for (idx, speed) in [200.0_f32, 220.0, 240.0].into_iter().enumerate() {
            let dir = if rtl { 1.0_f32 } else { -1.0_f32 };
            swipe_x_at_vel(&mut rt_x, idx as u64 + 1, 150.0, 50.0, dir * speed, 0.08, idx as f64 * 0.5);
            let lift_x = rt_x.scroll.scrolls[&strip].x.offset;
            assert_eq!(
                rt_x.scroll.scrolls[&strip].x.coast(),
                0.0,
                "rtl={rtl} speed {speed} must not start horizontal coast"
            );
            assert!(
                !rt_x.frame(FRAME),
                "rtl={rtl} speed {speed} must produce 0 coast frames"
            );
            assert_eq!(
                rt_x.scroll.scrolls[&strip].x.offset, lift_x,
                "rtl={rtl} speed {speed} must have 0.0 pt horizontal drift"
            );
        }
    }
}

#[test]
fn deliberate_touch_flings_match_uiscrollview_coast_distance_and_stop_at_10_pt_per_sec() {
    // 1. Vertical flings across 253..3000 pt/s match (v - 10) / 2.002 within < 1% and stop cleanly.
    for (idx, speed) in [253.0_f32, 400.0, 800.0, 1500.0, 3000.0].into_iter().enumerate() {
        let mut rt = Runtime::new((), vertical_list_view, (300.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let list = node_id(&rt, "list");
        rt.scroll.scrolls.get_mut(&list).unwrap().offset = 1000.0;

        let dur = 0.06; // >= 15.18 pt travel (> TOUCH_SLOP = 8 pt)
        swipe_y_at_vel(&mut rt, idx as u64 + 1, 150.0, 260.0, -speed, dur, 0.0);
        let initial_v = rt.scroll.scrolls[&list].coast();
        assert!(
            (initial_v - speed).abs() < 2.0,
            "expected initial coast velocity ~{speed}, got {initial_v}"
        );
        let lift_offset = rt.scroll.scrolls[&list].offset;
        let frames = settle_frames(&mut rt, 400);
        let coasted = rt.scroll.scrolls[&list].offset - lift_offset;
        let expected_dist = f64::from(initial_v - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
        let rel_err = (coasted - expected_dist).abs() / expected_dist;
        assert!(
            rel_err < 0.01,
            "vertical speed {speed}: coasted {coasted:.3} pt vs expected {expected_dist:.3} pt (err {:.3}%)",
            rel_err * 100.0
        );
        let expected_frames = ((f64::from(initial_v) / f64::from(TOUCH_END_COAST_VEL)).ln()
            / f64::from(SCROLL_DECAY)
            / FRAME)
            .ceil() as usize;
        assert!(
            frames.abs_diff(expected_frames) <= 2,
            "vertical speed {speed}: settled in {frames} frames, expected ~{expected_frames}"
        );
        assert_eq!(rt.scroll.scrolls[&list].coast(), 0.0);
        assert!(rt.pointer.touch_scroll().is_none());
    }

    // 2. Horizontal LTR and RTL flings across 253..3000 pt/s match (v - 10) / 2.002 within < 1%.
    for rtl in [false, true] {
        for (idx, speed) in [253.0_f32, 800.0, 3000.0].into_iter().enumerate() {
            let mut rt_x = Runtime::new(rtl, horizontal_strip_view, (300.0, 100.0), Env::new(true, 1.0));
            rt_x.frame(0.0);
            let strip = node_id(&rt_x, "strip");
            rt_x.scroll.scrolls.get_mut(&strip).unwrap().x.offset = 1000.0;

            let dir = if rtl { 1.0_f32 } else { -1.0_f32 };
            let x0 = if rtl { 40.0 } else { 260.0 };
            swipe_x_at_vel(&mut rt_x, idx as u64 + 1, x0, 50.0, dir * speed, 0.06, 0.0);
            let initial_v = rt_x.scroll.scrolls[&strip].x.coast();
            assert!(
                (initial_v - speed).abs() < 2.0,
                "rtl={rtl} speed {speed}: expected ~{speed}, got {initial_v}"
            );
            let lift_x = rt_x.scroll.scrolls[&strip].x.offset;
            let _ = settle_frames(&mut rt_x, 400);
            let coasted = rt_x.scroll.scrolls[&strip].x.offset - lift_x;
            let expected_dist = f64::from(initial_v - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
            let rel_err = (coasted - expected_dist).abs() / expected_dist;
            assert!(
                rel_err < 0.01,
                "rtl={rtl} speed {speed}: coasted {coasted:.3} pt vs expected {expected_dist:.3} pt"
            );
            assert_eq!(rt_x.scroll.scrolls[&strip].x.coast(), 0.0);
            assert!(rt_x.pointer.touch_scroll().is_none());
        }
    }
}

#[test]
fn slow_overscroll_lift_rebounds_flush_to_edges() {
    let mut rt = Runtime::new((), vertical_list_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let list = node_id(&rt, "list");
    let max = rt.scroll.scrolls[&list].max;

    // Top overscroll with slow finger drag (120 pt/s < 250 pt/s): velocity clamps to 0, rebound returns flush to 0.0.
    swipe_y_at_vel(&mut rt, 1, 150.0, 80.0, 120.0, 0.40, 0.0);
    assert!(
        rt.scroll.scrolls[&list].offset < -10.0,
        "must be rubber-banded above top edge: {}",
        rt.scroll.scrolls[&list].offset
    );
    assert_eq!(rt.scroll.scrolls[&list].coast(), 0.0);
    let top_frames = settle_frames(&mut rt, 120);
    assert!(top_frames > 0, "overscrolled top lift must still rebound");
    assert_eq!(rt.scroll.scrolls[&list].offset, 0.0);
    assert!(rt.pointer.touch_scroll().is_none());

    // Bottom overscroll with slow finger drag (-120 pt/s): rebounds flush to max.
    rt.scroll.scrolls.get_mut(&list).unwrap().offset = max;
    rt.frame(FRAME);
    swipe_y_at_vel(&mut rt, 2, 150.0, 220.0, -120.0, 0.40, 1.0);
    assert!(
        rt.scroll.scrolls[&list].offset > max + 10.0,
        "must be rubber-banded past bottom edge: {} vs {max}",
        rt.scroll.scrolls[&list].offset
    );
    assert_eq!(rt.scroll.scrolls[&list].coast(), 0.0);
    let bottom_frames = settle_frames(&mut rt, 120);
    assert!(bottom_frames > 0, "overscrolled bottom lift must still rebound");
    assert_eq!(rt.scroll.scrolls[&list].offset, max);
    assert!(rt.pointer.touch_scroll().is_none());
}

#[test]
fn slow_paging_lift_snaps_to_nearest_while_deliberate_fling_advances() {
    fn paging_view(_: &(), _: &mut Cx<()>) -> El {
        let pages = (0..5usize).fold(col().w_full(), |c, i| {
            c.child(
                el().key(format!("p{i}"))
                    .w_full()
                    .h(200.0)
                    .scroll_snap_align(ScrollSnapAlign::Start),
            )
        });
        col()
            .key("pager")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .child(pages)
    }

    let mut rt = Runtime::new((), paging_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let pager = node_id(&rt, "pager");

    // 1. Slow drag 70 pt forward at 175 pt/s (< 250 pt/s): velocity clamps to 0 -> snaps back to page 0 (0.0).
    swipe_y_at_vel(&mut rt, 1, 150.0, 180.0, -175.0, 0.40, 0.0);
    let _ = settle_frames(&mut rt, 120);
    assert!(
        (rt.scroll.scrolls[&pager].offset - 0.0).abs() < 0.25,
        "slow lift before midpoint must snap to nearest page 0, got {}",
        rt.scroll.scrolls[&pager].offset
    );

    // 2. Slow drag 130 pt forward at 200 pt/s (< 250 pt/s): past midpoint 100 -> snaps to nearest page 1 (200.0).
    swipe_y_at_vel(&mut rt, 2, 150.0, 180.0, -200.0, 0.65, 1.0);
    let _ = settle_frames(&mut rt, 120);
    assert!(
        (rt.scroll.scrolls[&pager].offset - 200.0).abs() < 0.25,
        "slow lift past midpoint must snap to nearest page 1, got {}",
        rt.scroll.scrolls[&pager].offset
    );

    // 3. Deliberate fling 40 pt forward at 400 pt/s (>= 250 pt/s) from page 1 advances to page 2 (400.0).
    swipe_y_at_vel(&mut rt, 3, 150.0, 180.0, -400.0, 0.10, 2.0);
    let _ = settle_frames(&mut rt, 120);
    assert!(
        (rt.scroll.scrolls[&pager].offset - 400.0).abs() < 0.25,
        "deliberate fling >= 250 pt/s must advance to page 2, got {}",
        rt.scroll.scrolls[&pager].offset
    );
}

#[test]
fn fling_distance_matches_settled_touch_coast_distance() {
    for dead in [0.0_f32, 5.0, -5.0, TOUCH_END_COAST_VEL, -TOUCH_END_COAST_VEL, f32::NAN, f32::INFINITY] {
        assert_eq!(
            fling_distance_to(dead, TOUCH_END_COAST_VEL),
            0.0,
            "dead/non-finite touch velocity {dead} must predict 0.0 pt"
        );
    }
    for dead in [0.0_f32, 0.5, -0.5, DEFAULT_END_COAST_VEL, -DEFAULT_END_COAST_VEL, f32::NAN, f32::INFINITY] {
        assert_eq!(fling_distance(dead), 0.0, "dead/non-finite default velocity {dead} must predict 0.0 pt");
    }

    for v in [253.0_f32, 500.0, 1200.0, -700.0] {
        let mut rt = Runtime::new((), vertical_list_view, (300.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let list = node_id(&rt, "list");
        rt.scroll.scrolls.get_mut(&list).unwrap().offset = 2000.0;

        let vertical = rt.touch_scroll_start(150.0, 150.0);
        rt.touch_scroll_pan(150.0, 150.0, false, vertical);
        rt.touch_scroll_end(Some(list), -v); // finger velocity = -offset_vel
        let _ = settle_frames(&mut rt, 400);
        let actual = rt.scroll.scrolls[&list].offset - 2000.0;
        let predicted = fling_distance_to(v, TOUCH_END_COAST_VEL);
        assert!(
            (actual - predicted).abs() < 0.25,
            "v={v}: touch fling_distance_to {predicted:.3} must match actual settled coast {actual:.3}"
        );
    }
}

#[test]
fn programmatic_fling_and_touch_fling_use_distinct_snap_projections() {
    fn paging_view(_: &(), _: &mut Cx<()>) -> El {
        let pages = (0..5usize).fold(col().w_full(), |c, i| {
            c.child(
                el().key(format!("p{i}"))
                    .w_full()
                    .h(200.0)
                    .scroll_snap_align(ScrollSnapAlign::Start),
            )
        });
        col()
            .key("pager")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .child(pages)
    }

    // 1. Programmatic Runtime::fling at 605 pt/s projects to 1.0 pt/s:
    //    (605 - 1) / 2.002 ~= 301.7 pt -> closer to page 2 (400.0) than page 1 (200.0).
    let mut rt_prog = Runtime::new((), paging_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_prog.frame(0.0);
    let pager_prog = node_id(&rt_prog, "pager");
    rt_prog.fling(150.0, 100.0, -605.0);
    let _ = settle_frames(&mut rt_prog, 180);
    assert!(
        (rt_prog.scroll.scrolls[&pager_prog].offset - 400.0).abs() < 0.25,
        "programmatic 605 pt/s fling must still project to 1.0 pt/s and land on page 2 (400.0), got {}",
        rt_prog.scroll.scrolls[&pager_prog].offset
    );

    // 2. Touchscreen fling at 605 pt/s projects to TOUCH_END_COAST_VEL (10.0 pt/s):
    //    (605 - 10) / 2.002 ~= 297.2 pt -> closer to page 1 (200.0) than page 2 (400.0).
    let mut rt_touch = Runtime::new((), paging_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_touch.frame(0.0);
    let pager_touch = node_id(&rt_touch, "pager");
    let v = rt_touch.touch_scroll_start(150.0, 100.0);
    rt_touch.touch_scroll_pan(150.0, 100.0, false, v);
    rt_touch.touch_scroll_end(Some(pager_touch), -605.0);
    let _ = settle_frames(&mut rt_touch, 180);
    assert!(
        (rt_touch.scroll.scrolls[&pager_touch].offset - 200.0).abs() < 0.25,
        "touchscreen 605 pt/s fling must project to 10.0 pt/s and land on page 1 (200.0), got {}",
        rt_touch.scroll.scrolls[&pager_touch].offset
    );

    // 3. Phased trackpad release at 605 pt/s keeps 1.0 pt/s projection -> lands on page 2 (400.0).
    let mut rt_tp = Runtime::new((), paging_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_tp.frame(0.0);
    let pager_tp = node_id(&rt_tp, "pager");
    let v = rt_tp.touch_scroll_start(150.0, 100.0);
    rt_tp.touch_scroll_pan(150.0, 100.0, false, v);
    rt_tp.core_mut().trackpad_scroll_end(Some(pager_tp), -605.0);
    let _ = settle_frames(&mut rt_tp, 180);
    assert!(
        (rt_tp.scroll.scrolls[&pager_tp].offset - 400.0).abs() < 0.25,
        "trackpad 605 pt/s release must keep 1.0 pt/s projection and land on page 2 (400.0), got {}",
        rt_tp.scroll.scrolls[&pager_tp].offset
    );
}

#[test]
fn pose_only_touch_coast_hands_back_and_stops_on_exact_10_pt_per_sec_crossing() {
    fn retained_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..40usize).map(|i| {
            el().key(format!("p-{i}")).size(180.0, 30.0).fill(Color {
                r: 0.2,
                g: 0.25,
                b: 0.35,
                a: 1.0,
            })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(41)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 1200.0),
            0.0,
        ));
        el().w_full().h_full().child(
            col()
                .key("vp")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children(rows)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new((), retained_view, (240.0, 190.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let vp = node_id(&rt, "vp");

    // Start a deliberate vertical touch fling and run one Full frame so the retained layer is painted.
    swipe_y_at_vel(&mut rt, 1, 100.0, 130.0, -2000.0, 0.04, 0.0);
    assert!(rt.frame(FRAME), "post-lift frame must be coasting");
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("retained touch-coast viewport must arm GPU pose");

    // Set coast velocity to 10.5 pt/s:
    // - Frame 1: next_v = 10.5 * exp(-2.002 / 60) ~= 10.16 >= 10.0 -> steps PoseOnly.
    // - Frame 2: next_v = 10.16 * exp(-2.002 / 60) ~= 9.82 < 10.0 -> rejects PoseOnly untouched,
    //   then same-frame Full fallback settles coast to 0.0 on that exact frame.
    {
        let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
        st.mode = st.mode.to_momentum(10.5);
    }
    assert_eq!(rt.core().can_pose_only_frame_with_touch_coast(), Ok(()));
    let plan = rt
        .core_mut()
        .step_retained_pose_only_with_coast(FRAME, [240, 190], 1, 1)
        .expect("next_v >= TOUCH_END_COAST_VEL must step PoseOnly");
    if let Some(bridge) = rt.core_mut().paint.present.as_deref_mut() {
        bridge.note_pose_submit_succeeded(plan.encoded_frame_id);
    }
    let mid_v = rt.scroll.scrolls[&vp].coast();
    let mid_offset = rt.scroll.scrolls[&vp].offset;
    assert!(
        mid_v >= TOUCH_END_COAST_VEL && mid_v < 10.3,
        "after 1 PoseOnly frame expected velocity in [10.0, 10.3), got {mid_v}"
    );

    assert_eq!(
        rt.core_mut()
            .step_retained_pose_only_with_coast(FRAME, [240, 190], 1, 1),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "frame crossing below TOUCH_END_COAST_VEL must reject PoseOnly and hand back to Full"
    );
    assert_eq!(
        rt.scroll.scrolls[&vp].offset, mid_offset,
        "rejected PoseOnly step must leave ScrollState offset untouched for Full fallback"
    );
    assert_eq!(rt.scroll.scrolls[&vp].coast(), mid_v);

    // Same-frame Full fallback finishes that final step and stops coasting immediately.
    assert!(
        !rt.frame(FRAME),
        "Full fallback on the < 10 pt/s crossing frame must settle coasting"
    );
    assert_eq!(rt.scroll.scrolls[&vp].coast(), 0.0);
    assert!(rt.pointer.touch_scroll().is_none());

    // Pre-step gate also rejects any velocity already below TOUCH_END_COAST_VEL.
    swipe_y_at_vel(&mut rt, 2, 100.0, 130.0, -2000.0, 0.04, 1.0);
    assert!(rt.frame(FRAME));
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("re-arm GPU pose");
    {
        let st = rt.scroll.scrolls.get_mut(&vp).unwrap();
        st.mode = st.mode.to_momentum(9.5);
    }
    assert_eq!(
        rt.core().can_pose_only_frame_with_touch_coast(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "touchscreen velocity below TOUCH_END_COAST_VEL must fail closed in can_pose_only_touch_coast"
    );

    // Phased trackpad coast (touch_origin: false) at 9.5 pt/s stays above 1.0 pt/s and remains PoseOnly-eligible.
    *rt.pointer.touch_scroll_mut() = Some(TouchScroll::Coasting {
        id: vp,
        horizontal: false,
        touch_origin: false,
        curve: crate::runtime::scroll::touch::StretchCurve::Touch,
    });
    assert_eq!(
        rt.core().can_pose_only_frame_with_touch_coast(),
        Ok(()),
        "trackpad coast at 9.5 pt/s (> 1.0 pt/s) must remain PoseOnly-eligible"
    );
    rt.present_shutdown();
}

#[test]
fn phased_trackpad_coasting_between_40_and_250_pt_per_sec_stays_intact() {
    let mut rt = Runtime::new((), vertical_list_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    let list = node_id(&rt, "list");

    // Steady phased trackpad drag at ~120 pt/s (-2 pt per 1/60 s frame -> 40 < 120 < 250 pt/s).
    rt.wheel_event(
        WheelEvent::new(0.0, -2.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    rt.frame(FRAME);
    for _ in 0..4 {
        rt.wheel_event(
            WheelEvent::new(0.0, -2.0)
                .at(150.0, 150.0)
                .phase(GesturePhase::Moved)
                .precise(true),
        );
        rt.frame(FRAME);
    }
    rt.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(150.0, 150.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    let lift_v = rt.scroll.scrolls[&list].coast();
    assert!(
        lift_v > 100.0 && lift_v < TOUCH_MIN_FLING_VEL,
        "trackpad 40..250 pt/s swipe must still launch momentum coast (got {lift_v})"
    );
    let lift_offset = rt.scroll.scrolls[&list].offset;
    let frames = settle_frames(&mut rt, 300);
    assert!(frames > 10, "trackpad 120 pt/s coast should animate across frames (got {frames})");
    let coasted = rt.scroll.scrolls[&list].offset - lift_offset;
    let expected = f64::from(lift_v - DEFAULT_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    assert!(
        (coasted - expected).abs() < 0.5,
        "trackpad coast distance {coasted:.2} should preserve full 1.0 pt/s coast ({expected:.2} pt, ~59.4 pt)"
    );
}

fn rebound_apex(offset: f64, vel: f32, max: f64) -> Option<f64> {
    let edge = offset.clamp(0.0, max);
    if offset == edge {
        return None;
    }
    let disp = offset - edge;
    let v = f64::from(vel);
    let b = v + TOUCH_REBOUND_OMEGA * disp;
    if b == 0.0 {
        return None;
    }
    Some(rebound(offset, vel, edge, (v / (TOUCH_REBOUND_OMEGA * b)) as f32).0)
}

fn launch_touch_coast<S: 'static>(rt: &mut Runtime<S>, id: rune_motion::NodeId, start: f64, vel: f32) {
    rt.scroll.scrolls.get_mut(&id).unwrap().offset = start;
    let vertical = rt.touch_scroll_start(150.0, 150.0);
    assert_eq!(vertical, Some(id), "expected touch_scroll_start to capture target viewport");
    rt.touch_scroll_pan(150.0, 150.0, false, vertical);
    rt.touch_scroll_end(Some(id), -vel);
}

#[test]
fn touch_coast_overscroll_is_invariant_across_refresh_rates_and_jitter() {
    let hz120 = [1.0 / 120.0; 12];
    let hz60 = [1.0 / 60.0; 6];
    let hz30 = [1.0 / 30.0; 3];
    let jitter = [0.007, 0.019, 0.011, 0.029, 0.008, 0.016, 0.010];
    let schedules: &[(&str, &[f64])] = &[
        ("120Hz", &hz120),
        ("60Hz", &hz60),
        ("30Hz", &hz30),
        ("jitter", &jitter),
    ];

    let mut probe = Runtime::new((), vertical_list_view, (300.0, 300.0), Env::new(true, 1.0));
    probe.frame(0.0);
    let max = probe.scroll.scrolls[&node_id(&probe, "list")].max;

    for (start, vel, edge) in [
        (0.0, -3000.0_f32, 0.0),
        (5.0, -3000.0_f32, 0.0),
        (60.0, -3000.0_f32, 0.0),
        (max, 3000.0_f32, max),
        (max - 5.0, 3000.0_f32, max),
        (max - 60.0, 3000.0_f32, max),
    ] {
        let mut at_tenth = Vec::with_capacity(schedules.len());
        let mut peaks = Vec::with_capacity(schedules.len());
        for &(name, dts) in schedules {
            let mut rt = Runtime::new((), vertical_list_view, (300.0, 300.0), Env::new(true, 1.0));
            rt.frame(0.0);
            let list = node_id(&rt, "list");
            launch_touch_coast(&mut rt, list, start, vel);
            let mut peak = start;
            for &dt in dts {
                let _ = rt.frame(dt);
                let st = &rt.scroll.scrolls[&list];
                if let Some(apex) = rebound_apex(st.offset, st.coast(), st.max) {
                    peak = if vel < 0.0 { peak.min(apex) } else { peak.max(apex) };
                }
            }
            at_tenth.push(rt.scroll.scrolls[&list].offset);
            peaks.push(peak);
            let _ = settle_frames(&mut rt, 300);
            assert_eq!(rt.scroll.scrolls[&list].offset, edge, "{name} start={start} must settle at {edge}");
            assert!(rt.pointer.touch_scroll().is_none(), "{name} start={start} must clear touch scroll");
        }
        let off_spread = at_tenth.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            - at_tenth.iter().copied().fold(f64::INFINITY, f64::min);
        let peak_spread = peaks.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            - peaks.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(off_spread < 0.25, "start={start} vel={vel}: t=0.1s spread {off_spread:.4} pt ({at_tenth:?})");
        assert!(peak_spread < 0.25, "start={start} vel={vel}: peak spread {peak_spread:.4} pt ({peaks:?})");
        assert!((peaks[0] - edge).abs() > 50.0, "start={start} vel={vel}: expected real overscroll ({peaks:?})");
    }
}

#[test]
fn touch_coast_inward_flick_tiny_max_and_always_bounce_boundary_splits() {
    fn tiny_list_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("tiny")
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(305.0))
    }
    fn fit_bounce_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("fit")
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .always_bounce_y(true)
            .child(el().w_full().h(180.0))
    }

    // 1. Inward flick from -50.0 with +2000 pt/s stays within < 0.5 pt across 30/60/120 Hz.
    let mut settled = Vec::new();
    for hz in [120usize, 60, 30] {
        let dt = 1.0 / hz as f64;
        let mut rt = Runtime::new((), vertical_list_view, (300.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let list = node_id(&rt, "list");
        launch_touch_coast(&mut rt, list, -50.0, 2000.0);
        let mut frames = 0usize;
        while rt.frame(dt) {
            frames += 1;
            assert!(frames < 1000, "{hz}Hz inward flick did not settle");
        }
        settled.push(rt.scroll.scrolls[&list].offset);
        assert_eq!(rt.scroll.scrolls[&list].coast(), 0.0);
        assert!(rt.pointer.touch_scroll().is_none());
    }
    let spread = settled.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - settled.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(spread < 0.5, "inward flick settled spread {spread:.4} pt ({settled:?})");
    assert!(settled[0] > 350.0, "inward flick must coast into viewport, got {settled:?}");

    // 2. Tiny max (5.0): crosses 0.0 and bounces off 5.0 in one coarse 0.1 s step, then settles at 5.0.
    let mut tiny_at_tenth = Vec::new();
    for (steps, dt) in [(1usize, 0.1_f64), (3, 1.0 / 30.0), (6, 1.0 / 60.0), (12, 1.0 / 120.0)] {
        let mut rt = Runtime::new((), tiny_list_view, (300.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tiny = node_id(&rt, "tiny");
        assert_eq!(rt.scroll.scrolls[&tiny].max, 5.0);
        launch_touch_coast(&mut rt, tiny, -50.0, 2000.0);
        for _ in 0..steps {
            let _ = rt.frame(dt);
        }
        let off = rt.scroll.scrolls[&tiny].offset;
        assert!(off.is_finite() && off > 5.0, "steps={steps} expected bounce past max=5.0, got {off}");
        tiny_at_tenth.push(off);
        let _ = settle_frames(&mut rt, 300);
        assert_eq!(rt.scroll.scrolls[&tiny].offset, 5.0);
        assert!(rt.pointer.touch_scroll().is_none());
    }
    let tiny_spread = tiny_at_tenth.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - tiny_at_tenth.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(tiny_spread < 0.25, "tiny-max bounce spread {tiny_spread:.4} pt ({tiny_at_tenth:?})");

    // 3. max == 0.0 (always_bounce_y): stays on continuous rebound and settles flush at 0.0.
    let expected = rebound(-50.0, 2000.0, 0.0, 0.1).0;
    for (steps, dt) in [(3usize, 1.0 / 30.0), (6, 1.0 / 60.0), (12, 1.0 / 120.0)] {
        let mut rt = Runtime::new((), fit_bounce_view, (300.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let fit = node_id(&rt, "fit");
        assert_eq!(rt.scroll.scrolls[&fit].max, 0.0);
        launch_touch_coast(&mut rt, fit, -50.0, 2000.0);
        for _ in 0..steps {
            let _ = rt.frame(dt);
        }
        let off = rt.scroll.scrolls[&fit].offset;
        assert!((off - expected).abs() < 0.25, "always_bounce_y must follow rebound ({off} vs {expected})");
        let _ = settle_frames(&mut rt, 300);
        assert_eq!(rt.scroll.scrolls[&fit].offset, 0.0);
        assert!(rt.pointer.touch_scroll().is_none());
    }
}