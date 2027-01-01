//! 2D affine matrix ([`Affine2`]) and decomposed animatable transform ([`Transform2D`]) for
//! retained vector scenes.
//!
//! Uses column-major 2×3 storage `[a, b, c, d, tx, ty]` in Rune's y-down coordinate space
//! (`x' = a * x + c * y + tx`, `y' = b * x + d * y + ty`), matching
//! [`rune_motion::Transform::to_affine`].

const IDENTITY_EPS: f32 = 1e-6;
const DET_EPS: f32 = 1e-12;
/// Limit skew angle strictly away from ±π/2 so `tan()` never overflows or produces NaN.
const MAX_SKEW_RAD: f32 = std::f32::consts::FRAC_PI_2 - 1e-3;

#[inline]
fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

/// Column-major 2×3 affine transform `[a, b, c, d, tx, ty]` in y-down coordinates.
///
/// Maps `[x, y]` to `[a * x + c * y + tx, b * x + d * y + ty]`. Positive rotation turns clockwise
/// on screen, matching [`rune_shape::Shape::rotated`] and [`rune_motion::Transform`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine2(pub [f32; 6]);

impl Default for Affine2 {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine2 {
    /// Identity transform leaving every point unchanged.
    pub const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    /// Pure translation by `(tx, ty)`.
    #[inline]
    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self([1.0, 0.0, 0.0, 1.0, tx, ty])
    }

