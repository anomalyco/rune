use super::*;

fn run(fps: f32, dist: f32) -> Vec<(f32, f32)> {
    let mut t = GrowTrack::settled(0.0);
    t.retarget(dist);
    let mut acc = 0.0;
    let mut out = Vec::new();
    let dt = 1.0 / fps;
    for k in 1..=(2.0 * fps) as usize {
        acc += dt;
        while acc >= SUBSTEP - 1e-6 {
            t.step(GROWTH, &edge::FEATHER, false);
            acc -= SUBSTEP;
        }
        out.push((k as f32 * dt, t.h));
    }
    out
}

#[test]
fn same_curve_at_30_60_120_fps() {
    let a = run(30.0, 457.0);
    let c = run(120.0, 457.0);
    for (t, h) in a {
        let (_, h2) = c.iter().copied().find(|(t2, _)| (t2 - t).abs() < 1e-3).unwrap();
        assert!((h - h2).abs() < 0.5, "t={t} {h} vs {h2}");
    }
}

#[test]
fn monotone_and_capped() {
    let r = run(120.0, 900.0);
    let mut prev = 0.0;
    for &(_, h) in &r {
        assert!(h >= prev - 1e-4);
        assert!(h - prev <= caps::MAX_LONG / 120.0 + 0.01);
        prev = h;
    }
    assert!((r.last().unwrap().1 - 900.0).abs() < 0.5);
}

#[test]
fn a_whole_row_glides_on_the_spring_alone() {
    let mut t = GrowTrack { whole: true, ..GrowTrack::settled(0.0) };
    t.retarget(900.0);
    let (mut prev, mut speeds) = (0.0, Vec::new());
    for _ in 0..180 {
        for _ in 0..2 {
            t.step(GROWTH, &edge::FEATHER, true);
        }
        assert!(t.h >= prev - 1e-4 && t.h <= 900.0, "monotone, no overshoot: {}", t.h);
        speeds.push(t.h - prev);
        prev = t.h;
    }
    let at = |s: f32| speeds.iter().take((s * 120.0) as usize).sum::<f32>();
    assert!(at(0.6) > 0.98 * 900.0, "past the capped speed: {} pt in 0.6 s", at(0.6));
    assert!(!t.moving(), "settled within 1.5 s");
    // One glide: speed rises, then falls, once.
    let peak = speeds.iter().enumerate().fold((0, 0.0), |m, (i, &v)| if v > m.1 { (i, v) } else { m }).0;
    assert!(speeds[..=peak].windows(2).all(|w| w[1] >= w[0] - 1e-3), "{speeds:?}");
    // (The settle snap closes the last SETTLE pt.)
    assert!(speeds[peak..].windows(2).all(|w| w[1] <= w[0] + SETTLE), "{speeds:?}");
}

#[test]
fn a_far_whole_glide_opens_no_harder_than_its_reach() {
    // The largest change in per-frame step at 120 Hz.
    let jerk = |dist: f32| {
        let mut t = GrowTrack { whole: true, ..GrowTrack::settled(0.0) };
        t.retarget(dist);
        let (mut prev, mut step, mut most) = (0.0, 0.0, 0.0f32);
        for _ in 0..360 {
            t.step(GROWTH, &edge::FEATHER, false);
            t.step(GROWTH, &edge::FEATHER, false);
            most = most.max((t.h - prev - step).abs());
            (step, prev) = (t.h - prev, t.h);
        }
        assert!(!t.moving(), "{dist} pt settles");
        most
    };
    // The spring's opening acceleration over a reach-long glide, as a step change per frame.
    let omega = std::f32::consts::TAU / GROWTH.duration;
    let most = WHOLE_REACH * omega * omega / (120.0 * 120.0);
    assert!(jerk(WHOLE_REACH / 2.0) < 0.6 * most, "a short glide keeps the spring's duration");
    for dist in [WHOLE_REACH, 900.0, 3600.0] {
        assert!(jerk(dist) <= most, "{dist} pt: {} vs {most}", jerk(dist));
    }
}

#[test]
fn eases_into_target() {
    for streaming in [false, true] {
        let mut t = GrowTrack::settled(0.0);
        t.streaming = streaming;
        t.retarget(300.0);
        let mut speeds = Vec::new();
        let mut prev = 0.0;
        for _ in 0..120 {
            for _ in 0..4 {
                t.step(GROWTH, &edge::FEATHER, false);
            }
            speeds.push(t.h - prev);
            prev = t.h;
        }
        // motion-lint's stop-dead: a frame at ≥ 0.5 px followed by one under 15% of it.
        for w in speeds.windows(2) {
            assert!(!(w[0] >= 0.5 && w[1] <= 0.15 * w[0]), "{streaming}: {speeds:?}");
        }
    }
}

const FOLD: Spring = Spring::new(0.18, 0.0);

/// A `fold_glide` row whose bottom leaves the window at 900 pt, stepped at 120 Hz on a slow stack spring and a
/// slow commit floor, neither of which may slow it: (seconds, height) per frame.
fn fold(from: f32, to: f32, secs: f32) -> (GrowTrack, Vec<(f32, f32)>) {
    let mut t = GrowTrack { whole: true, duration: 1.0, ..GrowTrack::settled(from) };
    t.set_kind(false, true, Some((FoldGlide { spring: FOLD, feather: None }, 900.0)));
    t.retarget(to);
    let mut out = vec![(0.0, t.h)];
    for k in 1..=(secs * 120.0) as usize {
        t.step(GROWTH, &edge::FEATHER, false);
        t.step(GROWTH, &edge::FEATHER, false);
        out.push((k as f32 / 120.0, t.h));
    }
    (t, out)
}

/// The height `secs` into a fold.
fn at(hs: &[(f32, f32)], secs: f32) -> f32 {
    hs[(secs * 120.0).round() as usize].1
}

