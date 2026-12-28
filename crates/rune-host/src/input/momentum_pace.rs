//! Display-aligned resampling queue for OS-supplied trackpad momentum scroll reports.
//!
//! On macOS, AppKit emits `NSEvent` momentum reports (`momentumPhase != None`) at roughly
//! 120 Hz (or 60 Hz on some 60 Hz setups), but asynchronously with respect to the display link
//! and with several milliseconds of timestamp jitter and delivery latency. Dispatching each
//! report as it arrives causes some frames to move twice and the next frame to move by zero.
//!
//! [`MomentumPacer`] buffers **only** post-lift momentum reports (`momentum == Some(true)`) on
//! 60 Hz and 120 Hz displays, straightens their timestamps onto a uniform cadence with a gentle
//! phase-lock, ramps in a short playback lag (`step + ~5.7 ms`, i.e. 14 ms at 120 Hz) so the
//! first frame after finger lift never stalls, and emits the exact portion of movement
//! belonging to each display-link frame. Direct finger-contact events never enter this queue.
//!
//! Every accepted delta is delivered once, in order, and with the same total sum across a
//! normal glide (or [`MomentumPacer::flush`]). Only explicit cancellation or interruption
//! ([`MomentumPacer::cancel`] / [`MomentumPacer::stop_if_draining`]) discards unshown tail
//! deltas so touching down to catch a glide stops where the user sees it.

use std::collections::VecDeque;
use std::time::Duration;

use crate::GesturePhase;
use crate::time::Instant;

/// Lower bound for the 120 Hz refresh-period band (~133 Hz).
const MIN_120_HZ_PERIOD: Duration = Duration::from_micros(7_500);
/// Upper bound for the 120 Hz refresh-period band (~109 Hz).
const MAX_120_HZ_PERIOD: Duration = Duration::from_micros(9_200);
/// Lower bound for the 60 Hz refresh-period band (~67 Hz).
const MIN_60_HZ_PERIOD: Duration = Duration::from_micros(15_000);
/// Upper bound for the 60 Hz refresh-period band (~54 Hz).
const MAX_60_HZ_PERIOD: Duration = Duration::from_micros(18_400);

/// Extra playback cushion beyond one nominal report step to absorb AppKit delivery jitter
/// (1.3 ms median, ~5.5 ms p95). Gives 14.0 ms total lag for 120 Hz reports and 22.3 ms for
/// 60 Hz reports.
const DELIVERY_MARGIN_S: f64 = 0.005_667;

/// Fraction of each frame's `dt` consumed while ramping playback lag up to `target_lag_s`.
/// Holding back 15% per frame builds the 14 ms cushion smoothly without freezing frame 0.
const RAMP_RATE: f64 = 0.85;

/// Phase-lock gain pulling straightened report end times toward raw `NSEvent` timestamps.
/// Small enough to suppress ±5 ms per-report jitter while still tracking slow clock drift.
const PLL_ALPHA: f64 = 0.05;

/// Minimum straightened segment width as a fraction of `step_s`, preventing collapse when
/// two reports share a timestamp or carry negative jitter.
const MIN_STEP_FRAC: f64 = 0.5;

/// Inter-report gap (as a multiple of `step_s`) above which a report is treated as following
/// a real gap rather than timestamp jitter.
const GAP_FACTOR: f64 = 1.75;

/// Largest gap across which a single report is stretched; longer stalls anchor the report at
/// `[t - step_s, t]` instead of smearing one delta across the whole stall.
const MAX_SMEAR_GAP_S: f64 = 0.050;

/// On a 60 Hz display, a second report arriving within `[0.25, 0.72) * frame_period` switches
/// the nominal report cadence to half the frame period (120 Hz AppKit reports on a 60 Hz screen).
const HALF_CADENCE_MIN: f64 = 0.25;
const HALF_CADENCE_MAX: f64 = 0.72;

/// Maximum accepted age of an event's OS timestamp relative to when the host heard it.
const MAX_STAMP_AGE: Duration = Duration::from_millis(100);

/// Hard cap on buffered segments; overflow coalesces the two oldest segments without losing delta.
const MAX_SEGMENTS: usize = 64;

