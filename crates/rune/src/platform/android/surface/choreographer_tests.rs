use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use crate::FrameOutcome;
use crate::frame::encoded::FrameReports;
use crate::frame::stage::FramePacingCode;

#[cfg(not(target_arch = "wasm32"))]
use super::choreographer_wake_after_secs;
use super::{
    ChoreographerTarget, MAX_CHOREOGRAPHER_LAG_NANOS, MAX_CHOREOGRAPHER_LEAD_NANOS,
    MAX_EXPECTED_PRESENT_LEAD_NANOS, choreographer_target_from_mono_ns,
    wake_delay_for_choreographer,
};

#[test]
fn zero_delta_timestamps_are_accepted() {
    let now = crate::time::now() + Duration::from_secs(1);
    let now_ns = 10_000_000_000u64;
    let target = choreographer_target_from_mono_ns(now, now_ns, now_ns as i64, now_ns as i64);
    assert_eq!(
        target,
        ChoreographerTarget {
            frame_start: Some(now),
            expected_present: Some(now),
        }
    );
}

#[test]
fn frame_start_respects_lag_and_lead_bounds() {
    let now = crate::time::now() + Duration::from_secs(1);
    let now_ns = 10_000_000_000u64;
    let base = i128::from(now_ns);

    assert_eq!(
        choreographer_target_from_mono_ns(now, now_ns, 0, 0).frame_start,
        None
    );
    assert_eq!(
        choreographer_target_from_mono_ns(now, now_ns, -1, 0).frame_start,
        None
    );
    assert_eq!(
        choreographer_target_from_mono_ns(now, now_ns, (base - 1_500_000) as i64, 0).frame_start,
        Some(now - Duration::from_nanos(1_500_000)),
    );
    assert_eq!(
        choreographer_target_from_mono_ns(
            now,
            now_ns,
            (base - MAX_CHOREOGRAPHER_LAG_NANOS) as i64,
            0
        )
        .frame_start,
        Some(now - Duration::from_nanos(MAX_CHOREOGRAPHER_LAG_NANOS as u64)),
    );
    assert_eq!(
        choreographer_target_from_mono_ns(
            now,
            now_ns,
            (base - MAX_CHOREOGRAPHER_LAG_NANOS - 1) as i64,
            0,
        )
        .frame_start,
        None,
    );
    assert_eq!(
        choreographer_target_from_mono_ns(now, now_ns, (base + 2_000_000) as i64, 0).frame_start,
        Some(now + Duration::from_nanos(2_000_000)),
    );
    assert_eq!(
        choreographer_target_from_mono_ns(
            now,
            now_ns,
            (base + MAX_CHOREOGRAPHER_LEAD_NANOS) as i64,
            0,
        )
        .frame_start,
        Some(now + Duration::from_nanos(MAX_CHOREOGRAPHER_LEAD_NANOS as u64)),
    );
    assert_eq!(
        choreographer_target_from_mono_ns(
            now,
            now_ns,
            (base + MAX_CHOREOGRAPHER_LEAD_NANOS + 1) as i64,
            0,
        )
        .frame_start,
        None,
    );
}

