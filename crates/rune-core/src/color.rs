//! Colour in linear sRGB with straight alpha. Authored in OKLCH, animated in Oklab.

pub use rune_motion::{srgb_decode, srgb_encode};
use rune_motion::{linear_to_oklab, oklab_to_linear, premul_oklab_lanes, unpremul_oklab_lanes};

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

pub fn oklch(l: f32, c: f32, h: f32) -> Color {
    oklcha(l, c, h, 1.0)
}

pub fn oklcha(l: f32, c: f32, h: f32, a: f32) -> Color {
    if c == 0.0 {
        return Color::from_oklab([l, 0.0, 0.0, a]);
    }
    let (s, co) = h.to_radians().sin_cos();
    Color::from_oklab([l, c * co, c * s, a])
}

/// OKLCH to linear sRGB `[0, 1]` using CSS Color 4 binary-search chroma-reduction gamut mapping
/// (`JND = 0.02`, `ε = 0.0001`) instead of naive channel clamping. In-gamut colours match
/// [`oklch`] bit-for-bit; out-of-gamut colours reduce chroma along constant lightness and hue.
pub fn oklch_mapped(l: f32, c: f32, h: f32) -> Color {
    oklcha_mapped(l, c, h, 1.0)
}

/// OKLCH with alpha to linear sRGB `[0, 1]` using CSS Color 4 binary-search chroma-reduction
/// gamut mapping (`JND = 0.02`, `ε = 0.0001`). Negative chroma clamps to `0.0` per CSS Color 4;
/// `l >= 1.0` maps to white and `l <= 0.0` maps to black with the clamped alpha.
pub fn oklcha_mapped(l: f32, c: f32, h: f32, a: f32) -> Color {
    let alpha = sanitize_alpha(a);
    if l.is_nan() {
        return Color { r: 0.0, g: 0.0, b: 0.0, a: alpha };
    }
    if l >= 1.0 {
        return Color { r: 1.0, g: 1.0, b: 1.0, a: alpha };
    }
    if l <= 0.0 {
        return Color { r: 0.0, g: 0.0, b: 0.0, a: alpha };
    }
    if c.is_nan() || c <= 0.0 || !h.is_finite() {
        let [r, g, b] = oklab_to_linear([l, 0.0, 0.0]).map(|x| x.clamp(0.0, 1.0));
        return Color { r, g, b, a: alpha };
    }
    let (s, co) = h.to_radians().sin_cos();
    let c = c.min(GAMUT_MAP_MAX_CHROMA);
    let [r, g, b] = map_oklab_to_gamut([l, c * co, c * s], TargetGamut::Srgb);
    Color { r, g, b, a: alpha }
}

/// OKLCH to extended-range linear sRGB without clamping RGB channels to `[0, 1]`, so colours in
/// wider gamuts such as Display P3 keep their full chroma on wide-color surfaces.
pub fn oklch_wide(l: f32, c: f32, h: f32) -> Color {
    oklcha_wide(l, c, h, 1.0)
}

/// OKLCH with alpha to extended-range linear sRGB without clamping RGB channels to `[0, 1]`.
pub fn oklcha_wide(l: f32, c: f32, h: f32, a: f32) -> Color {
    if c == 0.0 {
        return Color::from_oklab_unclamped([l, 0.0, 0.0, a]);
    }
    let (s, co) = h.to_radians().sin_cos();
    Color::from_oklab_unclamped([l, c * co, c * s, a])
}

/// Sign-preserving IEC 61966-2-1 extended sRGB transfer decode (CSS Color 4 extended sRGB / Display P3).
///
/// Identical to [`srgb_decode`] for non-negative inputs; mirrors around zero for negative inputs
/// so out-of-sRGB-gamut channels (such as Display P3) round-trip cleanly.
pub fn extended_srgb_decode(c: f32) -> f32 {
    if c < 0.0 { -srgb_decode(-c) } else { srgb_decode(c) }
}

