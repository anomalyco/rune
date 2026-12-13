use std::sync::Arc;
use std::time::Duration;

use super::perf_hint::{
    DEFAULT_TARGET_NANOS, GPU_TIMING_RING_CAP, GpuTimingRing, IDLE_WAKE_THRESHOLD,
    MAX_REPORTED_NANOS, MAX_TARGET_NANOS, MIN_RESET_INTERVAL, MIN_TARGET_NANOS, PerfHintAction,
    PerfHintTracker, SessionCreateApi, WorkDurationApi, WorkDurationSample, WorkloadHintApi,
    frame_work_duration_nanos, frame_work_duration_sample, select_create_api, select_increase_api,
    select_report_api, select_spike_api, target_duration_nanos_from_hz,
};
use super::stack::PageStack;
use crate::{App, AppSpec, ScrollSpec, TouchPhase, WindowSpec, col, el};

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
fn frame_work_duration_sample_folds_optional_gpu_duration_and_bounds() {
    // Without GPU timing (None or Some(0)), gpu_ns is 0 and total/cpu match legacy folding.
    assert_eq!(
        frame_work_duration_sample(100, 3_000_000, 0, 1_500_000, None),
        WorkDurationSample { work_period_start_ns: 100, total_ns: 4_500_000, cpu_ns: 4_500_000, gpu_ns: 0 },
    );
    assert_eq!(
        frame_work_duration_sample(0, 3_000_000, 0, 1_500_000, Some(0)),
        WorkDurationSample { work_period_start_ns: 1, total_ns: 4_500_000, cpu_ns: 4_500_000, gpu_ns: 0 },
    );
    // With measured GPU time (4 ms) alongside UI CPU (3 ms) + submit (1 ms): total = 8 ms, cpu = 4 ms, gpu = 4 ms.
    assert_eq!(
        frame_work_duration_sample(500, 3_000_000, 0, 1_000_000, Some(4_000_000)),
        WorkDurationSample { work_period_start_ns: 500, total_ns: 8_000_000, cpu_ns: 4_000_000, gpu_ns: 4_000_000 },
    );
    // Backpressured wall time (14 ms, 10 ms wait_present, 1 ms submit) + 2 ms GPU: cpu = 5 ms, gpu = 2 ms, total = 14 ms.
    assert_eq!(
        frame_work_duration_sample(900, 14_000_000, 10_000_000, 1_000_000, Some(2_000_000)),
        WorkDurationSample { work_period_start_ns: 900, total_ns: 14_000_000, cpu_ns: 5_000_000, gpu_ns: 2_000_000 },
    );
    // Extreme GPU timing clamps cleanly to MAX_REPORTED_NANOS.
    assert_eq!(
        frame_work_duration_sample(1200, 2_000_000, 0, 1_000_000, Some(5_000_000_000)),
        WorkDurationSample {
            work_period_start_ns: 1200,
            total_ns: MAX_REPORTED_NANOS,
            cpu_ns: 3_000_000,
            gpu_ns: MAX_REPORTED_NANOS,
        },
    );
}

