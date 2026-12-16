//! A notched mouse wheel's motion: Chromium's `kInverseDelta` ease-in-out by default
//! (`cc/animation/scroll_offset_animation_curve.cc`: 200 ms for 120 device pixels or less,
//! 100 ms for 480 or more, on `cubic-bezier(0.42, 0, 0.58, 1)`), or a fast-start critically
//! damped spring (`0.24 s`), custom cubic Bézier, or custom `Spring` chosen via
//! `App::wheel_curve` / `Tx::set_wheel_curve`.
//!
//! Each notch moves the target; a notch that arrives mid-motion retargets from the current
//! position while keeping velocity, so stacked notches flow as one motion and a notch back
//! turns round without a jump. Sampled at whatever time each frame steps, so it runs at the
//! display's rate.
use rune_motion::{CubicBezier, Spring};

/// Frames of 60 Hz a Bézier wheel ease lasts at most and at least, and the distances in device
/// pixels where it starts and stops shortening (`kInverseDelta*`).
const LONGEST: f64 = 12.0;
const SHORTEST: f64 = 6.0;
const RAMP_START: f64 = 120.0;
const RAMP_END: f64 = 480.0;
/// Closer than this (in device pixels) is there (`kEpsilon`).
const THERE: f64 = 0.01;
/// Displacement (points) within which a spring wheel ease lands (velocity under 40× that),
/// matching `scroll_offset::glide_axis`.
const SPRING_LAND: f32 = 0.1;
/// Hard time cap (seconds) so a degenerate spring ease can never spin forever.
const SPRING_MAX_T: f64 = 120.0;
/// Chromium's default ease-in-out control points.
const CHROMIUM_BEZIER: CubicBezier = CubicBezier::new(0.42, 0.0, 0.58, 1.0);

/// How whole mouse-wheel notches ease to their target when
/// [`App::wheel_glide`](crate::App::wheel_glide) is enabled (default [`WheelCurve::Chromium`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum WheelCurve {
    /// Chromium's `kInverseDelta` ease-in-out (`cubic-bezier(0.42, 0, 0.58, 1)` over 100–200 ms,
    /// shortening as distance grows). Matches Chrome on macOS, Windows, and Linux.
    #[default]
    Chromium,
    /// Fast-starting critically damped spring (`Spring::new(0.24, 0.0)`): reaches 10% of a
    /// notch in ~21 ms and halfway in ~65 ms while keeping peak per-frame steps near Chromium's.
    FastStart,
    /// Custom cubic Bézier timing function `cubic-bezier(x1, y1, x2, y2)` over Chromium's
    /// distance-scaled duration (100–200 ms). `x1` and `x2` are clamped to `[0, 1]`; non-finite
    /// parameters fall back to [`WheelCurve::Chromium`].
    CubicBezier(f32, f32, f32, f32),
    /// Custom analytic spring ([`Spring`]). Retargeted notches keep velocity without
    /// overshooting when sent nearer; invalid parameters fall back to [`WheelCurve::FastStart`].
    Spring(Spring),
}

impl WheelCurve {
    /// The critically damped spring backing [`WheelCurve::FastStart`].
    pub const FAST_START_SPRING: Spring = Spring::new(0.24, 0.0);
}

#[inline]
fn sanitize_bezier(x1: f32, y1: f32, x2: f32, y2: f32) -> CubicBezier {
    if x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite() {
        CubicBezier::new(x1, y1, x2, y2)
    } else {
        CHROMIUM_BEZIER
    }
}

#[inline]
fn sanitize_spring(s: Spring) -> Spring {
    if s.duration.is_finite()
        && s.duration > 0.0
        && s.duration < 1e4
        && s.bounce.is_finite()
        && s.bounce > -1.0
        && s.bounce < 1.0
    {
        s
    } else {
        WheelCurve::FAST_START_SPRING
    }
}

#[inline]
fn clamp_max(max: f64) -> f64 {
    if max.is_finite() && max > 0.0 { max } else { 0.0 }
}

