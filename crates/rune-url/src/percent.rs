//! Percent-encoding and percent-decoding with WHATWG ASCII encode sets.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::str;

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

const PERCENT_TABLE: [u8; 768] = {
    let mut table = [0u8; 768];
    let mut i = 0usize;
    while i < 256 {
        table[i * 3] = b'%';
        table[i * 3 + 1] = HEX_UPPER[i >> 4];
        table[i * 3 + 2] = HEX_UPPER[i & 0x0f];
        i += 1;
    }
    table
};

const HEX_VAL: [u8; 256] = {
    let mut lut = [0xFFu8; 256];
    let mut b = b'0';
    while b <= b'9' {
        lut[b as usize] = b - b'0';
        b += 1;
    }
    let mut b = b'a';
    while b <= b'f' {
        lut[b as usize] = b - b'a' + 10;
        b += 1;
    }
    let mut b = b'A';
    while b <= b'F' {
        lut[b as usize] = b - b'A' + 10;
        b += 1;
    }
    lut
};

/// Decodes a single ASCII hexadecimal digit into `0..=15`.
#[inline]
#[must_use]
pub(crate) const fn from_hex_digit(byte: u8) -> Option<u8> {
    let v = HEX_VAL[byte as usize];
    if v == 0xFF { None } else { Some(v) }
}

/// A set of ASCII byte values that should be percent-encoded.
///
/// Non-ASCII bytes (`>= 0x80`) are always treated as needing percent-encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AsciiSet {
    mask: [u32; 4],
}

impl AsciiSet {
    /// Creates an empty [`AsciiSet`] (only non-ASCII bytes are encoded).
    pub const EMPTY: Self = Self { mask: [0; 4] };

    /// Returns a copy of `self` with `byte` added (ignored if `byte >= 0x80`).
    #[inline]
    #[must_use]
    pub const fn add(&self, byte: u8) -> Self {
        let mut mask = self.mask;
        if byte < 128 {
            mask[(byte >> 5) as usize] |= 1u32 << (byte & 31);
        }
        Self { mask }
    }

    /// Returns a copy of `self` with `byte` removed (ignored if `byte >= 0x80`).
    #[inline]
    #[must_use]
    pub const fn remove(&self, byte: u8) -> Self {
        let mut mask = self.mask;
        if byte < 128 {
            mask[(byte >> 5) as usize] &= !(1u32 << (byte & 31));
        }
        Self { mask }
    }

    /// Returns `true` if `byte` must be percent-encoded under this set.
    #[inline]
    #[must_use]
    pub const fn should_percent_encode(&self, byte: u8) -> bool {
        if byte >= 128 {
            true
        } else {
            (self.mask[(byte >> 5) as usize] & (1u32 << (byte & 31))) != 0
        }
    }
}

/// WHATWG C0 control percent-encode set (`0x00..=0x1F` and `0x7F`, plus non-ASCII).
pub const CONTROLS: &AsciiSet = &AsciiSet {
    mask: [u32::MAX, 0, 0, 1u32 << 31],
};

/// WHATWG fragment percent-encode set.
pub const FRAGMENT: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b'<').add(b'>').add(b'`');

/// WHATWG query percent-encode set (non-special schemes).
pub const QUERY: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b'#').add(b'<').add(b'>');

/// WHATWG special-query percent-encode set (`http`, `https`, `ws`, `wss`, `ftp`, `file`).
pub const SPECIAL_QUERY: &AsciiSet = &QUERY.add(b'\'');

/// WHATWG path percent-encode set.
pub const PATH: &AsciiSet = &QUERY.add(b'?').add(b'^').add(b'`').add(b'{').add(b'}');

/// WHATWG path-segment encode set (`PATH` plus `/` and `%`).
pub const PATH_SEGMENT: &AsciiSet = &PATH.add(b'/').add(b'%');

/// Special-URL path-segment encode set (`PATH_SEGMENT` plus `\\`, which separates segments in
/// special schemes such as `http`, `https`, `ws`, `wss`, `ftp`, and `file`).
pub const SPECIAL_PATH_SEGMENT: &AsciiSet = &PATH_SEGMENT.add(b'\\');

/// WHATWG userinfo percent-encode set.
pub const USERINFO: &AsciiSet = &PATH
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'=')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'|');

/// WHATWG component percent-encode set (matches `encodeURIComponent`).
pub const COMPONENT: &AsciiSet = &USERINFO.add(b'$').add(b'%').add(b'&').add(b'+').add(b',');