#[test]
fn gpu_timing_ring_matches_frame_seq_to_exact_originating_frame_and_evicts_cleanly() {
    let t0 = crate::time::now();
    let mut tracker = PerfHintTracker::new();
    let _ = tracker.on_gesture_wake(t0, 101, Some(202));

    // Frame 0 (seq=0, start=1_000_000_000, cpu=3 ms) and Frame 1 (seq=1, start=1_008_000_000, cpu=5 ms)
    // arm GPU timestamps; no completions yet so neither mis-attributes a stale GPU sample.
    assert!(
        tracker
            .on_frame_complete(t0 + Duration::from_millis(3), true, 101, Some(202), 1_000_000_000, 2_000_000, 0, 1_000_000, Some(0), &[])
            .is_empty()
    );
    assert!(
        tracker
            .on_frame_complete(t0 + Duration::from_millis(13), true, 101, Some(202), 1_008_000_000, 4_000_000, 0, 1_000_000, Some(1), &[])
            .is_empty()
    );

    // Frame 2 (seq=2, start=1_016_000_000, cpu=2 ms) harvests GPU completion for seq=0 (4 ms):
    // MUST pair with Frame 0's exact start timestamp (1_000_000_000) and CPU (3 ms), NOT Frame 2's!
    let f2_fx: Vec<_> = tracker
        .on_frame_complete(
            t0 + Duration::from_millis(18),
            true,
            101,
            Some(202),
            1_016_000_000,
            1_500_000,
            0,
            500_000,
            Some(2),
            &[(0, 4_000_000)],
        )
        .into_iter()
        .collect();
    assert_eq!(
        f2_fx,
        vec![PerfHintAction::ReportWorkDuration(WorkDurationSample {
            work_period_start_ns: 1_000_000_000,
            total_ns: 7_000_000,
            cpu_ns: 3_000_000,
            gpu_ns: 4_000_000,
        })],
    );

    // Frame 3 harvests seq=1 (6 ms), a duplicate seq=0 (ignored), and unknown seq=99 (ignored):
    // MUST emit only Frame 1's exact (start=1_008_000_000, cpu=5 ms, gpu=6 ms, total=11 ms).
    let f3_fx: Vec<_> = tracker
        .on_frame_complete(
            t0 + Duration::from_millis(25),
            true,
            101,
            Some(202),
            1_024_000_000,
            1_000_000,
            0,
            0,
            Some(3),
            &[(0, 9_000_000), (1, 6_000_000), (99, 3_000_000)],
        )
        .into_iter()
        .collect();
    assert_eq!(
        f3_fx,
        vec![PerfHintAction::ReportWorkDuration(WorkDurationSample {
            work_period_start_ns: 1_008_000_000,
            total_ns: 11_000_000,
            cpu_ns: 5_000_000,
            gpu_ns: 6_000_000,
        })],
    );

    // Suspend clears the ring so stale pre-suspend GPU completions never match after resume.
    let _ = tracker.on_suspend();
    let _ = tracker.on_gesture_wake(t0 + Duration::from_secs(2), 101, Some(202));
    let post_resume: Vec<_> = tracker
        .on_frame_complete(
            t0 + Duration::from_secs(2) + Duration::from_millis(4),
            true,
            101,
            Some(202),
            3_000_000_000,
            2_000_000,
            0,
            500_000,
            None,
            &[(2, 4_000_000), (3, 4_000_000)],
        )
        .into_iter()
        .collect();
    assert_eq!(
        post_resume,
        vec![PerfHintAction::ReportWorkDuration(WorkDurationSample {
            work_period_start_ns: 3_000_000_000,
            total_ns: 2_500_000,
            cpu_ns: 2_500_000,
            gpu_ns: 0,
        })],
    );

    // Direct ring eviction test: overwriting an uncompleted slot returns a CPU-only fallback.
    let mut ring = GpuTimingRing::new();
    for i in 0..GPU_TIMING_RING_CAP {
        assert_eq!(ring.record(i as u64, (i as i64 + 1) * 1_000, 2_000_000, 0, 500_000), None);
    }
    let evicted = ring.record(GPU_TIMING_RING_CAP as u64, 99_000, 3_000_000, 0, 0);
    assert_eq!(
        evicted,
        Some(WorkDurationSample {
            work_period_start_ns: 1_000,
            total_ns: 2_500_000,
            cpu_ns: 2_500_000,
            gpu_ns: 0,
        })
    );
    assert_eq!(ring.take_matched(0, 4_000_000), None, "evicted seq 0 must not match later");
}

