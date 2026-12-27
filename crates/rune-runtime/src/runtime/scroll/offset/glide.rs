//! Fixed-duration tween and curve helpers for programmatic and keyboard scroll glides, plus
//! alignment placement for [`Tx::scroll_key_glide`](crate::Tx::scroll_key_glide).

use rune_motion::{Curve, Easing, Spring};

use super::super::requests::Requests;
use super::super::reveal::{self, ScrollReveal};
use crate::runtime::scroll_mode::{self, XStepped};
use super::super::{GlideTo, ScrollMode, ScrollState, XMotion, scroll_bottom};
use super::{clamp_axis_offset, glide_axis, retarget_v, sanitize_glide_spring};

/// Resolved non-instant motion curve for a scroll glide.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub enum GlideCurve {
    Spring(Spring),
    Tween { duration: f32, easing: Easing },
}

/// Active fixed-duration eased tween on one scroll axis (`0 = x`, `1 = y`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct GlideTween {
    pub from: f64,
    pub elapsed: f32,
    pub duration: f32,
    pub easing: Easing,
}

impl GlideTween {
    #[inline]
    pub const fn new(from: f64, duration: f32, easing: Easing) -> Self {
        Self { from, elapsed: 0.0, duration, easing }
    }

    #[inline]
    pub fn velocity_toward(&self, to: f64) -> f32 {
        if !self.from.is_finite() || !to.is_finite() || !self.duration.is_finite() || self.duration <= 0.0 {
            return 0.0;
        }
        let u = (self.elapsed / self.duration).clamp(0.0, 1.0);
        let (_, slope) = self.easing.eval_with_slope(u);
        let v = ((to - self.from) * f64::from(slope) / f64::from(self.duration)) as f32;
        if v.is_finite() { v } else { 0.0 }
    }

    /// Advances this tween by `dt` seconds toward `to`. Returns `(still_moving, velocity_pt_per_s)`.
    pub fn step(&mut self, offset: &mut f64, to: f64, dt: f32) -> (bool, f32) {
        if !offset.is_finite()
            || !to.is_finite()
            || !self.from.is_finite()
            || !self.duration.is_finite()
            || self.duration <= 0.0
        {
            *offset = if to.is_finite() { to } else if offset.is_finite() { *offset } else { 0.0 };
            return (false, 0.0);
        }
        let step_dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        self.elapsed += step_dt;
        if self.elapsed + 1e-6 >= self.duration {
            *offset = to;
            return (false, 0.0);
        }
        let u = (self.elapsed / self.duration).clamp(0.0, 1.0);
        let (y, slope) = self.easing.eval_with_slope(u);
        let span = to - self.from;
        let next = self.from + span * f64::from(y);
        let vel = (span * f64::from(slope) / f64::from(self.duration)) as f32;
        *offset = if next.is_finite() { next } else { to };
        (true, if vel.is_finite() { vel } else { 0.0 })
    }
}

/// Converts a [`Curve`] into a sanitized [`GlideCurve`], or `None` when it should jump at once.
#[inline]
#[doc(hidden)]
pub fn sanitize_glide_curve(curve: Curve) -> Option<GlideCurve> {
    match curve {
        Curve::Instant => None,
        Curve::Spring(s) => {
            if s == Spring::NONE {
                None
            } else {
                Some(GlideCurve::Spring(sanitize_glide_spring(s)))
            }
        }
        Curve::Tween { duration, easing } => {
            (duration.is_finite() && duration > 0.0 && duration < 1e4)
                .then_some(GlideCurve::Tween { duration, easing })
        }
        Curve::Decay(d) => {
            let dur = (1.0 / d.sanitized_rate() as f32).clamp(0.01, 100.0);
            Some(GlideCurve::Spring(Spring::new(dur, 0.0)))
        }
        Curve::Hermite { duration, .. } => {
            (duration.is_finite() && duration > 0.0 && duration < 1e4)
                .then_some(GlideCurve::Tween { duration, easing: Easing::EASE_IN_OUT })
        }
    }
}

/// Starts or replaces a horizontal glide on `st` from `st.x.offset` toward `to` (clamped `end`).
#[inline]
#[doc(hidden)]
pub fn start_glide_x(
    st: &mut ScrollState,
    curve: GlideCurve,
    to: f64,
    end: f64,
    prev_v: f32,
    direct: bool,
) {
    let v = match curve {
        GlideCurve::Spring(spring) => {
            st.spring = Some(spring);
            st.tween[0] = None;
            retarget_v(spring, st.x.offset, prev_v, end)
        }
        GlideCurve::Tween { duration, easing } => {
            let tw = GlideTween::new(st.x.offset, duration, easing);
            let v = tw.velocity_toward(end);
            st.tween[0] = Some(tw);
            v
        }
    };
    st.x.motion = XMotion::Glide { v, aim: to, direct, snap: false };
}

