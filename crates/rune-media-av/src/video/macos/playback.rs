//! Pure-Rust playback-state classification, seek-completion sequencing, post-seek time floor, and
//! local-video stall recovery for macOS `AVPlayer`.
//!
//! Separated from Objective-C bindings so end-of-item detection, exact seek deferral/retry,
//! pre-anchor timebase clamping, stall nudging/recreation, and retry throttling are verified
//! deterministically across all platforms.

use rune_core::time::Instant;
use std::time::Duration;

/// Minimum interval between re-applying `setRate` when `AVPlayer` unexpectedly drops back to
/// `Paused` (`rate == 0`) before reaching the end of its item.
pub(in crate::video) const RESUME_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// How long a local video `AVPlayer` may stay frozen at one timestamp (with a positive desired
/// rate, no in-flight seek, and no pre-anchor timebase ramp) before nudging it with
/// `playImmediatelyAtRate`.
pub(in crate::video) const STALL_NUDGE_DELAY: Duration = Duration::from_millis(200);

/// How long a local video `AVPlayer` may stay frozen at one timestamp (even after nudging, with
/// no pre-anchor timebase ramp) before tearing it down and recreating a fresh `AVPlayer` on the
/// next pull.
pub(in crate::video) const STALL_RECREATE_DELAY: Duration = Duration::from_millis(650);

/// Maximum wall-clock duration that a monotonically advancing pre-anchor `CMTimebase` countdown
/// (`itemTimeForHostTime:` or lagging `currentTime()` climbing toward the playback anchor) may
/// suppress stall recovery. Covers the 1–3 s CoreMedia post-seek/startup preroll on H.264+AAC
/// clips while still allowing a runaway clock to recover.
pub(in crate::video) const MAX_PREROLL_GRACE: Duration = Duration::from_secs(4);

/// Maximum consecutive in-place `AVPlayer` recreations without real forward advance, bounding
/// recovery on corrupt or unplayable files.
pub(in crate::video) const MAX_STALL_RECREATES: u8 = 2;

/// Minimum forward `currentTime()`, `itemTimeForHostTime:`, or frame PTS movement (seconds)
/// counted as playback or preroll progress.
const STALL_PROGRESS_EPS: f64 = 1e-4;

/// Cumulative forward advance (seconds) past the run's starting timestamp required to reset the
/// consecutive recreate counter back to zero.
const STALL_RESET_ADVANCE: f64 = 0.25;

/// Distinct forward-advancing video frames required to release a [`PlaybackFloor`] early when an
/// exact seek exhausted retries while still drifted from its target (or timed out).
const EARLY_UNLOCK_FRAMES: u8 = 2;

/// Safety cap for an uncompleted local `seekToTime:completionHandler:` in case AVFoundation never
/// runs the completion block.
pub(in crate::video) const SEEK_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);

/// Poll interval returned by `due()` while a paused video waits on an in-flight async seek or an
/// empty non-local playback buffer, avoiding a frame request on every display refresh. `seek_done`
/// still wakes windows immediately when AVFoundation's completion handler runs.
pub(in crate::video) const PAUSED_SEEK_POLL: Duration = Duration::from_millis(250);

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
    Done {
        play_after: Option<f32>,
        /// Authoritative resume floor (`clamped_target` for exact seeks, landed `current` for
        /// coarse `seek_fast` seeks).
        floor: f64,
        /// True when an exact seek ended without converging inside `drift_tol`.
        drifted: bool,
    },
}

/// Information recovered when a stuck [`PendingSeek`] exceeds [`SEEK_SETTLE_TIMEOUT`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::video) struct ExpiredSeek {
    pub(in crate::video) play_after: Option<f32>,
    pub(in crate::video) floor: f64,
    pub(in crate::video) exact: bool,
}

/// Lower bound holding reported `time()` (and any stall-recovery resume position) at a settled
/// seek target or pause-resume timestamp while CoreMedia's item `CMTimebase` ramps through a
/// future-scheduled start anchor (`itemTimeForHostTime:` returning `target - preroll_lead`,
/// including negative values).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::video) struct PlaybackFloor {
    target: f64,
    allow_early_unlock: bool,
    last_pts: Option<f64>,
    forward_frames: u8,
}

