use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use crate::FrameOutcome;
use crate::frame::encoded::FrameReports;
use crate::frame::stage::FramePacingCode;

use super::{
    ChoreographerTarget, MAX_CHOREOGRAPHER_LAG_NANOS, MAX_CHOREOGRAPHER_LEAD_NANOS,
    MAX_EXPECTED_PRESENT_LEAD_NANOS, choreographer_target_from_mono_ns,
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
    assert_eq!(expected_only.pacing_code(), FramePacingCode::Unknown);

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
}
