//! Percent-encoding and percent-decoding with WHATWG ASCII encode sets.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::str;

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";
const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7F7F_7F7F_7F7F_7F7F;

// Bitmasks over `AsciiSet::mask[1..=3]` for the common unencoded ASCII subsets.
const MASK1_COMMON: u32 = 0x03FF_6000; // '-', '.', '0'..='9'
const MASK1_PATH_COMMON: u32 = 0x03FF_E000; // '-', '.', '/', '0'..='9'
const MASK2_COMMON: u32 = 0x87FF_FFFE; // 'A'..='Z', '_'
const MASK3_ALNUM: u32 = 0x07FF_FFFE; // 'a'..='z'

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

#[inline]
const fn splat(byte: u8) -> u64 {
    u64::from_ne_bytes([byte; 8])
}

/// Sets bit 7 of the lowest zero byte lane in `x` (Mycroft's test; first-match-exact via
/// `trailing_zeros()`).
///
/// Higher lanes can contain false-positive `0x80` bits when a lower lane is `0x00` and the next
/// lane is `0x01` (producing `0x8080`), so callers must inspect only the lowest set bit.
#[inline]
const fn has_zero_byte(x: u64) -> u64 {
    x.wrapping_sub(SWAR_LO) & !x & SWAR_HI
}

/// For a word whose byte lanes are all `<= 0x7F`, sets bit 7 of every lane in `lo..=hi`.
///
/// Strictly carry-free because `0x7F + (0x80 - lo) <= 0xFF` and `0x7F + (0x7F - hi) <= 0xFE`.
#[inline]
const fn swar_in_range(ascii: u64, lo: u8, hi: u8) -> u64 {
    ascii.wrapping_add(splat(0x80 - lo)) & !ascii.wrapping_add(splat(0x7F - hi))
}

#[inline]
const fn swar_alnum(ascii: u64) -> u64 {
    let folded = ascii | splat(0x20);
    swar_in_range(folded, b'a', b'z') | swar_in_range(ascii, b'0', b'9')
}

#[inline]
const fn swar_common_unreserved(ascii: u64) -> u64 {
    swar_alnum(ascii) | swar_in_range(ascii, b'-', b'.') | swar_in_range(ascii, b'_', b'_')
}

#[inline]
const fn swar_controls_bad(w: u64) -> u64 {
    let ascii = w & SWAR_LO7;
    (w | !swar_in_range(ascii, 0x20, 0x7E)) & SWAR_HI
}

#[inline]
const fn swar_form_bad(w: u64) -> u64 {
    let ascii = w & SWAR_LO7;
    let ok = swar_common_unreserved(ascii) | swar_in_range(ascii, b'*', b'*');
    (w | !ok) & SWAR_HI
}

#[inline]
const fn swar_unreserved_bad(w: u64) -> u64 {
    let ascii = w & SWAR_LO7;
    let ok = swar_common_unreserved(ascii) | swar_in_range(ascii, b'~', b'~');
    (w | !ok) & SWAR_HI
}

#[inline]
const fn swar_non_alnum_bad(w: u64) -> u64 {
    let ascii = w & SWAR_LO7;
    (w | !swar_alnum(ascii)) & SWAR_HI
}

#[inline]
const fn swar_non_path_common(w: u64) -> u64 {
    let ascii = w & SWAR_LO7;
    let folded = ascii | splat(0x20);
    let ok = swar_in_range(folded, b'a', b'z')
        | swar_in_range(ascii, b'-', b'9')
        | swar_in_range(ascii, b'_', b'_');
    (w | !ok) & SWAR_HI
}

#[inline]
const fn swar_non_common(w: u64) -> u64 {
    let ascii = w & SWAR_LO7;
    (w | !swar_common_unreserved(ascii)) & SWAR_HI
}

#[inline]
fn swar_find(
    bytes: &[u8],
    word_mask: impl Fn(u64) -> u64,
    byte_pred: impl Fn(u8) -> bool,
) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = word_mask(u64::from_le_bytes(*chunk));
        if mask != 0 {
            return Some(idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    tail.iter()
        .position(|&b| byte_pred(b))
        .map(|lane| chunks.len() * 8 + lane)
}

#[inline]
fn find_encoded_with_fast_skip(
    bytes: &[u8],
    set: &AsciiSet,
    non_safe_mask: impl Fn(u64) -> u64,
) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = non_safe_mask(u64::from_le_bytes(*chunk));
        if mask != 0 {
            let start = (mask.trailing_zeros() >> 3) as usize;
            if let Some(off) = chunk[start..]
                .iter()
                .position(|&b| set.should_percent_encode(b))
            {
                return idx * 8 + start + off;
            }
        }
    }
    tail.iter()
        .position(|&b| set.should_percent_encode(b))
        .map_or(bytes.len(), |lane| chunks.len() * 8 + lane)
}