impl PlaybackFloor {
    /// Creates a floor for positive finite targets; zero or non-finite targets need no floor.
    pub(in crate::video) fn new(target: f64, allow_early_unlock: bool) -> Option<Self> {
        (target.is_finite() && target > 0.0).then_some(Self {
            target,
            allow_early_unlock,
            last_pts: None,
            forward_frames: 0,
        })
    }

    pub(in crate::video) fn target(self) -> f64 {
        self.target
    }

    /// Records a newly delivered video frame PTS while playing; returns `true` when real forward
    /// video decoding should clear this floor.
    pub(in crate::video) fn note_frame(&mut self, pts: f64) -> bool {
        if !pts.is_finite() {
            return false;
        }
        match self.last_pts {
            None => {
                self.last_pts = Some(pts);
                false
            }
            Some(prev) if pts - prev >= STALL_PROGRESS_EPS => {
                self.last_pts = Some(pts);
                if pts >= self.target {
                    return true;
                }
                if self.allow_early_unlock {
                    self.forward_frames = self.forward_frames.saturating_add(1);
                    return self.forward_frames >= EARLY_UNLOCK_FRAMES;
                }
                false
            }
            Some(_) => false,
        }
    }

    /// Returns `true` once both `itemTimeForHostTime:` and `currentTime()` have caught up to
    /// `target`.
    pub(in crate::video) fn clocks_caught_up(self, raw_time: Option<f64>, current: Option<f64>) -> bool {
        raw_time.is_some_and(|r| r.is_finite() && r >= self.target)
            && current.is_some_and(|c| c.is_finite() && c >= self.target)
    }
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
    let current_valid = current.is_finite();
    let drifted = active.exact
        && finished
        && if current_valid { (clamped - current).abs() > drift_tol } else { clamped > drift_tol };
    if (!finished || drifted) && active.retries < MAX_SEEK_RETRIES {
        active.retries += 1;
        active.started = now;
        return SeekDecision::Retry { seq: active.seq, target: clamped, exact: active.exact };
    }
    let play_after = active.play_after;
    let floor = if active.exact {
        clamped
    } else if current_valid {
        current.max(0.0)
    } else {
        clamped
    };
    let unresolved = active.exact && (!finished || drifted);
    *pending = None;
    SeekDecision::Done { play_after, floor, drifted: unresolved }
}

/// Clears a stuck local `PendingSeek` after [`SEEK_SETTLE_TIMEOUT`] and returns its target and
/// any deferred playback rate so a dropped AVFoundation completion handler cannot stall playback
/// indefinitely or drop the seek target. Non-local clips never expire here because a slow link
/// only delays the completion handler until the target's bytes arrive.
pub(in crate::video) fn expire_pending_seek(
    pending: &mut Option<PendingSeek>,
    is_local: bool,
    now: Instant,
) -> Option<ExpiredSeek> {
    if !is_local {
        return None;
    }
    let expired = pending
        .as_ref()
        .is_some_and(|p| now.saturating_duration_since(p.started) >= SEEK_SETTLE_TIMEOUT);
    if !expired {
        return None;
    }
    pending.take().map(|p| ExpiredSeek {
        play_after: p.play_after,
        floor: if p.target.is_finite() { p.target.max(0.0) } else { 0.0 },
        exact: p.exact,
    })
}

/// Whether an in-flight `Settle::Seeking` should stay alive past `SEEK_PATIENCE`.
///
/// Local clips always keep the timeout. Non-local clips stay seeking while AVFoundation has not
/// yet invoked the seek completion handler, while the active item's playback buffer is still empty
/// (AVFoundation can finish a seek before the target's bytes arrive), or while the player is
/// waiting to play at the specified rate.
pub(in crate::video) fn should_hold_seek(
    is_local: bool,
    has_pending_seek: bool,
    buffer_empty: bool,
    waiting_to_play: bool,
) -> bool {
    !is_local && (has_pending_seek || buffer_empty || waiting_to_play)
}

