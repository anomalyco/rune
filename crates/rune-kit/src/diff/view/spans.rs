//! Line span layering (syntax colours under word-change highlights) and tab/wrap expansion.

use std::borrow::Cow;
use std::ops::Range;

use rune::{Color, Span, TextHighlight};

use super::marks::clamp_char_range;

/// Expands tabs in `code` to four-column stops identically to `tabbed(code, ..., false)`, for
/// measuring unwrapped line widths without allocating spans or pad ranges.
pub(crate) fn expand_tabs(code: &str) -> Cow<'_, str> {
    if !code.contains('\t') {
        return Cow::Borrowed(code);
    }
    let mut shown = String::with_capacity(code.len() + 8);
    let mut col = 0usize;
    for ch in code.chars() {
        shown.push(ch);
        col += 1;
        if ch == '\t' {
            let pad = 3 - (col - 1) % 4;
            shown.extend(std::iter::repeat_n(' ', pad));
            col += pad;
        }
    }
    Cow::Owned(shown)
}

/// Spans for a line from its syntax colours and the byte ranges given `bg` (word changes):
/// cut where either starts or ends, so each piece has one colour and one background.
pub(super) fn layer(len: usize, syntax: &[(Range<usize>, Color)], words: &[Range<usize>], bg: Option<Color>) -> Vec<Span> {
    let mut cuts: Vec<usize> = syntax.iter().flat_map(|(r, _)| [r.start, r.end]).chain(words.iter().flat_map(|r| [r.start, r.end])).collect();
    cuts.retain(|&c| c <= len);
    cuts.sort_unstable();
    cuts.dedup();
    let mut out: Vec<Span> = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let color = syntax.get(syntax.partition_point(|(r, _)| r.end <= a)).filter(|(r, _)| r.start <= a).map(|(_, c)| *c);
        let on = words.get(words.partition_point(|r| r.end <= a)).is_some_and(|r| r.start <= a);
        let bg = bg.filter(|_| on);
        if color.is_none() && bg.is_none() {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.end as usize == a && last.color == color && last.bg == bg => last.end = b as u32,
            _ => {
                let mut sp = Span::new(a, b);
                sp.color = color;
                sp.bg = bg;
                out.push(sp);
            }
        }
    }
    out
}

/// Byte-offset shift recorded right after an inserted tab pad or wrap soft-break.
#[derive(Clone, Copy)]
struct Shift {
    /// Byte offset in `code` immediately after the character that triggered the insertion.
    raw_after: usize,
    /// Cumulative inserted bytes before this insertion.
    prev_total: usize,
    /// Cumulative inserted bytes including this insertion.
    total: usize,
    /// Include the inserted bytes when a highlight range ends exactly at `raw_after` (true for
    /// tab-stop padding so a highlighted `\t` covers its full visual width; false for wrap
    /// zero-width spaces so trailing breaks stay outside the highlight box).
    include_at_end: bool,
}

