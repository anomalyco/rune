//! CSS Color 4 `color(display-p3 ...)` to sRGB preprocessor for SVG text.
//!
//! `usvg` / `svgtypes 0.16` do not parse CSS Color 4 `color(display-p3 r g b [/ a])` values and
//! silently fall back to black on `fill` and `stop-color` (and drop `stroke`). This module
//! rewrites valid `color(display-p3 ...)` functions into `rgb(r,g,b)` / `rgba(r,g,b,a)` sRGB
//! values before XML parsing, with a zero-allocation fast path when `display-p3` is absent.

use std::borrow::Cow;
use std::fmt::Write;

const NEEDLE: &[u8] = b"display-p3";
const PREFIX: &[u8] = b"color(";

/// Rewrites every valid CSS Color 4 `color(display-p3 r g b)` / `color(display-p3 r g b / a)`
/// call in `text` to its equivalent sRGB `rgb(r,g,b)` or `rgba(r,g,b,a)` notation.
///
/// Returns `Cow::Borrowed(text)` without allocating when `text` contains no `display-p3`
/// occurrence or no valid `color(display-p3 ...)` expression.
pub(super) fn rewrite_display_p3(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    if !contains_ascii_icase(bytes, NEEDLE) {
        return Cow::Borrowed(text);
    }

    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut i = 0usize;

    while i + PREFIX.len() <= bytes.len() {
        let Some(rel) = find_ascii_icase(&bytes[i..], PREFIX) else {
            break;
        };
        let start = i + rel;
        if start > 0 && is_ident_byte(bytes[start - 1]) {
            i = start + PREFIX.len();
            continue;
        }
        if let Some((end, r, g, b, alpha)) = parse_display_p3_call(text, start + PREFIX.len()) {
            let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
            buf.push_str(&text[copied..start]);
            let (sr, sg, sb) = display_p3_to_srgb(r, g, b);
            write_srgb_css(buf, sr, sg, sb, alpha);
            copied = end;
            i = end;
        } else {
            i = start + PREFIX.len();
        }
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&text[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(text),
    }
}

/// Converts gamma-encoded Display-P3 channels to 8-bit sRGB using the W3C CSS Color 4 transfer
/// functions and linear Display-P3 to linear sRGB matrix, clamping out-of-gamut values to `[0, 1]`.
pub(super) fn display_p3_to_srgb(r: f64, g: f64, b: f64) -> (u8, u8, u8) {
    let pr = srgb_to_linear(r);
    let pg = srgb_to_linear(g);
    let pb = srgb_to_linear(b);

    // Exact W3C CSS Color 4 linear Display-P3 -> linear sRGB matrix, written in difference
    // form so the D65 gray axis (r == g == b) maps identically with zero rounding drift:
    //   [  1.2249401762805596, -0.2249401762805596,  0.0                ]
    //   [ -0.0420569547096881,  1.0420569547096881,  0.0                ]
    //   [ -0.0196375545903344, -0.0786360455506318,  1.0982736001409662 ]
    let sr = pr + 0.2249401762805596 * (pr - pg);
    let sg = pg + 0.0420569547096881 * (pg - pr);
    let sb = pb + 0.0196375545903344 * (pb - pr) + 0.0786360455506318 * (pb - pg);

    (encode_srgb_u8(sr), encode_srgb_u8(sg), encode_srgb_u8(sb))
}

fn srgb_to_linear(c: f64) -> f64 {
    let sign = if c < 0.0 { -1.0 } else { 1.0 };
    let abs = c.abs();
    let lin = if abs <= 0.04045 { abs / 12.92 } else { ((abs + 0.055) / 1.055).powf(2.4) };
    sign * lin
}

fn encode_srgb_u8(lin: f64) -> u8 {
    let c = lin.clamp(0.0, 1.0);
    let gamma = if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    (gamma.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn write_srgb_css(out: &mut String, r: u8, g: u8, b: u8, alpha: Option<f64>) {
    let a = alpha.map(|v| v.clamp(0.0, 1.0));
    match a {
        Some(a) if ((a * 255.0).round() as u8) < 255 => {
            write!(out, "rgba({r},{g},{b},{a:.4}").ok();
            while out.ends_with('0') {
                out.pop();
            }
            if out.ends_with('.') {
                out.pop();
            }
            out.push(')');
        }
        _ => {
            write!(out, "rgb({r},{g},{b})").ok();
        }
    }
}

/// Parses the body of `color( ... )` starting right after `(`.
/// Returns `(end_offset_after_rparen, r, g, b, optional_alpha)` when the colorspace is
/// `display-p3` and all components are valid CSS Color 4 numbers, percentages, or `none`.
fn parse_display_p3_call(text: &str, mut pos: usize) -> Option<(usize, f64, f64, f64, Option<f64>)> {
    let bytes = text.as_bytes();
    pos = skip_ws(bytes, pos);
    if !bytes.get(pos..pos + NEEDLE.len())?.eq_ignore_ascii_case(NEEDLE) {
        return None;
    }
    pos += NEEDLE.len();
    let after_space = skip_ws(bytes, pos);
    if after_space == pos {
        return None;
    }
    pos = after_space;

    let (r, next) = parse_component(text, pos)?;
    pos = skip_ws(bytes, next);
    if pos == next {
        return None;
    }
    let (g, next) = parse_component(text, pos)?;
    pos = skip_ws(bytes, next);
    if pos == next {
        return None;
    }
    let (b, next) = parse_component(text, pos)?;
    pos = skip_ws(bytes, next);

    let alpha = if bytes.get(pos) == Some(&b'/') {
        pos = skip_ws(bytes, pos + 1);
        let (a, next) = parse_component(text, pos)?;
        pos = skip_ws(bytes, next);
        Some(a.clamp(0.0, 1.0))
    } else {
        None
    };

    if bytes.get(pos) != Some(&b')') {
        return None;
    }
    Some((pos + 1, r, g, b, alpha))
}

fn parse_component(text: &str, pos: usize) -> Option<(f64, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(pos..pos + 4).is_some_and(|w| w.eq_ignore_ascii_case(b"none")) {
        let end = pos + 4;
        if is_component_terminator(bytes.get(end).copied()) {
            return Some((0.0, end));
        }
        return None;
    }

    let (mut val, mut end) = parse_css_number(text, pos)?;
    if bytes.get(end) == Some(&b'%') {
        val /= 100.0;
        end += 1;
    }
    if !is_component_terminator(bytes.get(end).copied()) {
        return None;
    }
    Some((val, end))
}

fn parse_css_number(text: &str, start: usize) -> Option<(f64, usize)> {
    let bytes = text.as_bytes();
    let mut i = start;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let has_int = i > int_start;
    let mut has_frac = false;
    if i < bytes.len() && bytes[i] == b'.' {
        let frac_start = i + 1;
        let mut j = frac_start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > frac_start {
            has_frac = true;
            i = j;
        }
    }
    if !has_int && !has_frac {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    let val: f64 = text[start..i].parse().ok()?;
    if !val.is_finite() {
        return None;
    }
    Some((val, i))
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

const IDENT_BYTE_LUT: [bool; 256] = {
    let mut lut = [false; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        lut[i] = b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        i += 1;
    }
    lut
};

#[inline]
const fn is_ident_byte(b: u8) -> bool {
    IDENT_BYTE_LUT[b as usize]
}

fn is_component_terminator(b: Option<u8>) -> bool {
    matches!(b, Some(c) if c.is_ascii_whitespace() || c == b'/' || c == b')')
}

fn contains_ascii_icase(haystack: &[u8], needle: &[u8]) -> bool {
    find_ascii_icase(haystack, needle).is_some()
}

fn find_ascii_icase(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    let first_lo = first.to_ascii_lowercase();
    haystack
        .windows(needle.len())
        .position(|w| w[0].to_ascii_lowercase() == first_lo && w[1..].eq_ignore_ascii_case(rest))
}
