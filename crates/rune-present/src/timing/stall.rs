//! Pure stage-separated delivery correlation and ABBA arm reducer for native stall measurements.
//!
//! Kept `#![forbid(unsafe_code)]` with zero threads, locks, or OS sleeps so the exact same
//! reduction logic runs deterministically in unit tests and compiles cleanly on `wasm32`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::time::Duration;

use rune_core::time::Instant;

use super::encoded::{FrameOutcome, FrameSkip};
use crate::types::FrameId;

/// Nominal half-open `[start, start + nominal_duration)` evaluation window for one stall trial.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StallTrialWindow {
    /// Monotonic host instant when the trial's second UI callback began.
    pub start: Instant,
    /// Nominal window length (for example `50 ms`), independent of late `sleep` wakeups.
    pub nominal_duration: Duration,
    /// Actual elapsed duration of the second UI callback, reported separately from `nominal_duration`.
    pub actual_callback: Duration,
    /// Presenter-clock seconds corresponding to `start` (inclusive lower bound for Stage 1),
    /// or `None` when no post-window frame resolved the presenter clock for this trial.
    pub start_s: Option<f64>,
    /// Presenter-clock seconds corresponding to `start + nominal_duration` (exclusive upper
    /// bound for Stage 1), or `None` when unresolved.
    pub end_s: Option<f64>,
    /// Cumulative worker frames evicted from the bounded history ring before `start`.
    pub evicted_before: u64,
    /// Cumulative worker frames evicted from the bounded history ring after `end`, or `None`
    /// when no post-window readout occurred.
    pub evicted_after: Option<u64>,
}

impl StallTrialWindow {
    /// Exclusive upper host instant `start + nominal_duration` (saturating to `start` on overflow).
    #[inline]
    pub fn end(&self) -> Instant {
        self.start
            .checked_add(self.nominal_duration)
            .unwrap_or(self.start)
    }

    /// Actual elapsed duration of the second UI callback in milliseconds.
    #[inline]
    pub fn actual_callback_ms(&self) -> f64 {
        self.actual_callback.as_secs_f64() * 1000.0
    }
}

/// One host frame attempt recorded from `App::on_frame_encoded`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodedAttempt {
    /// Per-window sequence number matching `FrameEncoded::seq`.
    pub seq: u64,
    /// Monotonic host instant matching `FrameEncoded::at`.
    pub at: Instant,
    /// Frame outcome matching `FrameEncoded::outcome`.
    pub outcome: FrameOutcome,
    /// Optional skip reason matching `FrameEncoded::skipped` when `outcome == FrameOutcome::Skipped`.
    pub skipped: Option<FrameSkip>,
    /// Optional presenter frame identifier matching `FrameEncoded::present_frame_id`.
    pub present_frame_id: Option<FrameId>,
    /// Optional platform drawable sequence matching `FrameEncoded::drawable_seq`.
    pub drawable_seq: Option<u64>,
    /// Optional horizontal translation bits (`x.to_bits()`, `-0.0` normalized to `0.0`) presented by
    /// this frame, matching `FrameEncoded::presented_translation`.
    pub translation_x_bits: Option<u32>,
}

/// Scanout presentation feedback joined by `FrameEncoded::seq`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PresentFeedback {
    /// No `on_frame_presented` callback was received for this sequence number.
    #[default]
    Unreported,
    /// `on_frame_presented` fired with `presented_at() == None` (skipped, discarded, or omitted).
    NoneReported,
    /// `on_frame_presented` fired with an actual display scanout timestamp (`presented_at()`).
    Positive(Instant),
}

/// One retained-layer sample harvested from the presenter's bounded history ring.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkerSample {
    /// Monotonic presenter frame identifier (`PresentedFrame::frame_id`).
    pub frame_id: FrameId,
    /// Presenter-clock sample timestamp in seconds (`FrameTiming::sample_time_s`).
    pub sample_time_s: f64,
    /// Bit representation of the tracked layer's horizontal translation (`translation.x.to_bits()`).
    pub translation_x_bits: u32,
}

/// Whether `on_frame_presented` fired at least once across the recorded run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedbackAvailability {
    /// At least one `on_frame_presented` callback fired during the run.
    Available,
    /// Zero `on_frame_presented` callbacks fired across the run (report Stage 3 as `n/a`).
    Unavailable,
}