/// Sign-preserving IEC 61966-2-1 extended sRGB transfer encode (CSS Color 4 extended sRGB / Display P3).
///
/// Identical to [`srgb_encode`] for non-negative inputs; mirrors around zero for negative inputs
/// so out-of-sRGB-gamut channels (such as Display P3) encode accurately on `ExtendedSrgb` surfaces.
pub fn extended_srgb_encode(c: f32) -> f32 {
    if c < 0.0 { -srgb_encode(-c) } else { srgb_encode(c) }
}

/// CSS Color 4 linear Display P3 to extended-range linear sRGB (D65 white point; shared blue
/// primary). Out-of-sRGB-gamut P3 colours produce channels outside `[0, 1]`.
#[inline]
pub fn linear_p3_to_srgb([r, g, b]: [f32; 3]) -> [f32; 3] {
    [
        1.224_940_2 * r - 0.224_940_18 * g,
        -0.042_056_955 * r + 1.042_057 * g,
        -0.019_637_555 * r - 0.078_636_05 * g + 1.098_273_6 * b,
    ]
}

/// ITU-R BT.2020 / CSS Color 4 linear Rec. 2020 to extended-range linear sRGB (D65 white point).
/// Out-of-sRGB-gamut BT.2020 colours produce channels outside `[0, 1]`.
#[inline]
pub fn linear_bt2020_to_srgb([r, g, b]: [f32; 3]) -> [f32; 3] {
    [
        1.660_491 * r - 0.587_641_1 * g - 0.072_849_86 * b,
        -0.124_550_48 * r + 1.132_899_9 * g - 0.008_349_422 * b,
        -0.018_150_764 * r - 0.100_578_9 * g + 1.118_729_7 * b,
    ]
}

/// ITU-R BT.709 / extended-range linear sRGB to linear Rec. 2020 (D65 white point), the
/// inverse of [`linear_bt2020_to_srgb`].
#[inline]
pub fn linear_srgb_to_bt2020([r, g, b]: [f32; 3]) -> [f32; 3] {
    [
        0.627_403_9 * r + 0.329_283_03 * g + 0.043_313_067 * b,
        0.069_097_29 * r + 0.919_540_4 * g + 0.011_362_315 * b,
        0.016_391_44 * r + 0.088_013_31 * g + 0.895_595_25 * b,
    ]
}

/// CSS Color 4 extended-range linear sRGB to linear Display P3 (D65 white point; shared blue
/// primary), the inverse of [`linear_p3_to_srgb`].
#[inline]
pub fn linear_srgb_to_p3([r, g, b]: [f32; 3]) -> [f32; 3] {
    [
        0.822_461_96 * r + 0.177_538_04 * g,
        0.033_194_2 * r + 0.966_805_8 * g,
        0.017_082_63 * r + 0.072_397_44 * g + 0.910_519_9 * b,
    ]
}

/// CSS Color 4 §13.2 OKLab Just Noticeable Difference (`ΔE_OK`) threshold for chroma-reduction
/// gamut mapping.
const GAMUT_MAP_JND: f32 = 0.02;

/// CSS Color 4 §13.2 binary-search convergence tolerance (`ε`) for OKLCH chroma reduction.
const GAMUT_MAP_EPSILON: f32 = 0.0001;

/// Upper bound for the OKLCH chroma binary search. Both sRGB (max `C ≈ 0.322`) and Display P3
/// (max `C ≈ 0.369`) lie far below `1.0`, so any `C > 1.0` has `ΔE_OK > 0.63 >> JND` against
/// every in-gamut colour; capping avoids `f32` cube overflow in `oklab_to_linear` and bounds
/// convergence to at most 14 iterations.
const GAMUT_MAP_MAX_CHROMA: f32 = 1.0;

/// Fast-path tolerance for Display P3 gamut checks. Converting a Display P3 boundary primary to
/// extended linear sRGB and back via `f32` 3×3 matrices incurs at most 1 ULP (`~1.2e-7`), so
/// `1e-6` keeps every in-gamut `Color::p3` value bit-identical on [`Color::map_gamut_p3`].
const P3_IN_GAMUT_TOL: f32 = 1e-6;

#[derive(Clone, Copy)]
enum TargetGamut {
    Srgb,
    DisplayP3,
}