#[test]
fn a_fold_glides_on_its_own_spring_however_far() {
    for (from, to) in [(40.0, 640.0), (640.0, 40.0), (40.0, 900.0)] {
        let (t, hs) = fold(from, to, 0.5);
        // A critically damped spring's duration is when it looks done: under 2% to go.
        let left = (at(&hs, FOLD.duration) - to).abs();
        assert!(left < 0.02 * (to - from).abs(), "{from} -> {to}: {left} pt left at 0.18 s");
        assert!(!t.moving(), "{from} -> {to} settles within 0.5 s: {hs:?}");
        assert!(hs.windows(2).all(|w| (w[1].1 - w[0].1) * (to - from) >= -1e-3), "monotone: {hs:?}");
        assert!(hs.iter().all(|&(_, h)| h >= from.min(to) - 1e-3 && h <= from.max(to) + 1e-3), "no overshoot");
    }
}

#[test]
fn a_fold_lands_rather_than_creeping_its_last_sixteenth() {
    // The spring's tail under a sixteenth of a point moves in steps the pixel snap holds and
    // lets go, which reads as the row stopping and setting off again.
    for (from, to) in [(640.0, 40.0), (40.0, 640.0), (3040.0, 40.0), (41.0, 40.0), (40.0, 60.0)] {
        let mut t = GrowTrack { whole: true, ..GrowTrack::settled(from) };
        t.set_kind(false, true, Some((FoldGlide { spring: FOLD, feather: None }, 900.0)));
        t.retarget(to);
        let hs: Vec<f32> = (0..60).map(|_| { t.step(GROWTH, &edge::FEATHER, false); t.step(GROWTH, &edge::FEATHER, false); t.h }).collect();
        let creeping = hs.iter().filter(|&&h| h != to && (h - to).abs() < SETTLE).count();
        assert!(creeping <= 2, "{from} -> {to}: {creeping} frames within a sixteenth of a point: {hs:?}");
        assert!(!t.moving() && t.h == to);
    }
}

#[test]
fn a_fold_past_the_window_moves_only_what_shows() {
    // Shutting: the part below the window goes first, then what shows glides.
    let (t, hs) = fold(3040.0, 40.0, 0.5);
    assert_eq!(hs[0].1, 900.0);
    assert!(at(&hs, FOLD.duration) < 40.0 + 18.0, "{}", at(&hs, FOLD.duration));
    assert!(!t.moving() && t.h == 40.0);
    // Opening: the spring carries the row to the window's edge, then the rest lands at once.
    let (t, hs) = fold(40.0, 3040.0, 0.5);
    assert!(!t.moving() && t.h == 3040.0);
    let jump = hs.iter().position(|&(_, h)| h > 900.0).unwrap();
    assert!(hs[jump - 1].1 > 898.0 && hs[jump].1 == 3040.0, "{:?}", &hs[jump - 2..=jump]);
    assert!(at(&hs, FOLD.duration) > 900.0 - 18.0, "{}", at(&hs, FOLD.duration));
    // The visible edge follows the same spring as a row ending exactly there.
    // Landing the hidden tail costs at most one more sample.
    let (_, visible) = fold(40.0, 900.0, 0.5);
    let settled = visible.iter().position(|&(_, h)| h == 900.0).unwrap();
    assert!(jump <= settled + 1, "hidden tail delayed handoff: {jump} vs {settled}");
}

#[test]
fn a_glide_handed_to_a_whole_row_mid_way_carries_on() {
    let mut t = GrowTrack { whole: true, ..GrowTrack::settled(40.0) };
    t.set_kind(false, true, Some((FoldGlide { spring: FOLD, feather: None }, 200.0)));
    t.retarget(640.0);
    for _ in 0..10 {
        t.step(GROWTH, &edge::FEATHER, false);
    }
    t.set_kind(false, true, None);
    let mut prev = t.h;
    while t.moving() {
        t.step(GROWTH, &edge::FEATHER, false);
        assert!(t.h - prev < 20.0, "a step of {} pt at {}", t.h - prev, t.h);
        prev = t.h;
    }
    assert!((t.h - 640.0).abs() < 0.01, "{}", t.h);
}

#[test]
fn a_fold_feathers_its_moving_edge_both_ways() {
    for (from, to) in [(40.0, 640.0), (640.0, 40.0)] {
        let mut t = GrowTrack { whole: true, ..GrowTrack::settled(from) };
        t.set_kind(false, true, Some((FoldGlide { spring: FOLD, feather: Some(20.0) }, f32::INFINITY)));
        t.retarget(to);
        let mut masks = Vec::new();
        for _ in 0..120 {
            t.step(GROWTH, &edge::FEATHER, false);
            t.step(GROWTH, &edge::FEATHER, false);
            masks.push(t.mask);
        }
        let peak = masks.iter().copied().fold(0.0, f32::max);
        assert!((peak - 20.0).abs() < 1e-3, "{from} -> {to}: feathers to its own depth: {masks:?}");
        assert!(masks[0] < 6.0, "{from} -> {to}: softens as the spring picks up: {masks:?}");
        assert!(masks.windows(2).all(|w| (w[1] - w[0]).abs() < 6.0), "{from} -> {to}: no jump in depth: {masks:?}");
        assert_eq!(*masks.last().unwrap(), 0.0, "{from} -> {to}: crisp at rest");
    }
}