#[inline]
fn clean_pos(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

#[inline]
fn clean_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 { scale } else { 1.0 }
}

/// Active curve mechanics for one [`WheelEase`].
#[derive(Clone, Copy, Debug, PartialEq)]
enum CurveKind {
    Bezier {
        /// Base curve for fresh segments from rest.
        base: CubicBezier,
        /// Active segment curve (may adjust its initial tangent on retarget).
        ease: CubicBezier,
        /// Segment duration in seconds.
        duration: f64,
    },
    Spring {
        spring: Spring,
        /// Initial velocity at `t = 0` of this segment (points per second).
        v0: f64,
        /// True once the spring has settled within `SPRING_LAND` or was landed immediately.
        landed: bool,
    },
}

impl CurveKind {
    fn curve(self) -> WheelCurve {
        match self {
            CurveKind::Bezier { base, .. } => {
                if base == CHROMIUM_BEZIER {
                    WheelCurve::Chromium
                } else {
                    WheelCurve::CubicBezier(base.x1, base.y1, base.x2, base.y2)
                }
            }
            CurveKind::Spring { spring, .. } => WheelCurve::Spring(spring),
        }
    }
}

/// One notched wheel's ease from `from` to `to` (offsets in points), `t` seconds into its
/// current segment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WheelEase {
    from: f64,
    to: f64,
    t: f64,
    kind: CurveKind,
    /// Set since a notch began from rest until its first non-catch-up frame: time a frame
    /// catches up for motion that was already running is none of its.
    fresh: bool,
    /// The offset it last put the viewport at: one that differs when the ease next steps was
    /// moved under it (rows above measured or arrived, an anchor kept what's on screen).
    applied: f64,
    /// Its target was the viewport's end when a notch set it: a stick-to-bottom viewport whose end
    /// grows under it (a reply streaming) takes its target with the end, and lands pinned.
    to_end: bool,
    /// Explicitly detached via `Tx::release_stick_bottom` while this ease was running: do not
    /// follow bottom growth or re-pin upon landing even if the ease finishes at `st.max`.
    released_pin: bool,
}

impl WheelEase {
    /// An ease from `from` to `to`, `scale` device pixels to a point, following `curve`.
    pub(crate) fn new(from: f64, to: f64, scale: f64, curve: WheelCurve) -> Self {
        let from = clean_pos(from, 0.0);
        if !to.is_finite() {
            return Self::still(from, curve);
        }
        let delta = to - from;
        if !delta.is_finite() {
            return Self::still(to, curve);
        }
        let scale = clean_scale(scale);
        let kind = match curve {
            WheelCurve::Chromium => CurveKind::Bezier {
                base: CHROMIUM_BEZIER,
                ease: CHROMIUM_BEZIER,
                duration: duration(delta, scale),
            },
            WheelCurve::CubicBezier(x1, y1, x2, y2) => {
                let base = sanitize_bezier(x1, y1, x2, y2);
                CurveKind::Bezier {
                    base,
                    ease: base,
                    duration: duration(delta, scale),
                }
            }
            WheelCurve::FastStart => CurveKind::Spring {
                spring: WheelCurve::FAST_START_SPRING,
                v0: 0.0,
                landed: false,
            },
            WheelCurve::Spring(s) => CurveKind::Spring {
                spring: sanitize_spring(s),
                v0: 0.0,
                landed: false,
            },
        };
        WheelEase {
            from,
            to,
            t: 0.0,
            kind,
            fresh: true,
            applied: from,
            to_end: false,
            released_pin: false,
        }
    }

