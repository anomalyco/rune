//! Monospace terminal/grid display width helpers derived from UAX #11 `East_Asian_Width`,
//! `General_Category`, emoji presentation properties, and UAX #29 grapheme clusters.

use crate::{EastAsianWidth, GeneralCategory, graphemes, lookup};

/// Returns the display width of `ch` in monospace cells using standard (non-CJK) width for
/// `East_Asian_Width::Ambiguous` characters (`1`), or `None` for non-NUL control characters.
#[inline]
pub const fn char_width(ch: char) -> Option<usize> {
    char_width_inner(ch, false)
}

/// Returns the display width of `ch` in monospace cells, treating `East_Asian_Width::Ambiguous`
/// characters as wide (`2`), or `None` for non-NUL control characters.
#[inline]
pub const fn char_width_cjk(ch: char) -> Option<usize> {
    char_width_inner(ch, true)
}

#[inline]
const fn char_width_inner(ch: char, cjk: bool) -> Option<usize> {
    let cp = ch as u32;
    if cp == 0 {
        return Some(0);
    }
    if cp < 0x20 || (cp >= 0x7F && cp <= 0x9F) {
        return None;
    }
    if cp < 0x7F {
        return Some(1);
    }
    // Hangul Jamo medial vowels and final consonants combine onto the leading consonant.
    if (cp >= 0x1160 && cp <= 0x11FF) || (cp >= 0xD7B0 && cp <= 0xD7FF) || cp == 0x00AD {
        return Some(0);
    }
    let props = lookup(ch);
    if props.is_variation_selector() {
        return Some(0);
    }
    match props.general_category() {
        GeneralCategory::Control => return None,
        GeneralCategory::NonspacingMark
        | GeneralCategory::EnclosingMark
        | GeneralCategory::Format => return Some(0),
        _ => {}
    }
    if props.is_emoji_presentation() {
        return Some(2);
    }
    match props.east_asian_width() {
        EastAsianWidth::Fullwidth | EastAsianWidth::Wide => Some(2),
        EastAsianWidth::Ambiguous => {
            if cjk {
                Some(2)
            } else {
                Some(1)
            }
        }
        EastAsianWidth::Neutral | EastAsianWidth::Halfwidth | EastAsianWidth::Narrow => Some(1),
    }
}

/// Returns the display width of `s` in monospace cells (non-CJK context), treating control
/// characters as width `0` and collapsing ZWJ/variation-selector/flag grapheme clusters.
pub fn str_width(s: &str) -> usize {
    str_width_inner(s, false)
}

/// Returns the display width of `s` in monospace cells (CJK context, where ambiguous-width
/// characters occupy `2` cells), treating control characters as width `0`.
pub fn str_width_cjk(s: &str) -> usize {
    str_width_inner(s, true)
}

fn str_width_inner(s: &str, cjk: bool) -> usize {
    if s.is_ascii() {
        let mut total = 0usize;
        for &b in s.as_bytes() {
            if (0x20..0x7F).contains(&b) {
                total += 1;
            }
        }
        return total;
    }
    let mut total = 0usize;
    for g in graphemes(s) {
        total += grapheme_width(g, cjk);
    }
    total
}

fn grapheme_width(g: &str, cjk: bool) -> usize {
    let mut chars = g.chars();
    let Some(first) = chars.next() else {
        return 0;
    };
    if chars.as_str().is_empty() {
        return char_width_inner(first, cjk).unwrap_or(0);
    }
    let first_props = lookup(first);
    if first_props.is_regional_indicator() {
        return if chars.any(|c| lookup(c).is_regional_indicator()) {
            2
        } else {
            1
        };
    }
    let mut has_vs16 = false;
    let mut has_vs15 = false;
    let mut has_zwj = false;
    let mut sum = char_width_inner(first, cjk).unwrap_or(0);
    for ch in chars {
        match ch {
            '\u{FE0F}' => has_vs16 = true,
            '\u{FE0E}' => has_vs15 = true,
            '\u{200D}' => {
                has_zwj = true;
                break;
            }
            _ => {
                if !lookup(ch).is_emoji_modifier() {
                    sum += char_width_inner(ch, cjk).unwrap_or(0);
                }
            }
        }
    }
    if has_zwj && (first_props.is_emoji() || first_props.is_extended_pictographic()) {
        return 2;
    }
    if has_vs16 && (first_props.is_emoji() || first_props.is_extended_pictographic()) {
        return 2;
    }
    if has_vs15 && first_props.is_emoji() {
        return 1;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_control_combining_and_cjk_widths() {
        assert_eq!(char_width('\0'), Some(0));
        assert_eq!(char_width('\n'), None);
        assert_eq!(char_width('\x7f'), None);
        assert_eq!(char_width('a'), Some(1));
        assert_eq!(char_width('\u{0301}'), Some(0));
        assert_eq!(char_width('中'), Some(2));
        assert_eq!(char_width('Ａ'), Some(2));
        assert_eq!(char_width('α'), Some(1));
        assert_eq!(char_width_cjk('α'), Some(2));
        assert_eq!(str_width("hello"), 5);
        assert_eq!(str_width("a\nb"), 2);
        assert_eq!(str_width("e\u{0301}"), 1);
        assert_eq!(str_width("中文"), 4);
        assert_eq!(str_width("👩‍👩‍👧‍👦"), 2);
        assert_eq!(str_width("🇺🇸"), 2);
        assert_eq!(str_width("❤\u{FE0F}"), 2);
        assert_eq!(str_width_cjk("αβ"), 4);
    }
}