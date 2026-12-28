//! Row-major 3×3 homogeneous transform [`Matrix`], rounded-rectangle [`RRect`], and LTRB rect
//! helpers matching Skia's `SkMatrix` / `SkM44` / `SkRRect` conventions.

use std::f32::consts::FRAC_PI_2;

use rune_paint::{LocalMatrix, PERSPECTIVE_W_EPS, invert_homography_3x3, mul_homography_3x3};
use rune_shape::Path;

const EPS: f32 = 1e-6;

/// Row-major 3×3 homogeneous 2D transformation matrix (`[m00, m01, m02, m10, m11, m12, m20, m21, m22]`).
///
/// Maps column vector `[x, y, 1]^T` to `[x'/w, y'/w]` where:
/// - `x' = m00 * x + m01 * y + m02`
/// - `y' = m10 * x + m11 * y + m12`
/// - `w  = m20 * x + m21 * y + m22`
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix(pub [f32; 9]);

impl Default for Matrix {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Matrix {
    /// Identity 3×3 matrix.
    pub const IDENTITY: Self = Self([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    /// Builds a matrix from row-major `[m00, m01, m02, m10, m11, m12, m20, m21, m22]`.
    #[inline]
    pub const fn from_row_major(m: [f32; 9]) -> Self {
        Self(m)
    }

    /// Builds a matrix from column-major `[m00, m10, m20, m01, m11, m21, m02, m12, m22]`.
    #[inline]
    pub const fn from_col_major(m: [f32; 9]) -> Self {
        Self([m[0], m[3], m[6], m[1], m[4], m[7], m[2], m[5], m[8]])
    }

    /// Builds an affine matrix from `[a, b, c, d, tx, ty]` (`x' = a*x + b*y + tx`, `y' = c*x + d*y + ty`).
    #[inline]
    pub const fn from_affine([a, b, c, d, tx, ty]: [f32; 6]) -> Self {
        Self([a, b, tx, c, d, ty, 0.0, 0.0, 1.0])
    }

    /// Projects a row-major 4×4 matrix (`SkM44`) onto the `z = 0` plane (matching `SkM44::asM33`).
    #[inline]
    pub const fn from_m44_row_major(m: [f32; 16]) -> Self {
        Self([m[0], m[1], m[3], m[4], m[5], m[7], m[12], m[13], m[15]])
    }

    /// Projects a column-major 4×4 matrix onto the `z = 0` plane (matching `SkM44::asM33`).
    #[inline]
    pub const fn from_m44_col_major(m: [f32; 16]) -> Self {
        Self([m[0], m[4], m[12], m[1], m[5], m[13], m[3], m[7], m[15]])
    }

    /// Pure translation matrix.
    #[inline]
    pub const fn translate(dx: f32, dy: f32) -> Self {
        Self([1.0, 0.0, dx, 0.0, 1.0, dy, 0.0, 0.0, 1.0])
    }

    /// Pure scale matrix about the origin.
    #[inline]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self([sx, 0.0, 0.0, 0.0, sy, 0.0, 0.0, 0.0, 1.0])
    }

    /// Clockwise rotation (Y-down) by `radians` about the origin.
    #[inline]
    pub fn rotate_rad(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self([c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0])
    }

    /// Clockwise rotation (Y-down) by `degrees` about the origin.
    #[inline]
    pub fn rotate_deg(degrees: f32) -> Self {
        Self::rotate_rad(degrees.to_radians())
    }

    /// Clockwise rotation (Y-down) by `degrees` about `pivot`.
    #[inline]
    pub fn rotate_deg_about(degrees: f32, pivot: [f32; 2]) -> Self {
        let (s, c) = degrees.to_radians().sin_cos();
        let [px, py] = pivot;
        Self([
            c,
            -s,
            px - c * px + s * py,
            s,
            c,
            py - s * px - c * py,
            0.0,
            0.0,
            1.0,
        ])
    }

    /// Skew (shear) matrix (`x' = x + kx * y`, `y' = y + ky * x`).
    #[inline]
    pub const fn skew(kx: f32, ky: f32) -> Self {
        Self([1.0, kx, 0.0, ky, 1.0, 0.0, 0.0, 0.0, 1.0])
    }

    /// Returns `self * other` (applies `other` first, then `self`), matching `SkCanvas::concat`.
    #[inline]
    pub fn pre_concat(self, other: Self) -> Self {
        Self(mul_homography_3x3(self.0, other.0))
    }

    /// Returns `other * self` (applies `self` first, then `other`).
    #[inline]
    pub fn post_concat(self, other: Self) -> Self {
        Self(mul_homography_3x3(other.0, self.0))
    }

    /// Returns `true` when every entry is finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.0.iter().all(|v| v.is_finite())
    }

