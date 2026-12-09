//! Composable 5×4 colour-matrix filters evaluated in straight sRGB, matching W3C Filter Effects
//! Level 1 (CSS `filter` and SVG `feColorMatrix`).
//!
//! Row-major `[f32; 20]` storage represents four rows by five columns:
//!
//! ```text
//! [ r' ]   [ m00  m01  m02  m03  m04 ]   [ r ]
//! [ g' ] = [ m10  m11  m12  m13  m14 ] * [ g ]
//! [ b' ]   [ m20  m21  m22  m23  m24 ]   [ b ]
//! [ a' ]   [ m30  m31  m32  m33  m34 ]   [ a ]
//!                                        [ 1 ]
//! ```
//!
//! The implied fifth row is `[0, 0, 0, 0, 1]`. Channels are normalized in `[0.0, 1.0]`, and
//! clamped evaluation helpers clamp output components to `[0.0, 1.0]` (`NaN` maps to `0.0`).

use std::hash::{Hash, Hasher};

use crate::color::{Color, extended_srgb_encode, hash_bits, srgb_decode};

/// ITU-R BT.709 / sRGB relative luminance weights (shared with [`Color::luminance`]).
const LUMA_R: f32 = 0.2126;
const LUMA_G: f32 = 0.7152;
const LUMA_B: f32 = 0.0722;

