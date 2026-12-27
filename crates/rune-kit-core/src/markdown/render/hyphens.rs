//! Opt-in non-breaking hyphens inside inline code spans
//! (see [`crate::markdown::MarkdownStyle::inline_code_keep_hyphens`]).

use std::ops::Range;

use rune::El;

use super::super::shortcuts::ShortcutHit;
use super::super::{Inline, Style};

/// Keeps hyphenated names inside `inl`'s inline code spans from breaking after a hyphen when
/// `enabled` is `true`, while still letting spaces break and letting a name wider than its whole
/// line break via [`El::wrap_anywhere`].
///
/// Only each hyphen and its immediately following name character are placed in
/// [`El::no_wrap_ranges`], rather than the entire token: `no_wrap_ranges` suppresses emergency
/// breaks inside a range as well as soft breaks, so limiting each range to the hyphen seam leaves
/// surrounding characters eligible for emergency wrapping when a token exceeds the line width.
pub(in crate::markdown) fn apply_inline_code_hyphens(
    e: El,
    enabled: bool,
    inl: &Inline,
    shortcuts: &[ShortcutHit],
) -> El {
    if !enabled {
        return e;
    }
    let ranges = code_hyphen_ranges(inl, shortcuts);
    if ranges.is_empty() {
        return e;
    }
    e.no_wrap_ranges(ranges).wrap_anywhere()
}

/// UTF-8 byte ranges covering each hyphen (`-` or `U+2010`) and the immediately following
/// alphanumeric or `_` character inside [`Style::Code`] spans, skipping spans rendered as shortcut
/// keycaps.
fn code_hyphen_ranges(inl: &Inline, shortcuts: &[ShortcutHit]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if !inl.text.contains(['-', '\u{2010}']) {
        return out;
    }
    for &(a32, b32, st) in &inl.spans {
        if st != Style::Code {
            continue;
        }
        let (a, b) = (a32 as usize, b32 as usize);
        if !shortcuts.is_empty() && shortcuts.iter().any(|h| h.code_range == (a..b)) {
            continue;
        }
        let Some(slice) = inl.text.get(a..b) else {
            continue;
        };
        let mut chars = slice.char_indices().peekable();
        while let Some((idx, ch)) = chars.next() {
            if !matches!(ch, '-' | '\u{2010}') {
                continue;
            }
            if let Some(&(next_idx, next_ch)) = chars.peek()
                && (next_ch.is_alphanumeric() || next_ch == '_')
            {
                out.push(a + idx..a + next_idx + next_ch.len_utf8());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code_inline(text: &str, code: Range<usize>) -> Inline {
        Inline {
            text: text.to_owned(),
            spans: vec![(code.start as u32, code.end as u32, Style::Code)],
            links: Vec::new(),
        }
    }

    #[test]
    fn collects_only_hyphen_seams_inside_code_names() {
        let s = "non-code cargo-mutants --no-verify git add -p a - b x->y foo\u{2010}bar";
        let start = "non-code ".len();
        let inl = code_inline(s, start..s.len());
        let got: Vec<&str> = code_hyphen_ranges(&inl, &[]).into_iter().map(|r| &s[r]).collect();
        assert_eq!(got, ["-m", "-n", "-v", "-p", "\u{2010}b"]);
    }
}