/// Returns `true` when `period` falls in the 60 Hz or 120 Hz display-refresh bands supported
/// by [`MomentumPacer`].
#[inline]
#[doc(hidden)]
pub fn supports_refresh_period(period: Duration) -> bool {
    (MIN_120_HZ_PERIOD..=MAX_120_HZ_PERIOD).contains(&period) || is_60_hz_period(period)
}

#[inline]
fn is_60_hz_period(period: Duration) -> bool {
    (MIN_60_HZ_PERIOD..=MAX_60_HZ_PERIOD).contains(&period)
}

/// One incoming OS momentum scroll report (physical pixels).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct MomentumReport<M> {
    #[doc(hidden)]
    pub dx: f64,
    #[doc(hidden)]
    pub dy: f64,
    #[doc(hidden)]
    pub phase: GesturePhase,
    #[doc(hidden)]
    pub cancelled: bool,
    /// OS-reported event timestamp (e.g. `NSEvent.timestamp`), clamped against `heard`.
    #[doc(hidden)]
    pub stamped: Instant,
    /// Host monotonic time when the report was received.
    #[doc(hidden)]
    pub heard: Instant,
    #[doc(hidden)]
    pub meta: M,
}

/// One resampled momentum scroll step ready to dispatch into the runtime.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct PacedStep<M> {
    #[doc(hidden)]
    pub dx: f64,
    #[doc(hidden)]
    pub dy: f64,
    #[doc(hidden)]
    pub phase: GesturePhase,
    #[doc(hidden)]
    pub cancelled: bool,
    #[doc(hidden)]
    pub stamped: Instant,
    #[doc(hidden)]
    pub meta: M,
}

/// Zero-allocation list of at most two [`PacedStep`]s (a delta step and an optional `Ended`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct PacedSteps<M> {
    items: [Option<PacedStep<M>>; 2],
}

impl<M> Default for PacedSteps<M> {
    fn default() -> Self {
        Self {
            items: [None, None],
        }
    }
}

impl<M> PacedSteps<M> {
    #[inline]
    #[doc(hidden)]
    pub const fn empty() -> Self {
        Self {
            items: [None, None],
        }
    }

    #[inline]
    #[doc(hidden)]
    pub const fn is_empty(&self) -> bool {
        self.items[0].is_none() && self.items[1].is_none()
    }

    #[inline]
    fn push(&mut self, step: PacedStep<M>) {
        if self.items[0].is_none() {
            self.items[0] = Some(step);
        } else if self.items[1].is_none() {
            self.items[1] = Some(step);
        }
    }
}

impl<M> IntoIterator for PacedSteps<M> {
    type Item = PacedStep<M>;
    type IntoIter = std::iter::Flatten<std::array::IntoIter<Option<PacedStep<M>>, 2>>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter().flatten()
    }
}

/// Result of handing a [`MomentumReport`] to [`MomentumPacer::push`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub enum PushOutcome<M> {
    /// The report was consumed by the pacer. Dispatch any immediate steps (e.g. a flushed prior
    /// run or an immediately closed empty `Ended`) right away.
    Queued(PacedSteps<M>),
    /// The report was not queued (e.g. `Moved`/`Ended` while idle). Dispatch any flushed steps
    /// first, then dispatch the incoming report synchronously.
    Passthrough(PacedSteps<M>),
}

#[derive(Clone, Copy, Debug)]
struct Segment {
    start_s: f64,
    end_s: f64,
    dx: f64,
    dy: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunPhase {
    /// Receiving momentum reports; `Ended` has not arrived yet.
    Open { began_sent: bool },
    /// Normal `Ended` arrived; draining remaining buffered segments before emitting `Ended`.
    Draining { began_sent: bool },
}

impl RunPhase {
    #[inline]
    const fn began_sent(self) -> bool {
        match self {
            Self::Open { began_sent } | Self::Draining { began_sent } => began_sent,
        }
    }

