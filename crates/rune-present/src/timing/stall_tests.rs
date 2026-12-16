use std::collections::HashMap;
use std::time::Duration;

use rune_core::time::{Instant, now};

use crate::timing::encoded::{FrameOutcome, FrameSkip};
use crate::timing::stall::{
    EncodedAttempt, FeedbackAvailability, PresentFeedback, StallTrialWindow, WorkerSample,
    analyze_stall_trial, summarize_arm,
};
use crate::types::FrameId;

fn at_us(base: Instant, us: u64) -> Instant {
    base + Duration::from_micros(us)
}

fn drawn(seq: u64, base: Instant, us: u64) -> EncodedAttempt {
    EncodedAttempt {
        seq,
        at: at_us(base, us),
        outcome: FrameOutcome::Drawn,
        skipped: None,
        present_frame_id: None,
        drawable_seq: None,
        translation_x_bits: None,
    }
}

fn drawn_pose(seq: u64, base: Instant, us: u64, fid: u64, dseq: u64, x: f32) -> EncodedAttempt {
    EncodedAttempt {
        seq,
        at: at_us(base, us),
        outcome: FrameOutcome::Drawn,
        skipped: None,
        present_frame_id: Some(FrameId(fid)),
        drawable_seq: Some(dseq),
        translation_x_bits: Some(x.to_bits()),
    }
}

fn assert_close(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "expected {expected} ± {tol}, got {actual}"
    );
}

#[test]
fn pre_pause_queued_drawables_and_66_67ms_gap() {
    let base = now();
    let window = StallTrialWindow {
        start: at_us(base, 100_000),
        nominal_duration: Duration::from_millis(50),
        actual_callback: Duration::from_micros(50_400),
        start_s: Some(0.100),
        end_s: Some(0.150),
        evicted_before: 2,
        evicted_after: Some(5),
    };

    let samples = vec![
        WorkerSample {
            frame_id: FrameId(1),
            sample_time_s: 0.099,
            translation_x_bits: 10.0f32.to_bits(),
        },
        WorkerSample {
            frame_id: FrameId(2),
            sample_time_s: 0.100,
            translation_x_bits: 20.0f32.to_bits(),
        },
        WorkerSample {
            frame_id: FrameId(3),
            sample_time_s: 0.116,
            translation_x_bits: 20.0f32.to_bits(),
        },
        WorkerSample {
            frame_id: FrameId(4),
            sample_time_s: 0.133,
            translation_x_bits: 35.5f32.to_bits(),
        },
        WorkerSample {
            frame_id: FrameId(5),
            sample_time_s: 0.149,
            translation_x_bits: 52.0f32.to_bits(),
        },
        // Exclusive upper bound must be excluded.
        WorkerSample {
            frame_id: FrameId(6),
            sample_time_s: 0.150,
            translation_x_bits: 70.0f32.to_bits(),
        },
    ];

    // Two pre-entry drawables land inside [100 ms, 150 ms); zero Drawn during the pause.
    let attempts = vec![
        drawn(1, base, 80_000),
        drawn(2, base, 95_000),
        drawn(3, base, 152_000),
    ];
    let feedback = HashMap::from([
        (1, PresentFeedback::Positive(at_us(base, 105_000))),
        (2, PresentFeedback::Positive(at_us(base, 121_670))),
        (3, PresentFeedback::Positive(at_us(base, 188_340))),
    ]);

    let summary = analyze_stall_trial(&window, &samples, &attempts, &feedback);
    assert!(!summary.unresolved_stage1);
    assert_close(summary.nominal_window_ms, 50.0, 1e-6);
    assert_close(summary.actual_callback_ms, 50.4, 1e-6);
    assert_eq!(summary.worker_samples, 4);
    assert_eq!(summary.worker_distinct_x, 3);
    assert_eq!(summary.worker_evictions, 3);
    assert_eq!(summary.drawn, 0);
    assert_eq!(summary.feedback_availability, FeedbackAvailability::Available);
    assert_eq!(summary.pre_entry_positive_presents, 2);
    assert_eq!(summary.post_entry_positive_presents, 0);
    assert!(!summary.has_unknown_between_positives);
    assert_close(summary.largest_positive_gap_ms.unwrap(), 66.67, 1e-2);
    assert_close(summary.first_fresh_present_ms.unwrap(), 88.34, 1e-2);
}