#[test]
fn expected_present_accepts_future_lead_up_to_250ms_and_keeps_frame_start_distinct() {
    let now = crate::time::now() + Duration::from_secs(1);
    let now_ns = 20_000_000_000u64;
    let base = i128::from(now_ns);

    // 120 Hz pipeline: frame started 1 ms ago, expected presentation 23 ms from now (24 ms total).
    let pipeline = choreographer_target_from_mono_ns(
        now,
        now_ns,
        (base - 1_000_000) as i64,
        (base + 23_000_000) as i64,
    );
    assert_eq!(pipeline.frame_start, Some(now - Duration::from_millis(1)));
    assert_eq!(
        pipeline.expected_present,
        Some(now + Duration::from_millis(23))
    );

    // Upper lead bound: 250 ms accepted (beyond 50 ms frame_start lead), 250 ms + 1 ns rejected.
    assert_eq!(
        choreographer_target_from_mono_ns(
            now,
            now_ns,
            now_ns as i64,
            (base + MAX_EXPECTED_PRESENT_LEAD_NANOS) as i64,
        )
        .expected_present,
        Some(now + Duration::from_nanos(MAX_EXPECTED_PRESENT_LEAD_NANOS as u64)),
    );
    assert_eq!(
        choreographer_target_from_mono_ns(
            now,
            now_ns,
            now_ns as i64,
            (base + MAX_EXPECTED_PRESENT_LEAD_NANOS + 1) as i64,
        )
        .expected_present,
        None,
    );

    // Lower lag bound: -100 ms accepted when frame_start is absent or earlier, -100 ms - 1 rejected.
    assert_eq!(
        choreographer_target_from_mono_ns(
            now,
            now_ns,
            (base - MAX_CHOREOGRAPHER_LAG_NANOS) as i64,
            (base - MAX_CHOREOGRAPHER_LAG_NANOS) as i64,
        )
        .expected_present,
        Some(now - Duration::from_nanos(MAX_CHOREOGRAPHER_LAG_NANOS as u64)),
    );
    assert_eq!(
        choreographer_target_from_mono_ns(
            now,
            now_ns,
            0,
            (base - MAX_CHOREOGRAPHER_LAG_NANOS - 1) as i64,
        )
        .expected_present,
        None,
    );
}

#[test]
fn expected_present_earlier_than_frame_start_is_rejected() {
    let now = crate::time::now() + Duration::from_secs(1);
    let now_ns = 30_000_000_000u64;
    let frame_ns = (now_ns - 2_000_000) as i64;

    let earlier = choreographer_target_from_mono_ns(now, now_ns, frame_ns, frame_ns - 1);
    assert_eq!(earlier.frame_start, Some(now - Duration::from_millis(2)));
    assert_eq!(earlier.expected_present, None);

    let equal = choreographer_target_from_mono_ns(now, now_ns, frame_ns, frame_ns);
    assert_eq!(equal.frame_start, Some(now - Duration::from_millis(2)));
    assert_eq!(equal.expected_present, Some(now - Duration::from_millis(2)));
}

#[test]
fn api_26_to_32_zero_expected_present_and_missing_frame_time() {
    let now = crate::time::now() + Duration::from_secs(1);
    let now_ns = 40_000_000_000u64;

    // API 26–32 passes expected_present_ns == 0: keep frame_start, report expected_present as None.
    let legacy = choreographer_target_from_mono_ns(now, now_ns, (now_ns - 500_000) as i64, 0);
    assert_eq!(legacy.frame_start, Some(now - Duration::from_micros(500)));
    assert_eq!(legacy.expected_present, None);

    // Non-positive frame_time_ns does not block an otherwise valid expected_present_ns.
    for missing in [0i64, -10] {
        let only_expected =
            choreographer_target_from_mono_ns(now, now_ns, missing, (now_ns + 16_000_000) as i64);
        assert_eq!(only_expected.frame_start, None);
        assert_eq!(
            only_expected.expected_present,
            Some(now + Duration::from_millis(16))
        );
        // Must match rune-perf-monitor backfill's presents_at.is_some() => Tick export rule.
        assert_eq!(only_expected.pacing_code(), FramePacingCode::Tick);
    }
    assert_eq!(ChoreographerTarget::default().pacing_code(), FramePacingCode::Unknown);
}

#[test]
fn extreme_i64_and_u64_timestamps_are_safe() {
    let now = crate::time::now() + Duration::from_secs(1);
    for (now_ns, frame_ns, expected_ns) in [
        (0u64, i64::MIN, i64::MIN),
        (0u64, i64::MAX, i64::MAX),
        (10_000_000_000u64, i64::MIN, i64::MAX),
        (10_000_000_000u64, i64::MAX, i64::MIN),
        (u64::MAX, i64::MAX, i64::MAX),
        (u64::MAX, i64::MIN, 0),
        (u64::MAX, 1, 2),
        (
            i64::MAX as u64,
            i64::MIN,
            i64::MAX - MAX_CHOREOGRAPHER_LAG_NANOS as i64 - 1,
        ),
    ] {
        let target = choreographer_target_from_mono_ns(now, now_ns, frame_ns, expected_ns);
        assert_eq!(target, ChoreographerTarget::default());
    }

    // Exact match at i64::MAX succeeds without overflow.
    let at_max = choreographer_target_from_mono_ns(now, i64::MAX as u64, i64::MAX, i64::MAX);
    assert_eq!(at_max.frame_start, Some(now));
    assert_eq!(at_max.expected_present, Some(now));
}