/// `code` as drawn: text layout draws a tab as one space, so each tab is followed by spaces up
/// to the next four-column stop; and when `wrap`, a zero-width space after `.`, `(`, `[` and
/// `/` lets a long call chain or path break there. Returns the text, `spans` and clamped
/// `highlights` moved to match, and the inserted ranges (drawn, never copied).
pub(super) fn tabbed(
    code: &str,
    mut spans: Vec<Span>,
    highlights: Vec<TextHighlight>,
    wrap: bool,
) -> (String, Vec<Span>, Vec<TextHighlight>, Vec<Range<usize>>) {
    if !code.contains('\t') && !(wrap && code.contains(['.', '(', '[', '/'])) {
        let mapped = if highlights.is_empty() {
            Vec::new()
        } else {
            highlights
                .into_iter()
                .filter_map(|h| clamp_char_range(code, h.range()).map(|r| h.with_range(r)))
                .collect()
        };
        return (code.to_owned(), spans, mapped, Vec::new());
    }
    let mut shown = String::with_capacity(code.len() + 8);
    let mut shifts: Vec<Shift> = Vec::new();
    let mut pads = Vec::new();
    let mut col = 0;
    let mut chars = code.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        shown.push(ch);
        col += 1;
        let start = shown.len();
        let mut is_tab = false;
        if ch == '\t' {
            let pad = 3 - (col - 1) % 4;
            shown.extend(std::iter::repeat_n(' ', pad));
            col += pad;
            is_tab = true;
        } else if wrap && matches!(ch, '.' | '(' | '[' | '/') && chars.peek().is_some_and(|(_, c)| !c.is_whitespace()) {
            shown.push('\u{200B}');
        }
        if shown.len() > start {
            pads.push(start..shown.len());
            let prev_total = shifts.last().map_or(0, |s| s.total);
            shifts.push(Shift {
                raw_after: i + ch.len_utf8(),
                prev_total,
                total: prev_total + shown.len() - start,
                include_at_end: is_tab,
            });
        }
    }
    let shift_start = |b: usize| match shifts.partition_point(|s| s.raw_after <= b) {
        0 => b,
        n => b + shifts[n - 1].total,
    };
    let shift_end = |b: usize| match shifts.partition_point(|s| s.raw_after <= b) {
        0 => b,
        n => {
            let s = shifts[n - 1];
            let added = if s.raw_after == b && !s.include_at_end { s.prev_total } else { s.total };
            b + added
        }
    };
    for sp in &mut spans {
        (sp.start, sp.end) = (shift_start(sp.start as usize) as u32, shift_start(sp.end as usize) as u32);
    }
    let mapped = if highlights.is_empty() {
        Vec::new()
    } else {
        highlights
            .into_iter()
            .filter_map(|h| {
                let r = clamp_char_range(code, h.range())?;
                Some(h.with_range(shift_start(r.start)..shift_end(r.end)))
            })
            .collect()
    };
    (shown, spans, mapped, pads)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn word_backgrounds_cut_syntax_colours() {
        let red = Color::WHITE;
        let green = Color::BLACK;
        // "let total = 1;" with `let` and `1` coloured, `total` changed.
        let spans = layer(14, &[(0..3, red), (12..13, red)], &[4..9], Some(green));
        let got: Vec<(u32, u32, Option<Color>, Option<Color>)> = spans.iter().map(|s| (s.start, s.end, s.color, s.bg)).collect();
        assert_eq!(got, vec![(0, 3, Some(red), None), (4, 9, None, Some(green)), (12, 13, Some(red), None)]);
        // A change across a coloured token splits it.
        let spans = layer(10, &[(0..6, red)], &[3..8], Some(green));
        let got: Vec<(u32, u32, Option<Color>, Option<Color>)> = spans.iter().map(|s| (s.start, s.end, s.color, s.bg)).collect();
        assert_eq!(got, vec![(0, 3, Some(red), None), (3, 6, Some(red), Some(green)), (6, 8, None, Some(green))]);
    }

    #[test]
    fn tabs_pad_to_four_columns_without_copying_the_padding() {
        let (shown, spans, _, pads) = tabbed("a\tb\t\tc", vec![Span::new(2, 3)], Vec::new(), false);
        assert_eq!(shown, "a\t  b\t  \t   c");
        assert_eq!(pads, vec![2..4, 6..8, 9..12]);
        assert_eq!(&shown[spans[0].start as usize..spans[0].end as usize], "b");
        let copied: String = shown.char_indices().filter(|(i, _)| !pads.iter().any(|r| r.contains(i))).map(|(_, c)| c).collect();
        assert_eq!(copied, "a\tb\t\tc");
    }

    #[test]
    fn wrapped_lines_can_break_inside_call_chains() {
        let (shown, spans, _, pads) = tabbed("a.b(c) x/ y", vec![Span::new(2, 3)], Vec::new(), true);
        assert_eq!(shown, "a.\u{200B}b(\u{200B}c) x/ y");
        assert_eq!(&shown[spans[0].start as usize..spans[0].end as usize], "b");
        let copied: String = shown.char_indices().filter(|(i, _)| !pads.iter().any(|r| r.contains(i))).map(|(_, c)| c).collect();
        assert_eq!(copied, "a.b(c) x/ y");
    }
}