#[test]
fn helper_sleep_control_arm_reports_fresh_submissions_and_16_67ms_cadence() {
    let base = now();
    let window = StallTrialWindow {
        start: at_us(base, 200_000),
        nominal_duration: Duration::from_millis(50),
        actual_callback: Duration::from_micros(40),
        start_s: Some(0.200),
        end_s: Some(0.250),
        evicted_before: 0,
        evicted_after: Some(0),
    };

    let attempts = vec![
        drawn(10, base, 185_000),
        drawn(11, base, 202_000),
        drawn(12, base, 219_000),
        drawn(13, base, 236_000),
        drawn(14, base, 252_000),
    ];
    let feedback = HashMap::from([
        (10, PresentFeedback::Positive(at_us(base, 210_000))),
        (11, PresentFeedback::Positive(at_us(base, 226_670))),
        (12, PresentFeedback::Positive(at_us(base, 243_340))),
        (13, PresentFeedback::Positive(at_us(base, 260_010))),
        (14, PresentFeedback::Positive(at_us(base, 276_680))),
    ]);

    let summary = analyze_stall_trial(&window, &[], &attempts, &feedback);
    assert!(!summary.unresolved_stage1);
    assert_eq!(summary.drawn, 3);
    assert_eq!(summary.pre_entry_positive_presents, 1);
    assert_eq!(summary.post_entry_positive_presents, 2);
    assert_eq!(summary.drawn_none_reported, 0);
    assert_eq!(summary.drawn_unreported, 0);
    assert!(!summary.has_unknown_between_positives);
    assert_close(summary.largest_positive_gap_ms.unwrap(), 16.67, 1e-2);
    assert_close(summary.first_fresh_present_ms.unwrap(), 26.67, 1e-2);
    assert_close(summary.actual_callback_ms, 0.04, 1e-6);
}

#[test]
fn late_sleep_return_clamps_to_exact_50ms_window_and_excludes_boundary_pairs() {
    let base = now();
    // Sleep woke 18.5 ms late (68.5 ms total), yet evaluation must stay strictly [100, 150).
    let window = StallTrialWindow {
        start: at_us(base, 100_000),
        nominal_duration: Duration::from_millis(50),
        actual_callback: Duration::from_micros(68_500),
        start_s: Some(0.100),
        end_s: Some(0.150),
        evicted_before: 1,
        evicted_after: Some(1),
    };

    let attempts = vec![
        drawn(1, base, 70_000),
        drawn(2, base, 90_000),
        // Drawn right at exact end (150 ms) and during late-wake overshoot (155 ms) are excluded.
        drawn(3, base, 150_000),
        drawn(4, base, 155_000),
    ];
    let feedback = HashMap::from([
        (1, PresentFeedback::Positive(at_us(base, 80_000))),
        // Pair (1, 2) ends at exact start (100 ms): b.ts > start is false, does not overlap.
        (2, PresentFeedback::Positive(at_us(base, 100_000))),
        // Pair (2, 3) bridges [100, 150): 50 ms gap; 3 lands at exact end so not inside [start, end).
        (3, PresentFeedback::Positive(at_us(base, 150_000))),
        // Pair (3, 4) starts at exact end (150 ms): a.ts < end is false, does not overlap.
        (4, PresentFeedback::Positive(at_us(base, 240_000))),
    ]);

    let summary = analyze_stall_trial(&window, &[], &attempts, &feedback);
    assert!(!summary.unresolved_stage1);
    assert_close(summary.nominal_window_ms, 50.0, 1e-6);
    assert_close(summary.actual_callback_ms, 68.5, 1e-6);
    assert_eq!(summary.drawn, 0);
    assert_eq!(summary.pre_entry_positive_presents, 1);
    assert_eq!(summary.post_entry_positive_presents, 0);
    assert_close(summary.largest_positive_gap_ms.unwrap(), 50.0, 1e-6);
    assert_close(summary.first_fresh_present_ms.unwrap(), 50.0, 1e-6);
}

