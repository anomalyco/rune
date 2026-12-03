//! Keyframe track sampling, cubic-bezier spline solving, and `KeyVal` interpolation.

use zeno::Transform;

use crate::icon::anim::AnimState;
use crate::icon::anim::parse::{
    CalcMode, KeyVal, MAX_COORD, MAX_SCALE, MAX_SKEW_DEG, Track, TrackValues, TransformKind, rotate_transform,
};
use crate::icon::dash::{self, DashArray};

#[derive(Clone, Copy, Debug)]
pub(super) enum SampledVal {
    Scalar(KeyVal),
    Dash(DashArray),
}

impl Track {
    fn first_val(&self) -> Option<SampledVal> {
        match &self.values {
            TrackValues::Scalar(v) => v.first().copied().map(SampledVal::Scalar),
            TrackValues::Dash(v) => v.first().copied().map(SampledVal::Dash),
        }
    }

    fn val_at(&self, i: usize) -> SampledVal {
        match &self.values {
            TrackValues::Scalar(v) => SampledVal::Scalar(v[i]),
            TrackValues::Dash(v) => SampledVal::Dash(v[i]),
        }
    }

    fn seg_is_flat(&self, seg: usize) -> bool {
        match &self.values {
            TrackValues::Scalar(v) => key_val_eq(v[seg], v[seg + 1]),
            TrackValues::Dash(v) => dash::dash_eq(v[seg], v[seg + 1]),
        }
    }

    fn lerp_seg(&self, seg: usize, frac: f32) -> SampledVal {
        match &self.values {
            TrackValues::Scalar(v) => SampledVal::Scalar(lerp_key_val(v[seg], v[seg + 1], frac)),
            TrackValues::Dash(v) => SampledVal::Dash(dash::lerp_dash_array(v[seg], v[seg + 1], frac, self.additive_sum)),
        }
    }

    /// Evaluates the track at `sample_t` (with `runtime_t` used to express `WaitingUntil` in the
    /// runtime clock domain). When `hold_end` is true, an indefinite track sampled at its cycle
    /// end evaluates `u = 1.0` instead of wrapping to `0.0`.
    pub(super) fn sample(&self, sample_t: f64, runtime_t: f64, hold_end: bool) -> (Option<SampledVal>, AnimState) {
        let begin = self.begin as f64;
        if sample_t < begin {
            let delta = (begin - sample_t).max(0.0);
            return (None, AnimState::WaitingUntil(runtime_t + delta));
        }
        let elapsed = sample_t - begin;

        if self.is_set {
            return match self.dur {
                None => (self.first_val(), AnimState::Finished),
                Some(d) => {
                    let dur = d as f64;
                    if elapsed < dur {
                        (self.first_val(), AnimState::WaitingUntil(runtime_t + (dur - elapsed)))
                    } else if self.freeze {
                        (self.first_val(), AnimState::Finished)
                    } else {
                        (None, AnimState::Finished)
                    }
                }
            };
        }

        let dur = self.dur.unwrap_or(1.0) as f64;
        if let Some(rep) = self.repeat {
            let total = dur * rep as f64;
            if elapsed >= total {
                if !self.freeze {
                    return (None, AnimState::Finished);
                }
                // SMIL 3.0: fractional `repeatCount` with `fill="freeze"` freezes at `fract(rep)`.
                let frac = rep.fract();
                let end_u = if frac.abs() <= 1e-6 { 1.0 } else { frac };
                return (Some(self.eval_u(end_u)), AnimState::Finished);
            }
        }

        if hold_end && self.repeat.is_none() && elapsed >= dur - 1e-9 {
            return (Some(self.eval_u(1.0)), AnimState::Finished);
        }
        let cycle = (elapsed / dur).floor();
        let cycle_start = begin + cycle * dur;
        let local = (elapsed - cycle * dur).clamp(0.0, dur);
        let u = (local / dur) as f32;
        let (val, seg_state) = self.eval_u_with_state(u, cycle_start, dur, sample_t, runtime_t);
        (Some(val), seg_state)
    }

    fn eval_u(&self, u: f32) -> SampledVal {
        let n = self.values.len();
        if n <= 1 {
            return self.val_at(0);
        }
        let seg = self.segment_for(u);
        if self.calc_mode == CalcMode::Discrete {
            return self.val_at(seg);
        }
        let t0 = self.key_times[seg];
        let t1 = self.key_times[seg + 1];
        let span = t1 - t0;
        let raw = if span <= 1e-6 { 1.0 } else { ((u - t0) / span).clamp(0.0, 1.0) };
        let frac = match self.calc_mode {
            CalcMode::Spline => {
                let s = self.key_splines[seg];
                cubic_bezier(s[0], s[1], s[2], s[3], raw)
            }
            CalcMode::Linear | CalcMode::Paced => raw,
            CalcMode::Discrete => 0.0,
        };
        self.lerp_seg(seg, frac)
    }

