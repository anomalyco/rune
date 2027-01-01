//! Concrete, `Send + Sync`, zero-`dyn` evaluators backing `TrackInner::Custom` so Lottie tracks
//! keep exact frame-time easing, 3D spatial arc-length parameterization, per-axis easing, sRGB
//! colour mixing, and crossing trim bounds without adding a `T: 'static` bound to [`Track`].

#![cfg_attr(not(feature = "json"), allow(dead_code))]

use std::sync::Arc;

use rune_core::color::{Color, srgb_decode, srgb_encode};
use rune_motion::Easing;

use super::{Track, TrackActivity, TrackEasing, f32_time_eps};
use crate::style::max_dur;
use crate::transform::Transform2D;

/// Number of uniform parameter samples per spatial cubic Bézier segment (matches lottie-web's 150).
pub(crate) const SPATIAL_ARC_SAMPLES: usize = 150;
const TIME_EPS: f64 = 1e-9;

/// Linearly interpolates two linear-sRGB [`Color`]s in encoded sRGB space (matching After Effects
/// and lottie-web).
pub(crate) fn lerp_color_srgb(c0: Color, c1: Color, t: f32) -> Color {
    if !t.is_finite() || t == 0.0 || c0 == c1 {
        return c0;
    }
    if t == 1.0 {
        return c1;
    }
    let mix = |a: f32, b: f32| (a + (b - a) * t).clamp(0.0, 1.0);
    Color {
        r: srgb_decode(mix(srgb_encode(c0.r.clamp(0.0, 1.0)), srgb_encode(c1.r.clamp(0.0, 1.0)))),
        g: srgb_decode(mix(srgb_encode(c0.g.clamp(0.0, 1.0)), srgb_encode(c1.g.clamp(0.0, 1.0)))),
        b: srgb_decode(mix(srgb_encode(c0.b.clamp(0.0, 1.0)), srgb_encode(c1.b.clamp(0.0, 1.0)))),
        a: mix(c0.a.clamp(0.0, 1.0), c1.a.clamp(0.0, 1.0)),
    }
}

#[inline]
fn cubic_1d(p0: f64, p1: f64, p2: f64, p3: f64, s: f64) -> f64 {
    let i = 1.0 - s;
    i * i * i * p0 + 3.0 * i * i * s * p1 + 3.0 * i * s * s * p2 + s * s * s * p3
}

fn solve_bezier_x(x1: f64, x2: f64, target_x: f64) -> f64 {
    if target_x <= 0.0 {
        return 0.0;
    }
    if target_x >= 1.0 {
        return 1.0;
    }
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    let mut s = target_x;
    for _ in 0..8 {
        let x = cubic_1d(0.0, x1, x2, 1.0, s);
        let err = x - target_x;
        if err.abs() < 1e-10 {
            return s;
        }
        if err < 0.0 {
            lo = s;
        } else {
            hi = s;
        }
        let i = 1.0 - s;
        let dx = 3.0 * (i * i * x1 + 2.0 * i * s * (x2 - x1) + s * s * (1.0 - x2));
        if dx.abs() > 1e-8 {
            let next = s - err / dx;
            if next > lo && next < hi {
                s = next;
                continue;
            }
        }
        s = 0.5 * (lo + hi);
    }
    for _ in 0..24 {
        let x = cubic_1d(0.0, x1, x2, 1.0, s);
        if (x - target_x).abs() < 1e-9 {
            break;
        }
        if x < target_x {
            lo = s;
        } else {
            hi = s;
        }
        s = 0.5 * (lo + hi);
    }
    s
}

