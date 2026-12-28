//! Non-mutating `no_wrap_ranges` collection and short inline-code token predicates.

use std::ops::Range;

use rune::TextStyle;

#[cfg(test)]
use super::classify::ID_PREFIXES;
use super::classify::{
    METRIC_CODE_UNITS, is_currency, is_num_prefix, is_pad_char, strip_unit_ci, strip_ws,
};
use crate::markdown::shortcuts::ShortcutHit;
use crate::markdown::{Inline, Style};

/// Returns `true` for short atomic metric inline code like `432.68 MB` or `1.5–4.5 s`.
pub(in crate::markdown::table) fn is_short_metric_code(raw: &str) -> bool {
    let tr = raw.trim();
    if tr.is_empty() || tr.chars().count() > 16 {
        return false;
    }
    let mut s = tr;
    if let Some(ch) = s.chars().next().filter(|&c| is_num_prefix(c)) {
        s = strip_ws(&s[ch.len_utf8()..]);
    }
    if let Some(ch) = s.chars().next().filter(|&c| is_currency(c)) {
        s = &s[ch.len_utf8()..];
    }
    let Some(first) = s.chars().next() else { return false };
    if !first.is_ascii_digit() {
        return false;
    }
    let mut end = first.len_utf8();
    for ch in s[end..].chars() {
        if ch.is_ascii_digit() || matches!(ch, ',' | '.' | '_' | '–' | '-') {
            end += ch.len_utf8();
        } else {
            break;
        }
    }
    let after_num = &s[end..];
    let unit_part = strip_ws(after_num);
    if unit_part.len() == after_num.len() || unit_part.is_empty() {
        return false;
    }
    strip_unit_ci(unit_part, METRIC_CODE_UNITS).is_some_and(str::is_empty)
}

/// Returns `true` for short single-token inline code (`<= 18` chars, no spaces, slashes, or `::`).
pub(in crate::markdown::table) fn is_short_ident_code(raw: &str) -> bool {
    let tr = raw.trim();
    if tr.is_empty() || tr.chars().count() > 18 {
        return false;
    }
    !tr.contains("::") && !tr.chars().any(|c| c.is_whitespace() || c == '/' || c == '\\')
}

/// Returns `true` for long filenames (`>= 28` chars ending in `.ext`) that are not opaque IDs.
#[cfg(test)]
pub(in crate::markdown::table) fn is_long_filename_code(raw: &str) -> bool {
    let tr = raw.trim();
    if tr.chars().count() < 28 {
        return false;
    }
    if ID_PREFIXES
        .iter()
        .any(|p| tr.len() >= p.len() && tr.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes()))
    {
        return false;
    }
    let Some((_, ext)) = tr.rsplit_once('.') else { return false };
    (2..=5).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric())
}

#[inline]
fn token_width(s: &str, font: TextStyle) -> f32 {
    rune::text::measure(s, &[], font, None).0
}