impl TargetGamut {
    #[inline]
    fn contains_strict(self, rgb: [f32; 3]) -> bool {
        let ch = match self {
            Self::Srgb => rgb,
            Self::DisplayP3 => linear_srgb_to_p3(rgb),
        };
        in_unit_range(ch)
    }

    #[inline]
    fn clip(self, rgb: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Srgb => rgb.map(|c| c.clamp(0.0, 1.0)),
            Self::DisplayP3 => linear_p3_to_srgb(linear_srgb_to_p3(rgb).map(|c| c.clamp(0.0, 1.0))),
        }
    }
}

#[inline]
fn in_unit_range([r, g, b]: [f32; 3]) -> bool {
    (0.0..=1.0).contains(&r) && (0.0..=1.0).contains(&g) && (0.0..=1.0).contains(&b)
}

#[inline]
fn in_p3_range([r, g, b]: [f32; 3]) -> bool {
    let lo = -P3_IN_GAMUT_TOL;
    let hi = 1.0 + P3_IN_GAMUT_TOL;
    (lo..=hi).contains(&r) && (lo..=hi).contains(&g) && (lo..=hi).contains(&b)
}

#[inline]
fn delta_e_ok(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dl = a[0] - b[0];
    let da = a[1] - b[1];
    let db = a[2] - b[2];
    (dl * dl + da * da + db * db).sqrt()
}

#[inline]
fn sanitize_alpha(alpha: f32) -> f32 {
    if alpha.is_nan() { 0.0 } else { alpha.clamp(0.0, 1.0) }
}

#[inline]
fn sanitize_non_finite_rgb(c: Color) -> Color {
    let clean = |x: f32| if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) };
    Color { r: clean(c.r), g: clean(c.g), b: clean(c.b), a: c.a }
}

/// CSS Color 4 §13.2 binary-search OKLCH chroma-reduction gamut mapping from OKLab `[L, a, b]`
/// into `target` (returned as linear sRGB; extended-range for [`TargetGamut::DisplayP3`]).
fn map_oklab_to_gamut(lab: [f32; 3], target: TargetGamut) -> [f32; 3] {
    map_oklab_to_gamut_from(lab, None, target)
}

/// [`map_oklab_to_gamut`] for a colour whose linear sRGB is already known: the in-JND clip uses
/// `source` itself rather than its OKLab round trip, so channels on a gamut edge clip to exactly
/// `0.0` or `1.0` instead of keeping `f32` round-trip residue.
fn map_oklab_to_gamut_from(
    [l, a, b]: [f32; 3],
    source: Option<[f32; 3]>,
    target: TargetGamut,
) -> [f32; 3] {
    if l.is_nan() {
        return [0.0, 0.0, 0.0];
    }
    if l >= 1.0 {
        return [1.0, 1.0, 1.0];
    }
    if l <= 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let achromatic = || oklab_to_linear([l, 0.0, 0.0]).map(|x| x.clamp(0.0, 1.0));
    if !a.is_finite() || !b.is_finite() {
        return achromatic();
    }
    let scale = a.abs().max(b.abs());
    if scale == 0.0 {
        return achromatic();
    }
    let (na, nb) = (a / scale, b / scale);
    let norm = (na * na + nb * nb).sqrt();
    let (ua, ub) = (na / norm, nb / norm);
    let chroma = scale * norm;

    if chroma <= GAMUT_MAP_MAX_CHROMA {
        let rgb = source.unwrap_or_else(|| oklab_to_linear([l, a, b]));
        if target.contains_strict(rgb) {
            return rgb;
        }
        let clipped = target.clip(rgb);
        if delta_e_ok(linear_to_oklab(clipped[0], clipped[1], clipped[2]), [l, a, b]) < GAMUT_MAP_JND {
            return clipped;
        }
    }

    let mut low = 0.0_f32;
    let mut high = chroma.min(GAMUT_MAP_MAX_CHROMA);
    let mut low_in_gamut = true;
    let mut best = achromatic();

    while high - low > GAMUT_MAP_EPSILON {
        let mid = (low + high) * 0.5;
        if mid == low || mid == high {
            break;
        }
        let current = [l, mid * ua, mid * ub];
        let rgb = oklab_to_linear(current);
        if low_in_gamut && target.contains_strict(rgb) {
            low = mid;
            best = rgb;
            continue;
        }
        let clipped = target.clip(rgb);
        let e = delta_e_ok(linear_to_oklab(clipped[0], clipped[1], clipped[2]), current);
        if e < GAMUT_MAP_JND {
            best = clipped;
            if GAMUT_MAP_JND - e < GAMUT_MAP_EPSILON {
                return clipped;
            }
            low_in_gamut = false;
            low = mid;
        } else {
            high = mid;
        }
    }
    best
}

