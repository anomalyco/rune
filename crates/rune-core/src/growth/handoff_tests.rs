use super::*;

const FOLD: Spring = Spring::new(0.20, 0.0);

fn fold_kind(limit: f32) -> (FoldGlide, f32) {
    (
        FoldGlide {
            spring: FOLD,
            feather: None,
        },
        limit,
    )
}

#[test]
fn ride_to_streaming_handoff_never_diverges_lift() {
    for fps in [60.0_f32, 120.0] {
        for keep_glide in [false, true] {
            let mut g = GrowTrack::settled(28.0);
            g.set_kind(false, false, Some(fold_kind(f32::INFINITY)));
            g.retarget(2500.0);
            g.ride_up_within(2472.0, 320.0, 560.0);
            let stage = g.stop_at().unwrap();
            assert!(
                (stage - 908.0).abs() < 1e-4,
                "expected stage=908, got {stage}"
            );

            let mut flipped = false;
            let max_frames = (fps * 3.0) as usize;
            for frame in 0..max_frames {
                if !flipped && g.h >= 620.0 {
                    assert!(g.staged(), "fps={fps}: expected active RideTo at h={}", g.h);
                    g.set_kind(true, false, keep_glide.then_some(fold_kind(f32::INFINITY)));
                    assert!(
                        g.staged() && !g.paced(),
                        "fps={fps} keep_glide={keep_glide}: streaming must wait for RideTo to land",
                    );
                    flipped = true;
                }
                for dt in substeps(1.0 / fps) {
                    g.step_by(dt, GROWTH, &edge::FEATHER, false, false);
                }
                let lift = g.lift();
                let ceiling = (g.target - stage).max(0.0);
                assert!(
                    (0.0..=ceiling + 1e-3).contains(&lift),
                    "fps={fps} keep_glide={keep_glide} frame={frame}: lift={lift} exceeded [0, {ceiling}] at h={}",
                    g.h,
                );
                assert!(
                    g.h + lift <= g.target + 1e-2,
                    "fps={fps} keep_glide={keep_glide} frame={frame}: h={} + lift={lift} > target={}",
                    g.h,
                    g.target,
                );
                if !g.moving() {
                    break;
                }
            }
            assert!(
                flipped,
                "fps={fps}: expected track to cross h >= 620 pt before landing"
            );
            assert!(
                !g.moving() && !g.staged(),
                "fps={fps}: RideTo must settle cleanly: {g:?}"
            );
            assert!(
                (g.h - 2500.0).abs() <= 1e-4,
                "fps={fps}: expected h=2500, got {}",
                g.h
            );
            assert_eq!(g.lift(), 0.0, "fps={fps}: landed track must clear lift");
            assert_eq!(g.mask, 0.0, "fps={fps}: landed track must clear feather");
            assert!(
                g.streaming && g.paced(),
                "fps={fps}: deferred streaming must activate Pace::Climbing on landing"
            );
            assert!(matches!(g.motion, Motion::Spring));
        }
    }

    // Growing target mid-flight while streaming is deferred keeps `RideTo` intact and continuous.
    let mut growing = GrowTrack::settled(28.0);
    growing.set_kind(false, false, Some(fold_kind(f32::INFINITY)));
    growing.retarget(2500.0);
    growing.ride_up_within(2472.0, 320.0, 560.0);
    let stage = growing.stop_at().unwrap();
    let (mut flipped, mut grew) = (false, false);
    for _ in 0..360 {
        if !flipped && growing.h >= 620.0 {
            growing.set_kind(true, false, None);
            flipped = true;
        }
        if flipped && !grew && growing.h >= 720.0 {
            let before = growing.lift();
            growing.retarget(2522.0);
            assert_eq!(
                growing.stop_at(),
                Some(stage),
                "growing retarget must preserve active RideTo stage"
            );
            assert!(
                (growing.lift() - before).abs() < 1e-2,
                "lift jumped on retarget: {before} -> {}",
                growing.lift()
            );
            grew = true;
        }
        for dt in substeps(1.0 / 120.0) {
            growing.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
        assert!(growing.lift() <= (growing.target - stage).max(0.0) + 1e-3);
        if !growing.moving() {
            break;
        }
    }
    assert!(grew && !growing.moving() && !growing.staged() && growing.paced());
    assert!((growing.h - 2522.0).abs() <= 1e-4 && growing.lift() == 0.0);

    // Shrinking target below `stage` mid-flight clears `stage`, activates streaming, and eases lift to 0.
    let mut shrinking = GrowTrack::settled(28.0);
    shrinking.set_kind(false, false, Some(fold_kind(f32::INFINITY)));
    shrinking.retarget(2500.0);
    shrinking.ride_up_within(2472.0, 320.0, 560.0);
    while shrinking.h < 620.0 {
        for dt in substeps(1.0 / 120.0) {
            shrinking.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
    }
    shrinking.set_kind(true, false, None);
    let lift_at_shrink = shrinking.lift();
    shrinking.retarget(500.0);
    assert!(!shrinking.staged() && shrinking.paced() && matches!(shrinking.motion, Motion::Spring));
    assert!((shrinking.lift() - lift_at_shrink).abs() < 1e-2);
    let mut peak_h = shrinking.h;
    let mut prev_lift = lift_at_shrink;
    for _ in 0..360 {
        for dt in substeps(1.0 / 120.0) {
            shrinking.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
        peak_h = peak_h.max(shrinking.h);
        let lift = shrinking.lift();
        assert!(
            lift <= lift_at_shrink + 1e-3,
            "braking overshoot pushed lift above start: {lift} > {lift_at_shrink} at h={}",
            shrinking.h,
        );
        assert!(
            lift <= prev_lift + 1e-3,
            "lift must decay monotonically across braking overshoot: {prev_lift} -> {lift}",
        );
        prev_lift = lift;
        if !shrinking.moving() {
            break;
        }
    }
    assert!(
        peak_h > 635.0,
        "expected brake_rewrap momentum overshoot past 635 pt, got {peak_h}",
    );
    assert!(!shrinking.moving() && (shrinking.h - 500.0).abs() <= 1e-4 && shrinking.lift() == 0.0);

    // On-screen `RideTo` (`aim == target`) and `Stage::StopAt` both defer and hand off cleanly.
    for (target, limit, ride) in [(201.0_f32, f32::INFINITY, true), (2500.0, 900.0, false)] {
        let mut g = GrowTrack::settled(28.0);
        g.set_kind(false, false, Some(fold_kind(limit)));
        g.retarget(target);
        if ride {
            g.ride_up_within(target - 28.0, 320.0, 100.0);
        }
        let trigger = if ride { 100.0 } else { 400.0 };
        while g.h < trigger {
            for dt in substeps(1.0 / 120.0) {
                g.step_by(dt, GROWTH, &edge::FEATHER, false, false);
            }
        }
        g.set_kind(true, false, None);
        assert!(g.staged() && !g.paced());
        for _ in 0..360 {
            for dt in substeps(1.0 / 120.0) {
                g.step_by(dt, GROWTH, &edge::FEATHER, false, false);
            }
            if !g.moving() {
                break;
            }
        }
        assert!(!g.moving() && !g.staged() && g.paced() && matches!(g.motion, Motion::Spring));
        assert!((g.h - target).abs() <= 1e-4 && g.lift() == 0.0);
    }
}

#[test]
fn deferred_stage_preserves_spare_lift_start_across_tiny_slope_and_aim_retargets() {
    // (a) Tiny initial slope (`b = 2 / 320 = 0.00625 < 1/64`): growing to 2,500 while still in
    // the spare prefix (`h < 588`) must keep lift at 0 through `h = 588`.
    let mut tiny = GrowTrack::settled(28.0);
    tiny.set_kind(false, false, Some(fold_kind(f32::INFINITY)));
    tiny.retarget(910.0);
    tiny.ride_up_within(882.0, 320.0, 560.0);
    tiny.set_exact_h(400.0);
    tiny.set_kind(true, false, None);
    tiny.retarget(2500.0);
    for h in [400.0_f64, 500.0, 588.0] {
        tiny.set_exact_h(h);
        assert_eq!(
            tiny.lift(),
            0.0,
            "tiny-slope retarget must stay unlifted at h={h}"
        );
    }
    tiny.set_exact_h(908.0);
    assert!((tiny.lift() - 1592.0).abs() < 1e-2, "got {}", tiny.lift());

    // (b) Temporarily retargeting to `aim` (`Lift::None`) then back to 2,500 while `h < 588`
    // must resume the exact unlifted prefix up to `588`.
    let mut aim = GrowTrack::settled(28.0);
    aim.set_kind(false, false, Some(fold_kind(f32::INFINITY)));
    aim.retarget(2500.0);
    aim.ride_up_within(2472.0, 320.0, 560.0);
    aim.set_exact_h(400.0);
    aim.set_kind(true, false, None);
    aim.retarget(908.0);
    assert_eq!(aim.lift, Lift::None);
    assert_eq!(aim.stage_lift_start, Some(588.0));
    aim.set_exact_h(500.0);
    aim.retarget(2500.0);
    for h in [500.0_f64, 588.0] {
        aim.set_exact_h(h);
        assert_eq!(
            aim.lift(),
            0.0,
            "aim-roundtrip retarget must stay unlifted at h={h}"
        );
    }
    aim.set_exact_h(908.0);
    assert!((aim.lift() - 1592.0).abs() < 1e-2, "got {}", aim.lift());

    // Nested height shift moves `stage_lift_start` in lockstep (`588 -> 638`).
    aim.set_exact_h(500.0);
    aim.shift_nested_height(50.0);
    assert_eq!(aim.stage_lift_start, Some(638.0));
    aim.retarget(2600.0);
    aim.set_exact_h(600.0);
    assert_eq!(
        aim.lift(),
        0.0,
        "shifted spare prefix must remain unlifted below 638"
    );
    aim.set_exact_h(958.0);
    assert!((aim.lift() - 1642.0).abs() < 1e-2, "got {}", aim.lift());

    // Once past `stage_lift_start`, a deferred retarget anchors continuously at `self.h`.
    aim.set_exact_h(700.0);
    let before = aim.lift();
    assert!(before > 100.0);
    aim.retarget(2650.0);
    assert!(
        (aim.lift() - before).abs() < 1e-2,
        "lift jumped: {before} -> {}",
        aim.lift()
    );
    aim.set_exact_h(958.0);
    assert!((aim.lift() - 1692.0).abs() < 1e-2, "got {}", aim.lift());
}

#[test]
fn streaming_climbing_to_fold_collapse_uses_fold_spring_not_brake_rewrap() {
    for (limit, max_secs) in [(600.0_f32, 0.40_f32), (900.0, 0.45), (f32::INFINITY, 0.50)] {
        let mut g = GrowTrack::settled(2500.0);
        g.set_kind(true, false, None);
        g.rate = 180.0;
        g.raw_rate = 220.0;
        g.a = 900.0;
        g.rest_age = 0.12;
        g.rested_at = Some(4.5);
        assert!(g.paced());

        g.set_kind(false, false, Some(fold_kind(limit)));
        g.retarget(28.0);
        assert_eq!(
            g.pace,
            Pace::Rest,
            "limit={limit}: collapse must reset Pace::Climbing"
        );
        assert_eq!(
            (g.rate, g.raw_rate, g.a, g.rest_age, g.rested_at),
            (0.0, 0.0, 0.0, 0.0, None)
        );

        let mut frames = 0usize;
        while g.moving() && frames < 240 {
            if frames == 6 {
                let v_before = g.v;
                assert!(
                    v_before < -100.0,
                    "limit={limit}: expected brisk closing velocity, got {v_before}"
                );
                g.set_kind(false, false, Some(fold_kind(limit)));
                assert_eq!(
                    g.v, v_before,
                    "repeated set_kind must not disturb fold velocity"
                );
            }
            for dt in substeps(1.0 / 120.0) {
                g.step_by(dt, GROWTH, &edge::FEATHER, false, false);
            }
            frames += 1;
        }
        let secs = frames as f32 / 120.0;
        assert!(
            !g.moving() && secs < max_secs,
            "limit={limit}: expected fold spring to settle in < {max_secs:.2} s, got {secs:.3} s (h={})",
            g.h,
        );
        assert!((g.h - 28.0).abs() <= 1e-4);
    }

    // Reversed order (`retarget` before `set_kind`) must also skip `brake_rewrap` on `step_by`.
    let mut rev = GrowTrack::settled(2500.0);
    rev.set_kind(true, false, None);
    rev.retarget(28.0);
    rev.set_kind(false, false, Some(fold_kind(900.0)));
    rev.step(GROWTH, &edge::FEATHER, false);
    assert_eq!(rev.pace, Pace::Rest);
    let mut frames = 0usize;
    while rev.moving() && frames < 240 {
        for dt in substeps(1.0 / 120.0) {
            rev.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
        frames += 1;
    }
    let secs = frames as f32 / 120.0;
    assert!(
        !rev.moving() && secs < 0.50,
        "reversed order took {secs:.3} s"
    );
}

#[test]
fn set_stage_free_reinterpolates_non_converging_lift_to_target() {
    // Positive-slope `RideTo` lift re-interpolates continuously at `h` and hits 0 at `target`.
    let mut g = GrowTrack::settled(28.0);
    g.retarget(2500.0);
    g.ride_up_within(2472.0, 320.0, 560.0);
    g.set_exact_h(620.0);
    let before = g.lift();
    assert!(before > 100.0);
    g.set_stage_free();
    assert_eq!(g.stage, Stage::Free);
    assert!(
        (g.lift() - before).abs() < 1e-3,
        "lift jumped: {before} -> {}",
        g.lift()
    );
    let Lift::Easing { a, b } = g.lift else {
        panic!("expected easing lift, got {:?}", g.lift);
    };
    assert!(
        (a + b * g.target).abs() < 1e-3,
        "expected 0 at target, got {}",
        a + b * g.target
    );

    // Still inside the unlifted `spare` prefix (`lift() == 0`) clears to `Lift::None`.
    let mut spare = GrowTrack::settled(28.0);
    spare.retarget(2500.0);
    spare.ride_up_within(2472.0, 320.0, 560.0);
    spare.set_exact_h(400.0);
    spare.set_stage_free();
    assert_eq!(spare.lift, Lift::None);

    // Tiny remaining distance `|target - h| < 1e-4` clears cleanly without dividing by zero.
    let mut tiny = GrowTrack::settled(28.0);
    tiny.target = 620.0;
    tiny.set_exact_h(620.0 - 5e-5);
    tiny.stage = Stage::RideTo(908.0);
    tiny.lift = Lift::Easing {
        a: -2925.3,
        b: 4.975,
    };
    tiny.set_stage_free();
    assert_eq!((tiny.stage, tiny.lift), (Stage::Free, Lift::None));

    // Already-converging lift, `Lift::Riding`, and `Stage::Free` are left untouched.
    let mut ok = GrowTrack::settled(300.0);
    ok.target = 640.0;
    ok.stage = Stage::StopAt(500.0);
    ok.lift = Lift::Easing { a: 640.0, b: -1.0 };
    ok.set_stage_free();
    assert_eq!(ok.lift, Lift::Easing { a: 640.0, b: -1.0 });

    let mut riding = GrowTrack::settled(300.0);
    riding.stage = Stage::StopAt(500.0);
    riding.lift = Lift::Riding { pinned: 640.0 };
    riding.set_stage_free();
    assert_eq!(riding.lift, Lift::Riding { pinned: 640.0 });

    let mut free = GrowTrack::settled(300.0);
    free.lift = Lift::Easing { a: -100.0, b: 2.0 };
    free.set_stage_free();
    assert_eq!(free.lift, Lift::Easing { a: -100.0, b: 2.0 });

    // Non-finite easing parameters clear to `Lift::None`.
    let mut bad = GrowTrack::settled(300.0);
    bad.target = 640.0;
    bad.stage = Stage::RideTo(500.0);
    bad.lift = Lift::Easing {
        a: f32::NAN,
        b: 1.0,
    };
    bad.set_stage_free();
    assert_eq!(bad.lift, Lift::None);
}

#[test]
fn spare_only_opening_growing_past_aim_releases_stage_without_lift_jump() {
    let mut g = GrowTrack::settled(28.0);
    g.set_kind(false, false, Some(fold_kind(900.0)));
    g.retarget(400.0);
    g.ride_up_within(400.0 - 28.0, 320.0, 560.0);
    assert_eq!(g.stage, Stage::RideTo(400.0));
    assert_eq!(g.stage_lift_start, Some(400.0));

    g.set_exact_h(200.0);
    assert_eq!(g.lift(), 0.0);
    g.set_kind(true, false, None);
    assert_eq!(g.stage, Stage::RideTo(400.0));

    g.retarget(2500.0);
    assert_eq!(g.stage, Stage::Free);
    assert_eq!(g.stage_lift_start, None);
    assert!(g.lift() <= 1e-4, "lift must not jump on zero-length ramp: {}", g.lift());
    assert!(g.paced());
    assert_eq!(g.target, 2500.0);
}

#[test]
fn prepare_close_and_brake_rewrap_collapse_tall_rows_on_bounded_spring() {
    // Unmounted streaming, plain (carrying tail), and `whole` rows all collapse on a bounded,
    // critically damped spring with zero reversals and zero overshoot, cutting off-screen height.
    for dh in [100.0_f32, 600.0, 3_000.0, 15_000.0, 50_000.0] {
        for kind in 0..4 {
            let mut g = GrowTrack::settled(dh);
            match kind {
                0 => {
                    g.set_kind(true, false, None);
                    g.v = 240.0;
                    g.rate = 240.0;
                    g.a = 600.0;
                }
                1 => g.set_kind(false, false, None),
                2 => g.set_kind(false, true, None),
                _ => g.set_kind(false, false, Some(fold_kind(f32::INFINITY))),
            }
            let above = (dh - 760.0).max(0.0);
            let cut = g.prepare_close(GROWTH, false, above);
            assert!((cut - above).abs() <= 1e-3, "dh={dh} kind={kind}: cut={cut} vs {above}");
            assert!(!g.streaming && !g.paced() && !g.whole);
            assert!(g.h <= 760.0 + 1e-3, "dh={dh} kind={kind}: h={}", g.h);
            if above > 0.0 {
                assert!((g.lift() - above).abs() <= 1e-2, "dh={dh} kind={kind}: lift={}", g.lift());
            }
            let mut prev = g.h;
            let mut frames = 0usize;
            while g.moving() && frames < 180 {
                for dt in substeps(1.0 / 120.0) {
                    g.step_by(dt, GROWTH, &edge::FEATHER, true, false);
                }
                assert!(g.h <= prev + 1e-4 && g.h >= 0.0, "dh={dh} kind={kind}: {prev} -> {}", g.h);
                prev = g.h;
                frames += 1;
            }
            let secs = frames as f32 / 120.0;
            let max_secs = if kind == 3 { 0.55 } else { 0.85 };
            assert!(!g.moving() && secs < max_secs, "dh={dh} kind={kind}: took {secs:.3}s (h={})", g.h);
            assert_eq!(g.h, 0.0);
        }
    }

    // Held fade preserves `Lift::Riding` across resting substeps until `retarget(0.0)` fires.
    let mut held = GrowTrack::settled(15_000.0);
    held.set_kind(true, false, None);
    let cut = held.prepare_close(GROWTH, true, 14_240.0);
    assert!((cut - 14_240.0).abs() <= 1e-3);
    for _ in 0..18 {
        for dt in substeps(1.0 / 120.0) {
            held.step_by(dt, GROWTH, &edge::FEATHER, true, false);
        }
    }
    assert!((held.h - 760.0).abs() <= 1e-3);
    assert!((held.lift() - 14_240.0).abs() <= 1e-2);

    // Large in-place streaming shrink (`brake_rewrap`) uses the spring, not a 690 pt/s cap.
    let mut rewrap = GrowTrack::settled(15_000.0);
    rewrap.set_kind(true, false, None);
    rewrap.retarget(5_000.0);
    let mut prev = rewrap.h;
    let mut frames = 0usize;
    while rewrap.moving() && frames < 180 {
        for dt in substeps(1.0 / 120.0) {
            rewrap.step_by(dt, GROWTH, &edge::FEATHER, false, false);
        }
        assert!(rewrap.h <= prev + 1e-4 && rewrap.h >= 5_000.0 - 1e-4);
        prev = rewrap.h;
        frames += 1;
    }
    assert!(!rewrap.moving() && (frames as f32 / 120.0) < 1.0, "rewrap took {frames} frames");

    // Small-step streaming growth stays smooth and monotonic (unchanged pacer).
    let mut stream = GrowTrack::settled(0.0);
    stream.set_kind(true, false, None);
    let mut prev = 0.0_f32;
    for f in 0..60 {
        if f % 6 == 0 {
            stream.retarget(stream.target + 20.0);
        }
        for dt in substeps(1.0 / 60.0) {
            stream.step_by(dt, GROWTH, &edge::FEATHER, true, false);
        }
        assert!(stream.h >= prev - 1e-4 && stream.h <= stream.target + 1e-4);
        prev = stream.h;
    }
    assert!(stream.h > 80.0);
}
