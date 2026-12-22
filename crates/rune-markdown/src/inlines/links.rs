//! Inline link destination/title parsing and reference link label validation.

use crate::util::{MAX_LABEL_CHARS, is_ascii_ws};

use super::scan::FailCache;

/// Parsed `(destination "title")` payload following `]` of an inline link or image.
#[derive(Clone, Copy, Debug)]
pub(super) struct ParsedInlineLink {
    pub(super) dest_start: usize,
    pub(super) dest_end: usize,
    pub(super) title_start: usize,
    pub(super) title_end: usize,
    pub(super) has_title: bool,
    pub(super) end: usize,
}

/// Parses an inline link tail `(dest "title")` starting at `buf[open_paren] == '('`.
pub(super) fn parse_inline_link(
    buf: &str,
    open_paren: usize,
    end: usize,
    cache: &mut FailCache,
) -> Option<ParsedInlineLink> {
    let bytes = buf.as_bytes();
    if open_paren < cache.no_close_paren
        || open_paren >= end
        || bytes[open_paren] != b'('
    {
        return None;
    }
    let mut i = open_paren + 1;
    while i < end && is_ascii_ws(bytes[i]) {
        i += 1;
    }
    if i >= end {
        cache.no_close_paren = end;
        return None;
    }
    if bytes[i] == b')' {
        return Some(ParsedInlineLink {
            dest_start: i,
            dest_end: i,
            title_start: i,
            title_end: i,
            has_title: false,
            end: i + 1,
        });
    }

    let mut saw_close_paren = false;

    // Destination.
    let (dest_start, dest_end, after_dest) = if bytes[i] == b'<' {
        if i < cache.no_link_angle_close || i < cache.no_angle_close {
            return None;
        }
        let mut saw_escaped_gt = false;
        let mut j = i + 1;
        while j < end {
            match bytes[j] {
                b'>' => break,
                b'<' | b'\n' | b'\r' => return None,
                b'\\' if j + 1 < end && bytes[j + 1].is_ascii_punctuation() => {
                    if bytes[j + 1] == b')' {
                        saw_close_paren = true;
                    } else if bytes[j + 1] == b'>' {
                        saw_escaped_gt = true;
                    }
                    j += 2;
                }
                b')' => {
                    saw_close_paren = true;
                    j += 1;
                }
                _ => j += 1,
            }
        }
        if j >= end {
            cache.no_link_angle_close = end;
            if !saw_escaped_gt {
                cache.no_angle_close = end;
            }
            return None;
        }
        (i + 1, j, j + 1)
    } else {
        let mut j = i;
        let mut parens = 0usize;
        while j < end {
            let b = bytes[j];
            if b <= 0x20 || b == 0x7F {
                break;
            }
            match b {
                b'\\' if j + 1 < end && bytes[j + 1].is_ascii_punctuation() => {
                    if bytes[j + 1] == b')' {
                        saw_close_paren = true;
                    }
                    j += 2;
                }
                b'(' => {
                    parens += 1;
                    if parens > 32 {
                        return None;
                    }
                    j += 1;
                }
                b')' => {
                    saw_close_paren = true;
                    if parens == 0 {
                        break;
                    }
                    parens -= 1;
                    j += 1;
                }
                _ => j += 1,
            }
        }
        if j == i || parens != 0 {
            return None;
        }
        (i, j, j)
    };

    i = after_dest;
    let ws_start = i;
    while i < end && is_ascii_ws(bytes[i]) {
        i += 1;
    }
    let had_ws = i > ws_start;
    if i >= end {
        if !saw_close_paren {
            cache.no_close_paren = end;
        }
        return None;
    }
    if bytes[i] == b')' {
        return Some(ParsedInlineLink {
            dest_start,
            dest_end,
            title_start: i,
            title_end: i,
            has_title: false,
            end: i + 1,
        });
    }
    if !had_ws || !matches!(bytes[i], b'"' | b'\'' | b'(') {
        return None;
    }

    // Optional title.
    let open = bytes[i];
    let close = if open == b'(' { b')' } else { open };
    if (close == b'\'' && i < cache.no_single_quote)
        || (close == b'"' && i < cache.no_double_quote)
        || (close == b')' && i < cache.no_close_paren)
    {
        return None;
    }
    let title_start = i + 1;
    let mut j = title_start;
    while j < end {
        let b = bytes[j];
        if b == close {
            break;
        }
        if open == b'(' && b == b'(' {
            return None;
        }
        if b == b'\\' && j + 1 < end && bytes[j + 1].is_ascii_punctuation() {
            if bytes[j + 1] == b')' {
                saw_close_paren = true;
            }
            j += 2;
        } else {
            if b == b')' {
                saw_close_paren = true;
            }
            j += 1;
        }
    }
    if j >= end {
        match close {
            b'\'' => cache.no_single_quote = end,
            b'"' => cache.no_double_quote = end,
            _ if !saw_close_paren => cache.no_close_paren = end,
            _ => {}
        }
        return None;
    }
    let title_end = j;
    i = j + 1;
    while i < end && is_ascii_ws(bytes[i]) {
        i += 1;
    }
    if i >= end {
        if !saw_close_paren {
            cache.no_close_paren = end;
        }
        return None;
    }
    if bytes[i] != b')' {
        return None;
    }
    Some(ParsedInlineLink {
        dest_start,
        dest_end,
        title_start,
        title_end,
        has_title: true,
        end: i + 1,
    })
}