#[test]
fn gesture_wake_after_idle_opens_session_boosts_workload_and_deduplicates_with_first_frame() {
    let t0 = crate::time::now();
    let mut tracker = PerfHintTracker::new();
    assert_eq!(tracker.target_nanos(), DEFAULT_TARGET_NANOS);
    assert!(tracker.set_target_hz(120.0).is_empty(), "same target emits no UpdateTarget");
    assert!(tracker.set_target_hz(90.0).is_empty(), "inactive session records target lazily");
    assert_eq!(tracker.target_nanos(), 11_111_111);
    assert!(tracker.set_target_hz(120.0).is_empty());

    // First touch-down wakes from cold state: opens session with UI TID and requests CPU+GPU boost.
    let wake_fx: Vec<_> = tracker.on_gesture_wake(t0, 101, None).into_iter().collect();
    assert_eq!(
        wake_fx,
        vec![
            PerfHintAction::OpenSession { tids: [101, 0], count: 1, target_nanos: 8_333_333 },
            PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true },
        ],
    );
    assert!(tracker.is_active());

    // Choreographer frame arrives 4 ms later: must NOT emit a duplicate workload boost.
    let start_fx: Vec<_> = tracker
        .on_frame_start(t0 + Duration::from_millis(4), 101, None)
        .into_iter()
        .collect();
    assert!(start_fx.is_empty());

    // Frame completes after PresentWorker spawns (TID 202): updates threads and reports CPU-only duration.
    let done_fx: Vec<_> = tracker
        .on_frame_complete(
            t0 + Duration::from_millis(7),
            true,
            101,
            Some(202),
            10_000_000,
            3_000_000,
            0,
            1_500_000,
            None,
            &[],
        )
        .into_iter()
        .collect();
    assert_eq!(
        done_fx,
        vec![
            PerfHintAction::SetThreads { tids: [101, 202], count: 2 },
            PerfHintAction::ReportWorkDuration(WorkDurationSample {
                work_period_start_ns: 10_000_000,
                total_ns: 4_500_000,
                cpu_ns: 4_500_000,
                gpu_ns: 0,
            }),
        ],
    );

    // Continuous 120 Hz frames emit only ReportWorkDuration (no extra boosts or SetThreads).
    let t_next = t0 + Duration::from_millis(16);
    assert!(tracker.on_frame_start(t_next, 101, Some(202)).is_empty());
    let next_fx: Vec<_> = tracker
        .on_frame_complete(
            t_next + Duration::from_millis(3),
            true,
            101,
            Some(202),
            26_000_000,
            2_500_000,
            0,
            1_000_000,
            None,
            &[],
        )
        .into_iter()
        .collect();
    assert_eq!(
        next_fx,
        vec![PerfHintAction::ReportWorkDuration(WorkDurationSample {
            work_period_start_ns: 26_000_000,
            total_ns: 3_500_000,
            cpu_ns: 3_500_000,
            gpu_ns: 0,
        })]
    );

    // After ~3 s idle (exceeding IDLE_WAKE_THRESHOLD), next gesture fires NotifyWorkloadIncrease again.
    let t_after_idle = t_next + Duration::from_secs(3);
    assert!(t_after_idle.saturating_duration_since(t_next) >= IDLE_WAKE_THRESHOLD);
    let idle_wake_fx: Vec<_> = tracker.on_gesture_wake(t_after_idle, 101, Some(202)).into_iter().collect();
    assert_eq!(idle_wake_fx, vec![PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true }]);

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
    assert!(
        tracker
            .on_frame_complete(t_after_idle, false, 101, Some(202), 50_000_000, 1_000_000, 0, 0, None, &[])
            .is_empty()
    );

    // Suspend closes the session once and clears active state cleanly.
    let suspend_fx: Vec<_> = tracker.on_suspend().into_iter().collect();
    assert_eq!(suspend_fx, vec![PerfHintAction::CloseSession]);
    assert!(!tracker.is_active());
    assert!(tracker.on_suspend().is_empty());

    // Failure to open (`mark_closed`) leaves session closed so the next wake retries cleanly.
    let reopen_fx: Vec<_> = tracker
        .on_gesture_wake(t_after_idle + Duration::from_secs(1), 101, Some(101))
        .into_iter()
        .collect();
    assert_eq!(
        reopen_fx,
        vec![
            PerfHintAction::OpenSession { tids: [101, 0], count: 1, target_nanos: 16_666_667 },
            PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true },
        ],
    );
    tracker.mark_closed();
    assert!(!tracker.is_active());
}