#[inline]
fn lerp_f64(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn split_cubic_right(p: [f64; 4], s: f64) -> [f64; 4] {
    let q0 = lerp_f64(p[0], p[1], s);
    let q1 = lerp_f64(p[1], p[2], s);
    let q2 = lerp_f64(p[2], p[3], s);
    let r0 = lerp_f64(q0, q1, s);
    let r1 = lerp_f64(q1, q2, s);
    let m = lerp_f64(r0, r1, s);
    [m, r1, q2, p[3]]
}

fn split_cubic_left(p: [f64; 4], s: f64) -> [f64; 4] {
    let q0 = lerp_f64(p[0], p[1], s);
    let q1 = lerp_f64(p[1], p[2], s);
    let q2 = lerp_f64(p[2], p[3], s);
    let r0 = lerp_f64(q0, q1, s);
    let r1 = lerp_f64(q1, q2, s);
    let m = lerp_f64(r0, r1, s);
    [p[0], q0, r0, m]
}

/// Extracts the exact normalized [`TrackEasing`] covering the sub-interval `[u0, u1]` of `easing`
/// (`0 <= u0 < u1 <= 1`) via de Casteljau subdivision. Returns `None` when the output delta is
/// near zero (e.g. an overshoot curve crossing the same value at both ends) or non-cubic.
pub(crate) fn split_easing_subrange(easing: TrackEasing, u0: f64, u1: f64) -> Option<TrackEasing> {
    if !(0.0..=1.0).contains(&u0) || !(0.0..=1.0).contains(&u1) || u1 - u0 <= 1e-6 {
        return None;
    }
    if u0 <= 1e-7 && u1 >= 1.0 - 1e-7 {
        return Some(easing);
    }
    match easing {
        TrackEasing::Hold => Some(TrackEasing::Hold),
        TrackEasing::Linear => Some(TrackEasing::Linear),
        TrackEasing::Curve(Easing::Linear) => Some(TrackEasing::Linear),
        TrackEasing::Curve(Easing::CubicBezier(cb)) => {
            let (x1, y1, x2, y2) = (cb.x1 as f64, cb.y1 as f64, cb.x2 as f64, cb.y2 as f64);
            let s0 = solve_bezier_x(x1, x2, u0);
            let s1 = solve_bezier_x(x1, x2, u1);
            if s1 <= s0 + 1e-9 {
                return None;
            }
            let rx = split_cubic_right([0.0, x1, x2, 1.0], s0);
            let ry = split_cubic_right([0.0, y1, y2, 1.0], s0);
            let rel = ((s1 - s0) / (1.0 - s0)).clamp(0.0, 1.0);
            let sx = if u1 >= 1.0 - 1e-7 { rx } else { split_cubic_left(rx, rel) };
            let sy = if u1 >= 1.0 - 1e-7 { ry } else { split_cubic_left(ry, rel) };
            let dx = sx[3] - sx[0];
            let dy = sy[3] - sy[0];
            if dx <= 1e-6 || dy.abs() <= 1e-3 {
                return None;
            }
            let nx1 = ((sx[1] - sx[0]) / dx).clamp(0.0, 1.0) as f32;
            let nx2 = ((sx[2] - sx[0]) / dx).clamp(0.0, 1.0) as f32;
            let ny1 = ((sy[1] - sy[0]) / dy) as f32;
            let ny2 = ((sy[2] - sy[0]) / dy) as f32;
            if !(nx1.is_finite() && nx2.is_finite() && ny1.is_finite() && ny2.is_finite())
                || ny1.abs() > 16.0
                || ny2.abs() > 16.0
            {
                return None;
            }
            Some(TrackEasing::Curve(Easing::cubic(nx1, ny1, nx2, ny2)))
        }
        _ => None,
    }
}

/// One keyframe of a 3D spatial cubic Bézier motion path (signed seconds so pre-`ip` eases stay
/// exact without re-starting at `t = 0`).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SpatialKey {
    pub(crate) time: f64,
    pub(crate) pos: [f32; 3],
    pub(crate) easing: TrackEasing,
    pub(crate) to: [f32; 3],
    pub(crate) ti: [f32; 3],
    /// Cumulative 3D arc-length table for the outgoing segment when `to` or `ti` is non-zero.
    pub(crate) arc: Option<Box<[f32; SPATIAL_ARC_SAMPLES + 1]>>,
}