    /// Returns `true` when this matrix has no perspective row distortion.
    #[inline]
    pub fn is_affine(self) -> bool {
        self.0[6].abs() <= EPS && self.0[7].abs() <= EPS && (self.0[8] - 1.0).abs() <= EPS
    }

    /// Returns `true` when this matrix includes perspective terms.
    #[inline]
    pub fn has_perspective(self) -> bool {
        !self.is_affine()
    }

    /// Returns `true` when this matrix is strictly scale + translate (no rotation, skew, or perspective).
    #[inline]
    pub fn is_scale_translate(self) -> bool {
        self.is_affine() && self.0[1].abs() <= EPS && self.0[3].abs() <= EPS
    }

    /// Returns `true` when this matrix is pure translation.
    #[inline]
    pub fn is_translate(self) -> bool {
        self.is_scale_translate()
            && (self.0[0] - 1.0).abs() <= EPS
            && (self.0[4] - 1.0).abs() <= EPS
    }

    /// Returns `true` when this matrix is approximately the identity.
    #[inline]
    pub fn is_identity(self) -> bool {
        self.is_translate() && self.0[2].abs() <= EPS && self.0[5].abs() <= EPS
    }

    /// Extracts `[a, b, c, d, tx, ty]` when affine.
    #[inline]
    pub fn as_affine(self) -> Option<[f32; 6]> {
        self.is_affine()
            .then_some([self.0[0], self.0[1], self.0[3], self.0[4], self.0[2], self.0[5]])
    }

    /// Converts to [`LocalMatrix`] for [`rune_paint::PaintShader`].
    #[inline]
    pub const fn as_local_matrix(self) -> LocalMatrix {
        LocalMatrix::from_array(self.0)
    }

    /// Computes the inverse matrix, or `None` when singular or non-finite.
    pub fn invert(self) -> Option<Self> {
        let inv = invert_homography_3x3(self.0)?;
        let out = inv.map(|v| v as f32);
        out.iter().all(|v| v.is_finite()).then_some(Self(out))
    }

    /// Maps a 2D point, returning `None` when the homogeneous denominator `w <= 0` or non-finite.
    #[inline]
    pub fn map_point(self, [x, y]: [f32; 2]) -> Option<[f32; 2]> {
        let m = self.0;
        if self.is_affine() {
            let px = m[0] * x + m[1] * y + m[2];
            let py = m[3] * x + m[4] * y + m[5];
            return (px.is_finite() && py.is_finite()).then_some([px, py]);
        }
        let (xd, yd) = (f64::from(x), f64::from(y));
        let w = f64::from(m[6]) * xd + f64::from(m[7]) * yd + f64::from(m[8]);
        if !w.is_finite() || w <= PERSPECTIVE_W_EPS {
            return None;
        }
        let px = ((f64::from(m[0]) * xd + f64::from(m[1]) * yd + f64::from(m[2])) / w) as f32;
        let py = ((f64::from(m[3]) * xd + f64::from(m[4]) * yd + f64::from(m[5])) / w) as f32;
        (px.is_finite() && py.is_finite()).then_some([px, py])
    }

    /// Maps an LTRB rectangle to its axis-aligned LTRB bounding box in target space.
    pub fn map_rect(self, r: [f32; 4]) -> Option<[f32; 4]> {
        let r = normalize_ltrb(r);
        if !r.iter().all(|v| v.is_finite()) {
            return None;
        }
        let corners = [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]];
        let mut x0 = f32::INFINITY;
        let mut y0 = f32::INFINITY;
        let mut x1 = f32::NEG_INFINITY;
        let mut y1 = f32::NEG_INFINITY;
        for c in corners {
            let p = self.map_point(c)?;
            x0 = x0.min(p[0]);
            y0 = y0.min(p[1]);
            x1 = x1.max(p[0]);
            y1 = y1.max(p[1]);
        }
        Some([x0, y0, x1, y1])
    }