/// An `f32`'s bits for hashing a type that compares its floats with `==`: `-0.0` hashes as
/// `0.0`, which it equals, and every NaN alike.
#[doc(hidden)]
pub fn hash_bits(x: f32) -> u32 {
    if x == 0.0 { 0 } else if x.is_nan() { f32::NAN.to_bits() } else { x.to_bits() }
}

/// Hashes as `==` compares (see `hash_bits`), so a colour can be a `memo` version.
impl std::hash::Hash for Color {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        [self.r, self.g, self.b, self.a].map(hash_bits).hash(state);
    }
}

impl Color {
    pub const TRANSPARENT: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
    pub const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
    pub const BLACK: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

    /// Packed 24-bit sRGB `0xRRGGBB` with opaque alpha (`1.0`), decoded to linear sRGB.
    ///
    /// The top 8 bits of `rgb` are ignored.
    #[inline]
    pub fn srgb(rgb: u32) -> Color {
        let [_, r, g, b] = rgb.to_be_bytes();
        Self::srgb_u8(r, g, b)
    }

    /// Packed 32-bit sRGB `0xRRGGBBAA` with straight alpha, decoded to linear sRGB.
    #[inline]
    pub fn srgba(rgba: u32) -> Color {
        let [r, g, b, a] = rgba.to_be_bytes();
        Self::srgba_u8(r, g, b, a)
    }

    /// 8-bit sRGB channels `(r, g, b)` with opaque alpha (`1.0`), decoded to linear sRGB.
    #[inline]
    pub fn srgb_u8(r: u8, g: u8, b: u8) -> Color {
        Self::srgba_u8(r, g, b, u8::MAX)
    }

    /// 8-bit sRGB channels `(r, g, b)` and straight 8-bit alpha `a`, decoded to linear sRGB.
    #[inline]
    pub fn srgba_u8(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color {
            r: srgb_decode(f32::from(r) / 255.0),
            g: srgb_decode(f32::from(g) / 255.0),
            b: srgb_decode(f32::from(b) / 255.0),
            a: f32::from(a) / 255.0,
        }
    }

    pub fn alpha(self, a: f32) -> Color {
        Color { a, ..self }
    }

    /// `t` of the way from `self` to `other`, straight in linear light.
    pub fn mix(self, other: Color, t: f32) -> Color {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Color { r: m(self.r, other.r), g: m(self.g, other.g), b: m(self.b, other.b), a: m(self.a, other.a) }
    }

    /// `t` of the way from `self` to `other`, interpolating premultiplied alpha: a fade to
    /// [`Color::TRANSPARENT`] never darkens, as CSS's premultiplied colour transitions and Rune's
    /// gradient shaders do. A fully transparent mix is [`Color::TRANSPARENT`].
    pub fn mix_premul(self, other: Color, t: f32) -> Color {
        if t <= 0.0 {
            return self;
        }
        if t >= 1.0 {
            return other;
        }
        let a = self.a + (other.a - self.a) * t;
        if a <= 1e-6 {
            return Color::TRANSPARENT;
        }
        let mix = |x: f32, y: f32| (x * self.a + (y * other.a - x * self.a) * t) / a;
        Color { r: mix(self.r, other.r), g: mix(self.g, other.g), b: mix(self.b, other.b), a }
    }

    pub fn to_oklab(self) -> [f32; 4] {
        let [l, a, b] = linear_to_oklab(self.r, self.g, self.b);
        [l, a, b, self.a]
    }