    /// No ease, at rest at `at`: where a notch's ease starts from when none is running. It is
    /// finished, so a notch that sends it nowhere new moves nothing and changes no mode.
    pub(crate) fn still(at: f64, curve: WheelCurve) -> Self {
        let at = clean_pos(at, 0.0);
        let kind = match curve {
            WheelCurve::Chromium => CurveKind::Bezier {
                base: CHROMIUM_BEZIER,
                ease: CHROMIUM_BEZIER,
                duration: 0.0,
            },
            WheelCurve::CubicBezier(x1, y1, x2, y2) => {
                let base = sanitize_bezier(x1, y1, x2, y2);
                CurveKind::Bezier {
                    base,
                    ease: base,
                    duration: 0.0,
                }
            }
            WheelCurve::FastStart => CurveKind::Spring {
                spring: WheelCurve::FAST_START_SPRING,
                v0: 0.0,
                landed: true,
            },
            WheelCurve::Spring(s) => CurveKind::Spring {
                spring: sanitize_spring(s),
                v0: 0.0,
                landed: true,
            },
        };
        WheelEase {
            from: at,
            to: at,
            t: 0.0,
            kind,
            fresh: false,
            applied: at,
            to_end: false,
            released_pin: false,
        }
    }

    /// The viewport's offset is `offset` before the ease steps: whatever moved it since the ease
    /// last did (rows above measured, an anchor holding what's on screen) moves the whole ease
    /// with it, so the content under the reader doesn't jump back (Chromium's `ApplyAdjustment`).
    pub(crate) fn follow(&mut self, offset: f64) {
        if !offset.is_finite() {
            return;
        }
        let applied = clean_pos(self.applied, offset);
        let moved = offset - applied;
        if !moved.is_finite() {
            self.land_at(offset);
            self.applied = offset;
            return;
        }
        if moved != 0.0 {
            let from = self.from + moved;
            let to = self.to + moved;
            if !from.is_finite() || !to.is_finite() {
                self.land_at(offset);
                self.applied = offset;
                return;
            }
            self.from = from;
            self.to = to;
            self.applied = offset;
        } else if !self.applied.is_finite() {
            self.applied = offset;
        }
    }

    /// The ease put the viewport at `offset`.
    pub(crate) fn applied(&mut self, offset: f64) {
        if offset.is_finite() {
            self.applied = offset;
        }
    }

    /// Where it heads.
    pub(crate) fn target(&self) -> f64 {
        self.to
    }

    /// Whether a notch sent it to the viewport's end (`Self::aimed_at_end`).
    pub(crate) fn ends_at_end(&self) -> bool {
        self.to_end
    }

    /// A notch sent it to the end: the viewport's end when `at_end`.
    pub(crate) fn aimed_at_end(&mut self, at_end: bool) {
        self.to_end = at_end;
        if at_end {
            self.released_pin = false;
        }
    }

    /// Explicit `Tx::release_stick_bottom` detachment while this ease is in flight: stops chasing
    /// bottom growth and keeps the viewport detached when the ease lands.
    pub(in crate::runtime) fn release_pin(&mut self) {
        self.to_end = false;
        self.released_pin = true;
    }

    /// Whether this ease was explicitly detached via [`Self::release_pin`].
    pub(in crate::runtime) fn was_released(&self) -> bool {
        self.released_pin
    }

    /// The offset now.
    pub(crate) fn value(&self) -> f64 {
        match self.kind {
            CurveKind::Bezier { ease, duration, .. } => {
                if duration <= 0.0 || self.t >= duration {
                    return self.to;
                }
                let (y, _) = ease.eval_with_slope((self.t / duration) as f32);
                self.from + (self.to - self.from) * f64::from(y)
            }
            CurveKind::Spring { spring, v0, landed } => {
                if landed {
                    return self.to;
                }
                if self.t <= 0.0 {
                    return self.from;
                }
                let (d, _) =
                    spring.sample((self.from - self.to) as f32, v0 as f32, 0.0, self.t as f32);
                self.to + f64::from(d)
            }
        }
    }

    /// Its speed now, in points a second.
    pub(crate) fn velocity(&self) -> f64 {
        match self.kind {
            CurveKind::Bezier { ease, duration, .. } => {
                if duration <= 0.0 || self.t >= duration {
                    return 0.0;
                }
                let (_, slope) = ease.eval_with_slope((self.t / duration) as f32);
                f64::from(slope) * (self.to - self.from) / duration
            }
            CurveKind::Spring { spring, v0, landed } => {
                if landed {
                    return 0.0;
                }
                if self.t <= 0.0 {
                    return v0;
                }
                let (_, v) =
                    spring.sample((self.from - self.to) as f32, v0 as f32, 0.0, self.t as f32);
                f64::from(v)
            }
        }
    }

