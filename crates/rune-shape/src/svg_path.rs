//! SVG 2 path data (`d`) lexer, parser, and arc-to-cubic conversion.
//!
//! Follows the W3C SVG 2 Path Data grammar and Blink/Chromium error handling (stops at the first
//! syntax error or non-finite number while keeping all valid commands parsed before it). Shared
//! between `rune-shape` (`Path::from_svg`) and `rune-text` (monochrome icon rasterization) so
//! there is a single parser across Rune.

use std::f64::consts::{FRAC_PI_2, TAU};

use super::Path;

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SPACE_WORD: u64 = (b' ' as u64) * SWAR_LO;

const WS_LUT_INIT: [bool; 256] = {
    let mut lut = [false; 256];
    lut[b' ' as usize] = true;
    lut[b'\t' as usize] = true;
    lut[b'\n' as usize] = true;
    lut[b'\r' as usize] = true;
    lut[b'\x0c' as usize] = true;
    lut
};

/// SVG 2 whitespace lookup table pinned in `.rodata` (`0x09`, `0x0A`, `0x0C`, `0x0D`, `0x20`; all
/// bytes `>= 0x80` are `false`).
static WS_LUT: [bool; 256] = WS_LUT_INIT;

/// Sets bit 7 of each byte lane iff that lane equals `needle` (strictly carry-free across lanes).
#[inline]
const fn eq_byte_mask(word: u64, needle: u8) -> u64 {
    let x = word ^ ((needle as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane is not SVG 2 whitespace (strictly carry-free).
#[inline]
const fn non_ws_mask(word: u64) -> u64 {
    let ws = eq_byte_mask(word, b' ')
        | eq_byte_mask(word, b'\t')
        | eq_byte_mask(word, b'\n')
        | eq_byte_mask(word, b'\r')
        | eq_byte_mask(word, b'\x0c');
    !ws & SWAR_HI
}

const _: () = {
    assert!(SPACE_WORD == 0x2020_2020_2020_2020);
    let mut b = 0usize;
    let mut count = 0usize;
    while b < 256 {
        let byte = b as u8;
        let expected = byte.is_ascii_whitespace();
        assert!(WS_LUT_INIT[b] == expected);
        let splat = (byte as u64) * SWAR_LO;
        assert!(non_ws_mask(splat) == if expected { 0 } else { SWAR_HI });
        if expected {
            count += 1;
        }
        b += 1;
    }
    assert!(count == 5);
};

/// Returns the count of leading SVG 2 whitespace bytes (`0x09`, `0x0A`, `0x0C`, `0x0D`, `0x20`)
/// in `bytes`.
#[inline]
fn skip_ws_len(bytes: &[u8]) -> usize {
    if bytes.first().is_none_or(|&b| !WS_LUT[b as usize]) {
        return 0;
    }
    if bytes.get(1).is_none_or(|&b| !WS_LUT[b as usize]) {
        return 1;
    }
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let word = u64::from_le_bytes(*chunk);
        if word == SPACE_WORD {
            continue;
        }
        let non_ws = non_ws_mask(word);
        if non_ws != 0 {
            return idx * 8 + (non_ws.trailing_zeros() >> 3) as usize;
        }
    }
    let mut i = chunks.len() * 8;
    for &b in tail {
        if !WS_LUT[b as usize] {
            break;
        }
        i += 1;
    }
    i
}

struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
}

impl Lexer<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        self.i += skip_ws_len(&self.s[self.i..]);
    }

    fn skip_comma_ws(&mut self) {
        self.skip_ws();
        if self.peek() == Some(b',') {
            self.i += 1;
            self.skip_ws();
        }
    }

    fn at_number(&self) -> bool {
        matches!(self.peek(), Some(b'0'..=b'9' | b'.' | b'-' | b'+'))
    }

    /// `sign? (digits ('.' digits?)? | '.' digits) exponent?`, then an optional separator.
    fn number(&mut self) -> Option<f32> {
        let v = self.scan_number()?;
        self.skip_comma_ws();
        v.is_finite().then_some(v)
    }

    /// Scans one SVG number in a single byte pass as Blink's `GenericParseNumber` works it out in
    /// `float`: integer digits summed from the right, each decimal digit times a running power of
    /// `0.1`, so `11.7778` can land an ulp or two from the nearest `f32`. Chromium strokes those
    /// points, and an ulp is enough to tip an edge onto the next quarter pixel.
    fn scan_number(&mut self) -> Option<f32> {
        let bytes = self.s;
        let len = bytes.len();
        let start = self.i;
        let mut i = start;
        let sign = match bytes.get(i).copied() {
            Some(b'-') => {
                i += 1;
                -1.0_f32
            }
            Some(b'+') => {
                i += 1;
                1.0_f32
            }
            _ => 1.0_f32,
        };
        let int_start = i;
        while i < len && bytes[i] == b'0' {
            i += 1;
        }
        let nz_start = i;
        // Every integer in 0..=9_999_999 (< 2^24) is exact in `f32`, so accumulating up to 7
        // non-zero-leading digits in `u32` matches Blink's right-to-left `f32` sum bit-for-bit.
        let mut acc = 0_u32;
        let fast_end = nz_start.saturating_add(7).min(len);
        while i < fast_end {
            let b = bytes[i];
            if !b.is_ascii_digit() {
                break;
            }
            acc = acc * 10 + u32::from(b - b'0');
            i += 1;
        }
        let integer = if i == fast_end && i < len && bytes[i].is_ascii_digit() {
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            parse_long_integer(&bytes[nz_start..i])
        } else {
            acc as f32
        };
        let int_end = i;
        let mut had_nonzero = nz_start < int_end;
        let mut saw_digit = int_start < int_end;
        let mut dec_sum = 0.0_f32;
        if i < len && bytes[i] == b'.' {
            i += 1;
            let frac_start = i;
            let mut frac = 1.0_f32;
            while i < len {
                let b = bytes[i];
                if !b.is_ascii_digit() {
                    break;
                }
                let d = b - b'0';
                frac *= 0.1_f32;
                dec_sum += f32::from(d) * frac;
                had_nonzero |= d != 0;
                i += 1;
            }
            saw_digit |= i > frac_start;
        }
        if !saw_digit {
            return None;
        }
        let number = (integer + dec_sum) * sign;
        if i < len && matches!(bytes[i], b'e' | b'E') {
            let mark = i;
            i += 1;
            let exp_neg = match bytes.get(i).copied() {
                Some(b'-') => {
                    i += 1;
                    true
                }
                Some(b'+') => {
                    i += 1;
                    false
                }
                _ => false,
            };
            let exp_start = i;
            let mut exp: Option<i32> = Some(0);
            while i < len {
                let b = bytes[i];
                if !b.is_ascii_digit() {
                    break;
                }
                let d = i32::from(b - b'0');
                exp = exp.and_then(|v| {
                    let scaled = v.checked_mul(10)?;
                    if exp_neg { scaled.checked_sub(d) } else { scaled.checked_add(d) }
                });
                i += 1;
            }
            if i > exp_start {
                self.i = i;
                if !had_nonzero {
                    return Some(0.0_f32 * sign);
                }
                let Some(exp) = exp else {
                    return Some(if exp_neg { 0.0_f32 * sign } else { f32::INFINITY * sign });
                };
                if !integer.is_finite() || !number.is_normal() || !(-37..=38).contains(&exp) {
                    return Some(parse_exact_f32(&bytes[start..i], sign));
                }
                return Some(if exp == 0 { number } else { number * (10_f64.powi(exp) as f32) });
            }
            i = mark;
        }
        self.i = i;
        if !integer.is_finite() || (!number.is_normal() && had_nonzero) {
            Some(parse_exact_f32(&bytes[start..i], sign))
        } else {
            Some(number)
        }
    }

    /// Arc flags are one character each, so `a1 1 0 011 1` packs both flags and an x.
    fn flag(&mut self) -> Option<bool> {
        let v = match self.peek()? {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        self.i += 1;
        self.skip_comma_ws();
        Some(v)
    }

    fn pair(&mut self) -> Option<[f32; 2]> {
        Some([self.number()?, self.number()?])
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Curve {
    Cubic,
    Quad,
}

#[inline]
fn finite_point(p: [f32; 2]) -> Option<[f32; 2]> {
    (p[0].is_finite() && p[1].is_finite()).then_some(p)
}

#[inline]
fn add(a: [f32; 2], b: [f32; 2]) -> Option<[f32; 2]> {
    finite_point([a[0] + b[0], a[1] + b[1]])
}

#[inline]
fn reflect(about: [f32; 2], of: [f32; 2]) -> Option<[f32; 2]> {
    finite_point([
        (2.0 * f64::from(about[0]) - f64::from(of[0])) as f32,
        (2.0 * f64::from(about[1]) - f64::from(of[1])) as f32,
    ])
}

/// Receiver for parsed SVG 2 path data commands.
///
/// Implemented internally by `Path` (converting arcs to cubics and flattening) and by
/// `rune-text`'s icon pipeline (converting arcs to Skia conics).
#[doc(hidden)]
pub trait SvgPathSink {
    fn is_empty(&self) -> bool;
    fn move_to(&mut self, p: [f32; 2]);
    fn line_to(&mut self, p: [f32; 2]);
    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]);
    fn curve_to(&mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]);
    /// An arc from `from` to `to` (both radii non-zero, the ends apart).
    #[allow(clippy::too_many_arguments)]
    fn arc_to(
        &mut self,
        from: [f32; 2],
        rx: f32,
        ry: f32,
        angle: f32,
        large: bool,
        sweep: bool,
        to: [f32; 2],
    );
    fn close(&mut self);
}

