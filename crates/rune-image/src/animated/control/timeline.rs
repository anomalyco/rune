//! Sample the playback timeline and select the frame, deadline and prefetch for an atlas paint.

use std::sync::Arc;

use rune_core::sync::lock_unpoisoned;
use rune_core::time::{self, Instant};

use super::{AnimationControl, ControlState, EvalResult, LastPaint, Mode, Position};
use crate::Mip;
use crate::animated::Motion;
use crate::animated::clock::{ClockStamp, MAX_GAP};

impl LastPaint {
    #[inline]
    pub(super) fn wall_dt(&self, wall_now: Instant) -> f64 {
        if self.extrap_budget <= 0.0 || !self.stamp.as_ref().is_none_or(ClockStamp::is_running) {
            return 0.0;
        }
        wall_now.saturating_duration_since(self.instant).as_secs_f64().min(self.extrap_budget)
    }
}

#[derive(Clone, Copy)]
pub(super) enum DecodedMeta<'a> {
    Pending,
    Still,
    Animated(&'a [f64]),
}

pub(super) fn decoded_meta(decoded: Option<&crate::Decoded>) -> DecodedMeta<'_> {
    let Some(decoded) = decoded else { return DecodedMeta::Pending };
    match decoded.motion.as_deref() {
        Some(motion) => {
            let ends = motion.effective_ends();
            if ends.len() >= 2 { DecodedMeta::Animated(ends) } else { DecodedMeta::Still }
        }
        None => DecodedMeta::Still,
    }
}

pub(super) fn frame_start(ends: &[f64], index: usize) -> f64 {
    if index == 0 { 0.0 } else { ends[index - 1] }
}

pub(super) fn clamp_time(secs: f64, period: f64) -> f64 {
    if secs <= 0.0 || secs.is_nan() || period <= 0.0 || !period.is_finite() {
        0.0
    } else if !secs.is_finite() || secs >= period {
        period
    } else {
        secs
    }
}

pub(super) fn wrap_time(raw: f64, period: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 || period <= 0.0 || !period.is_finite() {
        return 0.0;
    }
    let within = raw - (raw / period).floor() * period;
    if within < 0.0 || within >= period || !within.is_finite() { 0.0 } else { within }
}

fn frame_at_time(ends: &[f64], t: f64) -> usize {
    ends.partition_point(|&end| end <= t).min(ends.len().saturating_sub(1))
}

pub(super) fn step_frame_index(current: usize, delta: i128, len: usize, looping: bool) -> usize {
    if len <= 1 { return 0; }
    let cur = current.min(len - 1) as i128;
    if looping {
        (cur + delta).rem_euclid(len as i128) as usize
    } else {
        (cur + delta).clamp(0, (len - 1) as i128) as usize
    }
}

fn resolve_position(pos: Position, ends: &[f64], looping: bool) -> (usize, f64) {
    let Some(&period) = ends.last() else { return (0, 0.0) };
    if period <= 0.0 || !period.is_finite() { return (0, 0.0); }
    let last = ends.len() - 1;
    match pos {
        Position::Time(secs) => {
            let t = clamp_time(secs, period);
            (frame_at_time(ends, t), t)
        }
        Position::Frame(idx) => {
            let frame = idx.min(last);
            (frame, frame_start(ends, frame))
        }
        Position::PendingStep { base_secs, base_frame, delta } => {
            let start = match base_secs {
                Some(s) => frame_at_time(ends, clamp_time(s, period)),
                None => base_frame.min(last),
            };
            let frame = step_frame_index(start, delta, ends.len(), looping);
            (frame, frame_start(ends, frame))
        }
    }
}

fn sample_pending(pos: Position) -> (usize, f64) {
    match pos {
        Position::Time(secs) => (0, if secs.is_finite() { secs.max(0.0) } else { 0.0 }),
        Position::Frame(idx) => (idx, 0.0),
        Position::PendingStep { base_secs, base_frame, delta } => (
            (base_frame as i128 + delta).max(0) as usize,
            base_secs.filter(|s| s.is_finite()).map_or(0.0, |s| s.max(0.0)),
        ),
    }
}