/// Returns the index of the first `needle` byte in `bytes` using 8-byte SWAR.
#[inline]
pub(crate) fn find_byte(bytes: &[u8], needle: u8) -> Option<usize> {
    let splatted = splat(needle);
    swar_find(bytes, |w| has_zero_byte(w ^ splatted), |b| b == needle)
}

/// Returns the index of the first occurrence of either `a` or `b` in `bytes` using 8-byte SWAR.
#[inline]
pub(crate) fn find_either(bytes: &[u8], a: u8, b: u8) -> Option<usize> {
    let sa = splat(a);
    let sb = splat(b);
    swar_find(
        bytes,
        |w| has_zero_byte(w ^ sa) | has_zero_byte(w ^ sb),
        |byte| byte == a || byte == b,
    )
}

/// Returns the index of the first byte encoded under `APPLICATION_WWW_FORM_URLENCODED`, or
/// `bytes.len()` when every byte is verbatim (`A-Z`, `a-z`, `0-9`, `*`, `-`, `.`, `_`).
#[inline]
pub(crate) fn find_form_encoded(bytes: &[u8]) -> usize {
    swar_find(bytes, swar_form_bad, |b| {
        APPLICATION_WWW_FORM_URLENCODED.should_percent_encode(b)
    })
    .unwrap_or(bytes.len())
}

/// Converts a decoded byte buffer to `String` without copying when valid UTF-8, falling back to
/// lossy U+FFFD replacement on malformed sequences.
#[inline]
pub(crate) fn vec_to_utf8_lossy(vec: Vec<u8>) -> String {
    match String::from_utf8(vec) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    }
}

/// Decodes a single ASCII hexadecimal digit into `0..=15`.
#[inline]
#[must_use]
pub(crate) const fn from_hex_digit(byte: u8) -> Option<u8> {
    let v = HEX_VAL[byte as usize];
    if v == 0xFF { None } else { Some(v) }
}