    /// Whether this ease has not yet taken its first real frame step since starting from rest.
    #[inline]
    pub(crate) fn is_fresh(&self) -> bool {
        self.fresh
    }

    /// It has reached its target.
    pub(crate) fn done(&self) -> bool {
        match self.kind {
            CurveKind::Bezier { duration, .. } => self.t >= duration,
            CurveKind::Spring { landed, .. } => landed,
        }
    }

    /// Steps it `dt` seconds on: a frame's own step, or (`catch_up`) the time a frame charges to
    /// motion already running, which a notch that came since then doesn't take.
    pub(crate) fn advance(&mut self, dt: f64, catch_up: bool) {
        // Landing at once (reduced motion, or an app that turned the glide off) lands whatever.
        if dt == f64::INFINITY {
            self.fresh = false;
            match &mut self.kind {
                CurveKind::Bezier { duration, .. } => self.t = clamp_max(*duration),
                CurveKind::Spring { landed, .. } => *landed = true,
            }
            return;
        }
        // A step of nothing (a commit's `step_scroll(0.0)`), negative, or non-finite dt is ignored.
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        // A Bézier ease from rest starts at its first frame, as Chromium's does (the animation's
        // start time is that frame's, so the first frame after a notch draws where it was and the
        // next frame moves). A spring ease skips pre-notch catch-up time and steps immediately on
        // its first real frame for fast-start responsiveness.
        if self.fresh {
            if catch_up {
                return;
            }
            self.fresh = false;
            if matches!(self.kind, CurveKind::Bezier { .. }) {
                return;
            }
        }
        match &mut self.kind {
            CurveKind::Bezier { duration, .. } => {
                self.t = (clean_pos(self.t, 0.0) + dt).min(clamp_max(*duration));
            }
            CurveKind::Spring { spring, v0, landed } => {
                if *landed {
                    return;
                }
                self.t = clean_pos(self.t, 0.0) + dt;
                let (d, v) =
                    spring.sample((self.from - self.to) as f32, *v0 as f32, 0.0, self.t as f32);
                if !d.is_finite()
                    || !v.is_finite()
                    || (d.abs() < SPRING_LAND && v.abs() < 40.0 * SPRING_LAND)
                    || self.t >= SPRING_MAX_T
                {
                    *landed = true;
                }
            }
        }
    }

    /// Sends it on to `to` from where it is now, keeping its current curve kind and speed.
    /// Returns false when it's already there and nothing is left to move.
    pub(crate) fn retarget(&mut self, to: f64, scale: f64) -> bool {
        self.retarget_with(to, scale, self.kind.curve())
    }

    /// Sends it on to `to` from where it is now on `curve`, keeping its speed (`UpdateTarget`).
    /// Returns false when it's already there and nothing is left to move.
    pub(crate) fn retarget_with(&mut self, to: f64, scale: f64, curve: WheelCurve) -> bool {
        // What it last put the viewport at stays: a new segment starts from there.
        let applied = self.applied;
        let moving = self.send_to(to, scale, curve);
        self.applied = applied;
        moving
    }

