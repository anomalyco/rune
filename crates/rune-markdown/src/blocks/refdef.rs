//! CommonMark §4.7 link reference definition parser.

use alloc::borrow::Cow;
use alloc::string::String;

use crate::event::{LinkDef, ReferenceDefinitions};
use crate::util::{
    MAX_LABEL_CHARS, is_blank_slice, is_space_or_tab, normalize_label, unescape_and_decode,
};

use super::SpanLine;
use super::tree::SpanLines;

/// Monotonic per-paragraph retry state for CommonMark §4.7 link reference definition
/// extraction, avoiding repeated `O(N^2)` re-scans across appended table-delimiter lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RefDefState {
    /// Ready to parse from the current leading line (initial state, or after draining a
    /// completed definition, or when waiting for the single allowed newline before a URL).
    #[default]
    Pending,
    /// The leading prefix stalled at EOF waiting for an unescaped closing `byte` (`]`, `"`,
    /// `'`, or `)`). `scanned_lines` is the number of leading lines in the current `lines`
    /// slice already checked since that probe.
    WaitByte { byte: u8, scanned_lines: usize },
    /// The leading prefix can never become a valid link reference definition regardless of
    /// how many lines are later appended.
    Dead,
}

enum TitleScan<'a> {
    Matched(Cow<'a, str>, usize),
    Unclosed(u8),
    Invalid,
}

/// Returns `true` if `lines` may now yield a leading link reference definition, advancing
/// `state` monotonically across newly appended lines without re-scanning earlier ones.
pub(crate) fn can_retry_refdefs(src: &str, lines: &[SpanLine], state: &mut RefDefState) -> bool {
    let bytes = src.as_bytes();
    match *state {
        RefDefState::Pending => {
            let Some(first) = lines.first() else {
                return false;
            };
            let mut pos = first.start;
            while pos < first.end && is_space_or_tab(bytes[pos]) {
                pos += 1;
            }
            if pos < first.end && bytes[pos] == b'[' {
                true
            } else {
                *state = RefDefState::Dead;
                false
            }
        }
        RefDefState::WaitByte {
            byte,
            scanned_lines,
        } => {
            let start = scanned_lines.min(lines.len());
            for line in &lines[start..] {
                if line_has_unescaped(bytes, line.start, line.end, byte) {
                    *state = RefDefState::Pending;
                    return true;
                }
            }
            *state = RefDefState::WaitByte {
                byte,
                scanned_lines: lines.len(),
            };
            false
        }
        RefDefState::Dead => false,
    }
}

/// Extracts zero or more leading link reference definitions from `lines`, inserting them
/// into `refdefs` (first definition wins) and removing the consumed lines from `lines`.
///
/// When `at_close` is `false` (speculative probing before a candidate GFM table delimiter),
/// an open multi-line title after a line-ending destination waits in [`RefDefState::WaitByte`]
/// instead of committing a title-less definition prematurely. When `at_close` is `true`, any
/// pending [`RefDefState::WaitByte`] is re-evaluated so an unclosed next-line title falls back
/// to `title: None`.
pub(crate) fn extract_refdefs<'a>(
    src: &'a str,
    lines: &mut SpanLines,
    refdefs: &mut ReferenceDefinitions<'a>,
    state: &mut RefDefState,
    at_close: bool,
) {
    if lines.is_empty() {
        *state = RefDefState::Pending;
        return;
    }
    if at_close && matches!(*state, RefDefState::WaitByte { .. }) {
        *state = RefDefState::Pending;
    }
    if !can_retry_refdefs(src, lines, state) {
        return;
    }
    let mut consumed_total = 0usize;
    let mut next_state = RefDefState::Pending;
    while consumed_total < lines.len() {
        match parse_one(src, &lines[consumed_total..], at_close) {
            Ok((consumed, key, def)) => {
                refdefs.insert_normalized(key, def);
                consumed_total += consumed;
            }
            Err(err_state) => {
                next_state = err_state;
                break;
            }
        }
    }
    if consumed_total > 0 {
        lines.drain_prefix(consumed_total);
    }
    if let RefDefState::WaitByte { scanned_lines, .. } = &mut next_state {
        *scanned_lines = lines.len();
    }
    *state = next_state;
}