/// Scans a reference link label `[label]` (up to 999 characters, no unescaped `[` or `]`)
/// starting at `buf[open_bracket] == '['`. Returns `(inner_start, inner_end, total_end)`.
pub(super) fn parse_link_label(
    buf: &str,
    open_bracket: usize,
    end: usize,
    cache: &mut FailCache,
) -> Option<(usize, usize, usize)> {
    let bytes = buf.as_bytes();
    if open_bracket < cache.no_close_bracket
        || open_bracket >= end
        || bytes[open_bracket] != b'['
    {
        return None;
    }
    let inner_start = open_bracket + 1;
    let mut i = inner_start;
    let mut chars = 0usize;
    while i < end {
        let b = bytes[i];
        if b == b']' {
            return Some((inner_start, i, i + 1));
        }
        if b == b'[' {
            return None;
        }
        if b == b'\\' && i + 1 < end && bytes[i + 1].is_ascii_punctuation() {
            chars += 2;
            if chars > MAX_LABEL_CHARS {
                return None;
            }
            i += 2;
            continue;
        }
        if b.is_ascii() {
            i += 1;
        } else {
            i += buf[i..end].chars().next()?.len_utf8();
        }
        chars += 1;
        if chars > MAX_LABEL_CHARS {
            return None;
        }
    }
    cache.no_close_bracket = end;
    None
}

/// Returns `true` if `raw` is a syntactically valid CommonMark §4.7 link label body
/// (at most 999 characters, containing no unescaped `[` or `]`).
pub(crate) fn is_valid_raw_label(raw: &str) -> bool {
    if raw.len() > MAX_LABEL_CHARS * 4 {
        return false;
    }
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let mut chars = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'[' || b == b']' {
            return false;
        }
        if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            chars += 2;
            if chars > MAX_LABEL_CHARS {
                return false;
            }
            i += 2;
            continue;
        }
        if b.is_ascii() {
            i += 1;
        } else {
            let Some(ch) = raw[i..].chars().next() else {
                return false;
            };
            i += ch.len_utf8();
        }
        chars += 1;
        if chars > MAX_LABEL_CHARS {
            return false;
        }
    }
    true
}

/// Returns the trimmed footnote label if `raw` is `^label` with 1..=999 valid characters.
pub(super) fn extract_footnote_label(raw: &str) -> Option<&str> {
    let label = raw.strip_prefix('^')?;
    if label.is_empty() || label.len() > MAX_LABEL_CHARS * 4 {
        return None;
    }
    let bytes = label.as_bytes();
    let mut i = 0usize;
    let mut chars = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'[' | b']' | b'^') {
                return None;
            }
            i += 1;
        } else {
            i += label[i..].chars().next()?.len_utf8();
        }
        chars += 1;
        if chars > MAX_LABEL_CHARS {
            return None;
        }
    }
    Some(label)
}
