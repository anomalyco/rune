//! Shared character-classification, indentation, label-normalization, and unescaping helpers.

use alloc::borrow::Cow;
use alloc::string::String;
use core::cmp::Ordering;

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

/// Repeated `0x01` byte lane multiplier for 8-byte SWAR scans.
pub(crate) const SWAR_LO: u64 = 0x0101_0101_0101_0101;
/// Repeated `0x80` high-bit lane mask for 8-byte SWAR scans.
pub(crate) const SWAR_HI: u64 = 0x8080_8080_8080_8080;
/// Repeated `0x7F` low-7-bit lane mask for 8-byte SWAR scans.
pub(crate) const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
/// Repeated ASCII space (`0x20`) word for 8-byte SWAR scans.
pub(crate) const SWAR_SPACE: u64 = 0x2020_2020_2020_2020;

/// Sets bit 7 of each byte lane iff that lane equals `b` (no cross-lane carry).
#[inline]
pub(crate) const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Returns the offset of the first `needle` byte in `bytes`, using 8-byte carry-free SWAR chunks.
#[inline]
pub(crate) fn find_byte(bytes: &[u8], needle: u8) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = eq_byte(u64::from_le_bytes(*chunk), needle);
        if mask != 0 {
            return Some(idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    let base = chunks.len() * 8;
    tail.iter().position(|&b| b == needle).map(|lane| base + lane)
}

/// Returns the offset of the first `a` or `b` byte in `bytes`, using 8-byte carry-free SWAR chunks.
#[inline]
pub(crate) fn find_byte2(bytes: &[u8], a: u8, b: u8) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mask = eq_byte(w, a) | eq_byte(w, b);
        if mask != 0 {
            return Some(idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    let base = chunks.len() * 8;
    tail.iter().position(|&byte| byte == a || byte == b).map(|lane| base + lane)
}

/// Returns the offset of the first `\n` or `\r` byte in `bytes`, or `bytes.len()` when absent.
#[inline]
pub(crate) fn find_line_ending(bytes: &[u8]) -> usize {
    find_byte2(bytes, b'\n', b'\r').unwrap_or(bytes.len())
}

/// Returns `true` if `s` consists solely of spaces and tabs.
#[inline]
pub(crate) fn is_blank_slice(s: &[u8]) -> bool {
    let (chunks, tail) = s.as_chunks::<8>();
    for chunk in chunks {
        let w = u64::from_ne_bytes(*chunk);
        if w != SWAR_SPACE && (eq_byte(w, b' ') | eq_byte(w, b'\t')) != SWAR_HI {
            return false;
        }
    }
    tail.iter().all(|&b| is_space_or_tab(b))
}

/// Returns the next 4-column tab stop strictly after `col`.
#[inline]
pub(crate) const fn tab_stop(col: usize) -> usize {
    (col & !3).saturating_add(4)
}

/// Returns `true` if `c` is Unicode whitespace per CommonMark 0.31.2 §2.1: any character
/// in the Unicode `Zs` general category, plus tab (`U+0009`), line feed (`U+000A`), form
/// feed (`U+000C`), and carriage return (`U+000D`).
///
/// Unlike [`char::is_whitespace`], this excludes `U+000B`, `U+0085`, `U+2028` (`Zl`), and
/// `U+2029` (`Zp`).
#[inline]
pub(crate) const fn is_unicode_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\x0C'
            | '\r'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
    )
}