/// Starts or replaces a vertical glide on `st` from `st.offset` toward `aim` (clamped `end`).
#[inline]
#[doc(hidden)]
pub fn start_glide_y(
    st: &mut ScrollState,
    curve: GlideCurve,
    aim: GlideTo,
    end: f64,
    prev_v: f32,
    direct: bool,
) {
    let v = match curve {
        GlideCurve::Spring(spring) => {
            st.spring = (spring != crate::tok::motion::GLIDE).then_some(spring);
            st.tween[1] = None;
            retarget_v(spring, st.offset, prev_v, end)
        }
        GlideCurve::Tween { duration, easing } => {
            let tw = GlideTween::new(st.offset, duration, easing);
            let v = tw.velocity_toward(end);
            st.tween[1] = Some(tw);
            v
        }
    };
    st.mode = st.mode.to_glide_with(v, aim, direct);
}

/// Retargets an in-flight vertical glide (e.g. as virtual rows measure), keeping an active tween's
/// start offset and elapsed progress intact so it still lands on `end` at `duration`.
#[inline]
#[doc(hidden)]
pub fn retarget_glide_y(
    st: &mut ScrollState,
    aim: GlideTo,
    end: f64,
    prev_v: f32,
    direct: bool,
) {
    let v = if let Some(tw) = st.tween[1] {
        tw.velocity_toward(end)
    } else {
        retarget_v(st.glide_spring(), st.offset, prev_v, end)
    };
    st.mode = st.mode.to_glide_with(v, aim, direct);
}

/// Steps the vertical glide on `st` (tween when `st.tween[1]` is active, else spring).
#[inline]
#[doc(hidden)]
pub fn step_y_glide(st: &mut ScrollState, v: f32, to: f64, dt: f32) -> (bool, Option<f32>) {
    if let Some(mut tw) = st.tween[1] {
        let (moving, next_v) = tw.step(&mut st.offset, to, dt);
        st.tween[1] = moving.then_some(tw);
        (moving, moving.then_some(next_v))
    } else {
        let mut glide = Some(v);
        let moving = glide_axis(st.glide_spring(), &mut st.offset, &mut glide, to, dt);
        (moving, glide)
    }
}

/// Steps an active horizontal tween glide on `st`, or returns `None` when `XMotion::step` should
/// run instead.
#[inline]
#[doc(hidden)]
pub fn step_x_tween(st: &mut ScrollState, max: f64, dt: f32, settled: bool) -> Option<XStepped> {
    let XMotion::Glide { aim, direct, snap, .. } = st.x.motion else {
        st.tween[0] = None;
        return None;
    };
    let mut tw = st.tween[0]?;
    let before = st.x.offset;
    let src = if direct {
        crate::ScrollSource::Direct
    } else if snap {
        crate::ScrollSource::Momentum
    } else {
        crate::ScrollSource::Programmatic
    };
    let to = aim.clamp(0.0, max);
    let moving = if settled {
        st.x.offset = to;
        st.tween[0] = None;
        st.x.motion = XMotion::Rest;
        false
    } else {
        let (moving, next_v) = tw.step(&mut st.x.offset, to, dt);
        st.tween[0] = moving.then_some(tw);
        st.x.motion = if moving {
            XMotion::Glide { v: next_v, aim, direct, snap }
        } else {
            XMotion::Rest
        };
        moving
    };
    let source = ((st.x.offset - before).abs() > 1e-6).then_some(src);
    Some(scroll_mode::XStepped { moving, source, by_hand: direct })
}

/// Places `[top, top + height)` inside `viewport` according to an optional explicit
/// [`crate::ScrollAlign`], falling back to [`reveal::place`] when `align` is `None`.
#[inline]
#[doc(hidden)]
pub fn place_aligned(
    align: Option<crate::ScrollAlign>,
    center: bool,
    offset: f64,
    top: f64,
    height: f64,
    viewport: f64,
    margin: (f64, f64),
) -> f64 {
    match align {
        Some(crate::ScrollAlign::Start(inset)) => {
            let i = if inset.is_finite() { f64::from(inset) } else { 0.0 };
            (top - i).max(0.0)
        }
        Some(crate::ScrollAlign::End(inset)) => {
            let i = if inset.is_finite() { f64::from(inset) } else { 0.0 };
            (top + height + i - viewport).max(0.0)
        }
        Some(crate::ScrollAlign::Center) => (top - ((viewport - height) * 0.5).max(0.0)).max(0.0),
        Some(_) | None => reveal::place(center, offset, top, height, viewport, margin),
    }
}