    /// Keeps both the ease's target and its current position inside `[lo, hi]` when the viewport's
    /// scroll bounds shrink underneath an active wheel glide.
    ///
    /// If the current value was overtaken past a bound (`value() > hi` or `value() < lo`):
    /// - When the clamped target sits at that bound (or within `THERE` device pixels), lands
    ///   immediately at the bound so the ease completes on this frame instead of retaining a stale
    ///   out-of-bounds origin (`from > hi`) that would jump back if `hi` grows next frame.
    /// - Otherwise rebases the active segment from the bound toward the clamped target, capping a
    ///   Bézier segment's duration to its remaining time so repeated collapse frames never stretch
    ///   ease duration, and preserving only velocity already moving toward the target.
    pub(in crate::runtime) fn clamp_bounds(&mut self, lo: f64, hi: f64, scale: f64) {
        let lo = clean_pos(lo, 0.0);
        let hi = clean_pos(hi, lo).max(lo);
        let scale = clean_scale(scale);
        let to = clean_pos(self.to, lo).clamp(lo, hi);
        let cur = clean_pos(self.value(), to);
        if cur > hi || cur < lo || !self.from.is_finite() || !self.to.is_finite() {
            let edge = cur.clamp(lo, hi);
            let delta = to - edge;
            if self.done() || !delta.is_finite() || (delta * scale).abs() < THERE {
                self.land_at(edge);
                self.applied = edge;
                return;
            }
            let v = if self.fresh && self.t == 0.0 {
                0.0
            } else {
                let v = clean_pos(self.velocity(), 0.0);
                if v * delta > 0.0 { v } else { 0.0 }
            };
            match self.kind {
                CurveKind::Bezier { base, duration: prev_dur, .. } => {
                    let remaining = (clamp_max(prev_dur) - clean_pos(self.t, 0.0)).max(0.0);
                    let bound = if (v * scale).abs() < THERE {
                        f64::INFINITY
                    } else {
                        delta / v * 2.5
                    };
                    let dur = remaining.min(duration(delta, scale)).min(bound);
                    if !dur.is_finite() || dur < THERE {
                        self.land_at(to);
                        self.applied = to;
                        return;
                    }
                    let ease = if self.fresh && self.t == 0.0 {
                        base
                    } else {
                        let slope = clean_pos(v * dur / delta, 0.0).clamp(0.0, 1000.0) as f32;
                        let rx1 = if base.x1 > 1e-3 { base.x1 } else { 0.1 };
                        let y2 = base.y2.clamp(0.0, 1.0);
                        let y1 = (rx1 * slope).clamp(0.0, y2);
                        CubicBezier::new(rx1, y1, base.x2, y2)
                    };
                    self.from = edge;
                    self.to = to;
                    self.t = 0.0;
                    self.applied = edge;
                    self.kind = CurveKind::Bezier { base, ease, duration: dur };
                }
                CurveKind::Spring { spring, .. } => {
                    let v0 = clean_pos(
                        f64::from(super::offset::retarget_v(spring, edge, v as f32, to)),
                        0.0,
                    );
                    self.from = edge;
                    self.to = to;
                    self.t = 0.0;
                    self.applied = edge;
                    self.kind = CurveKind::Spring { spring, v0, landed: false };
                }
            }
        } else if to != self.to {
            self.retarget(to, scale);
            self.to = clean_pos(self.to, to).clamp(lo, hi);
            self.applied = clean_pos(self.applied, cur).clamp(lo, hi);
        }
    }

    fn land_at(&mut self, to: f64) {
        self.from = to;
        self.to = to;
        self.t = 0.0;
        self.fresh = false;
        match &mut self.kind {
            CurveKind::Bezier { duration, .. } => *duration = 0.0,
            CurveKind::Spring { v0, landed, .. } => {
                *v0 = 0.0;
                *landed = true;
            }
        }
    }

