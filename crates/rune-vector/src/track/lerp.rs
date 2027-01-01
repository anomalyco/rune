//! [`VectorLerp`] trait and built-in interpolation implementations (including premultiplied
//! OKLab [`Color`] and focal-aware [`ShapeGradient`] blending).

use rune_core::color::Color;
use rune_shape::{Gradient as ShapeGradient, GradientKind, Path};

use crate::morph::morph_paths;
use crate::transform::Transform2D;

const STOP_DEDUP_EPS: f32 = 1e-4;
const MAX_GRADIENT_STOPS: usize = 64;

#[inline]
fn in_srgb_unit(c: Color) -> bool {
    (0.0..=1.0).contains(&c.r) && (0.0..=1.0).contains(&c.g) && (0.0..=1.0).contains(&c.b)
}

#[inline]
fn clean_lerp_color(c: Color) -> Color {
    let channel = |x: f32| if x.is_finite() { x } else if x > 0.0 { 1.0 } else { 0.0 };
    let a = if c.a.is_nan() { 0.0 } else { c.a.clamp(0.0, 1.0) };
    Color { r: channel(c.r), g: channel(c.g), b: channel(c.b), a }
}

/// Linear interpolation trait for animated vector scene properties.
///
/// `t` is nominally in `0.0..=1.0`, though overshoot easings and underdamped springs may pass
/// values slightly outside that range. Types such as [`Color`] clamp output alpha to `0.0..=1.0`.
pub trait VectorLerp: Clone {
    /// Interpolates between `self` (`t = 0.0`) and `other` (`t = 1.0`).
    fn lerp(&self, other: &Self, t: f32) -> Self;
}

impl VectorLerp for f32 {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        if !t.is_finite() || t == 0.0 {
            *self
        } else if t == 1.0 {
            *other
        } else {
            self + (other - self) * t
        }
    }
}

impl VectorLerp for [f32; 2] {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        [self[0].lerp(&other[0], t), self[1].lerp(&other[1], t)]
    }
}

impl VectorLerp for [f32; 4] {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        [
            self[0].lerp(&other[0], t),
            self[1].lerp(&other[1], t),
            self[2].lerp(&other[2], t),
            self[3].lerp(&other[3], t),
        ]
    }
}

impl VectorLerp for Color {
    /// Interpolates in **premultiplied OKLab**, avoiding muddy grey midpoints on hue changes and
    /// avoiding darkening toward black when fading to [`Color::TRANSPARENT`]. Wide-gamut (e.g.
    /// Display P3) colours remain unclamped when either endpoint lies outside sRGB `[0, 1]`.
    fn lerp(&self, other: &Self, t: f32) -> Self {
        let c0 = clean_lerp_color(*self);
        let c1 = clean_lerp_color(*other);
        if !t.is_finite() || t <= 0.0 || c0 == c1 {
            return c0;
        }
        if t >= 1.0 {
            return c1;
        }
        let a0 = c0.a;
        let a1 = c1.a;
        let a = (a0 + (a1 - a0) * t).clamp(0.0, 1.0);
        if a <= 1e-6 {
            return Color::TRANSPARENT;
        }
        let lab0 = c0.to_oklab();
        let lab1 = c1.to_oklab();
        let inv_a = 1.0 / a;
        let l = (lab0[0] * a0 + (lab1[0] * a1 - lab0[0] * a0) * t) * inv_a;
        let ca = (lab0[1] * a0 + (lab1[1] * a1 - lab0[1] * a0) * t) * inv_a;
        let cb = (lab0[2] * a0 + (lab1[2] * a1 - lab0[2] * a0) * t) * inv_a;
        if in_srgb_unit(c0) && in_srgb_unit(c1) {
            Color::from_oklab([l, ca, cb, a])
        } else {
            Color::from_oklab_unclamped([l, ca, cb, a])
        }
    }
}

impl VectorLerp for Transform2D {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        if !t.is_finite() || t == 0.0 {
            return *self;
        }
        if t == 1.0 {
            return *other;
        }
        Self {
            translate: self.translate.lerp(&other.translate, t),
            scale: self.scale.lerp(&other.scale, t),
            rotate: self.rotate.lerp(&other.rotate, t),
            skew: self.skew.lerp(&other.skew, t),
            pivot: self.pivot.lerp(&other.pivot, t),
        }
    }
}

impl VectorLerp for ShapeGradient {
    fn lerp(&self, other: &Self, t: f32) -> Self {
        if !t.is_finite() || t <= 0.0 || self == other {
            return self.clone();
        }
        if t >= 1.0 {
            return other.clone();
        }
        if self.is_empty() {
            return other.with_alpha(t);
        }
        if other.is_empty() {
            return self.with_alpha(1.0 - t);
        }
        let kind = match (self.kind(), other.kind()) {
            (
                GradientKind::Linear { start: s0, end: e0 },
                GradientKind::Linear { start: s1, end: e1 },
            ) => GradientKind::Linear {
                start: s0.lerp(&s1, t),
                end: e0.lerp(&e1, t),
            },
            (GradientKind::LinearAngle { angle: a0 }, GradientKind::LinearAngle { angle: a1 }) => {
                GradientKind::LinearAngle { angle: a0.lerp(&a1, t) }
            }
            (
                GradientKind::Radial { center: c0, radius: r0, rotation: rot0 },
                GradientKind::Radial { center: c1, radius: r1, rotation: rot1 },
            ) => GradientKind::Radial {
                center: c0.lerp(&c1, t),
                radius: [r0[0].lerp(&r1[0], t).max(1e-4), r0[1].lerp(&r1[1], t).max(1e-4)],
                rotation: rot0.lerp(&rot1, t),
            },
            (k0, k1) => {
                if t < 0.5 { k0 } else { k1 }
            }
        };

        let s0 = self.stops();
        let s1 = other.stops();
        let stops: Vec<(f32, Color)> = if s0.len() == s1.len() {
            s0.iter()
                .zip(s1.iter())
                .map(|(&(p0, c0), &(p1, c1))| (p0.lerp(&p1, t).clamp(0.0, 1.0), c0.lerp(&c1, t)))
                .collect()
        } else {
            let mut positions = Vec::with_capacity(s0.len() + s1.len());
            for &(p, _) in s0 {
                positions.push(p);
            }
            for &(p, _) in s1 {
                positions.push(p);
            }
            rune_core::sort::small_sort_unstable_by(&mut positions, |a, b| a.total_cmp(b).is_lt());
            let mut unique: Vec<f32> = Vec::with_capacity(positions.len().min(MAX_GRADIENT_STOPS));
            for p in positions {
                if unique.last().is_none_or(|&prev| (p - prev).abs() > STOP_DEDUP_EPS) {
                    unique.push(p);
                    if unique.len() >= MAX_GRADIENT_STOPS {
                        break;
                    }
                }
            }
            unique
                .into_iter()
                .map(|p| (p, self.sample(p).lerp(&other.sample(p), t)))
                .collect()
        };
        let mut out = ShapeGradient::from_kind_and_stops(kind, &stops);
        if (self.focal().is_some() || other.focal().is_some())
            && let (GradientKind::Radial { center: c0, .. }, GradientKind::Radial { center: c1, .. }) =
                (self.kind(), other.kind())
        {
            let f0 = self.focal().unwrap_or(c0);
            let f1 = other.focal().unwrap_or(c1);
            out = out.with_focal(f0.lerp(&f1, t));
        }
        out
    }
}

impl VectorLerp for Path {
    #[inline]
    fn lerp(&self, other: &Self, t: f32) -> Self {
        morph_paths(self, other, t)
    }
}
