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
        } else {
            push_case_folded(ch, &mut out);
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

/// Appends the Unicode full case folding (CaseFolding.txt status `C` + `F`) of a
/// non-ASCII scalar value `ch` to `out` (matching CommonMark §4.7 and `unicase`).
fn push_case_folded(ch: char, out: &mut String) {
    match ch {
        // Cherokee folds to uppercase in Unicode CaseFolding.txt.
        '\u{13A0}'..='\u{13F5}' => out.push(ch),
        '\u{13F8}'..='\u{13FD}' => {
            if let Some(c) = char::from_u32(ch as u32 - 0x08) {
                out.push(c);
            }
        }
        '\u{AB70}'..='\u{ABBF}' => {
            if let Some(c) = char::from_u32(ch as u32 - 0x97D0) {
                out.push(c);
            }
        }
        // Greek ypogegrammeni / prosgegrammeni blocks fold to base + small iota.
        '\u{1F80}'..='\u{1F8F}' => push_with_iota(0x1F00 | (ch as u32 & 7), out),
        '\u{1F90}'..='\u{1F9F}' => push_with_iota(0x1F20 | (ch as u32 & 7), out),
        '\u{1FA0}'..='\u{1FAF}' => push_with_iota(0x1F60 | (ch as u32 & 7), out),
        // Contiguous bicameral blocks added in Unicode 16–18 (independent of std Unicode version).
        '\u{10D50}'..='\u{10D65}' => {
            if let Some(c) = char::from_u32(ch as u32 + 0x20) {
                out.push(c);
            }
        }
        '\u{16EA0}'..='\u{16EB8}' => {
            if let Some(c) = char::from_u32(ch as u32 + 0x1B) {
                out.push(c);
            }
        }
        '\u{00B5}' => out.push('\u{03BC}'),
        '\u{00DF}' | '\u{1E9E}' | '\u{1DF95}' => out.push_str("ss"),
        '\u{0130}' => out.push_str("i\u{0307}"),
        '\u{0149}' => out.push_str("\u{02BC}n"),
        '\u{017F}' => out.push('s'),
        '\u{01F0}' => out.push_str("j\u{030C}"),
        '\u{0345}' | '\u{1FBE}' => out.push('\u{03B9}'),
        '\u{0390}' | '\u{1FD3}' => out.push_str("\u{03B9}\u{0308}\u{0301}"),
        '\u{03B0}' | '\u{1FE3}' => out.push_str("\u{03C5}\u{0308}\u{0301}"),
        '\u{03C2}' => out.push('\u{03C3}'),
        '\u{03D0}' => out.push('\u{03B2}'),
        '\u{03D1}' => out.push('\u{03B8}'),
        '\u{03D5}' => out.push('\u{03C6}'),
        '\u{03D6}' => out.push('\u{03C0}'),
        '\u{03F0}' => out.push('\u{03BA}'),
        '\u{03F1}' => out.push('\u{03C1}'),
        '\u{03F5}' => out.push('\u{03B5}'),
        '\u{0587}' => out.push_str("\u{0565}\u{0582}"),
        '\u{1C80}' => out.push('\u{0432}'),
        '\u{1C81}' => out.push('\u{0434}'),
        '\u{1C82}' => out.push('\u{043E}'),
        '\u{1C83}' => out.push('\u{0441}'),
        '\u{1C84}' | '\u{1C85}' => out.push('\u{0442}'),
        '\u{1C86}' => out.push('\u{044A}'),
        '\u{1C87}' => out.push('\u{0463}'),
        '\u{1C88}' => out.push('\u{A64B}'),
        '\u{1C89}' => out.push('\u{1C8A}'),
        '\u{1E96}' => out.push_str("h\u{0331}"),
        '\u{1E97}' => out.push_str("t\u{0308}"),
        '\u{1E98}' => out.push_str("w\u{030A}"),
        '\u{1E99}' => out.push_str("y\u{030A}"),
        '\u{1E9A}' => out.push_str("a\u{02BE}"),
        '\u{1E9B}' => out.push('\u{1E61}'),
        '\u{1F50}' => out.push_str("\u{03C5}\u{0313}"),
        '\u{1F52}' => out.push_str("\u{03C5}\u{0313}\u{0300}"),
        '\u{1F54}' => out.push_str("\u{03C5}\u{0313}\u{0301}"),
        '\u{1F56}' => out.push_str("\u{03C5}\u{0313}\u{0342}"),
        '\u{1FB2}' => out.push_str("\u{1F70}\u{03B9}"),
        '\u{1FB3}' | '\u{1FBC}' => out.push_str("\u{03B1}\u{03B9}"),
        '\u{1FB4}' => out.push_str("\u{03AC}\u{03B9}"),
        '\u{1FB6}' => out.push_str("\u{03B1}\u{0342}"),
        '\u{1FB7}' => out.push_str("\u{03B1}\u{0342}\u{03B9}"),
        '\u{1FC2}' => out.push_str("\u{1F74}\u{03B9}"),
        '\u{1FC3}' | '\u{1FCC}' => out.push_str("\u{03B7}\u{03B9}"),
        '\u{1FC4}' => out.push_str("\u{03AE}\u{03B9}"),
        '\u{1FC6}' => out.push_str("\u{03B7}\u{0342}"),
        '\u{1FC7}' => out.push_str("\u{03B7}\u{0342}\u{03B9}"),
        '\u{1FD2}' => out.push_str("\u{03B9}\u{0308}\u{0300}"),
        '\u{1FD6}' => out.push_str("\u{03B9}\u{0342}"),
        '\u{1FD7}' => out.push_str("\u{03B9}\u{0308}\u{0342}"),
        '\u{1FE2}' => out.push_str("\u{03C5}\u{0308}\u{0300}"),
        '\u{1FE4}' => out.push_str("\u{03C1}\u{0313}"),
        '\u{1FE6}' => out.push_str("\u{03C5}\u{0342}"),
        '\u{1FE7}' => out.push_str("\u{03C5}\u{0308}\u{0342}"),
        '\u{1FF2}' => out.push_str("\u{1F7C}\u{03B9}"),
        '\u{1FF3}' | '\u{1FFC}' => out.push_str("\u{03C9}\u{03B9}"),
        '\u{1FF4}' => out.push_str("\u{03CE}\u{03B9}"),
        '\u{1FF6}' => out.push_str("\u{03C9}\u{0342}"),
        '\u{1FF7}' => out.push_str("\u{03C9}\u{0342}\u{03B9}"),
        '\u{A7CB}' => out.push('\u{0264}'),
        '\u{A7CC}' => out.push('\u{A7CD}'),
        '\u{A7CE}' => out.push('\u{A7CF}'),
        '\u{A7D2}' => out.push('\u{A7D3}'),
        '\u{A7D4}' => out.push('\u{A7D5}'),
        '\u{A7DA}' => out.push('\u{A7DB}'),
        '\u{A7DC}' => out.push('\u{019B}'),
        '\u{A7DD}' => out.push('\u{0277}'),
        '\u{A7E2}' => out.push('\u{027C}'),
        '\u{AB6C}' => out.push('\u{AB4B}'),
        '\u{AB6D}' => out.push('\u{AB4C}'),
        '\u{FB00}' => out.push_str("ff"),
        '\u{FB01}' => out.push_str("fi"),
        '\u{FB02}' => out.push_str("fl"),
        '\u{FB03}' => out.push_str("ffi"),
        '\u{FB04}' => out.push_str("ffl"),
        '\u{FB05}' | '\u{FB06}' => out.push_str("st"),
        '\u{FB13}' => out.push_str("\u{0574}\u{0576}"),
        '\u{FB14}' => out.push_str("\u{0574}\u{0565}"),
        '\u{FB15}' => out.push_str("\u{0574}\u{056B}"),
        '\u{FB16}' => out.push_str("\u{057E}\u{0576}"),
        '\u{FB17}' => out.push_str("\u{0574}\u{056D}"),
        '\u{1DF40}' => out.push('\u{1DF41}'),
        '\u{1DF48}' => out.push('\u{1DF49}'),
        '\u{1DF4A}' => out.push('\u{1DF4B}'),
        '\u{1DF4D}' => out.push('\u{1DF4E}'),
        '\u{1DF51}' => out.push('\u{1DF52}'),
        '\u{1DF68}' => out.push('\u{1DF69}'),
        '\u{1DF6A}' => out.push('\u{1DF6B}'),
        '\u{1DF6C}' => out.push('\u{1DF6D}'),
        '\u{1DF6E}' => out.push('\u{1DF6F}'),
        '\u{1DF72}' => out.push('\u{1DF73}'),
        '\u{1DF74}' => out.push('\u{1DF75}'),
        '\u{1DF76}' => out.push('\u{1DF77}'),
        '\u{1DF78}' => out.push('\u{1DF79}'),
        '\u{1DF7A}' => out.push('\u{1DF7B}'),
        '\u{1DF7C}' => out.push('\u{1DF7D}'),
        '\u{1DF7E}' => out.push('\u{1DF7F}'),
        _ => {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
}

#[inline]
fn push_with_iota(base: u32, out: &mut String) {
    if let Some(c) = char::from_u32(base) {
        out.push(c);
    }
    out.push('\u{03B9}');
}
