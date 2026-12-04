//! Colour in linear sRGB with straight alpha. Authored in OKLCH, animated in Oklab.

pub use rune_motion::{srgb_decode, srgb_encode};
use rune_motion::{linear_to_oklab, oklab_to_linear};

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
    let (s, co) = h.to_radians().sin_cos();
    Color::from_oklab([l, c * co, c * s, a])
}

/// OKLCH to extended-range linear sRGB without clamping RGB channels to `[0, 1]`, so colours in
/// wider gamuts such as Display P3 keep their full chroma on wide-color surfaces.
pub fn oklch_wide(l: f32, c: f32, h: f32) -> Color {
    oklcha_wide(l, c, h, 1.0)
}

/// OKLCH with alpha to extended-range linear sRGB without clamping RGB channels to `[0, 1]`.
pub fn oklcha_wide(l: f32, c: f32, h: f32, a: f32) -> Color {
    let (s, co) = h.to_radians().sin_cos();
    Color::from_oklab_unclamped([l, c * co, c * s, a])
}

/// Sign-preserving sRGB transfer decode (CSS Color 4 extended sRGB / Display P3).
fn extended_srgb_decode(c: f32) -> f32 {
    if c < 0.0 { -srgb_decode(-c) } else { srgb_decode(c) }
}

/// Sign-preserving sRGB transfer encode (CSS Color 4 extended sRGB / Display P3).
fn extended_srgb_encode(c: f32) -> f32 {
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

/// An `f32`'s bits for hashing a type that compares its floats with `==`: `-0.0` hashes as
/// `0.0`, which it equals, and every NaN alike.
pub(crate) fn hash_bits(x: f32) -> u32 {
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
        // CSS Color 4 linear sRGB -> linear Display P3 (D65; shared blue primary).
        let pr = 0.822_461_96 * self.r + 0.177_538_04 * self.g;
        let pg = 0.033_194_2 * self.r + 0.966_805_8 * self.g;
        let pb = 0.017_082_63 * self.r + 0.072_397_44 * self.g + 0.910_519_9 * self.b;
        [extended_srgb_encode(pr), extended_srgb_encode(pg), extended_srgb_encode(pb), self.a]
    }

    pub fn from_oklab([ll, aa, bb, alpha]: [f32; 4]) -> Color {
        let [r, g, b] = oklab_to_linear([ll, aa, bb]).map(|c| c.clamp(0.0, 1.0));
        Color { r, g, b, a: alpha.clamp(0.0, 1.0) }
    }

    /// OKLab `[L, a, b, alpha]` to extended-range linear sRGB without clamping RGB channels to
    /// `[0, 1]`, preserving wide-gamut colours (such as Display P3) for `App::wide_color(true)`.
    pub fn from_oklab_unclamped([ll, aa, bb, alpha]: [f32; 4]) -> Color {
        let [r, g, b] = oklab_to_linear([ll, aa, bb]);
        Color { r, g, b, a: alpha.clamp(0.0, 1.0) }
    }

    /// Premultiplied linear RGBA.
    pub fn premul(self, opacity: f32) -> [f32; 4] {
        let a = self.a * opacity;
        [self.r * a, self.g * a, self.b * a, a]
    }

    /// Premultiplied sRGB-encoded RGBA, for gamma-space (`srgb_blend`) targets.
    pub fn premul_srgb(self, opacity: f32) -> [f32; 4] {
        let a = self.a * opacity;
        [srgb_encode(self.r) * a, srgb_encode(self.g) * a, srgb_encode(self.b) * a, a]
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

    /// `#rrggbbaa` in sRGB, for trees and traces.
    pub fn hex(self) -> String {
        let enc = |c: f32| (srgb_encode(c) * 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}{:02x}", enc(self.r), enc(self.g), enc(self.b), (self.a * 255.0).round() as u8)
    }
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa` (sRGB) to linear [`Color`].
pub fn hex(s: &str) -> Option<Color> {
    let h = s.strip_prefix('#')?;
    let p = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok().map(|v| v as f32 / 255.0);
    let (r, g, b, a) = match h.len() {
        3 => {
            let q = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| (v * 17) as f32 / 255.0);
            (q(0)?, q(1)?, q(2)?, 1.0)
        }
        6 => (p(0)?, p(2)?, p(4)?, 1.0),
        8 => (p(0)?, p(2)?, p(4)?, p(6)?),
        _ => return None,
    };
    Some(Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a })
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
        out[..4].copy_from_slice(&[l * al, a * al, b * al, al]);
    }
    fn read_lanes(x: &[f32]) -> Self {
        let al = x[3].clamp(0.0, 1.0);
        if al <= 1e-6 {
            return Color::TRANSPARENT;
        }
        Color::from_oklab([x[0] / al, x[1] / al, x[2] / al, al])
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