/// Stage-separated delivery summary for one nominal trial window `[start, start + nominal_duration)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrialStageSummary {
    /// Nominal evaluation window length in milliseconds.
    pub nominal_window_ms: f64,
    /// Actual elapsed duration of the second UI callback in milliseconds.
    pub actual_callback_ms: f64,
    /// Stage 1: `true` when `[start_s, end_s)` or post-window eviction readout was never resolved
    /// (or bounds were non-finite/empty), so Stage 1 worker counts are `n/a` rather than `0`.
    pub unresolved_stage1: bool,
    /// Stage 1: worker samples with `start_s <= sample_time_s < end_s` (`0` when unresolved).
    pub worker_samples: u64,
    /// Stage 1: count of distinct `translation_x_bits` among matching worker samples (`0` when unresolved).
    pub worker_distinct_x: u64,
    /// Stage 1: worker frames evicted from the bounded history ring across this trial.
    pub worker_evictions: u64,
    /// Stage 2: host `FrameOutcome::Drawn` attempts with `start <= at < end`.
    pub drawn: u64,
    /// Stage 2: host `FrameOutcome::Unchanged` attempts with `start <= at < end`.
    pub unchanged: u64,
    /// Stage 2: host `FrameOutcome::Skipped` attempts with `FrameSkip::Timeout` in `[start, end)`.
    pub skipped_timeout: u64,
    /// Stage 2: host `FrameOutcome::Skipped` attempts with `FrameSkip::Covered` in `[start, end)`.
    pub skipped_covered: u64,
    /// Stage 2: host `FrameOutcome::Skipped` attempts with `FrameSkip::Surface` in `[start, end)`.
    pub skipped_surface: u64,
    /// Stage 2: host `FrameOutcome::Skipped` attempts with no `FrameSkip` reason in `[start, end)`.
    pub skipped_other: u64,
    /// Stage 3: whether `on_frame_presented` fired anywhere in the run.
    pub feedback_availability: FeedbackAvailability,
    /// Stage 3: `Drawn` frames with `at < start` whose `presented_at()` landed in `[start, end)`.
    pub pre_entry_positive_presents: u64,
    /// Stage 3: `Drawn` frames with `at >= start` whose `presented_at()` landed in `[start, end)`.
    pub post_entry_positive_presents: u64,
    /// Stage 3: `Drawn` frames strictly inside `start <= at < end` whose `presented_at()` landed in
    /// `[start, end)` AND whose `translation_x_bits` differed from the latest pre-pause confirmed
    /// frame whose `presented_at()` landed strictly before `start` (`ts < start`, plus any
    /// previously counted pose) (fail-closed: `0` when no pre-pause confirmed pose is
    /// known or when an identical pose is redrawn).
    pub post_entry_changed_positive_presents: u64,
    /// Stage 3: `Drawn` frames in `[start, end)` whose feedback was `PresentFeedback::NoneReported`.
    pub drawn_none_reported: u64,
    /// Stage 3: `Drawn` frames in `[start, end)` whose feedback remained `PresentFeedback::Unreported`.
    pub drawn_unreported: u64,
    /// Stage 3: largest gap (ms) across consecutive `Positive` presentations `(a, b)` in `seq`
    /// order overlapping `[start, end)` (`b.ts > start && a.ts < end`).
    pub largest_positive_gap_ms: Option<f64>,
    /// Stage 3: `true` when any overlapping consecutive `Positive` pair `(a, b)` spans at least one
    /// intermediate `Drawn` `seq` whose feedback is `NoneReported` or `Unreported`.
    pub has_unknown_between_positives: bool,
    /// Stage 3: milliseconds from `start` to the earliest `Positive(ts)` among `Drawn` frames
    /// submitted with `at >= start` (may exceed `nominal_window_ms`).
    pub first_fresh_present_ms: Option<f64>,
}

impl TrialStageSummary {
    /// Total `FrameOutcome::Skipped` attempts across all skip reasons in `[start, end)`.
    #[inline]
    pub const fn skipped_total(&self) -> u64 {
        self.skipped_timeout
            .saturating_add(self.skipped_covered)
            .saturating_add(self.skipped_surface)
            .saturating_add(self.skipped_other)
    }
}

