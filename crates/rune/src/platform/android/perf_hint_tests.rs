use std::time::Duration;

use super::perf_hint::{
    DEFAULT_TARGET_NANOS, IDLE_WAKE_THRESHOLD, MAX_REPORTED_NANOS, MAX_TARGET_NANOS,
    MIN_RESET_INTERVAL, MIN_TARGET_NANOS, PerfHintAction, PerfHintTracker,
    frame_work_duration_nanos, target_duration_nanos_from_hz,
};

#[test]
fn target_duration_conversion_clamps_and_rejects_invalid_rates() {
    assert_eq!(target_duration_nanos_from_hz(120.0), Some(8_333_333));
    assert_eq!(target_duration_nanos_from_hz(60.0), Some(16_666_667));
    assert_eq!(target_duration_nanos_from_hz(90.0), Some(11_111_111));
    assert_eq!(target_duration_nanos_from_hz(240.0), Some(MIN_TARGET_NANOS));
    assert_eq!(target_duration_nanos_from_hz(360.0), Some(MIN_TARGET_NANOS));
    assert_eq!(target_duration_nanos_from_hz(24.0), Some(MAX_TARGET_NANOS));
    for bad in [0.0, -60.0, 10.0, 500.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(target_duration_nanos_from_hz(bad), None, "bad hz {bad:?}");
    }
}

#[test]
fn frame_work_duration_combines_ui_and_present_without_double_counting_wait_present() {
    // No wait_present: UI (3 ms) + PresentWorker submit (2 ms) = 5 ms.
    assert_eq!(frame_work_duration_nanos(3_000_000, 0, 2_000_000), 5_000_000);
    // Partial wait_present (2 ms) overlapping prior submit (2 ms): UI CPU (2 ms) + submit (2 ms) = 4 ms == wall.
    assert_eq!(frame_work_duration_nanos(4_000_000, 2_000_000, 2_000_000), 4_000_000);
    // GPU/acquire backpressure dominates wall time (14 ms wall, 10 ms wait_present, 1 ms submit): reports 14 ms.
    assert_eq!(frame_work_duration_nanos(14_000_000, 10_000_000, 1_000_000), 14_000_000);
    // Zero clamps to 1 ns (ADPF requires positive durations); huge stalls clamp to MAX_REPORTED_NANOS.
    assert_eq!(frame_work_duration_nanos(0, 0, 0), 1);
    assert_eq!(frame_work_duration_nanos(5_000_000_000, 0, 0), MAX_REPORTED_NANOS);
}