/// WHATWG `application/x-www-form-urlencoded` percent-encode set (space becomes `+` separately).
pub const APPLICATION_WWW_FORM_URLENCODED: &AsciiSet = &COMPONENT
    .add(b'!')
    .add(b'\'')
    .add(b'(')
    .add(b')')
    .add(b'~');

/// Every byte except ASCII letters and digits (`A-Z`, `a-z`, `0-9`).
pub const NON_ALPHANUMERIC: &AsciiSet = &AsciiSet {
    mask: [
        u32::MAX,
        !0x03FF_0000, // keep 0x30..=0x39 ('0'..='9')
        !0x07FF_FFFE, // keep 0x41..=0x5A ('A'..='Z')
        !0x07FF_FFFE, // keep 0x61..=0x7A ('a'..='z')
    ],
};

/// Every byte except RFC 3986 unreserved characters (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`).
pub const UNRESERVED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Returns the uppercase 3-character percent-encoding for a single byte (e.g. `"%20"`).
#[inline]
#[must_use]
pub fn percent_encode_byte(byte: u8) -> &'static str {
    let start = usize::from(byte) * 3;
    str::from_utf8(&PERCENT_TABLE[start..start + 3]).expect("PERCENT_TABLE is pure ASCII")
}

/// Iterator yielding percent-encoded chunks of a byte slice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PercentEncode<'a> {
    bytes: &'a [u8],
    ascii_set: &'static AsciiSet,
}

impl<'a> Iterator for PercentEncode<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let &first = self.bytes.first()?;
        if self.ascii_set.should_percent_encode(first) {
            self.bytes = &self.bytes[1..];
            return Some(percent_encode_byte(first));
        }
        let mut end = 1;
        while end < self.bytes.len() && !self.ascii_set.should_percent_encode(self.bytes[end]) {
            end += 1;
        }
        let (head, tail) = self.bytes.split_at(end);
        self.bytes = tail;
        Some(str::from_utf8(head).expect("unencoded bytes are strictly ASCII"))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        if self.bytes.is_empty() {
            (0, Some(0))
        } else {
            (1, Some(self.bytes.len()))
        }
    }
}

impl fmt::Display for PercentEncode<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for chunk in self.clone() {
            f.write_str(chunk)?;
        }
        Ok(())
    }
}

impl<'a> From<PercentEncode<'a>> for Cow<'a, str> {
    fn from(mut iter: PercentEncode<'a>) -> Self {
        match iter.next() {
            None => Cow::Borrowed(""),
            Some(first) if iter.bytes.is_empty() => Cow::Borrowed(first),
            Some(first) => {
                let mut out = String::with_capacity(first.len() + iter.bytes.len());
                out.push_str(first);
                for chunk in iter {
                    out.push_str(chunk);
                }
                Cow::Owned(out)
            }
        }
    }
}

/// Percent-encodes `input` bytes using `ascii_set`.
#[inline]
#[must_use]
pub fn percent_encode<'a>(input: &'a [u8], ascii_set: &'static AsciiSet) -> PercentEncode<'a> {
    PercentEncode {
        bytes: input,
        ascii_set,
    }
}

/// Percent-encodes the UTF-8 bytes of `input` using `ascii_set`.
#[inline]
#[must_use]
pub fn utf8_percent_encode<'a>(input: &'a str, ascii_set: &'static AsciiSet) -> PercentEncode<'a> {
    percent_encode(input.as_bytes(), ascii_set)
}

/// Appends percent-encoded `bytes` to `out` with minimal allocations.
pub(crate) fn append_percent_encoded(out: &mut String, bytes: &[u8], ascii_set: &'static AsciiSet) {
    for chunk in percent_encode(bytes, ascii_set) {
        out.push_str(chunk);
    }
}

/// Iterator yielding percent-decoded bytes (invalid `%` sequences are kept verbatim per WHATWG).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PercentDecode<'a> {
    bytes: &'a [u8],
}

impl Iterator for PercentDecode<'_> {
    type Item = u8;

    fn next(&mut self) -> Option<u8> {
        let &first = self.bytes.first()?;
        if first == b'%'
            && self.bytes.len() >= 3
            && let (Some(hi), Some(lo)) = (
                from_hex_digit(self.bytes[1]),
                from_hex_digit(self.bytes[2]),
            )
        {
            self.bytes = &self.bytes[3..];
            return Some((hi << 4) | lo);
        }
        self.bytes = &self.bytes[1..];
        Some(first)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.bytes.len().div_ceil(3), Some(self.bytes.len()))
    }
}