/// Decodes two ASCII hexadecimal digits into a byte, or `None` if either is invalid.
#[inline]
#[must_use]
pub(crate) const fn decode_hex_pair(hi: u8, lo: u8) -> Option<u8> {
    let h = HEX_VAL[hi as usize];
    let l = HEX_VAL[lo as usize];
    if (h | l) == 0xFF {
        None
    } else {
        Some((h << 4) | l)
    }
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

    /// Returns the index of the first byte that must be percent-encoded, or `bytes.len()`.
    #[inline]
    pub(crate) fn find_encoded(&self, bytes: &[u8]) -> usize {
        if self.mask == Self::EMPTY.mask {
            return swar_find(bytes, |w| w & SWAR_HI, |b| b >= 0x80).unwrap_or(bytes.len());
        }
        if self.mask == CONTROLS.mask {
            return swar_find(bytes, swar_controls_bad, |b| b < 0x20 || b >= 0x7F)
                .unwrap_or(bytes.len());
        }
        if self.mask == APPLICATION_WWW_FORM_URLENCODED.mask {
            return find_form_encoded(bytes);
        }
        if self.mask == UNRESERVED.mask {
            return swar_find(bytes, swar_unreserved_bad, |b| {
                UNRESERVED.should_percent_encode(b)
            })
            .unwrap_or(bytes.len());
        }
        if self.mask == NON_ALPHANUMERIC.mask {
            return swar_find(bytes, swar_non_alnum_bad, |b| !b.is_ascii_alphanumeric())
                .unwrap_or(bytes.len());
        }
        if (self.mask[2] & MASK2_COMMON) == 0 && (self.mask[3] & MASK3_ALNUM) == 0 {
            if (self.mask[1] & MASK1_PATH_COMMON) == 0 {
                return find_encoded_with_fast_skip(bytes, self, swar_non_path_common);
            }
            if (self.mask[1] & MASK1_COMMON) == 0 {
                return find_encoded_with_fast_skip(bytes, self, swar_non_common);
            }
        }
        bytes
            .iter()
            .position(|&b| self.should_percent_encode(b))
            .unwrap_or(bytes.len())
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

const _: () = {
    let path_common_bits = AsciiSet {
        mask: [0, MASK1_PATH_COMMON, MASK2_COMMON, MASK3_ALNUM],
    };
    let common_bits = AsciiSet {
        mask: [0, MASK1_COMMON, MASK2_COMMON, MASK3_ALNUM],
    };
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        let w = splat(b);
        let is_alnum = b.is_ascii_alphanumeric();
        let is_ctrl = b < 0x20 || b >= 0x7F;
        let is_form_safe = is_alnum || matches!(b, b'*' | b'-' | b'.' | b'_');
        let expect_ctrl = CONTROLS.should_percent_encode(b);
        let expect_form = APPLICATION_WWW_FORM_URLENCODED.should_percent_encode(b);
        let expect_unres = UNRESERVED.should_percent_encode(b);
        let expect_non_alnum = NON_ALPHANUMERIC.should_percent_encode(b);
        assert!((swar_controls_bad(w) != 0) == expect_ctrl);
        assert!(is_ctrl == expect_ctrl);
        assert!((swar_form_bad(w) != 0) == expect_form);
        assert!(!is_form_safe == expect_form);
        assert!((swar_unreserved_bad(w) != 0) == expect_unres);
        assert!((swar_non_alnum_bad(w) != 0) == expect_non_alnum);
        assert!(!is_alnum == expect_non_alnum);
        let in_path_common = b < 128 && path_common_bits.should_percent_encode(b);
        let in_common = b < 128 && common_bits.should_percent_encode(b);
        assert!((swar_non_path_common(w) == 0) == in_path_common);
        assert!((swar_non_common(w) == 0) == in_common);
        i += 1;
    }
};

#[inline]
fn encoded_extra_len(mut bytes: &[u8], ascii_set: &AsciiSet) -> usize {
    let mut extra = 0usize;
    while !bytes.is_empty() {
        let skip = ascii_set.find_encoded(bytes);
        if skip == bytes.len() {
            break;
        }
        extra = extra.saturating_add(2);
        bytes = &bytes[skip + 1..];
    }
    extra
}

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
        let end = self.ascii_set.find_encoded(self.bytes);
        if end == 0 {
            self.bytes = &self.bytes[1..];
            return Some(percent_encode_byte(first));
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
                let extra = encoded_extra_len(iter.bytes, iter.ascii_set);
                let mut out = String::with_capacity(
                    first
                        .len()
                        .saturating_add(iter.bytes.len())
                        .saturating_add(extra),
                );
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
    let mut iter = percent_encode(bytes, ascii_set);
    let Some(first) = iter.next() else {
        return;
    };
    if iter.bytes.is_empty() {
        out.push_str(first);
        return;
    }
    let extra = encoded_extra_len(iter.bytes, ascii_set);
    out.reserve(
        first
            .len()
            .saturating_add(iter.bytes.len())
            .saturating_add(extra),
    );
    out.push_str(first);
    for chunk in iter {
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
            && let Some(decoded) = decode_hex_pair(self.bytes[1], self.bytes[2])
        {
            self.bytes = &self.bytes[3..];
            return Some(decoded);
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
            let off = find_byte(&bytes[scan..], b'%')?;
            let pos = scan + off;
            if pos + 2 >= bytes.len() {
                return None;
            }
            if let Some(decoded) = decode_hex_pair(bytes[pos + 1], bytes[pos + 2]) {
                break (pos, decoded);
            }
            scan = pos + 1;
        };
        let mut out = Vec::with_capacity(bytes.len() - 2);
        out.extend_from_slice(&bytes[..first]);
        out.push(first_byte);
        let mut cursor = first + 3;
        while let Some(off) = find_byte(&bytes[cursor..], b'%') {
            let pos = cursor + off;
            out.extend_from_slice(&bytes[cursor..pos]);
            if pos + 2 < bytes.len()
                && let Some(decoded) = decode_hex_pair(bytes[pos + 1], bytes[pos + 2])
            {
                out.push(decoded);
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
        let Some(first) = find_byte(bytes, b'%') else {
            return Some(Cow::Borrowed(bytes));
        };
        if first + 2 >= bytes.len() {
            return None;
        }
        let first_byte = decode_hex_pair(bytes[first + 1], bytes[first + 2])?;
        let mut out = Vec::with_capacity(bytes.len() - 2);
        out.extend_from_slice(&bytes[..first]);
        out.push(first_byte);
        let mut cursor = first + 3;
        while let Some(off) = find_byte(&bytes[cursor..], b'%') {
            let pos = cursor + off;
            if pos + 2 >= bytes.len() {
                return None;
            }
            let decoded = decode_hex_pair(bytes[pos + 1], bytes[pos + 2])?;
            out.extend_from_slice(&bytes[cursor..pos]);
            out.push(decoded);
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
            Some(vec) => Cow::Owned(vec_to_utf8_lossy(vec)),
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

#[cfg(test)] #[path = "percent_fast_tests.rs"] mod percent_fast_tests;