    /// Display P3 (sRGB transfer curve, D65 white point) to extended-range linear sRGB.
    ///
    /// Colours outside the sRGB gamut produce linear sRGB channels outside `[0, 1]` (for example
    /// Display P3 red `(1, 0, 0)` has `r > 1` and `g, b < 0`), which render in full P3 gamut on
    /// an opt-in wide-color window (`App::wide_color(true)`).
    pub fn p3(r: f32, g: f32, b: f32) -> Color {
        Self::p3a(r, g, b, 1.0)
    }

    /// Display P3 (sRGB transfer curve, D65 white point) with straight alpha to extended-range
    /// linear sRGB.
    pub fn p3a(r: f32, g: f32, b: f32, a: f32) -> Color {
        let [sr, sg, sb] = linear_p3_to_srgb([
            extended_srgb_decode(r),
            extended_srgb_decode(g),
            extended_srgb_decode(b),
        ]);
        Color { r: sr, g: sg, b: sb, a: a.clamp(0.0, 1.0) }
    }

    /// Converts this linear sRGB colour into Display P3 components `[r, g, b, a]` using the sRGB
    /// transfer curve (the inverse of [`Self::p3a`]).
    pub fn to_p3(self) -> [f32; 4] {
        let [pr, pg, pb] = linear_srgb_to_p3([self.r, self.g, self.b]);
        [extended_srgb_encode(pr), extended_srgb_encode(pg), extended_srgb_encode(pb), self.a]
    }

    /// OKLab `[L, a, b, alpha]` to linear sRGB `[0, 1]` by clamping out-of-gamut channels. For
    /// perceptual CSS Color 4 chroma-reduction gamut mapping, use [`Self::from_oklab_mapped`].
    pub fn from_oklab([ll, aa, bb, alpha]: [f32; 4]) -> Color {
        let [r, g, b] = oklab_to_linear([ll, aa, bb]).map(|c| c.clamp(0.0, 1.0));
        Color { r, g, b, a: alpha.clamp(0.0, 1.0) }
    }

    /// OKLab `[L, a, b, alpha]` to linear sRGB `[0, 1]` using CSS Color 4 OKLCH binary-search
    /// chroma-reduction gamut mapping (`JND = 0.02`, `ε = 0.0001`). In-gamut colours match
    /// [`Self::from_oklab`] bit-for-bit; `L >= 1.0` maps to white and `L <= 0.0` maps to black.
    pub fn from_oklab_mapped([ll, aa, bb, alpha]: [f32; 4]) -> Color {
        let [r, g, b] = map_oklab_to_gamut([ll, aa, bb], TargetGamut::Srgb);
        Color { r, g, b, a: sanitize_alpha(alpha) }
    }

    /// OKLab `[L, a, b, alpha]` to extended-range linear sRGB without clamping RGB channels to
    /// `[0, 1]`, preserving wide-gamut colours (such as Display P3) for `App::wide_color(true)`.
    pub fn from_oklab_unclamped([ll, aa, bb, alpha]: [f32; 4]) -> Color {
        let [r, g, b] = oklab_to_linear([ll, aa, bb]);
        Color { r, g, b, a: alpha.clamp(0.0, 1.0) }
    }

    /// Projects this colour into the sRGB gamut (`[0, 1]` linear channels) using CSS Color 4
    /// OKLCH binary-search chroma reduction (`JND = 0.02`, `ε = 0.0001`), preserving perceptual
    /// lightness and hue more faithfully than naive channel clamping.
    ///
    /// Returns `self` unchanged (zero drift) when all RGB channels are already in `[0, 1]`.
    /// Preserves `self.a`; non-finite RGB channels are sanitised to finite `[0, 1]` values
    /// (`NaN` and `-∞` to `0.0`, `+∞` to `1.0`).
    pub fn map_gamut_srgb(self) -> Color {
        if in_unit_range([self.r, self.g, self.b]) {
            return self;
        }
        if !self.r.is_finite() || !self.g.is_finite() || !self.b.is_finite() {
            return sanitize_non_finite_rgb(self);
        }
        let lab = linear_to_oklab(self.r, self.g, self.b);
        if lab[0].is_nan() {
            return sanitize_non_finite_rgb(self);
        }
        let source = Some([self.r, self.g, self.b]);
        let [r, g, b] = map_oklab_to_gamut_from(lab, source, TargetGamut::Srgb);
        Color { r, g, b, a: self.a }
    }

