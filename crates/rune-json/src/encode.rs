//! Low-level JSON sink, inline container-kind stack, and scalar formatting helpers.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{self, Write as _};

const INLINE_DEPTH_BITS: usize = 128;
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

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
    for (i, &b) in bytes.iter().enumerate() {
        if b >= 0x20 && b != b'"' && b != b'\\' {
            continue;
        }
        if last < i {
            out.push_str(&s[last..i]);
        }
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
                let seq_str = core::str::from_utf8(&seq).expect("ASCII hex escape");
                out.push_str(seq_str);
            }
        }
        last = i + 1;
    }
    if last < bytes.len() {
        out.push_str(&s[last..]);
    }
    out.push_char('"');
}

#[inline]
pub(crate) fn write_u64_digits<S: JsonSink + ?Sized>(out: &mut S, mut value: u64) {
    if value == 0 {
        out.push_char('0');
        return;
    }
    let mut buf = [0u8; 20];
    let mut idx = buf.len();
    while value > 0 {
        idx -= 1;
        buf[idx] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    let digits = core::str::from_utf8(&buf[idx..]).expect("ASCII decimal digits");
    out.push_str(digits);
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