/// Like [`place_aligned`], using [`super::super::edge::reveal_focus_sides`] for unaligned focus
/// reveals so elements larger than `viewport` align to their nearest edge instead of jumping to
/// their far end.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn place_reveal(
    align: Option<crate::ScrollAlign>,
    center: bool,
    focus: bool,
    offset: f64,
    top: f64,
    height: f64,
    viewport: f64,
    margin: (f64, f64),
) -> f64 {
    if focus && align.is_none() && !center {
        super::super::edge::reveal_focus_sides(offset, top, height, viewport, margin)
    } else {
        place_aligned(align, center, offset, top, height, viewport, margin)
    }
}

/// Launches the vertical glide for a resolved [`ScrollReveal`], applying its optional
/// [`crate::ScrollGlide`] curve, `pre_jump`, and `hand` settings. Returns whether it is hand-driven.
#[doc(hidden)]
pub fn launch_reveal_glide(
    st: &mut ScrollState,
    r: &ScrollReveal,
    start: f64,
    viewport: f64,
    prev_v: f32,
    detached: bool,
) -> bool {
    let opts = r.glide.unwrap_or_default();
    let Some(curve) = sanitize_glide_curve(opts.motion_curve()) else {
        return opts.is_hand();
    };
    let end = clamp_axis_offset(st.offset, st.max);
    st.drop_slack_away_from_end(end);
    let before = st.offset;
    let reach = scroll_bottom::GLIDE_REACH * viewport;
    st.offset = if !start.is_finite() {
        end
    } else if opts.uses_pre_jump() && reach.is_finite() && reach > 0.0 {
        start.clamp(end - reach, end + reach)
    } else {
        start
    };
    let direct = opts.is_hand();
    let aim = if detached { GlideTo::OffsetDetached(end) } else { GlideTo::Offset(end) };
    start_glide_y(st, curve, aim, end, prev_v, direct);
    st.moved();
    let src = if direct { crate::ScrollSource::Direct } else { crate::ScrollSource::Programmatic };
    if (st.offset - before).abs() > 1e-6 {
        st.note_source(src);
    }
    direct
}

/// Resolves the [`GlideCurve`] a [`ScrollReveal`] should glide on, or `None` when it should jump.
#[inline]
#[doc(hidden)]
pub fn reveal_glide_curve(r: &ScrollReveal, allow: bool) -> Option<GlideCurve> {
    if !r.animated || !allow {
        return None;
    }
    match r.glide {
        Some(opts) => sanitize_glide_curve(opts.motion_curve()),
        None => Some(GlideCurve::Spring(crate::tok::motion::GLIDE)),
    }
}

/// Retargets a vertical `GlideRevealState` glide, preserving a running tween or restarting on the
/// reveal's configured curve when the previous segment already landed.
#[inline]
#[doc(hidden)]
pub fn retarget_reveal_glide(
    st: &mut ScrollState,
    r: &ScrollReveal,
    target_offset: f64,
    detached: bool,
) {
    st.drop_slack_away_from_end(target_offset);
    let aim = if detached { GlideTo::OffsetDetached(target_offset) } else { GlideTo::Offset(target_offset) };
    let direct = r.glide.is_some_and(crate::ScrollGlide::is_hand);
    if matches!(st.mode, ScrollMode::Glide { .. }) {
        let v0 = st.glide().unwrap_or(0.0);
        retarget_glide_y(st, aim, target_offset, v0, direct);
        if r.glide.is_none() {
            st.spring = None;
            st.tween[1] = None;
        }
    } else if let Some(curve) = reveal_glide_curve(r, true) {
        start_glide_y(st, curve, aim, target_offset, 0.0, direct);
    } else {
        st.offset = clamp_axis_offset(target_offset, st.max);
        st.mode = st.mode.to_rest();
    }
}

impl Requests {
    /// Records the explicit [`crate::ScrollAlign`] and focus-reveal flag on the active `Reveal`
    /// for `viewport`, if any.
    #[inline]
    pub(crate) fn set_reveal_align(&mut self, viewport: &str, align: Option<crate::ScrollAlign>, focus: bool) {
        if let Some(r) = self.reveals.iter_mut().find(|r| r.viewport == viewport) {
            r.align = align;
            r.focus = focus;
        }
    }
}
