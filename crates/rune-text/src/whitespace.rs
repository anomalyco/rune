//! Single-line whitespace collapsing (`collapse_whitespace`, `collapse_whitespace_owned`).

use std::borrow::Cow;

use icu_properties::CodePointMapData;
use icu_properties::props::GeneralCategory;

#[cfg(test)]
#[path = "whitespace_tests.rs"]
mod tests;

/// State of a pending collapsible-whitespace run scanned since start-of-string or the last kept
/// character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WsRun {
    None,
    Pending {
        /// `true` when the final character in this run can serve as a UAX #29 grapheme base for an
        /// immediately following combining mark (a non-control, non-line-separator space).
        last_is_base: bool,
    },
}

/// Returns `true` for ASCII whitespace in Unicode `White_Space`, including vertical tab (`0x0B`),
/// which [`u8::is_ascii_whitespace`] omits.
#[inline]
const fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t'..=b'\r')
}

/// Returns `true` for Unicode `White_Space` characters that collapse to a single ASCII space.
///
/// Matches `char::is_whitespace` (Unicode `White_Space`) excluding non-breaking and fixed-width
/// tabular spaces (`U+00A0` NO-BREAK SPACE, `U+2007` FIGURE SPACE, `U+202F` NARROW NO-BREAK
/// SPACE). Unlike CSS Text Module Level 3 (which collapses only ASCII spaces, tabs, and segment
/// breaks), this also collapses breaking Unicode spaces such as `U+2003` and `U+3000`; unlike
/// `str::split_whitespace`, it preserves `U+00A0`, `U+2007`, and `U+202F`. Zero-width format
/// controls (`U+200B`..=`U+200D`, `U+FEFF`) are not `White_Space` and are preserved verbatim.
#[inline]
fn is_collapsible_ws(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\u{00A0}' | '\u{2007}' | '\u{202F}')
}

/// Returns `true` when collapsible whitespace `c` can act as a grapheme base for a following
/// combining mark (excludes ASCII/C1 controls, `\r`, `\n`, `\t`, `U+0085`, `U+2028`, `U+2029`).
#[inline]
fn is_space_base(c: char) -> bool {
    !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}')
}

/// Returns `true` when `c` is a Unicode combining mark (`Mn`, `Mc`, or `Me`).
#[inline]
fn is_combining_mark(c: char) -> bool {
    !c.is_ascii()
        && matches!(
            CodePointMapData::<GeneralCategory>::new().get(c),
            GeneralCategory::NonspacingMark
                | GeneralCategory::SpacingMark
                | GeneralCategory::EnclosingMark
        )
}

/// Returns `true` when `s` is already in the exact canonical form produced by
/// [`collapse_whitespace`], so callers can borrow or reuse `s` without allocating.
#[inline]
pub(crate) fn is_whitespace_collapsed(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    if s.is_ascii() {
        let bytes = s.as_bytes();
        if is_ascii_ws(bytes[0]) || is_ascii_ws(bytes[bytes.len() - 1]) {
            return false;
        }
        let mut prev_space = false;
        for &b in bytes {
            if b == b' ' {
                if prev_space {
                    return false;
                }
                prev_space = true;
            } else if is_ascii_ws(b) {
                return false;
            } else {
                prev_space = false;
            }
        }
        return true;
    }

    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    let mut prev_space = false;
    if is_collapsible_ws(first) {
        if first != ' ' {
            return false;
        }
        // A leading ASCII space is already canonical only when it serves as the base of an
        // immediately following combining mark.
        match chars.next() {
            Some(second) if !is_collapsible_ws(second) && is_combining_mark(second) => {}
            _ => return false,
        }
    }
    for c in chars {
        if is_collapsible_ws(c) {
            if c != ' ' || prev_space {
                return false;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
    }
    !prev_space
}

fn collapse_alloc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut ws = WsRun::None;
    let mut chunk_start: Option<usize> = None;

    for (idx, c) in s.char_indices() {
        if is_collapsible_ws(c) {
            if let Some(start) = chunk_start.take() {
                out.push_str(&s[start..idx]);
            }
            ws = WsRun::Pending {
                last_is_base: is_space_base(c),
            };
        } else {
            if let WsRun::Pending { last_is_base } = ws {
                if !out.is_empty() || (last_is_base && is_combining_mark(c)) {
                    out.push(' ');
                }
                ws = WsRun::None;
            }
            if chunk_start.is_none() {
                chunk_start = Some(idx);
            }
        }
    }
    if let Some(start) = chunk_start {
        out.push_str(&s[start..]);
    }
    out
}

/// Collapses runs of Unicode `White_Space` (`char::is_whitespace`, excluding `U+00A0`, `U+2007`,
/// and `U+202F` — i.e. `' '`, `\t`, `\n`, `\x0B`, `\x0C`, `\r`, `\r\n`, `U+0085`, `U+1680`,
/// `U+2000`..=`U+2006`, `U+2008`..=`U+200A`, `U+2028`, `U+2029`, `U+205F`, and `U+3000`) to
/// single ASCII spaces (`U+0020`) and trims leading/trailing collapsible runs, for single-line
/// labels and previews.
///
/// Returns [`Cow::Borrowed`] with zero allocation when `s` is already normalized.
///
/// Preserves non-breaking and fixed-width spaces (`U+00A0` NBSP, `U+2007` figure space, `U+202F`
/// narrow NBSP), zero-width joiners/format controls (`U+200B`..=`U+200D`, `U+FEFF`), and
/// combining-mark sequences (keeping a single leading `' '` base when a leading non-control space
/// is immediately followed by a Unicode combining mark).
pub fn collapse_whitespace(s: &str) -> Cow<'_, str> {
    if is_whitespace_collapsed(s) {
        Cow::Borrowed(s)
    } else {
        Cow::Owned(collapse_alloc(s))
    }
}

/// Owned counterpart to [`collapse_whitespace`], returning `s` moved without allocating or copying
/// when it is already normalized.
pub fn collapse_whitespace_owned(s: String) -> String {
    if is_whitespace_collapsed(&s) {
        s
    } else {
        collapse_alloc(&s)
    }
}
