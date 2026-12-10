//! [`Hsv`] / [`Hsva`] colour model for the colour picker: sRGB, 8-bit sRGB,
//! `#rgb`/`#rgba`/`#rrggbb`/`#rrggbbaa`, and linear [`Color`] conversions plus the unit/hue
//! clamping and drag packing math.

use rune::Color;
use rune::color::{srgb_decode, srgb_encode};

/// One keyboard or assistive step of the saturation/brightness plane and alpha strip (1%).
pub const COLOR_STEP: f32 = 0.01;

/// Clamps `x` to `0.0..=1.0`, mapping `NaN` to `0.0`.
pub fn clamp_unit(x: f32) -> f32 { if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) } }
/// Clamps `h` to `0.0..=360.0`, mapping `NaN` to `0.0`.
pub fn clamp_hue(h: f32) -> f32 { if h.is_nan() { 0.0 } else { h.clamp(0.0, 360.0) } }
/// Rounds `x` to the keyboard's 1% (`0.01`) grid within `0.0..=1.0`.
pub fn snap_unit(x: f32) -> f32 { clamp_unit((x / COLOR_STEP).round() * COLOR_STEP) }
/// Converts a unit value (`0.0..=1.0`) to a rounded percentage (`0..=100`).
pub fn percent_u8(x: f32) -> u8 { (clamp_unit(x) * 100.0).round() as u8 }
/// Converts a hue (`0.0..=360.0`) to rounded whole degrees (`0..=360`).
pub fn hue_degrees(h: f32) -> u16 { clamp_hue(h).round() as u16 }
/// Rounds and clamps a floating-point 8-bit channel value to `0..=255` (non-finite -> `0`).
pub fn clamp_channel_u8(v: f64) -> u8 { if v.is_finite() { v.round().clamp(0.0, 255.0) as u8 } else { 0 } }

/// Packs a drag's starting `(s, v)` into one `f32` (`Drag::data`): 12 bits each, exact under `2^24`.
pub fn pack_sv(s: f32, v: f32) -> f32 {
    let q = |x: f32| (clamp_unit(x) * 4095.0).round();
    q(s) * 4096.0 + q(v)
}

/// Unpacks `(saturation, value)` previously stored by [`pack_sv`].
pub fn unpack_sv(data: f32) -> (f32, f32) {
    let n = data.max(0.0) as u32;
    ((n / 4096) as f32 / 4095.0, (n % 4096) as f32 / 4095.0)
}

fn parse_hex(code: &str, allow_alpha: bool) -> Option<[u8; 4]> {
    let t = code.trim();
    let h = t.strip_prefix('#').unwrap_or(t);
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok();
    let pair = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    match h.len() {
        3 => Some([digit(0)? * 17, digit(1)? * 17, digit(2)? * 17, 255]),
        4 if allow_alpha => Some([digit(0)? * 17, digit(1)? * 17, digit(2)? * 17, digit(3)? * 17]),
        6 => Some([pair(0)?, pair(2)?, pair(4)?, 255]),
        8 if allow_alpha => Some([pair(0)?, pair(2)?, pair(4)?, pair(6)?]),
        _ => None,
    }
}

/// A colour as hue (degrees, `0.0..=360.0`), saturation and value (`0.0..=1.0`) of its
/// sRGB-encoded channels, with exact `#rrggbb` round-trips.
///
/// ```
/// use rune_headless::Hsv;
///
/// let accent = Hsv::from_hex("#3366ff").unwrap();
/// assert_eq!(accent.hex(), "#3366ff");
/// assert_eq!(Hsv::from_color(accent.to_color()).hex(), "#3366ff");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Hsv {
    /// Hue in degrees: `0.0` red, `120.0` green, `240.0` blue, `360.0` red again.
    pub h: f32,
    /// Saturation, `0.0` (gray) to `1.0` (pure hue).
    pub s: f32,
    /// Value (brightness), `0.0` (black) to `1.0`.
    pub v: f32,
}