#[test]
fn gesture_wake_after_idle_opens_session_resets_workload_and_deduplicates_with_first_frame() {
    let t0 = crate::time::now();
    let mut tracker = PerfHintTracker::new();
    assert_eq!(tracker.target_nanos(), DEFAULT_TARGET_NANOS);
    assert!(tracker.set_target_hz(120.0).is_empty(), "same target emits no UpdateTarget");
    assert!(tracker.set_target_hz(90.0).is_empty(), "inactive session records target lazily");
    assert_eq!(tracker.target_nanos(), 11_111_111);
    assert!(tracker.set_target_hz(120.0).is_empty());

    // First touch-down wakes from cold state: opens session with UI TID and requests CPU+GPU reset.
    let wake_fx: Vec<_> = tracker.on_gesture_wake(t0, 101, None).into_iter().collect();
    assert_eq!(
        wake_fx,
        vec![
            PerfHintAction::OpenSession { tids: [101, 0], count: 1, target_nanos: 8_333_333 },
            PerfHintAction::NotifyWorkloadReset { cpu: true, gpu: true },
        ],
    );
    assert!(tracker.is_active());

    // Choreographer frame arrives 4 ms later: must NOT emit a duplicate workload reset.
    let start_fx: Vec<_> = tracker
        .on_frame_start(t0 + Duration::from_millis(4), 101, None)
        .into_iter()
        .collect();
    assert!(start_fx.is_empty());

    // Frame completes after PresentWorker spawns (TID 202): updates threads and reports duration.
    let done_fx: Vec<_> = tracker
        .on_frame_complete(t0 + Duration::from_millis(7), true, 101, Some(202), 3_000_000, 0, 1_500_000)
        .into_iter()
        .collect();
    assert_eq!(
        done_fx,
        vec![
            PerfHintAction::SetThreads { tids: [101, 202], count: 2 },
            PerfHintAction::ReportWorkDuration(4_500_000),
        ],
    );

    // Continuous 120 Hz frames emit only ReportWorkDuration (no extra resets or SetThreads).
    let t_next = t0 + Duration::from_millis(16);
    assert!(tracker.on_frame_start(t_next, 101, Some(202)).is_empty());
    let next_fx: Vec<_> = tracker
        .on_frame_complete(t_next + Duration::from_millis(3), true, 101, Some(202), 2_500_000, 0, 1_000_000)
        .into_iter()
        .collect();
    assert_eq!(next_fx, vec![PerfHintAction::ReportWorkDuration(3_500_000)]);

    // After ~3 s idle (exceeding IDLE_WAKE_THRESHOLD), next gesture fires NotifyWorkloadReset again.
    let t_after_idle = t_next + Duration::from_secs(3);
    assert!(t_after_idle.saturating_duration_since(t_next) >= IDLE_WAKE_THRESHOLD);
    let idle_wake_fx: Vec<_> = tracker.on_gesture_wake(t_after_idle, 101, Some(202)).into_iter().collect();
    assert_eq!(idle_wake_fx, vec![PerfHintAction::NotifyWorkloadReset { cpu: true, gpu: true }]);

    // Another touch immediately within MIN_RESET_INTERVAL is rate-limited.
    let rapid_fx: Vec<_> = tracker
        .on_gesture_wake(t_after_idle + MIN_RESET_INTERVAL / 2, 101, Some(202))
        .into_iter()
        .collect();
    assert!(rapid_fx.is_empty());

    // Changing display refresh rate while active updates the live session target.
    let hz_fx: Vec<_> = tracker.set_target_hz(60.0).into_iter().collect();
    assert_eq!(hz_fx, vec![PerfHintAction::UpdateTarget(16_666_667)]);

    // Undrawn frame reports nothing.
    assert!(tracker.on_frame_complete(t_after_idle, false, 101, Some(202), 1_000_000, 0, 0).is_empty());

    // Suspend closes the session once and clears active state cleanly.
    let suspend_fx: Vec<_> = tracker.on_suspend().into_iter().collect();
    assert_eq!(suspend_fx, vec![PerfHintAction::CloseSession]);
    assert!(!tracker.is_active());
    assert!(tracker.on_suspend().is_empty());

    // Failure to open (`mark_closed`) leaves session closed so the next wake retries cleanly.
    let reopen_fx: Vec<_> = tracker.on_gesture_wake(t_after_idle + Duration::from_secs(1), 101, Some(101)).into_iter().collect();
    assert_eq!(
        reopen_fx,
        vec![
            PerfHintAction::OpenSession { tids: [101, 0], count: 1, target_nanos: 16_666_667 },
            PerfHintAction::NotifyWorkloadReset { cpu: true, gpu: true },
        ],
    );
    tracker.mark_closed();
    assert!(!tracker.is_active());
}

#[test]
fn unavailable_session_never_retries_open_on_subsequent_frames_or_touches() {
    let t0 = crate::time::now();
    let mut tracker = PerfHintTracker::new();

    // First wake emits OpenSession; platform reports createSession/manager failure via mark_unavailable().
    let initial: Vec<_> = tracker.on_gesture_wake(t0, 101, None).into_iter().collect();
    assert!(initial.iter().any(|a| matches!(a, PerfHintAction::OpenSession { .. })));
    tracker.mark_unavailable();
    assert!(!tracker.is_active());

    // Subsequent frame start, frame complete, touch wake, and post-suspend wake emit zero OpenSession actions.
    assert!(tracker.on_frame_start(t0 + Duration::from_millis(8), 101, Some(202)).is_empty());
    assert!(
        tracker
            .on_frame_complete(t0 + Duration::from_millis(12), true, 101, Some(202), 3_000_000, 0, 1_000_000)
            .is_empty()
    );
    assert!(tracker.on_gesture_wake(t0 + Duration::from_secs(2), 101, Some(202)).is_empty());
    assert!(tracker.on_suspend().is_empty());
    assert!(tracker.on_frame_start(t0 + Duration::from_secs(3), 101, Some(202)).is_empty());
    assert!(!tracker.is_active());
}