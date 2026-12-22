//! Full WHATWG HTML5 named (2,125-entry) and numeric character reference decoder.

use alloc::borrow::Cow;
use alloc::string::{String, ToString};
use core::cmp::Ordering;

/// A decoded HTML character reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecodedEntity {
    Str(&'static str),
    Char(char),
}

impl DecodedEntity {
    pub(crate) fn push_to(self, out: &mut String) {
        match self {
            Self::Str(s) => out.push_str(s),
            Self::Char(c) => out.push(c),
        }
    }

    pub(crate) fn into_cow(self) -> Cow<'static, str> {
        match self {
            Self::Str(s) => Cow::Borrowed(s),
            Self::Char(c) => Cow::Owned(c.to_string()),
        }
    }
}

/// Decodes a CommonMark §2.5 entity or numeric character reference at the start of `src`
/// (which must begin with `'&'`). Returns the decoded value and the total byte length
/// consumed, including the leading `'&'` and trailing `';'`.
pub(crate) fn decode_entity(src: &str) -> Option<(DecodedEntity, usize)> {
    let bytes = src.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'&' {
        return None;
    }
    if bytes[1] == b'#' {
        if bytes[2] == b'x' || bytes[2] == b'X' {
            let mut val = 0u32;
            let mut digits = 0usize;
            let mut i = 3usize;
            while i < bytes.len() && digits < 6 {
                let d = match bytes[i] {
                    b'0'..=b'9' => u32::from(bytes[i] - b'0'),
                    b'a'..=b'f' => u32::from(bytes[i] - b'a') + 10,
                    b'A'..=b'F' => u32::from(bytes[i] - b'A') + 10,
                    _ => break,
                };
                val = (val << 4) | d;
                digits += 1;
                i += 1;
            }
            if digits == 0 || bytes.get(i) != Some(&b';') {
                return None;
            }
            return Some((DecodedEntity::Char(scalar_or_replacement(val)), i + 1));
        }
        let mut val = 0u32;
        let mut digits = 0usize;
        let mut i = 2usize;
        while i < bytes.len() && digits < 7 {
            let b = bytes[i];
            if !b.is_ascii_digit() {
                break;
            }
            val = val * 10 + u32::from(b - b'0');
            digits += 1;
            i += 1;
        }
        if digits == 0 || bytes.get(i) != Some(&b';') {
            return None;
        }
        return Some((DecodedEntity::Char(scalar_or_replacement(val)), i + 1));
    }
    if !bytes[1].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 2usize;
    let limit = bytes.len().min(33);
    while i < limit && bytes[i].is_ascii_alphanumeric() {
        i += 1;
    }
    if i < 3 || bytes.get(i) != Some(&b';') {
        return None;
    }
    let value = lookup_named(&bytes[1..i])?;
    Some((DecodedEntity::Str(value), i + 1))
}

#[inline]
fn scalar_or_replacement(code: u32) -> char {
    if code == 0 {
        '\u{FFFD}'
    } else {
        char::from_u32(code).unwrap_or('\u{FFFD}')
    }
}

/// Mask for the 13-bit UTF-8 byte offset packed into each `VAL_SPANS` entry (`0..8192`).
const VAL_OFFSET_MASK: usize = 0x1FFF;

/// Bit shift for the 3-bit `len - 1` field packed into each `VAL_SPANS` entry (`1..=8` bytes).
const VAL_LEN_SHIFT: u32 = 13;

/// Low-nibble escape value in `NAME_HEADERS` indicating a leading `suffix_len` byte (`16..=31`).
const NAME_SUFFIX_ESCAPE: usize = 0x0F;

/// Stack buffer capacity for front-coded entity name decoding (longest entry is 31 bytes).
const MAX_ENTITY_NAME_LEN: usize = 32;

/// Decodes `(shared_prefix, suffix_len, suffix_start)` for entry `idx` at byte offset `pos`
/// inside `NAME_SUFFIXES`.
#[inline]
fn decode_suffix_span(idx: usize, pos: usize) -> (usize, usize, usize) {
    let hdr = usize::from(NAME_HEADERS[idx]);
    let shared = hdr >> 4;
    let low = hdr & NAME_SUFFIX_ESCAPE;
    if low == NAME_SUFFIX_ESCAPE {
        (shared, usize::from(NAME_SUFFIXES[pos]), pos + 1)
    } else {
        (shared, low + 1, pos)
    }
}

/// Returns the uncompressed first entity name of restart `block` directly from `NAME_SUFFIXES`.
#[inline]
fn block_first_name(block: usize) -> &'static [u8] {
    let idx = block * NAME_BLOCK_SIZE;
    let pos = usize::from(NAME_BLOCK_OFFSETS[block]);
    let (_shared, len, start) = decode_suffix_span(idx, pos);
    &NAME_SUFFIXES[start..start + len]
}

#[inline]
fn entry_value(idx: usize) -> &'static str {
    let span = usize::from(VAL_SPANS[idx]);
    let off = span & VAL_OFFSET_MASK;
    let len = (span >> VAL_LEN_SHIFT) + 1;
    &ENTITY_VALS[off..off + len]
}

/// Looks up an HTML5 named character reference (without `&` or `;`) via binary search over
/// the 32-entry restart blocks followed by a stack-buffered front-coded scan.
fn lookup_named(name: &[u8]) -> Option<&'static str> {
    if name.is_empty() || name.len() > MAX_ENTITY_NAME_LEN {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = NAME_BLOCK_COUNT;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match block_first_name(mid).cmp(name) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(entry_value(mid * NAME_BLOCK_SIZE)),
        }
    }
    if lo == 0 {
        return None;
    }
    let block = lo - 1;
    let start_idx = block * NAME_BLOCK_SIZE;
    let end_idx = (start_idx + NAME_BLOCK_SIZE).min(ENTITY_COUNT);
    let mut pos = usize::from(NAME_BLOCK_OFFSETS[block]);
    let mut buf = [0u8; MAX_ENTITY_NAME_LEN];
    let (_, first_len, first_start) = decode_suffix_span(start_idx, pos);
    let first_end = first_start + first_len;
    buf[..first_len].copy_from_slice(&NAME_SUFFIXES[first_start..first_end]);
    pos = first_end;
    for idx in start_idx + 1..end_idx {
        let (shared, suffix_len, suffix_start) = decode_suffix_span(idx, pos);
        let suffix_end = suffix_start + suffix_len;
        let len = shared + suffix_len;
        buf[shared..len].copy_from_slice(&NAME_SUFFIXES[suffix_start..suffix_end]);
        pos = suffix_end;
        match buf[..len].cmp(name) {
            Ordering::Less => {}
            Ordering::Greater => return None,
            Ordering::Equal => return Some(entry_value(idx)),
        }
    }
    None
}

// Full WHATWG HTML5 named character reference table (2,125 entries, without `&` / `;`),
// strictly sorted in ASCII lexicographical order and packed with block-32 front-coding.
include!("entities.rs.inc");

#[cfg(test)]
#[path = "entities_tests.rs"]
mod tests;