/// Parses SVG 2 path data `d` into `out`, returning `Some(())` if the entire string was valid
/// or `None` after stopping at the first syntax error (preserving commands emitted before it).
#[doc(hidden)]
pub fn parse_svg_path(d: &str, out: &mut impl SvgPathSink) -> Option<()> {
    let mut p = Lexer { s: d.as_bytes(), i: 0 };
    let (mut cur, mut start) = ([0.0f32; 2], [0.0f32; 2]);
    // The previous segment's second control point, for `S` (after C/S) and `T` (after Q/T).
    let mut control: Option<(Curve, [f32; 2])> = None;
    let mut cmd = 0u8;
    p.skip_ws();
    while let Some(c) = p.peek() {
        if c.is_ascii_alphabetic() {
            if out.is_empty() && !matches!(c, b'M' | b'm') {
                return None;
            }
            cmd = c;
            p.i += 1;
            p.skip_ws();
        } else if !p.at_number() || matches!(cmd, 0 | b'Z' | b'z') {
            return None;
        }
        let rel = cmd.is_ascii_lowercase();
        let origin = if rel { cur } else { [0.0, 0.0] };
        let mut next_control = None;
        match cmd.to_ascii_uppercase() {
            b'M' => {
                cur = add(p.pair()?, origin)?;
                start = cur;
                out.move_to(cur);
                // Further coordinate pairs after a moveto are implicit linetos.
                cmd = if rel { b'l' } else { b'L' };
            }
            b'Z' => {
                out.close();
                cur = start;
            }
            b'L' => {
                cur = add(p.pair()?, origin)?;
                out.line_to(cur);
            }
            b'H' => {
                let x = p.number()? + origin[0];
                if !x.is_finite() {
                    return None;
                }
                cur[0] = x;
                out.line_to(cur);
            }
            b'V' => {
                let y = p.number()? + origin[1];
                if !y.is_finite() {
                    return None;
                }
                cur[1] = y;
                out.line_to(cur);
            }
            b'C' => {
                let (c1, c2, to) = (
                    add(p.pair()?, origin)?,
                    add(p.pair()?, origin)?,
                    add(p.pair()?, origin)?,
                );
                out.curve_to(c1, c2, to);
                next_control = Some((Curve::Cubic, c2));
                cur = to;
            }
            b'S' => {
                let c1 = match control {
                    Some((Curve::Cubic, c)) => reflect(cur, c)?,
                    _ => cur,
                };
                let (c2, to) = (add(p.pair()?, origin)?, add(p.pair()?, origin)?);
                out.curve_to(c1, c2, to);
                next_control = Some((Curve::Cubic, c2));
                cur = to;
            }
            b'Q' => {
                let (c, to) = (add(p.pair()?, origin)?, add(p.pair()?, origin)?);
                out.quad_to(c, to);
                next_control = Some((Curve::Quad, c));
                cur = to;
            }
            b'T' => {
                let c = match control {
                    Some((Curve::Quad, c)) => reflect(cur, c)?,
                    _ => cur,
                };
                let to = add(p.pair()?, origin)?;
                out.quad_to(c, to);
                next_control = Some((Curve::Quad, c));
                cur = to;
            }
            b'A' => {
                let (rx, ry, angle) = (p.number()?, p.number()?, p.number()?);
                let (large, sweep) = (p.flag()?, p.flag()?);
                let to = add(p.pair()?, origin)?;
                if rx == 0.0 || ry == 0.0 {
                    out.line_to(to);
                } else if to != cur {
                    out.arc_to(cur, rx, ry, angle, large, sweep, to);
                }
                cur = to;
            }
            _ => return None,
        }
        control = next_control;
        p.skip_comma_ws();
    }
    Some(())
}