    /// Non-uniform scale by `(sx, sy)` about the origin.
    #[inline]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self([sx, 0.0, 0.0, sy, 0.0, 0.0])
    }

    /// Uniform scale by `s` about the origin.
    #[inline]
    pub const fn uniform_scale(s: f32) -> Self {
        Self::scale(s, s)
    }

    /// Clockwise rotation by `radians` about the origin. Non-finite angles return identity.
    #[inline]
    pub fn rotate(radians: f32) -> Self {
        if !radians.is_finite() || radians == 0.0 {
            return Self::IDENTITY;
        }
        let (s, c) = radians.sin_cos();
        Self([c, s, -s, c, 0.0, 0.0])
    }

    /// Clockwise rotation by `radians` about `pivot`. Non-finite inputs return identity.
    #[inline]
    pub fn rotate_about(radians: f32, pivot: [f32; 2]) -> Self {
        if !radians.is_finite() || !pivot[0].is_finite() || !pivot[1].is_finite() || radians == 0.0 {
            return Self::IDENTITY;
        }
        let (s, c) = radians.sin_cos();
        let tx = pivot[0] - (c * pivot[0] - s * pivot[1]);
        let ty = pivot[1] - (s * pivot[0] + c * pivot[1]);
        Self([c, s, -s, c, tx, ty])
    }

    /// 2D skew by `(skew_x, skew_y)` radians about the origin.
    ///
    /// Angles are clamped strictly inside `(-π/2, π/2)` and non-finite inputs fall back to `0.0`.
    #[inline]
    pub fn skew(skew_x: f32, skew_y: f32) -> Self {
        let kx = finite_or(skew_x, 0.0).clamp(-MAX_SKEW_RAD, MAX_SKEW_RAD).tan();
        let ky = finite_or(skew_y, 0.0).clamp(-MAX_SKEW_RAD, MAX_SKEW_RAD).tan();
        Self([1.0, ky, kx, 1.0, 0.0, 0.0])
    }

    /// Matrix product `self * rhs`: applies `rhs` first, then `self`.
    ///
    /// Matches scene-graph parenting (`parent_world.concat(child_local)`).
    #[inline]
    pub fn concat(self, rhs: Self) -> Self {
        let [m0, m1, m2, m3, m4, m5] = self.0;
        let [n0, n1, n2, n3, n4, n5] = rhs.0;
        Self([
            m0 * n0 + m2 * n1,
            m1 * n0 + m3 * n1,
            m0 * n2 + m2 * n3,
            m1 * n2 + m3 * n3,
            m0 * n4 + m2 * n5 + m4,
            m1 * n4 + m3 * n5 + m5,
        ])
    }

    /// Applies `self` first, then `after` (`after.concat(self)`).
    #[inline]
    pub fn then(self, after: Self) -> Self {
        after.concat(self)
    }

    /// Transforms a 2D point `p`.
    #[inline]
    pub fn transform_point(self, p: [f32; 2]) -> [f32; 2] {
        let [a, b, c, d, tx, ty] = self.0;
        [a * p[0] + c * p[1] + tx, b * p[0] + d * p[1] + ty]
    }

    /// Determinant `a * d - b * c` (signed area scale factor).
    #[inline]
    pub fn determinant(self) -> f32 {
        self.0[0] * self.0[3] - self.0[1] * self.0[2]
    }

    /// True when every matrix entry is finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.0.iter().all(|v| v.is_finite())
    }

    /// True when every entry is within `1e-6` of [`Self::IDENTITY`].
    #[inline]
    pub fn is_identity(self) -> bool {
        let [a, b, c, d, tx, ty] = self.0;
        (a - 1.0).abs() <= IDENTITY_EPS
            && b.abs() <= IDENTITY_EPS
            && c.abs() <= IDENTITY_EPS
            && (d - 1.0).abs() <= IDENTITY_EPS
            && tx.abs() <= IDENTITY_EPS
            && ty.abs() <= IDENTITY_EPS
    }

    /// True when the transform has no rotation, skew, or reflection (`b ≈ 0`, `c ≈ 0`, `a > 0`,
    /// `d > 0`), allowing axis-aligned `Op::Rect` / `Op::RectGradient` fast paths.
    #[inline]
    pub fn is_axis_aligned_positive(self) -> bool {
        let [a, b, c, d, tx, ty] = self.0;
        a.is_finite()
            && d.is_finite()
            && tx.is_finite()
            && ty.is_finite()
            && b.abs() <= IDENTITY_EPS
            && c.abs() <= IDENTITY_EPS
            && a > 0.0
            && d > 0.0
    }

    /// Isotropic geometric-mean scale `sqrt(|det|)` used to scale stroke widths under affine
    /// transforms (exact for uniform scale and rotation). Returns `0.0` for non-finite matrices.
    #[inline]
    pub fn stroke_scale(self) -> f32 {
        let det = self.determinant();
        if det.is_finite() { det.abs().sqrt() } else { 0.0 }
    }

    /// True when the linear part preserves angles and scales all directions equally (within 0.1%).
    #[inline]
    pub(crate) fn is_isotropic(self) -> bool {
        let [a, b, c, d, _, _] = self.0;
        let l0 = a * a + b * b;
        let l1 = c * c + d * d;
        let dot = a * c + b * d;
        let trace = l0 + l1;
        if !trace.is_finite() || trace <= DET_EPS {
            return true;
        }
        (l0 - l1).abs() <= 2e-3 * trace && dot.abs() <= 1e-3 * trace
    }

    /// Largest singular value of the 2×2 linear part (for scale-aware curve flattening).
    #[inline]
    pub(crate) fn max_scale(self) -> f32 {
        let [a, b, c, d, _, _] = self.0;
        let l0 = a * a + b * b;
        let l1 = c * c + d * d;
        let dot = a * c + b * d;
        let trace = l0 + l1;
        let disc = (l0 - l1).hypot(2.0 * dot);
        let s2 = 0.5 * (trace + disc);
        if s2.is_finite() && s2 > 0.0 { s2.sqrt() } else { 0.0 }
    }

    /// Returns the raw column-major `[a, b, c, d, tx, ty]` array.
    #[inline]
    pub const fn as_array(self) -> [f32; 6] {
        self.0
    }

    /// Multiplicative inverse, or `None` when singular or non-finite.
    pub fn inverse(self) -> Option<Self> {
        let [a, b, c, d, tx, ty] = self.0;
        let det = a * d - b * c;
        if !det.is_finite() || det.abs() <= DET_EPS {
            return None;
        }
        let inv = 1.0 / det;
        let ia = d * inv;
        let ib = -b * inv;
        let ic = -c * inv;
        let id = a * inv;
        let itx = -(ia * tx + ic * ty);
        let ity = -(ib * tx + id * ty);
        let out = Self([ia, ib, ic, id, itx, ity]);
        out.is_finite().then_some(out)
    }
}

