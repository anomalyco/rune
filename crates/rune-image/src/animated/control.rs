//! Per-view playback transport controls ([`AnimationControl`]) for animated images.
//!
//! Attaching an [`AnimationControl`] through [`crate::Image::controlled`] or
//! [`crate::Pixels::with_animation_control`] creates a derived [`crate::Pixels`] sharing the
//! underlying decoded frames and cache lifetime, with its own atlas identity and wake source.
//! Plain [`crate::Image::pixels`] stays on the uncontrolled atlas clock path with zero overhead.

use std::sync::{Arc, Mutex, Weak};

use rune_core::sync::lock_unpoisoned;
use rune_core::time::{self, Instant};

use super::Motion;
use super::clock::{ClockStamp, MAX_GAP};
use crate::Mip;
use crate::pixels::{FrameData, FrameInner};

/// Slowest positive playback speed accepted by [`AnimationControl::set_rate`] (matches
/// `rune_media::Player`).
const MIN_RATE: f32 = 0.01;
/// Fastest positive playback speed accepted by [`AnimationControl::set_rate`] (matches
/// `rune_media::Player`).
const MAX_RATE: f32 = 64.0;

#[derive(Clone, Copy, Debug)]
enum Position {
    /// Seconds from the start of a play (`>= 0.0`; may be `f64::INFINITY` before decode).
    Time(f64),
    /// Exact frame index (start of frame `index`, clamped once frame timing is known).
    Frame(usize),
    /// One or more [`AnimationControl::step`] calls recorded before decode finished.
    PendingStep { base_secs: Option<f64>, base_frame: usize, delta: i128 },
}

#[derive(Clone, Debug)]
struct LastPaint {
    clock: f64,
    media_time: f64,
    frame: usize,
    instant: Instant,
    /// Remaining wall-clock extrapolation budget (seconds, capped at `MAX_GAP`) since the last
    /// real timed paint so repeated transport folds without a paint never exceed `MAX_GAP`.
    extrap_budget: f64,
    /// Originating atlas `AnimClock` epoch stamp; freezes extrapolation while paused/resuming.
    stamp: Option<ClockStamp>,
}

impl LastPaint {
    #[inline]
    fn wall_dt(&self, wall_now: Instant) -> f64 {
        if self.extrap_budget <= 0.0 || !self.stamp.as_ref().is_none_or(ClockStamp::is_running) {
            return 0.0;
        }
        wall_now.saturating_duration_since(self.instant).as_secs_f64().min(self.extrap_budget)
    }
}

#[derive(Clone, Debug)]
enum Mode {
    Playing {
        anchor_pos: Position,
        anchor_clock: Option<f64>,
        last_paint: Option<LastPaint>,
    },
    Paused {
        pos: Position,
    },
    /// Non-looping play reached the end (`time == duration`, `frame == last`); `play()` restarts
    /// from frame `0`.
    Ended,
}

impl Mode {
    fn playing_from(pos: Position) -> Self {
        Self::Playing { anchor_pos: pos, anchor_clock: None, last_paint: None }
    }

    fn playing_anchored(anchor_pos: Position, clock0: f64, last_paint: LastPaint) -> Self {
        Self::Playing { anchor_pos, anchor_clock: Some(clock0), last_paint: Some(last_paint) }
    }
}

struct ControlState {
    rate: f32,
    looping: bool,
    mode: Mode,
    bound: Option<Weak<FrameInner>>,
    sources: Vec<Weak<rune_core::live::Source>>,
}

struct ControlInner {
    state: Mutex<ControlState>,
}

/// Result of evaluating an [`AnimationControl`] for an atlas frame selection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EvalResult {
    pub frame: usize,
    pub next: Option<f64>,
    pub prefetch: Option<usize>,
}

#[derive(Clone, Copy)]
enum DecodedMeta<'a> {
    Pending,
    Still,
    Animated(&'a [f64]),
}

fn decoded_meta(decoded: Option<&crate::Decoded>) -> DecodedMeta<'_> {
    let Some(decoded) = decoded else { return DecodedMeta::Pending };
    match decoded.motion.as_deref() {
        Some(motion) => {
            let ends = motion.effective_ends();
            if ends.len() >= 2 { DecodedMeta::Animated(ends) } else { DecodedMeta::Still }
        }
        None => DecodedMeta::Still,
    }
}

