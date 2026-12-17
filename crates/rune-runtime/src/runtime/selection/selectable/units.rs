//! Units of a selection in a text: a char, a word (by Unicode and dictionary word breaks, with
//! Windows' trailing spaces on a double-click) or a paragraph, and the selection a drag between
//! two units makes.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Unit {
    #[default]
    Char,
    Word,
    Paragraph,
}

/// The char boundary at or before byte `i` of `text`.
#[doc(hidden)] pub fn floor_boundary(text: &str, i: usize) -> usize {
    text.floor_char_boundary(i)
}

/// The char boundary before byte `i` (a boundary) of `text`.
fn prev_boundary(text: &str, i: usize) -> usize { floor_boundary(text, i.saturating_sub(1)) }

/// The range of `unit` at byte `i` of `text`: a word (or run of spaces or punctuation) by
/// Unicode word boundaries, Chinese, Japanese, Thai, Lao, Khmer and Burmese words by ICU's
/// dictionaries as a browser finds them, or a paragraph with its line break. Past the end of a
/// line (on its break, or past the end of the text) it takes the line's last word or paragraph,
/// as AppKit does.
#[doc(hidden)] pub fn unit_at(text: &str, i: usize, unit: Unit) -> (usize, usize) {
    let mut i = floor_boundary(text, i);
    if i > 0 && i == text.len() && unit != Unit::Char { i = prev_boundary(text, i); }
    match unit {
        Unit::Char => (i, i),
        Unit::Word => {
            if i > 0 && text[i..].starts_with(['\n', '\r']) && !text[..i].ends_with('\n') {
                i = prev_boundary(text, i);
                if text[i..].starts_with('\r') && i > 0 && !text[..i].ends_with('\n') { i = prev_boundary(text, i); }
            }
            let line_start = text[..i].rfind('\n').map_or(0, |n| n + 1);
            let line_end = text[i..].find('\n').map_or(text.len(), |n| i + n + 1);
            let (win_start, win_end) = rune_text::segmenter::word_window(
                &text[line_start..line_end],
                i - line_start,
                rune_text::segmenter::WORD_WINDOW_HALF,
            );
            let base = line_start + win_start;
            let rel_i = i - base;
            let mut last = (i, i);
            let mut start = 0;
            for end in word_ends(&text[base..line_start + win_end]) {
                last = (base + start, base + end);
                if rel_i < end { return last; }
                start = end;
            }
            last
        }
        Unit::Paragraph => {
            let start = text[..i].rfind('\n').map_or(0, |n| n + 1);
            let end = text[i..].find('\n').map_or(text.len(), |n| i + n + 1);
            (start, end)
        }
    }
}

/// Where each of `text`'s words ends, in order, the last at `text.len()`: ICU4X's dictionaries
/// natively, the browser's (`Intl.Segmenter`) in a page and Windows' own (`icu.dll`) on Windows,
/// which link none, with Chromium's tailoring (`foo.bar` is three words).
fn word_ends(text: &str) -> impl Iterator<Item = usize> {
    rune_text::segmenter::word_ends(text).into_iter()
}

/// Widens a double-click's word `(a, b)` over immediately following spaces and tabs when
/// `enabled` is true; line breaks and whitespace-only words stay untouched.
#[doc(hidden)] pub fn with_trailing_space_if(text: &str, (a, b): (usize, usize), enabled: bool) -> (usize, usize) {
    if !enabled {
        return (a, b);
    }
    let (Some(word), Some(rest)) = (text.get(a..b), text.get(b..)) else {
        return (a, b);
    };
    if word.trim().is_empty() {
        return (a, b);
    }
    (a, text.len() - rest.trim_start_matches([' ', '\t']).len())
}

/// A double-click's word on Windows takes the spaces after it along, as Chromium's does there
/// (`select_trailing_whitespace_enabled`, measured on official OpenCode Desktop 2.4.0: `aaa bbb`
/// selects `aaa `, `trail  ` selects `trail  `); a line break stays out, and a drag from it
/// extends by plain words. Elsewhere the word as it is.
#[doc(hidden)] pub fn with_trailing_space(text: &str, range: (usize, usize)) -> (usize, usize) {
    with_trailing_space_if(text, range, cfg!(target_os = "windows"))
}
/// The selection a drag from unit range `origin` to unit range `at` makes: (anchor, focus).
#[doc(hidden)] pub fn extend(origin: (usize, usize), at: (usize, usize)) -> (usize, usize) {
    if at.0 < origin.0 { (origin.1, at.0) } else { (origin.0, at.1.max(origin.1)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unwindowed_word_at(text: &str, i: usize) -> (usize, usize) {
        let mut i = floor_boundary(text, i);
        if i > 0 && i == text.len() {
            i = prev_boundary(text, i);
        }
        if i > 0 && text[i..].starts_with(['\n', '\r']) && !text[..i].ends_with('\n') {
            i = prev_boundary(text, i);
            if text[i..].starts_with('\r') && i > 0 && !text[..i].ends_with('\n') {
                i = prev_boundary(text, i);
            }
        }
        let mut last = (i, i);
        let mut start = 0;
        for end in word_ends(text) {
            last = (start, end);
            if i < end {
                return last;
            }
            start = end;
        }
        last
    }

    #[test]
    fn windowed_unit_at_word_matches_unwindowed_across_mixed_multiline_text() {
        let pad = "alpha beta gamma delta epsilon zeta ".repeat(12);
        let mixed = format!(
            "{pad}foo.bar a:b 1.5 1,000.50 can't foo   bar\t\u{00a0}baz a \u{0301} b \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466} \u{1F1FA}\u{1F1F8}\u{1F1EC}\u{1F1E7} 日本語 ภาษาไทย {pad}\r\n\r\nline two\n\n{pad}end"
        );
        for (i, _) in mixed.char_indices().chain([(mixed.len(), '\0')]) {
            assert_eq!(unit_at(&mixed, i, Unit::Word), unwindowed_word_at(&mixed, i), "at byte {i}");
        }
        for edge in ["", "\n", "\r\n", "a\r\nb", "a\r\n\r\nb", "a\n\nb"] {
            for i in 0..=edge.len() {
                assert_eq!(unit_at(edge, i, Unit::Word), unwindowed_word_at(edge, i), "{edge:?}@{i}");
            }
        }
    }
}
