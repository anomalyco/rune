//! Shared character-classification, indentation, label-normalization, and unescaping helpers.

use alloc::borrow::Cow;
use alloc::string::String;

use crate::entities::decode_entity;

/// Maximum number of Unicode scalar values permitted in a CommonMark §4.7 link label.
pub(crate) const MAX_LABEL_CHARS: usize = 999;

/// Returns `true` if `b` is an ASCII space or horizontal tab.
#[inline]
pub(crate) const fn is_space_or_tab(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

/// Returns `true` if `b` is a CommonMark ASCII whitespace byte.
#[inline]
pub(crate) const fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
}

/// Returns `true` if `s` consists solely of spaces and tabs.
#[inline]
pub(crate) fn is_blank_slice(s: &[u8]) -> bool {
    s.iter().all(|&b| is_space_or_tab(b))
}

/// Returns the next 4-column tab stop strictly after `col`.
#[inline]
pub(crate) const fn tab_stop(col: usize) -> usize {
    (col & !3) + 4
}

/// Returns `true` if `c` is Unicode whitespace (CommonMark §2.1).
#[inline]
pub(crate) fn is_unicode_whitespace(c: char) -> bool {
    c.is_whitespace()
}

/// Returns `true` if `c` is an ASCII punctuation character or falls in the common Unicode
/// punctuation and symbol blocks (CommonMark §2.1).
#[inline]
pub(crate) fn is_unicode_punctuation(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_punctuation();
    }
    let cp = c as u32;
    matches!(
        cp,
        0x00A1..=0x00BF
            | 0x00D7
            | 0x00F7
            | 0x2010..=0x2027
            | 0x2030..=0x205E
            | 0x2070..=0x20CF
            | 0x2100..=0x27BF
            | 0x2E00..=0x2E7F
            | 0x3001..=0x303F
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6B
            | 0xFF01..=0xFF0F
            | 0xFF1A..=0xFF20
            | 0xFF3B..=0xFF40
            | 0xFF5B..=0xFF65
            | 0xFFE0..=0xFFEE
    )
}

/// Normalizes a CommonMark §4.7 link label: trims ASCII whitespace, collapses internal
/// whitespace runs to a single `' '`, checks the 999-character bound and non-emptiness,
/// and applies Unicode case folding.
pub(crate) fn normalize_label(raw: &str) -> Option<String> {
    let mut char_count = 0usize;
    let mut out = String::new();
    let mut pending_space = false;
    let mut started = false;
    for ch in raw.chars() {
        char_count += 1;
        if char_count > MAX_LABEL_CHARS {
            return None;
        }
        if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0B' | '\x0C') {
            if started {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        started = true;
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == 'ß' || ch == 'ẞ' {
            out.push_str("ss");
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Resolves CommonMark backslash escapes, HTML character references, and `U+0000`
/// replacement characters, returning `Cow::Borrowed` when no transformation is needed.
pub(crate) fn unescape_and_decode(src: &str) -> Cow<'_, str> {
    let bytes = src.as_bytes();
    if !bytes.iter().any(|&b| b == b'\\' || b == b'&' || b == 0) {
        return Cow::Borrowed(src);
    }
    let mut out = String::with_capacity(src.len());
    let mut copy_from = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() => {
                out.push_str(&src[copy_from..i]);
                out.push(bytes[i + 1] as char);
                i += 2;
                copy_from = i;
            }
            b'&' => {
                if let Some((decoded, len)) = decode_entity(&src[i..]) {
                    out.push_str(&src[copy_from..i]);
                    decoded.push_to(&mut out);
                    i += len;
                    copy_from = i;
                } else {
                    i += 1;
                }
            }
            0 => {
                out.push_str(&src[copy_from..i]);
                out.push('\u{FFFD}');
                i += 1;
                copy_from = i;
            }
            _ => i += 1,
        }
    }
    if copy_from == 0 {
        return Cow::Borrowed(src);
    }
    out.push_str(&src[copy_from..]);
    Cow::Owned(out)
}

/// Replaces `U+0000` bytes with `U+FFFD`, returning `Cow::Borrowed` when absent.
#[inline]
pub(crate) fn replace_nul(src: &str) -> Cow<'_, str> {
    if !src.as_bytes().contains(&0) {
        return Cow::Borrowed(src);
    }
    Cow::Owned(src.replace('\0', "\u{FFFD}"))
}

/// Returns `true` if byte index `i` is preceded by an odd number of `'\\'` bytes in `bytes`.
#[inline]
pub(crate) fn is_escaped(bytes: &[u8], i: usize) -> bool {
    bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1
}

/// Trims leading and trailing ASCII spaces and tabs from `bytes[start..end]`, returning
/// the narrowed `(start, end)` byte offsets.
#[inline]
pub(crate) fn trim_span(bytes: &[u8], mut start: usize, mut end: usize) -> (usize, usize) {
    while start < end && is_space_or_tab(bytes[start]) {
        start += 1;
    }
    while end > start && is_space_or_tab(bytes[end - 1]) {
        end -= 1;
    }
    (start, end)
}
