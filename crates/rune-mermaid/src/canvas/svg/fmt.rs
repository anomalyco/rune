//! Fast, allocation-free numeric formatting, cached sRGB hex encoding, and SWAR XML escaping for
//! standalone SVG export.

use crate::compat::Color;

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Below `2^17 = 131_072`, an `f32` half-ULP is at most `2^-8 = 0.00390625 < 0.005`, so formatting
/// `(v * 100.0).round() as i32` directly matches `push_trimmed_fixed(f64::from(scaled / 100.0), 2)`
/// without dividing back to `f32` or running 128-bit integer math.
const FAST_HUNDREDTHS_LIMIT: f32 = 13_107_200.0;
/// Below `1_000`, an `f32` half-ULP is far below `0.0005`, keeping direct thousandths formatting
/// exact with `push_trimmed_fixed(f64::from(scaled / 1000.0), 3)`.
const FAST_THOUSANDTHS_LIMIT: f32 = 1_000_000.0;

const DEC_DIGITS: &[u8; 200] = b"\
0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Small stack-resident cache of encoded `#rrggbb` bytes so repeated theme colors skip
/// `srgb_encode` (`powf`) across every node, edge, and label.
#[derive(Default)]
pub(super) struct ColorCache {
    slots: [Option<([u32; 3], [u8; 6])>; 4],
    next: usize,
}

impl ColorCache {
    #[inline]
    pub(super) fn hex(&mut self, c: Color) -> [u8; 6] {
        let key = [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()];
        for slot in &self.slots {
            if let Some((k, hex)) = *slot
                && k == key
            {
                return hex;
            }
        }
        let hex = encode_rgb_hex(c);
        self.slots[self.next] = Some((key, hex));
        self.next = (self.next + 1) & 3;
        hex
    }
}

#[cold]
#[inline(never)]
pub(super) fn encode_rgb_hex(c: Color) -> [u8; 6] {
    let ch = |v: f32| -> u8 {
        let s = crate::compat::color::srgb_encode(v.clamp(0.0, 1.0));
        (s * 255.0).round().clamp(0.0, 255.0) as u8
    };
    let (r, g, b) = (ch(c.r), ch(c.g), ch(c.b));
    [
        HEX_DIGITS[usize::from(r >> 4)],
        HEX_DIGITS[usize::from(r & 0x0f)],
        HEX_DIGITS[usize::from(g >> 4)],
        HEX_DIGITS[usize::from(g & 0x0f)],
        HEX_DIGITS[usize::from(b >> 4)],
        HEX_DIGITS[usize::from(b & 0x0f)],
    ]
}

#[inline]
pub(super) fn quantize_hundredths(v: f32) -> Option<i32> {
    let scaled = (v * 100.0).round();
    // NaN and ±inf compare false here and fall through to the cold path.
    (scaled.abs() < FAST_HUNDREDTHS_LIMIT).then_some(scaled as i32)
}

#[inline]
fn write_u32_rev(buf: &mut [u8; 16], mut end: usize, mut n: u32) -> usize {
    while n >= 100 {
        let idx = ((n % 100) as usize) * 2;
        n /= 100;
        end -= 2;
        buf[end] = DEC_DIGITS[idx];
        buf[end + 1] = DEC_DIGITS[idx + 1];
    }
    if n >= 10 {
        let idx = (n as usize) * 2;
        end -= 2;
        buf[end] = DEC_DIGITS[idx];
        buf[end + 1] = DEC_DIGITS[idx + 1];
    } else {
        end -= 1;
        buf[end] = b'0' + n as u8;
    }
    end
}

#[inline]
pub(super) fn write_hundredths(buf: &mut [u8; 16], scaled: i32) -> usize {
    if scaled == 0 {
        buf[15] = b'0';
        return 15;
    }
    let abs = scaled.unsigned_abs();
    let (whole, frac) = (abs / 100, abs % 100);
    let mut end = buf.len();
    if frac != 0 {
        let idx = (frac as usize) * 2;
        let (d0, d1) = (DEC_DIGITS[idx], DEC_DIGITS[idx + 1]);
        if d1 != b'0' {
            end -= 1;
            buf[end] = d1;
        }
        end -= 1;
        buf[end] = d0;
        end -= 1;
        buf[end] = b'.';
    }
    end = write_u32_rev(buf, end, whole);
    if scaled < 0 {
        end -= 1;
        buf[end] = b'-';
    }
    end
}

#[inline]
fn write_thousandths(buf: &mut [u8; 16], scaled: i32) -> usize {
    if scaled == 0 {
        buf[15] = b'0';
        return 15;
    }
    let abs = scaled.unsigned_abs();
    let (whole, frac) = (abs / 1000, abs % 1000);
    let mut end = buf.len();
    if frac != 0 {
        let d0 = b'0' + (frac / 100) as u8;
        let idx = ((frac % 100) as usize) * 2;
        let (d1, d2) = (DEC_DIGITS[idx], DEC_DIGITS[idx + 1]);
        if d2 != b'0' {
            end -= 3;
            buf[end] = d0;
            buf[end + 1] = d1;
            buf[end + 2] = d2;
        } else if d1 != b'0' {
            end -= 2;
            buf[end] = d0;
            buf[end + 1] = d1;
        } else {
            end -= 1;
            buf[end] = d0;
        }
        end -= 1;
        buf[end] = b'.';
    }
    end = write_u32_rev(buf, end, whole);
    if scaled < 0 {
        end -= 1;
        buf[end] = b'-';
    }
    end
}