#[test]
fn pacing_code_preserves_tick_when_expected_present_is_none() {
    let now = crate::time::now() + Duration::from_secs(1);
    let legacy = ChoreographerTarget {
        frame_start: Some(now - Duration::from_millis(1)),
        expected_present: None,
    };
    let modern = ChoreographerTarget {
        frame_start: Some(now - Duration::from_millis(1)),
        expected_present: Some(now + Duration::from_millis(16)),
    };
    let unpaced = ChoreographerTarget::default();
    let expected_only = ChoreographerTarget {
        frame_start: None,
        expected_present: Some(now + Duration::from_millis(16)),
    };

    assert_eq!(legacy.pacing_code(), FramePacingCode::Tick);
    assert_eq!(modern.pacing_code(), FramePacingCode::Tick);
    assert_eq!(unpaced.pacing_code(), FramePacingCode::Unknown);
    assert_eq!(expected_only.pacing_code(), FramePacingCode::Tick);

    let seen = Rc::new(RefCell::new(
        Vec::<(FrameOutcome, bool, FramePacingCode)>::new(),
    ));
    let sink = Rc::clone(&seen);
    let mut reports = FrameReports::new(
        Some(Box::new(move |f| {
            sink.borrow_mut()
                .push((f.outcome(), f.presents_at().is_some(), f.pacing_code()));
        })),
        None,
    );

    // API 26–32 drawn frame: presents_at is None, pacing_code stays Tick.
    let saved = reports.begin_attempt(None);
    reports.set_pacing_code(legacy.pacing_code());
    let _seq =
        reports.drawn_with_present(Some(now), None, legacy.expected_present, now, 0.25, false);
    reports.end_attempt(saved);

    // Subsequent unpaced frame: pacing_code resets to Unknown (even if a stale value was set).
    let saved = reports.begin_attempt(None);
    reports.set_pacing_code(FramePacingCode::Tick);
    reports.set_pacing_code(unpaced.pacing_code());
    let _seq =
        reports.drawn_with_present(Some(now), None, unpaced.expected_present, now, 0.1, false);
    reports.end_attempt(saved);

    #[cfg(not(target_arch = "wasm32"))]
    {
        let saved = reports.begin_attempt(None);
        reports.set_pacing_code(legacy.pacing_code());
        reports.unchanged(legacy.expected_present);
        reports.end_attempt(saved);

        assert_eq!(
            *seen.borrow(),
            vec![
                (FrameOutcome::Drawn, false, FramePacingCode::Tick),
                (FrameOutcome::Drawn, false, FramePacingCode::Unknown),
                (FrameOutcome::Unchanged, false, FramePacingCode::Tick),
            ]
        );
    }
    #[cfg(target_arch = "wasm32")]
    assert_eq!(
        *seen.borrow(),
        vec![
            (FrameOutcome::Drawn, false, FramePacingCode::Tick),
            (FrameOutcome::Drawn, false, FramePacingCode::Unknown),
        ]
    );
}

