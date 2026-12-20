//! Low-level JSON sink, inline container-kind stack, and scalar formatting helpers.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{self, Write as _};

use crate::lex::find_string_special;

const INLINE_DEPTH_BITS: usize = 128;
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";
static DEC_DIGITS_LUT: [u8; 200] = *b"\
    0001020304050607080910111213141516171819\
    2021222324252627282930313233343536373839\
    4041424344454647484950515253545556575859\
    6061626364656667686970717273747576777879\
    8081828384858687888990919293949596979899";

/// Output buffer accepted by [`crate::JsonWriter`].
///
/// Implemented for [`String`] and `Vec<u8>`.
pub trait JsonSink {
    /// Appends a UTF-8 string slice.
    fn push_str(&mut self, s: &str);
    /// Appends a single Unicode scalar value.
    fn push_char(&mut self, ch: char);
}

impl JsonSink for String {
    #[inline]
    fn push_str(&mut self, s: &str) {
        String::push_str(self, s);
    }

    #[inline]
    fn push_char(&mut self, ch: char) {
        String::push(self, ch);
    }
}

impl JsonSink for Vec<u8> {
    #[inline]
    fn push_str(&mut self, s: &str) {
        self.extend_from_slice(s.as_bytes());
    }

    #[inline]
    fn push_char(&mut self, ch: char) {
        if ch.is_ascii() {
            self.push(ch as u8);
        } else {
            let mut buf = [0u8; 4];
            self.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ContainerKind {
    Array,
    Object,
}

/// Inline bitset for up to 128 nested containers (zero heap allocations),
/// spilling to `Vec` only beyond depth 128.
#[derive(Debug, Default)]
pub(crate) struct ContainerStack {
    depth: usize,
    inline: [u64; 2],
    overflow: Vec<ContainerKind>,
}

impl ContainerStack {
    pub(crate) const fn new() -> Self {
        Self {
            depth: 0,
            inline: [0; 2],
            overflow: Vec::new(),
        }
    }

    #[inline]
    pub(crate) const fn depth(&self) -> usize {
        self.depth
    }

    #[inline]
    pub(crate) fn push(&mut self, kind: ContainerKind) {
        let idx = self.depth;
        if idx < INLINE_DEPTH_BITS {
            let word = idx / 64;
            let bit = 1u64 << (idx % 64);
            match kind {
                ContainerKind::Array => self.inline[word] &= !bit,
                ContainerKind::Object => self.inline[word] |= bit,
            }
        } else {
            self.overflow.push(kind);
        }
        self.depth = idx + 1;
    }

    #[inline]
    pub(crate) fn pop(&mut self) -> Option<ContainerKind> {
        let idx = self.depth.checked_sub(1)?;
        self.depth = idx;
        if idx < INLINE_DEPTH_BITS {
            let word = idx / 64;
            let bit = 1u64 << (idx % 64);
            Some(if (self.inline[word] & bit) != 0 {
                ContainerKind::Object
            } else {
                ContainerKind::Array
            })
        } else {
            self.overflow.pop()
        }
    }

    #[inline]
    pub(crate) fn top(&self) -> Option<ContainerKind> {
        let idx = self.depth.checked_sub(1)?;
        if idx < INLINE_DEPTH_BITS {
            let word = idx / 64;
            let bit = 1u64 << (idx % 64);
            Some(if (self.inline[word] & bit) != 0 {
                ContainerKind::Object
            } else {
                ContainerKind::Array
            })
        } else {
            self.overflow.last().copied()
        }
    }
}

/// Writes an RFC 8259-quoted string by copying clean runs in bulk slices.
pub fn write_escaped_str<S: JsonSink + ?Sized>(out: &mut S, s: &str) {
    out.push_char('"');
    let bytes = s.as_bytes();
    let mut last = 0usize;
    while last < bytes.len() {
        let clean = find_string_special(&bytes[last..]);
        let end = last + clean;
        if clean > 0 {
            out.push_str(&s[last..end]);
        }
        let Some(&b) = bytes.get(end) else {
            break;
        };
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            ctrl => {
                let seq = [
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX_LOWER[(ctrl >> 4) as usize],
                    HEX_LOWER[(ctrl & 0x0f) as usize],
                ];
                // Only ASCII hex-escape bytes are written into `seq`.
                if let Ok(seq_str) = core::str::from_utf8(&seq) {
                    out.push_str(seq_str);
                }
            }
        }
        last = end + 1;
    }
    out.push_char('"');
}

#[inline]
pub(crate) fn write_u64_digits<S: JsonSink + ?Sized>(out: &mut S, mut value: u64) {
    if value < 10 {
        out.push_char(char::from(b'0' + value as u8));
        return;
    }
    let mut buf = [0u8; 20];
    let mut idx = buf.len();
    while value >= 100 {
        let rem = (value % 100) as usize * 2;
        value /= 100;
        idx -= 2;
        buf[idx] = DEC_DIGITS_LUT[rem];
        buf[idx + 1] = DEC_DIGITS_LUT[rem + 1];
    }
    if value >= 10 {
        let rem = value as usize * 2;
        idx -= 2;
        buf[idx] = DEC_DIGITS_LUT[rem];
        buf[idx + 1] = DEC_DIGITS_LUT[rem + 1];
    } else {
        idx -= 1;
        buf[idx] = b'0' + value as u8;
    }
    // Only ASCII decimal digits are written into `buf`.
    if let Ok(digits) = core::str::from_utf8(&buf[idx..]) {
        out.push_str(digits);
    }
}

struct StackBuf {
    buf: [u8; 64],
    len: usize,
}

impl StackBuf {
    const fn new() -> Self {
        Self {
            buf: [0; 64],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).expect("ASCII float digits")
    }
}

impl fmt::Write for StackBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let next = self.len.checked_add(bytes.len()).ok_or(fmt::Error)?;
        if next > self.buf.len() {
            return Err(fmt::Error);
        }
        self.buf[self.len..next].copy_from_slice(bytes);
        self.len = next;
        Ok(())
    }
}