    #[inline]
    fn mark_began_sent(&mut self) {
        *self = match *self {
            Self::Open { .. } => Self::Open { began_sent: true },
            Self::Draining { .. } => Self::Draining { began_sent: true },
        };
    }
}

#[derive(Debug)]
struct Glide<M> {
    phase: RunPhase,
    origin: Instant,
    step_s: f64,
    cadence_locked: bool,
    last_end_s: f64,
    cursor_s: f64,
    last_frame_s: Option<f64>,
    last_stamped: Instant,
    meta: M,
    segments: VecDeque<Segment>,
}

impl<M: Copy> Glide<M> {
    fn new(report: MomentumReport<M>, stamped: Instant, frame_period: Duration) -> Self {
        let step_s = frame_period.as_secs_f64();
        let mut segments = VecDeque::with_capacity(8);
        let has_delta = report.dx != 0.0 || report.dy != 0.0;
        let cursor_s = if has_delta {
            segments.push_back(Segment {
                start_s: -step_s,
                end_s: 0.0,
                dx: report.dx,
                dy: report.dy,
            });
            -step_s
        } else {
            0.0
        };
        Self {
            phase: RunPhase::Open { began_sent: false },
            origin: stamped,
            step_s,
            cadence_locked: !is_60_hz_period(frame_period),
            last_end_s: 0.0,
            cursor_s,
            last_frame_s: None,
            last_stamped: stamped,
            meta: report.meta,
            segments,
        }
    }

    fn append(&mut self, dx: f64, dy: f64, stamped: Instant, meta: M) {
        self.last_stamped = stamped;
        self.meta = meta;
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        let t = signed_secs(stamped, self.origin);
        let raw_dt = t - self.last_end_s;
        if !self.cadence_locked {
            self.cadence_locked = true;
            if raw_dt >= HALF_CADENCE_MIN * self.step_s && raw_dt < HALF_CADENCE_MAX * self.step_s {
                let old_step = self.step_s;
                let new_step = old_step * 0.5;
                self.step_s = new_step;
                // If the opening segment has not been sampled yet, tighten its span to match the
                // detected 120 Hz report cadence.
                if self.segments.len() == 1
                    && (self.cursor_s + old_step).abs() <= f64::EPSILON * 4.0
                    && let Some(first) = self.segments.front_mut()
                    && (first.start_s + old_step).abs() <= f64::EPSILON * 4.0
                {
                    first.start_s = -new_step;
                    self.cursor_s = -new_step;
                }
            }
        }
        let expected = self.last_end_s + self.step_s;
        let (start_s, end_s) = if raw_dt > GAP_FACTOR * self.step_s {
            let start = if raw_dt > MAX_SMEAR_GAP_S {
                t - self.step_s
            } else {
                self.last_end_s
            };
            (start, t)
        } else {
            let err = t - expected;
            let end = (expected + PLL_ALPHA * err).max(self.last_end_s + MIN_STEP_FRAC * self.step_s);
            (self.last_end_s, end)
        };
        if self.segments.is_empty() && start_s > self.cursor_s {
            self.cursor_s = start_s;
        }
        self.last_end_s = end_s;
        if self.segments.len() >= MAX_SEGMENTS
            && let Some(oldest) = self.segments.pop_front()
            && let Some(next) = self.segments.front_mut()
        {
            next.start_s = oldest.start_s;
            next.dx += oldest.dx;
            next.dy += oldest.dy;
        }
        self.segments.push_back(Segment {
            start_s,
            end_s,
            dx,
            dy,
        });
    }

    fn consume_until(&mut self, until_s: f64) -> (f64, f64) {
        let mut dx = 0.0;
        let mut dy = 0.0;
        while let Some(front) = self.segments.front_mut() {
            if until_s <= front.start_s {
                break;
            }
            let span = front.end_s - front.start_s;
            if until_s >= front.end_s || span <= 0.0 {
                dx += front.dx;
                dy += front.dy;
                self.cursor_s = front.end_s;
                let _ = self.segments.pop_front();
            } else {
                let frac = ((until_s - front.start_s) / span).clamp(0.0, 1.0);
                let take_x = front.dx * frac;
                let take_y = front.dy * frac;
                dx += take_x;
                dy += take_y;
                front.dx -= take_x;
                front.dy -= take_y;
                front.start_s = until_s;
                self.cursor_s = until_s;
                break;
            }
        }
        (dx, dy)
    }

    fn take_all_delta(&mut self) -> (f64, f64) {
        let mut dx = 0.0;
        let mut dy = 0.0;
        while let Some(seg) = self.segments.pop_front() {
            dx += seg.dx;
            dy += seg.dy;
            self.cursor_s = seg.end_s;
        }
        (dx, dy)
    }