#[test]
fn a_fold_reversed_mid_glide_keeps_its_velocity() {
    let mut t = GrowTrack { whole: true, ..GrowTrack::settled(640.0) };
    t.set_kind(false, true, Some((FoldGlide { spring: FOLD, feather: None }, 900.0)));
    t.retarget(40.0);
    for _ in 0..12 {
        t.step(GROWTH, &edge::FEATHER, false);
    }
    let (h, v) = (t.h, t.v);
    assert!(v < 0.0 && h < 640.0 && h > 40.0);
    t.retarget(640.0);
    assert_eq!(t.h, h, "no jump");
    t.step(GROWTH, &edge::FEATHER, false);
    assert!(t.h < h, "carries on shutting for a moment: {h} -> {}", t.h);
    let mut masks = vec![t.mask];
    for _ in 0..120 {
        t.step(GROWTH, &edge::FEATHER, false);
        masks.push(t.mask);
    }
    // The feather holds through the turn and thins as the glide lands.
    assert!(masks.windows(2).all(|w| (w[1] - w[0]).abs() < 3.0), "{masks:?}");
    assert_eq!(*masks.last().unwrap(), 0.0);
    assert!(!t.moving() && t.h == 640.0, "settles within 0.5 s: {} at {} pt/s", t.h, t.v);
}

#[test]
fn a_fold_reopened_by_what_it_was_cut_by_still_feathers() {
    // Cut by 12 pt under its stuck header and reopened by exactly 12, a fold's contents ride
    // its bottom edge by arithmetic: the slope lands on -1.0 without the row ever being in
    // riding's state, so the glide is an easing and its moving edge feathers like any other.
    let cut = || {
        let mut t = GrowTrack::settled(640.0);
        t.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, 900.0)));
        t.retarget(120.0);
        t.hide_above(12.0);
        t
    };
    // Riding: the contents aren't cut by the edge, so there's nothing to soften.
    let mut riding = cut();
    assert!(matches!(riding.lift, Lift::Riding { .. }));
    riding.step(GROWTH, &edge::FEATHER, false);
    assert_eq!(riding.mask, 0.0, "riding feathers nothing");
    // Reopened by exactly what it was cut by: the same 12 pt, on its edge by the numbers.
    let mut t = cut();
    t.retarget(640.0);
    assert_eq!(t.lift, Lift::Easing { a: 640.0, b: -1.0 }, "pinned by the numbers, not by state");
    assert_eq!(t.lift(), 12.0);
    t.step(GROWTH, &edge::FEATHER, false);
    assert!(t.mask > 2.4, "the moving edge softens at once: {} pt", t.mask);
}

#[test]
fn a_paused_stream_picks_up_without_a_sluggish_quarter_second() {
    // The stream rests (its rate decays to nothing) and then a word lands: the pace floor, not
    // the stale rate, sets how quickly it starts again.
    let mut t = GrowTrack::settled(0.0);
    t.set_kind(true, false, None);
    for _ in 0..240 {
        t.step(GROWTH, &edge::FEATHER, false);
    }
    assert!(!t.moving());
    t.retarget(5.0);
    for _ in 0..24 {
        t.step(GROWTH, &edge::FEATHER, false);
    }
    assert!(t.h > 0.6, "0.1 s after a pause it has climbed {}, not a tenth of a point", t.h);
}

#[test]
fn a_paused_streams_feather_collapses_in_a_tenth_of_a_second() {
    let mut t = GrowTrack::settled(100.0);
    t.mask = edge::FEATHER.mask_max;
    for _ in 0..24 {
        t.step(GROWTH, &edge::FEATHER, false);
    }
    assert!(t.mask <= 14.0, "0.1 s after the stream stops the feather is already thinning: {}", t.mask);
    for _ in 0..24 {
        t.step(GROWTH, &edge::FEATHER, false);
    }
    assert_eq!(t.mask, 0.0, "0.2 s after it stops it is gone, before the stream could visibly restart");
}

#[test]
fn retarget_keeps_velocity() {
    let mut t = GrowTrack::settled(0.0);
    t.retarget(100.0);
    for _ in 0..24 {
        t.step(GROWTH, &edge::FEATHER, false);
    }
    let (h, v) = (t.h, t.v);
    t.retarget(200.0);
    t.step(GROWTH, &edge::FEATHER, false);
    assert!((t.v - v).abs() < v.abs() * 0.5 + 60.0, "{v} -> {}", t.v);
    assert!(t.h > h);
}

#[test]
fn a_linear_edge_feathers_at_once_while_others_ramp() {
    let mut ramped = GrowTrack::settled(0.0);
    let mut linear = GrowTrack { linear_edge: true, ..GrowTrack::settled(0.0) };
    for t in [&mut ramped, &mut linear] {
        t.retarget(200.0);
        t.step(GROWTH, &edge::FEATHER, false);
    }
    assert_eq!(linear.mask, edge::FEATHER.mask_max, "the linear edge takes its full feather");
    assert!(ramped.mask <= caps::MASK_GROW * SUBSTEP + 1e-4, "the default edge ramps: {}", ramped.mask);
}

#[test]
fn streaming_feather_top_never_moves_upward() {
    let mut t = GrowTrack { linear_edge: true, ..GrowTrack::settled(0.0) };
    t.set_kind(true, false, None);
    let edge = StreamEdge { mask_max: 32.0, floor: 22.0, shrink: 110.0, trail: 16.0, accel: 1100.0, ..edge::FEATHER };
    let mut best_opaque = 0.0f32;
    for target in [22.4f32, 44.8, 67.2, 112.2, 132.2] {
        t.retarget(target);
        for _ in 0..80 {
            t.step(GROWTH, &edge, false);
            let opaque_top = t.h - t.mask;
            assert!(
                opaque_top + 1e-3 >= best_opaque,
                "feather top moved upward (flash!): {best_opaque} -> {opaque_top} (h={}, mask={})",
                t.h, t.mask
            );
            best_opaque = best_opaque.max(opaque_top);
        }
    }
}