#[test]
fn separates_skipped_reasons_unknown_intermediates_and_unavailable_feedback() {
    let base = now();
    let window = StallTrialWindow {
        start: at_us(base, 50_000),
        nominal_duration: Duration::from_millis(50),
        actual_callback: Duration::from_millis(50),
        start_s: Some(0.050),
        end_s: Some(0.100),
        evicted_before: 0,
        evicted_after: Some(0),
    };

    let attempts = vec![
        drawn(1, base, 40_000),
        EncodedAttempt {
            seq: 2,
            at: at_us(base, 55_000),
            outcome: FrameOutcome::Unchanged,
            skipped: None,
            present_frame_id: None,
            drawable_seq: None,
            translation_x_bits: None,
        },
        EncodedAttempt {
            seq: 3,
            at: at_us(base, 60_000),
            outcome: FrameOutcome::Skipped,
            skipped: Some(FrameSkip::Timeout),
            present_frame_id: None,
            drawable_seq: None,
            translation_x_bits: None,
        },
        EncodedAttempt {
            seq: 4,
            at: at_us(base, 65_000),
            outcome: FrameOutcome::Skipped,
            skipped: Some(FrameSkip::Covered),
            present_frame_id: None,
            drawable_seq: None,
            translation_x_bits: None,
        },
        EncodedAttempt {
            seq: 5,
            at: at_us(base, 70_000),
            outcome: FrameOutcome::Skipped,
            skipped: Some(FrameSkip::Surface),
            present_frame_id: None,
            drawable_seq: None,
            translation_x_bits: None,
        },
        EncodedAttempt {
            seq: 6,
            at: at_us(base, 72_000),
            outcome: FrameOutcome::Skipped,
            skipped: None,
            present_frame_id: None,
            drawable_seq: None,
            translation_x_bits: None,
        },
        drawn(7, base, 75_000),
        drawn(8, base, 85_000),
        drawn(9, base, 105_000),
    ];

    // Zero callbacks fired -> Unavailable.
    let empty_feedback = HashMap::from([(7, PresentFeedback::Unreported)]);
    let unavail = analyze_stall_trial(&window, &[], &attempts, &empty_feedback);
    assert_eq!(unavail.feedback_availability, FeedbackAvailability::Unavailable);
    assert_eq!(unavail.drawn, 2);
    assert_eq!(unavail.unchanged, 1);
    assert_eq!(unavail.skipped_timeout, 1);
    assert_eq!(unavail.skipped_covered, 1);
    assert_eq!(unavail.skipped_surface, 1);
    assert_eq!(unavail.skipped_other, 1);
    assert_eq!(unavail.skipped_total(), 4);
    assert_eq!(unavail.drawn_unreported, 2);
    assert_eq!(unavail.drawn_none_reported, 0);
    assert!(unavail.largest_positive_gap_ms.is_none());
    assert!(unavail.first_fresh_present_ms.is_none());
    assert!(!unavail.has_unknown_between_positives);

    // Intermediate Drawn seq 7 (NoneReported) and seq 8 (Unreported) sit between positives 1 and 9.
    let mixed_feedback = HashMap::from([
        (1, PresentFeedback::Positive(at_us(base, 60_000))),
        (7, PresentFeedback::NoneReported),
        (9, PresentFeedback::Positive(at_us(base, 120_000))),
    ]);
    let mixed = analyze_stall_trial(&window, &[], &attempts, &mixed_feedback);
    assert_eq!(mixed.feedback_availability, FeedbackAvailability::Available);
    assert_eq!(mixed.drawn_none_reported, 1);
    assert_eq!(mixed.drawn_unreported, 1);
    assert_close(mixed.largest_positive_gap_ms.unwrap(), 60.0, 1e-6);
    assert!(mixed.has_unknown_between_positives);
    assert_close(mixed.first_fresh_present_ms.unwrap(), 70.0, 1e-6);

    // Skipped/Unchanged alone between two positives must NOT set has_unknown_between_positives.
    let skip_only_attempts = vec![
        drawn(1, base, 40_000),
        EncodedAttempt {
            seq: 2,
            at: at_us(base, 60_000),
            outcome: FrameOutcome::Skipped,
            skipped: Some(FrameSkip::Timeout),
            present_frame_id: None,
            drawable_seq: None,
            translation_x_bits: None,
        },
        drawn(3, base, 105_000),
    ];
    let skip_only_fb = HashMap::from([
        (1, PresentFeedback::Positive(at_us(base, 60_000))),
        (3, PresentFeedback::Positive(at_us(base, 110_000))),
    ]);
    let clean = analyze_stall_trial(&window, &[], &skip_only_attempts, &skip_only_fb);
    assert!(!clean.has_unknown_between_positives);
    assert_close(clean.largest_positive_gap_ms.unwrap(), 50.0, 1e-6);
}