#[inline]
pub(crate) fn eval_cubic_3d(p0: [f32; 3], c1: [f32; 3], c2: [f32; 3], p1: [f32; 3], u: f32) -> [f32; 3] {
    let inv = 1.0 - u;
    let b0 = inv * inv * inv;
    let b1 = 3.0 * inv * inv * u;
    let b2 = 3.0 * inv * u * u;
    let b3 = u * u * u;
    [
        b0 * p0[0] + b1 * c1[0] + b2 * c2[0] + b3 * p1[0],
        b0 * p0[1] + b1 * c1[1] + b2 * c2[1] + b3 * p1[1],
        b0 * p0[2] + b1 * c1[2] + b2 * c2[2] + b3 * p1[2],
    ]
}

pub(crate) fn build_cubic_arc_table_3d(
    p0: [f32; 3],
    c1: [f32; 3],
    c2: [f32; 3],
    p1: [f32; 3],
) -> Box<[f32; SPATIAL_ARC_SAMPLES + 1]> {
    let mut cum = Box::new([0.0f32; SPATIAL_ARC_SAMPLES + 1]);
    let mut prev = p0;
    let mut total = 0.0f64;
    for i in 1..=SPATIAL_ARC_SAMPLES {
        let u = i as f32 / SPATIAL_ARC_SAMPLES as f32;
        let cur = eval_cubic_3d(p0, c1, c2, p1, u);
        let dx = (cur[0] - prev[0]) as f64;
        let dy = (cur[1] - prev[1]) as f64;
        let dz = (cur[2] - prev[2]) as f64;
        let d = (dx * dx + dy * dy + dz * dz).sqrt();
        if d.is_finite() {
            total += d;
        }
        cum[i] = total as f32;
        prev = cur;
    }
    cum
}