    fn send_to(&mut self, to: f64, scale: f64, curve: WheelCurve) -> bool {
        if !to.is_finite() {
            return !self.done();
        }
        let scale = clean_scale(scale);
        if self.to.is_finite() && ((self.to - to) * scale).abs() < THERE {
            self.to = to;
            return !self.done();
        }
        let at = clean_pos(self.value(), to);
        let delta = to - at;
        if !delta.is_finite() || (delta * scale).abs() < THERE {
            self.land_at(to);
            return false;
        }
        if self.done() {
            *self = WheelEase::new(at, to, scale, curve);
            return !self.done();
        }
        match curve {
            WheelCurve::Chromium | WheelCurve::CubicBezier(..) => {
                let base = match curve {
                    WheelCurve::CubicBezier(x1, y1, x2, y2) => sanitize_bezier(x1, y1, x2, y2),
                    _ => CHROMIUM_BEZIER,
                };
                if self.fresh && self.t == 0.0 {
                    let dur = duration(delta, scale);
                    if !dur.is_finite() || dur < THERE {
                        self.land_at(to);
                        return false;
                    }
                    self.from = at;
                    self.to = to;
                    self.t = 0.0;
                    self.kind = CurveKind::Bezier {
                        base,
                        ease: base,
                        duration: dur,
                    };
                    return true;
                }
                let v = clean_pos(self.velocity(), 0.0);
                // At this speed it would get there in this long, with room to ease out: a long
                // segment after a fast one would make it rubber-band (`VelocityBasedDurationBound`).
                // Heading the other way, there's no bound.
                let bound = delta / v * 2.5;
                let bound = if (v * scale).abs() < THERE || !bound.is_finite() || bound < 0.0 {
                    f64::INFINITY
                } else {
                    bound
                };
                let dur = duration(delta, scale).min(bound);
                if !dur.is_finite() || dur < THERE {
                    self.land_at(to);
                    return false;
                }
                // The new segment starts at the old one's speed (`EaseInOutWithInitialSlope`). It
                // keeps whether its first frame has come.
                let slope = clean_pos(v * dur / delta, 0.0).clamp(-1000.0, 1000.0) as f32;
                let rx1 = if base.x1 > 1e-3 { base.x1 } else { 0.1 };
                let ease =
                    CubicBezier::new(rx1, (rx1 * slope).clamp(-1000.0, 1000.0), base.x2, base.y2);
                self.from = at;
                self.to = to;
                self.t = 0.0;
                self.kind = CurveKind::Bezier {
                    base,
                    ease,
                    duration: dur,
                };
                true
            }
            WheelCurve::FastStart | WheelCurve::Spring(_) => {
                let spring = match curve {
                    WheelCurve::Spring(s) => sanitize_spring(s),
                    _ => WheelCurve::FAST_START_SPRING,
                };
                let v = if self.fresh && self.t == 0.0 {
                    0.0
                } else {
                    clean_pos(self.velocity(), 0.0)
                };
                let v0 = clean_pos(
                    f64::from(super::offset::retarget_v(spring, at, v as f32, to)),
                    0.0,
                );
                self.from = at;
                self.to = to;
                self.t = 0.0;
                self.kind = CurveKind::Spring {
                    spring,
                    v0,
                    landed: false,
                };
                true
            }
        }
    }
}

/// `offset` on the device grid (`device_pixel`), except within a device pixel of the end `max`:
/// there the end wins, so a viewport the ease takes to its end reads as at its end (the room
/// test hands the next run on, and a stick-to-bottom viewport pins) rather than a fraction short.
pub(crate) fn on_grid_or_end(offset: f64, max: f64, scale: f64) -> f64 {
    let hi = clamp_max(max);
    let v = device_pixel(offset, scale);
    if scale.is_finite() && scale > 0.0 && (hi - v) * scale < 1.0 {
        hi
    } else {
        v.clamp(0.0, hi)
    }
}

/// `offset` points on the nearest whole device pixel, `scale` of them to a point.
pub(crate) fn device_pixel(offset: f64, scale: f64) -> f64 {
    if !offset.is_finite() {
        return 0.0;
    }
    if scale.is_finite() && scale > 0.0 {
        let scaled = offset * scale;
        if scaled.is_finite() {
            let snapped = scaled.round() / scale;
            if snapped.is_finite() {
                return snapped;
            }
        }
    }
    offset
}

/// How long a Bézier wheel ease over `delta` points lasts, in seconds.
fn duration(delta: f64, scale: f64) -> f64 {
    if !delta.is_finite() {
        return 0.0;
    }
    let scale = clean_scale(scale);
    let slope = (SHORTEST - LONGEST) / (RAMP_END - RAMP_START);
    let frames =
        (LONGEST - RAMP_START * slope + (delta * scale).abs() * slope).clamp(SHORTEST, LONGEST);
    frames / 60.0
}

#[cfg(test)]
#[path = "wheel_tests.rs"]
mod tests;
