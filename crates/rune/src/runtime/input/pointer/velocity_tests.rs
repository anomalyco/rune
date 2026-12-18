use std::time::Duration;

use super::DragVelocity;
use crate::el::{Drag, El, Phase, col, el};
use crate::{Cx, Env, Key, KeyEvent, Mods, PointerButton, Runtime, SwipeEdge, TouchPhase, Tx};

fn assert_vel_near(actual: [f32; 2], expected: [f32; 2], eps: f32, context: &str) {
    assert!(
        (actual[0] - expected[0]).abs() <= eps && (actual[1] - expected[1]).abs() <= eps,
        "{context}: expected velocity near {expected:?} (±{eps}), got {actual:?}",
    );
}

#[derive(Default)]
struct Log {
    events: Vec<(Phase, [f32; 2], bool, bool)>,
}

fn drag_view(_: &Log, _: &mut Cx<Log>) -> El {
    el().key("pad").size(300.0, 300.0).on_drag(|s: &mut Log, d: &mut Drag, _| {
        s.events.push((d.phase, d.velocity(), d.cancelled(), d.escaped()));
    })
}

#[test]
fn phase_down_starts_at_zero_and_steady_mouse_drag_reports_xy_velocity() {
    let mut rt = Runtime::new(Log::default(), drag_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Steady diagonal drag: +8 pt X, -4 pt Y per 16 ms => (+500, -250) pt/s.
    rt.pointer_down(20.0, 120.0);
    for step in 1..=4 {
        rt.frame(0.016);
        rt.pointer_move(20.0 + 8.0 * step as f32, 120.0 - 4.0 * step as f32);
    }
    // Release one frame later at the last move position (< FLING_HOLD).
    rt.frame(0.016);
    rt.pointer_up(52.0, 104.0);
    rt.frame(0.0);

    assert_eq!(rt.state.events.len(), 6);
    assert_eq!(rt.state.events[0], (Phase::Down, [0.0, 0.0], false, false));
    for &(phase, vel, cancelled, escaped) in &rt.state.events[1..5] {
        assert_eq!(phase, Phase::Move);
        assert!(!cancelled && !escaped);
        assert_vel_near(vel, [500.0, -250.0], 2.0, "steady mouse Move");
    }
    let up = *rt.state.events.last().unwrap();
    assert_eq!(up.0, Phase::Up);
    assert!(!up.2 && !up.3);
    assert_vel_near(up.1, [500.0, -250.0], 2.0, "steady mouse Up (same pos)");

    // Second drag releasing at a new position also reports accurate velocity, starting fresh at 0.
    rt.update(|s, _| s.events.clear());
    rt.frame(0.016);
    rt.pointer_down(200.0, 40.0);
    for step in 1..=3 {
        rt.frame(0.016);
        rt.pointer_move(200.0 - 12.0 * step as f32, 40.0 + 6.0 * step as f32);
    }
    rt.frame(0.016);
    rt.pointer_up(200.0 - 48.0, 40.0 + 24.0);
    rt.frame(0.0);

    assert_eq!(rt.state.events[0], (Phase::Down, [0.0, 0.0], false, false));
    let up2 = *rt.state.events.last().unwrap();
    assert_eq!(up2.0, Phase::Up);
    assert_vel_near(up2.1, [-750.0, 375.0], 2.0, "steady mouse Up (moving release)");
}

#[test]
fn stationary_pause_before_release_decays_mouse_velocity_to_zero() {
    let mut rt = Runtime::new(Log::default(), drag_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Case A: pause with no pointer moves for > 100 ms before lifting.
    rt.pointer_down(20.0, 20.0);
    for step in 1..=3 {
        rt.frame(0.016);
        rt.pointer_move(20.0 + 10.0 * step as f32, 20.0 + 5.0 * step as f32);
    }
    for _ in 0..8 {
        rt.frame(0.016);
    }
    rt.pointer_up(50.0, 35.0);
    rt.frame(0.0);

    assert_eq!(rt.state.events[0].1, [0.0, 0.0]);
    let up = *rt.state.events.last().unwrap();
    assert_eq!(up, (Phase::Up, [0.0, 0.0], false, false));

    // Case B: pause with repeated same-position pointer_move calls before lifting.
    rt.update(|s, _| s.events.clear());
    rt.frame(0.016);
    rt.pointer_down(20.0, 20.0);
    for step in 1..=3 {
        rt.frame(0.016);
        rt.pointer_move(20.0 + 10.0 * step as f32, 20.0 + 5.0 * step as f32);
    }
    for _ in 0..8 {
        rt.frame(0.016);
        rt.pointer_move(50.0, 35.0);
    }
    rt.pointer_up(50.0, 35.0);
    rt.frame(0.0);

    let up_b = *rt.state.events.last().unwrap();
    assert_eq!(up_b, (Phase::Up, [0.0, 0.0], false, false));
}

#[test]
fn cancel_emits_zero_velocity_and_resets_cleanly_for_next_drag() {
    let mut rt = Runtime::new(Log::default(), drag_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Escape mid-flick cancels with zero velocity.
    rt.pointer_down(10.0, 100.0);
    rt.frame(0.016);
    rt.pointer_move(26.0, 92.0);
    rt.frame(0.016);
    rt.pointer_move(42.0, 84.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);

    let esc_up = *rt.state.events.last().unwrap();
    assert_eq!(esc_up, (Phase::Up, [0.0, 0.0], true, true));

    // Immediate stationary press+release right after cancel leaks zero velocity.
    rt.update(|s, _| s.events.clear());
    rt.frame(0.002);
    rt.pointer_down(100.0, 100.0);
    rt.frame(0.004);
    rt.pointer_up(100.0, 100.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.events,
        [
            (Phase::Down, [0.0, 0.0], false, false),
            (Phase::Up, [0.0, 0.0], false, false),
        ]
    );

    // cancel_pointer mid-flick cancels with zero velocity and resets cleanly.
    rt.update(|s, _| s.events.clear());
    rt.frame(0.016);
    rt.pointer_down(100.0, 100.0);
    rt.frame(0.016);
    rt.pointer_move(120.0, 100.0);
    rt.cancel_pointer();
    rt.frame(0.0);
    let cancel_up = *rt.state.events.last().unwrap();
    assert_eq!(cancel_up, (Phase::Up, [0.0, 0.0], true, false));

    // Following drag starts at [0.0, 0.0] and tracks its own direction.
    rt.update(|s, _| s.events.clear());
    rt.frame(0.016);
    rt.pointer_down(150.0, 100.0);
    rt.frame(0.016);
    rt.pointer_move(142.0, 100.0);
    rt.frame(0.016);
    rt.pointer_up(134.0, 100.0);
    rt.frame(0.0);
    assert_eq!(rt.state.events[0], (Phase::Down, [0.0, 0.0], false, false));
    assert_vel_near(rt.state.events.last().unwrap().1, [-500.0, 0.0], 2.0, "post-cancel drag Up");
}

#[test]
fn touch_drag_reports_steady_velocity_decays_after_pause_and_resets_on_cancel() {
    let mut rt = Runtime::new(Log::default(), drag_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Arbitrary non-zero steady epoch batched before a single frame tick.
    let t0 = 1234.0;
    rt.touch(1, TouchPhase::Started, 20.0, 120.0, t0);
    rt.touch(1, TouchPhase::Moved, 24.0, 118.0, t0 + 0.008); // within TOUCH_SLOP (pre-slop)
    rt.touch(1, TouchPhase::Moved, 32.0, 114.0, t0 + 0.024); // crosses TOUCH_SLOP
    rt.touch(1, TouchPhase::Moved, 40.0, 110.0, t0 + 0.040);
    rt.touch(1, TouchPhase::Moved, 48.0, 106.0, t0 + 0.056);
    rt.touch(1, TouchPhase::Ended, 48.0, 106.0, t0 + 0.072);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.events[0], (Phase::Down, [0.0, 0.0], false, false));
    let up = *rt.state.events.last().unwrap();
    assert_eq!(up.0, Phase::Up);
    assert!(!up.2);
    assert_vel_near(up.1, [500.0, -250.0], 2.0, "steady touch Up");

    // Stationary pause before lift decays touch velocity to [0.0, 0.0].
    rt.update(|s, _| s.events.clear());
    let t1 = 1240.0;
    rt.touch(2, TouchPhase::Started, 20.0, 120.0, t1);
    rt.touch(2, TouchPhase::Moved, 40.0, 120.0, t1 + 0.016);
    rt.touch(2, TouchPhase::Moved, 60.0, 120.0, t1 + 0.032);
    rt.touch(2, TouchPhase::Ended, 60.0, 120.0, t1 + 0.200);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.last().unwrap(), &(Phase::Up, [0.0, 0.0], false, false));

    // Touch cancel reports zero velocity and leaves no stale state.
    rt.update(|s, _| s.events.clear());
    let t2 = 1250.0;
    rt.touch(3, TouchPhase::Started, 20.0, 120.0, t2);
    rt.touch(3, TouchPhase::Moved, 52.0, 120.0, t2 + 0.016);
    rt.touch(3, TouchPhase::Cancelled, 52.0, 120.0, t2 + 0.032);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.events.last().unwrap(), &(Phase::Up, [0.0, 0.0], true, false));
}

#[test]
fn direction_reversal_reports_final_flick_velocity() {
    let mut rt = Runtime::new(Log::default(), drag_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_down(100.0, 100.0);
    rt.frame(0.016);
    rt.pointer_move(108.0, 100.0);
    rt.frame(0.016);
    rt.pointer_move(116.0, 100.0);
    // Reverse left at -750 pt/s (-12 pt / 0.016 s).
    rt.frame(0.016);
    rt.pointer_move(104.0, 100.0);
    rt.frame(0.016);
    rt.pointer_move(92.0, 100.0);
    rt.pointer_up(92.0, 100.0);
    rt.frame(0.0);

    let up = *rt.state.events.last().unwrap();
    assert_eq!(up.0, Phase::Up);
    assert_vel_near(up.1, [-750.0, 0.0], 2.0, "reversed flick Up");
}

#[test]
fn edge_drag_claims_drag_axis_and_secondary_button_report_velocity() {
    #[derive(Default)]
    struct S {
        edge: Vec<(Phase, [f32; 2], bool)>,
        claimed: Vec<(Phase, [f32; 2])>,
        secondary: Vec<(PointerButton, Phase, [f32; 2])>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("root")
            .size(300.0, 300.0)
            .on_edge_drag(SwipeEdge::Left, 20.0, |s: &mut S, d: &mut Drag, _| {
                s.edge.push((d.phase, d.velocity(), d.cancelled()));
            })
            .child(
                col()
                    .key("claimer")
                    .size(300.0, 150.0)
                    .claims_drag_axis(true)
                    .on_drag(|s: &mut S, d: &mut Drag, _| {
                        s.claimed.push((d.phase, d.velocity()));
                    })
                    .child(el().key("btn").size(300.0, 150.0).on_press(|_: &mut S| {})),
            )
            .child(
                el().key("sec")
                    .size(300.0, 150.0)
                    .pointer_buttons([PointerButton::Secondary])
                    .on_drag(|s: &mut S, d: &mut Drag, tx| {
                        s.secondary.push((tx.button(), d.phase, d.velocity()));
                    }),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Edge drag preserves pre-slop pending move velocity across Mode::Pending -> Mode::Edge.
    rt.touch(1, TouchPhase::Started, 5.0, 50.0, 50.0);
    rt.touch(1, TouchPhase::Moved, 8.0, 50.0, 50.300); // linger then nudge inside slop
    rt.touch(1, TouchPhase::Moved, 40.0, 50.0, 50.316); // +32 pt / 16 ms = +2000 pt/s
    rt.touch(1, TouchPhase::Ended, 40.0, 50.0, 50.332);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.edge[0], (Phase::Down, [0.0, 0.0], false));
    assert_vel_near(rt.state.edge[1].1, [2000.0, 0.0], 5.0, "edge drag Move");
    assert_vel_near(rt.state.edge.last().unwrap().1, [2000.0, 0.0], 5.0, "edge drag Up");

    // Cancelled edge drag yields [0.0, 0.0].
    rt.update(|s, _| s.edge.clear());
    rt.touch(2, TouchPhase::Started, 5.0, 50.0, 60.0);
    rt.touch(2, TouchPhase::Moved, 40.0, 50.0, 60.016);
    rt.touch(2, TouchPhase::Cancelled, 40.0, 50.0, 60.032);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edge.last().unwrap(), &(Phase::Up, [0.0, 0.0], true));

    // 2. claims_drag_axis handoff starts at [0.0, 0.0] on Down and carries release velocity.
    rt.pointer_down(100.0, 50.0);
    rt.frame(0.016);
    rt.pointer_move(110.0, 50.0);
    rt.frame(0.016);
    rt.pointer_move(120.0, 50.0);
    rt.frame(0.016);
    rt.pointer_up(120.0, 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.claimed[0], (Phase::Down, [0.0, 0.0]));
    assert_vel_near(rt.state.claimed.last().unwrap().1, [625.0, 0.0], 2.0, "claimed drag Up");

    // 3. Secondary button drag tracks 2D velocity.
    rt.secondary_down(100.0, 200.0);
    rt.frame(0.016);
    rt.pointer_move(108.0, 204.0);
    rt.frame(0.016);
    rt.pointer_move(116.0, 208.0);
    rt.frame(0.016);
    rt.secondary_up(116.0, 208.0);
    rt.frame(0.0);
    assert_eq!(rt.state.secondary[0], (PointerButton::Secondary, Phase::Down, [0.0, 0.0]));
    assert_vel_near(rt.state.secondary.last().unwrap().2, [500.0, 250.0], 2.0, "secondary drag Up");
}

#[test]
fn drag_repeat_decays_touch_velocity_across_epoch_offset_and_preserves_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    // Non-finite samples never poison velocity state.
    let mut raw = DragVelocity::new(0.0, 0.0, false);
    raw.record(None, f64::NAN, 10.0, 10.0);
    raw.record(None, 0.016, f32::NAN, f32::INFINITY);
    assert_eq!(raw.velocity(None, 0.016), [0.0, 0.0]);

    #[derive(Default)]
    struct S {
        repeats: Vec<[f32; 2]>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("pad").size(200.0, 200.0).on_drag(|s: &mut S, d: &mut Drag, tx| {
            if d.phase == Phase::Move {
                if tx.drag_repeat() {
                    s.repeats.push(d.velocity());
                }
                tx.drag_repeat_after(Duration::from_millis(32));
            }
        })
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 20.0, 100.0, 900.0);
    rt.touch(1, TouchPhase::Moved, 36.0, 100.0, 900.016);
    rt.frame(0.0);
    for _ in 0..10 {
        rt.frame(0.016);
    }
    assert!(
        rt.state.repeats.len() >= 2,
        "expected repeat callbacks while holding finger still, got {:?}",
        rt.state.repeats,
    );
    assert_eq!(
        *rt.state.repeats.last().unwrap(),
        [0.0, 0.0],
        "held touch drag repeat should decay velocity to zero despite epoch offset: {:?}",
        rt.state.repeats,
    );
}

#[test]
fn drag_velocity_matches_ols_ring_parity_micro_jitter_and_large_epoch() {
    use crate::runtime::scroll_trackpad::VelocityTrack;

    // 1. Direct bit-for-bit parity with independent (VelocityTrack, VelocityTrack) across
    //    ring wrap-around (> 16 samples), large epoch (t = 1e6), duplicate timestamps,
    //    non-finite samples, 1 px lift jitter, gradual reversal, and stationary pause decay.
    let epoch = 1_000_000.0_f64;
    let mut dv = DragVelocity::new(epoch, 0.0, true);
    let mut vx = VelocityTrack::new(epoch, 0.0);
    let mut vy = VelocityTrack::new(epoch, 0.0);
    let mut last = (0.0_f32, 0.0_f32);

    let feed = |dv: &mut DragVelocity,
                vx: &mut VelocityTrack,
                vy: &mut VelocityTrack,
                last: &mut (f32, f32),
                t: f64,
                dx: f32,
                dy: f32| {
        dv.record(Some(t), 0.0, dx, dy);
        if t.is_finite() && dx.is_finite() && dy.is_finite() && (dx, dy) != *last {
            vx.record(t, dx - last.0, dx);
            vy.record(t, dy - last.1, dy);
            *last = (dx, dy);
        }
        assert_eq!(
            dv.velocity(Some(t), 0.0),
            [vx.release_velocity(t), vy.release_velocity(t)],
            "DragVelocity parity mismatch at t={t}, pos=({dx}, {dy})",
        );
    };

    // 24 steady 120 Hz steps (+8 pt X, -4 pt Y per 8 ms => +1000, -500 pt/s).
    for i in 1..=24 {
        let t = epoch + i as f64 * 0.008;
        feed(&mut dv, &mut vx, &mut vy, &mut last, t, 8.0 * i as f32, -4.0 * i as f32);
    }
    let t_steady = epoch + 24.0 * 0.008;
    assert_vel_near(dv.velocity(Some(t_steady), 0.0), [1000.0, -500.0], 1.0, "epoch 1e6 steady");

    // Non-finite positions and repeated identical positions leave velocity intact and in parity.
    let (steady_x, steady_y) = last;
    feed(&mut dv, &mut vx, &mut vy, &mut last, t_steady + 0.001, f32::NAN, 0.0);
    feed(&mut dv, &mut vx, &mut vy, &mut last, t_steady + 0.001, f32::INFINITY, f32::NEG_INFINITY);
    feed(&mut dv, &mut vx, &mut vy, &mut last, t_steady, steady_x, steady_y);
    assert_vel_near(dv.velocity(Some(t_steady), 0.0), [1000.0, -500.0], 1.0, "post bad inputs");

    // 1 px opposite-sign lift jitter on both axes does not wipe drag momentum.
    feed(&mut dv, &mut vx, &mut vy, &mut last, t_steady + 0.004, steady_x - 1.0, steady_y + 1.0);
    let after_jitter = dv.velocity(Some(t_steady + 0.006), 0.0);
    assert!(
        after_jitter[0] > 800.0 && after_jitter[1] < -350.0,
        "1 px jitter should preserve diagonal DragVelocity momentum, got {after_jitter:?}",
    );

    // Genuine multi-step reversal on X crosses reversal hysteresis cleanly while Y stays flat
    // and decays to 0.0 once prior vertical motion ages out of the 60 ms window.
    let base_x = steady_x; // restore to peak 192.0 before stepping back -3 pt per 8 ms
    let hold_y = last.1;
    feed(&mut dv, &mut vx, &mut vy, &mut last, t_steady + 0.008, base_x, hold_y);
    for step in 1..=3 {
        feed(
            &mut dv,
            &mut vx,
            &mut vy,
            &mut last,
            t_steady + 0.008 * (step + 1) as f64,
            base_x - 3.0 * step as f32,
            hold_y,
        );
    }
    let after_rev = dv.velocity(Some(t_steady + 0.032), 0.0);
    assert!(
        (after_rev[0] + 375.0).abs() <= 2.0,
        "expected X reversal near -375 pt/s, got {after_rev:?}",
    );
    assert!(
        after_rev[1] < 0.0 && after_rev[1] > -300.0,
        "expected partial Y decay while older moves remain in window, got {after_rev:?}",
    );
    for step in 4..=8 {
        feed(
            &mut dv,
            &mut vx,
            &mut vy,
            &mut last,
            t_steady + 0.008 * (step + 1) as f64,
            base_x - 3.0 * step as f32,
            hold_y,
        );
    }
    assert_vel_near(dv.velocity(Some(t_steady + 0.072), 0.0), [-375.0, 0.0], 2.0, "X rev + Y settled");

    // Stationary pause >= 100 ms decays both axes to [0.0, 0.0].
    assert_eq!(dv.velocity(Some(t_steady + 0.200), 0.0), [0.0, 0.0]);

    // 2. End-to-end mouse drag with 1 px rollback right before pointer_up keeps forward velocity.
    let mut rt = Runtime::new(Log::default(), drag_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(20.0, 120.0);
    for step in 1..=5 {
        rt.frame(0.008);
        rt.pointer_move(20.0 + 10.0 * step as f32, 120.0);
    }
    rt.frame(0.004);
    rt.pointer_move(69.0, 120.0); // 1 px opposite-sign lift jitter
    rt.pointer_up(69.0, 120.0);
    rt.frame(0.0);
    let up = *rt.state.events.last().unwrap();
    assert_eq!(up.0, Phase::Up);
    assert!(up.1[0] > 950.0, "1 px release jitter wiped mouse Drag::velocity(): {:?}", up.1);
    assert_eq!(up.1[1], 0.0);
}

#[test]
fn pointer_drag_gesture_active_tracks_down_move_stationary_expiry_resume_up_and_cancel() {
    use super::ACTIVE_DRAG_GESTURE_IDLE;

    let dv = DragVelocity::new(10.0, 1.0, false);
    assert!(dv.active_within(1.0, ACTIVE_DRAG_GESTURE_IDLE));
    assert!(dv.active_within(1.19, ACTIVE_DRAG_GESTURE_IDLE));
    assert!(dv.active_within(0.81, ACTIVE_DRAG_GESTURE_IDLE));
    assert!(!dv.active_within(1.25, ACTIVE_DRAG_GESTURE_IDLE));
    assert!(!dv.active_within(0.75, ACTIVE_DRAG_GESTURE_IDLE));
    assert!(!dv.active_within(f64::NAN, ACTIVE_DRAG_GESTURE_IDLE));
    assert!(!dv.active_within(f64::INFINITY, ACTIVE_DRAG_GESTURE_IDLE));
    assert!(!dv.active_within(1.0, 0.0));

    let mut plain = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().key("btn").size(200.0, 200.0).on_press(|_: &mut ()| {}),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    plain.frame(0.0);
    plain.pointer_down(50.0, 50.0);
    plain.frame(0.016);
    assert!(!plain.core().pointer_drag_gesture_active());
    assert!(!plain.core().input_gesture_active());

    let mut rt = Runtime::new(Log::default(), drag_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().pointer_drag_gesture_active());
    assert!(!rt.core().input_gesture_active());

    rt.pointer_down(40.0, 40.0);
    rt.frame(0.0);
    assert!(rt.core().pointer_drag_gesture_active());
    assert!(rt.core().input_gesture_active());

    rt.frame(0.016);
    rt.pointer_move(52.0, 44.0);
    rt.frame(0.0);
    assert!(rt.core().pointer_drag_gesture_active());

    // Stationary pause (including identical-position moves) stays active below 200 ms.
    for _ in 0..5 {
        rt.frame(0.016);
        rt.pointer_move(52.0, 44.0);
    }
    assert!(rt.core().pointer_drag_gesture_active());

    // Holding stationary past ACTIVE_DRAG_GESTURE_IDLE (14 * 16 ms = 224 ms) expires activity.
    for _ in 0..9 {
        rt.frame(0.016);
        rt.pointer_move(52.0, 44.0);
    }
    assert!(!rt.core().pointer_drag_gesture_active());
    assert!(!rt.core().input_gesture_active());

    // Resuming actual movement activates it again.
    rt.frame(0.016);
    rt.pointer_move(64.0, 48.0);
    rt.frame(0.0);
    assert!(rt.core().pointer_drag_gesture_active());

    // Pointer release clears activity immediately.
    rt.pointer_up(64.0, 48.0);
    rt.frame(0.0);
    assert!(!rt.core().pointer_drag_gesture_active());
    assert!(!rt.core().input_gesture_active());

    // Escape and cancel_pointer both clear activity.
    rt.pointer_down(40.0, 40.0);
    rt.frame(0.016);
    rt.pointer_move(56.0, 40.0);
    assert!(rt.core().pointer_drag_gesture_active());
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(!rt.core().pointer_drag_gesture_active());

    rt.pointer_down(40.0, 40.0);
    rt.frame(0.016);
    rt.pointer_move(56.0, 40.0);
    assert!(rt.core().pointer_drag_gesture_active());
    rt.cancel_pointer();
    rt.frame(0.0);
    assert!(!rt.core().pointer_drag_gesture_active());
}

#[test]
fn touch_drag_brief_lift_pullback_preserves_forward_velocity() {
    let run = |steps: &[(TouchPhase, f32, f64)]| -> (Phase, [f32; 2], bool, bool) {
        let mut rt = Runtime::new(Log::default(), drag_view, (300.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        for &(phase, x, t) in steps {
            rt.touch(1, phase, x, 150.0, t);
            rt.frame(0.016);
        }
        *rt.state.events.last().expect("expected final Phase::Up event")
    };

    // Clean fast rightward swipe: +90 pt over 60 ms => +1500 pt/s.
    let clean = run(&[
        (TouchPhase::Started, 100.0, 0.0),
        (TouchPhase::Moved, 130.0, 0.020),
        (TouchPhase::Moved, 160.0, 0.040),
        (TouchPhase::Moved, 190.0, 0.060),
        (TouchPhase::Moved, 190.0, 0.064),
        (TouchPhase::Ended, 190.0, 0.068),
    ]);
    assert_eq!(clean.0, Phase::Up);
    assert!(!clean.2 && !clean.3);
    assert_vel_near(clean.1, [1500.0, 0.0], 2.0, "clean rightward swipe");

    // Brief 8 pt pullback in 4 ms right before lift stays positive and is not amplified.
    let pullback = run(&[
        (TouchPhase::Started, 100.0, 0.0),
        (TouchPhase::Moved, 130.0, 0.020),
        (TouchPhase::Moved, 160.0, 0.040),
        (TouchPhase::Moved, 190.0, 0.060),
        (TouchPhase::Moved, 182.0, 0.064),
        (TouchPhase::Ended, 182.0, 0.068),
    ]);
    assert_eq!(pullback.0, Phase::Up);
    assert!(!pullback.2 && !pullback.3);
    assert!(
        pullback.1[0] > 1000.0 && pullback.1[0] < 1500.0 && pullback.1[1] == 0.0,
        "brief lift pullback must stay forward and unamplified, got {:?}",
        pullback.1,
    );

    // Symmetric leftward swipe with brief +8 pt pullback in 4 ms stays negative and unamplified.
    let pullback_left = run(&[
        (TouchPhase::Started, 200.0, 0.0),
        (TouchPhase::Moved, 170.0, 0.020),
        (TouchPhase::Moved, 140.0, 0.040),
        (TouchPhase::Moved, 110.0, 0.060),
        (TouchPhase::Moved, 118.0, 0.064),
        (TouchPhase::Ended, 118.0, 0.068),
    ]);
    assert_eq!(pullback_left.0, Phase::Up);
    assert!(!pullback_left.2 && !pullback_left.3);
    assert!(
        pullback_left.1[0] < -1000.0 && pullback_left.1[0] > -1500.0 && pullback_left.1[1] == 0.0,
        "brief leftward lift pullback must stay negative and unamplified, got {:?}",
        pullback_left.1,
    );

    // Intentional sustained reversal (-24 pt over 16 ms) reports the reversed velocity cleanly.
    let reversed = run(&[
        (TouchPhase::Started, 100.0, 0.0),
        (TouchPhase::Moved, 130.0, 0.020),
        (TouchPhase::Moved, 160.0, 0.040),
        (TouchPhase::Moved, 190.0, 0.060),
        (TouchPhase::Moved, 178.0, 0.068),
        (TouchPhase::Moved, 166.0, 0.076),
        (TouchPhase::Ended, 166.0, 0.080),
    ]);
    assert_eq!(reversed.0, Phase::Up);
    assert!(!reversed.2 && !reversed.3);
    assert_vel_near(reversed.1, [-1500.0, 0.0], 2.0, "sustained reversal");

    // Holding still past FLING_HOLD after a pullback decays release velocity to zero.
    let paused = run(&[
        (TouchPhase::Started, 100.0, 0.0),
        (TouchPhase::Moved, 130.0, 0.020),
        (TouchPhase::Moved, 160.0, 0.040),
        (TouchPhase::Moved, 190.0, 0.060),
        (TouchPhase::Moved, 182.0, 0.064),
        (TouchPhase::Ended, 182.0, 0.200),
    ]);
    assert_eq!(paused, (Phase::Up, [0.0, 0.0], false, false));

    // Cancelling after a pullback emits zero velocity with cancelled set.
    let cancelled = run(&[
        (TouchPhase::Started, 100.0, 0.0),
        (TouchPhase::Moved, 130.0, 0.020),
        (TouchPhase::Moved, 160.0, 0.040),
        (TouchPhase::Moved, 190.0, 0.060),
        (TouchPhase::Moved, 182.0, 0.064),
        (TouchPhase::Cancelled, 182.0, 0.068),
    ]);
    assert_eq!(cancelled, (Phase::Up, [0.0, 0.0], true, false));
}