#[test]
fn pan_or_transition_gesture_start_is_not_suppressed_by_action_down_wake_and_rate_limits_itself() {
    let t0 = crate::time::now();
    let mut tracker = PerfHintTracker::new();

    // 1. Idle ACTION_DOWN boosts CPU+GPU immediately.
    let down_fx: Vec<_> = tracker.on_gesture_wake(t0, 101, Some(202)).into_iter().collect();
    assert_eq!(
        down_fx,
        vec![
            PerfHintAction::OpenSession { tids: [101, 202], count: 2, target_nanos: DEFAULT_TARGET_NANOS },
            PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true },
        ],
    );

    // 2. Unchanged ACTION_DOWN frame skips draw and reports nothing to ADPF.
    assert!(
        tracker
            .on_frame_complete(t0 + Duration::from_millis(6), false, 101, Some(202), 1_000, 1_200_000, 0, 0, None, &[])
            .is_empty()
    );

    // 3. 40 ms later (well within MIN_RESET_INTERVAL), finger crosses slop into active pan or
    //    a sheet/page transition starts: MUST NOT be locked out by ACTION_DOWN's timestamp.
    let t_pan = t0 + Duration::from_millis(40);
    let pan_fx: Vec<_> = tracker.on_gesture_start(t_pan, 101, Some(202)).into_iter().collect();
    assert_eq!(pan_fx, vec![PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true }]);

    // 4. Repeated gesture-start calls within MIN_RESET_INTERVAL are cleanly rate-limited.
    assert!(tracker.on_gesture_start(t_pan + MIN_RESET_INTERVAL / 2, 101, Some(202)).is_empty());

    // 5. Once MIN_RESET_INTERVAL elapses, a fresh gesture/transition boosts again.
    let t_next_gesture = t_pan + MIN_RESET_INTERVAL;
    let next_fx: Vec<_> = tracker.on_gesture_start(t_next_gesture, 101, Some(202)).into_iter().collect();
    assert_eq!(next_fx, vec![PerfHintAction::NotifyWorkloadIncrease { cpu: true, gpu: true }]);

    // 6. One-off workload spikes (e.g. surface resize) use NotifyWorkloadSpike and rate-limit independently.
    let spike_fx: Vec<_> = tracker.on_workload_spike(t_pan + Duration::from_millis(10), 101, Some(202)).into_iter().collect();
    assert_eq!(spike_fx, vec![PerfHintAction::NotifyWorkloadSpike { cpu: true, gpu: true }]);
    assert!(tracker.on_workload_spike(t_pan + Duration::from_millis(60), 101, Some(202)).is_empty());
}

#[test]
fn adpf_api_33_to_36_symbol_fallback_selection() {
    // API 36 with full symbol set + live ANativeWindow: graphics-pipeline config, increase, spike, v2 duration.
    assert_eq!(select_create_api(true, true), SessionCreateApi::UsingConfig);
    assert_eq!(select_create_api(true, false), SessionCreateApi::Legacy);
    assert_eq!(select_create_api(false, true), SessionCreateApi::Legacy);
    assert_eq!(select_increase_api(true, true), WorkloadHintApi::Increase);
    assert_eq!(select_spike_api(true, true, true), WorkloadHintApi::Spike);
    assert_eq!(select_report_api(true), WorkDurationApi::ReportV2);

    // Partial / older API 36 without increase or spike falls back cleanly to reset / increase.
    assert_eq!(select_increase_api(false, true), WorkloadHintApi::Reset);
    assert_eq!(select_spike_api(false, true, true), WorkloadHintApi::Increase);
    assert_eq!(select_spike_api(false, false, true), WorkloadHintApi::Reset);

    // API 35 (no API 36 workload hints, has AWorkDuration + reportActualWorkDuration2).
    assert_eq!(select_increase_api(false, false), WorkloadHintApi::None);
    assert_eq!(select_spike_api(false, false, false), WorkloadHintApi::None);
    assert_eq!(select_report_api(true), WorkDurationApi::ReportV2);

    // API 33–34 (no API 35/36 symbols): cleanly degrades to legacy createSession & reportActualWorkDuration.
    assert_eq!(select_create_api(false, false), SessionCreateApi::Legacy);
    assert_eq!(select_report_api(false), WorkDurationApi::ReportV1);
}