    /// Approximate isotropic scale factor derived from the upper-left 2×2 Jacobian.
    #[inline]
    pub fn approx_scale(self) -> f32 {
        let m = self.0;
        let sx = (m[0] * m[0] + m[3] * m[3]).sqrt();
        let sy = (m[1] * m[1] + m[4] * m[4]).sqrt();
        let s = (sx * sy).sqrt();
        if s.is_finite() && s > 0.0 {
            s
        } else {
            let mx = sx.max(sy);
            if mx.is_finite() && mx > 0.0 { mx } else { 1.0 }
        }
    }
}

/// Rounded rectangle with per-corner elliptical radii (`[TL, TR, BR, BL]`), matching `SkRRect`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RRect {
    /// Bounding rectangle in LTRB order (`[left, top, right, bottom]`).
    pub rect: [f32; 4],
    /// Per-corner `[rx, ry]` radii in `[top_left, top_right, bottom_right, bottom_left]` order.
    pub radii: [[f32; 2]; 4],
}

impl RRect {
    /// Sharp-cornered rectangle.
    #[inline]
    pub const fn from_rect(rect: [f32; 4]) -> Self {
        Self { rect, radii: [[0.0; 2]; 4] }
    }

    /// Uniform elliptical corner radii `(rx, ry)`.
    #[inline]
    pub const fn from_rect_xy(rect: [f32; 4], rx: f32, ry: f32) -> Self {
        Self { rect, radii: [[rx, ry]; 4] }
    }

    /// Per-corner circular radii `[tl, tr, br, bl]`.
    #[inline]
    pub const fn from_rect_circular(rect: [f32; 4], r: [f32; 4]) -> Self {
        Self {
            rect,
            radii: [[r[0], r[0]], [r[1], r[1]], [r[2], r[2]], [r[3], r[3]]],
        }
    }

    /// Per-corner elliptical radii `[tl, tr, br, bl]`.
    #[inline]
    pub const fn from_rect_radii(rect: [f32; 4], radii: [[f32; 2]; 4]) -> Self {
        Self { rect, radii }
    }

    /// Oval inscribed in `rect`.
    #[inline]
    pub fn from_oval(rect: [f32; 4]) -> Self {
        let r = normalize_ltrb(rect);
        let rx = (r[2] - r[0]) * 0.5;
        let ry = (r[3] - r[1]) * 0.5;
        Self { rect: r, radii: [[rx, ry]; 4] }
    }

    /// Returns a normalized copy whose radii are non-negative and scaled down proportionally
    /// (matching Skia's `SkRRect::scaleRadii`) so adjacent corners never exceed the edge length.
    pub fn normalized(self) -> Self {
        let rect = normalize_ltrb(self.rect);
        let w = (rect[2] - rect[0]).max(0.0);
        let h = (rect[3] - rect[1]).max(0.0);
        let mut radii = self.radii.map(|[rx, ry]| {
            let x = if rx.is_finite() && rx > 0.0 { rx } else { 0.0 };
            let y = if ry.is_finite() && ry > 0.0 { ry } else { 0.0 };
            if x == 0.0 || y == 0.0 { [0.0, 0.0] } else { [x, y] }
        });
        if w <= 0.0 || h <= 0.0 {
            return Self { rect, radii: [[0.0; 2]; 4] };
        }
        let mut scale = 1.0_f32;
        let fit = |sum: f32, limit: f32, s: &mut f32| {
            if sum > limit && sum > 0.0 {
                *s = (*s).min(limit / sum);
            }
        };
        fit(radii[0][0] + radii[1][0], w, &mut scale);
        fit(radii[1][1] + radii[2][1], h, &mut scale);
        fit(radii[2][0] + radii[3][0], w, &mut scale);
        fit(radii[3][1] + radii[0][1], h, &mut scale);
        if scale < 1.0 {
            for r in &mut radii {
                r[0] *= scale;
                r[1] *= scale;
            }
        }
        Self { rect, radii }
    }

    /// Returns `true` when every corner is sharp.
    #[inline]
    pub fn is_rect(self) -> bool {
        self.radii.iter().all(|&[rx, ry]| rx <= 0.0 || ry <= 0.0)
    }

    /// Returns `[tl, tr, br, bl]` when every corner is circular (`rx == ry`).
    #[inline]
    pub fn circular_radii(self) -> Option<[f32; 4]> {
        let n = self.normalized();
        let mut out = [0.0; 4];
        for (i, &[rx, ry]) in n.radii.iter().enumerate() {
            if (rx - ry).abs() > 1e-3 {
                return None;
            }
            out[i] = rx;
        }
        Some(out)
    }