    /// Projects this colour into the Display P3 gamut using CSS Color 4 OKLCH binary-search
    /// chroma reduction (`JND = 0.02`, `ε = 0.0001`), returning extended-range linear sRGB whose
    /// linear Display P3 channels lie within `[0, 1]`.
    ///
    /// Returns `self` unchanged (zero drift) when already inside Display P3 (including all in-gamut
    /// sRGB colours and [`Color::p3`] values with channels in `[0, 1]`). Preserves `self.a`;
    /// non-finite RGB channels are sanitised to finite `[0, 1]` sRGB values.
    pub fn map_gamut_p3(self) -> Color {
        if in_p3_range(linear_srgb_to_p3([self.r, self.g, self.b])) {
            return self;
        }
        if !self.r.is_finite() || !self.g.is_finite() || !self.b.is_finite() {
            return sanitize_non_finite_rgb(self);
        }
        let lab = linear_to_oklab(self.r, self.g, self.b);
        if lab[0].is_nan() {
            return sanitize_non_finite_rgb(self);
        }
        let source = Some([self.r, self.g, self.b]);
        let [r, g, b] = map_oklab_to_gamut_from(lab, source, TargetGamut::DisplayP3);
        Color { r, g, b, a: self.a }
    }

    /// Premultiplied linear RGBA.
    pub fn premul(self, opacity: f32) -> [f32; 4] {
        let a = self.a * opacity;
        [self.r * a, self.g * a, self.b * a, a]
    }

    /// Premultiplied sRGB-encoded RGBA, for gamma-space (`srgb_blend`) targets.
    ///
    /// Uses [`extended_srgb_encode`] so negative out-of-sRGB-gamut channels (such as [`Self::p3`]
    /// on extended-sRGB `Rgba16Float` surfaces) mirror symmetrically around zero while staying
    /// bit-for-bit identical to `srgb_encode` for all non-negative channels.
    pub fn premul_srgb(self, opacity: f32) -> [f32; 4] {
        let a = self.a * opacity;
        [
            extended_srgb_encode(self.r) * a,
            extended_srgb_encode(self.g) * a,
            extended_srgb_encode(self.b) * a,
            a,
        ]
    }

    /// Scale sRGB channels by `factor` (clamped to `[0.0, 1.0]`), preserving alpha, matching CSS
    /// `filter: brightness(factor)`. `1.0` (or non-finite) returns `self` unchanged; `<= 0.0`
    /// produces black with the original alpha.
    pub fn brightness(self, factor: f32) -> Color {
        if !factor.is_finite() || factor == 1.0 {
            return self;
        }
        if factor <= 0.0 {
            return Color { r: 0.0, g: 0.0, b: 0.0, a: self.a };
        }
        let scale = |lin: f32| srgb_decode((srgb_encode(lin) * factor).clamp(0.0, 1.0));
        Color { r: scale(self.r), g: scale(self.g), b: scale(self.b), a: self.a }
    }

    pub fn luminance(self) -> f32 {
        0.2126 * self.r + 0.7152 * self.g + 0.0722 * self.b
    }