#[inline]
pub(super) fn push_hundredths(out: &mut Vec<u8>, scaled: i32) {
    let mut buf = [0u8; 16];
    let start = write_hundredths(&mut buf, scaled);
    out.extend_from_slice(&buf[start..]);
}

#[inline]
pub(super) fn fmt_num_bytes(out: &mut Vec<u8>, v: f32) {
    if let Some(scaled) = quantize_hundredths(v) {
        push_hundredths(out, scaled);
    } else {
        fmt_num_bytes_slow(out, v);
    }
}

#[cold]
#[inline(never)]
fn fmt_num_bytes_slow(out: &mut Vec<u8>, v: f32) {
    let mut tmp = String::new();
    fmt_num_slow(&mut tmp, v);
    out.extend_from_slice(tmp.as_bytes());
}

#[cold]
#[inline(never)]
pub(super) fn fmt_num_slow(out: &mut String, v: f32) {
    if !v.is_finite() {
        out.push('0');
        return;
    }
    let scaled = (v * 100.0).round();
    if scaled.is_finite() {
        let r = if scaled == 0.0 { 0.0 } else { scaled / 100.0 };
        crate::syntax::push_trimmed_fixed(out, f64::from(r), 2);
    } else {
        crate::syntax::push_trimmed_fixed(out, f64::from(v), 0);
    }
}

#[inline]
pub(super) fn fmt_alpha_bytes(out: &mut Vec<u8>, a: f32) {
    let scaled = (a * 1000.0).round();
    if scaled.abs() < FAST_THOUSANDTHS_LIMIT {
        let mut buf = [0u8; 16];
        let start = write_thousandths(&mut buf, scaled as i32);
        out.extend_from_slice(&buf[start..]);
    } else {
        fmt_alpha_bytes_slow(out, a);
    }
}

#[cold]
#[inline(never)]
fn fmt_alpha_bytes_slow(out: &mut Vec<u8>, a: f32) {
    let mut tmp = String::new();
    fmt_alpha_slow(&mut tmp, a);
    out.extend_from_slice(tmp.as_bytes());
}

#[cold]
#[inline(never)]
pub(super) fn fmt_alpha_slow(out: &mut String, a: f32) {
    let r = (a * 1000.0).round() / 1000.0;
    crate::syntax::push_trimmed_fixed(out, f64::from(r), 3);
}

#[cfg(test)]
pub(crate) fn fmt_num(out: &mut String, v: f32) {
    if let Some(scaled) = quantize_hundredths(v) {
        let mut buf = [0u8; 16];
        let start = write_hundredths(&mut buf, scaled);
        if let Ok(s) = std::str::from_utf8(&buf[start..]) {
            out.push_str(s);
        }
    } else {
        fmt_num_slow(out, v);
    }
}

#[cfg(test)]
pub(crate) fn fmt_alpha(out: &mut String, a: f32) {
    let scaled = (a * 1000.0).round();
    if scaled.abs() < FAST_THOUSANDTHS_LIMIT {
        let mut buf = [0u8; 16];
        let start = write_thousandths(&mut buf, scaled as i32);
        if let Ok(s) = std::str::from_utf8(&buf[start..]) {
            out.push_str(s);
        }
    } else {
        fmt_alpha_slow(out, a);
    }
}

#[inline]
const fn splat(b: u8) -> u64 { (b as u64) * SWAR_LO }

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free across lanes).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ splat(b);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

#[inline]
fn find_xml_special(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let lo = w & SWAR_LO7;
        // Carry-free `< 0x20` test: `0x7f + 0x60 = 0xdf < 0x100`, so lanes never carry across bytes.
        let ctrl = !w & !lo.wrapping_add(splat(0x60)) & SWAR_HI;
        let special = ctrl | eq_byte(w, b'&') | eq_byte(w, b'<') | eq_byte(w, b'>') | eq_byte(w, b'"') | eq_byte(w, b'\'');
        if special != 0 {
            return idx * 8 + (special.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b < 0x20 || matches!(b, b'&' | b'<' | b'>' | b'"' | b'\'') {
            return base + idx;
        }
    }
    bytes.len()
}

pub(super) fn push_xml_escaped_bytes(out: &mut Vec<u8>, text: &str) {
    let bytes = text.as_bytes();
    let (mut last, mut i) = (0usize, 0usize);
    while i < bytes.len() {
        i += find_xml_special(&bytes[i..]);
        if i == bytes.len() {
            break;
        }
        let replacement: &[u8] = match bytes[i] {
            b'&' => b"&amp;",
            b'<' => b"&lt;",
            b'>' => b"&gt;",
            b'"' => b"&quot;",
            b'\'' => b"&#39;",
            b'\t' | b'\n' | b'\r' => {
                i += 1;
                continue;
            }
            _ => b"",
        };
        out.extend_from_slice(&bytes[last..i]);
        out.extend_from_slice(replacement);
        i += 1;
        last = i;
    }
    out.extend_from_slice(&bytes[last..]);
}

pub(in crate::canvas) fn push_xml_escaped(out: &mut String, text: &str) {
    let mut buf = Vec::with_capacity(text.len());
    push_xml_escaped_bytes(&mut buf, text);
    if let Ok(s) = std::str::from_utf8(&buf) {
        out.push_str(s);
    }
}