/// Returns `(frame_index, time_secs, ended)` at `wall_now`.
pub(super) fn sample_state(
    st: &ControlState,
    meta: DecodedMeta<'_>,
    wall_now: Instant,
    frozen: bool,
) -> (usize, f64, bool) {
    match meta {
        DecodedMeta::Still => (0, 0.0, matches!(st.mode, Mode::Ended)),
        DecodedMeta::Pending => match &st.mode {
            Mode::Playing { anchor_pos: pos, .. } | Mode::Paused { pos } => {
                let (f, t) = sample_pending(*pos);
                (f, t, false)
            }
            Mode::Ended => (0, 0.0, true),
        },
        DecodedMeta::Animated(ends) => {
            let last = ends.len() - 1;
            let period = ends[last];
            if period <= 0.0 || !period.is_finite() {
                return (0, 0.0, matches!(st.mode, Mode::Ended));
            }
            match &st.mode {
                Mode::Ended => (last, period, true),
                Mode::Paused { pos } => {
                    let (f, t) = resolve_position(*pos, ends, st.looping);
                    (f, t, false)
                }
                Mode::Playing { last_paint: Some(lp), .. } => {
                    let dt = if frozen { 0.0 } else { lp.wall_dt(wall_now) * f64::from(st.rate) };
                    if dt == 0.0 {
                        let ended = !st.looping && lp.media_time >= period;
                        return (lp.frame.min(last), lp.media_time.min(period), ended);
                    }
                    let raw = lp.media_time + dt;
                    if st.looping {
                        let within = wrap_time(raw, period);
                        (frame_at_time(ends, within), within, false)
                    } else if raw >= period {
                        (last, period, true)
                    } else {
                        (frame_at_time(ends, raw), raw, false)
                    }
                }
                Mode::Playing { anchor_pos, last_paint: None, .. } => {
                    let (frame, t) = resolve_position(*anchor_pos, ends, st.looping);
                    if matches!(anchor_pos, Position::Time(_)) && t >= period {
                        if st.looping { (0, 0.0, false) } else { (last, period, true) }
                    } else {
                        (frame, t, false)
                    }
                }
            }
        }
    }
}

/// Folds bounded, pause-aware elapsed time from `lp` into a fresh anchor using `old_rate` and
/// `old_looping`, checking for end-of-play against `new_looping`.
pub(super) fn fold_playing(
    lp: &LastPaint,
    old_rate: f32,
    old_looping: bool,
    new_looping: bool,
    meta: DecodedMeta<'_>,
    wall_now: Instant,
) -> Mode {
    let wall_dt = lp.wall_dt(wall_now);
    let extrap_budget = (lp.extrap_budget - wall_dt).max(0.0);
    let instant = lp.instant.max(wall_now);
    let stamp = lp.stamp.clone();
    let clock = lp.clock + wall_dt;
    let raw = lp.media_time + wall_dt * f64::from(old_rate);
    let (media_time, frame) = match meta {
        DecodedMeta::Animated(ends) => {
            let period = ends[ends.len() - 1];
            let t = if old_looping { wrap_time(raw, period) } else { clamp_time(raw, period) };
            if !new_looping && t >= period {
                return Mode::Ended;
            }
            (t, frame_at_time(ends, t))
        }
        DecodedMeta::Still => (0.0, 0),
        DecodedMeta::Pending => (raw.max(0.0), lp.frame),
    };
    Mode::playing_anchored(
        Position::Time(media_time),
        clock,
        LastPaint { clock, media_time, frame, instant, extrap_budget, stamp },
    )
}