/// Decomposed 2D transform whose components interpolate independently so spinning and scaling
/// never introduce unwanted shear.
///
/// Order of application about [`Self::pivot`]: scale → skew → rotate → translate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform2D {
    /// Translation `[tx, ty]` in parent coordinates.
    pub translate: [f32; 2],
    /// Scale factors `[sx, sy]` about `pivot`.
    pub scale: [f32; 2],
    /// Clockwise rotation in radians about `pivot` (unwrapped for multi-turn spins).
    pub rotate: f32,
    /// Skew angles `[skew_x, skew_y]` in radians about `pivot`.
    pub skew: [f32; 2],
    /// Local pivot `[px, py]` about which scale, skew, and rotation act.
    pub pivot: [f32; 2],
}

impl Default for Transform2D {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Transform2D {
    /// Identity transform (`translate: [0, 0]`, `scale: [1, 1]`, `rotate: 0`, `skew: [0, 0]`,
    /// `pivot: [0, 0]`).
    pub const IDENTITY: Self = Self {
        translate: [0.0, 0.0],
        scale: [1.0, 1.0],
        rotate: 0.0,
        skew: [0.0, 0.0],
        pivot: [0.0, 0.0],
    };

    /// Creates an identity [`Transform2D`].
    #[inline]
    pub const fn new() -> Self {
        Self::IDENTITY
    }

    /// Sets translation `[tx, ty]`.
    #[inline]
    pub const fn translated(mut self, translate: [f32; 2]) -> Self {
        self.translate = translate;
        self
    }

    /// Sets uniform scale `[s, s]` about `pivot`.
    #[inline]
    pub const fn scaled(mut self, s: f32) -> Self {
        self.scale = [s, s];
        self
    }

    /// Sets non-uniform scale `[sx, sy]` about `pivot`.
    #[inline]
    pub const fn scaled_xy(mut self, scale: [f32; 2]) -> Self {
        self.scale = scale;
        self
    }

    /// Sets clockwise rotation in radians about `pivot`.
    #[inline]
    pub const fn rotated(mut self, radians: f32) -> Self {
        self.rotate = radians;
        self
    }

    /// Sets clockwise rotation in degrees about `pivot`.
    #[inline]
    pub fn rotated_deg(mut self, degrees: f32) -> Self {
        self.rotate = degrees.to_radians();
        self
    }

    /// Sets skew angles `[skew_x, skew_y]` in radians about `pivot`.
    #[inline]
    pub const fn skewed(mut self, skew: [f32; 2]) -> Self {
        self.skew = skew;
        self
    }

    /// Sets the local pivot point `[px, py]` about which scale, skew, and rotation act.
    #[inline]
    pub const fn with_pivot(mut self, pivot: [f32; 2]) -> Self {
        self.pivot = pivot;
        self
    }

    /// Composes this decomposed transform into a column-major 2×3 [`Affine2`].
    ///
    /// Non-finite components fall back to identity values (`0.0` for translation/rotation/skew/pivot,
    /// `1.0` for scale).
    pub fn to_affine(self) -> Affine2 {
        let tx = finite_or(self.translate[0], 0.0);
        let ty = finite_or(self.translate[1], 0.0);
        let sx = finite_or(self.scale[0], 1.0);
        let sy = finite_or(self.scale[1], 1.0);
        let rot = finite_or(self.rotate, 0.0);
        let px = finite_or(self.pivot[0], 0.0);
        let py = finite_or(self.pivot[1], 0.0);
        let kx = finite_or(self.skew[0], 0.0);
        let ky = finite_or(self.skew[1], 0.0);

        let linear = if kx == 0.0 && ky == 0.0 {
            let (s, c) = rot.sin_cos();
            [c * sx, s * sx, -s * sy, c * sy]
        } else {
            let m = Affine2::rotate(rot).concat(Affine2::skew(kx, ky)).concat(Affine2::scale(sx, sy));
            [m.0[0], m.0[1], m.0[2], m.0[3]]
        };
        let [a, b, c, d] = linear;
        let ox = px + tx - (a * px + c * py);
        let oy = py + ty - (b * px + d * py);
        Affine2([a, b, c, d, ox, oy])
    }
}

impl From<rune_motion::Transform> for Transform2D {
    #[inline]
    fn from(t: rune_motion::Transform) -> Self {
        Self {
            translate: [t.translate.x, t.translate.y],
            scale: [t.scale.x, t.scale.y],
            rotate: t.rotate,
            skew: [0.0, 0.0],
            pivot: [0.0, 0.0],
        }
    }
}