#[test]
fn streaming_block_jump_stays_jerk_bounded() {
    let mut t = GrowTrack { linear_edge: true, ..GrowTrack::settled(0.0) };
    t.set_kind(true, false, None);
    let edge = StreamEdge { mask_max: 32.0, floor: 22.0, shrink: 110.0, trail: 18.0, accel: 1000.0, ..edge::FEATHER };
    t.retarget(22.4);
    for _ in 0..48 { t.step(GROWTH, &edge, false); }
    t.retarget(67.4); // +45 pt code card mount in a single frame
    let mut max_step_60 = 0.0f32;
    for _ in 0..40 {
        let prev = t.h;
        for _ in 0..4 { t.step(GROWTH, &edge, false); } // 1 frame at 60 fps (4 substeps)
        max_step_60 = max_step_60.max(t.h - prev);
    }
    assert!(max_step_60 < 4.5, "code card mount lurched too hard: {max_step_60:.2} pt/frame");
}

#[test]
fn streaming_c2_zero_overshoot_and_exact_pause_landing() {
    // 5 tok/s + 3 s pause + single-line "Done." must land at exact 0.000 pt with zero overshoot
    // and zero residual feather.
    let mut t = GrowTrack::settled(0.0);
    t.set_kind(true, false, None);
    let edge = edge::FEATHER;
    t.retarget(22.4);
    for _ in 0..720 { // 3 s pause while still streaming
        t.step(GROWTH, &edge, false);
        assert!(t.h <= t.target + 1e-4, "overshoot during pause: {} > {}", t.h, t.target);
    }
    assert!((t.target - t.h).abs() < 0.05, "paused 1-line reply stalled short: {}", t.target - t.h);
    assert!(t.mask <= 0.01, "paused reply kept stale feather: {}", t.mask);
    // Resume into 300 tok/s burst (+22.4 pt every 45 ms), then end stream.
    for k in 2..=12 {
        t.retarget(k as f32 * 22.4);
        for _ in 0..11 {
            t.step(GROWTH, &edge, false);
            assert!(t.h <= t.target + 1e-4, "overshoot during burst: {} > {}", t.h, t.target);
        }
    }
    t.set_kind(false, false, None);
    let mut frames_60 = 0;
    while t.moving() && frames_60 < 60 {
        for _ in 0..4 { t.step(GROWTH, &edge, false); }
        frames_60 += 1;
    }
    assert!(!t.moving(), "must settle within 1 s after burst");
    assert!(frames_60 <= 12, "landing too slow after burst: {frames_60} frames");
    assert_eq!(t.h, t.target);
    assert_eq!(t.mask, 0.0);
}

#[test]
fn ride_up_within_keeps_lift_zero_through_spare_and_reaches_end_at_stage() {
    // Fits within spare + sweep (end == 0): lift stays 0 everywhere.
    let mut t = GrowTrack::settled(40.0);
    t.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, 900.0)));
    t.retarget(460.0);
    t.ride_up_within(600.0, 320.0, 420.0);
    assert_eq!(t.stop_at(), Some(460.0));
    for h in [40.0, 200.0, 459.0, 460.0] {
        t.h = h;
        assert_eq!(t.lift(), 0.0, "fits in spare+sweep: lift must be 0 at h={h}");
    }

    // Exceeds spare + sweep (end > 0): lift stays 0 through [h, h + spare], then rises to end at stage.
    let mut t = GrowTrack::settled(40.0);
    t.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, 900.0)));
    t.retarget(1040.0); // delta = 1000
    t.ride_up_within(1200.0, 320.0, 200.0); // stage = 40 + 520 = 560, end = 480
    assert_eq!(t.stop_at(), Some(560.0));
    for h in [40.0, 140.0, 240.0] {
        t.h = h;
        assert_eq!(t.lift(), 0.0, "during spare: lift must be 0 at h={h}");
    }
    t.h = 400.0; // halfway through sweep (160/320)
    assert!((t.lift() - 240.0).abs() < 1e-3, "halfway through sweep: {}", t.lift());
    t.h = 560.0;
    assert!((t.lift() - 480.0).abs() < 1e-3, "at stage: {}", t.lift());

    // Reopening while already lifted (from > 0) ignores spare and matches ride_up.
    let mut a = GrowTrack::settled(640.0);
    a.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, 900.0)));
    a.retarget(120.0);
    a.hide_above(100.0);
    a.retarget(640.0);
    let mut b = a;
    a.ride_up(300.0);
    b.ride_up_within(300.0, f32::INFINITY, 250.0);
    assert_eq!(a.stop_at(), b.stop_at());
    assert!((a.lift() - b.lift()).abs() < 1e-4);
}

#[test]
fn has_lift_and_ride_to_landing_keep_screen_step_under_one_point() {
    let edge = edge::FEATHER;
    let mut t = GrowTrack::settled(54.0);
    assert!(!t.has_lift());
    t.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, f32::INFINITY)));

    // Fits in spare + sweep: zero lift everywhere (`has_lift() == false`).
    t.retarget(300.0);
    t.ride_up_within(300.0, 320.0, 100.0);
    assert!(!t.has_lift());

    // Tall capped fold (`54 -> 7028` across `110 pt` sweep, `b ≈ 62.4`): `has_lift()` is true
    // even while `h == 54` (`lift() == 0`), and every frame's screen-space step `Δ(h + lift)`
    // into landing stays smooth (no 63 pt snap at `rem < 1.0`).
    let mut tall = GrowTrack::settled(54.0);
    tall.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, f32::INFINITY)));
    tall.retarget(7028.0);
    tall.ride_up_within(7028.0, 110.0, 0.0);
    assert_eq!(tall.lift(), 0.0);
    assert!(tall.has_lift());
    let mut prev_screen_shift = tall.h + tall.lift();
    let mut prev_step = 0.0_f32;
    let mut frames = 0;
    let mut landed = false;
    while tall.moving() && frames < 120 {
        let was_staged = tall.staged();
        for dt in substeps(1.0 / 120.0) {
            tall.step_by(dt, GROWTH, &edge, false, false);
        }
        let shift = tall.h + tall.lift();
        let step = shift - prev_screen_shift;
        assert!(step >= -1e-3, "frame {frames}: screen shift reversed by {step}");
        if was_staged && !tall.staged() {
            landed = true;
            assert!(
                (step - prev_step).abs() < 1.5,
                "7,028 pt fold landed with screen-velocity jump {prev_step} -> {step}"
            );
        }
        prev_step = step;
        prev_screen_shift = shift;
        frames += 1;
    }
    assert!(landed, "staged RideTo handoff must clear stage and run landing check");
    assert!(!tall.staged(), "settled RideTo must clear stage");
    assert!(!tall.moving() && !tall.has_lift());
    assert_eq!(tall.h, 7028.0);
    assert!(
        (tall.restore - 6864.0).abs() < 2.0,
        "expected ~6,864 pt handed off to restore, got {}",
        tall.restore
    );
}