    fn step(&self, dx: f64, dy: f64, phase: GesturePhase, cancelled: bool) -> PacedStep<M> {
        PacedStep {
            dx,
            dy,
            phase,
            cancelled,
            stamped: self.last_stamped,
            meta: self.meta,
        }
    }

    fn next_delta_phase(&mut self) -> GesturePhase {
        if self.phase.began_sent() {
            GesturePhase::Moved
        } else {
            self.phase.mark_began_sent();
            GesturePhase::Began
        }
    }
}

#[derive(Debug, Default)]
enum State<M> {
    #[default]
    Idle,
    Active(Glide<M>),
}

/// Per-window resampling queue for OS-supplied trackpad momentum reports.
#[derive(Debug)]
#[doc(hidden)]
pub struct MomentumPacer<M> {
    state: State<M>,
}

impl<M> Default for MomentumPacer<M> {
    fn default() -> Self {
        Self { state: State::Idle }
    }
}

impl<M: Copy> MomentumPacer<M> {
    /// Returns `true` while a paced momentum glide is in progress (either open or draining).
    #[inline]
    #[doc(hidden)]
    pub const fn is_active(&self) -> bool {
        matches!(self.state, State::Active(_))
    }

    /// Returns `true` when buffered delta, an unsent `Began`, or an unsent `Ended` still needs
    /// to be delivered on a frame.
    #[inline]
    #[doc(hidden)]
    pub fn has_pending(&self) -> bool {
        match &self.state {
            State::Idle => false,
            State::Active(g) => {
                !g.segments.is_empty()
                    || !g.phase.began_sent()
                    || matches!(g.phase, RunPhase::Draining { .. })
            }
        }
    }

    /// Feeds one OS momentum report (`momentum == Some(true)`) into the pacer.
    ///
    /// Callers should only pass finite `PixelDelta` reports while [`supports_refresh_period`] is
    /// true for `frame_period`.
    #[doc(hidden)]
    pub fn push(&mut self, report: MomentumReport<M>, frame_period: Duration) -> PushOutcome<M> {
        let stamped = clamp_stamp(report.stamped, report.heard);
        match report.phase {
            GesturePhase::Began => {
                let immediate = self.flush();
                self.state = State::Active(Glide::new(report, stamped, frame_period));
                PushOutcome::Queued(immediate)
            }
            GesturePhase::Moved => match &mut self.state {
                State::Idle => PushOutcome::Passthrough(PacedSteps::empty()),
                State::Active(g) if matches!(g.phase, RunPhase::Open { .. }) => {
                    g.append(report.dx, report.dy, stamped, report.meta);
                    PushOutcome::Queued(PacedSteps::empty())
                }
                State::Active(_) => PushOutcome::Passthrough(self.flush()),
            },
            GesturePhase::Ended if report.cancelled => {
                if !self.is_active() {
                    return PushOutcome::Passthrough(PacedSteps::empty());
                }
                if let State::Active(g) = &mut self.state {
                    g.last_stamped = stamped;
                    g.meta = report.meta;
                }
                PushOutcome::Queued(self.cancel())
            }
            GesturePhase::Ended => {
                let State::Active(g) = &mut self.state else {
                    return PushOutcome::Passthrough(PacedSteps::empty());
                };
                g.append(report.dx, report.dy, stamped, report.meta);
                g.phase = RunPhase::Draining {
                    began_sent: g.phase.began_sent(),
                };
                if g.segments.is_empty() {
                    let mut out = PacedSteps::empty();
                    if !g.phase.began_sent() {
                        out.push(g.step(0.0, 0.0, GesturePhase::Began, false));
                    }
                    out.push(g.step(0.0, 0.0, GesturePhase::Ended, false));
                    self.state = State::Idle;
                    PushOutcome::Queued(out)
                } else {
                    PushOutcome::Queued(PacedSteps::empty())
                }
            }
        }
    }