/// Whether an `AVPlayer` with active play intent is currently waiting on media data.
///
/// Covers an item still loading, `AVPlayerTimeControlStatus::WaitingToPlayAtSpecifiedRate`, and a
/// non-local seek paused in flight while the item's playback buffer is empty (since `seek_to`
/// holds `AVPlayer` paused until the seek completion handler fires).
pub(in crate::video) fn classify_buffering(
    item_loading: bool,
    waiting_to_play: bool,
    is_local: bool,
    has_pending_seek: bool,
    buffer_empty: bool,
) -> bool {
    item_loading || waiting_to_play || (!is_local && has_pending_seek && buffer_empty)
}

/// Next wake deadline for a paused video waiting on a seek. Returns `None` (poll every refresh)
/// once the completion handler has run and bytes are buffered so the decoded frame lands on the
/// next display refresh.
pub(in crate::video) fn paused_seek_due(
    is_local: bool,
    has_pending_seek: bool,
    buffer_empty: bool,
    now: Instant,
) -> Option<Instant> {
    (has_pending_seek || (!is_local && buffer_empty)).then(|| now + PAUSED_SEEK_POLL)
}

/// Whether `Port::frame` should query `AVPlayerItemVideoOutput` with `AVPlayer.currentTime()`
/// instead of `itemTimeForHostTime:`.
///
/// While playing forward, a future-anchored CoreMedia timebase makes `itemTimeForHostTime:`
/// extrapolate behind `currentTime()` (including negative times), so probing `currentTime()`
/// fetches the target frame immediately. While paused, `raw_time` stays untouched unless
/// non-numeric or `<= 0.0` with `current > 0.0`, keeping backward frame steps exact.
pub(in crate::video) fn should_use_current_for_query(
    raw_time: Option<f64>,
    current: Option<f64>,
    playing: bool,
) -> bool {
    let Some(cur) = current.filter(|t| t.is_finite()) else {
        return false;
    };
    match raw_time.filter(|t| t.is_finite()) {
        None => true,
        Some(raw) if raw <= 0.0 && cur > 0.0 => true,
        Some(raw) if playing && raw < cur => true,
        Some(_) => false,
    }
}

/// Selects the non-negative playback position (seconds) returned from `Port::frame`.
///
/// While playing forward, takes the maximum of `raw_time`, `current`, and any active
/// [`PlaybackFloor`] so `time()` holds cleanly on a seek or resume position instead of jumping
/// 1–3 s backwards during CoreMedia preroll (both positive pre-anchor lags and negative-to-zero
/// crossings).
pub(in crate::video) fn resolve_frame_time(
    raw_time: Option<f64>,
    current: Option<f64>,
    playing: bool,
    floor: Option<f64>,
) -> f64 {
    let raw = raw_time.filter(|t| t.is_finite());
    let cur = current.filter(|t| t.is_finite());
    if !playing {
        return match (raw, cur) {
            (Some(r), Some(c)) if r <= 0.0 && c > 0.0 => c,
            (Some(r), _) => r.max(0.0),
            (None, Some(c)) => c.max(0.0),
            (None, None) => 0.0,
        };
    }
    let mut best = 0.0_f64;
    for t in [raw, cur, floor.filter(|t| t.is_finite())].into_iter().flatten() {
        best = best.max(t);
    }
    best
}