#[test]
fn page_stack_touch_gesture_active_tracks_slop_crossing() {
    let app = App::new(AppSpec::new("Scroll", (360.0, 640.0), || (), |_, _| {
        col()
            .key("list")
            .size(360.0, 640.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..30).map(|i| el().key(format!("row-{i}")).w_full().h(48.0)))
    }));
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    stack.set_viewport((360.0, 640.0), 2.0);
    stack.step_top_frame(0.0);

    assert!(!stack.top_touch_gesture_active(), "idle stack has no active gesture");

    // ACTION_DOWN lands in Mode::Pending (not yet an active pan).
    stack.touch(1, TouchPhase::Started, 180.0, 320.0, 1.000);
    assert!(!stack.top_touch_gesture_active(), "ACTION_DOWN stays within slop");

    // Sub-slop ACTION_MOVE (3 dp < TOUCH_SLOP = 8 dp) stays pending.
    stack.touch(1, TouchPhase::Moved, 180.0, 317.0, 1.008);
    assert!(!stack.top_touch_gesture_active(), "sub-slop move stays pending");

    // Past-slop ACTION_MOVE (24 dp > TOUCH_SLOP) transitions into active pan.
    stack.touch(1, TouchPhase::Moved, 180.0, 296.0, 1.016);
    assert!(stack.top_touch_gesture_active(), "crossing slop activates touch pan gesture");

    // Lifting the finger clears active gesture tracking.
    stack.touch(1, TouchPhase::Ended, 180.0, 296.0, 1.024);
    assert!(!stack.top_touch_gesture_active(), "touch lift ends active gesture");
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

    // Subsequent frame start, frame complete, touch wake, gesture start, spike, and post-suspend wake emit nothing.
    assert!(tracker.on_frame_start(t0 + Duration::from_millis(8), 101, Some(202)).is_empty());
    assert!(
        tracker
            .on_frame_complete(t0 + Duration::from_millis(12), true, 101, Some(202), 1_000, 3_000_000, 0, 1_000_000, None, &[])
            .is_empty()
    );
    assert!(tracker.on_gesture_wake(t0 + Duration::from_secs(2), 101, Some(202)).is_empty());
    assert!(tracker.on_gesture_start(t0 + Duration::from_secs(2), 101, Some(202)).is_empty());
    assert!(tracker.on_workload_spike(t0 + Duration::from_secs(2), 101, Some(202)).is_empty());
    assert!(tracker.on_suspend().is_empty());
    assert!(tracker.on_frame_start(t0 + Duration::from_secs(3), 101, Some(202)).is_empty());
    assert!(!tracker.is_active());
}

#[test]
fn same_frame_and_prior_completed_gpu_samples_both_report_without_discarding() {
    let t0 = crate::time::now();
    let mut tracker = PerfHintTracker::new();

    // Frame 10 arms GPU timing with no completion yet (queued in gpu_ring).
    let fx1: Vec<_> = tracker
        .on_frame_complete(t0, true, 101, Some(202), 1_000, 3_000_000, 0, 0, Some(10), &[])
        .into_iter()
        .collect();
    assert!(
        !fx1.iter().any(|a| matches!(a, PerfHintAction::ReportWorkDuration(_))),
        "armed frame waiting for GPU sample stays queued in gpu_ring"
    );

    // Frame 11 completes inline: both prior frame 10 and current frame 11 arrive in completed_gpu.
    let fx2: Vec<_> = tracker
        .on_frame_complete(
            t0 + Duration::from_millis(8),
            true,
            101,
            Some(202),
            9_000,
            2_000_000,
            0,
            0,
            Some(11),
            &[(10, 1_500_000), (11, 2_250_000)],
        )
        .into_iter()
        .collect();
    let gpu_reports: Vec<i64> = fx2
        .iter()
        .filter_map(|a| match a {
            PerfHintAction::ReportWorkDuration(s) => Some(s.gpu_ns),
            _ => None,
        })
        .collect();
    assert_eq!(
        gpu_reports,
        vec![1_500_000, 2_250_000],
        "both prior-frame and same-frame completed GPU samples must be reported"
    );
}