impl AnimationControl {
    /// Evaluates the target frame, next transition deadline on `now`, and optional stream prefetch.
    pub(crate) fn evaluate_at(
        &self,
        now: Option<f64>,
        ends: &[f64],
        paused: bool,
        stamp: Option<ClockStamp>,
        wall_now: Instant,
    ) -> EvalResult {
        if ends.len() <= 1 {
            return EvalResult { frame: 0, next: None, prefetch: None };
        }
        let last = ends.len() - 1;
        let period = ends[last];
        if period <= 0.0 || !period.is_finite() {
            return EvalResult { frame: 0, next: None, prefetch: None };
        }
        let mut st = lock_unpoisoned(&self.inner.state);
        let Some(now) = now else {
            let (frame, _, _) = sample_state(&st, DecodedMeta::Animated(ends), wall_now, paused);
            return EvalResult { frame, next: None, prefetch: None };
        };
        match st.mode {
            Mode::Ended => EvalResult { frame: last, next: None, prefetch: None },
            Mode::Paused { pos } => {
                let (frame, t) = resolve_position(pos, ends, st.looping);
                st.mode = Mode::Paused {
                    pos: match pos {
                        Position::Time(_) => Position::Time(t),
                        Position::Frame(_) | Position::PendingStep { .. } => Position::Frame(frame),
                    },
                };
                EvalResult { frame, next: None, prefetch: None }
            }
            Mode::Playing { mut anchor_pos, anchor_clock, .. } => {
                let clock0 = anchor_clock.unwrap_or(now);
                let (base_frame, base_t) = resolve_position(anchor_pos, ends, st.looping);
                if anchor_clock.is_none() {
                    anchor_pos = match anchor_pos {
                        Position::Time(_) => Position::Time(base_t),
                        Position::Frame(_) | Position::PendingStep { .. } => Position::Frame(base_frame),
                    };
                }
                let elapsed = (now - clock0).max(0.0);
                let rate = f64::from(st.rate);
                let raw_t = base_t + elapsed * rate;
                let exact_frame = if elapsed == 0.0 && let Position::Frame(f) = anchor_pos {
                    Some(f.min(last))
                } else {
                    None
                };
                if !st.looping && exact_frame.is_none() && raw_t >= period {
                    st.mode = Mode::Ended;
                    return EvalResult { frame: last, next: None, prefetch: None };
                }
                let (frame, media_time) = match exact_frame {
                    Some(idx) => (idx, frame_start(ends, idx)),
                    None if st.looping => {
                        let within = wrap_time(raw_t, period);
                        (frame_at_time(ends, within), within)
                    }
                    None => (frame_at_time(ends, raw_t), raw_t),
                };
                let (next, prefetch) = if st.looping || frame < last {
                    let rem = (ends[frame] - media_time).max(0.0);
                    (Some(now + rem / rate), Some((frame + 1) % ends.len()))
                } else {
                    (None, None)
                };
                let extrap_budget = if paused { 0.0 } else { MAX_GAP };
                st.mode = Mode::playing_anchored(
                    anchor_pos,
                    clock0,
                    LastPaint { clock: now, media_time, frame, instant: wall_now, extrap_budget, stamp },
                );
                EvalResult { frame, next, prefetch }
            }
        }
    }

    /// Selects the frame to display in `ImageAtlas::place_at_inner` without disturbing
    /// `StreamMotion` when the target frame is already uploaded in this view's atlas slot.
    ///
    /// When `paused` is `true` (atlas/window-level pause), suppresses frame-advance deadlines
    /// and background stream prefetch without altering this control's own play/pause state.
    pub(crate) fn select_for_atlas(
        &self,
        motion: &Motion,
        now: Option<f64>,
        existing_frame: Option<usize>,
        wake_source: &Arc<rune_core::live::Source>,
        paused: bool,
        stamp: Option<ClockStamp>,
    ) -> (usize, Option<f64>, Option<Arc<[Mip]>>) {
        let eval = self.evaluate_at(now, motion.effective_ends(), paused, stamp, time::now());
        let next = (!paused).then_some(eval.next).flatten();
        let prefetch = (!paused).then_some(eval.prefetch).flatten();
        if existing_frame == Some(eval.frame) {
            if let Some(pf) = prefetch {
                motion.prefetch_stream(pf);
            }
            return (eval.frame, next, None);
        }
        let (got, streamed, exact) =
            motion.select_controlled(eval.frame, prefetch, wake_source);
        if !exact && let Some(prev) = existing_frame {
            return (prev, next, None);
        }
        (got, next, streamed)
    }
}