/// Sums 8 or more non-zero-leading integer digits from right to left in `f32` to preserve Blink's
/// `GenericParseNumber` rounding and overflow semantics.
#[cold]
#[inline(never)]
fn parse_long_integer(digits: &[u8]) -> f32 {
    digits
        .iter()
        .rev()
        .fold((0.0_f32, 1.0_f32), |(sum, mul), &c| {
            let sum = if c == b'0' { sum } else { sum + mul * f32::from(c - b'0') };
            (sum, mul * 10.0_f32)
        })
        .0
}

#[cold]
#[inline(never)]
fn parse_exact_f32(raw: &[u8], sign: f32) -> f32 {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|text| text.parse::<f32>().ok())
        .unwrap_or(f32::INFINITY * sign)
}

/// Parses SVG 2 path data into a flattened [`Path`].
pub(super) fn parse_into_path(d: &str) -> Path {
    let mut sink = PathSink {
        path: Path::new(),
        subpath_start: [0.0, 0.0],
        after_close: false,
    };
    let _ = parse_svg_path(d, &mut sink);
    sink.path
}

struct PathSink {
    path: Path,
    subpath_start: [f32; 2],
    after_close: bool,
}

impl PathSink {
    /// If a drawing command follows `Z` without a new `M`, SVG 2 starts a new subpath from the
    /// closed subpath's initial point (not its final vertex).
    fn ensure_open(&mut self) {
        if self.after_close {
            self.path.push_move_to(self.subpath_start);
            self.after_close = false;
        }
    }
}