#[test]
fn stream_edge_trail_and_accel_keep_continuous_feather_and_smooth_landing() {
    let custom = StreamEdge {
        mask_max: 24.0,
        shrink: 240.0,
        line_lag: false,
        trail: 18.0,
        accel: 1100.0,
        ..edge::FEATHER
    };
    let mut t = GrowTrack::settled(48.0);
    t.set_kind(true, false, None);
    let mut prev_v = 0.0_f32;
    let mut max_dv = 0.0_f32;
    let mut masks = Vec::new();
    let mut stalls = 0usize;
    // Simulate 8 wrapped lines arriving on bursty 120 ms intervals at 120 Hz on the actual last row
    // (`carrying_tail = false`, `superseded = false`).
    for wrap in 1..=8 {
        t.retarget(48.0 + wrap as f32 * 22.4);
        for f in 0..14 {
            let h0 = t.h;
            for dt in substeps(1.0 / 120.0) {
                t.step_by(dt, GROWTH, &custom, false, false);
            }
            let v = (t.h - h0) * 120.0;
            if wrap >= 2 && v < 1.0 {
                stalls += 1;
            }
            if t.h - 48.0 >= 24.0 {
                masks.push(t.mask);
            }
            if wrap > 1 || f > 0 {
                max_dv = max_dv.max((v - prev_v).abs());
            }
            prev_v = v;
        }
    }
    assert_eq!(stalls, 0, "continuous cushion must prevent inter-batch velocity stalls");
    let min_mid_mask = masks.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(min_mid_mask >= 14.0, "bottom feather must stay deep mid-stream: min={min_mid_mask}");

    // Flip streaming off: compare last-row landing (`carrying_tail = false, superseded = false`)
    // against superseded handoff (`carrying_tail = true, superseded = true`).
    t.set_kind(false, false, None);
    let mut sup = t;
    let v_at_end = prev_v;
    let mut max_land_v = 0.0_f32;
    let mut max_land_dv = 0.0_f32;
    let mut land_frames = 0usize;
    for _ in 0..120 {
        if !t.moving() {
            break;
        }
        let h0 = t.h;
        for dt in substeps(1.0 / 120.0) {
            t.step_by(dt, GROWTH, &custom, false, false);
        }
        assert!(!t.superseded(), "last row without waiting successor must keep superseded == false");
        let v = (t.h - h0) * 120.0;
        max_land_v = max_land_v.max(v);
        max_land_dv = max_land_dv.max((v - prev_v).abs());
        prev_v = v;
        land_frames += 1;
    }
    assert!(!t.moving() && (t.h - t.target).abs() < 1e-3 && t.mask == 0.0);
    assert!(
        max_land_v <= v_at_end + 12.0,
        "last-row landing must not kick velocity above streaming speed ({v_at_end} -> {max_land_v})"
    );
    assert!(max_land_dv < 24.0, "landing deceleration must stay C^2 smooth (max |Δv| = {max_land_dv})");

    let mut sup_frames = 0usize;
    for _ in 0..120 {
        if !sup.moving() {
            break;
        }
        for dt in substeps(1.0 / 120.0) {
            sup.step_by(dt, GROWTH, &custom, true, true);
        }
        if sup.moving() {
            assert!(sup.superseded(), "superseded row must report superseded() == true while climbing");
        }
        sup_frames += 1;
    }
    assert!(!sup.moving() && !sup.superseded() && (sup.h - sup.target).abs() < 1e-3);
    assert!(sup_frames < land_frames, "superseded row must hand off faster ({sup_frames} vs {land_frames})");
}

#[test]
fn on_screen_ride_to_settles_cleanly_without_stalling_staged() {
    for with_fold in [false, true] {
        let mut g = GrowTrack::settled(54.0);
        if with_fold {
            g.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, f32::INFINITY)));
        }
        g.retarget(201.0);
        g.ride_up_within(201.0, 320.0, 100.0);
        assert!(g.staged());
        let mut frames = 0usize;
        while g.moving() && frames < 240 {
            for dt in substeps(1.0 / 120.0) {
                g.step_by(dt, GROWTH, &edge::FEATHER, false, false);
            }
            frames += 1;
        }
        assert!(!g.moving(), "with_fold={with_fold}: RideTo must finish within 2 s");
        assert!(!g.staged(), "with_fold={with_fold}: settled RideTo must clear stage");
        assert!((g.h - 201.0).abs() <= 1e-4, "with_fold={with_fold}: expected h=201.0, got {}", g.h);
        assert_eq!(g.v, 0.0, "with_fold={with_fold}: settled RideTo must zero velocity");
        assert_eq!(g.lift(), 0.0, "with_fold={with_fold}: settled RideTo must clear lift");
    }
}