    /// WCAG 2 contrast ratio with `other` in `1.0..=21.0`, symmetric in argument order.
    ///
    /// Each linear RGB channel is clamped to `0.0..=1.0` (`NaN` as `0.0`) before taking
    /// [`Self::luminance`], matching WCAG 2's sRGB definition and keeping extended-range or
    /// out-of-gamut colours within `1.0..=21.0`. Alpha is ignored; composite a translucent colour
    /// over its background first.
    #[inline]
    pub fn contrast(self, other: Color) -> f32 {
        let a = sanitize_non_finite_rgb(self).luminance();
        let b = sanitize_non_finite_rgb(other).luminance();
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `#rrggbbaa` in sRGB, for trees and traces.
    pub fn hex(self) -> String {
        const HEX: [u8; 16] = *b"0123456789abcdef";
        let enc = |c: f32| (srgb_encode(c) * 255.0).round() as u8;
        let bytes = [
            enc(self.r),
            enc(self.g),
            enc(self.b),
            (self.a * 255.0).round() as u8,
        ];
        let mut out = String::with_capacity(9);
        out.push('#');
        for b in bytes {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa` (sRGB) to linear [`Color`].
pub fn hex(s: &str) -> Option<Color> {
    let h = s.strip_prefix('#')?;
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        3 => {
            let q = |i: usize| u8::from_str_radix(h.get(i..i + 1)?, 16).ok().map(|v| v * 17);
            Some(Color::srgb_u8(q(0)?, q(1)?, q(2)?))
        }
        6 => Some(Color::srgb_u8(p(0)?, p(2)?, p(4)?)),
        8 => Some(Color::srgba_u8(p(0)?, p(2)?, p(4)?, p(6)?)),
        _ => None,
    }
}

/// Source-over of premultiplied `top` onto premultiplied `bottom`.
pub fn over(top: [f32; 4], bottom: [f32; 4]) -> [f32; 4] {
    let k = 1.0 - top[3];
    [top[0] + bottom[0] * k, top[1] + bottom[1] * k, top[2] + bottom[2] * k, top[3] + bottom[3] * k]
}

impl rune_motion::Animatable for Color {
    const LANES: usize = 4;
    fn write_lanes(&self, out: &mut [f32]) {
        let [l, a, b, al] = self.to_oklab();
        out[..4].copy_from_slice(&premul_oklab_lanes([l, a, b], al));
    }
    fn read_lanes(x: &[f32]) -> Self {
        match unpremul_oklab_lanes([x[0], x[1], x[2], x[3]]) {
            Some(([l, a, b], al)) => Color::from_oklab([l, a, b, al]),
            None => Color::TRANSPARENT,
        }
    }
}

#[cfg(test)]
#[path = "color_tests.rs"]
mod tests;

#[cfg(test)]
mod mix_premul_tests {
    use super::*;

    #[test]
    fn a_fade_to_transparent_keeps_its_colour_instead_of_darkening() {
        let white = Color::WHITE;
        let half = white.mix_premul(Color::TRANSPARENT, 0.5);
        assert_eq!(half, Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 });
        assert_eq!(white.mix_premul(Color::TRANSPARENT, 1.0), Color::TRANSPARENT);
        assert_eq!(white.mix_premul(Color::BLACK, 0.0), white);
        assert_eq!(white.mix_premul(Color::BLACK, 1.0), Color::BLACK);
    }

    #[test]
    fn mixing_between_alphas_weights_the_colour_by_its_alpha() {
        let red = Color { r: 1.0, g: 0.0, b: 0.0, a: 0.5 };
        let blue = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
        let half = red.mix_premul(blue, 0.5);
        let a = 0.75;
        assert!((half.a - a).abs() < 1e-6);
        assert!((half.r - 0.5 * 0.5 / a).abs() < 1e-6 && (half.b - 1.0 * 0.5 / a).abs() < 1e-6);
        assert_eq!(red.mix_premul(blue, 0.0), Color { a: 0.5, ..red }, "no transparency to collapse");
    }
}

#[cfg(test)]
mod srgb_tests {
    use super::*;

    #[test]
    fn srgb_constructors_match_hex_and_linear_endpoints() {
        assert_eq!(Color::srgb(0x000000), Color::BLACK);
        assert_eq!(Color::srgb_u8(0, 0, 0), Color::BLACK);
        assert_eq!(Color::srgb(0xFFFFFF), Color::WHITE);
        assert_eq!(Color::srgb_u8(255, 255, 255), Color::WHITE);
        assert_eq!(Color::srgba(0x00000000), Color::TRANSPARENT);
        assert_eq!(Color::srgba_u8(0, 0, 0, 0), Color::TRANSPARENT);
        assert_eq!(Color::srgba(0xFFFFFFFF), Color::WHITE);
        assert_eq!(Color::srgba_u8(255, 255, 255, 255), Color::WHITE);

        // Mid-gray 0x808080 decodes through the sRGB transfer function (~0.21586 linear, not 0.5).
        let mid = Color::srgb(0x808080);
        let expected_mid = srgb_decode(128.0 / 255.0);
        assert_eq!(mid, Color::srgb_u8(0x80, 0x80, 0x80));
        assert_eq!(crate::hex("#808080"), Some(mid));
        assert_eq!(mid, Color { r: expected_mid, g: expected_mid, b: expected_mid, a: 1.0 });
        assert!((mid.r - 0.215_860_5).abs() < 1e-6);

        // Upper byte of packed 24-bit RGB is ignored.
        assert_eq!(Color::srgb(0xFF123456), Color::srgb(0x123456));
        assert_eq!(Color::srgb(0xAAFFFFFF), Color::WHITE);

        let samples = [
            ("#000000", 0x000000, (0x00, 0x00, 0x00)),
            ("#ffffff", 0xFFFFFF, (0xFF, 0xFF, 0xFF)),
            ("#808080", 0x808080, (0x80, 0x80, 0x80)),
            ("#0a0b0c", 0x0A0B0C, (0x0A, 0x0B, 0x0C)),
            ("#ff0000", 0xFF0000, (0xFF, 0x00, 0x00)),
            ("#00ff00", 0x00FF00, (0x00, 0xFF, 0x00)),
            ("#0000ff", 0x0000FF, (0x00, 0x00, 0xFF)),
            ("#ff8800", 0xFF8800, (0xFF, 0x88, 0x00)),
            ("#3b63fb", 0x3B63FB, (0x3B, 0x63, 0xFB)),
            ("#123456", 0x123456, (0x12, 0x34, 0x56)),
        ];
        for (h, packed, (r, g, b)) in samples {
            let from_packed = Color::srgb(packed);
            let from_u8 = Color::srgb_u8(r, g, b);
            assert_eq!(from_packed, from_u8, "srgb vs srgb_u8 for {h}");
            assert_eq!(crate::hex(h), Some(from_packed), "hex vs srgb for {h}");
            assert_eq!(from_packed.a, 1.0, "opaque alpha for {h}");
        }
    }

    #[test]
    fn srgba_constructors_match_hex_and_keep_linear_alpha() {
        let samples = [
            ("#00000000", 0x00000000, (0x00, 0x00, 0x00, 0x00)),
            ("#ffffff00", 0xFFFFFF00, (0xFF, 0xFF, 0xFF, 0x00)),
            ("#80808080", 0x80808080, (0x80, 0x80, 0x80, 0x80)),
            ("#ff880080", 0xFF880080, (0xFF, 0x88, 0x00, 0x80)),
            ("#123456cc", 0x123456CC, (0x12, 0x34, 0x56, 0xCC)),
            ("#3b63fbff", 0x3B63FBFF, (0x3B, 0x63, 0xFB, 0xFF)),
        ];
        for (h, packed, (r, g, b, a)) in samples {
            let from_packed = Color::srgba(packed);
            let from_u8 = Color::srgba_u8(r, g, b, a);
            let expected_a = f32::from(a) / 255.0;
            assert_eq!(from_packed, from_u8, "srgba vs srgba_u8 for {h}");
            assert_eq!(crate::hex(h), Some(from_packed), "hex vs srgba for {h}");
            assert_eq!(from_packed, Color::srgb_u8(r, g, b).alpha(expected_a), "alpha for {h}");
            assert_eq!(from_packed.hex(), h, "hex round-trip for {h}");
        }

        // Exhaustive 8-bit greyscale round-trip across linear and gamma segments.
        for v in 0..=255u8 {
            let packed = (u32::from(v) << 16) | (u32::from(v) << 8) | u32::from(v);
            let c = Color::srgb(packed);
            assert_eq!(c, Color::srgb_u8(v, v, v));
            assert_eq!(hex(&format!("#{v:02x}{v:02x}{v:02x}")), Some(c));
            assert_eq!(c.hex(), format!("#{v:02x}{v:02x}{v:02x}ff"));
        }
    }
}