#[test]
fn summarize_arm_computes_exact_odd_and_even_medians_ranges_and_clean_gaps() {
    let base = now();
    let make = |cb_ms: u64, drawn_n: u64, gap: Option<f64>, unknown: bool, fresh: Option<f64>| {
        let window = StallTrialWindow {
            start: base,
            nominal_duration: Duration::from_millis(50),
            actual_callback: Duration::from_millis(cb_ms),
            start_s: Some(0.0),
            end_s: Some(0.05),
            evicted_before: 0,
            evicted_after: Some(1),
        };
        let mut t = analyze_stall_trial(&window, &[], &[], &HashMap::new());
        t.drawn = drawn_n;
        t.worker_samples = 4;
        t.worker_distinct_x = 3;
        t.feedback_availability = FeedbackAvailability::Available;
        t.largest_positive_gap_ms = gap;
        t.has_unknown_between_positives = unknown;
        t.first_fresh_present_ms = fresh;
        t
    };

    // Even count (4 trials), 1 tainted gap (200.0) excluded from clean median -> odd clean (3 trials).
    let trials = vec![
        make(52, 0, Some(66.67), false, Some(90.0)),
        make(50, 1, Some(200.0), true, Some(80.0)),
        make(54, 0, Some(50.0), false, Some(84.0)),
        make(51, 2, Some(83.33), false, Some(88.0)),
    ];
    let arm = summarize_arm(&trials);
    assert_eq!(arm.trials, 4);
    assert_eq!(arm.unresolved_stage1, 0);
    assert_eq!(arm.resolved_stage1_trials(), 4);
    assert_eq!(arm.total_worker_samples, 16);
    assert_eq!(arm.total_worker_distinct_x, 12);
    assert_eq!(arm.total_worker_evictions, 4);
    assert_eq!(arm.total_drawn, 3);
    assert_eq!(arm.drawn_range, Some((0, 2)));
    assert_eq!(arm.unknown_gap_trials, 1);
    assert_eq!(arm.clean_gap_trials, 3);
    assert_close(arm.actual_callback_ms_median.unwrap(), 51.5, 1e-6);
    assert_eq!(arm.actual_callback_ms_range, Some((50.0, 54.0)));
    assert_close(arm.largest_gap_ms_median.unwrap(), 75.0, 1e-6);
    assert_eq!(arm.largest_gap_ms_range, Some((50.0, 200.0)));
    assert_close(arm.clean_gap_ms_median.unwrap(), 66.67, 1e-6);
    assert_eq!(arm.clean_gap_ms_range, Some((50.0, 83.33)));
    assert_close(arm.first_fresh_present_ms_median.unwrap(), 86.0, 1e-6);
    assert_eq!(arm.first_fresh_present_ms_range, Some((80.0, 90.0)));

    let empty = summarize_arm(&[]);
    assert_eq!(empty.trials, 0);
    assert_eq!(empty.unresolved_stage1, 0);
    assert_eq!(empty.resolved_stage1_trials(), 0);
    assert_eq!(empty.drawn_range, None);
    assert_eq!(empty.clean_gap_ms_median, None);
    assert_eq!(empty.feedback_availability, FeedbackAvailability::Unavailable);
}

