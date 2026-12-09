//! Conservative reference-definition pre-screen for the `DeepTail` fast path.
//!
//! `extend_eof_deep_tail_owned` bypasses `pulldown-cmark`, so this check has no parser fallback
//! and errs conservatively: it rejects mid-line `]:` (such as `array[i]: v`, `{ [key]: val }`,
//! and `` `[foo]: /url` ``) while treating any arbitrary container/indent prefix (`>`, list
//! markers, spaces, tabs) before `[` as potentially valid at deep nesting and catching
//! destinations arriving on the line after `[label]:\n`.

use super::super::{BlockMap, Source};
use super::ref_def::{LabelContent, MAX_LABEL_CHARS, is_utf8_lead};

/// Whether `pulldown-cmark`'s parsed tail ends inside an unclosed fenced code or diff block.
pub(super) fn tail_ends_in_open_code(sources: &[Source], maps: &[BlockMap]) -> bool {
    if sources.last().is_some_and(|s| s.open) {
        return true;
    }
    let mut m = maps.last();
    while let Some(cur) = m {
        match cur {
            BlockMap::Diff { open: true, .. } => return true,
            BlockMap::Quote(inner) => m = inner.last(),
            BlockMap::List(items) => m = items.last().and_then(|v| v.last()),
            _ => return false,
        }
    }
    false
}

/// Whether `bytes[check_from..]` may complete a CommonMark §4.7 link reference definition inside
/// the active `DeepTail` block starting at `cut_start`.
pub(super) fn deep_tail_may_have_ref_def(bytes: &[u8], cut_start: usize, check_from: usize) -> bool {
    if check_from > cut_start && bytes[check_from - 1] == b'\n' {
        let mut p = check_from - 1;
        while p > cut_start && matches!(bytes[p - 1], b' ' | b'\t' | b'\r') {
            p -= 1;
        }
        if p >= cut_start + 2
            && bytes[p - 2] == b']'
            && bytes[p - 1] == b':'
            && has_non_ws_before_blank_line(&bytes[check_from..])
            && closing_bracket_starts_label(bytes, cut_start, p - 2)
        {
            return true;
        }
    }
    let mut search = check_from;
    while search + 1 < bytes.len() {
        let Some(rel) = bytes[search..].windows(2).position(|w| w == b"]:") else {
            break;
        };
        let close_bracket = search + rel;
        if closing_bracket_starts_label(bytes, cut_start, close_bracket) {
            return true;
        }
        search = close_bracket + 2;
    }
    false
}

fn has_non_ws_before_blank_line(slice: &[u8]) -> bool {
    for &b in slice {
        match b {
            b' ' | b'\t' | b'\r' | b'>' => {}
            b'\n' => return false,
            _ => return true,
        }
    }
    false
}

fn is_escaped(bytes: &[u8], floor: usize, at: usize) -> bool {
    let mut slashes = 0usize;
    let mut i = at;
    while i > floor && bytes[i - 1] == b'\\' {
        slashes += 1;
        i -= 1;
    }
    slashes % 2 == 1
}

fn closing_bracket_starts_label(bytes: &[u8], floor: usize, close_bracket: usize) -> bool {
    if is_escaped(bytes, floor, close_bracket) {
        return false;
    }
    let mut i = close_bracket;
    let mut chars = 0u16;
    let mut content = LabelContent::Empty;
    let mut line_content = LabelContent::NonEmpty;
    while i > floor {
        i -= 1;
        let b = bytes[i];
        if b == b'\n' {
            if line_content == LabelContent::Empty {
                return false;
            }
            line_content = LabelContent::Empty;
            chars = chars.saturating_add(1);
            if chars > MAX_LABEL_CHARS {
                return false;
            }
            continue;
        }
        if b == b']' && !is_escaped(bytes, floor, i) {
            return false;
        }
        if b == b'[' && !is_escaped(bytes, floor, i) {
            if content == LabelContent::Empty {
                return false;
            }
            let line_start = bytes[floor..i].iter().rposition(|&c| c == b'\n').map_or(floor, |rel| floor + rel + 1);
            return is_deep_tail_container_prefix(&bytes[line_start..i]);
        }
        // Skip `\r` so `\r\n` counts as a single line-ending character toward `MAX_LABEL_CHARS`.
        if b != b'\r' && is_utf8_lead(b) {
            chars = chars.saturating_add(1);
            if chars > MAX_LABEL_CHARS {
                return false;
            }
        }
        if !matches!(b, b' ' | b'\t' | b'\r') {
            content = LabelContent::NonEmpty;
            line_content = LabelContent::NonEmpty;
        }
    }
    // Reached `cut_start` without an unescaped `[`, `]`, or blank line; bail conservatively.
    true
}

fn is_deep_tail_container_prefix(prefix: &[u8]) -> bool {
    let mut i = 0usize;
    while i < prefix.len() {
        match prefix[i] {
            b' ' | b'\t' | b'>' => i += 1,
            b'-' | b'*' | b'+' if i + 1 < prefix.len() && matches!(prefix[i + 1], b' ' | b'\t') => {
                i += 2;
            }
            b'0'..=b'9' => {
                let start = i;
                while i < prefix.len() && prefix[i].is_ascii_digit() && i - start < 9 {
                    i += 1;
                }
                if i + 1 < prefix.len() && matches!(prefix[i], b'.' | b')') && matches!(prefix[i + 1], b' ' | b'\t') {
                    i += 2;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}