/// Computes the resume position preserved across an in-place stall-recovery `AVPlayer` recreation
/// so a lagging `itemTimeForHostTime:` or stale `currentTime()` never re-seeks backwards behind
/// the seek floor, `currentTime()`, or a frame already presented since the last seek/restart.
pub(in crate::video) fn recreate_resume_time(
    control_time: f64,
    current: f64,
    floor: Option<f64>,
    shown_since_seek: Option<f64>,
) -> f64 {
    let mut best = 0.0_f64;
    for candidate in [Some(control_time), Some(current), floor, shown_since_seek] {
        if let Some(t) = candidate.filter(|t| t.is_finite()) {
            best = best.max(t);
        }
    }
    best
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
    /// Signed numeric seconds from `AVPlayerItemVideoOutput.itemTimeForHostTime:` on this pull,
    /// or `None` when non-numeric or unavailable.
    pub(in crate::video) raw_item_time: Option<f64>,
    pub(in crate::video) duration: f64,
    pub(in crate::video) did_play_to_end: bool,
    /// True while native Picture-in-Picture is starting, active, or stopping so unpolled inline
    /// frames or user-paused PiP playback never trigger nudge/recreate recovery.
    pub(in crate::video) pip_active: bool,
    pub(in crate::video) now: Instant,
}