pub(crate) fn write_finite_f64<S: JsonSink + ?Sized>(out: &mut S, value: f64) {
    if value == 0.0 {
        if value.is_sign_negative() {
            out.push_str("-0.0");
        } else {
            out.push_str("0.0");
        }
        return;
    }
    let abs = value.abs();
    let mut buf = StackBuf::new();
    let use_exp = !(1e-4..1e20).contains(&abs);
    let res = if use_exp {
        write!(&mut buf, "{value:e}")
    } else {
        write!(&mut buf, "{value}")
    };
    res.expect("finite f64 formats within 64-byte stack buffer");
    let formatted = buf.as_str();
    out.push_str(formatted);
    if !use_exp
        && !formatted
            .as_bytes()
            .iter()
            .any(|&b| b == b'.' || b == b'e' || b == b'E')
    {
        out.push_str(".0");
    }
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

    use crate::{JsonWriter, parse};

    use super::{DEC_DIGITS_LUT, write_escaped_str, write_u64_digits};

    #[test]
    fn write_escaped_str_lengths_controls_and_utf8() {
        for len in 0..=64 {
            let clean = "a".repeat(len);
            let mut out = String::new();
            write_escaped_str(&mut out, &clean);
            assert_eq!(out, format!("\"{clean}\""));

            let mut out_vec = Vec::new();
            write_escaped_str(&mut out_vec, &clean);
            assert_eq!(out_vec, out.as_bytes());
        }

        for ctrl in 0x00u8..=0x1f {
            let ch = char::from(ctrl);
            let input = format!("01234567{ch}89abcdef");
            let mut out = String::new();
            write_escaped_str(&mut out, &input);
            let doc = parse(&out).unwrap();
            assert_eq!(doc.root().as_str(), Some(input.as_str()));
            let esc = match ctrl {
                0x08 => String::from("\\b"),
                0x0c => String::from("\\f"),
                b'\n' => String::from("\\n"),
                b'\r' => String::from("\\r"),
                b'\t' => String::from("\\t"),
                _ => format!("\\u{ctrl:04x}"),
            };
            assert_eq!(out, format!("\"01234567{esc}89abcdef\""));
        }

        let mixed = "01234567\"\\/\x7f_caf\u{00e9}_\u{1f680}_\u{2028}_\u{2029}";
        let mut out = String::new();
        write_escaped_str(&mut out, mixed);
        assert_eq!(
            out,
            "\"01234567\\\"\\\\/\x7f_caf\u{00e9}_\u{1f680}_\u{2028}_\u{2029}\""
        );
        assert_eq!(parse(&out).unwrap().root().as_str(), Some(mixed));
    }

    #[test]
    fn write_u64_digits_lut_and_boundaries() {
        assert_eq!(DEC_DIGITS_LUT.len(), 200);
        for n in 0usize..100 {
            assert_eq!(DEC_DIGITS_LUT[n * 2], b'0' + (n / 10) as u8);
            assert_eq!(DEC_DIGITS_LUT[n * 2 + 1], b'0' + (n % 10) as u8);
        }

        let mut cases: Vec<u64> = (0..=256).collect();
        let mut p = 1u64;
        for _ in 0..=19 {
            cases.push(p - 1);
            cases.push(p);
            if let Some(next) = p.checked_add(1) {
                cases.push(next);
            }
            if let Some(mul) = p.checked_mul(10) {
                p = mul;
            }
        }
        cases.push(i64::MAX as u64);
        cases.push(i64::MIN.unsigned_abs());
        cases.push(u64::MAX - 1);
        cases.push(u64::MAX);

        for value in cases {
            let mut out = String::new();
            write_u64_digits(&mut out, value);
            assert_eq!(out, format!("{value}"));
        }

        for signed in [i64::MIN, i64::MIN + 1, -100, -99, -10, -9, -1, 0, 1, i64::MAX] {
            let mut out = String::new();
            let mut writer = JsonWriter::compact(&mut out);
            writer.i64(signed).unwrap();
            writer.finish().unwrap();
            assert_eq!(out, format!("{signed}"));
        }

        for unsigned in [0u64, 1, 9, 10, 99, 100, i64::MAX as u64, u64::MAX] {
            let mut out = String::new();
            let mut writer = JsonWriter::compact(&mut out);
            writer.u64(unsigned).unwrap();
            writer.finish().unwrap();
            assert_eq!(out, format!("{unsigned}"));
        }
    }
}
