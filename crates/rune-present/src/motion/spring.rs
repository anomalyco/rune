use rune_motion::{Spring, Vec2};

use crate::types::{sanitize_opacity, sanitize_vec2};

/// Position settle threshold for 2D translation tracks (logical points).
const POS_EPS: f32 = 0.05;

/// Scalar settle threshold for isolated group opacity tracks.
const OPACITY_EPS: f32 = 0.001;

/// Closed-form single-lane spring track supporting velocity-preserving mid-motion retargeting.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ScalarTrack {
    AtRest {
        value: f32,
    },
    Spring {
        spring: Spring,
        start_s: f64,
        end_s: f64,
        x0: f32,
        v0: f32,
        target: f32,
    },
}

impl ScalarTrack {
    #[inline]
    fn at_rest(value: f32) -> Self {
        Self::AtRest {
            value: if value.is_finite() { value } else { 0.0 },
        }
    }

    #[inline]
    fn target(&self) -> f32 {
        match *self {
            Self::AtRest { value } => value,
            Self::Spring { target, .. } => target,
        }
    }

    /// Evaluates `(position, velocity, still_moving)` at monotonic timestamp `now_s`.
    fn sample(&self, now_s: f64) -> (f32, f32, bool) {
        match *self {
            Self::AtRest { value } => (value, 0.0, false),
            Self::Spring {
                spring,
                start_s,
                end_s,
                x0,
                v0,
                target,
            } => {
                if !now_s.is_finite() || now_s >= end_s {
                    return (target, 0.0, false);
                }
                let dt = (now_s - start_s).max(0.0) as f32;
                let (x, v) = spring.sample(x0, v0, target, dt);
                if x.is_finite() && v.is_finite() {
                    (x, v, true)
                } else {
                    (target, 0.0, false)
                }
            }
        }
    }

    /// Evaluates and collapses finished segments to `AtRest` so settled tracks carry zero work.
    fn sample_and_settle(&mut self, now_s: f64) -> (f32, f32, bool) {
        let (x, v, moving) = self.sample(now_s);
        if !moving {
            *self = Self::AtRest { value: x };
        }
        (x, v, moving)
    }

    #[inline]
    fn is_moving(&self, now_s: f64) -> bool {
        matches!(*self, Self::Spring { end_s, .. } if now_s.is_finite() && now_s < end_s)
    }

    /// Retargets to `target` from the exact `(x, v)` sampled at `now_s`.
    fn retarget(&mut self, now_s: f64, target: f32, spring: Option<Spring>, eps: f32) {
        let goal = if target.is_finite() { target } else { 0.0 };
        *self = self
            .spring_to(now_s, goal, spring, eps)
            .unwrap_or(Self::AtRest { value: goal });
    }

    /// Spring segment towards `goal` from `(x, v)` at `now_s`, or `None` to rest at `goal`.
    fn spring_to(&self, now_s: f64, goal: f32, spring: Option<Spring>, eps: f32) -> Option<Self> {
        let sp = spring.filter(|&sp| sp != Spring::NONE && now_s.is_finite())?;
        let (x0, v0, _) = self.sample(now_s);
        if (x0 - goal).abs() <= eps && v0.abs() <= eps * 10.0 {
            return None;
        }
        let dur = f64::from(sp.settling_duration_from(x0, v0, goal, eps));
        (dur.is_finite() && dur > 0.0).then_some(Self::Spring {
            spring: sp,
            start_s: now_s,
            end_s: now_s + dur,
            x0,
            v0,
            target: goal,
        })
    }
}

/// 2D translation track composed of two independent closed-form [`ScalarTrack`] lanes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Vec2Track {
    x: ScalarTrack,
    y: ScalarTrack,
}

impl Vec2Track {
    #[inline]
    pub(crate) fn at_rest(value: Vec2) -> Self {
        let v = sanitize_vec2(value);
        Self {
            x: ScalarTrack::at_rest(v.x),
            y: ScalarTrack::at_rest(v.y),
        }
    }

    #[inline]
    pub(crate) fn target(&self) -> Vec2 {
        Vec2::new(self.x.target(), self.y.target())
    }

    #[inline]
    pub(crate) fn sample(&self, now_s: f64) -> (Vec2, Vec2, bool) {
        let (px, vx, mx) = self.x.sample(now_s);
        let (py, vy, my) = self.y.sample(now_s);
        (Vec2::new(px, py), Vec2::new(vx, vy), mx || my)
    }

    #[inline]
    pub(crate) fn sample_and_settle(&mut self, now_s: f64) -> (Vec2, Vec2, bool) {
        let (px, vx, mx) = self.x.sample_and_settle(now_s);
        let (py, vy, my) = self.y.sample_and_settle(now_s);
        (Vec2::new(px, py), Vec2::new(vx, vy), mx || my)
    }

    #[inline]
    pub(crate) fn is_moving(&self, now_s: f64) -> bool {
        self.x.is_moving(now_s) || self.y.is_moving(now_s)
    }

    pub(crate) fn retarget(&mut self, now_s: f64, target: Vec2, spring: Option<Spring>) {
        let goal = sanitize_vec2(target);
        self.x.retarget(now_s, goal.x, spring, POS_EPS);
        self.y.retarget(now_s, goal.y, spring, POS_EPS);
    }
}

/// Scalar opacity track clamped strictly to `[0.0, 1.0]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OpacityTrack {
    inner: ScalarTrack,
}

impl OpacityTrack {
    #[inline]
    pub(crate) fn at_rest(opacity: f32) -> Self {
        Self {
            inner: ScalarTrack::at_rest(sanitize_opacity(opacity)),
        }
    }

    #[inline]
    pub(crate) fn target(&self) -> f32 {
        sanitize_opacity(self.inner.target())
    }

    #[inline]
    pub(crate) fn sample_and_settle(&mut self, now_s: f64) -> (f32, bool) {
        let (v, _, moving) = self.inner.sample_and_settle(now_s);
        (sanitize_opacity(v), moving)
    }

    #[inline]
    pub(crate) fn peek(&self, now_s: f64) -> f32 {
        let (v, _, _) = self.inner.sample(now_s);
        sanitize_opacity(v)
    }

    #[inline]
    pub(crate) fn is_moving(&self, now_s: f64) -> bool {
        self.inner.is_moving(now_s)
    }

    pub(crate) fn retarget(&mut self, now_s: f64, target: f32, spring: Option<Spring>) {
        self.inner
            .retarget(now_s, sanitize_opacity(target), spring, OPACITY_EPS);
    }
}