/// Returns `true` if `c` is Unicode punctuation per CommonMark 0.31.2 §2.1: any ASCII
/// punctuation character or any character in the Unicode `P` (`Pc`..`Ps`) or `S`
/// (`Sc`..`So`) general categories (Unicode 15.1.0).
#[inline]
pub(crate) fn is_unicode_punctuation(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_punctuation();
    }
    let cp = c as u32;
    UNICODE_PUNCT_RANGES
        .binary_search_by(|&(start, end)| {
            if cp < start {
                Ordering::Greater
            } else if cp > end {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

/// Returns `true` if `c` is CJK or fullwidth closing/separating punctuation after which
/// `*` and `~` emphasis runs may close directly before non-whitespace text without a space.
#[inline]
pub(crate) const fn is_cjk_close_punctuation(c: char) -> bool {
    matches!(
        c,
        '\u{3001}' // 、
            | '\u{3002}' // 。
            | '\u{3009}' // 〉
            | '\u{300B}' // 》
            | '\u{300D}' // 」
            | '\u{300F}' // 』
            | '\u{3011}' // 】
            | '\u{3015}' // 〕
            | '\u{3017}' // 〗
            | '\u{3019}' // 〙
            | '\u{301B}' // 〛
            | '\u{301C}' // 〜
            | '\u{301E}' // 〞
            | '\u{301F}' // 〟
            | '\u{3030}' // 〰
            | '\u{30FB}' // ・
            | '\u{FF01}' // ！
            | '\u{FF05}' // ％
            | '\u{FF09}' // ）
            | '\u{FF0C}' // ，
            | '\u{FF0E}' // ．
            | '\u{FF1A}' // ：
            | '\u{FF1B}' // ；
            | '\u{FF1E}' // ＞
            | '\u{FF1F}' // ？
            | '\u{FF3D}' // ］
            | '\u{FF5D}' // ｝
            | '\u{FF5E}' // ～
            | '\u{FF60}' // ｠
            | '\u{FF61}' // ｡
            | '\u{FF63}'..='\u{FF65}' // ｣､･
    )
}

/// Returns `true` if `c` is a CJK ideograph, Kana, Hangul, or Bopomofo character.
#[inline]
pub(crate) const fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF
            | 0x3005..=0x3007
            | 0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0x3100..=0x312F
            | 0x3130..=0x318F
            | 0x31A0..=0x31BF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF66..=0xFF9F
            | 0x20000..=0x323AF
    )
}

/// Normalizes a CommonMark §4.7 link label into `out`, reusing its capacity.
/// Returns `false` (leaving `out` empty) when empty, blank, or over [`MAX_LABEL_CHARS`] chars.
pub(crate) fn normalize_label_into(raw: &str, out: &mut String) -> bool {
    out.clear();
    if raw.len() > MAX_LABEL_CHARS * 4 {
        return false;
    }
    if out.capacity() < raw.len() {
        out.reserve(raw.len());
    }
    let mut char_count = 0usize;
    let mut pending_space = false;
    let mut started = false;
    for ch in raw.chars() {
        char_count += 1;
        if char_count > MAX_LABEL_CHARS {
            out.clear();
            return false;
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
            push_case_folded(ch, out);
        }
    }
    !out.is_empty()
}

/// Normalizes a CommonMark §4.7 link label: trims ASCII whitespace, collapses internal
/// whitespace runs to a single `' '`, checks the 999-character bound and non-emptiness,
/// and applies Unicode case folding.
pub(crate) fn normalize_label(raw: &str) -> Option<String> {
    let mut out = String::new();
    normalize_label_into(raw, &mut out).then_some(out)
}

/// Returns the offset of the first `\`, `&`, or `0` byte in `bytes`, or `bytes.len()` when absent.
#[inline]
pub(crate) fn find_unescape_trigger(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mask = eq_byte(w, b'\\') | eq_byte(w, b'&') | eq_byte(w, 0);
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b == b'\\' || b == b'&' || b == 0 {
            return base + idx;
        }
    }
    bytes.len()
}

/// Resolves CommonMark backslash escapes, HTML character references, and `U+0000`
/// replacement characters, returning `Cow::Borrowed` when no transformation is needed.
pub(crate) fn unescape_and_decode(src: &str) -> Cow<'_, str> {
    let bytes = src.as_bytes();
    let first = find_unescape_trigger(bytes);
    if first == bytes.len() {
        return Cow::Borrowed(src);
    }
    let mut out = String::with_capacity(src.len());
    let mut copy_from = 0usize;
    let mut i = first;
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
        i += find_unescape_trigger(&bytes[i..]);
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

