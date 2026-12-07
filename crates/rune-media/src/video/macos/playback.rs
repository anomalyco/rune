//! Pure-Rust playback-state classification, seek-completion sequencing, and local-video stall
//! recovery for macOS `AVPlayer`.
//!
//! Separated from Objective-C bindings so end-of-item detection, exact seek deferral/retry, stall
//! nudging/recreation, and retry throttling are verified deterministically across all platforms.

use rune_core::time::Instant;
use std::time::Duration;

/// Minimum interval between re-applying `setRate` when `AVPlayer` unexpectedly drops back to
/// `Paused` (`rate == 0`) before reaching the end of its item.
pub(in crate::video) const RESUME_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// How long a local video `AVPlayer` may stay frozen at one timestamp (with a positive desired
/// rate and no in-flight seek) before nudging it with `playImmediatelyAtRate`.
pub(in crate::video) const STALL_NUDGE_DELAY: Duration = Duration::from_millis(200);

/// How long a local video `AVPlayer` may stay frozen at one timestamp (even after nudging) before
/// tearing it down and recreating a fresh `AVPlayer` on the next pull.
pub(in crate::video) const STALL_RECREATE_DELAY: Duration = Duration::from_millis(450);

/// Maximum consecutive in-place `AVPlayer` recreations without real forward advance, bounding
/// recovery on corrupt or unplayable files.
pub(in crate::video) const MAX_STALL_RECREATES: u8 = 2;

/// Minimum `currentTime()` or frame PTS movement (seconds) counted as playback progress.
const STALL_PROGRESS_EPS: f64 = 1e-4;

/// Cumulative advance (seconds) past the run's starting timestamp required to reset the
/// consecutive recreate counter back to zero.
const STALL_RESET_ADVANCE: f64 = 0.25;

/// Safety cap for an uncompleted `seekToTime:completionHandler:` in case AVFoundation never runs
/// the completion block.
pub(in crate::video) const SEEK_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum retries for a seek interrupted by AVFoundation (`finished == false`) or an exact seek
/// whose landed `currentTime()` drifted past tolerance.
pub(in crate::video) const MAX_SEEK_RETRIES: u8 = 3;

/// Minimum drift tolerance (seconds) when verifying an exact seek's landed `currentTime()`.
const EXACT_SEEK_DRIFT_MIN: f64 = 0.05;

/// Maximum clip length (seconds) for which an `AVPlayerItemDidPlayToEndTimeNotification` with
/// `current == 0.0` is accepted as a genuine end rather than a stale notification arriving right
/// after a loop restart seek back to zero.
const SHORT_CLIP_END_SECS: f64 = 0.1;

/// How an `AVPlayer` snapshot is interpreted while the state machine expects a positive rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::video) enum PlaybackCheck {
    /// Advancing normally, or buffering (`AVPlayerTimeControlStatusWaitingToPlayAtSpecifiedRate`).
    Running,
    /// Reached the end of the item (`AVPlayerItemDidPlayToEndTimeNotification` or paused at end).
    Ended,
    /// `AVPlayer` dropped to `Paused` (`rate == 0`) before reaching the end of the item; re-apply
    /// the desired rate without seeking back to zero.
    Resume,
}

/// Classifies an `AVPlayer` snapshot while the clip's stage expects playback to be running.
pub(in crate::video) fn classify_playback(
    waiting: bool,
    paused: bool,
    rate: f32,
    did_play_to_end: bool,
    current: f64,
    duration: f64,
) -> PlaybackCheck {
    if waiting {
        return PlaybackCheck::Running;
    }
    if !paused || rate != 0.0 {
        return PlaybackCheck::Running;
    }
    let valid_end_notice = did_play_to_end
        && (current > 0.0 || (0.0..=SHORT_CLIP_END_SECS).contains(&duration));
    if valid_end_notice || near_clip_end(current, duration) {
        PlaybackCheck::Ended
    } else {
        PlaybackCheck::Resume
    }
}

/// Whether `current` sits close enough to a positive `duration` that a `Paused` (`rate == 0`)
/// player without an end notification yet counts as having reached the end rather than stalling
/// at startup or mid-clip. Always `false` at `current <= 0.0`.
pub(in crate::video) fn near_clip_end(current: f64, duration: f64) -> bool {
    if !current.is_finite() || !duration.is_finite() || duration <= 0.0 || current <= 0.0 {
        return false;
    }
    let threshold = (duration - 0.1).max(duration * 0.9);
    current >= threshold
}