/// Aggregated statistics for one arm of an ABBA stall measurement (control or UI-sleep).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmSummary {
    /// Number of trials summarized in this arm.
    pub trials: usize,
    /// Number of trials whose Stage 1 presenter-clock window was unresolved (`n/a`).
    pub unresolved_stage1: usize,
    /// Sum of Stage 1 worker samples across resolved trials.
    pub total_worker_samples: u64,
    /// Sum of per-trial distinct `translation_x_bits` counts across resolved trials.
    pub total_worker_distinct_x: u64,
    /// Sum of Stage 1 ring-eviction deltas across resolved trials.
    pub total_worker_evictions: u64,
    /// Sum of Stage 2 `Drawn` attempts in `[start, end)` across trials.
    pub total_drawn: u64,
    /// `[min, max]` per-trial `Drawn` counts across trials.
    pub drawn_range: Option<(u64, u64)>,
    /// Sum of Stage 2 `Unchanged` attempts across trials.
    pub total_unchanged: u64,
    /// Sum of Stage 2 `Skipped(Timeout)` attempts across trials.
    pub total_skipped_timeout: u64,
    /// Sum of Stage 2 `Skipped(Covered)` attempts across trials.
    pub total_skipped_covered: u64,
    /// Sum of Stage 2 `Skipped(Surface)` attempts across trials.
    pub total_skipped_surface: u64,
    /// Sum of Stage 2 `Skipped(None)` attempts across trials.
    pub total_skipped_other: u64,
    /// Sum of Stage 3 pre-entry positive presentations across trials.
    pub total_pre_entry_positive_presents: u64,
    /// Sum of Stage 3 post-entry positive presentations across trials.
    pub total_post_entry_positive_presents: u64,
    /// Sum of Stage 3 post-entry changed-pose positive presentations across trials.
    pub total_post_entry_changed_positive_presents: u64,
    /// Sum of Stage 3 `NoneReported` counts for in-window `Drawn` attempts.
    pub total_drawn_none_reported: u64,
    /// Sum of Stage 3 `Unreported` counts for in-window `Drawn` attempts.
    pub total_drawn_unreported: u64,
    /// Number of trials where `has_unknown_between_positives` was `true`.
    pub unknown_gap_trials: usize,
    /// Exact sorted median of `actual_callback_ms` across trials.
    pub actual_callback_ms_median: Option<f64>,
    /// `[min, max]` of `actual_callback_ms` across trials.
    pub actual_callback_ms_range: Option<(f64, f64)>,
    /// Exact sorted median of `largest_positive_gap_ms` across all trials reporting one.
    pub largest_gap_ms_median: Option<f64>,
    /// `[min, max]` of `largest_positive_gap_ms` across all trials reporting one.
    pub largest_gap_ms_range: Option<(f64, f64)>,
    /// Exact sorted median of `largest_positive_gap_ms` excluding trials with unknown intermediates.
    pub clean_gap_ms_median: Option<f64>,
    /// `[min, max]` of `largest_positive_gap_ms` excluding trials with unknown intermediates.
    pub clean_gap_ms_range: Option<(f64, f64)>,
    /// Number of clean trials contributing to `clean_gap_ms_median`.
    pub clean_gap_trials: usize,
    /// Exact sorted median of `first_fresh_present_ms` across trials reporting one.
    pub first_fresh_present_ms_median: Option<f64>,
    /// `[min, max]` of `first_fresh_present_ms` across trials reporting one.
    pub first_fresh_present_ms_range: Option<(f64, f64)>,
    /// `Available` when any trial reported `FeedbackAvailability::Available`, else `Unavailable`.
    pub feedback_availability: FeedbackAvailability,
}

impl ArmSummary {
    /// Number of trials with resolved Stage 1 measurements (`trials - unresolved_stage1`).
    #[inline]
    pub const fn resolved_stage1_trials(&self) -> usize {
        self.trials.saturating_sub(self.unresolved_stage1)
    }

    /// Total Stage 2 `Skipped` attempts across all skip reasons and trials.
    #[inline]
    pub const fn total_skipped(&self) -> u64 {
        self.total_skipped_timeout
            .saturating_add(self.total_skipped_covered)
            .saturating_add(self.total_skipped_surface)
            .saturating_add(self.total_skipped_other)
    }
}