#[test]
fn unresolved_stage1_window_is_tracked_separately_from_verified_zero() {
    let base = now();
    let samples = vec![WorkerSample {
        frame_id: FrameId(1),
        sample_time_s: 0.120,
        translation_x_bits: 42.0f32.to_bits(),
    }];

    // Missing start_s / end_s / evicted_after (e.g., no subsequent drawn frame after sleeping).
    let missing_clock = StallTrialWindow {
        start: at_us(base, 100_000),
        nominal_duration: Duration::from_millis(50),
        actual_callback: Duration::from_millis(50),
        start_s: None,
        end_s: None,
        evicted_before: 1,
        evicted_after: None,
    };
    let s_missing = analyze_stall_trial(&missing_clock, &samples, &[], &HashMap::new());
    assert!(s_missing.unresolved_stage1);
    assert_eq!(s_missing.worker_samples, 0);
    assert_eq!(s_missing.worker_distinct_x, 0);
    assert_eq!(s_missing.worker_evictions, 0);

    // Missing post-window eviction readout or degenerate/non-finite bounds also stay unresolved.
    let missing_after = StallTrialWindow {
        start_s: Some(0.100),
        end_s: Some(0.150),
        evicted_after: None,
        ..missing_clock
    };
    assert!(analyze_stall_trial(&missing_after, &samples, &[], &HashMap::new()).unresolved_stage1);
    let empty_bounds = StallTrialWindow {
        start_s: Some(0.150),
        end_s: Some(0.150),
        evicted_after: Some(1),
        ..missing_clock
    };
    assert!(analyze_stall_trial(&empty_bounds, &samples, &[], &HashMap::new()).unresolved_stage1);
    let nan_bounds = StallTrialWindow {
        start_s: Some(f64::NAN),
        end_s: Some(0.150),
        evicted_after: Some(1),
        ..missing_clock
    };
    assert!(analyze_stall_trial(&nan_bounds, &samples, &[], &HashMap::new()).unresolved_stage1);

    // Verified zero: resolved window outside sample timestamps has unresolved_stage1 == false.
    let verified_zero = StallTrialWindow {
        start_s: Some(0.200),
        end_s: Some(0.250),
        evicted_before: 1,
        evicted_after: Some(1),
        ..missing_clock
    };
    let s_zero = analyze_stall_trial(&verified_zero, &samples, &[], &HashMap::new());
    assert!(!s_zero.unresolved_stage1);
    assert_eq!(s_zero.worker_samples, 0);

    // Resolved non-zero trial paired with unresolved trials in summarize_arm.
    let resolved_hit = StallTrialWindow {
        start_s: Some(0.100),
        end_s: Some(0.150),
        evicted_before: 1,
        evicted_after: Some(3),
        ..missing_clock
    };
    let s_hit = analyze_stall_trial(&resolved_hit, &samples, &[], &HashMap::new());
    assert!(!s_hit.unresolved_stage1);
    assert_eq!(s_hit.worker_samples, 1);
    assert_eq!(s_hit.worker_evictions, 2);

    let mixed_arm = summarize_arm(&[s_missing, s_zero, s_hit]);
    assert_eq!(mixed_arm.trials, 3);
    assert_eq!(mixed_arm.unresolved_stage1, 1);
    assert_eq!(mixed_arm.resolved_stage1_trials(), 2);
    assert_eq!(mixed_arm.total_worker_samples, 1);
    assert_eq!(mixed_arm.total_worker_distinct_x, 1);
    assert_eq!(mixed_arm.total_worker_evictions, 2);

    let all_unresolved = summarize_arm(&[s_missing]);
    assert_eq!(all_unresolved.trials, 1);
    assert_eq!(all_unresolved.unresolved_stage1, 1);
    assert_eq!(all_unresolved.resolved_stage1_trials(), 0);
}