    /// Flattens this rounded rectangle into a closed clockwise [`Path`].
    pub fn to_path(self, scale_hint: f32) -> Path {
        let n = self.normalized();
        if is_empty_ltrb(n.rect) {
            return Path::new();
        }
        let [l, t, r, b] = n.rect;
        let corners = [
            ([l + n.radii[0][0], t + n.radii[0][1]], n.radii[0], std::f32::consts::PI, [l, t]),
            ([r - n.radii[1][0], t + n.radii[1][1]], n.radii[1], -FRAC_PI_2, [r, t]),
            ([r - n.radii[2][0], b - n.radii[2][1]], n.radii[2], 0.0, [r, b]),
            ([l + n.radii[3][0], b - n.radii[3][1]], n.radii[3], FRAC_PI_2, [l, b]),
        ];
        let s = if scale_hint.is_finite() && scale_hint > 0.0 { scale_hint } else { 1.0 };
        let mut pts: Vec<[f32; 2]> = Vec::with_capacity(32);
        for (center, [rx, ry], start, sharp) in corners {
            if rx <= 1e-4 || ry <= 1e-4 {
                push_dedup(&mut pts, sharp);
                continue;
            }
            let rmax = rx.max(ry) * s;
            let steps = ((rmax.sqrt() * 2.5).ceil() as usize).clamp(4, 32);
            for i in 0..=steps {
                let a = start + FRAC_PI_2 * (i as f32 / steps as f32);
                let (sa, ca) = a.sin_cos();
                push_dedup(&mut pts, [center[0] + ca * rx, center[1] + sa * ry]);
            }
        }
        if pts.len() >= 2 {
            let first = pts[0];
            let last = pts[pts.len() - 1];
            if (first[0] - last[0]).abs() <= 1e-4 && (first[1] - last[1]).abs() <= 1e-4 {
                pts.pop();
            }
        }
        Path::new().polygon(pts)
    }
}

#[inline]
fn push_dedup(pts: &mut Vec<[f32; 2]>, p: [f32; 2]) {
    if let Some(&last) = pts.last()
        && (last[0] - p[0]).abs() <= 1e-4
        && (last[1] - p[1]).abs() <= 1e-4
    {
        return;
    }
    pts.push(p);
}

/// Normalizes an LTRB rectangle so `left <= right` and `top <= bottom`.
#[inline]
pub(crate) fn normalize_ltrb([l, t, r, b]: [f32; 4]) -> [f32; 4] {
    [l.min(r), t.min(b), l.max(r), t.max(b)]
}

/// Returns `true` when an LTRB rectangle has non-positive area or non-finite edges.
#[inline]
pub(crate) fn is_empty_ltrb([l, t, r, b]: [f32; 4]) -> bool {
    !(l.is_finite() && t.is_finite() && r.is_finite() && b.is_finite() && r > l && b > t)
}

/// Intersects two LTRB rectangles, returning an empty rect when disjoint.
#[inline]
pub(crate) fn intersect_ltrb(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let x0 = a[0].max(b[0]);
    let y0 = a[1].max(b[1]);
    let x1 = a[2].min(b[2]);
    let y1 = a[3].min(b[3]);
    if x1 > x0 && y1 > y0 { [x0, y0, x1, y1] } else { [0.0; 4] }
}

/// Converts an LTRB rectangle to `[x, y, width, height]`.
#[inline]
pub(crate) fn ltrb_to_xywh([l, t, r, b]: [f32; 4]) -> [f32; 4] {
    [l, t, (r - l).max(0.0), (b - t).max(0.0)]
}

/// Snaps an LTRB rectangle outward to integer pixel bounds clamped to `[0, 0, max_w, max_h]`.
#[inline]
pub(crate) fn snap_out_ltrb(r: [f32; 4], max_w: u32, max_h: u32) -> Option<[i32; 4]> {
    if is_empty_ltrb(r) || max_w == 0 || max_h == 0 {
        return None;
    }
    let x0 = (r[0].floor() as i64).clamp(0, i64::from(max_w)) as i32;
    let y0 = (r[1].floor() as i64).clamp(0, i64::from(max_h)) as i32;
    let x1 = (r[2].ceil() as i64).clamp(0, i64::from(max_w)) as i32;
    let y1 = (r[3].ceil() as i64).clamp(0, i64::from(max_h)) as i32;
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}