/// Collects UTF-8 byte ranges for [`rune::El::no_wrap_ranges`] without mutating `inl.text`.
///
/// Only seam ranges are emitted, and every protected token is checked against `inner_w - 1.0` so
/// a token wider than its cell can still break instead of overflowing or clipping.
pub(in crate::markdown::table) fn collect_no_wrap_ranges(
    inl: &Inline,
    shortcuts: &[ShortcutHit],
    inner_w: f32,
    font: TextStyle,
    code_font: TextStyle,
    code_pad: f32,
) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let max_w = inner_w - 1.0;
    if max_w <= 1.0 || inl.text.is_empty() {
        return out;
    }
    let text = inl.text.as_str();

    // 1. Inline code spans: short metrics, short hyphenated identifiers, and adjacent punctuation.
    for (si, &(a32, b32, st)) in inl.spans.iter().enumerate() {
        if st != Style::Code {
            continue;
        }
        let (a, b) = (a32 as usize, b32 as usize);
        if !shortcuts.is_empty() && shortcuts.iter().any(|h| h.code_range == (a..b)) {
            continue;
        }
        let Some(slice) = text.get(a..b) else { continue };
        if slice.is_empty() {
            continue;
        }
        let tr = slice.trim();
        if is_short_metric_code(tr) {
            if token_width(tr, code_font) + 2.0 * code_pad <= max_w {
                push_metric_seams(slice, a, &mut out);
            }
        } else if is_short_ident_code(tr)
            && slice.contains(['-', '\u{2010}', '–', '—', '?'])
            && token_width(tr, code_font) + 2.0 * code_pad <= max_w
        {
            push_hyphen_seams(slice, a, &mut out);
        }

        // Glue `(` / `[` before and `)` `,` `.` `;` `:` `]` after the surrounding `CodePad` spans.
        if max_w >= 24.0 {
            let mut outer_a = a;
            if si > 0 {
                let (pa, pb, pst) = inl.spans[si - 1];
                if pst == Style::CodePad && pb as usize == a {
                    outer_a = pa as usize;
                }
            }
            let mut outer_b = b;
            if let Some(&(na, nb, nst)) = inl.spans.get(si + 1)
                && nst == Style::CodePad
                && na as usize == b
            {
                outer_b = nb as usize;
            }
            if let Some(prev_ch) = text.get(..outer_a).and_then(|s| s.chars().next_back())
                && matches!(prev_ch, '(' | '[')
                && let Some(first_code) = slice.chars().next()
            {
                let start = outer_a - prev_ch.len_utf8();
                let end = a + first_code.len_utf8();
                out.push(start..end);
            }
            if let Some(next_ch) = text.get(outer_b..).and_then(|s| s.chars().next())
                && matches!(next_ch, ')' | ',' | '.' | ';' | ':' | ']')
                && let Some(last_code) = slice.chars().next_back()
            {
                let start = b - last_code.len_utf8();
                let end = outer_b + next_ch.len_utf8();
                out.push(start..end);
            }
        }
    }

    // 2. Numeric ranges outside inline code (e.g. `$1,200–1,500`, `1.52–1.68`, `10-20`).
    if text.contains(['-', '\u{2010}', '–', '—']) {
        let in_code = |pos: usize| {
            inl.spans.iter().any(|&(a, b, st)| {
                matches!(st, Style::Code | Style::CodePad) && (a as usize..b as usize).contains(&pos)
            })
        };
        let mut prev: Option<(usize, char)> = None;
        let mut iter = text.char_indices().peekable();
        while let Some((idx, ch)) = iter.next() {
            if matches!(ch, '-' | '\u{2010}' | '–' | '—')
                && let Some((p_idx, p_ch)) = prev
                && p_ch.is_ascii_digit()
                && let Some(&(n_idx, n_ch)) = iter.peek()
                && n_ch.is_ascii_digit()
                && !in_code(idx)
            {
                let tok_start = text[..p_idx]
                    .char_indices()
                    .rev()
                    .find(|&(_, c)| c.is_whitespace() || is_pad_char(c))
                    .map_or(0, |(i, c)| i + c.len_utf8());
                let after_n = n_idx + n_ch.len_utf8();
                let tok_end = text[after_n..]
                    .char_indices()
                    .find(|&(_, c)| c.is_whitespace() || is_pad_char(c))
                    .map_or(text.len(), |(i, _)| after_n + i);
                if token_width(&text[tok_start..tok_end], font) <= max_w {
                    out.push(p_idx..after_n);
                }
            }
            prev = Some((idx, ch));
        }
    }

    out
}

fn push_metric_seams(slice: &str, base: usize, out: &mut Vec<Range<usize>>) {
    let mut prev: Option<(usize, char)> = None;
    let mut iter = slice.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if (ch.is_whitespace() || matches!(ch, '-' | '\u{2010}' | '–' | '—'))
            && let Some(&(n_idx, n_ch)) = iter.peek()
        {
            let start = prev.map_or(idx, |(pi, _)| pi);
            out.push(base + start..base + n_idx + n_ch.len_utf8());
        }
        prev = Some((idx, ch));
    }
}

fn push_hyphen_seams(slice: &str, base: usize, out: &mut Vec<Range<usize>>) {
    let mut iter = slice.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if matches!(ch, '-' | '\u{2010}' | '–' | '—' | '?')
            && let Some(&(n_idx, n_ch)) = iter.peek()
            && !n_ch.is_whitespace()
        {
            out.push(base + idx..base + n_idx + n_ch.len_utf8());
        }
    }
}