    fn eval_u_with_state(&self, u: f32, cycle_start: f64, dur: f64, sample_t: f64, runtime_t: f64) -> (SampledVal, AnimState) {
        let n = self.values.len();
        if n <= 1 {
            return (self.val_at(0), AnimState::Finished);
        }
        let seg = self.segment_for(u);
        if self.calc_mode == CalcMode::Discrete {
            let next_u = if seg + 1 < n { self.key_times[seg + 1] as f64 } else { 1.0 };
            let next_sample = cycle_start + next_u * dur;
            let wake = self.clamp_wake(next_sample, sample_t, runtime_t);
            return (self.val_at(seg), wake);
        }
        let t0 = self.key_times[seg];
        let t1 = self.key_times[seg + 1];
        let span = t1 - t0;
        let flat = self.seg_is_flat(seg) || span <= 1e-6;
        if flat {
            let next_sample = cycle_start + (t1 as f64) * dur;
            let wake = self.clamp_wake(next_sample, sample_t, runtime_t);
            return (self.val_at(seg), wake);
        }
        let raw = ((u - t0) / span).clamp(0.0, 1.0);
        let frac = match self.calc_mode {
            CalcMode::Spline => {
                let s = self.key_splines[seg];
                cubic_bezier(s[0], s[1], s[2], s[3], raw)
            }
            CalcMode::Linear | CalcMode::Paced => raw,
            CalcMode::Discrete => 0.0,
        };
        (self.lerp_seg(seg, frac), AnimState::Moving)
    }

    fn clamp_wake(&self, next_sample: f64, sample_t: f64, runtime_t: f64) -> AnimState {
        let mut target = next_sample;
        if let Some(rep) = self.repeat {
            let end = self.begin as f64 + self.dur.unwrap_or(1.0) as f64 * rep as f64;
            if target > end {
                target = end;
            }
        }
        let delta = target - sample_t;
        if delta <= 1e-6 {
            // At a segment boundary right now: step one frame to enter the next segment.
            AnimState::Moving
        } else {
            AnimState::WaitingUntil(runtime_t + delta)
        }
    }

    fn segment_for(&self, u: f32) -> usize {
        let n = self.values.len();
        if self.calc_mode == CalcMode::Discrete {
            let mut seg = 0;
            for i in 1..n {
                if u >= self.key_times[i] {
                    seg = i;
                } else {
                    break;
                }
            }
            return seg;
        }
        let mut seg = 0;
        for i in 0..n - 1 {
            if u >= self.key_times[i] {
                seg = i;
            } else {
                break;
            }
        }
        seg
    }
}

fn key_val_eq(a: KeyVal, b: KeyVal) -> bool {
    let len = a.len.max(b.len) as usize;
    (0..len).all(|i| (a.v[i] - b.v[i]).abs() <= 1e-6)
}

fn lerp_key_val(a: KeyVal, b: KeyVal, frac: f32) -> KeyVal {
    let len = a.len.max(b.len);
    let mut v = [0.0f32; 3];
    for (i, slot) in v.iter_mut().enumerate().take(len as usize) {
        let out = a.v[i] + (b.v[i] - a.v[i]) * frac;
        *slot = if out.is_finite() { out } else { b.v[i] };
    }
    KeyVal { v, len }
}

fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if (x1 - y1).abs() < 1e-5 && (x2 - y2).abs() < 1e-5 {
        return x;
    }
    let (x1, x2) = (x1.clamp(0.0, 1.0), x2.clamp(0.0, 1.0));
    let sample = |a: f32, b: f32, t: f32| -> f32 {
        let mt = 1.0 - t;
        3.0 * mt * mt * t * a + 3.0 * mt * t * t * b + t * t * t
    };
    let slope = |a: f32, b: f32, t: f32| -> f32 {
        let mt = 1.0 - t;
        3.0 * mt * mt * a + 6.0 * mt * t * (b - a) + 3.0 * t * t * (1.0 - b)
    };
    let mut s = x;
    for _ in 0..8 {
        let err = sample(x1, x2, s) - x;
        if err.abs() < 1e-6 {
            return sample(y1, y2, s);
        }
        let d = slope(x1, x2, s);
        if d.abs() < 1e-6 {
            break;
        }
        s = (s - err / d).clamp(0.0, 1.0);
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    s = x;
    for _ in 0..20 {
        let v = sample(x1, x2, s);
        if (v - x).abs() < 1e-6 {
            break;
        }
        if v < x { lo = s; } else { hi = s; }
        s = 0.5 * (lo + hi);
    }
    sample(y1, y2, s)
}

pub(super) fn key_val_to_transform(kind: TransformKind, kv: KeyVal) -> Transform {
    match kind {
        TransformKind::Translate => {
            Transform::translation(kv.v[0].clamp(-MAX_COORD, MAX_COORD), kv.v[1].clamp(-MAX_COORD, MAX_COORD))
        }
        TransformKind::Scale => {
            let sx = kv.v[0].clamp(-MAX_SCALE, MAX_SCALE);
            let sy = (if kv.len >= 2 { kv.v[1] } else { kv.v[0] }).clamp(-MAX_SCALE, MAX_SCALE);
            Transform::scale(sx, sy)
        }
        TransformKind::Rotate => rotate_transform(
            kv.v[0].clamp(-36_000.0, 36_000.0),
            kv.v[1].clamp(-MAX_COORD, MAX_COORD),
            kv.v[2].clamp(-MAX_COORD, MAX_COORD),
        ),
        TransformKind::SkewX => {
            Transform::new(1.0, 0.0, kv.v[0].clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG).to_radians().tan(), 1.0, 0.0, 0.0)
        }
        TransformKind::SkewY => {
            Transform::new(1.0, kv.v[0].clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG).to_radians().tan(), 0.0, 1.0, 0.0, 0.0)
        }
    }
}