fn arc_len_to_u(cum: &[f32; SPATIAL_ARC_SAMPLES + 1], s: f32) -> f32 {
    let total = cum[SPATIAL_ARC_SAMPLES];
    if !total.is_finite() || total <= 1e-6 {
        return s.clamp(0.0, 1.0);
    }
    if s <= 0.0 {
        return 0.0;
    }
    if s >= 1.0 {
        return 1.0;
    }
    let target = s * total;
    let hi = cum.partition_point(|&d| d < target).clamp(1, SPATIAL_ARC_SAMPLES);
    let lo = hi - 1;
    let seg = cum[hi] - cum[lo];
    let frac = if seg > 1e-6 { ((target - cum[lo]) / seg).clamp(0.0, 1.0) } else { 0.0 };
    (lo as f32 + frac) / SPATIAL_ARC_SAMPLES as f32
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SpatialTrack {
    pub(crate) keys: Vec<SpatialKey>,
}

impl SpatialTrack {
    pub(crate) fn sample_3d(&self, time_secs: f64) -> [f32; 3] {
        let Some(first) = self.keys.first() else {
            return [0.0; 3];
        };
        if self.keys.len() == 1 {
            return first.pos;
        }
        let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
        if t + f32_time_eps(first.time) <= first.time {
            return first.pos;
        }
        let last = &self.keys[self.keys.len() - 1];
        if t + f32_time_eps(last.time) >= last.time {
            return last.pos;
        }
        let mut seg = 0usize;
        while seg + 1 < self.keys.len()
            && self.keys[seg + 1].time <= t + f32_time_eps(self.keys[seg + 1].time)
        {
            seg += 1;
        }
        let k0 = &self.keys[seg];
        let Some(k1) = self.keys.get(seg + 1) else {
            return k0.pos;
        };
        let span = k1.time - k0.time;
        if span <= TIME_EPS {
            return k1.pos;
        }
        if matches!(k0.easing, TrackEasing::Hold) {
            return k0.pos;
        }
        let u_time = ((t - k0.time) / span).clamp(0.0, 1.0);
        let eased = k0.easing.eval(u_time, span);
        if let Some(arc) = &k0.arc {
            let c1 = [k0.pos[0] + k0.to[0], k0.pos[1] + k0.to[1], k0.pos[2] + k0.to[2]];
            let c2 = [k1.pos[0] + k0.ti[0], k1.pos[1] + k0.ti[1], k1.pos[2] + k0.ti[2]];
            let u = arc_len_to_u(arc, eased.clamp(0.0, 1.0));
            eval_cubic_3d(k0.pos, c1, c2, k1.pos, u)
        } else {
            [
                k0.pos[0] + (k1.pos[0] - k0.pos[0]) * eased,
                k0.pos[1] + (k1.pos[1] - k0.pos[1]) * eased,
                k0.pos[2] + (k1.pos[2] - k0.pos[2]) * eased,
            ]
        }
    }

    /// Returns the 2D path tangent angle in radians (`atan2(dy, dx)`) at `time_secs` for `ao: 1`.
    pub(crate) fn tangent_angle(&self, time_secs: f64) -> f32 {
        if self.keys.len() < 2 {
            return 0.0;
        }
        let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
        let first_t = self.keys[0].time.max(0.0);
        let last_t = self.keys[self.keys.len() - 1].time.max(0.0);
        if last_t <= first_t + TIME_EPS {
            return 0.0;
        }
        let dt = ((last_t - first_t) * 1e-4).clamp(1e-5, 1e-3);
        let (t0, t1) = if t + dt <= last_t {
            (t.max(first_t), t.max(first_t) + dt)
        } else {
            ((last_t - dt).max(first_t), last_t)
        };
        let p0 = self.sample_3d(t0);
        let p1 = self.sample_3d(t1);
        let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
        if dx.hypot(dy) > 1e-6 {
            dy.atan2(dx)
        } else {
            0.0
        }
    }

    fn is_constant(&self) -> bool {
        let Some(first) = self.keys.first() else { return true };
        self.keys.iter().all(|k| k.pos == first.pos && k.arc.is_none())
    }

    fn duration(&self) -> f32 {
        self.keys.last().map_or(0.0, |k| k.time.max(0.0) as f32)
    }

    fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        if self.is_constant() || self.keys.len() < 2 {
            return TrackActivity::Static;
        }
        let first_t = self.keys[0].time.max(0.0);
        let last_t = self.keys[self.keys.len() - 1].time.max(0.0);
        range_activity(first_t, last_t, t, forward)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SrgbColorKey {
    pub(crate) time: f64,
    pub(crate) srgb: [f32; 4],
    pub(crate) easing: TrackEasing,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SrgbColorTrack {
    pub(crate) keys: Vec<SrgbColorKey>,
}

impl SrgbColorTrack {
    fn decode(s: [f32; 4]) -> Color {
        Color {
            r: srgb_decode(s[0].clamp(0.0, 1.0)),
            g: srgb_decode(s[1].clamp(0.0, 1.0)),
            b: srgb_decode(s[2].clamp(0.0, 1.0)),
            a: s[3].clamp(0.0, 1.0),
        }
    }

    fn sample(&self, time_secs: f64) -> Color {
        let Some(first) = self.keys.first() else {
            return Color::WHITE;
        };
        if self.keys.len() == 1 {
            return Self::decode(first.srgb);
        }
        let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
        if t + f32_time_eps(first.time) <= first.time {
            return Self::decode(first.srgb);
        }
        let last = &self.keys[self.keys.len() - 1];
        if t + f32_time_eps(last.time) >= last.time {
            return Self::decode(last.srgb);
        }
        let mut seg = 0usize;
        while seg + 1 < self.keys.len()
            && self.keys[seg + 1].time <= t + f32_time_eps(self.keys[seg + 1].time)
        {
            seg += 1;
        }
        let k0 = &self.keys[seg];
        let Some(k1) = self.keys.get(seg + 1) else {
            return Self::decode(k0.srgb);
        };
        let span = k1.time - k0.time;
        if span <= TIME_EPS {
            return Self::decode(k1.srgb);
        }
        if matches!(k0.easing, TrackEasing::Hold) {
            return Self::decode(k0.srgb);
        }
        let u = ((t - k0.time) / span).clamp(0.0, 1.0);
        let e = k0.easing.eval(u, span);
        Self::decode([
            k0.srgb[0] + (k1.srgb[0] - k0.srgb[0]) * e,
            k0.srgb[1] + (k1.srgb[1] - k0.srgb[1]) * e,
            k0.srgb[2] + (k1.srgb[2] - k0.srgb[2]) * e,
            k0.srgb[3] + (k1.srgb[3] - k0.srgb[3]) * e,
        ])
    }

    fn is_constant(&self) -> bool {
        let Some(first) = self.keys.first() else { return true };
        self.keys.iter().all(|k| k.srgb == first.srgb)
    }

    fn duration(&self) -> f32 {
        self.keys.last().map_or(0.0, |k| k.time.max(0.0) as f32)
    }

    fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        if self.is_constant() || self.keys.len() < 2 {
            return TrackActivity::Static;
        }
        let first_t = self.keys[0].time.max(0.0);
        let last_t = self.keys[self.keys.len() - 1].time.max(0.0);
        range_activity(first_t, last_t, t, forward)
    }
}

fn range_activity(first_t: f64, last_t: f64, time_secs: f64, forward: bool) -> TrackActivity {
    let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
    if last_t <= first_t + TIME_EPS {
        return TrackActivity::Static;
    }
    if forward {
        if t + f32_time_eps(first_t) < first_t {
            TrackActivity::HoldUntil(first_t)
        } else if t + f32_time_eps(last_t) >= last_t {
            TrackActivity::Static
        } else {
            TrackActivity::Changing
        }
    } else if t > last_t + f32_time_eps(last_t) {
        TrackActivity::HoldUntil(last_t)
    } else if t <= first_t + f32_time_eps(first_t) {
        TrackActivity::Static
    } else {
        TrackActivity::Changing
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ComposedTransform2D {
    pub(crate) anchor: Track<[f32; 2]>,
    pub(crate) position: Track<[f32; 2]>,
    pub(crate) scale: Track<[f32; 2]>,
    pub(crate) rotate: Track<f32>,
    pub(crate) skew: Track<f32>,
}

/// Concrete payload stored inside `TrackInner::Custom`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EvalData {
    PairVec2 { x: Track<f32>, y: Track<f32> },
    RectOrigin { center: Track<[f32; 2]>, size: Track<[f32; 2]> },
    MinMax { a: Track<f32>, b: Track<f32>, is_max: bool },
    Spatial(SpatialTrack),
    SrgbColor(SrgbColorTrack),
    Transform2D(Box<ComposedTransform2D>),
    UniformRadii(Track<f32>),
    TranslateRotate { center: Track<[f32; 2]>, rotate: Track<f32> },
}

impl EvalData {
    pub(crate) fn duration(&self) -> f32 {
        match self {
            Self::PairVec2 { x, y } => max_dur(x.duration(), y.duration()),
            Self::RectOrigin { center, size } => max_dur(center.duration(), size.duration()),
            Self::MinMax { a, b, .. } => max_dur(a.duration(), b.duration()),
            Self::Spatial(s) => s.duration(),
            Self::SrgbColor(c) => c.duration(),
            Self::Transform2D(tr) => [
                tr.anchor.duration(),
                tr.position.duration(),
                tr.scale.duration(),
                tr.rotate.duration(),
                tr.skew.duration(),
            ]
            .into_iter()
            .fold(0.0, max_dur),
            Self::UniformRadii(r) => r.duration(),
            Self::TranslateRotate { center, rotate } => max_dur(center.duration(), rotate.duration()),
        }
    }

    pub(crate) fn is_constant(&self) -> bool {
        match self {
            Self::PairVec2 { x, y } => x.is_constant() && y.is_constant(),
            Self::RectOrigin { center, size } => center.is_constant() && size.is_constant(),
            Self::MinMax { a, b, .. } => a.is_constant() && b.is_constant(),
            Self::Spatial(s) => s.is_constant(),
            Self::SrgbColor(c) => c.is_constant(),
            Self::Transform2D(tr) => {
                tr.anchor.is_constant()
                    && tr.position.is_constant()
                    && tr.scale.is_constant()
                    && tr.rotate.is_constant()
                    && tr.skew.is_constant()
            }
            Self::UniformRadii(r) => r.is_constant(),
            Self::TranslateRotate { center, rotate } => center.is_constant() && rotate.is_constant(),
        }
    }

    pub(crate) fn key_count(&self) -> usize {
        match self {
            Self::PairVec2 { x, y } => x.key_count().saturating_add(y.key_count()),
            Self::RectOrigin { center, size } => center.key_count().saturating_add(size.key_count()),
            Self::MinMax { a, b, .. } => a.key_count().saturating_add(b.key_count()),
            Self::Spatial(s) => s.keys.len(),
            Self::SrgbColor(c) => c.keys.len(),
            Self::Transform2D(tr) => tr
                .anchor
                .key_count()
                .saturating_add(tr.position.key_count())
                .saturating_add(tr.scale.key_count())
                .saturating_add(tr.rotate.key_count())
                .saturating_add(tr.skew.key_count()),
            Self::UniformRadii(r) => r.key_count(),
            Self::TranslateRotate { center, rotate } => {
                center.key_count().saturating_add(rotate.key_count())
            }
        }
    }

    pub(crate) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        match self {
            Self::PairVec2 { x, y } => x.activity_at(t, forward).merge(y.activity_at(t, forward), forward),
            Self::RectOrigin { center, size } => {
                center.activity_at(t, forward).merge(size.activity_at(t, forward), forward)
            }
            Self::MinMax { a, b, .. } => a.activity_at(t, forward).merge(b.activity_at(t, forward), forward),
            Self::Spatial(s) => s.activity_at(t, forward),
            Self::SrgbColor(c) => c.activity_at(t, forward),
            Self::Transform2D(tr) => tr
                .anchor
                .activity_at(t, forward)
                .merge(tr.position.activity_at(t, forward), forward)
                .merge(tr.scale.activity_at(t, forward), forward)
                .merge(tr.rotate.activity_at(t, forward), forward)
                .merge(tr.skew.activity_at(t, forward), forward),
            Self::UniformRadii(r) => r.activity_at(t, forward),
            Self::TranslateRotate { center, rotate } => {
                center.activity_at(t, forward).merge(rotate.activity_at(t, forward), forward)
            }
        }
    }

    pub(crate) fn collect_key_times(&self, out: &mut Vec<f32>) {
        match self {
            Self::PairVec2 { x, y } => {
                x.collect_key_times(out);
                y.collect_key_times(out);
            }
            Self::RectOrigin { center, size } => {
                center.collect_key_times(out);
                size.collect_key_times(out);
            }
            Self::MinMax { a, b, .. } => {
                a.collect_key_times(out);
                b.collect_key_times(out);
            }
            Self::Spatial(s) => {
                for k in &s.keys {
                    out.push(k.time.max(0.0) as f32);
                }
            }
            Self::SrgbColor(c) => {
                for k in &c.keys {
                    out.push(k.time.max(0.0) as f32);
                }
            }
            Self::Transform2D(tr) => {
                tr.anchor.collect_key_times(out);
                tr.position.collect_key_times(out);
                tr.scale.collect_key_times(out);
                tr.rotate.collect_key_times(out);
                tr.skew.collect_key_times(out);
            }
            Self::UniformRadii(r) => r.collect_key_times(out),
            Self::TranslateRotate { center, rotate } => {
                center.collect_key_times(out);
                rotate.collect_key_times(out);
            }
        }
    }
}

fn sample_pair_vec2(d: &EvalData, t: f64) -> [f32; 2] {
    match d {
        EvalData::PairVec2 { x, y } => [x.sample(t), y.sample(t)],
        _ => [0.0, 0.0],
    }
}

fn sample_rect_origin(d: &EvalData, t: f64) -> [f32; 2] {
    match d {
        EvalData::RectOrigin { center, size } => {
            let c = center.sample(t);
            let s = size.sample(t);
            [c[0] - s[0] * 0.5, c[1] - s[1] * 0.5]
        }
        _ => [0.0, 0.0],
    }
}

fn sample_min_max(d: &EvalData, t: f64) -> f32 {
    match d {
        EvalData::MinMax { a, b, is_max } => {
            let (va, vb) = (a.sample(t), b.sample(t));
            if *is_max { va.max(vb) } else { va.min(vb) }
        }
        _ => 0.0,
    }
}

fn sample_spatial_vec2(d: &EvalData, t: f64) -> [f32; 2] {
    match d {
        EvalData::Spatial(s) => {
            let p = s.sample_3d(t);
            [p[0], p[1]]
        }
        _ => [0.0, 0.0],
    }
}

fn sample_srgb_color(d: &EvalData, t: f64) -> Color {
    match d {
        EvalData::SrgbColor(c) => c.sample(t),
        _ => Color::WHITE,
    }
}

fn sample_transform2d(d: &EvalData, t: f64) -> Transform2D {
    match d {
        EvalData::Transform2D(tr) => {
            let a = tr.anchor.sample(t);
            let p = tr.position.sample(t);
            let s = tr.scale.sample(t);
            let r = tr.rotate.sample(t);
            let sk = tr.skew.sample(t);
            Transform2D {
                translate: [p[0] - a[0], p[1] - a[1]],
                scale: s,
                rotate: r,
                skew: if sk.abs() > 1e-5 { [-sk, 0.0] } else { [0.0, 0.0] },
                pivot: a,
            }
        }
        _ => Transform2D::IDENTITY,
    }
}

fn sample_uniform_radii(d: &EvalData, t: f64) -> [f32; 4] {
    match d {
        EvalData::UniformRadii(r) => [r.sample(t).max(0.0); 4],
        _ => [0.0; 4],
    }
}

fn sample_translate_rotate(d: &EvalData, t: f64) -> Transform2D {
    match d {
        EvalData::TranslateRotate { center, rotate } => {
            Transform2D::new().translated(center.sample(t)).rotated(rotate.sample(t))
        }
        _ => Transform2D::IDENTITY,
    }
}

pub(crate) fn pair_vec2_track(x: Track<f32>, y: Track<f32>) -> Track<[f32; 2]> {
    Track::from_custom(Arc::new(EvalData::PairVec2 { x, y }), sample_pair_vec2)
}

pub(crate) fn rect_origin_track(center: Track<[f32; 2]>, size: Track<[f32; 2]>) -> Track<[f32; 2]> {
    Track::from_custom(Arc::new(EvalData::RectOrigin { center, size }), sample_rect_origin)
}

pub(crate) fn min_max_track(a: Track<f32>, b: Track<f32>, is_max: bool) -> Track<f32> {
    Track::from_custom(Arc::new(EvalData::MinMax { a, b, is_max }), sample_min_max)
}

pub(crate) fn spatial_vec2_track(spatial: SpatialTrack) -> Track<[f32; 2]> {
    Track::from_custom(Arc::new(EvalData::Spatial(spatial)), sample_spatial_vec2)
}

pub(crate) fn srgb_color_track(keys: Vec<SrgbColorKey>) -> Track<Color> {
    Track::from_custom(Arc::new(EvalData::SrgbColor(SrgbColorTrack { keys })), sample_srgb_color)
}

pub(crate) fn composed_transform_track(tr: ComposedTransform2D) -> Track<Transform2D> {
    Track::from_custom(Arc::new(EvalData::Transform2D(Box::new(tr))), sample_transform2d)
}

pub(crate) fn uniform_radii_track(r: Track<f32>) -> Track<[f32; 4]> {
    Track::from_custom(Arc::new(EvalData::UniformRadii(r)), sample_uniform_radii)
}

pub(crate) fn translate_rotate_track(center: Track<[f32; 2]>, rotate: Track<f32>) -> Track<Transform2D> {
    Track::from_custom(Arc::new(EvalData::TranslateRotate { center, rotate }), sample_translate_rotate)
}