    /// Samples the movement belonging to the frame starting at `frame_time` (typically
    /// `display_link_target - frame_period`, or `now` when unpaced).
    #[doc(hidden)]
    pub fn take_frame(&mut self, frame_time: Instant, frame_period: Duration) -> PacedSteps<M> {
        let State::Active(g) = &mut self.state else {
            return PacedSteps::empty();
        };
        let frame_s = signed_secs(frame_time, g.origin);
        let period_s = frame_period.as_secs_f64();
        let dt = match g.last_frame_s {
            Some(prev) => {
                g.last_frame_s = Some(prev.max(frame_s));
                (frame_s - prev).max(0.0)
            }
            None => {
                g.last_frame_s = Some(frame_s);
                period_s
            }
        };
        let target_lag_s = g.step_s + DELIVERY_MARGIN_S;
        let target_until = frame_s - target_lag_s;
        let until_s = if g.cursor_s > target_until - dt {
            target_until.max(g.cursor_s + RAMP_RATE * dt)
        } else {
            target_until
        };
        let (dx, dy) = g.consume_until(until_s);
        let mut out = PacedSteps::empty();
        if dx != 0.0 || dy != 0.0 {
            let phase = g.next_delta_phase();
            out.push(g.step(dx, dy, phase, false));
        } else if !g.phase.began_sent() && g.segments.is_empty() {
            g.phase.mark_began_sent();
            out.push(g.step(0.0, 0.0, GesturePhase::Began, false));
        }
        if matches!(g.phase, RunPhase::Draining { .. }) && g.segments.is_empty() {
            if !g.phase.began_sent() {
                g.phase.mark_began_sent();
                out.push(g.step(0.0, 0.0, GesturePhase::Began, false));
            }
            out.push(g.step(0.0, 0.0, GesturePhase::Ended, false));
            self.state = State::Idle;
        }
        out
    }

    /// Immediately emits all remaining buffered delta (preserving exact total sum) and resets to
    /// idle. Emits `Ended` only if the OS had already delivered `Ended`; an open glide stays open
    /// so later `Moved`/`Ended` reports pass straight through in order.
    #[doc(hidden)]
    pub fn flush(&mut self) -> PacedSteps<M> {
        let State::Active(mut g) = std::mem::take(&mut self.state) else {
            return PacedSteps::empty();
        };
        let (dx, dy) = g.take_all_delta();
        let mut out = PacedSteps::empty();
        if dx != 0.0 || dy != 0.0 || !g.phase.began_sent() {
            let phase = g.next_delta_phase();
            out.push(g.step(dx, dy, phase, false));
        }
        if matches!(g.phase, RunPhase::Draining { .. }) {
            out.push(g.step(0.0, 0.0, GesturePhase::Ended, false));
        }
        out
    }

    /// Discards any unshown buffered tail (e.g. when the user touches down to catch a glide or
    /// AppKit cancels momentum) and closes the runtime gesture if `Began` was already emitted.
    #[doc(hidden)]
    pub fn cancel(&mut self) -> PacedSteps<M> {
        let State::Active(g) = std::mem::take(&mut self.state) else {
            return PacedSteps::empty();
        };
        let mut out = PacedSteps::empty();
        if g.phase.began_sent() {
            let cancelled = matches!(g.phase, RunPhase::Open { .. });
            out.push(g.step(0.0, 0.0, GesturePhase::Ended, cancelled));
        }
        out
    }

    /// Discards the unshown tail only when the OS has already ended momentum and the queue is
    /// draining (e.g. on a mouse button press so the click lands on what is currently on screen).
    #[doc(hidden)]
    pub fn stop_if_draining(&mut self) -> PacedSteps<M> {
        if matches!(
            &self.state,
            State::Active(g) if matches!(g.phase, RunPhase::Draining { .. })
        ) {
            self.cancel()
        } else {
            PacedSteps::empty()
        }
    }
}

#[inline]
fn clamp_stamp(stamped: Instant, heard: Instant) -> Instant {
    if stamped >= heard {
        return heard;
    }
    match heard.checked_sub(MAX_STAMP_AGE) {
        Some(floor) if stamped < floor => floor,
        _ => stamped,
    }
}

#[inline]
fn signed_secs(t: Instant, origin: Instant) -> f64 {
    if t >= origin {
        t.duration_since(origin).as_secs_f64()
    } else {
        -origin.duration_since(t).as_secs_f64()
    }
}

#[cfg(test)]
#[path = "momentum_pace_tests.rs"]
mod tests;