fn line_has_unescaped(bytes: &[u8], start: usize, end: usize, target: u8) -> bool {
    let mut i = start;
    while i < end {
        let b = bytes[i];
        if b == target {
            return true;
        }
        if b == b'\\' && i + 1 < end && bytes[i + 1].is_ascii_punctuation() {
            i += 2;
            continue;
        }
        i += 1;
    }
    false
}

fn parse_one<'a>(
    src: &'a str,
    lines: &[SpanLine],
    at_close: bool,
) -> Result<(usize, String, LinkDef<'a>), RefDefState> {
    let bytes = src.as_bytes();
    let mut li = 0usize;
    let def_start = lines[0].start;
    let mut pos = def_start;
    while pos < lines[0].end && is_space_or_tab(bytes[pos]) {
        pos += 1;
    }
    if pos >= lines[0].end || bytes[pos] != b'[' {
        return Err(RefDefState::Dead);
    }
    pos += 1;

    // 1. Link label (up to 999 chars, no unescaped `[` or `]`, may span lines).
    let mut label_raw = String::new();
    let mut chars = 0usize;
    loop {
        if pos >= lines[li].end {
            li += 1;
            if li >= lines.len() {
                return Err(if chars + 1 > MAX_LABEL_CHARS {
                    RefDefState::Dead
                } else {
                    RefDefState::WaitByte {
                        byte: b']',
                        scanned_lines: lines.len(),
                    }
                });
            }
            chars += 1;
            if chars > MAX_LABEL_CHARS {
                return Err(RefDefState::Dead);
            }
            label_raw.push('\n');
            pos = lines[li].start;
            continue;
        }
        let b = bytes[pos];
        if b == b']' {
            break;
        }
        if b == b'[' {
            return Err(RefDefState::Dead);
        }
        if b == b'\\' && pos + 1 < lines[li].end && bytes[pos + 1].is_ascii_punctuation() {
            chars += 2;
            if chars > MAX_LABEL_CHARS {
                return Err(RefDefState::Dead);
            }
            label_raw.push('\\');
            label_raw.push(bytes[pos + 1] as char);
            pos += 2;
            continue;
        }
        let Some(ch) = src[pos..lines[li].end].chars().next() else {
            return Err(RefDefState::Dead);
        };
        chars += 1;
        if chars > MAX_LABEL_CHARS {
            return Err(RefDefState::Dead);
        }
        label_raw.push(ch);
        pos += ch.len_utf8();
    }
    if pos + 1 >= lines[li].end || bytes[pos + 1] != b':' {
        return Err(RefDefState::Dead);
    }
    pos += 2;
    let key = normalize_label(&label_raw).ok_or(RefDefState::Dead)?;

    // 2. Optional spaces/tabs and up to one line ending before the destination.
    let label_end_li = li;
    skip_opt_ws_one_nl(bytes, lines, &mut li, &mut pos);
    if pos >= lines[li].end {
        return Err(if li == label_end_li {
            RefDefState::Pending
        } else {
            RefDefState::Dead
        });
    }

    // 3. Link destination (angle-bracketed or bare with balanced parentheses).
    let (dest_start, dest_end, next_pos) =
        parse_destination(bytes, pos, lines[li].end).ok_or(RefDefState::Dead)?;
    pos = next_pos;
    let dest_li = li;
    let dest_ends_line = is_blank_slice(&bytes[pos..lines[li].end]);

    // 4. Optional title separated by at least one whitespace character.
    let mut title_unclosed = None;
    let saw_ws = skip_opt_ws_one_nl(bytes, lines, &mut li, &mut pos);
    if saw_ws && pos < lines[li].end && matches!(bytes[pos], b'"' | b'\'' | b'(') {
        match parse_title(src, lines, li, pos) {
            TitleScan::Matched(title, title_li) => {
                let dest = unescape_and_decode(&src[dest_start..dest_end]);
                let span = def_start..lines[title_li].end;
                return Ok((
                    title_li + 1,
                    key,
                    LinkDef {
                        dest,
                        title: Some(title),
                        span,
                    },
                ));
            }
            TitleScan::Unclosed(close) => {
                title_unclosed = Some(close);
            }
            TitleScan::Invalid => {}
        }
    }

    if !at_close {
        if let Some(byte) = title_unclosed {
            return Err(RefDefState::WaitByte {
                byte,
                scanned_lines: lines.len(),
            });
        }
    }
    if dest_ends_line {
        let dest = unescape_and_decode(&src[dest_start..dest_end]);
        let span = def_start..lines[dest_li].end;
        return Ok((
            dest_li + 1,
            key,
            LinkDef {
                dest,
                title: None,
                span,
            },
        ));
    }
    Err(match title_unclosed {
        Some(byte) => RefDefState::WaitByte {
            byte,
            scanned_lines: lines.len(),
        },
        None => RefDefState::Dead,
    })
}

