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
    is_non_ascii_punctuation(c as u32)
}

fn is_non_ascii_punctuation(cp: u32) -> bool {
    if cp < PUNCT_BLOCK_STARTS[0] || cp > PUNCT_MAX {
        return false;
    }
    // `PUNCT_BLOCK_STARTS` is strictly ascending and `PUNCT_BLOCK_STARTS[0] <= cp`,
    // so `partition_point` is always at least `1`.
    let block = PUNCT_BLOCK_STARTS.partition_point(|&start| start <= cp) - 1;
    let start_off = usize::from(PUNCT_BLOCK_OFFS[block]);
    let end_off = if block + 1 < PUNCT_BLOCK_OFFS.len() {
        usize::from(PUNCT_BLOCK_OFFS[block + 1])
    } else {
        PUNCT_DELTAS.len()
    };
    let Some((span0, mut pos)) = read_uleb(&PUNCT_DELTAS, start_off, end_off) else {
        return false;
    };
    let Some(mut end) = PUNCT_BLOCK_STARTS[block].checked_add(span0) else {
        return false;
    };
    if cp <= end {
        return true;
    }
    while pos < end_off {
        let Some((gap, next)) = read_uleb(&PUNCT_DELTAS, pos, end_off) else {
            return false;
        };
        let Some((span, next)) = read_uleb(&PUNCT_DELTAS, next, end_off) else {
            return false;
        };
        pos = next;
        let Some(start) = end.checked_add(gap) else {
            return false;
        };
        let Some(next_end) = start.checked_add(span) else {
            return false;
        };
        end = next_end;
        if cp <= end {
            return cp >= start;
        }
    }
    false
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

/// 32-entry restarted unsigned LEB128 encoding of the 335 sorted, strictly disjoint inclusive
/// non-ASCII scalar ranges in Unicode 15.1.0 `P` (`Pc`..`Ps`) and `S` (`Sc`..`So`) (CommonMark
/// 0.31.2 §2.1), replacing the uncompressed `2,680 B` `(u32, u32)` slice with `801 B` (`44 + 22
/// + 735 B`). At each block head `i % 32 == 0`, `PUNCT_BLOCK_STARTS[i / 32]` stores `start`,
/// `PUNCT_BLOCK_OFFS[i / 32]` stores the byte offset in `PUNCT_DELTAS`, and `PUNCT_DELTAS` stores
/// `uleb128(end - start)`. Subsequent entries in the block store `uleb128(start - prev_end)`
/// followed by `uleb128(end - start)`.
///
/// Regenerate from sorted `(start, end)` tuples `ranges` (see `REF_PUNCT_RANGES` in
/// `util_fast_tests.rs`) with `python3`: for `i, (s, e)` in `enumerate(ranges)`, append `s` and
/// `len(deltas)` plus `uleb(e - s)` when `i % 32 == 0`, else `uleb(s - prev_end) + uleb(e - s)`.
const PUNCT_BLOCK_SIZE: usize = 32;
const PUNCT_RANGE_COUNT: usize = 335;
const PUNCT_BLOCK_COUNT: usize = PUNCT_RANGE_COUNT.div_ceil(PUNCT_BLOCK_SIZE);
const PUNCT_DELTAS_LEN: usize = 735;
const PUNCT_MAX: u32 = 0x1FBCA;
const PUNCT_FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;
const PUNCT_FNV_PRIME: u64 = 0x0100_0000_01B3;
const PUNCT_FNV1A: u64 = 0xFD88_E5E6_D48C_9FD7;

#[rustfmt::skip]
const PUNCT_BLOCK_STARTS_RAW: [u32; PUNCT_BLOCK_COUNT] = [
    0x00A1, 0x06D4, 0x0F38, 0x1FBD, 0x2B97, 0xA60D,
    0xFE68, 0x110BB, 0x12470, 0x1DA37, 0x1F850,
];

#[rustfmt::skip]
const PUNCT_BLOCK_OFFS_RAW: [u16; PUNCT_BLOCK_COUNT] = [
    0, 66, 135, 205, 271, 342, 412, 485, 557, 632, 704,
];

#[rustfmt::skip]
const PUNCT_DELTAS_RAW: [u8; PUNCT_DELTAS_LEN] = [
    0x08, 0x02, 0x01, 0x02, 0x03, 0x03, 0x00, 0x02, 0x02, 0x03, 0x00, 0x04, 0x00, 0x18, 0x00, 0x20,
    0x00, 0xCB, 0x03, 0x03, 0x0D, 0x0D, 0x06, 0x06, 0x02, 0x00, 0x02, 0x10, 0x76, 0x00, 0x09, 0x00,
    0x06, 0x01, 0x02, 0x00, 0x6F, 0x00, 0x8C, 0x01, 0x00, 0xD8, 0x01, 0x05, 0x2A, 0x01, 0x03, 0x02,
    0x2F, 0x00, 0x02, 0x00, 0x03, 0x00, 0x03, 0x00, 0x2D, 0x01, 0x12, 0x09, 0x0C, 0x00, 0x02, 0x02,
    0x4B, 0x03, 0x00, 0x0A, 0x00, 0x0B, 0x00, 0x14, 0x01, 0x02, 0x0D, 0xE9, 0x01, 0x03, 0x05, 0x01,
    0x31, 0x0E, 0x20, 0x00, 0x2A, 0x00, 0xDC, 0x01, 0x01, 0x0B, 0x00, 0x82, 0x01, 0x01, 0x07, 0x01,
    0x02, 0x00, 0x79, 0x00, 0x7A, 0x01, 0x7F, 0x00, 0x83, 0x01, 0x07, 0x7D, 0x00, 0x08, 0x00, 0x05,
    0x00, 0xCB, 0x01, 0x00, 0x2A, 0x00, 0x7B, 0x00, 0x4B, 0x00, 0x10, 0x00, 0x0B, 0x01, 0xA6, 0x01,
    0x16, 0x03, 0x05, 0x15, 0x00, 0x02, 0x00, 0x00, 0x02, 0x03, 0x48, 0x00, 0x39, 0x07, 0x02, 0x05,
    0x02, 0x0C, 0x70, 0x05, 0x4F, 0x01, 0x5C, 0x00, 0xE5, 0x04, 0x08, 0x28, 0x09, 0x67, 0x00, 0xED,
    0x04, 0x01, 0x2D, 0x01, 0x4F, 0x02, 0x48, 0x01, 0x9E, 0x01, 0x02, 0x02, 0x03, 0x25, 0x0A, 0xB6,
    0x02, 0x00, 0x04, 0x01, 0x99, 0x01, 0x21, 0x1F, 0x01, 0x81, 0x01, 0x06, 0x02, 0x05, 0xAD, 0x01,
    0x10, 0x0A, 0x0A, 0x7E, 0x03, 0x3C, 0x04, 0x3F, 0x01, 0x41, 0x07, 0x0C, 0x00, 0x00, 0x02, 0x02,
    0x0C, 0x02, 0x0E, 0x02, 0x0E, 0x02, 0x0E, 0x01, 0x12, 0x17, 0x09, 0x2E, 0x1C, 0x04, 0x0C, 0x04,
    0x12, 0x20, 0x40, 0x01, 0x02, 0x03, 0x02, 0x01, 0x0B, 0x00, 0x02, 0x02, 0x06, 0x05, 0x02, 0x00,
    0x02, 0x00, 0x02, 0x00, 0x05, 0x00, 0x0C, 0x01, 0x05, 0x04, 0x06, 0x03, 0x02, 0x00, 0x3B, 0x01,
    0x05, 0x96, 0x05, 0x1A, 0x0A, 0x52, 0x4D, 0x17, 0xF5, 0x04, 0x1F, 0xDF, 0x07, 0x03, 0x1F, 0x68,
    0xE6, 0x01, 0x05, 0x0F, 0x03, 0x02, 0x01, 0x71, 0x00, 0x90, 0x01, 0x2E, 0x02, 0x2D, 0x23, 0x19,
    0x02, 0x58, 0x0D, 0xD5, 0x01, 0x1B, 0x0F, 0x02, 0x03, 0x04, 0x18, 0x10, 0x00, 0x06, 0x01, 0x06,
    0x02, 0x5C, 0x01, 0x04, 0x00, 0x5B, 0x00, 0x95, 0x01, 0x01, 0x05, 0x09, 0x21, 0x23, 0x0C, 0x00,
    0x11, 0x1E, 0x0C, 0x1D, 0x09, 0x00, 0x10, 0x1F, 0x0B, 0x26, 0x10, 0xBF, 0x02, 0xC1, 0x33, 0x3F,
    0x91, 0xAD, 0x01, 0x36, 0x38, 0x01, 0x02, 0x64, 0x00, 0x0B, 0x00, 0x74, 0x05, 0x09, 0x16, 0x0A,
    0x01, 0x68, 0x01, 0x9E, 0x01, 0x03, 0x0B, 0x03, 0x3B, 0x03, 0x57, 0x01, 0x29, 0x02, 0x02, 0x00,
    0x32, 0x01, 0x30, 0x00, 0x62, 0x0C, 0x11, 0x01, 0x7D, 0x03, 0x18, 0x02, 0x65, 0x01, 0x11, 0x01,
    0x6A, 0x00, 0x0F, 0x01, 0x80, 0x01, 0x00, 0xBE, 0x9E, 0x01, 0x00, 0x89, 0x01, 0x10, 0xFC, 0x02,
    0x11, 0x80, 0x01, 0x00, 0x2D, 0x03, 0x11, 0x09, 0x17, 0x22, 0x02, 0x12, 0x03, 0x96, 0x01, 0x0E,
    0x0B, 0x06, 0x1B, 0x05, 0x1B, 0x0A, 0x7B, 0x06, 0x02, 0x06, 0x0E, 0x01, 0x83, 0x02, 0x02, 0x35,
    0x08, 0x3A, 0x10, 0x03, 0x02, 0x02, 0x0C, 0x04, 0x00, 0x30, 0x2C, 0xA3, 0x03, 0x00, 0x31, 0x00,
    0x9F, 0x03, 0x00, 0xE8, 0x05, 0x00, 0x20, 0x01, 0xA7, 0x01, 0x00, 0x20, 0x00, 0x91, 0x02, 0x08,
    0x27, 0x00, 0x49, 0x00, 0x28, 0x06, 0x43, 0x06, 0x5A, 0x03, 0x91, 0x06, 0x00, 0xA8, 0x01, 0x04,
    0x2D, 0x03, 0xBE, 0x01, 0x06, 0x01, 0x02, 0x03, 0x7F, 0x03, 0x31, 0x01, 0x50, 0x03, 0x05, 0x00,
    0x0E, 0x00, 0x02, 0x02, 0x59, 0x05, 0x6C, 0x00, 0xA2, 0x03, 0x04, 0x0B, 0x01, 0x02, 0x00, 0x69,
    0x00, 0xFB, 0x01, 0x16, 0x6A, 0x02, 0x1D, 0x0C, 0x4D, 0x00, 0x83, 0x01, 0x03, 0xFC, 0x01, 0x00,
    0x89, 0x02, 0x02, 0x9C, 0x01, 0x00, 0x5D, 0x07, 0x54, 0x02, 0x02, 0x04, 0x5E, 0x09, 0xB8, 0x02,
    0x04, 0x2B, 0x01, 0x86, 0x05, 0x01, 0x4B, 0x0C, 0x86, 0x01, 0x1C, 0x0E, 0x00, 0x04, 0xFD, 0x16,
    0x01, 0xFC, 0x74, 0x01, 0x86, 0x01, 0x00, 0x42, 0x08, 0x05, 0x01, 0xD2, 0x06, 0x03, 0xC8, 0x02,
    0x00, 0xBA, 0x99, 0x01, 0x00, 0x03, 0x00, 0xB1, 0x25, 0x73, 0x3D, 0xF5, 0x01, 0x0B, 0x26, 0x03,
    0x3B, 0x06, 0x02, 0x17, 0x01, 0x08, 0x1D, 0x05, 0x3C, 0x16, 0x41, 0x04, 0x00, 0xBB, 0x01, 0x56,
    0xEB, 0x06, 0x00, 0x1A, 0x00, 0x20, 0x00, 0x1A, 0x00, 0x20, 0x00, 0x1A, 0x00, 0x20, 0x00, 0x1A,
    0x00, 0x20, 0x00, 0x1A, 0x00, 0x3D, 0xFF, 0x03, 0x03, 0x33, 0x07, 0x02, 0x0D, 0x02, 0x06, 0xC4,
    0x0D, 0x00, 0xB0, 0x03, 0x00, 0xDF, 0x0C, 0x01, 0xCD, 0x06, 0x00, 0x04, 0x00, 0x7E, 0x00, 0xC2,
    0x03, 0x01, 0x8F, 0x02, 0x2B, 0x05, 0x63, 0x0D, 0x0E, 0x03, 0x0E, 0x02, 0x0E, 0x02, 0x24, 0x18,
    0xA0, 0x01, 0x39, 0x1C, 0x0E, 0x2B, 0x05, 0x08, 0x08, 0x01, 0x0F, 0x05, 0x9B, 0x01, 0xD7, 0x07,
    0x05, 0x10, 0x04, 0x0C, 0x04, 0x76, 0x05, 0x5E, 0x07, 0x0B, 0x05, 0x00, 0x10, 0x0B, 0x05, 0x37,
    0x09, 0x07, 0x27, 0x09, 0x1D, 0x03, 0x01, 0x4F, 0xD3, 0x02, 0x0D, 0x0D, 0x03, 0x0C, 0x04, 0x08,
    0x08, 0x2D, 0x02, 0x06, 0x09, 0x0D, 0x05, 0x08, 0x08, 0x08, 0x08, 0x92, 0x01, 0x02, 0x36,
];

static PUNCT_BLOCK_STARTS: [u32; PUNCT_BLOCK_COUNT] = PUNCT_BLOCK_STARTS_RAW;
static PUNCT_BLOCK_OFFS: [u16; PUNCT_BLOCK_COUNT] = PUNCT_BLOCK_OFFS_RAW;
static PUNCT_DELTAS: [u8; PUNCT_DELTAS_LEN] = PUNCT_DELTAS_RAW;

/// Decodes an unsigned LEB128 value up to 4 bytes (28 bits; every Unicode scalar delta fits in
/// 21 bits / 3 bytes) from `bytes[pos..limit.min(bytes.len())]`.
#[inline]
const fn read_uleb(bytes: &[u8], mut pos: usize, limit: usize) -> Option<(u32, usize)> {
    let bound = if limit < bytes.len() { limit } else { bytes.len() };
    let mut value = 0u32;
    let mut shift = 0u32;
    while pos < bound && shift < 28 {
        let byte = bytes[pos];
        pos += 1;
        value |= ((byte & 0x7F) as u32) << shift;
        if byte & 0x80 == 0 {
            return Some((value, pos));
        }
        shift += 7;
    }
    None
}

const fn fnv_u32(mut hash: u64, val: u32) -> u64 {
    let bytes = val.to_le_bytes();
    let mut i = 0usize;
    while i < 4 {
        hash = (hash ^ (bytes[i] as u64)).wrapping_mul(PUNCT_FNV_PRIME);
        i += 1;
    }
    hash
}

const fn verify_punct_table(
    starts: &[u32; PUNCT_BLOCK_COUNT],
    offs: &[u16; PUNCT_BLOCK_COUNT],
    deltas: &[u8; PUNCT_DELTAS_LEN],
) {
    let (mut block, mut count, mut expected_off) = (0usize, 0usize, 0usize);
    let (mut prev_end, mut hash) = (0u32, PUNCT_FNV_OFFSET);
    while block < PUNCT_BLOCK_COUNT {
        let start_off = offs[block] as usize;
        let end_off = if block + 1 < PUNCT_BLOCK_COUNT {
            offs[block + 1] as usize
        } else {
            PUNCT_DELTAS_LEN
        };
        assert!(start_off == expected_off && start_off < end_off && end_off <= PUNCT_DELTAS_LEN);
        let Some((span0, mut pos)) = read_uleb(deltas, start_off, end_off) else {
            panic!("truncated punct block head");
        };
        let head = starts[block];
        assert!(head >= 0x80 && (block == 0 || head > prev_end + 1));
        let Some(mut end) = head.checked_add(span0) else {
            panic!("punct block head overflow");
        };
        assert!(end <= PUNCT_MAX && (end < 0xD800 || head > 0xDFFF));
        hash = fnv_u32(fnv_u32(hash, head), end);
        count += 1;
        let mut in_block = 1usize;
        while pos < end_off {
            let Some((gap, next)) = read_uleb(deltas, pos, end_off) else {
                panic!("truncated punct gap");
            };
            let Some((span, next)) = read_uleb(deltas, next, end_off) else {
                panic!("truncated punct span");
            };
            pos = next;
            assert!(gap >= 2);
            let Some(start) = end.checked_add(gap) else {
                panic!("punct gap overflow");
            };
            let Some(next_end) = start.checked_add(span) else {
                panic!("punct span overflow");
            };
            assert!(next_end <= PUNCT_MAX && (next_end < 0xD800 || start > 0xDFFF));
            hash = fnv_u32(fnv_u32(hash, start), next_end);
            end = next_end;
            count += 1;
            in_block += 1;
        }
        let want = if block + 1 < PUNCT_BLOCK_COUNT {
            PUNCT_BLOCK_SIZE
        } else {
            PUNCT_RANGE_COUNT - block * PUNCT_BLOCK_SIZE
        };
        assert!(in_block == want);
        prev_end = end;
        expected_off = end_off;
        block += 1;
    }
    assert!(count == PUNCT_RANGE_COUNT && prev_end == PUNCT_MAX && hash == PUNCT_FNV1A);
}

const _: () = verify_punct_table(&PUNCT_BLOCK_STARTS_RAW, &PUNCT_BLOCK_OFFS_RAW, &PUNCT_DELTAS_RAW);

#[cfg(test)]
#[path = "util_fast_tests.rs"]
mod util_fast_tests;