/// Evaluates Stage 1 (worker samples), Stage 2 (host frame attempts), and Stage 3 (scanout
/// presentation feedback) strictly over `[window.start, window.end())`.
pub fn analyze_stall_trial(
    window: &StallTrialWindow,
    worker_samples: &[WorkerSample],
    attempts: &[EncodedAttempt],
    feedback: &HashMap<u64, PresentFeedback>,
) -> TrialStageSummary {
    let start = window.start;
    let end = window.end();

    let resolved_stage1 = match (window.start_s, window.end_s, window.evicted_after) {
        (Some(start_s), Some(end_s), Some(evicted_after))
            if start_s.is_finite() && end_s.is_finite() && end_s > start_s =>
        {
            Some((start_s, end_s, evicted_after))
        }
        _ => None,
    };
    let unresolved_stage1 = resolved_stage1.is_none();

    let mut worker_count = 0u64;
    let mut xs: Vec<u32> = Vec::new();
    let mut worker_evictions = 0u64;
    if let Some((start_s, end_s, evicted_after)) = resolved_stage1 {
        for sample in worker_samples {
            if sample.sample_time_s >= start_s && sample.sample_time_s < end_s {
                worker_count = worker_count.saturating_add(1);
                xs.push(sample.translation_x_bits);
            }
        }
        worker_evictions = evicted_after.saturating_sub(window.evicted_before);
    }
    rune_core::sort::sort_u32(&mut xs);
    xs.dedup();
    let worker_distinct_x = xs.len() as u64;

    let mut drawn = 0u64;
    let mut unchanged = 0u64;
    let mut skipped_timeout = 0u64;
    let mut skipped_covered = 0u64;
    let mut skipped_surface = 0u64;
    let mut skipped_other = 0u64;
    let mut drawn_none_reported = 0u64;
    let mut drawn_unreported = 0u64;
    const NEG_ZERO_BITS: u32 = (-0.0f32).to_bits();
    let norm_bits = |b: u32| if b == NEG_ZERO_BITS { 0 } else { b };
    let mut drawn_all: Vec<(u64, Instant, PresentFeedback, Option<u32>)> = Vec::new();

    for attempt in attempts {
        let in_window = attempt.at >= start && attempt.at < end;
        match attempt.outcome {
            FrameOutcome::Drawn => {
                let fb = feedback
                    .get(&attempt.seq)
                    .copied()
                    .unwrap_or(PresentFeedback::Unreported);
                if in_window {
                    drawn = drawn.saturating_add(1);
                    match fb {
                        PresentFeedback::Positive(_) => {}
                        PresentFeedback::NoneReported => {
                            drawn_none_reported = drawn_none_reported.saturating_add(1);
                        }
                        PresentFeedback::Unreported => {
                            drawn_unreported = drawn_unreported.saturating_add(1);
                        }
                    }
                }
                drawn_all.push((
                    attempt.seq,
                    attempt.at,
                    fb,
                    attempt.translation_x_bits.map(norm_bits),
                ));
            }
            FrameOutcome::Unchanged => {
                if in_window {
                    unchanged = unchanged.saturating_add(1);
                }
            }
            FrameOutcome::Skipped => {
                if in_window {
                    match attempt.skipped {
                        Some(FrameSkip::Timeout) => {
                            skipped_timeout = skipped_timeout.saturating_add(1);
                        }
                        Some(FrameSkip::Covered) => {
                            skipped_covered = skipped_covered.saturating_add(1);
                        }
                        Some(FrameSkip::Surface) => {
                            skipped_surface = skipped_surface.saturating_add(1);
                        }
                        None => {
                            skipped_other = skipped_other.saturating_add(1);
                        }
                    }
                }
            }
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut drawn_all, |a, b| (a.0, a.1) < (b.0, b.1));

    let any_feedback = feedback
        .values()
        .any(|fb| !matches!(fb, PresentFeedback::Unreported));
    let feedback_availability = if any_feedback {
        FeedbackAvailability::Available
    } else {
        FeedbackAvailability::Unavailable
    };

    let mut pre_entry_positive_presents = 0u64;
    let mut post_entry_positive_presents = 0u64;
    let mut post_entry_changed_positive_presents = 0u64;
    let mut last_confirmed_x: Option<u32> = None;
    let mut earliest_fresh: Option<Instant> = None;
    let mut largest_positive_gap_ms: Option<f64> = None;
    let mut has_unknown_between_positives = false;
    let mut prev_pos: Option<(usize, Instant)> = None;

    for &(_seq, at, fb, tx_bits) in &drawn_all {
        if at < start
            && let PresentFeedback::Positive(ts) = fb
            && ts < start
            && let Some(bits) = tx_bits
        {
            last_confirmed_x = Some(bits);
        }
    }

    for (idx, &(_seq, at, fb, tx_bits)) in drawn_all.iter().enumerate() {
        if let PresentFeedback::Positive(ts) = fb {
            if ts >= start && ts < end {
                if at < start {
                    pre_entry_positive_presents = pre_entry_positive_presents.saturating_add(1);
                } else {
                    post_entry_positive_presents = post_entry_positive_presents.saturating_add(1);
                    if at < end
                        && let (Some(prev), Some(x)) = (last_confirmed_x, tx_bits)
                        && x != prev
                    {
                        post_entry_changed_positive_presents =
                            post_entry_changed_positive_presents.saturating_add(1);
                        last_confirmed_x = Some(x);
                    }
                }
            }
            if at >= start {
                earliest_fresh = Some(match earliest_fresh {
                    Some(prev) => prev.min(ts),
                    None => ts,
                });
            }
            if let Some((idx_a, ts_a)) = prev_pos {
                if end > start && ts > start && ts_a < end {
                    let gap_ms = ts.saturating_duration_since(ts_a).as_secs_f64() * 1000.0;
                    largest_positive_gap_ms = Some(match largest_positive_gap_ms {
                        Some(prev) => prev.max(gap_ms),
                        None => gap_ms,
                    });
                    if idx > idx_a + 1 {
                        has_unknown_between_positives = true;
                    }
                }
            }
            prev_pos = Some((idx, ts));
        }
    }

    let first_fresh_present_ms =
        earliest_fresh.map(|ts| ts.saturating_duration_since(start).as_secs_f64() * 1000.0);

    TrialStageSummary {
        nominal_window_ms: window.nominal_duration.as_secs_f64() * 1000.0,
        actual_callback_ms: window.actual_callback_ms(),
        unresolved_stage1,
        worker_samples: worker_count,
        worker_distinct_x,
        worker_evictions,
        drawn,
        unchanged,
        skipped_timeout,
        skipped_covered,
        skipped_surface,
        skipped_other,
        feedback_availability,
        pre_entry_positive_presents,
        post_entry_positive_presents,
        post_entry_changed_positive_presents,
        drawn_none_reported,
        drawn_unreported,
        largest_positive_gap_ms,
        has_unknown_between_positives,
        first_fresh_present_ms,
    }
}

fn median_and_range(mut values: Vec<f64>) -> (Option<f64>, Option<(f64, f64)>, usize) {
    values.retain(|v| v.is_finite());
    let n = values.len();
    if n == 0 {
        return (None, None, 0);
    }
    rune_core::sort::small_sort_unstable_by(&mut values, |a, b| a.total_cmp(b).is_lt());
    let median = if n % 2 == 1 {
        values[n / 2]
    } else {
        0.5 * (values[n / 2 - 1] + values[n / 2])
    };
    (Some(median), Some((values[0], values[n - 1])), n)
}

/// Aggregates a slice of per-trial summaries into exact sorted medians (`f64::total_cmp`),
/// `[min, max]` ranges, totals, and a clean-trial gap median excluding unknown intermediates.
pub fn summarize_arm(trials: &[TrialStageSummary]) -> ArmSummary {
    let mut unresolved_stage1 = 0usize;
    let mut total_worker_samples = 0u64;
    let mut total_worker_distinct_x = 0u64;
    let mut total_worker_evictions = 0u64;
    let mut total_drawn = 0u64;
    let mut drawn_range: Option<(u64, u64)> = None;
    let mut total_unchanged = 0u64;
    let mut total_skipped_timeout = 0u64;
    let mut total_skipped_covered = 0u64;
    let mut total_skipped_surface = 0u64;
    let mut total_skipped_other = 0u64;
    let mut total_pre_entry_positive_presents = 0u64;
    let mut total_post_entry_positive_presents = 0u64;
    let mut total_post_entry_changed_positive_presents = 0u64;
    let mut total_drawn_none_reported = 0u64;
    let mut total_drawn_unreported = 0u64;
    let mut unknown_gap_trials = 0usize;
    let mut has_available = false;

    let mut callbacks = Vec::with_capacity(trials.len());
    let mut gaps = Vec::with_capacity(trials.len());
    let mut clean_gaps = Vec::with_capacity(trials.len());
    let mut fresh = Vec::with_capacity(trials.len());

    for t in trials {
        if t.unresolved_stage1 {
            unresolved_stage1 += 1;
        } else {
            total_worker_samples = total_worker_samples.saturating_add(t.worker_samples);
            total_worker_distinct_x = total_worker_distinct_x.saturating_add(t.worker_distinct_x);
            total_worker_evictions = total_worker_evictions.saturating_add(t.worker_evictions);
        }
        total_drawn = total_drawn.saturating_add(t.drawn);
        drawn_range = Some(match drawn_range {
            Some((lo, hi)) => (lo.min(t.drawn), hi.max(t.drawn)),
            None => (t.drawn, t.drawn),
        });
        total_unchanged = total_unchanged.saturating_add(t.unchanged);
        total_skipped_timeout = total_skipped_timeout.saturating_add(t.skipped_timeout);
        total_skipped_covered = total_skipped_covered.saturating_add(t.skipped_covered);
        total_skipped_surface = total_skipped_surface.saturating_add(t.skipped_surface);
        total_skipped_other = total_skipped_other.saturating_add(t.skipped_other);
        total_pre_entry_positive_presents =
            total_pre_entry_positive_presents.saturating_add(t.pre_entry_positive_presents);
        total_post_entry_positive_presents =
            total_post_entry_positive_presents.saturating_add(t.post_entry_positive_presents);
        total_post_entry_changed_positive_presents = total_post_entry_changed_positive_presents
            .saturating_add(t.post_entry_changed_positive_presents);
        total_drawn_none_reported = total_drawn_none_reported.saturating_add(t.drawn_none_reported);
        total_drawn_unreported = total_drawn_unreported.saturating_add(t.drawn_unreported);
        if t.has_unknown_between_positives {
            unknown_gap_trials += 1;
        }
        if t.feedback_availability == FeedbackAvailability::Available {
            has_available = true;
        }
        callbacks.push(t.actual_callback_ms);
        if let Some(gap) = t.largest_positive_gap_ms {
            gaps.push(gap);
            if !t.has_unknown_between_positives {
                clean_gaps.push(gap);
            }
        }
        if let Some(ms) = t.first_fresh_present_ms {
            fresh.push(ms);
        }
    }

    let (actual_callback_ms_median, actual_callback_ms_range, _) = median_and_range(callbacks);
    let (largest_gap_ms_median, largest_gap_ms_range, _) = median_and_range(gaps);
    let (clean_gap_ms_median, clean_gap_ms_range, clean_gap_trials) = median_and_range(clean_gaps);
    let (first_fresh_present_ms_median, first_fresh_present_ms_range, _) = median_and_range(fresh);

    ArmSummary {
        trials: trials.len(),
        unresolved_stage1,
        total_worker_samples,
        total_worker_distinct_x,
        total_worker_evictions,
        total_drawn,
        drawn_range,
        total_unchanged,
        total_skipped_timeout,
        total_skipped_covered,
        total_skipped_surface,
        total_skipped_other,
        total_pre_entry_positive_presents,
        total_post_entry_positive_presents,
        total_post_entry_changed_positive_presents,
        total_drawn_none_reported,
        total_drawn_unreported,
        unknown_gap_trials,
        actual_callback_ms_median,
        actual_callback_ms_range,
        largest_gap_ms_median,
        largest_gap_ms_range,
        clean_gap_ms_median,
        clean_gap_ms_range,
        clean_gap_trials,
        first_fresh_present_ms_median,
        first_fresh_present_ms_range,
        feedback_availability: if has_available {
            FeedbackAvailability::Available
        } else {
            FeedbackAvailability::Unavailable
        },
    }
}