/// Detects silent local-video `AVPlayer` stalls where the player stays frozen at its start or
/// mid-clip timestamp (for instance after a handoff from another video on macOS), while treating
/// strictly forward pre-anchor `CMTimebase` countdowns as healthy preroll up to
/// [`MAX_PREROLL_GRACE`].
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::video) struct StallTracker {
    anchor: Option<(f64, Instant)>,
    run_start: Option<f64>,
    preroll_pos: Option<f64>,
    preroll_since: Option<Instant>,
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
        self.preroll_pos = None;
        self.preroll_since = None;
        self.nudged = false;
    }

    /// Clears the current stretch and recreate budget on an explicit pause.
    pub(in crate::video) fn note_paused(&mut self) {
        self.anchor = None;
        self.run_start = None;
        self.preroll_pos = None;
        self.preroll_since = None;
        self.nudged = false;
        self.recreates = 0;
    }

    /// Suspends the current stretch while a seek is in flight without resetting `recreates`.
    pub(in crate::video) fn note_seek_started(&mut self) {
        self.anchor = None;
        self.run_start = None;
        self.preroll_pos = None;
        self.preroll_since = None;
        self.nudged = false;
    }

    /// Records a newly presented pixel buffer PTS. Only strictly forward movement past the anchor
    /// counts as progress (duplicate frame-0 pushes and pre-target frame jitter do not).
    pub(in crate::video) fn note_frame(&mut self, pts: f64, now: Instant) {
        if !pts.is_finite() {
            return;
        }
        if let Some((anchor_time, _)) = self.anchor
            && pts - anchor_time >= STALL_PROGRESS_EPS
        {
            self.anchor = Some((pts, now));
            self.preroll_pos = None;
            self.preroll_since = None;
            self.nudged = false;
            if self.run_start.is_some_and(|start| pts - start >= STALL_RESET_ADVANCE) {
                self.recreates = 0;
            }
        }
    }

    /// Evaluates the latest playback snapshot and returns whether to nudge or recreate.
    pub(in crate::video) fn observe(&mut self, sample: StallSample) -> StallAction {
        if sample.pip_active {
            self.note_seek_started();
            return StallAction::None;
        }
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
        // Only strict forward progress past `anchor_time` advances the anchor or restores the
        // recreate budget; a backwards drop in `currentTime()` never resets `recreates`.
        if sample.current - anchor_time >= STALL_PROGRESS_EPS {
            self.anchor = Some((sample.current, sample.now));
            self.preroll_pos = None;
            self.preroll_since = None;
            self.nudged = false;
            if self.run_start.is_some_and(|start| sample.current - start >= STALL_RESET_ADVANCE) {
                self.recreates = 0;
            }
            return StallAction::None;
        }
        let scale = 1.0 / f64::from(sample.desired_rate.clamp(0.01, 1.0));
        let nudge_delay = Duration::from_secs_f64(STALL_NUDGE_DELAY.as_secs_f64() * scale);
        let recreate_delay = Duration::from_secs_f64(STALL_RECREATE_DELAY.as_secs_f64() * scale);
        let preroll_cap = MAX_PREROLL_GRACE.max(recreate_delay);

        // When CoreMedia anchors the timebase ahead of the host clock (1–3 s after a seek or
        // startup on H.264+AAC MP4s), `currentTime()` holds constant at `anchor_time` while
        // `itemTimeForHostTime:` (or a lagging `currentTime()`) climbs forward toward
        // `anchor_time`. Treat monotonic pre-anchor ramp progress as alive, bounded by
        // `preroll_cap`, so healthy preroll is never nudged or torn down mid-countdown.
        let ramp = sample
            .raw_item_time
            .filter(|r| r.is_finite() && *r < anchor_time)
            .or_else(|| (sample.current < anchor_time).then_some(sample.current));
        if let Some(pos) = ramp {
            let since = *self.preroll_since.get_or_insert(sample.now);
            if sample.now.saturating_duration_since(since) < preroll_cap {
                match self.preroll_pos {
                    None => {
                        self.preroll_pos = Some(pos);
                    }
                    Some(prev) if pos - prev >= STALL_PROGRESS_EPS => {
                        self.preroll_pos = Some(pos);
                        self.anchor = Some((anchor_time, sample.now));
                        self.nudged = false;
                        return StallAction::None;
                    }
                    Some(prev) if pos < prev => {
                        self.preroll_pos = Some(pos);
                    }
                    Some(_) => {}
                }
            }
        } else {
            self.preroll_pos = None;
            self.preroll_since = None;
        }

        let elapsed = sample.now.saturating_duration_since(anchor_at);
        if elapsed >= recreate_delay && self.recreates < MAX_STALL_RECREATES {
            self.recreates += 1;
            self.anchor = None;
            self.preroll_pos = None;
            self.preroll_since = None;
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

/// Minimum finite clip duration (seconds) eligible for `AVPlayerLooper`. Guards against
/// AVFoundation's `NSInvalidArgumentException` on zero-duration templates, indefinite live
/// streams, and degenerate ultra-short clips that would spawn many replicas.
pub(in crate::video) const MIN_LOOPER_DURATION: f64 = 0.05;

/// Whether a ready item's asset and item durations (with non-finite `CMTime` mapped to `0.0`) are
/// safe to pass to `AVPlayerLooper`.
pub(in crate::video) fn can_use_native_looper(asset_duration: f64, item_duration: f64) -> bool {
    asset_duration.is_finite()
        && asset_duration > MIN_LOOPER_DURATION
        && (item_duration <= 0.0 || (item_duration.is_finite() && item_duration > MIN_LOOPER_DURATION))
}

/// Whether `AVPlayerLooper` should be attached immediately during `reconcile` (before playback
/// starts from zero) rather than deferred until the next `restart()` so toggling `set_looping`
/// mid-playback never interrupts the current pass.
pub(in crate::video) fn should_attach_looper_now(
    want_looping: bool,
    already_active: bool,
    looper_failed: bool,
    desired_rate: f32,
    has_pending_seek: bool,
    current: f64,
) -> bool {
    want_looping
        && !already_active
        && !looper_failed
        && desired_rate <= 0.0
        && !has_pending_seek
        && (!current.is_finite() || current <= 1e-3)
}

/// Advances the tracked `(active_item_addr, loop_count)` cursor for an `AVPlayerLooper`, returning
/// `true` once per observed loop wrap. Projects `prev_count` forward on a replica pointer change so
/// a `loopCount` update arriving one frame later does not report the same seam twice.
pub(in crate::video) fn advance_loop_cursor(
    prev_item: &mut usize,
    prev_count: &mut isize,
    cur_item: usize,
    cur_count: isize,
) -> bool {
    let item_changed = *prev_item != 0 && cur_item != 0 && cur_item != *prev_item;
    let count_advanced = cur_count > *prev_count;
    if cur_item != 0 {
        *prev_item = cur_item;
    }
    if item_changed {
        *prev_count = cur_count.max(prev_count.saturating_add(1));
    } else if count_advanced {
        *prev_count = cur_count;
    }
    item_changed || count_advanced
}

#[cfg(test)]
#[path = "buffering_tests.rs"]
mod buffering_tests;
#[cfg(test)]
#[path = "looper_tests.rs"]
mod looper_tests;
#[cfg(test)]
#[path = "playback_tests.rs"]
mod tests;