fn frame_start(ends: &[f64], index: usize) -> f64 {
    if index == 0 { 0.0 } else { ends[index - 1] }
}

fn clamp_time(secs: f64, period: f64) -> f64 {
    if secs <= 0.0 || secs.is_nan() || period <= 0.0 || !period.is_finite() {
        0.0
    } else if !secs.is_finite() || secs >= period {
        period
    } else {
        secs
    }
}

fn wrap_time(raw: f64, period: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 || period <= 0.0 || !period.is_finite() {
        return 0.0;
    }
    let within = raw - (raw / period).floor() * period;
    if within < 0.0 || within >= period || !within.is_finite() { 0.0 } else { within }
}

fn frame_at_time(ends: &[f64], t: f64) -> usize {
    ends.partition_point(|&end| end <= t).min(ends.len().saturating_sub(1))
}

fn step_frame_index(current: usize, delta: i128, len: usize, looping: bool) -> usize {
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
fn sample_state(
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
fn fold_playing(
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

fn collect_live(sources: &mut Vec<Weak<rune_core::live::Source>>) -> Vec<Arc<rune_core::live::Source>> {
    let mut live = Vec::with_capacity(sources.len());
    sources.retain(|w| match w.upgrade() {
        Some(s) => { live.push(s); true }
        None => false,
    });
    live
}

fn notify_all(sources: Vec<Arc<rune_core::live::Source>>) {
    for source in sources {
        source.notify();
    }
}

/// Lock-free-when-empty registry of dedicated wake sources belonging to derived
/// [`crate::Pixels::with_animation_control`] handles sharing one `FrameInner`.
#[derive(Default)]
pub(crate) struct DerivedSources {
    has_any: std::sync::atomic::AtomicBool,
    list: Mutex<Vec<Weak<rune_core::live::Source>>>,
}

impl DerivedSources {
    pub(crate) fn add(&self, source: &Arc<rune_core::live::Source>) {
        let mut list = lock_unpoisoned(&self.list);
        let weak = Arc::downgrade(source);
        list.retain(|w| w.strong_count() > 0 && !w.ptr_eq(&weak));
        list.push(weak);
        self.has_any.store(true, std::sync::atomic::Ordering::Release);
    }

    fn take_live(&self) -> Vec<Arc<rune_core::live::Source>> {
        if !self.has_any.load(std::sync::atomic::Ordering::Acquire) {
            return Vec::new();
        }
        let mut list = lock_unpoisoned(&self.list);
        let out = collect_live(&mut list);
        if list.is_empty() {
            self.has_any.store(false, std::sync::atomic::Ordering::Release);
        }
        out
    }

    pub(crate) fn notify(&self) {
        notify_all(self.take_live());
    }

    pub(crate) fn attach_to_motion(&self, motion: &Motion) {
        for source in self.take_live() {
            motion.attach_extra_source(&source);
        }
    }
}

/// Cheap-to-clone per-view playback transport handle for animated GIF, WebP, and APNG images.
///
/// Create a handle with [`AnimationControl::new`] and attach it to a view via
/// [`crate::Image::controlled`] or [`crate::Pixels::with_animation_control`]. Multiple views of
/// the same content-deduplicated [`crate::Image`] can each carry their own `AnimationControl`
/// (or remain uncontrolled via [`crate::Image::pixels`]) without duplicating decoded pixels or
/// disturbing each other's playback.
///
/// Transport calls (`play`, `pause`, `set_rate`, `set_looping`, `seek`, `seek_frame`, `step`)
/// may be called before async image decode finishes; the first rendered frame honors them
/// immediately. Every mutation wakes only the windows and overlays rendering views linked to
/// this control through `live_latch` without rebuilding the view tree.
///
/// Defaults: playing (`is_playing() == true`), rate `1.0`, looping (`looping() == true`),
/// position `0.0` (frame `0`).
#[derive(Clone)]
pub struct AnimationControl {
    inner: Arc<ControlInner>,
}

impl Default for AnimationControl {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AnimationControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let decoded = self.snapshot_decoded();
        let st = lock_unpoisoned(&self.inner.state);
        let (frame, time, ended) = sample_state(&st, decoded_meta(decoded.as_deref()), time::now(), false);
        f.debug_struct("AnimationControl")
            .field("playing", &(matches!(st.mode, Mode::Playing { .. }) && !ended))
            .field("rate", &st.rate)
            .field("looping", &st.looping)
            .field("time", &time)
            .field("frame", &frame)
            .finish()
    }
}

impl AnimationControl {
    /// Creates a new transport handle starting playing at `1.0×` speed, looping, at time `0.0`.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ControlInner {
                state: Mutex::new(ControlState {
                    rate: 1.0,
                    looping: true,
                    mode: Mode::playing_from(Position::Time(0.0)),
                    bound: None,
                    sources: Vec::new(),
                }),
            }),
        }
    }

    /// Reads the bound [`crate::Decoded`] without holding `self.inner.state` while locking
    /// `FrameInner::frame`, keeping lock acquisition strictly single-lock.
    fn snapshot_decoded(&self) -> Option<Arc<crate::Decoded>> {
        let weak = lock_unpoisoned(&self.inner.state).bound.clone()?;
        let frame_inner = weak.upgrade()?;
        let data = lock_unpoisoned(&frame_inner.frame).data.clone();
        match data {
            FrameData::Mips(decoded) => Some(decoded),
            FrameData::Empty | FrameData::Rgba(..) | FrameData::SharedRgba(..) => None,
        }
    }

    fn apply_seek(&self, pos: Position) {
        let to_notify = {
            let mut st = lock_unpoisoned(&self.inner.state);
            st.mode = match st.mode {
                Mode::Playing { .. } => Mode::playing_from(pos),
                Mode::Paused { .. } | Mode::Ended => Mode::Paused { pos },
            };
            collect_live(&mut st.sources)
        };
        notify_all(to_notify);
    }

    /// Binds a derived `Pixels`'s backing frame storage and wake source to this control.
    pub(crate) fn attach(&self, frame_inner: &Arc<FrameInner>, source: &Arc<rune_core::live::Source>) {
        let mut st = lock_unpoisoned(&self.inner.state);
        st.bound = Some(Arc::downgrade(frame_inner));
        let weak_src = Arc::downgrade(source);
        st.sources.retain(|w| w.strong_count() > 0 && !w.ptr_eq(&weak_src));
        st.sources.push(weak_src);
    }

    /// Starts or resumes playback. Restarts from frame `0` when non-looping playback has ended
    /// (matching `rune_media::Player::play`). No-op if already playing before the end.
    pub fn play(&self) { self.play_at(time::now()); }

    pub(crate) fn play_at(&self, wall_now: Instant) {
        let decoded = self.snapshot_decoded();
        let meta = decoded_meta(decoded.as_deref());
        let to_notify = {
            let mut st = lock_unpoisoned(&self.inner.state);
            let next_mode = match &st.mode {
                Mode::Ended => Some(Mode::playing_from(Position::Time(0.0))),
                Mode::Paused { pos } => {
                    let pos = *pos;
                    let at_end = !st.looping
                        && matches!(
                            (pos, meta),
                            (Position::Time(secs), DecodedMeta::Animated(ends))
                                if ends[ends.len() - 1] > 0.0
                                    && clamp_time(secs, ends[ends.len() - 1]) >= ends[ends.len() - 1]
                        );
                    Some(Mode::playing_from(if at_end { Position::Time(0.0) } else { pos }))
                }
                Mode::Playing { .. } => sample_state(&st, meta, wall_now, false)
                    .2
                    .then(|| Mode::playing_from(Position::Time(0.0))),
            };
            if let Some(mode) = next_mode {
                st.mode = mode;
                collect_live(&mut st.sources)
            } else {
                Vec::new()
            }
        };
        notify_all(to_notify);
    }

    /// Pauses playback at the current position and wakes linked views so scheduled animation
    /// deadlines clear to zero idle wakeups. No-op when already paused or ended.
    pub fn pause(&self) { self.pause_at(time::now()); }

    pub(crate) fn pause_at(&self, wall_now: Instant) {
        let decoded = self.snapshot_decoded();
        let meta = decoded_meta(decoded.as_deref());
        let to_notify = {
            let mut st = lock_unpoisoned(&self.inner.state);
            let Mode::Playing { anchor_pos, last_paint, .. } = &st.mode else {
                return;
            };
            let pos = if let Some(lp) = last_paint {
                let wall_dt = lp.wall_dt(wall_now);
                let raw = lp.media_time + wall_dt * f64::from(st.rate);
                match meta {
                    DecodedMeta::Animated(ends) => {
                        let last = ends.len() - 1;
                        let clamped_f = lp.frame.min(last);
                        if wall_dt == 0.0
                            && matches!(anchor_pos, Position::Frame(_))
                            && lp.media_time == frame_start(ends, clamped_f)
                        {
                            Position::Frame(clamped_f)
                        } else if st.looping {
                            Position::Time(wrap_time(raw, ends[last]))
                        } else {
                            Position::Time(clamp_time(raw, ends[last]))
                        }
                    }
                    DecodedMeta::Still => Position::Time(0.0),
                    DecodedMeta::Pending => Position::Time(raw.max(0.0)),
                }
            } else {
                *anchor_pos
            };
            st.mode = Mode::Paused { pos };
            collect_live(&mut st.sources)
        };
        notify_all(to_notify);
    }

    /// Whether playback is currently running (`false` when paused or after a non-looping play
    /// reaches the end).
    pub fn is_playing(&self) -> bool { self.is_playing_at(time::now()) }

    pub(crate) fn is_playing_at(&self, wall_now: Instant) -> bool {
        let decoded = self.snapshot_decoded();
        let st = lock_unpoisoned(&self.inner.state);
        matches!(st.mode, Mode::Playing { .. })
            && !sample_state(&st, decoded_meta(decoded.as_deref()), wall_now, false).2
    }

    /// Sets the positive finite playback speed (`1.0` is normal, clamped to `0.01..=64.0`, matching
    /// `rune_media::Player::set_rate`). Zero, negative, and non-finite rates are ignored.
    pub fn set_rate(&self, rate: f32) { self.set_rate_at(rate, time::now()); }

    pub(crate) fn set_rate_at(&self, rate: f32, wall_now: Instant) {
        if !rate.is_finite() || rate <= 0.0 { return; }
        let clamped = rate.clamp(MIN_RATE, MAX_RATE);
        let decoded = self.snapshot_decoded();
        let meta = decoded_meta(decoded.as_deref());
        let to_notify = {
            let mut st = lock_unpoisoned(&self.inner.state);
            if st.rate == clamped { return; }
            if let Mode::Playing { last_paint: Some(lp), .. } = &st.mode {
                st.mode = fold_playing(lp, st.rate, st.looping, st.looping, meta, wall_now);
            }
            st.rate = clamped;
            collect_live(&mut st.sources)
        };
        notify_all(to_notify);
    }

    /// Current playback speed multiplier (`1.0` by default).
    pub fn rate(&self) -> f32 {
        lock_unpoisoned(&self.inner.state).rate
    }

    /// Controls whether playback wraps back to frame `0` after the final frame (default `true`).
    /// When `false`, playback holds cleanly on the final frame with zero idle wakeups once
    /// reached; toggling back to `true` after ending keeps it parked until [`Self::play`].
    pub fn set_looping(&self, looping: bool) { self.set_looping_at(looping, time::now()); }

    pub(crate) fn set_looping_at(&self, looping: bool, wall_now: Instant) {
        let decoded = self.snapshot_decoded();
        let meta = decoded_meta(decoded.as_deref());
        let to_notify = {
            let mut st = lock_unpoisoned(&self.inner.state);
            if st.looping == looping { return; }
            if let Mode::Playing { last_paint: Some(lp), .. } = &st.mode
                && matches!(meta, DecodedMeta::Animated(_))
            {
                st.mode = fold_playing(lp, st.rate, st.looping, looping, meta, wall_now);
            }
            st.looping = looping;
            collect_live(&mut st.sources)
        };
        notify_all(to_notify);
    }

    /// Whether playback loops (`true` by default).
    pub fn looping(&self) -> bool {
        lock_unpoisoned(&self.inner.state).looping
    }

    /// Seeks to `secs` seconds from the start of the animation (preserving playing/paused mode;
    /// seeking from ended pauses at `secs`). `NaN` is ignored; negative values clamp to `0.0`.
    /// Preserved if called before async decode finishes and clamped to `[0.0, duration]` once known.
    pub fn seek(&self, secs: f64) {
        if secs.is_nan() { return; }
        let decoded = self.snapshot_decoded();
        let clamped = if secs <= 0.0 {
            0.0
        } else {
            match decoded_meta(decoded.as_deref()) {
                DecodedMeta::Animated(ends) => clamp_time(secs, ends[ends.len() - 1]),
                DecodedMeta::Still => 0.0,
                DecodedMeta::Pending => secs,
            }
        };
        self.apply_seek(Position::Time(clamped));
    }

    /// Jumps to the exact start of frame `index` without floating-point boundary ambiguity
    /// (preserving playing/paused mode; seeking from ended pauses on `index`). Clamped to
    /// `0..frame_count - 1` once decoded; preserved if called before decode finishes.
    pub fn seek_frame(&self, index: usize) {
        let decoded = self.snapshot_decoded();
        let clamped = match decoded_meta(decoded.as_deref()) {
            DecodedMeta::Animated(ends) => index.min(ends.len() - 1),
            DecodedMeta::Still => 0,
            DecodedMeta::Pending => index,
        };
        self.apply_seek(Position::Frame(clamped));
    }

    /// Pauses if playing and steps by `delta` exact frames (`±1` or any arbitrary delta). Wraps
    /// modulo `frame_count` when [`Self::looping`] is `true`, clamps to `0..frame_count - 1` when
    /// `false`. Relative offsets issued before decode finishes apply once timing is known.
    pub fn step(&self, delta: isize) { self.step_at(delta, time::now()); }

    pub(crate) fn step_at(&self, delta: isize, wall_now: Instant) {
        let decoded = self.snapshot_decoded();
        let meta = decoded_meta(decoded.as_deref());
        let to_notify = {
            let mut st = lock_unpoisoned(&self.inner.state);
            let was_paused_frame = match st.mode {
                Mode::Paused { pos: Position::Frame(f) } => Some(f),
                _ => None,
            };
            let next_pos = match meta {
                DecodedMeta::Animated(ends) => {
                    let (cur, _, _) = sample_state(&st, meta, wall_now, false);
                    Position::Frame(step_frame_index(cur, delta as i128, ends.len(), st.looping))
                }
                DecodedMeta::Still => Position::Frame(0),
                DecodedMeta::Pending => {
                    let cur = match st.mode {
                        Mode::Playing { anchor_pos: p, .. } | Mode::Paused { pos: p } => p,
                        Mode::Ended => Position::Frame(0),
                    };
                    match cur {
                        Position::Time(s) => Position::PendingStep { base_secs: Some(s), base_frame: 0, delta: delta as i128 },
                        Position::Frame(f) => Position::PendingStep { base_secs: None, base_frame: f, delta: delta as i128 },
                        Position::PendingStep { base_secs, base_frame, delta: prev } => Position::PendingStep {
                            base_secs,
                            base_frame,
                            delta: prev.saturating_add(delta as i128),
                        },
                    }
                }
            };
            let unchanged = matches!(next_pos, Position::Frame(f) if was_paused_frame == Some(f));
            st.mode = Mode::Paused { pos: next_pos };
            if unchanged { Vec::new() } else { collect_live(&mut st.sources) }
        };
        notify_all(to_notify);
    }

    /// Current logical playback position in seconds, aligned with `ImageAtlas` frame selection.
    pub fn time(&self) -> f64 { self.time_at(time::now()) }

    pub(crate) fn time_at(&self, wall_now: Instant) -> f64 {
        let decoded = self.snapshot_decoded();
        let st = lock_unpoisoned(&self.inner.state);
        sample_state(&st, decoded_meta(decoded.as_deref()), wall_now, false).1
    }

    /// Current zero-based frame index, matching the frame `ImageAtlas` selects for this control.
    pub fn current_frame(&self) -> usize { self.current_frame_at(time::now()) }

    pub(crate) fn current_frame_at(&self, wall_now: Instant) -> usize {
        let decoded = self.snapshot_decoded();
        let st = lock_unpoisoned(&self.inner.state);
        sample_state(&st, decoded_meta(decoded.as_deref()), wall_now, false).0
    }

    #[cfg(test)]
    pub(crate) fn last_paint_instant(&self) -> Option<Instant> {
        match &lock_unpoisoned(&self.inner.state).mode {
            Mode::Playing { last_paint: Some(lp), .. } => Some(lp.instant),
            _ => None,
        }
    }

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
    ) -> (usize, Option<f64>, Option<Arc<Vec<Mip>>>) {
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