#[test]
fn short_one_line_streaming_pause_reveals_promptly_without_stalling() {
    let full_line = StreamEdge {
        mask_max: 24.0,
        shrink: 240.0,
        line_lag: false,
        trail: 18.0,
        accel: 1100.0,
        ..edge::FEATHER
    };
    for edge in [edge::FEATHER, full_line] {
        for target in [18.0_f32, 19.0, 20.0] {
            let mut t = GrowTrack::settled(0.0);
            t.set_kind(true, false, None);
            t.retarget(target);
            let mut h_300ms = 0.0_f32;
            let mut settled_at_ms = None;
            for frame in 1..=120 {
                for dt in substeps(1.0 / 120.0) {
                    t.step_by(dt, GROWTH, &edge, false, false);
                }
                assert!(t.h <= target + 1e-4, "{}: overshoot {} > {target}", edge.name, t.h);
                if frame == 36 {
                    h_300ms = t.h;
                }
                if settled_at_ms.is_none() && !t.moving() {
                    settled_at_ms = Some((frame as f32 * 1000.0 / 120.0).round() as u32);
                }
            }
            assert!(
                h_300ms >= target * 0.90,
                "edge={} target={target}: 1-line block stalled at {h_300ms:.2}/{target} after 300 ms",
                edge.name
            );
            let ms = settled_at_ms.expect("1-line paused block must settle well within 1.0 s");
            assert!(
                ms <= 550,
                "edge={} target={target}: 1-line block took {ms} ms to settle during pause",
                edge.name
            );
            assert_eq!(t.h, target);
            assert_eq!(t.mask, 0.0);
        }
    }
}

/// The climb's steady speed with the row held `rem` points short of its target on a steady
/// `rate` pt/s arrival pace, stepped at 120 Hz: how the pacer would move if that distance held.
fn climb_speed_at(rem: f32, rate: f32) -> f32 {
    let mut t = GrowTrack::settled(0.0);
    t.set_kind(true, false, None);
    t.target = 1000.0;
    for _ in 0..120 {
        for dt in substeps(1.0 / 120.0) {
            // One steady pace and one steady remaining distance: the pacer's speed is a function
            // of `rem` at a fixed `rate`, so sweeping `rem` at 120 Hz sweeps that function.
            t.rate = rate;
            t.raw_rate = rate;
            t.h = 1000.0 - rem;
            t.climb(dt, &edge::FEATHER, false);
        }
    }
    t.v
}

#[test]
fn a_steady_climb_passes_the_cushion_edge_without_chattering() {
    // A steady 45-100 pt/s climb spends its last cushion's worth of distance below `rem == c_eff`.
    // The speed there must rise monotonically and without a step. A creep slope clamped between
    // `creep_floor` and `creep_ceil` fell from the arrival rate to ~11-29 pt/s in a single frame at
    // the edge (a 22-63 pt/s cliff at 90 pt/s), and the controller answered that discontinuity
    // with a ~10 Hz sliding-mode limit cycle. Swept finely at 120 Hz, the speed never reverses
    // (no acceleration flips) and never jumps across the edge.
    for rate in [45.0f32, 60.0, 90.0, 100.0] {
        let step = 0.1;
        let mut rem = step;
        let mut prev = climb_speed_at(rem, rate);
        while rem < 40.0 {
            rem += step;
            let v = climb_speed_at(rem, rate);
            assert!(
                v >= prev - 0.3,
                "{rate} pt/s: climb speed reverses at rem={rem:.1}: {prev:.1} -> {v:.1} pt/s"
            );
            assert!(
                v - prev < 3.0,
                "{rate} pt/s: climb speed jumps at rem={rem:.1}: {prev:.1} -> {v:.1} pt/s"
            );
            prev = v;
        }
        assert!(prev > rate, "{rate} pt/s: the climb still climbs at rem=40 pt: {prev:.1} pt/s");
    }
}