/// Sorted, strictly disjoint inclusive ranges of non-ASCII scalar values in the Unicode
/// 15.1.0 `P` (`Pc`, `Pd`, `Pe`, `Pf`, `Pi`, `Po`, `Ps`) and `S` (`Sc`, `Sk`, `Sm`, `So`)
/// general categories (CommonMark 0.31.2 §2.1).
#[rustfmt::skip]
const UNICODE_PUNCT_RANGES: &[(u32, u32)] = &[
    (0x00A1, 0x00A9), (0x00AB, 0x00AC), (0x00AE, 0x00B1), (0x00B4, 0x00B4),
    (0x00B6, 0x00B8), (0x00BB, 0x00BB), (0x00BF, 0x00BF), (0x00D7, 0x00D7),
    (0x00F7, 0x00F7), (0x02C2, 0x02C5), (0x02D2, 0x02DF), (0x02E5, 0x02EB),
    (0x02ED, 0x02ED), (0x02EF, 0x02FF), (0x0375, 0x0375), (0x037E, 0x037E),
    (0x0384, 0x0385), (0x0387, 0x0387), (0x03F6, 0x03F6), (0x0482, 0x0482),
    (0x055A, 0x055F), (0x0589, 0x058A), (0x058D, 0x058F), (0x05BE, 0x05BE),
    (0x05C0, 0x05C0), (0x05C3, 0x05C3), (0x05C6, 0x05C6), (0x05F3, 0x05F4),
    (0x0606, 0x060F), (0x061B, 0x061B), (0x061D, 0x061F), (0x066A, 0x066D),
    (0x06D4, 0x06D4), (0x06DE, 0x06DE), (0x06E9, 0x06E9), (0x06FD, 0x06FE),
    (0x0700, 0x070D), (0x07F6, 0x07F9), (0x07FE, 0x07FF), (0x0830, 0x083E),
    (0x085E, 0x085E), (0x0888, 0x0888), (0x0964, 0x0965), (0x0970, 0x0970),
    (0x09F2, 0x09F3), (0x09FA, 0x09FB), (0x09FD, 0x09FD), (0x0A76, 0x0A76),
    (0x0AF0, 0x0AF1), (0x0B70, 0x0B70), (0x0BF3, 0x0BFA), (0x0C77, 0x0C77),
    (0x0C7F, 0x0C7F), (0x0C84, 0x0C84), (0x0D4F, 0x0D4F), (0x0D79, 0x0D79),
    (0x0DF4, 0x0DF4), (0x0E3F, 0x0E3F), (0x0E4F, 0x0E4F), (0x0E5A, 0x0E5B),
    (0x0F01, 0x0F17), (0x0F1A, 0x0F1F), (0x0F34, 0x0F34), (0x0F36, 0x0F36),
    (0x0F38, 0x0F38), (0x0F3A, 0x0F3D), (0x0F85, 0x0F85), (0x0FBE, 0x0FC5),
    (0x0FC7, 0x0FCC), (0x0FCE, 0x0FDA), (0x104A, 0x104F), (0x109E, 0x109F),
    (0x10FB, 0x10FB), (0x1360, 0x1368), (0x1390, 0x1399), (0x1400, 0x1400),
    (0x166D, 0x166E), (0x169B, 0x169C), (0x16EB, 0x16ED), (0x1735, 0x1736),
    (0x17D4, 0x17D6), (0x17D8, 0x17DB), (0x1800, 0x180A), (0x1940, 0x1940),
    (0x1944, 0x1945), (0x19DE, 0x19FF), (0x1A1E, 0x1A1F), (0x1AA0, 0x1AA6),
    (0x1AA8, 0x1AAD), (0x1B5A, 0x1B6A), (0x1B74, 0x1B7E), (0x1BFC, 0x1BFF),
    (0x1C3B, 0x1C3F), (0x1C7E, 0x1C7F), (0x1CC0, 0x1CC7), (0x1CD3, 0x1CD3),
    (0x1FBD, 0x1FBD), (0x1FBF, 0x1FC1), (0x1FCD, 0x1FCF), (0x1FDD, 0x1FDF),
    (0x1FED, 0x1FEF), (0x1FFD, 0x1FFE), (0x2010, 0x2027), (0x2030, 0x205E),
    (0x207A, 0x207E), (0x208A, 0x208E), (0x20A0, 0x20C0), (0x2100, 0x2101),
    (0x2103, 0x2106), (0x2108, 0x2109), (0x2114, 0x2114), (0x2116, 0x2118),
    (0x211E, 0x2123), (0x2125, 0x2125), (0x2127, 0x2127), (0x2129, 0x2129),
    (0x212E, 0x212E), (0x213A, 0x213B), (0x2140, 0x2144), (0x214A, 0x214D),
    (0x214F, 0x214F), (0x218A, 0x218B), (0x2190, 0x2426), (0x2440, 0x244A),
    (0x249C, 0x24E9), (0x2500, 0x2775), (0x2794, 0x2B73), (0x2B76, 0x2B95),
    (0x2B97, 0x2BFF), (0x2CE5, 0x2CEA), (0x2CF9, 0x2CFC), (0x2CFE, 0x2CFF),
    (0x2D70, 0x2D70), (0x2E00, 0x2E2E), (0x2E30, 0x2E5D), (0x2E80, 0x2E99),
    (0x2E9B, 0x2EF3), (0x2F00, 0x2FD5), (0x2FF0, 0x2FFF), (0x3001, 0x3004),
    (0x3008, 0x3020), (0x3030, 0x3030), (0x3036, 0x3037), (0x303D, 0x303F),
    (0x309B, 0x309C), (0x30A0, 0x30A0), (0x30FB, 0x30FB), (0x3190, 0x3191),
    (0x3196, 0x319F), (0x31C0, 0x31E3), (0x31EF, 0x31EF), (0x3200, 0x321E),
    (0x322A, 0x3247), (0x3250, 0x3250), (0x3260, 0x327F), (0x328A, 0x32B0),
    (0x32C0, 0x33FF), (0x4DC0, 0x4DFF), (0xA490, 0xA4C6), (0xA4FE, 0xA4FF),
    (0xA60D, 0xA60F), (0xA673, 0xA673), (0xA67E, 0xA67E), (0xA6F2, 0xA6F7),
    (0xA700, 0xA716), (0xA720, 0xA721), (0xA789, 0xA78A), (0xA828, 0xA82B),
    (0xA836, 0xA839), (0xA874, 0xA877), (0xA8CE, 0xA8CF), (0xA8F8, 0xA8FA),
    (0xA8FC, 0xA8FC), (0xA92E, 0xA92F), (0xA95F, 0xA95F), (0xA9C1, 0xA9CD),
    (0xA9DE, 0xA9DF), (0xAA5C, 0xAA5F), (0xAA77, 0xAA79), (0xAADE, 0xAADF),
    (0xAAF0, 0xAAF1), (0xAB5B, 0xAB5B), (0xAB6A, 0xAB6B), (0xABEB, 0xABEB),
    (0xFB29, 0xFB29), (0xFBB2, 0xFBC2), (0xFD3E, 0xFD4F), (0xFDCF, 0xFDCF),
    (0xFDFC, 0xFDFF), (0xFE10, 0xFE19), (0xFE30, 0xFE52), (0xFE54, 0xFE66),
    (0xFE68, 0xFE6B), (0xFF01, 0xFF0F), (0xFF1A, 0xFF20), (0xFF3B, 0xFF40),
    (0xFF5B, 0xFF65), (0xFFE0, 0xFFE6), (0xFFE8, 0xFFEE), (0xFFFC, 0xFFFD),
    (0x10100, 0x10102), (0x10137, 0x1013F), (0x10179, 0x10189), (0x1018C, 0x1018E),
    (0x10190, 0x1019C), (0x101A0, 0x101A0), (0x101D0, 0x101FC), (0x1039F, 0x1039F),
    (0x103D0, 0x103D0), (0x1056F, 0x1056F), (0x10857, 0x10857), (0x10877, 0x10878),
    (0x1091F, 0x1091F), (0x1093F, 0x1093F), (0x10A50, 0x10A58), (0x10A7F, 0x10A7F),
    (0x10AC8, 0x10AC8), (0x10AF0, 0x10AF6), (0x10B39, 0x10B3F), (0x10B99, 0x10B9C),
    (0x10EAD, 0x10EAD), (0x10F55, 0x10F59), (0x10F86, 0x10F89), (0x11047, 0x1104D),
    (0x110BB, 0x110BC), (0x110BE, 0x110C1), (0x11140, 0x11143), (0x11174, 0x11175),
    (0x111C5, 0x111C8), (0x111CD, 0x111CD), (0x111DB, 0x111DB), (0x111DD, 0x111DF),
    (0x11238, 0x1123D), (0x112A9, 0x112A9), (0x1144B, 0x1144F), (0x1145A, 0x1145B),
    (0x1145D, 0x1145D), (0x114C6, 0x114C6), (0x115C1, 0x115D7), (0x11641, 0x11643),
    (0x11660, 0x1166C), (0x116B9, 0x116B9), (0x1173C, 0x1173F), (0x1183B, 0x1183B),
    (0x11944, 0x11946), (0x119E2, 0x119E2), (0x11A3F, 0x11A46), (0x11A9A, 0x11A9C),
    (0x11A9E, 0x11AA2), (0x11B00, 0x11B09), (0x11C41, 0x11C45), (0x11C70, 0x11C71),
    (0x11EF7, 0x11EF8), (0x11F43, 0x11F4F), (0x11FD5, 0x11FF1), (0x11FFF, 0x11FFF),
    (0x12470, 0x12474), (0x12FF1, 0x12FF2), (0x16A6E, 0x16A6F), (0x16AF5, 0x16AF5),
    (0x16B37, 0x16B3F), (0x16B44, 0x16B45), (0x16E97, 0x16E9A), (0x16FE2, 0x16FE2),
    (0x1BC9C, 0x1BC9C), (0x1BC9F, 0x1BC9F), (0x1CF50, 0x1CFC3), (0x1D000, 0x1D0F5),
    (0x1D100, 0x1D126), (0x1D129, 0x1D164), (0x1D16A, 0x1D16C), (0x1D183, 0x1D184),
    (0x1D18C, 0x1D1A9), (0x1D1AE, 0x1D1EA), (0x1D200, 0x1D241), (0x1D245, 0x1D245),
    (0x1D300, 0x1D356), (0x1D6C1, 0x1D6C1), (0x1D6DB, 0x1D6DB), (0x1D6FB, 0x1D6FB),
    (0x1D715, 0x1D715), (0x1D735, 0x1D735), (0x1D74F, 0x1D74F), (0x1D76F, 0x1D76F),
    (0x1D789, 0x1D789), (0x1D7A9, 0x1D7A9), (0x1D7C3, 0x1D7C3), (0x1D800, 0x1D9FF),
    (0x1DA37, 0x1DA3A), (0x1DA6D, 0x1DA74), (0x1DA76, 0x1DA83), (0x1DA85, 0x1DA8B),
    (0x1E14F, 0x1E14F), (0x1E2FF, 0x1E2FF), (0x1E95E, 0x1E95F), (0x1ECAC, 0x1ECAC),
    (0x1ECB0, 0x1ECB0), (0x1ED2E, 0x1ED2E), (0x1EEF0, 0x1EEF1), (0x1F000, 0x1F02B),
    (0x1F030, 0x1F093), (0x1F0A0, 0x1F0AE), (0x1F0B1, 0x1F0BF), (0x1F0C1, 0x1F0CF),
    (0x1F0D1, 0x1F0F5), (0x1F10D, 0x1F1AD), (0x1F1E6, 0x1F202), (0x1F210, 0x1F23B),
    (0x1F240, 0x1F248), (0x1F250, 0x1F251), (0x1F260, 0x1F265), (0x1F300, 0x1F6D7),
    (0x1F6DC, 0x1F6EC), (0x1F6F0, 0x1F6FC), (0x1F700, 0x1F776), (0x1F77B, 0x1F7D9),
    (0x1F7E0, 0x1F7EB), (0x1F7F0, 0x1F7F0), (0x1F800, 0x1F80B), (0x1F810, 0x1F847),
    (0x1F850, 0x1F859), (0x1F860, 0x1F887), (0x1F890, 0x1F8AD), (0x1F8B0, 0x1F8B1),
    (0x1F900, 0x1FA53), (0x1FA60, 0x1FA6D), (0x1FA70, 0x1FA7C), (0x1FA80, 0x1FA88),
    (0x1FA90, 0x1FABD), (0x1FABF, 0x1FAC5), (0x1FACE, 0x1FADB), (0x1FAE0, 0x1FAE8),
    (0x1FAF0, 0x1FAF8), (0x1FB00, 0x1FB92), (0x1FB94, 0x1FBCA),
];