#[inline]
fn canon(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
fn clamp_unit(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

/// A 5×4 row-major affine RGBA colour matrix evaluated in straight sRGB space.
///
/// Use preset constructors ([`Self::brightness`], [`Self::contrast`], [`Self::saturate`],
/// [`Self::grayscale`], [`Self::sepia`], [`Self::invert`], [`Self::hue_rotate`],
/// [`Self::hue_rotate_deg`], [`Self::opacity`], [`Self::luminance_to_alpha`]) and compose chains
/// left-to-right with [`Self::then`].
///
/// ```
/// use rune_core::{Color, ColorMatrix};
///
/// let filter = ColorMatrix::saturate(1.5).then(ColorMatrix::contrast(1.1));
/// let out = filter.apply(Color::WHITE);
/// assert!((out.r - 1.0).abs() < 1e-5 && (out.a - 1.0).abs() < 1e-5);
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorMatrix([f32; 20]);

impl Default for ColorMatrix {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Hashes consistently with `PartialEq` (`-0.0` and `0.0` hash alike; all NaNs hash alike), so
/// `ColorMatrix` can participate in `memo` versions and inherited paint keys.
impl Hash for ColorMatrix {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.map(hash_bits).hash(state);
    }
}

impl From<[f32; 20]> for ColorMatrix {
    #[inline]
    fn from(m: [f32; 20]) -> Self {
        Self::from_array(m)
    }
}

impl From<[[f32; 5]; 4]> for ColorMatrix {
    #[inline]
    fn from(rows: [[f32; 5]; 4]) -> Self {
        Self::from_rows(rows)
    }
}

impl ColorMatrix {
    /// The identity 5×4 colour matrix: leaves every in-gamut RGBA colour unchanged.
    pub const IDENTITY: Self = Self([
        1.0, 0.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 1.0, 0.0,
    ]);

    /// Constructs a colour matrix from 20 row-major coefficients (`4` rows × `5` columns).
    #[inline]
    pub const fn from_array(m: [f32; 20]) -> Self {
        Self(m)
    }

    /// Constructs a colour matrix from four 5-element rows (`[r, g, b, a, offset]`).
    #[inline]
    pub const fn from_rows(rows: [[f32; 5]; 4]) -> Self {
        let [r0, r1, r2, r3] = rows;
        Self([
            r0[0], r0[1], r0[2], r0[3], r0[4],
            r1[0], r1[1], r1[2], r1[3], r1[4],
            r2[0], r2[1], r2[2], r2[3], r2[4],
            r3[0], r3[1], r3[2], r3[3], r3[4],
        ])
    }

    /// Returns the 20 row-major coefficients.
    #[inline]
    pub const fn to_array(self) -> [f32; 20] {
        self.0
    }

    /// Returns a reference to the 20 row-major coefficients.
    #[inline]
    pub const fn as_slice(&self) -> &[f32; 20] {
        &self.0
    }

    /// Returns the four 5-element rows (`[r, g, b, a, offset]`).
    #[inline]
    pub const fn to_rows(self) -> [[f32; 5]; 4] {
        let m = self.0;
        [
            [m[0], m[1], m[2], m[3], m[4]],
            [m[5], m[6], m[7], m[8], m[9]],
            [m[10], m[11], m[12], m[13], m[14]],
            [m[15], m[16], m[17], m[18], m[19]],
        ]
    }

    /// Splits this 5×4 matrix into a column-major 4×4 matrix (matching WGSL `mat4x4<f32>`) and a
    /// 4-channel additive offset (`vec4<f32>`), such that `mat * rgba + offset` matches
    /// [`Self::apply_srgb_unclamped`].
    #[inline]
    pub const fn to_columns_4x4_and_offset(self) -> ([[f32; 4]; 4], [f32; 4]) {
        let m = self.0;
        (
            [
                [m[0], m[5], m[10], m[15]],
                [m[1], m[6], m[11], m[16]],
                [m[2], m[7], m[12], m[17]],
                [m[3], m[8], m[13], m[18]],
            ],
            [m[4], m[9], m[14], m[19]],
        )
    }

    /// Returns `true` when every coefficient equals [`Self::IDENTITY`] (`-0.0 == 0.0`).
    #[inline]
    pub fn is_identity(self) -> bool {
        self.0 == Self::IDENTITY.0
    }

    /// Returns `true` when all 20 coefficients are finite (`!is_nan() && !is_infinite()`).
    #[inline]
    pub fn is_finite(self) -> bool {
        self.0.iter().all(|v| v.is_finite())
    }

    /// Returns a copy with negative zero (`-0.0`) normalized to `+0.0`.
    #[inline]
    pub fn canonicalize(self) -> Self {
        Self(self.0.map(canon))
    }

    /// Brightness multiplier matching CSS `brightness(amount)` in sRGB.
    ///
    /// `1.0` (or non-finite) returns [`Self::IDENTITY`]; values `<= 0.0` clamp to `0.0` (black,
    /// preserving alpha); values `> 1.0` brighten.
    #[inline]
    pub fn brightness(amount: f32) -> Self {
        if !amount.is_finite() || amount == 1.0 {
            return Self::IDENTITY;
        }
        let b = canon(amount.max(0.0));
        Self([
            b, 0.0, 0.0, 0.0, 0.0,
            0.0, b, 0.0, 0.0, 0.0,
            0.0, 0.0, b, 0.0, 0.0,
            0.0, 0.0, 0.0, 1.0, 0.0,
        ])
    }

    /// Contrast adjustment matching CSS `contrast(amount)` in sRGB around midpoint `0.5`.
    ///
    /// `1.0` (or non-finite) returns [`Self::IDENTITY`]; values `<= 0.0` clamp to `0.0` (flat
    /// mid-grey `0.5`); values `> 1.0` increase contrast.
    #[inline]
    pub fn contrast(amount: f32) -> Self {
        if !amount.is_finite() || amount == 1.0 {
            return Self::IDENTITY;
        }
        let c = canon(amount.max(0.0));
        let t = canon(0.5 * (1.0 - c));
        Self([
            c, 0.0, 0.0, 0.0, t,
            0.0, c, 0.0, 0.0, t,
            0.0, 0.0, c, 0.0, t,
            0.0, 0.0, 0.0, 1.0, 0.0,
        ])
    }

    /// Saturation adjustment matching CSS `saturate(amount)` in sRGB using Rec. 709 luminance
    /// weights (`0.2126`, `0.7152`, `0.0722`).
    ///
    /// `1.0` (or non-finite) returns [`Self::IDENTITY`]; values `<= 0.0` clamp to `0.0` (full
    /// greyscale); values `> 1.0` boost chroma (e.g. `1.6`–`1.8` for glass vibrancy).
    #[inline]
    pub fn saturate(amount: f32) -> Self {
        if !amount.is_finite() || amount == 1.0 {
            return Self::IDENTITY;
        }
        let s = amount.max(0.0);
        let inv = 1.0 - s;
        let r = canon(LUMA_R * inv);
        let g = canon(LUMA_G * inv);
        let b = canon(LUMA_B * inv);
        Self([
            canon(r + s), g, b, 0.0, 0.0,
            r, canon(g + s), b, 0.0, 0.0,
            r, g, canon(b + s), 0.0, 0.0,
            0.0, 0.0, 0.0, 1.0, 0.0,
        ])
    }

    /// Greyscale filter matching CSS `grayscale(amount)` in sRGB (`amount` clamped to `[0.0, 1.0]`).
    ///
    /// Equal to [`Self::saturate(1.0 - amount.clamp(0.0, 1.0))`](Self::saturate). `0.0` (or
    /// non-finite) returns [`Self::IDENTITY`]; `1.0` converts completely to Rec. 709 greyscale.
    #[inline]
    pub fn grayscale(amount: f32) -> Self {
        if !amount.is_finite() {
            return Self::IDENTITY;
        }
        let g = amount.clamp(0.0, 1.0);
        if g == 0.0 {
            return Self::IDENTITY;
        }
        Self::saturate(1.0 - g)
    }

    /// Sepia tone filter matching W3C Filter Effects Level 1 `sepia(amount)` (`amount` clamped to
    /// `[0.0, 1.0]`). `0.0` (or non-finite) returns [`Self::IDENTITY`].
    #[inline]
    pub fn sepia(amount: f32) -> Self {
        if !amount.is_finite() {
            return Self::IDENTITY;
        }
        let t = amount.clamp(0.0, 1.0);
        if t == 0.0 {
            return Self::IDENTITY;
        }
        let inv = 1.0 - t;
        Self([
            canon(0.393 + 0.607 * inv), canon(0.769 * t), canon(0.189 * t), 0.0, 0.0,
            canon(0.349 * t), canon(0.686 + 0.314 * inv), canon(0.168 * t), 0.0, 0.0,
            canon(0.272 * t), canon(0.534 * t), canon(0.131 + 0.869 * inv), 0.0, 0.0,
            0.0, 0.0, 0.0, 1.0, 0.0,
        ])
    }

    /// Colour inversion matching CSS `invert(amount)` (`amount` clamped to `[0.0, 1.0]`).
    ///
    /// `0.0` (or non-finite) returns [`Self::IDENTITY`]; `0.5` maps every RGB colour to flat
    /// mid-grey `0.5`; `1.0` fully inverts RGB (`1.0 - c`) while preserving alpha.
    #[inline]
    pub fn invert(amount: f32) -> Self {
        if !amount.is_finite() {
            return Self::IDENTITY;
        }
        let t = amount.clamp(0.0, 1.0);
        if t == 0.0 {
            return Self::IDENTITY;
        }
        let k = canon(1.0 - 2.0 * t);
        Self([
            k, 0.0, 0.0, 0.0, t,
            0.0, k, 0.0, 0.0, t,
            0.0, 0.0, k, 0.0, t,
            0.0, 0.0, 0.0, 1.0, 0.0,
        ])
    }

    /// Hue rotation by `radians`, matching W3C Filter Effects Level 1 / SVG `feColorMatrix`
    /// `type="hueRotate"`. `0.0` (or non-finite) returns [`Self::IDENTITY`].
    #[inline]
    pub fn hue_rotate(radians: f32) -> Self {
        if !radians.is_finite() || radians == 0.0 {
            return Self::IDENTITY;
        }
        let (s, c) = radians.sin_cos();
        Self([
            canon(0.213 + c * 0.787 - s * 0.213),
            canon(0.715 - c * 0.715 - s * 0.715),
            canon(0.072 - c * 0.072 + s * 0.928),
            0.0,
            0.0,
            canon(0.213 - c * 0.213 + s * 0.143),
            canon(0.715 + c * 0.285 + s * 0.140),
            canon(0.072 - c * 0.072 - s * 0.283),
            0.0,
            0.0,
            canon(0.213 - c * 0.213 - s * 0.787),
            canon(0.715 - c * 0.715 + s * 0.715),
            canon(0.072 + c * 0.928 + s * 0.072),
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            1.0,
            0.0,
        ])
    }

    /// Convenience wrapper around [`Self::hue_rotate`] taking degrees.
    #[inline]
    pub fn hue_rotate_deg(degrees: f32) -> Self {
        if !degrees.is_finite() || degrees == 0.0 {
            return Self::IDENTITY;
        }
        Self::hue_rotate(degrees.to_radians())
    }

    /// Alpha multiplier matching CSS `opacity(amount)` (`amount` clamped to `[0.0, 1.0]`).
    /// `1.0` (or non-finite) returns [`Self::IDENTITY`].
    #[inline]
    pub fn opacity(amount: f32) -> Self {
        if !amount.is_finite() {
            return Self::IDENTITY;
        }
        let a = canon(amount.clamp(0.0, 1.0));
        if a == 1.0 {
            return Self::IDENTITY;
        }
        Self([
            1.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 0.0, a, 0.0,
        ])
    }

    /// Converts Rec. 709 RGB luminance into the alpha channel and clears RGB to zero, matching SVG
    /// `feColorMatrix type="luminanceToAlpha"`.
    #[inline]
    pub const fn luminance_to_alpha() -> Self {
        Self([
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            0.0, 0.0, 0.0, 0.0, 0.0,
            LUMA_R, LUMA_G, LUMA_B, 0.0, 0.0,
        ])
    }

    /// Composes `self` followed by `next` (`x -> next(self(x))`, i.e. affine product `next * self`),
    /// matching left-to-right CSS filter chain order.
    ///
    /// Note that composition multiplies the unclamped affine matrices (matching single-pass shader
    /// evaluation); calling `next.apply(self.apply(c))` clamps intermediate channels to `[0, 1]`.
    #[inline]
    pub fn then(self, next: Self) -> Self {
        if self.is_identity() {
            return next;
        }
        if next.is_identity() {
            return self;
        }
        let a = &self.0;
        let b = &next.0;
        let mut out = [0.0_f32; 20];
        for r in 0..4 {
            let ro = r * 5;
            for c in 0..4 {
                out[ro + c] = canon(
                    b[ro] * a[c]
                        + b[ro + 1] * a[5 + c]
                        + b[ro + 2] * a[10 + c]
                        + b[ro + 3] * a[15 + c],
                );
            }
            out[ro + 4] = canon(
                b[ro] * a[4]
                    + b[ro + 1] * a[9]
                    + b[ro + 2] * a[14]
                    + b[ro + 3] * a[19]
                    + b[ro + 4],
            );
        }
        Self(out)
    }

    /// Element-wise linear interpolation from `self` (`t == 0.0`) to `other` (`t == 1.0`).
    /// Non-finite `t` returns `self`. Values outside `[0.0, 1.0]` are permitted for spring overshoot.
    #[inline]
    pub fn mix(self, other: Self, t: f32) -> Self {
        if !t.is_finite() || t == 0.0 {
            return self;
        }
        if t == 1.0 {
            return other;
        }
        Self(std::array::from_fn(|i| canon(self.0[i] + (other.0[i] - self.0[i]) * t)))
    }

    /// Evaluates this matrix on straight sRGB `[r, g, b, a]` without clamping the output.
    #[inline]
    pub fn apply_srgb_unclamped(self, [r, g, b, a]: [f32; 4]) -> [f32; 4] {
        let m = &self.0;
        [
            m[0] * r + m[1] * g + m[2] * b + m[3] * a + m[4],
            m[5] * r + m[6] * g + m[7] * b + m[8] * a + m[9],
            m[10] * r + m[11] * g + m[12] * b + m[13] * a + m[14],
            m[15] * r + m[16] * g + m[17] * b + m[18] * a + m[19],
        ]
    }

    /// Evaluates this matrix on straight sRGB `[r, g, b, a]`, clamping each output channel to
    /// `[0.0, 1.0]` (`NaN` maps to `0.0`).
    #[inline]
    pub fn apply_srgb(self, rgba: [f32; 4]) -> [f32; 4] {
        if self.is_identity() {
            return rgba.map(clamp_unit);
        }
        self.apply_srgb_unclamped(rgba).map(clamp_unit)
    }

    /// Evaluates this matrix on a linear-light straight-alpha [`Color`] in sRGB space and returns
    /// the resulting linear-light [`Color`].
    ///
    /// [`Self::IDENTITY`] returns `color` unchanged with zero rounding. Non-negative channels use
    /// the exact sRGB transfer curve (so `ColorMatrix::brightness(k).apply(c)` matches
    /// [`Color::brightness`]); negative wide-gamut channels use sign-preserving
    /// [`extended_srgb_encode`] before clamping the filtered output to `[0.0, 1.0]`.
    #[inline]
    pub fn apply(self, color: Color) -> Color {
        if self.is_identity() {
            return color;
        }
        let encoded = [
            extended_srgb_encode(color.r),
            extended_srgb_encode(color.g),
            extended_srgb_encode(color.b),
            clamp_unit(color.a),
        ];
        let out = self.apply_srgb(encoded);
        Color {
            r: srgb_decode(out[0]),
            g: srgb_decode(out[1]),
            b: srgb_decode(out[2]),
            a: out[3],
        }
    }

    /// Evaluates this matrix on a premultiplied RGBA `[r, g, b, a]` colour in sRGB space.
    ///
    /// Set `srgb = true` when `c` is premultiplied in sRGB encoding (`srgb_blend` targets,
    /// [`Color::premul_srgb`]), or `false` when `c` is premultiplied in linear light
    /// ([`Color::premul`]).
    #[inline]
    pub fn apply_premul(self, c: [f32; 4], srgb: bool) -> [f32; 4] {
        if self.is_identity() {
            return c;
        }
        let a = c[3];
        if a.is_nan() || a <= 1e-6 {
            if self.0[19] <= 0.0 || self.0[19].is_nan() {
                return [0.0; 4];
            }
            let out = self.apply_srgb([0.0, 0.0, 0.0, 0.0]);
            let oa = out[3];
            return if srgb {
                [out[0] * oa, out[1] * oa, out[2] * oa, oa]
            } else {
                [srgb_decode(out[0]) * oa, srgb_decode(out[1]) * oa, srgb_decode(out[2]) * oa, oa]
            };
        }
        let inv_a = 1.0 / a;
        let straight = if srgb {
            [c[0] * inv_a, c[1] * inv_a, c[2] * inv_a, clamp_unit(a)]
        } else {
            [
                extended_srgb_encode(c[0] * inv_a),
                extended_srgb_encode(c[1] * inv_a),
                extended_srgb_encode(c[2] * inv_a),
                clamp_unit(a),
            ]
        };
        let out = self.apply_srgb(straight);
        let oa = out[3];
        if srgb {
            [out[0] * oa, out[1] * oa, out[2] * oa, oa]
        } else {
            [srgb_decode(out[0]) * oa, srgb_decode(out[1]) * oa, srgb_decode(out[2]) * oa, oa]
        }
    }

    /// In-place CPU filter pass over straight-alpha sRGB `RGBA8` pixels (`[r, g, b, a, ...]`).
    /// Trailing partial pixels (if `pixels.len() % 4 != 0`) are left untouched.
    pub fn apply_rgba_u8(self, pixels: &mut [u8]) {
        if self.is_identity() {
            return;
        }
        let inv = 1.0 / 255.0;
        for px in pixels.as_chunks_mut::<4>().0 {
            let out = self.apply_srgb([
                px[0] as f32 * inv,
                px[1] as f32 * inv,
                px[2] as f32 * inv,
                px[3] as f32 * inv,
            ]);
            px[0] = (out[0] * 255.0).round() as u8;
            px[1] = (out[1] * 255.0).round() as u8;
            px[2] = (out[2] * 255.0).round() as u8;
            px[3] = (out[3] * 255.0).round() as u8;
        }
    }

    /// In-place CPU filter pass over premultiplied sRGB `BGRA8` pixels (`[b, g, r, a, ...]`),
    /// matching Rune's CPU target buffer layout. Trailing partial pixels are left untouched.
    pub fn apply_bgra_premul_u8(self, pixels: &mut [u8]) {
        if self.is_identity() {
            return;
        }
        let inv = 1.0 / 255.0;
        for px in pixels.as_chunks_mut::<4>().0 {
            let out = self.apply_premul(
                [
                    px[2] as f32 * inv,
                    px[1] as f32 * inv,
                    px[0] as f32 * inv,
                    px[3] as f32 * inv,
                ],
                true,
            );
            px[0] = (out[2] * 255.0).round() as u8;
            px[1] = (out[1] * 255.0).round() as u8;
            px[2] = (out[0] * 255.0).round() as u8;
            px[3] = (out[3] * 255.0).round() as u8;
        }
    }

    /// In-place CPU filter pass over premultiplied float RGBA pixels (either sRGB-encoded when
    /// `srgb` is `true`, or linear-light when `false`).
    pub fn apply_premul_f32(self, pixels: &mut [[f32; 4]], srgb: bool) {
        if self.is_identity() {
            return;
        }
        for px in pixels {
            *px = self.apply_premul(*px, srgb);
        }
    }
}

#[cfg(test)]
#[path = "color_matrix_tests.rs"]
mod tests;