#[test]
fn rest_age_counts_only_rest_and_decays_streaming_rate_across_pauses() {
    let mut t = GrowTrack::settled(20.0);
    t.set_kind(true, false, None);

    let mut target = 20.0_f32;
    for k in 0..70 {
        if k % 6 == 0 {
            target += 18.0;
            t.retarget(target);
        }
        for dt in substeps(1.0 / 120.0) {
            t.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
    }
    assert!(t.age > pace::RESTART_AFTER, "active climb accumulated age={}", t.age);
    assert_eq!(t.rest_age, 0.0, "active climb must not accumulate rest_age");

    while t.moving() {
        for dt in substeps(1.0 / 120.0) {
            t.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
    }
    for dt in substeps(0.025) {
        t.step_by(dt, GROWTH, &edge::FEATHER, false, false);
    }
    assert!(t.rest_age > 0.0 && t.rest_age < pace::RESTART_AFTER);
    let rate_before_short = t.rate;

    t.retarget(t.target + 20.0);
    assert!(
        matches!(t.pace, Pace::Climbing { restart, .. } if restart == 0.0),
        "brief pause after long climb must not false-trigger restart: {:?}",
        t.pace
    );
    assert_eq!(t.rest_age, 0.0);

    while t.moving() {
        for dt in substeps(1.0 / 120.0) {
            t.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
    }
    for _ in 0..72 {
        for dt in substeps(1.0 / 120.0) {
            t.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
    }
    assert!(t.rest_age > pace::RESTART_AFTER);
    assert!(
        t.raw_rate < rate_before_short * 0.25 && t.rate < rate_before_short * 0.4,
        "resting pause must decay stale arrival rate ({rate_before_short} -> raw={}, rate={})",
        t.raw_rate,
        t.rate
    );
    t.retarget(t.target + 20.0);
    assert!(
        matches!(t.pace, Pace::Climbing { restart, .. } if restart > 0.0),
        "pause exceeding RESTART_AFTER must arm restart: {:?}",
        t.pace
    );
}

#[test]
fn mount_boost_smoothsteps_and_shrinking_rewrap_ramps_accel_with_j_brake() {
    assert!((pace::mount_boost(0.0, 2.5) - 2.5).abs() < 1e-6);
    assert!((pace::mount_boost(24.0, 2.5) - 2.5).abs() < 1e-6);
    assert!((pace::mount_boost(36.0, 2.5) - 1.25).abs() < 1e-6);
    assert!(pace::mount_boost(48.0, 2.5).abs() < 1e-6);
    assert!(pace::mount_boost(80.0, 2.5).abs() < 1e-6);
    let diff_40 = (pace::mount_boost(39.99, 2.5) - pace::mount_boost(40.01, 2.5)).abs();
    assert!(diff_40 < 0.01, "mount_boost stepped across 40 pt: {diff_40}");

    let mut t = GrowTrack::settled(40.0);
    t.set_kind(true, false, None);
    t.retarget(160.0);
    for _ in 0..6 {
        t.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    }
    let a_before = t.a;
    assert!(a_before > 50.0, "expected positive climbing acceleration, got {a_before}");
    t.retarget(t.h - 24.0);
    t.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    let max_drop = pace::J_BRAKE * SUBSTEP + 1e-3;
    assert!(
        t.a > 0.0 && (a_before - t.a) <= max_drop,
        "shrinking rewrap snapped acceleration ({a_before} -> {}, max_drop={max_drop})",
        t.a
    );
}

#[test]
fn stage_eps_uses_settle_when_aim_equals_target_without_final_frame_pop() {
    let fold = Spring::new(0.20, 0.0);
    // 1. Direct threshold checks: when `aim == target` with `Lift::None`, `rem = 0.5` (< 1.0,
    //    > SETTLE) must NOT snap early; the visible edge waits too when the target is beyond it.
    for stage in [Stage::StopAt(395.0), Stage::RideTo(395.0)] {
        let mut g = GrowTrack::settled(394.5);
        g.set_kind(false, false, Some((FoldGlide { spring: fold, feather: None }, f32::INFINITY)));
        g.retarget(395.0);
        g.stage = stage;
        g.lift = Lift::None;
        g.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
        assert!(
            g.staged() && g.h < 394.9,
            "{stage:?} with aim == target must wait for SETTLE instead of snapping at rem=0.5 (h={})",
            g.h,
        );
    }
    let mut offscreen = GrowTrack::settled(299.5);
    offscreen.set_kind(false, false, Some((FoldGlide { spring: fold, feather: None }, 300.0)));
    offscreen.retarget(395.0);
    assert_eq!(offscreen.stage, Stage::StopAt(300.0));
    offscreen.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert!(
        offscreen.staged() && offscreen.h < 300.0,
        "StopAt(300) handed off with half a point still visible (h={})",
        offscreen.h,
    );

    // 2. Full 60 Hz fold open (138 -> 395 pt via `ride_up`): the settling tail must decay
    //    monotonically without a >1 pt final-frame landing pop.
    let mut g = GrowTrack::settled(138.0);
    g.set_kind(false, false, Some((FoldGlide { spring: fold, feather: None }, f32::INFINITY)));
    g.retarget(395.0);
    g.ride_up(257.0);
    assert!(g.staged());
    let mut prev_h = g.h;
    let mut prev_tail_dh: Option<f32> = None;
    let mut frames = 0usize;
    while g.moving() && frames < 120 {
        for dt in substeps(1.0 / 60.0) {
            g.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
        let dh = g.h - prev_h;
        if prev_h > 380.0 {
            if let Some(prev_dh) = prev_tail_dh {
                assert!(
                    dh <= prev_dh + SETTLE,
                    "frame {frames}: fold landing popped from dh={prev_dh:.3} to dh={dh:.3} (h={:.3})",
                    g.h,
                );
            }
            prev_tail_dh = Some(dh);
        }
        prev_h = g.h;
        frames += 1;
    }
    assert!(prev_tail_dh.is_some(), "must observe settling tail frames above 380 pt");
    assert!(!g.moving() && !g.staged(), "fold must settle cleanly within 2 s");
    assert!((g.h - 395.0).abs() <= 1e-4 && g.v == 0.0, "expected settled 395.0, got h={} v={}", g.h, g.v);
}

#[test]
fn large_coordinate_staged_fold_converges_without_f32_stall() {
    let slow = Spring::new(1.0, 0.0);
    for (stage, lift) in [
        (Stage::StopAt(65_002.0), Lift::None),
        (Stage::RideTo(65_002.0), Lift::None),
        (Stage::RideTo(65_002.0), Lift::Easing { a: 65_002.0, b: -1.0 }),
    ] {
        let mut g = GrowTrack::settled(65_000.0);
        g.set_kind(false, false, Some((FoldGlide { spring: slow, feather: None }, f32::INFINITY)));
        g.retarget(65_002.0);
        g.stage = stage;
        g.lift = lift;
        let mut frames = 0usize;
        while g.moving() && frames < 240 {
            for dt in substeps(1.0 / 60.0) {
                g.step_by(dt, GROWTH, &edge::FEATHER, false, false);
            }
            frames += 1;
        }
        assert!(frames > 15, "{stage:?}: must animate smoothly instead of snapping (frames={frames})");
        assert!(
            !g.moving() && !g.staged(),
            "{stage:?} stalled at h={} (rem={}, v={})",
            g.h,
            65_002.0 - g.h,
            g.v,
        );
        assert!((g.h - 65_002.0).abs() <= 1e-4 && g.v == 0.0, "expected settled 65_002.0, got h={} v={}", g.h, g.v);
    }
}

#[test]
fn lower_edge_finishes_the_visible_fraction_before_cutting_the_hidden_tail() {
    let (t, samples) = fold(300.0, 1311.0, 1.0);
    assert_eq!(t.h, 1311.0);
    let last_visible = samples.iter().rev().find(|(_, h)| *h < 900.0).unwrap().1;
    assert!(900.0 - last_visible < 0.1, "landed early at {last_visible}");
    assert!(samples.iter().all(|(_, h)| *h <= 900.0 || *h == 1311.0));
}

#[test]
fn non_finite_targets_zero_or_negative_dt_and_negative_catch_up_never_panic_or_poison_nan() {
    let bad_edge = [-1.0_f32, -0.01, 0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    for catch_up in bad_edge {
        for duration in bad_edge {
            let edge = StreamEdge { catch_up, duration, ..edge::FEATHER };
            let mut t = GrowTrack { streaming: true, ..GrowTrack::settled(0.0) };
            t.retarget(20.0);
            t.step_by(SUBSTEP, GROWTH, &edge, false, false);
            assert!(
                t.h.is_finite() && t.v.is_finite() && t.target.is_finite() && t.age.is_finite() && t.mask.is_finite(),
                "catch_up={catch_up} duration={duration} produced non-finite state: {t:?}",
            );
            assert!(t.h >= 0.0 && t.h <= 20.0, "catch_up={catch_up} duration={duration} h={}", t.h);
        }
    }

    let mut t = GrowTrack::settled(10.0);
    t.retarget(100.0);
    t.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    let snap = (t.h, t.v, t.target, t.age, t.mask, t.exact_h());
    for dt in [0.0, -0.0, -SUBSTEP, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(substeps(dt).count(), 0, "dt={dt}");
        t.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        assert_eq!((t.h, t.v, t.target, t.age, t.mask, t.exact_h()), snap, "dt={dt}");
        assert!(!t.v.is_nan(), "dt={dt}");
    }
    t.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert!(t.h > snap.0 && t.v.is_finite() && t.v > 0.0);

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let s = GrowTrack::settled(bad);
        assert_eq!((s.h, s.target, s.exact_h()), (0.0, 0.0, 0.0));
        assert!(!s.moving());
    }

    let mut fold = GrowTrack::settled(640.0);
    fold.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, f32::INFINITY)));
    fold.retarget(120.0);
    assert_eq!(fold.hide_above(12.0), 12.0);
    let fold_snap = (fold.h, fold.target, fold.lift(), fold.moving());
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        fold.retarget(bad);
        assert_eq!((fold.h, fold.target, fold.lift(), fold.moving()), fold_snap);
        assert!(matches!(fold.motion, Motion::Fold { limit, shut: true, .. } if limit == f32::INFINITY));
    }
    fold.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert!(matches!(fold.motion, Motion::Fold { limit, .. } if limit == f32::INFINITY));
    assert!(fold.h.is_finite() && fold.v.is_finite() && fold.h < fold_snap.0);

    let mut corrupt = GrowTrack::settled(10.0);
    corrupt.h = f32::NAN;
    corrupt.v = f32::NAN;
    corrupt.target = f32::INFINITY;
    corrupt.age = f32::NAN;
    corrupt.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert_eq!((corrupt.h, corrupt.v, corrupt.target, corrupt.age), (0.0, 0.0, 0.0, 0.0));
    assert!(corrupt.exact_h().is_finite() && !corrupt.moving());

    let mut keep_h = GrowTrack::settled(40.0);
    keep_h.target = f32::NEG_INFINITY;
    keep_h.age = -2.0;
    keep_h.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert_eq!((keep_h.h, keep_h.target, keep_h.age), (40.0, 40.0, 0.0));

    let mut bad_exact = GrowTrack::settled(40.0);
    bad_exact.h = 10.0;
    bad_exact.h_exact = f64::NAN;
    bad_exact.step_by(SUBSTEP, GROWTH, &edge::FEATHER, false, false);
    assert_eq!((bad_exact.h, bad_exact.exact_h()), (40.0, 40.0));

    let mut huge_dur = GrowTrack { streaming: true, duration: f32::MAX, ..GrowTrack::settled(0.0) };
    huge_dur.retarget(20.0);
    huge_dur.step_by(SUBSTEP, GROWTH, &StreamEdge { duration: 2.0, ..edge::FEATHER }, false, false);
    assert!(huge_dur.h.is_finite() && huge_dur.v.is_finite() && huge_dur.h > 0.0);
}

#[test]
fn span_scaled_spring_durations_out_of_range_never_panic() {
    let mut whole = GrowTrack { whole: true, duration: 6000.0, ..GrowTrack::settled(0.0) };
    whole.retarget(1200.0);
    assert_eq!(whole.span, 1200.0);
    whole.step(GROWTH, &edge::FEATHER, false);
    assert!(whole.h.is_finite() && whole.v.is_finite() && whole.mask.is_finite());

    let mut fold_ride = GrowTrack::settled(0.0);
    fold_ride.set_kind(false, false, Some((FoldGlide { spring: FOLD, feather: None }, f32::INFINITY)));
    fold_ride.retarget(1.0e12);
    fold_ride.ride_up_within(1.0e12, 1.0e12, 0.0);
    fold_ride.step(GROWTH, &edge::FEATHER, false);
    assert!(fold_ride.h.is_finite() && fold_ride.v.is_finite() && fold_ride.h > 0.0 && fold_ride.h <= 1.0e12);

    for bad_span in [f32::MAX, f32::INFINITY, f32::NAN, -10.0] {
        for track in [&mut whole, &mut fold_ride] {
            track.span = bad_span;
            track.step(GROWTH, &edge::FEATHER, false);
            assert!(track.h.is_finite() && track.v.is_finite() && track.mask.is_finite());
        }
    }
    assert!(matches!(fold_ride.stage, Stage::RideTo(_)));
}