impl<'a> PercentDecode<'a> {
    /// Returns `Some(decoded)` if `self` contains at least one valid `%XX` sequence, or `None`
    /// if decoding is a no-op.
    #[must_use]
    pub fn if_any(&self) -> Option<Vec<u8>> {
        let bytes = self.bytes;
        let mut scan = 0;
        let (first, first_byte) = loop {
            let off = bytes[scan..].iter().position(|&b| b == b'%')?;
            let pos = scan + off;
            if pos + 2 >= bytes.len() {
                return None;
            }
            if let (Some(hi), Some(lo)) =
                (from_hex_digit(bytes[pos + 1]), from_hex_digit(bytes[pos + 2]))
            {
                break (pos, (hi << 4) | lo);
            }
            scan = pos + 1;
        };
        let mut out = Vec::with_capacity(bytes.len() - 2);
        out.extend_from_slice(&bytes[..first]);
        out.push(first_byte);
        let mut cursor = first + 3;
        while let Some(off) = bytes[cursor..].iter().position(|&b| b == b'%') {
            let pos = cursor + off;
            out.extend_from_slice(&bytes[cursor..pos]);
            if pos + 2 < bytes.len()
                && let (Some(hi), Some(lo)) =
                    (from_hex_digit(bytes[pos + 1]), from_hex_digit(bytes[pos + 2]))
            {
                out.push((hi << 4) | lo);
                cursor = pos + 3;
            } else {
                out.push(b'%');
                cursor = pos + 1;
            }
        }
        out.extend_from_slice(&bytes[cursor..]);
        Some(out)
    }

    /// Decodes strictly, returning `None` if any `%` is not followed by two ASCII hex digits.
    #[cfg_attr(not(feature = "std"), allow(dead_code))]
    #[must_use]
    pub(crate) fn decode_strict(self) -> Option<Cow<'a, [u8]>> {
        let bytes = self.bytes;
        let Some(first) = bytes.iter().position(|&b| b == b'%') else {
            return Some(Cow::Borrowed(bytes));
        };
        let hi = from_hex_digit(*bytes.get(first + 1)?)?;
        let lo = from_hex_digit(*bytes.get(first + 2)?)?;
        let mut out = Vec::with_capacity(bytes.len() - 2);
        out.extend_from_slice(&bytes[..first]);
        out.push((hi << 4) | lo);
        let mut cursor = first + 3;
        while let Some(off) = bytes[cursor..].iter().position(|&b| b == b'%') {
            let pos = cursor + off;
            let hi = from_hex_digit(*bytes.get(pos + 1)?)?;
            let lo = from_hex_digit(*bytes.get(pos + 2)?)?;
            out.extend_from_slice(&bytes[cursor..pos]);
            out.push((hi << 4) | lo);
            cursor = pos + 3;
        }
        out.extend_from_slice(&bytes[cursor..]);
        Some(Cow::Owned(out))
    }

    /// Decodes the percent-encoded bytes as strict UTF-8, borrowing when unchanged.
    pub fn decode_utf8(self) -> Result<Cow<'a, str>, str::Utf8Error> {
        match self.if_any() {
            Some(vec) => match String::from_utf8(vec) {
                Ok(s) => Ok(Cow::Owned(s)),
                Err(err) => Err(err.utf8_error()),
            },
            None => str::from_utf8(self.bytes).map(Cow::Borrowed),
        }
    }

    /// Decodes the percent-encoded bytes as UTF-8, replacing invalid sequences with U+FFFD.
    #[must_use]
    pub fn decode_utf8_lossy(self) -> Cow<'a, str> {
        match self.if_any() {
            Some(vec) => match String::from_utf8(vec) {
                Ok(s) => Cow::Owned(s),
                Err(err) => Cow::Owned(String::from_utf8_lossy(err.as_bytes()).into_owned()),
            },
            None => String::from_utf8_lossy(self.bytes),
        }
    }
}

impl<'a> From<PercentDecode<'a>> for Cow<'a, [u8]> {
    fn from(iter: PercentDecode<'a>) -> Self {
        match iter.if_any() {
            Some(vec) => Cow::Owned(vec),
            None => Cow::Borrowed(iter.bytes),
        }
    }
}

/// Percent-decodes `input` bytes (malformed `%` sequences are preserved verbatim).
#[inline]
#[must_use]
pub fn percent_decode(input: &[u8]) -> PercentDecode<'_> {
    PercentDecode { bytes: input }
}

/// Percent-decodes the UTF-8 bytes of `input`.
#[inline]
#[must_use]
pub fn percent_decode_str(input: &str) -> PercentDecode<'_> {
    percent_decode(input.as_bytes())
}