impl Hsv {
    /// `h` wraps into `0.0..360.0`; `s` and `v` clamp to `0.0..=1.0`. `NaN` becomes `0.0`.
    pub fn new(h: f32, s: f32, v: f32) -> Hsv {
        let h = if h.is_finite() { h.rem_euclid(360.0) } else { 0.0 };
        Hsv { h, s: clamp_unit(s), v: clamp_unit(v) }
    }

    /// From sRGB-encoded channels in `0.0..=1.0`. Grays get hue `0.0`, black saturation `0.0`.
    pub fn from_srgb(rgb: [f32; 3]) -> Hsv {
        let [r, g, b] = rgb.map(|c| f64::from(clamp_unit(c)));
        let max = r.max(g).max(b);
        let d = max - r.min(g).min(b);
        let s = if max > 0.0 { d / max } else { 0.0 };
        let h = if d <= 0.0 {
            0.0
        } else if max == r {
            60.0 * ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            60.0 * ((b - r) / d + 2.0)
        } else {
            60.0 * ((r - g) / d + 4.0)
        };
        Hsv { h: h as f32, s: s as f32, v: max as f32 }
    }

    /// The sRGB-encoded channels in `0.0..=1.0`.
    pub fn to_srgb(self) -> [f32; 3] {
        let h = if self.h.is_finite() { f64::from(self.h).rem_euclid(360.0) / 60.0 } else { 0.0 };
        let (s, v) = (f64::from(clamp_unit(self.s)), f64::from(clamp_unit(self.v)));
        let c = v * s;
        let x = c * (1.0 - (h.rem_euclid(2.0) - 1.0).abs());
        let m = v - c;
        let (r, g, b) = match h as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        [r + m, g + m, b + m].map(|c| c.clamp(0.0, 1.0) as f32)
    }

    /// From 8-bit sRGB channels.
    pub fn from_srgb8(rgb: [u8; 3]) -> Hsv { Hsv::from_srgb(rgb.map(|c| f32::from(c) / 255.0)) }
    /// Nearest 8-bit sRGB channels (exact for values produced by [`Self::from_srgb8`]).
    pub fn to_srgb8(self) -> [u8; 3] { self.to_srgb().map(|c| (c * 255.0).round() as u8) }

    /// `#rgb` or `#rrggbb` (`#` optional, case-insensitive, outer spaces ignored). Rejects alpha.
    pub fn from_hex(code: &str) -> Option<Hsv> {
        let [r, g, b, _] = parse_hex(code, false)?;
        Some(Hsv::from_srgb8([r, g, b]))
    }

    /// Lowercase `#rrggbb` code.
    pub fn hex(self) -> String {
        let [r, g, b] = self.to_srgb8();
        format!("#{r:02x}{g:02x}{b:02x}")
    }

    /// From a linear [`Color`]; alpha is dropped.
    pub fn from_color(c: Color) -> Hsv { Hsv::from_srgb([c.r, c.g, c.b].map(|x| srgb_encode(clamp_unit(x)))) }
    /// Opaque linear [`Color`].
    pub fn to_color(self) -> Color {
        let [r, g, b] = self.to_srgb().map(srgb_decode);
        Color { r, g, b, a: 1.0 }
    }
    /// Pairs this [`Hsv`] with straight alpha `a` (clamped to `0.0..=1.0`).
    pub fn with_alpha(self, a: f32) -> Hsva { Hsva::from_hsv(self, a) }

    /// `self` with `from`'s hue on grays/black and `from`'s saturation on black.
    pub fn keep_hue(self, from: Hsv) -> Hsv {
        let mut out = self;
        if self.s <= 0.0 || self.v <= 0.0 {
            out.h = from.h;
        }
        if self.v <= 0.0 {
            out.s = from.s;
        }
        out
    }
}

impl From<Hsv> for Color { fn from(c: Hsv) -> Color { c.to_color() } }
impl From<Color> for Hsv { fn from(c: Color) -> Hsv { Hsv::from_color(c) } }