/// Whether enough time has elapsed since `last_resume` to re-issue `setRate`.
pub(in crate::video) fn resume_due(last_resume: Option<Instant>, now: Instant) -> bool {
    last_resume.is_none_or(|prev| now.saturating_duration_since(prev) >= RESUME_RETRY_INTERVAL)
}

/// In-flight `AVPlayer` seek sequenced through `seekToTime:toleranceBefore:toleranceAfter:completionHandler:`
/// so playback starts only once the target position lands and pre-seek frames (such as frame 0 on
/// a freshly created `AVPlayer`) cannot prematurely clear `Settle::Seeking` or clobber `time()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::video) struct PendingSeek {
    pub(in crate::video) seq: u64,
    pub(in crate::video) target: f64,
    pub(in crate::video) exact: bool,
    pub(in crate::video) started: Instant,
    /// Deferred positive rate to start once the seek completes.
    pub(in crate::video) play_after: Option<f32>,
    /// Number of retries already issued after cancellation or exact-seek drift.
    pub(in crate::video) retries: u8,
}

/// Outcome of handling a `seekToTime:completionHandler:` callback.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::video) enum SeekDecision {
    /// Callback belongs to a superseded or cancelled seek.
    Ignore,
    /// AVFoundation interrupted the active seek or landed short on an exact seek; re-issue it.
    Retry { seq: u64, target: f64, exact: bool },
    /// Seek finished cleanly (or exhausted retries); start playback at `play_after` if set.
    Done { play_after: Option<f32> },
}

/// Evaluates a `seekToTime:completionHandler:` result against the currently tracked seek.
pub(in crate::video) fn resolve_seek_done(
    pending: &mut Option<PendingSeek>,
    seq: u64,
    finished: bool,
    current: f64,
    duration: f64,
    frame_duration: Option<f64>,
    now: Instant,
) -> SeekDecision {
    let Some(active) = pending.as_mut() else {
        return SeekDecision::Ignore;
    };
    if active.seq != seq {
        return SeekDecision::Ignore;
    }
    let clamped = if duration.is_finite() && duration > 0.0 {
        active.target.clamp(0.0, duration)
    } else {
        active.target.max(0.0)
    };
    let drift_tol = frame_duration
        .filter(|f| f.is_finite() && *f > 0.0)
        .unwrap_or(0.0)
        .max(EXACT_SEEK_DRIFT_MIN);
    let drifted = active.exact && finished && current.is_finite() && (clamped - current).abs() > drift_tol;
    if (!finished || drifted) && active.retries < MAX_SEEK_RETRIES {
        active.retries += 1;
        active.started = now;
        return SeekDecision::Retry { seq: active.seq, target: clamped, exact: active.exact };
    }
    let play_after = active.play_after;
    *pending = None;
    SeekDecision::Done { play_after }
}

/// Clears a stuck `PendingSeek` after [`SEEK_SETTLE_TIMEOUT`] and returns any deferred playback
/// rate so a dropped AVFoundation completion handler cannot stall playback indefinitely.
pub(in crate::video) fn expire_pending_seek(pending: &mut Option<PendingSeek>, now: Instant) -> Option<f32> {
    let expired = pending
        .as_ref()
        .is_some_and(|p| now.saturating_duration_since(p.started) >= SEEK_SETTLE_TIMEOUT);
    if !expired {
        return None;
    }
    pending.take().and_then(|p| p.play_after)
}

/// Recovery step requested by [`StallTracker`] when a local video `AVPlayer` fails to advance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::video) enum StallAction {
    None,
    /// Re-apply `playImmediatelyAtRate` without tearing down the player.
    Nudge,
    /// Tear down the wedged `AVPlayer` and rebuild it on the next display-link pull.
    Recreate,
}

/// Inputs sampled on one turn for [`StallTracker::observe`].
#[derive(Clone, Copy, Debug)]
pub(in crate::video) struct StallSample {
    pub(in crate::video) is_local_video: bool,
    pub(in crate::video) desired_rate: f32,
    pub(in crate::video) current: f64,
    pub(in crate::video) duration: f64,
    pub(in crate::video) did_play_to_end: bool,
    pub(in crate::video) now: Instant,
}