impl SvgPathSink for PathSink {
    fn is_empty(&self) -> bool {
        self.path.subpaths.is_empty()
    }

    fn move_to(&mut self, p: [f32; 2]) {
        self.path.push_move_to(p);
        self.subpath_start = p;
        self.after_close = false;
    }

    fn line_to(&mut self, p: [f32; 2]) {
        self.ensure_open();
        self.path.push_line_to(p);
    }

    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]) {
        self.ensure_open();
        self.path.push_quad_to(c, p);
    }

    fn curve_to(&mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]) {
        self.ensure_open();
        self.path.push_cubic_to(c1, c2, p);
    }

    fn arc_to(
        &mut self,
        from: [f32; 2],
        rx: f32,
        ry: f32,
        angle: f32,
        large: bool,
        sweep: bool,
        to: [f32; 2],
    ) {
        self.ensure_open();
        arc_to_cubics(&mut self.path, from, rx, ry, angle, large, sweep, to);
    }

    fn close(&mut self) {
        self.path.push_close();
        self.after_close = true;
    }
}

/// Converts an SVG 2 elliptical arc (endpoint parameterization) into one or more cubic Bézier
/// segments of at most 90° each, following W3C SVG 2 Appendix B.2.4 / B.2.5, and appends them
/// to `path`.
#[allow(clippy::too_many_arguments)]
fn arc_to_cubics(
    path: &mut Path,
    from: [f32; 2],
    rx: f32,
    ry: f32,
    angle_deg: f32,
    large_arc: bool,
    sweep: bool,
    to: [f32; 2],
) {
    let mut rx = f64::from(rx).abs();
    let mut ry = f64::from(ry).abs();
    if !rx.is_finite() || !ry.is_finite() || rx == 0.0 || ry == 0.0 {
        path.push_line_to(to);
        return;
    }

    let phi = f64::from(angle_deg).to_radians();
    let (sin_phi, cos_phi) = phi.sin_cos();

    // B.2.4 step 1: rotate half-chord into ellipse frame.
    let dx2 = (f64::from(from[0]) - f64::from(to[0])) * 0.5;
    let dy2 = (f64::from(from[1]) - f64::from(to[1])) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    // B.2.5: scale radii up when too small to reach between endpoints.
    let mut rx2 = rx * rx;
    let mut ry2 = ry * ry;
    if rx2 == 0.0 || ry2 == 0.0 {
        path.push_line_to(to);
        return;
    }
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let lambda = x1p2 / rx2 + y1p2 / ry2;
    if !lambda.is_finite() {
        path.push_line_to(to);
        return;
    }
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
        rx2 = rx * rx;
        ry2 = ry * ry;
    }

    // B.2.4 step 2: center in rotated frame.
    let denom = rx2 * y1p2 + ry2 * x1p2;
    let prod = rx2 * ry2;
    if !prod.is_finite() || denom <= 0.0 || !denom.is_finite() {
        path.push_line_to(to);
        return;
    }
    let num = (prod - denom).max(0.0);
    let coef = (num / denom).sqrt() * if large_arc == sweep { -1.0 } else { 1.0 };
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * -(ry * x1p / rx);

    // B.2.4 step 3: center in original frame.
    let mid_x = (f64::from(from[0]) + f64::from(to[0])) * 0.5;
    let mid_y = (f64::from(from[1]) + f64::from(to[1])) * 0.5;
    let cx = cos_phi * cxp - sin_phi * cyp + mid_x;
    let cy = sin_phi * cxp + cos_phi * cyp + mid_y;
    let max = f64::from(f32::MAX) * 0.25;
    if !cx.is_finite() || !cy.is_finite() || rx > max || ry > max || cx.abs() > max || cy.abs() > max {
        path.push_line_to(to);
        return;
    }

    // B.2.4 step 4: start angle and sweep angle on the unit circle.
    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;
    let theta1 = uy.atan2(ux);
    let mut dtheta = (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += TAU;
    }
    if dtheta.abs() < 1e-9 || !dtheta.is_finite() {
        path.push_line_to(to);
        return;
    }

    // Split into <= 90-degree cubic segments.
    let segs = (dtheta.abs() / FRAC_PI_2).ceil().max(1.0) as usize;
    let delta = dtheta / segs as f64;
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();
    let map = |x: f64, y: f64| -> [f32; 2] {
        [
            (cx + cos_phi * rx * x - sin_phi * ry * y) as f32,
            (cy + sin_phi * rx * x + cos_phi * ry * y) as f32,
        ]
    };

    for i in 0..segs {
        let t0 = theta1 + i as f64 * delta;
        let t1 = t0 + delta;
        let (s0, c0) = t0.sin_cos();
        let (s1, c1) = t1.sin_cos();
        let cp1 = map(c0 - alpha * s0, s0 + alpha * c0);
        let cp2 = map(c1 + alpha * s1, s1 - alpha * c1);
        let end = if i + 1 == segs { to } else { map(c1, s1) };
        if cp1[0].is_finite()
            && cp1[1].is_finite()
            && cp2[0].is_finite()
            && cp2[1].is_finite()
            && end[0].is_finite()
            && end[1].is_finite()
        {
            path.push_cubic_to(cp1, cp2, end);
        } else {
            path.push_line_to(to);
            return;
        }
    }
}

#[cfg(test)]
#[path = "svg_path_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "svg_path_fast_tests.rs"]
mod fast_tests;
