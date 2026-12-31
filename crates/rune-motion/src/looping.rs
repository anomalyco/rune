//! Clock-driven periodic and finite motion. Visibility is a renderer decision, not a second clock.
use crate::sequence::{SequenceMode, normalize_sequence_fps};
use crate::{Animated, Beat, Cycle, Easing, PropClass, Sequence, ShadowBeat, ShadowSequence, Spring};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LoopKind {
    Opacity { low: f32, high: f32 },
    /// Piecewise-linear, wall-clock opacity sampled at display rate or a fixed cadence.
    OpacityCycle(Cycle),
    /// Smooth pulsing scale between `low` and `high` (eased triangle wave).
    Scale { low: f32, high: f32 },
    /// A `Scale` loop sampled on its own timer at `fps` Hz ([`LoopSpec::fps`]).
    ScalePaced { low: f32, high: f32, fps: f32 },
    /// Finite or repeating opacity/scale/translate/rotate choreography.
    Sequence(Sequence),
    /// Finite or repeating box-shadow keyframe sequence (offset, blur, spread, alpha).
    Shadow(ShadowSequence),
    Rotation,
    /// A `Rotation` sampled on its own timer at `fps` Hz ([`LoopSpec::fps`]).
    RotationPaced { fps: f32 },
    /// Clockwise sweep of a conic gradient's start angle (`0..TAU` radians per period) without
    /// rotating the element, its children, or its hit area.
    ConicAngle,
    /// A `ConicAngle` loop sampled on its own timer at `fps` Hz ([`LoopSpec::fps`]).
    ConicAnglePaced { fps: f32 },
    /// Advances a dashed border's phase by one dash+gap cycle (`0..1` normalized) per period.
    DashPhase,
    /// A `DashPhase` loop sampled on its own timer at `fps` Hz ([`LoopSpec::fps`]).
    DashPhasePaced { fps: f32 },
    /// An eased one-way sweep that wraps, in fractions of the node's own size (an
    /// indeterminate progress segment). Descendants and hit tests follow it.
    Slide { from: [f32; 2], to: [f32; 2] },
    /// A `Slide` swept along `easing` instead of ease-in-out ([`LoopSpec::easing`]).
    SlideEased { from: [f32; 2], to: [f32; 2], easing: Easing },
    /// A `Slide` swept along `easing` and sampled on its own timer at `fps` Hz ([`LoopSpec::fps`]).
    SlidePaced { from: [f32; 2], to: [f32; 2], easing: Easing, fps: f32 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopSpec {
    pub period: f64,
    pub delay: f64,
    pub kind: LoopKind,
    /// Keeps the loop running under reduced motion ([`Self::essential`]); `false` from every
    /// constructor.
    pub essential: bool,
    /// Advances a finite track across dropped app-clock time (stalls, late frames, hidden gaps)
    /// via [`LoopTrack::advance`] so real-time countdowns stay locked to clock deadlines; `false`
    /// from every constructor (periodic loops always catch up).
    pub follow_clock: bool,
}

impl LoopSpec {
    pub fn sequence(frames: Sequence) -> Self {
        Self { period: frames.duration(), delay: frames.delay, kind: LoopKind::Sequence(frames), essential: false, follow_clock: false }
    }
    /// A box-shadow keyframe sequence ([`ShadowSequence`]) driving offset, blur, spread and alpha.
    pub fn shadow(frames: ShadowSequence) -> Self {
        Self { period: frames.duration(), delay: frames.delay, kind: LoopKind::Shadow(frames), essential: false, follow_clock: false }
    }
    pub fn cycle(cycle: Cycle) -> Self {
        Self { period: f64::from(cycle.period), delay: 0.0, kind: LoopKind::OpacityCycle(cycle), essential: false, follow_clock: false }
    }
    pub const fn opacity(period: f64, delay: f64, low: f32, high: f32) -> Self {
        Self { period, delay, kind: LoopKind::Opacity { low, high }, essential: false, follow_clock: false }
    }
    /// Smoothly pulse scale between `low` and `high` over `period` seconds (eased triangle wave).
    /// Under Reduce Motion it holds `low` (unless [`Self::essential`]); removing it cools smoothly
    /// toward `1.0`.
    pub const fn scale(period: f64, delay: f64, low: f32, high: f32) -> Self {
        Self { period, delay, kind: LoopKind::Scale { low, high }, essential: false, follow_clock: false }
    }
    /// Turns any element clockwise by `TAU` radians every `period` seconds on top of
    /// `El::rotate` (or `El::icon_rotation` on an icon leaf via the glyph fast path).
    ///
    /// Holds `0.0` under Reduce Motion unless [`Self::essential`] is set, and supports
    /// [`Self::fps`].
    pub const fn rotation(period: f64) -> Self {
        Self { period, delay: 0.0, kind: LoopKind::Rotation, essential: false, follow_clock: false }
    }
    /// Sweeps a conic gradient's start angle clockwise by a full turn (`TAU` radians) every
    /// `period` seconds, added on top of the element's authored `from_angle` without rotating the
    /// element, its children, or its hit area.
    ///
    /// Reduced motion holds the rest angle (`0.0` offset) unless [`Self::essential`] is set.
    /// Supports [`Self::fps`] pacing and finite turn counts via [`LoopTrack::with_times`].
    pub const fn conic_angle(period: f64) -> Self {
        Self { period, delay: 0.0, kind: LoopKind::ConicAngle, essential: false, follow_clock: false }
    }
    /// Marches a dashed border's phase forward by one dash+gap cycle every `period` seconds, added
    /// on top of the element's authored dash phase.
    ///
    /// Reduced motion holds the rest phase (`0.0` offset) unless [`Self::essential`] is set.
    /// Supports [`Self::fps`] pacing and finite cycle counts via [`LoopTrack::with_times`].
    pub const fn dash_phase(period: f64) -> Self {
        Self { period, delay: 0.0, kind: LoopKind::DashPhase, essential: false, follow_clock: false }
    }
    /// Reduced motion holds the sweep's midpoint (unless [`Self::essential`]); removal cools it
    /// back to no offset.
    pub const fn slide(period: f64, from: [f32; 2], to: [f32; 2]) -> Self {
        Self { period, delay: 0.0, kind: LoopKind::Slide { from, to }, essential: false, follow_clock: false }
    }
    /// Keeps this loop running, at its own rate, while the window reduces motion. For indicators
    /// of ongoing work (a spinner, a loader ring, a "working" shimmer), which read as stalled when
    /// they hold still; every other loop keeps the default `false` and holds its calm pose.
    ///
    /// Set it the same on both halves of a counter-sliding pair (a clipped window sliding one way
    /// over an only child sliding back). A pair with one essential half is a caller's mistake:
    /// nothing panics, but that half keeps moving alone, so the two stop cancelling, and the pair
    /// is drawn by ordinary frames. A finite track restarts when the flag changes, as it
    /// does for any change to its spec, so keep the flag fixed for an element.
    ///
    /// ```
    /// use rune_motion::{LoopSpec, LoopTrack};
    ///
    /// let spin = LoopSpec::rotation(1.0).essential(true);
    /// assert!(!spin.held(true));
    /// assert!(LoopSpec::rotation(1.0).held(true));
    /// assert!(LoopTrack::new(spin, 0.0).sample(0.25, true) > 0.0);
    /// ```
    #[inline]
    #[must_use]
    pub const fn essential(mut self, on: bool) -> Self {
        self.essential = on;
        self
    }
    /// Keeps a finite loop aligned with the app clock across stalls, late frames, and hidden gaps
    /// via [`LoopTrack::advance`] instead of clamping its elapsed progress to the per-frame
    /// animation cap. Periodic loops always follow the app clock.
    #[inline]
    #[must_use]
    pub const fn follow_clock(mut self, on: bool) -> Self {
        self.follow_clock = on;
        self
    }
    /// Whether reduced motion holds this loop at its calm pose: `reduced_motion` is on and the
    /// loop isn't [`Self::essential`]. The one test every sampler and scheduler uses.
    pub const fn held(&self, reduced_motion: bool) -> bool {
        reduced_motion && !self.essential
    }
    /// The curve a slide sweeps along each period, ease-in-out by default; `Easing::LINEAR`
    /// sweeps at a constant speed (a shimmer). Only slides take a curve; other kinds keep theirs.
    pub const fn easing(mut self, easing: Easing) -> Self {
        match self.kind {
            LoopKind::Slide { from, to } | LoopKind::SlideEased { from, to, .. } => {
                self.kind = LoopKind::SlideEased { from, to, easing };
            }
            LoopKind::SlidePaced { from, to, fps, .. } => {
                self.kind = LoopKind::SlidePaced { from, to, easing, fps };
            }
            _ => {}
        }
        self
    }
    /// Sample rate in Hz for a rotation, opacity cycle, scale, sequence, shadow, or slide loop,
    /// defaulting to [`Cycle::DISPLAY_RATE`] (`0.0`, every display frame). Positive finite values
    /// clamp to `>= 1.0` Hz and wake on their own timer ([`LoopTrack::frame_interval`]);
    /// `Cycle::DISPLAY_RATE`, non-positive, or non-finite values return to display-rate sampling.
    /// Other loop kinds keep theirs.
    ///
    /// ```
    /// use rune_motion::{Cycle, LoopSpec, LoopTrack};
    ///
    /// let paced = LoopSpec::rotation(1.0).fps(24.0);
    /// assert_eq!(LoopTrack::new(paced, 0.0).frame_interval(), Some(1.0 / 24.0));
    /// assert_eq!(paced.fps(Cycle::DISPLAY_RATE), LoopSpec::rotation(1.0));
    /// ```
    pub const fn fps(mut self, fps: f32) -> Self {
        let hz = normalize_fps(fps);
        match self.kind {
            LoopKind::Rotation | LoopKind::RotationPaced { .. } => {
                self.kind = if hz == Cycle::DISPLAY_RATE {
                    LoopKind::Rotation
                } else {
                    LoopKind::RotationPaced { fps: hz }
                };
            }
            LoopKind::ConicAngle | LoopKind::ConicAnglePaced { .. } => {
                self.kind = if hz == Cycle::DISPLAY_RATE {
                    LoopKind::ConicAngle
                } else {
                    LoopKind::ConicAnglePaced { fps: hz }
                };
            }
            LoopKind::DashPhase | LoopKind::DashPhasePaced { .. } => {
                self.kind = if hz == Cycle::DISPLAY_RATE {
                    LoopKind::DashPhase
                } else {
                    LoopKind::DashPhasePaced { fps: hz }
                };
            }
            LoopKind::OpacityCycle(mut cycle) => {
                cycle.fps = hz;
                self.kind = LoopKind::OpacityCycle(cycle);
            }
            LoopKind::Scale { low, high } | LoopKind::ScalePaced { low, high, .. } => {
                self.kind = if hz == Cycle::DISPLAY_RATE {
                    LoopKind::Scale { low, high }
                } else {
                    LoopKind::ScalePaced { low, high, fps: hz }
                };
            }
            LoopKind::Sequence(mut seq) => {
                seq.fps = hz;
                self.kind = LoopKind::Sequence(seq);
            }
            LoopKind::Shadow(mut seq) => {
                seq.fps = hz;
                self.kind = LoopKind::Shadow(seq);
            }
            LoopKind::Slide { from, to } => {
                if hz != Cycle::DISPLAY_RATE {
                    self.kind = LoopKind::SlidePaced { from, to, easing: Easing::EASE_IN_OUT, fps: hz };
                }
            }
            LoopKind::SlideEased { from, to, easing } => {
                if hz != Cycle::DISPLAY_RATE {
                    self.kind = LoopKind::SlidePaced { from, to, easing, fps: hz };
                }
            }
            LoopKind::SlidePaced { from, to, easing, .. } => {
                self.kind = if hz == Cycle::DISPLAY_RATE {
                    if is_default_slide_easing(easing) {
                        LoopKind::Slide { from, to }
                    } else {
                        LoopKind::SlideEased { from, to, easing }
                    }
                } else {
                    LoopKind::SlidePaced { from, to, easing, fps: hz }
                };
            }
            _ => {}
        }
        self
    }
}

const fn is_default_slide_easing(easing: Easing) -> bool {
    match (easing, Easing::EASE_IN_OUT) {
        (Easing::CubicBezier(a), Easing::CubicBezier(b)) => {
            a.x1 == b.x1 && a.y1 == b.y1 && a.x2 == b.x2 && a.y2 == b.y2
        }
        _ => false,
    }
}

const fn normalize_fps(fps: f32) -> f32 {
    if fps.is_finite() && fps > 0.0 {
        if fps < 1.0 { 1.0 } else { fps }
    } else {
        Cycle::DISPLAY_RATE
    }
}

const fn is_slide(kind: LoopKind) -> bool {
    matches!(kind, LoopKind::Slide { .. } | LoopKind::SlideEased { .. } | LoopKind::SlidePaced { .. })
}

const fn supports_times(kind: LoopKind) -> bool {
    is_slide(kind)
        || matches!(
            kind,
            LoopKind::ConicAngle
                | LoopKind::ConicAnglePaced { .. }
                | LoopKind::DashPhase
                | LoopKind::DashPhasePaced { .. }
        )
}

#[derive(Clone, Copy, Debug)]
pub struct LoopTrack {
    spec: LoopSpec,
    /// Finite repetition count for slide, conic-angle, and dash-phase loops; `None` repeats forever.
    times: Option<u32>,
    phase: Phase,
    phase0: f64,
    amplitude: Animated<f32>,
}

/// Where a track is in its play. A periodic loop only ever plays (its cooling lives on
/// `amplitude`); a finite sequence or finite slide can also be done.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// Playing, with phase 0 landing on `since`. A delayed start is a `since` still ahead.
    Playing { since: f64 },
    /// A finite track that played out: it holds its end pose, and enabling it again leaves
    /// it there. It does not replay. `reported` records whether [`LoopTrack::take_sequence_end`]
    /// has already claimed this play's completion (stored in the enum's padding).
    Done { reported: bool },
}

#[inline]
fn playing_since(now: f64, delay: f64) -> f64 {
    let now = if now.is_finite() { now } else { 0.0 };
    let since = now + delay;
    if since.is_finite() { since } else { now }
}

impl LoopTrack {
    pub fn new(spec: LoopSpec, now: f64) -> Self {
        assert!(spec.period.is_finite() && spec.period > 0.0);
        assert!(spec.delay.is_finite() && spec.delay >= 0.0);
        Self { spec, times: None, phase: Phase::Playing { since: playing_since(now, spec.delay) }, phase0: 0.0,
            amplitude: Animated::new(1.0).with_class(PropClass::Opacity) }
    }
    /// Starts a track whose slide loop (`LoopKind::Slide`, `LoopKind::SlideEased`, or `LoopKind::SlidePaced`) plays
    /// `times` periods and then rests at its end pose (`to`), matching CSS
    /// `animation-iteration-count` with `animation-fill-mode: forwards`.
    ///
    /// `times == 0` rests immediately at `to` with no active frames. Under Reduce Motion a finite
    /// slide lands at `to` instead of holding its midpoint (an [`LoopSpec::essential`] one plays
    /// out). Non-slide loop kinds ignore `times`.
    ///
    /// ```
    /// use rune_motion::{Easing, LoopSpec, LoopTrack};
    ///
    /// let spec = LoopSpec::slide(0.5, [0.0, 0.0], [2.0, 0.0]).easing(Easing::LINEAR);
    /// let track = LoopTrack::with_times(spec, 2, 0.0);
    /// assert!(track.active(0.75));
    /// assert!(!track.active(1.0));
    /// assert_eq!(track.offset(1.0, false), Some([2.0, 0.0]));
    /// ```
    pub fn with_times(spec: LoopSpec, times: u32, now: f64) -> Self {
        assert!(spec.period.is_finite() && spec.period > 0.0);
        assert!(spec.delay.is_finite() && spec.delay >= 0.0);
        let times = supports_times(spec.kind).then_some(times);
        let phase = if times == Some(0) { Phase::Done { reported: false } } else { Phase::Playing { since: playing_since(now, spec.delay) } };
        Self { spec, times, phase, phase0: 0.0,
            amplitude: Animated::new(1.0).with_class(PropClass::Opacity) }
    }
    /// The spec this track was created or last retimed with.
    pub const fn spec(&self) -> LoopSpec {
        self.spec
    }
    /// [`LoopSpec::held`] for this track's spec: reduced motion holds it at its calm pose. A
    /// track outlives the element's loop while it cools, so ask the track, not the element.
    pub const fn held(&self, reduced_motion: bool) -> bool {
        self.spec.held(reduced_motion)
    }
    /// Whether the track is [`Self::held`] and its held pose no longer changes with time: its
    /// kind ignores the envelope [`Self::enabled`] eases when held (an opacity cycle, a rotation,
    /// an opacity pulse, a one-shot sequence or shadow sequence), or the envelope has settled. A
    /// held scale, slide, repeating sequence or repeating shadow whose envelope is still easing
    /// (its element dropped the loop, or took it back) keeps moving, so it still needs frames.
    ///
    /// ```
    /// use rune_motion::{LoopSpec, LoopTrack};
    ///
    /// let mut pulse = LoopTrack::new(LoopSpec::scale(1.0, 0.0, 0.9, 1.1), 0.0);
    /// assert!(pulse.held_still(0.0, true));
    /// assert!(!pulse.held_still(0.0, false));
    /// pulse.enabled(false, 0.0);
    /// assert!(!pulse.held_still(0.05, true));
    /// assert!(pulse.held_still(5.0, true));
    /// ```
    pub fn held_still(&self, now: f64, reduced_motion: bool) -> bool {
        self.held(reduced_motion) && (self.ignores_envelope() || !now.is_finite() || self.amplitude.is_settled(now))
    }
    fn ignores_envelope(&self) -> bool {
        match self.spec.kind {
            LoopKind::OpacityCycle(_)
            | LoopKind::Rotation
            | LoopKind::RotationPaced { .. }
            | LoopKind::ConicAngle
            | LoopKind::ConicAnglePaced { .. }
            | LoopKind::DashPhase
            | LoopKind::DashPhasePaced { .. }
            | LoopKind::Opacity { .. } => true,
            LoopKind::Sequence(frames) => !frames.is_repeating(),
            LoopKind::Shadow(frames) => !frames.is_repeating(),
            _ => false,
        }
    }
    /// Whether a finite track has played to its end and its resting pose no longer changes with
    /// time (for a finite slide, also once its [`Self::enabled`] envelope has settled). Periodic
    /// tracks, delayed tracks waiting on [`Self::pending_start`], and tracks still mid-play return
    /// `false`.
    pub fn has_ended(&self, now: f64) -> bool {
        if !self.is_finite() {
            return false;
        }
        let done = match self.phase {
            Phase::Done { .. } => true,
            Phase::Playing { since } => now.is_finite() && now >= since + self.total_duration(),
        };
        done && (self.ignores_envelope() || !now.is_finite() || self.amplitude.is_settled(now))
    }
    /// The finite repetition count for a slide track, or `None` when the loop repeats forever.
    ///
    /// ```
    /// use rune_motion::{LoopSpec, LoopTrack};
    /// let track = LoopTrack::with_times(LoopSpec::slide(0.5, [0.0, 0.0], [1.0, 0.0]), 2, 0.0);
    /// assert_eq!(track.times(), Some(2));
    /// ```
    pub const fn times(&self) -> Option<u32> {
        self.times
    }
    /// Whether this track has an end: a one-shot `Sequence` or a slide with a finite `times`
    /// count plays out and then rests.
    ///
    /// ```
    /// use rune_motion::{LoopSpec, LoopTrack};
    /// let finite = LoopTrack::with_times(LoopSpec::slide(0.5, [0.0, 0.0], [1.0, 0.0]), 1, 0.0);
    /// assert!(finite.is_finite());
    /// assert!(!LoopTrack::new(LoopSpec::rotation(1.0), 0.0).is_finite());
    /// ```
    pub fn is_finite(&self) -> bool {
        matches!(self.spec.kind, LoopKind::Sequence(frames) if !frames.is_repeating())
            || matches!(self.spec.kind, LoopKind::Shadow(frames) if !frames.is_repeating())
            || (supports_times(self.spec.kind) && self.times.is_some())
    }
    fn total_duration(&self) -> f64 {
        match self.times {
            Some(n) if supports_times(self.spec.kind) => self.spec.period * f64::from(n),
            _ => self.spec.period,
        }
    }
    pub fn phase(&self, now: f64) -> f64 {
        let since = match self.phase {
            Phase::Playing { since } => since,
            // A played-out finite track rests at its end pose.
            Phase::Done { .. } => return 1.0,
        };
        if !now.is_finite() {
            return if self.is_finite() {
                if now == f64::INFINITY { 1.0 } else { 0.0 }
            } else {
                self.phase0
            };
        }
        if self.is_finite() {
            if supports_times(self.spec.kind) {
                let n = self.times.unwrap_or(0);
                if n == 0 { return 1.0; }
                let elapsed = now - since;
                let total = self.spec.period * f64::from(n);
                if elapsed >= total || now >= since + total {
                    return 1.0;
                }
                if elapsed <= 0.0 { return 0.0; }
                let cycles = elapsed / self.spec.period;
                return if cycles.is_finite() { cycles.rem_euclid(1.0) } else { 0.0 };
            }
            if now >= since + self.spec.period {
                return 1.0;
            }
            let frac = (now - since) / self.spec.period;
            return if frac.is_nan() { 0.0 } else { frac.clamp(0.0, 1.0) };
        }
        let total = self.phase0 + (now - since).max(0.0) / self.spec.period;
        if total.is_finite() { total.rem_euclid(1.0) } else { self.phase0 }
    }
    /// Preserve the presented phase when changing speed. An unchanged spec is a no-op.
    pub fn retime(&mut self, spec: LoopSpec, now: f64) {
        self.retime_with_times(spec, self.times, now);
    }
    /// [`Self::retime`], also updating a slide's finite repetition count (`None` for infinite).
    /// An unchanged `(spec, times)` is a no-op; switching to, from, or between finite specs
    /// restarts the track from `now`.
    ///
    /// ```
    /// use rune_motion::{LoopSpec, LoopTrack};
    /// let spec = LoopSpec::slide(0.5, [0.0, 0.0], [1.0, 0.0]);
    /// let mut track = LoopTrack::with_times(spec, 1, 0.0);
    /// track.retime_with_times(spec, Some(2), 1.0);
    /// assert!(track.active(1.5));
    /// ```
    pub fn retime_with_times(&mut self, spec: LoopSpec, times: Option<u32>, now: f64) {
        self.retime_with_times_at(spec, times, now, now);
    }
    /// Like [`Self::retime_with_times`], but starts any restarted finite track at `start`
    /// (the frame's presented time) while preserving a periodic track's phase at `now`.
    pub fn retime_with_times_at(
        &mut self,
        spec: LoopSpec,
        times: Option<u32>,
        now: f64,
        start: f64,
    ) {
        assert!(spec.period.is_finite() && spec.period > 0.0);
        let times = times.filter(|_| supports_times(spec.kind));
        if self.spec == spec && self.times == times { return; }
        let new_finite = matches!(spec.kind, LoopKind::Sequence(frames) if !frames.is_repeating())
            || matches!(spec.kind, LoopKind::Shadow(frames) if !frames.is_repeating())
            || times.is_some();
        if self.is_finite() || new_finite {
            *self = match times {
                Some(n) => Self::with_times(spec, n, start),
                None => Self::new(spec, start),
            };
            return;
        }
        self.phase0 = self.phase(now);
        if now.is_finite()
            && let Phase::Playing { since } = &mut self.phase
        {
            *since = now.max(*since);
        }
        self.spec = spec;
        self.times = None;
    }
    /// Cool to rest without stopping or resetting phase. Reversal inherits envelope velocity.
    /// A finite track that cooled mid-play carries on from where its phase had reached; one
    /// that played out stays `Done` and does not replay.
    /// Whether this track is currently enabled (`amplitude.target() > 0.0`).
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.amplitude.target() > 0.0
    }
    pub fn enabled(&mut self, enabled: bool, now: f64) {
        self.set_enabled(enabled, now, false);
    }
    /// [`Self::enabled`], snapping the amplitude envelope immediately when `snap` is `true`
    /// (for Reduce Motion and instant/settled commits so cooling never leaks a `0.18 s` spring
    /// or freezes mid-pose when loop wakes are suppressed).
    pub fn set_enabled(&mut self, enabled: bool, now: f64, snap: bool) {
        let target = if enabled { 1.0 } else { 0.0 };
        if snap || !now.is_finite() {
            self.amplitude.set(target);
        } else {
            self.amplitude.animate_to(target, Spring::new(0.18, 0.0), now);
        }
    }
    /// Moves the track onto a clock reading `delta` more, at the same place.
    /// Non-finite offsets are ignored.
    pub fn shift(&mut self, delta: f64) {
        if !delta.is_finite() { return; }
        if let Phase::Playing { since } = &mut self.phase { *since += delta; }
        self.amplitude.shift(delta);
    }
    /// Moves a periodic loop — or a finite track opted in via [`LoopSpec::follow_clock`] — `dt`
    /// further along its timeline for time its clock didn't see; a loop still waiting starts `dt`
    /// sooner. Other finite tracks keep their place. Non-finite steps are ignored.
    pub fn advance(&mut self, dt: f64) {
        if !dt.is_finite() { return; }
        if (!self.is_finite() || self.spec.follow_clock)
            && let Phase::Playing { since } = &mut self.phase
        {
            *since -= dt;
        }
    }
    /// Lands a finite track at its end pose (an explicit settle, or reduced motion holding it);
    /// periodic loops keep their phase.
    pub fn finish(&mut self) {
        if self.is_finite() && !matches!(self.phase, Phase::Done { .. }) {
            self.phase = Phase::Done { reported: false };
        }
    }
    /// Whether this track is a finite (non-repeating) [`LoopKind::Sequence`].
    #[inline]
    pub fn is_one_shot_sequence(&self) -> bool {
        matches!(self.spec.kind, LoopKind::Sequence(frames) if !frames.is_repeating())
    }
    /// Whether [`Self::take_sequence_end`] has already reported this play's completion.
    #[inline]
    pub fn sequence_end_reported(&self) -> bool {
        matches!(self.phase, Phase::Done { reported: true })
    }
    /// Returns `true` once when an enabled one-shot [`LoopKind::Sequence`] has ended by `now`.
    /// Subsequent calls return `false` until the track is replaced via [`Self::retime`].
    pub fn take_sequence_end(&mut self, now: f64) -> bool {
        if !self.is_enabled() || !self.is_one_shot_sequence() || self.sequence_end_reported() || !self.has_ended(now) {
            return false;
        }
        self.phase = Phase::Done { reported: true };
        true
    }
    pub fn active(&self, now: f64) -> bool {
        if !now.is_finite() {
            return false;
        }
        match self.phase {
            Phase::Done { .. } => false,
            // A cooled finite track keeps its phase clock but draws nothing, so it asks for no
            // frames.
            Phase::Playing { since } if self.is_finite() => {
                self.amplitude.target() > 0.0 && now >= since && now < since + self.total_duration()
            }
            Phase::Playing { since } => {
                (self.amplitude.target() > 0.0 && now >= since) || !self.amplitude.is_settled(now)
            }
        }
    }
    /// The animation-clock instant to wake at; no frames are needed before it.
    pub fn pending_start(&self, now: f64) -> Option<f64> {
        if !now.is_finite() {
            return None;
        }
        match self.phase {
            Phase::Playing { since } if self.amplitude.target() > 0.0 && now < since => Some(since),
            _ => None,
        }
    }
    /// Remaining track-clock seconds while an active `SlideEased` or `SlidePaced` track sits
    /// inside a flat [`Easing::Piecewise`] or [`Easing::Steps`] dwell segment (extending across `1.0 -> 0.0` when
    /// another period follows at the same eased value). Returns `None` while delayed, finished,
    /// cooling its amplitude envelope, moving, or within floating-point epsilon of the segment's
    /// end so callers never arm a zero-duration busy wake.
    pub fn dwell_remaining(&self, now: f64) -> Option<f64> {
        let easing = match self.spec.kind {
            LoopKind::SlideEased { easing, .. } | LoopKind::SlidePaced { easing, .. } => easing,
            _ => return None,
        };
        if !matches!(easing, Easing::Piecewise(_) | Easing::Steps(_, _)) {
            return None;
        }
        if !now.is_finite() || !self.active(now) || !self.amplitude.is_settled(now) {
            return None;
        }
        let Phase::Playing { since } = self.phase else { return None };
        if now < since {
            return None;
        }
        let p = self.phase(now);
        if !p.is_finite() || !(0.0..1.0).contains(&p) {
            return None;
        }
        let end = easing.flat_segment_end(p)?;
        let mut rem_phase = end - p;
        if end >= 1.0 {
            let can_wrap = match self.times {
                None => true,
                Some(n) => {
                    let total = self.spec.period * f64::from(n);
                    let after_wrap = (now - since) + rem_phase * self.spec.period;
                    after_wrap < total - self.spec.period * 1e-9
                }
            };
            if can_wrap
                && easing.eval(p as f32) == easing.eval(0.0)
                && let Some(head_end) = easing.flat_segment_end(0.0)
                && head_end < 1.0
            {
                rem_phase += head_end;
            }
        }
        let mut rem = rem_phase * self.spec.period;
        if let Some(n) = self.times {
            let left = self.spec.period * f64::from(n) - (now - since);
            rem = rem.min(left);
        }
        let eps = (self.spec.period * 1e-12).max(1e-9);
        (rem.is_finite() && rem > eps).then_some(rem)
    }
    /// A paced loop's timer interval. Continuous tracks use the host's frame request.
    pub fn frame_interval(&self) -> Option<f64> {
        match self.spec.kind {
            LoopKind::OpacityCycle(c) => c.frame_interval(),
            LoopKind::RotationPaced { fps }
            | LoopKind::ConicAnglePaced { fps }
            | LoopKind::DashPhasePaced { fps }
            | LoopKind::ScalePaced { fps, .. }
            | LoopKind::SlidePaced { fps, .. } => {
                let hz = normalize_fps(fps);
                (hz != Cycle::DISPLAY_RATE).then(|| 1.0 / f64::from(hz))
            }
            LoopKind::Sequence(s) => {
                let hz = normalize_sequence_fps(s.fps);
                (hz != Cycle::DISPLAY_RATE).then(|| 1.0 / f64::from(hz))
            }
            LoopKind::Shadow(s) => {
                let hz = normalize_sequence_fps(s.fps);
                (hz != Cycle::DISPLAY_RATE).then(|| 1.0 / f64::from(hz))
            }
            _ => None,
        }
    }
    /// Opacity multiplier or clockwise radians. Reduced motion uses the calm first pose, unless the
    /// loop is [`LoopSpec::essential`]: every sampler here takes the window's flag and holds only
    /// a track that is [`Self::held`].
    pub fn sample(&self, now: f64, reduced: bool) -> f32 {
        self.sample_at(now, now, reduced)
    }
    pub fn sample_at(&self, now: f64, wall: f64, reduced: bool) -> f32 {
        let reduced = self.held(reduced);
        let phase = if reduced { 0.0 } else { self.phase(now) as f32 };
        match self.spec.kind {
            LoopKind::Sequence(_) => self.pose(now, reduced).unwrap().opacity,
            LoopKind::OpacityCycle(c) => if reduced { c.still } else { c.sample(wall) },
            LoopKind::Rotation
            | LoopKind::RotationPaced { .. }
            | LoopKind::ConicAngle
            | LoopKind::ConicAnglePaced { .. } => phase * core::f32::consts::TAU,
            LoopKind::DashPhase | LoopKind::DashPhasePaced { .. } => phase,
            LoopKind::Slide { .. } | LoopKind::SlideEased { .. } | LoopKind::SlidePaced { .. }
            | LoopKind::Scale { .. } | LoopKind::ScalePaced { .. }
            | LoopKind::Shadow(_) => 1.0,
            LoopKind::Opacity { low, high } => {
                let triangle = if phase < 0.5 { phase * 2.0 } else { (1.0 - phase) * 2.0 };
                low + (high - low) * Easing::EASE_IN_OUT.eval(triangle) * self.amplitude.sample(now)
            }
        }
    }
    /// Scale multiplier for a `Scale`, `ScalePaced` or `Sequence` loop; `None` for other kinds.
    /// Reduced motion holds the calm first pose of a held track; removing a periodic loop cools
    /// toward `1.0`.
    pub fn scale(&self, now: f64, reduced: bool) -> Option<f32> {
        let reduced = self.held(reduced);
        match self.spec.kind {
            LoopKind::Scale { low, high } | LoopKind::ScalePaced { low, high, .. } => {
                let phase = if reduced { 0.0 } else { self.phase(now) as f32 };
                let triangle = if phase < 0.5 { phase * 2.0 } else { (1.0 - phase) * 2.0 };
                let raw = (low + (high - low) * Easing::EASE_IN_OUT.eval(triangle)).max(0.0);
                let a = self.amplitude.sample(now);
                Some((1.0 + (raw - 1.0) * a).max(0.0))
            }
            LoopKind::Sequence(_) => self.pose(now, reduced).map(|p| p.scale),
            _ => None,
        }
    }
    /// Sampled box-shadow keyframe and cooling weight (`0.0..=1.0`) for a `Shadow` track;
    /// `None` for other kinds or a [`ShadowSequence::release`] track that isn't playing.
    pub fn shadow_pose(&self, now: f64, reduced: bool) -> Option<(ShadowBeat, f32)> {
        let LoopKind::Shadow(frames) = self.spec.kind else { return None };
        let reduced = self.held(reduced);
        match frames.mode {
            SequenceMode::Repeating => {
                let at = if reduced { 0.0 } else { self.phase(now) * frames.duration() };
                let a = self.amplitude.sample(now).clamp(0.0, 1.0);
                Some((frames.sample(at), a))
            }
            SequenceMode::Release if reduced || !self.active(now) => None,
            SequenceMode::Hold | SequenceMode::Release => {
                let at = if reduced || matches!(self.phase, Phase::Done { .. }) { frames.duration() } else { self.phase(now) * frames.duration() };
                Some((frames.sample(at), 1.0))
            }
        }
    }
    /// A `Slide`'s offset in fractions of the node's own size.
    pub fn offset(&self, now: f64, reduced: bool) -> Option<[f32; 2]> {
        let (from, to, easing) = match self.spec.kind {
            LoopKind::Slide { from, to } => (from, to, Easing::EASE_IN_OUT),
            LoopKind::SlideEased { from, to, easing }
            | LoopKind::SlidePaced { from, to, easing, .. } => (from, to, easing),
            _ => return None,
        };
        let reduced = self.held(reduced);
        let t = if reduced {
            if self.times.is_some() { easing.eval(1.0) } else { 0.5 }
        } else {
            easing.eval(self.phase(now) as f32)
        };
        let a = self.amplitude.sample(now);
        Some([0, 1].map(|i| (from[i] + (to[i] - from[i]) * t) * a))
    }
    /// A moving [`Sequence`]'s translate (points) and rotate (radians) now; `None` for other
    /// kinds and for sequences that only fade and scale. Once the element drops the sequence
    /// ([`Self::enabled`] `false`) it lets go at once, one-shot or repeating, so the element's
    /// own offset and rotation spring it home.
    pub fn motion(&self, now: f64, reduced: bool) -> Option<([f32; 2], f32)> {
        let LoopKind::Sequence(frames) = self.spec.kind else { return None };
        if !frames.moves() || self.amplitude.target() <= 0.0 { return None; }
        self.pose(now, reduced).map(|p| (p.translate, p.rotate))
    }
    /// A `Rotation` or `RotationPaced` loop's clockwise turn (radians) now; `None` for other
    /// kinds or once the element drops the loop (`amplitude.target() <= 0.0`), so commit can
    /// spring the element's rotation back home.
    pub fn rotation(&self, now: f64, reduced: bool) -> Option<f32> {
        if !matches!(self.spec.kind, LoopKind::Rotation | LoopKind::RotationPaced { .. })
            || self.amplitude.target() <= 0.0
        {
            return None;
        }
        Some(self.sample(now, reduced))
    }
    pub fn pose(&self, now: f64, reduced: bool) -> Option<Beat> {
        let LoopKind::Sequence(frames) = self.spec.kind else { return None };
        let reduced = self.held(reduced);
        match frames.mode {
            SequenceMode::Repeating => {
                let at = if reduced { 0.0 } else { self.phase(now) * frames.duration() };
                let mut p = frames.sample(at);
                let a = self.amplitude.sample(now);
                if a < 1.0 {
                    p.opacity = 1.0 + (p.opacity - 1.0) * a;
                    p.scale = (1.0 + (p.scale - 1.0) * a).max(0.0);
                    p.translate = p.translate.map(|v| v * a);
                    p.rotate *= a;
                }
                Some(p)
            }
            SequenceMode::Release if reduced || !self.active(now) => Some(frames.rest()),
            SequenceMode::Hold | SequenceMode::Release => {
                let at = if reduced || matches!(self.phase, Phase::Done { .. }) { frames.duration() } else { self.phase(now) * frames.duration() };
                Some(frames.sample(at))
            }
        }
    }
}

#[cfg(test)]
#[path = "looping_tests.rs"]
mod tests;