/// Detects silent local-video `AVPlayer` stalls where the player reports `Playing`,
/// `WaitingToPlayAtSpecifiedRate`, or `Paused` while `currentTime()` stays frozen at its start or
/// mid-clip timestamp (for instance after a handoff from another video on macOS).
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::video) struct StallTracker {
    anchor: Option<(f64, Instant)>,
    run_start: Option<f64>,
    nudged: bool,
    recreates: u8,
}

impl StallTracker {
    pub(in crate::video) fn recreates(self) -> u8 {
        self.recreates
    }

    pub(in crate::video) fn set_recreates(&mut self, count: u8) {
        self.recreates = count.min(MAX_STALL_RECREATES);
    }

    /// Starts (or restarts) tracking a live playback run from `current` at `now`.
    pub(in crate::video) fn note_start(&mut self, current: f64, now: Instant) {
        let pos = if current.is_finite() { current.max(0.0) } else { 0.0 };
        self.anchor = Some((pos, now));
        self.run_start = Some(pos);
        self.nudged = false;
    }

    /// Clears the current stretch and recreate budget on an explicit pause.
    pub(in crate::video) fn note_paused(&mut self) {
        self.anchor = None;
        self.run_start = None;
        self.nudged = false;
        self.recreates = 0;
    }

    /// Suspends the current stretch while a seek is in flight without resetting `recreates`.
    pub(in crate::video) fn note_seek_started(&mut self) {
        self.anchor = None;
        self.nudged = false;
    }

    /// Records a newly presented pixel buffer PTS. Duplicate re-emissions at the same timestamp
    /// (such as frame 0) do not count as progress.
    pub(in crate::video) fn note_frame(&mut self, pts: f64, now: Instant) {
        if !pts.is_finite() {
            return;
        }
        if let Some((anchor_time, _)) = self.anchor
            && (pts - anchor_time).abs() >= STALL_PROGRESS_EPS
        {
            self.anchor = Some((pts, now));
            self.nudged = false;
            if self.run_start.is_some_and(|start| (pts - start).abs() >= STALL_RESET_ADVANCE) {
                self.recreates = 0;
            }
        }
    }

    /// Evaluates the latest playback snapshot and returns whether to nudge or recreate.
    pub(in crate::video) fn observe(&mut self, sample: StallSample) -> StallAction {
        if !sample.is_local_video
            || sample.desired_rate <= 0.0
            || !sample.current.is_finite()
            || sample.did_play_to_end
            || near_clip_end(sample.current, sample.duration)
            || (sample.duration.is_finite() && sample.duration > 0.0 && sample.duration <= SHORT_CLIP_END_SECS)
        {
            return StallAction::None;
        }
        let Some((anchor_time, anchor_at)) = self.anchor else {
            self.note_start(sample.current, sample.now);
            return StallAction::None;
        };
        if (sample.current - anchor_time).abs() >= STALL_PROGRESS_EPS {
            self.anchor = Some((sample.current, sample.now));
            self.nudged = false;
            if self.run_start.is_some_and(|start| (sample.current - start).abs() >= STALL_RESET_ADVANCE) {
                self.recreates = 0;
            }
            return StallAction::None;
        }
        let scale = 1.0 / f64::from(sample.desired_rate.clamp(0.01, 1.0));
        let nudge_delay = Duration::from_secs_f64(STALL_NUDGE_DELAY.as_secs_f64() * scale);
        let recreate_delay = Duration::from_secs_f64(STALL_RECREATE_DELAY.as_secs_f64() * scale);
        let elapsed = sample.now.saturating_duration_since(anchor_at);
        if elapsed >= recreate_delay && self.recreates < MAX_STALL_RECREATES {
            self.recreates += 1;
            self.anchor = None;
            self.nudged = false;
            return StallAction::Recreate;
        }
        if !self.nudged && elapsed >= nudge_delay {
            self.nudged = true;
            return StallAction::Nudge;
        }
        StallAction::None
    }
}

#[cfg(test)]
#[path = "playback_tests.rs"]
mod tests;