fn skip_opt_ws_one_nl(
    bytes: &[u8],
    lines: &[SpanLine],
    li: &mut usize,
    pos: &mut usize,
) -> bool {
    let mut saw_ws = false;
    while *pos < lines[*li].end && is_space_or_tab(bytes[*pos]) {
        *pos += 1;
        saw_ws = true;
    }
    if *pos >= lines[*li].end && *li + 1 < lines.len() {
        *li += 1;
        *pos = lines[*li].start;
        while *pos < lines[*li].end && is_space_or_tab(bytes[*pos]) {
            *pos += 1;
        }
        return true;
    }
    saw_ws
}

fn parse_destination(bytes: &[u8], start: usize, line_end: usize) -> Option<(usize, usize, usize)> {
    if bytes[start] == b'<' {
        let mut i = start + 1;
        while i < line_end {
            match bytes[i] {
                b'>' => return Some((start + 1, i, i + 1)),
                b'<' | b'\n' | b'\r' => return None,
                b'\\' if i + 1 < line_end && bytes[i + 1].is_ascii_punctuation() => i += 2,
                _ => i += 1,
            }
        }
        return None;
    }
    let mut i = start;
    let mut parens = 0usize;
    while i < line_end {
        let b = bytes[i];
        if b <= 0x20 || b == 0x7F {
            break;
        }
        match b {
            b'\\' if i + 1 < line_end && bytes[i + 1].is_ascii_punctuation() => i += 2,
            b'(' => {
                parens += 1;
                if parens > 32 {
                    return None;
                }
                i += 1;
            }
            b')' => {
                if parens == 0 {
                    return None;
                }
                parens -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if i == start || parens != 0 {
        None
    } else {
        Some((start, i, i))
    }
}

/// Scans a link title in two passes: first locating the matching closing delimiter and
/// verifying trailing whitespace without allocating, then materializing the title string
/// only when it is guaranteed to be valid.
fn parse_title<'a>(
    src: &'a str,
    lines: &[SpanLine],
    start_li: usize,
    start_pos: usize,
) -> TitleScan<'a> {
    let bytes = src.as_bytes();
    let open = bytes[start_pos];
    let close = if open == b'(' { b')' } else { open };
    let first_inner = start_pos + 1;
    let mut li = start_li;
    let mut pos = first_inner;
    let (end_li, close_pos) = loop {
        if pos >= lines[li].end {
            li += 1;
            if li >= lines.len() {
                return TitleScan::Unclosed(close);
            }
            pos = lines[li].start;
            continue;
        }
        let b = bytes[pos];
        if b == close {
            if is_blank_slice(&bytes[pos + 1..lines[li].end]) {
                break (li, pos);
            }
            return TitleScan::Invalid;
        }
        if open == b'(' && b == b'(' {
            return TitleScan::Invalid;
        }
        if b == b'\\' && pos + 1 < lines[li].end && bytes[pos + 1].is_ascii_punctuation() {
            pos += 2;
            continue;
        }
        pos += 1;
    };

    if end_li == start_li {
        return TitleScan::Matched(unescape_and_decode(&src[first_inner..close_pos]), end_li);
    }

    let mut total = (lines[start_li].end - first_inner)
        + (close_pos - lines[end_li].start)
        + (end_li - start_li);
    for line in &lines[start_li + 1..end_li] {
        total += line.end - line.start;
    }
    let mut buf = String::with_capacity(total);
    buf.push_str(&src[first_inner..lines[start_li].end]);
    for line in &lines[start_li + 1..end_li] {
        buf.push('\n');
        buf.push_str(&src[line.start..line.end]);
    }
    buf.push('\n');
    buf.push_str(&src[lines[end_li].start..close_pos]);
    TitleScan::Matched(Cow::Owned(unescape_and_decode(&buf).into_owned()), end_li)
}