/// [`Hsv`] paired with straight alpha (`0.0` transparent to `1.0` opaque), with exact `#rrggbbaa`
/// round-trips.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hsva {
    /// Hue in degrees (`0.0..=360.0`).
    pub h: f32,
    /// Saturation (`0.0..=1.0`).
    pub s: f32,
    /// Value / brightness (`0.0..=1.0`).
    pub v: f32,
    /// Straight alpha (`0.0..=1.0`).
    pub a: f32,
}

impl Default for Hsva {
    fn default() -> Self { Self { h: 0.0, s: 0.0, v: 0.0, a: 1.0 } }
}

impl Hsva {
    /// `h` wraps into `0.0..360.0`; `s`, `v`, and `a` clamp to `0.0..=1.0`. `NaN` becomes `0.0`.
    pub fn new(h: f32, s: f32, v: f32, a: f32) -> Self {
        let hsv = Hsv::new(h, s, v);
        Self { h: hsv.h, s: hsv.s, v: hsv.v, a: clamp_unit(a) }
    }
    /// Builds an [`Hsva`] from [`Hsv`] and straight alpha `a` (clamped to `0.0..=1.0`).
    pub fn from_hsv(hsv: Hsv, a: f32) -> Self {
        Self { h: clamp_hue(hsv.h), s: clamp_unit(hsv.s), v: clamp_unit(hsv.v), a: clamp_unit(a) }
    }
    /// Returns the opaque [`Hsv`] channels, dropping alpha.
    pub fn hsv(self) -> Hsv { Hsv { h: self.h, s: self.s, v: self.v } }
    /// From sRGB-encoded RGB plus straight alpha (`0.0..=1.0`).
    pub fn from_srgba(rgba: [f32; 4]) -> Self {
        let hsv = Hsv::from_srgb([rgba[0], rgba[1], rgba[2]]);
        Self { h: hsv.h, s: hsv.s, v: hsv.v, a: clamp_unit(rgba[3]) }
    }
    /// To sRGB-encoded RGB plus straight alpha (`0.0..=1.0`).
    pub fn to_srgba(self) -> [f32; 4] {
        let [r, g, b] = self.hsv().to_srgb();
        [r, g, b, clamp_unit(self.a)]
    }
    /// From 8-bit sRGB channels plus 8-bit alpha.
    pub fn from_srgba8(rgba: [u8; 4]) -> Self { Self::from_srgba(rgba.map(|c| f32::from(c) / 255.0)) }
    /// Nearest 8-bit sRGB channels plus 8-bit alpha.
    pub fn to_srgba8(self) -> [u8; 4] { self.to_srgba().map(|c| (c * 255.0).round() as u8) }
    /// Parses `#rgb`, `#rgba`, `#rrggbb`, or `#rrggbbaa` (`#` optional, case-insensitive).
    pub fn from_hex(code: &str) -> Option<Self> { Some(Self::from_srgba8(parse_hex(code, true)?)) }
    /// Lowercase `#rrggbbaa` code.
    pub fn hex(self) -> String {
        let [r, g, b, a] = self.to_srgba8();
        format!("#{r:02x}{g:02x}{b:02x}{a:02x}")
    }
    /// Lowercase `#rrggbb` code, omitting alpha.
    pub fn hex_rgb(self) -> String { self.hsv().hex() }
    /// From a linear [`Color`], preserving straight alpha.
    pub fn from_color(c: Color) -> Self { Self::from_hsv(Hsv::from_color(c), c.a) }
    /// Linear [`Color`] preserving straight alpha.
    pub fn to_color(self) -> Color { Color { a: clamp_unit(self.a), ..self.hsv().to_color() } }
    /// Preserves `from`'s hue on grays/black and saturation on black, keeping `self.a`.
    pub fn keep_hue(self, from: Self) -> Self {
        let hsv = self.hsv().keep_hue(from.hsv());
        Self { h: hsv.h, s: hsv.s, v: hsv.v, a: self.a }
    }
}

impl From<Hsv> for Hsva { fn from(hsv: Hsv) -> Self { Self::from_hsv(hsv, 1.0) } }
impl From<Hsva> for Color { fn from(c: Hsva) -> Self { c.to_color() } }
impl From<Color> for Hsva { fn from(c: Color) -> Self { Self::from_color(c) } }