#[test]
fn post_entry_changed_positive_presents_rejects_prequeued_same_pose_and_boundaries() {
    let base = now();
    let window = StallTrialWindow {
        start: at_us(base, 100_000),
        nominal_duration: Duration::from_millis(50),
        actual_callback: Duration::from_millis(50),
        start_s: None,
        end_s: None,
        evicted_before: 0,
        evicted_after: None,
    };

    let attempts = vec![
        drawn_pose(1, base, 80_000, 1, 1, -0.0),
        drawn_pose(2, base, 95_000, 2, 2, 20.0),
        drawn_pose(3, base, 100_000, 3, 3, 0.0),
        drawn_pose(4, base, 110_000, 4, 4, 35.0),
        drawn_pose(5, base, 118_000, 5, 5, 35.0),
        drawn_pose(6, base, 125_000, 6, 6, 50.0),
        drawn_pose(7, base, 132_000, 7, 7, 65.0),
        drawn_pose(8, base, 140_000, 8, 8, 80.0),
        drawn_pose(9, base, 150_000, 9, 9, 95.0),
    ];
    let feedback = HashMap::from([
        (1, PresentFeedback::Positive(at_us(base, 90_000))),
        (2, PresentFeedback::Positive(at_us(base, 105_000))),
        (3, PresentFeedback::Positive(at_us(base, 112_000))),
        (4, PresentFeedback::Positive(at_us(base, 120_000))),
        (5, PresentFeedback::Positive(at_us(base, 128_000))),
        (6, PresentFeedback::NoneReported),
        (7, PresentFeedback::Positive(at_us(base, 142_000))),
        (8, PresentFeedback::Positive(at_us(base, 150_000))),
        (9, PresentFeedback::Positive(at_us(base, 149_000))),
    ]);

    let s = analyze_stall_trial(&window, &[], &attempts, &feedback);
    assert_eq!(s.pre_entry_positive_presents, 1);
    assert_eq!(s.post_entry_positive_presents, 5);
    assert_eq!(s.post_entry_changed_positive_presents, 2);

    // Signed zero normalization: -0.0 -> +0.0 is not a changed pose.
    let zero_attempts = vec![
        drawn_pose(1, base, 90_000, 1, 1, -0.0),
        drawn_pose(2, base, 105_000, 2, 2, 0.0),
    ];
    let zero_fb = HashMap::from([
        (1, PresentFeedback::Positive(at_us(base, 95_000))),
        (2, PresentFeedback::Positive(at_us(base, 115_000))),
    ]);
    assert_eq!(
        analyze_stall_trial(&window, &[], &zero_attempts, &zero_fb)
            .post_entry_changed_positive_presents,
        0
    );

    // Without any confirmed pre-entry pose, post-entry positives fail closed to 0.
    let no_pre = vec![drawn_pose(1, base, 105_000, 1, 1, 25.0)];
    let no_pre_fb = HashMap::from([(1, PresentFeedback::Positive(at_us(base, 115_000)))]);
    let s_no_pre = analyze_stall_trial(&window, &[], &no_pre, &no_pre_fb);
    assert_eq!(s_no_pre.post_entry_positive_presents, 1);
    assert_eq!(s_no_pre.post_entry_changed_positive_presents, 0);

    let arm = summarize_arm(&[s, s_no_pre]);
    assert_eq!(arm.total_post_entry_changed_positive_presents, 2);
}

#[test]
fn prequeued_drawable_presenting_at_or_after_start_does_not_set_baseline() {
    let base = now();
    let window = StallTrialWindow {
        start: at_us(base, 100_000),
        nominal_duration: Duration::from_millis(50),
        actual_callback: Duration::from_millis(50),
        start_s: None,
        end_s: None,
        evicted_before: 0,
        evicted_after: None,
    };

    // Only prequeued frames (at < start) whose presentations land at/after start -> fail closed.
    let only_prequeued = vec![
        drawn_pose(1, base, 90_000, 1, 1, 10.0),
        drawn_pose(2, base, 95_000, 2, 2, 20.0),
        drawn_pose(3, base, 105_000, 3, 3, 35.0),
    ];
    let fb_only = HashMap::from([
        (1, PresentFeedback::Positive(at_us(base, 100_000))),
        (2, PresentFeedback::Positive(at_us(base, 104_000))),
        (3, PresentFeedback::Positive(at_us(base, 115_000))),
    ]);
    let s_only = analyze_stall_trial(&window, &[], &only_prequeued, &fb_only);
    assert_eq!(s_only.pre_entry_positive_presents, 2);
    assert_eq!(s_only.post_entry_positive_presents, 1);
    assert_eq!(s_only.post_entry_changed_positive_presents, 0);

    // A prequeued frame presenting after start must not overwrite an earlier ts < start baseline:
    // redrawing the true pre-pause pose (10.0) is rejected, while advancing to 20.0 counts once.
    let with_true_base = vec![
        drawn_pose(1, base, 80_000, 1, 1, 10.0),
        drawn_pose(2, base, 95_000, 2, 2, 20.0),
        drawn_pose(3, base, 105_000, 3, 3, 10.0),
        drawn_pose(4, base, 112_000, 4, 4, 20.0),
    ];
    let fb_true = HashMap::from([
        (1, PresentFeedback::Positive(at_us(base, 90_000))),
        (2, PresentFeedback::Positive(at_us(base, 104_000))),
        (3, PresentFeedback::Positive(at_us(base, 114_000))),
        (4, PresentFeedback::Positive(at_us(base, 122_000))),
    ]);
    let s_true = analyze_stall_trial(&window, &[], &with_true_base, &fb_true);
    assert_eq!(s_true.pre_entry_positive_presents, 1);
    assert_eq!(s_true.post_entry_positive_presents, 2);
    assert_eq!(s_true.post_entry_changed_positive_presents, 1);
}