#[test]
fn android_choreographer_wiring_and_jni_signature() {
    let kt = include_str!("../../../../android/src/main/java/dev/rune/RuneView.kt");
    let jni = include_str!("../host/jni.rs");
    let draw = include_str!("draw.rs");
    let cpu = include_str!("cpu/native.rs");

    assert!(kt.contains("private object Api33Choreographer"));
    assert!(kt.contains("Build.VERSION_CODES.TIRAMISU"));
    assert!(kt.contains("postVsyncCallback"));
    assert!(kt.contains("removeVsyncCallback"));
    assert!(kt.contains("postedVsyncCallback"));
    assert!(kt.contains(
        "private external fun nativeFrame(frameTimeNanos: Long, expectedPresentNanos: Long)"
    ));

    assert!(jni.contains(r#"jni_method(c"nativeFrame", c"(JJ)V""#));
    assert!(jni.contains("choreographer_target_from_mono_ns("));
    assert!(jni.contains("crate::frame::host_clock::now_ns()"));

    assert!(draw.contains("self.target.frame_start.unwrap_or(started)"));
    assert!(draw.contains("presents_at: self.target.expected_present"));
    assert!(draw.contains("self.frame_reports.unchanged(self.target.expected_present)"));
    assert!(draw.contains("frame_reports.set_pacing_code(target.pacing_code())"));

    assert!(cpu.contains("target.frame_start.unwrap_or(started)"));
    assert!(cpu.contains("target.expected_present"));
    assert!(cpu.contains("frame_reports.set_pacing_code(target.pacing_code())"));

    assert!(draw.contains("choreographer_wake_after_secs("));
    assert!(!draw.contains("embed_frame::wake_after_secs("));
    assert!(cpu.contains("choreographer_wake_after_secs("));
    assert!(!cpu.contains("embed_frame::wake_after_secs("));
}

fn simulate_choreographer_cadence(
    refresh_hz: f64,
    target_fps: f64,
    use_frame_start: bool,
    ticks: usize,
    expected_refreshes: u64,
    expect_immediate: bool,
) {
    let period = 1.0 / refresh_hz;
    let step = 1.0 / target_fps;
    // Matches `RuntimeCore::loop_wake_due` in `rune-runtime-paint`.
    let due_slack = (step * 0.25).min(0.005);
    let cb_jitters = [0.3, 1.5, 0.7, 1.2, 0.4, 1.4, 0.9, 0.5, 1.1, 0.6].map(|ms| ms / 1000.0);
    let looper_jitters =
        [0.4, 1.3, 0.3, 1.5, 0.8, 0.5, 1.4, 0.6, 1.2, 0.9].map(|ms| ms / 1000.0);
    let work_times = [0.8, 1.1, 0.9, 1.2, 0.7, 1.0, 1.3].map(|ms| ms / 1000.0);

    let mut vsync = 0u64;
    for tick in 0..ticks {
        let v0 = vsync as f64 * period;
        let cb_time = v0 + cb_jitters[tick % cb_jitters.len()];
        let due = cb_time + step;
        let finish = cb_time + work_times[tick % work_times.len()];
        let frame_start = use_frame_start.then_some(v0);
        let delay = wake_delay_for_choreographer(
            cb_time,
            finish,
            Some(due),
            None,
            frame_start,
            Some(refresh_hz),
            finish,
        )
        .expect("motion wake delay present");

        let next_vsync = if delay <= 0.0 {
            assert!(
                expect_immediate,
                "{refresh_hz} Hz @ {target_fps} fps tick {tick}: unexpected immediate wake"
            );
            vsync + 1
        } else {
            assert!(
                !expect_immediate,
                "{refresh_hz} Hz @ {target_fps} fps tick {tick}: expected immediate wake, got {delay}"
            );
            // Matches `emit.rs::apply_view_schedule` `.ceil()` and `Handler.postDelayed`
            // `SystemClock.uptimeMillis()` millisecond truncation plus Looper jitter.
            let delay_ms = (delay * 1000.0).ceil().clamp(1.0, i64::MAX as f64);
            let timer_fire = ((finish * 1000.0).floor() + delay_ms) / 1000.0
                + looper_jitters[tick % looper_jitters.len()];
            ((timer_fire / period).floor() as u64 + 1).max(vsync + 1)
        };

        assert_eq!(
            next_vsync - vsync,
            expected_refreshes,
            "{refresh_hz} Hz @ {target_fps} fps (frame_start={use_frame_start}) tick {tick}: delay={delay:.6}s"
        );
        let next_cb = next_vsync as f64 * period + cb_jitters[(tick + 1) % cb_jitters.len()];
        assert!(
            next_cb + due_slack >= due,
            "{refresh_hz} Hz @ {target_fps} fps tick {tick}: next callback arrived too early ({:.4} ms > slack {:.4} ms)",
            (due - next_cb) * 1000.0,
            due_slack * 1000.0,
        );
        vsync = next_vsync;
    }
}

#[test]
fn choreographer_wake_delay_hits_target_refresh_cadence_with_rounding_and_jitter() {
    let cases = [
        (59.94, 30.0, true, 2, false),
        (60.00, 30.0, true, 2, false),
        (60.02, 30.0, true, 2, false),
        (59.94, 30.0, false, 2, false),
        (60.00, 30.0, false, 2, false),
        (59.94, 15.0, true, 4, false),
        (90.00, 30.0, true, 3, false),
        (90.00, 45.0, true, 2, false),
        (90.00, 90.0, true, 1, true),
        (59.94, 60.0, true, 1, true),
        (60.00, 60.0, true, 1, true),
        (119.88, 60.0, true, 2, false),
        (120.00, 60.0, true, 2, false),
        (119.88, 120.0, true, 1, true),
        (120.00, 120.0, true, 1, true),
        (120.00, 30.0, true, 4, false),
    ];
    for (hz, fps, use_frame_start, expected_refreshes, expect_immediate) in cases {
        simulate_choreographer_cadence(hz, fps, use_frame_start, 200, expected_refreshes, expect_immediate);
    }
}

#[test]
fn wake_delay_sanitizes_invalid_refresh_hz_to_60() {
    let clock = 1.0005;
    let elapsed = 1.0015;
    let due = clock + 1.0 / 30.0;
    let v0 = 1.0;
    let baseline =
        wake_delay_for_choreographer(clock, elapsed, Some(due), None, Some(v0), Some(60.0), elapsed)
            .expect("60 Hz baseline");
    for bad in [
        None,
        Some(0.0),
        Some(-60.0),
        Some(f64::NAN),
        Some(f64::INFINITY),
        Some(f64::NEG_INFINITY),
        Some(23.9),
        Some(360.1),
        Some(1000.0),
    ] {
        assert_eq!(
            wake_delay_for_choreographer(clock, elapsed, Some(due), None, Some(v0), bad, elapsed),
            Some(baseline),
            "refresh_hz={bad:?} must fall back to 60 Hz"
        );
    }
}

#[test]
fn wake_delay_keeps_poll_unshifted_and_picks_minimum() {
    let clock = 10.0005;
    let elapsed = 10.0015;
    let v0 = 10.0;
    let hz = Some(60.0);
    let period = 1.0 / 60.0;

    assert_eq!(
        wake_delay_for_choreographer(clock, elapsed, None, None, Some(v0), hz, elapsed),
        None
    );

    // Poll-only stays strictly unshifted (never wakes before poll_due).
    let poll_due = 10.025;
    let poll_only = wake_delay_for_choreographer(
        clock,
        elapsed,
        None,
        Some(poll_due),
        Some(v0),
        hz,
        elapsed,
    )
    .expect("poll wake");
    assert!((poll_only - (poll_due - elapsed)).abs() < 1e-12);
    assert!(elapsed + poll_only >= poll_due);

    // Even a single-refresh poll wake is never collapsed to 0.0.
    let near_poll = clock + 0.010;
    assert_eq!(
        wake_delay_for_choreographer(clock, elapsed, None, Some(near_poll), Some(v0), hz, elapsed),
        Some(near_poll - elapsed)
    );

    // Overdue poll clamps to 0.0.
    assert_eq!(
        wake_delay_for_choreographer(clock, elapsed, None, Some(9.5), Some(v0), hz, elapsed),
        Some(0.0)
    );

    // Earlier poll wins over led motion wake; earlier led motion wins over later poll.
    let motion_due = clock + 1.0 / 30.0;
    let expected_motion = (v0 + (1.0 / 30.0 - 0.5 * period)) - elapsed;
    assert_eq!(
        wake_delay_for_choreographer(
            clock,
            elapsed,
            Some(motion_due),
            Some(10.020),
            Some(v0),
            hz,
            elapsed,
        ),
        Some(10.020 - elapsed)
    );
    assert_eq!(
        wake_delay_for_choreographer(
            clock,
            elapsed,
            Some(motion_due),
            Some(10.030),
            Some(v0),
            hz,
            elapsed,
        ),
        Some(expected_motion)
    );

    // Missing or non-finite frame_start falls back to (due - elapsed) - 0.5 * period.
    let fallback = (motion_due - elapsed) - 0.5 * period;
    for fs in [None, Some(f64::NAN), Some(f64::INFINITY)] {
        let got = wake_delay_for_choreographer(
            clock,
            elapsed,
            Some(motion_due),
            None,
            fs,
            hz,
            elapsed,
        )
        .expect("fallback motion wake");
        assert!((got - fallback).abs() < 1e-12, "frame_start={fs:?}: got {got}");
    }
    assert_eq!(
        wake_delay_for_choreographer(clock, elapsed, Some(motion_due), None, Some(v0), hz, f64::NAN),
        Some(fallback.max(0.0))
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn choreographer_wake_after_secs_matches_runtime_core_clock_conventions() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        crate::el().size(20.0, 20.0)
    }
    let mut rt = crate::Runtime::new((), view, (20.0, 20.0), crate::Env::default());
    let now = crate::time::now() + Duration::from_secs(1);

    // Idle runtime returns None.
    assert_eq!(choreographer_wake_after_secs(rt.core(), Some(now), Some(59.94), now), None);

    // Headless runtime (wall_start == None) returns None even with wakes armed.
    rt.core_mut().clock = 1.0;
    rt.core_mut().motion.arm_loop_wake(1.0 + 1.0 / 30.0, 1.0 + 1.0 / 30.0);
    assert_eq!(choreographer_wake_after_secs(rt.core(), Some(now), Some(59.94), now), None);

    // With wall_start set, 30 fps motion wake leads by half a refresh anchored to frame_start,
    // even when frame_start is behind or slightly ahead of now.
    let wall_start = crate::time::now() - Duration::from_secs(1);
    rt.core_mut().wall_start = Some(wall_start);
    let hz = 59.94;
    let period = 1.0 / hz;
    let v0_behind = now - Duration::from_micros(1500);
    let led = choreographer_wake_after_secs(rt.core(), Some(v0_behind), Some(hz), now)
        .expect("30 fps motion wake");
    let expected = (1.0 / 30.0 - 0.5 * period) - 0.0015;
    assert!((led - expected).abs() < 1e-6, "got {led}, expected {expected}");

    let v0_ahead = now + Duration::from_millis(2);
    let led_ahead = choreographer_wake_after_secs(rt.core(), Some(v0_ahead), Some(hz), now)
        .expect("ahead frame_start motion wake");
    let expected_ahead = (1.0 / 30.0 - 0.5 * period) + 0.002;
    assert!((led_ahead - expected_ahead).abs() < 1e-6, "got {led_ahead}, expected {expected_ahead}");

    // Single-refresh 60 fps motion wake returns 0.0.
    rt.core_mut().motion.clear_loop_wake();
    rt.core_mut().motion.arm_loop_wake(1.0 + 1.0 / 60.0, 1.0 + 1.0 / 60.0);
    assert_eq!(
        choreographer_wake_after_secs(rt.core(), Some(v0_behind), Some(hz), now),
        Some(0.0)
    );

    // Poll-only wake matches embed_frame::wake_after_secs (unshifted).
    rt.core_mut().motion.clear_loop_wake();
    rt.core_mut().schedule_wakes([Duration::from_millis(500)]);
    let got = choreographer_wake_after_secs(rt.core(), Some(v0_behind), Some(hz), now)
        .expect("poll wake");
    let base = crate::platform::embed_frame::wake_after_secs(rt.core()).expect("embed poll wake");
    assert!((got - base).abs() < 0.01, "got {got}, embed baseline {base}");
}
