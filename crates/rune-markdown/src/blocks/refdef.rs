//! CommonMark §4.7 link reference definition parser.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use crate::event::{LinkDef, ReferenceDefinitions};
use crate::util::{
    MAX_LABEL_CHARS, is_blank_slice, is_space_or_tab, normalize_label, unescape_and_decode,
};

use super::SpanLine;

/// Extracts zero or more leading link reference definitions from `lines`, inserting them
/// into `refdefs` (first definition wins) and removing the consumed lines from `lines`.
pub(crate) fn extract_refdefs<'a>(
    src: &'a str,
    lines: &mut Vec<SpanLine>,
    refdefs: &mut ReferenceDefinitions<'a>,
) {
    let mut consumed_total = 0usize;
    while consumed_total < lines.len() {
        let Some((consumed, key, def)) = parse_one(src, &lines[consumed_total..]) else {
            break;
        };
        refdefs.insert(key, def);
        consumed_total += consumed;
    }
    if consumed_total > 0 {
        lines.drain(..consumed_total);
    }
}

fn parse_one<'a>(src: &'a str, lines: &[SpanLine]) -> Option<(usize, String, LinkDef<'a>)> {
    let bytes = src.as_bytes();
    let mut li = 0usize;
    let def_start = lines[0].start;
    let mut pos = def_start;
    while pos < lines[0].end && is_space_or_tab(bytes[pos]) {
        pos += 1;
    }
    if pos >= lines[0].end || bytes[pos] != b'[' {
        return None;
    }
    pos += 1;

    // 1. Link label (up to 999 chars, no unescaped `[` or `]`, may span lines).
    let mut label_raw = String::new();
    let mut chars = 0usize;
    loop {
        if pos >= lines[li].end {
            li += 1;
            if li >= lines.len() {
                return None;
            }
            chars += 1;
            if chars > MAX_LABEL_CHARS {
                return None;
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
            return None;
        }
        if b == b'\\' && pos + 1 < lines[li].end && bytes[pos + 1].is_ascii_punctuation() {
            chars += 2;
            if chars > MAX_LABEL_CHARS {
                return None;
            }
            label_raw.push('\\');
            label_raw.push(bytes[pos + 1] as char);
            pos += 2;
            continue;
        }
        let ch = src[pos..lines[li].end].chars().next()?;
        chars += 1;
        if chars > MAX_LABEL_CHARS {
            return None;
        }
        label_raw.push(ch);
        pos += ch.len_utf8();
    }
    if pos + 1 >= lines[li].end || bytes[pos + 1] != b':' {
        return None;
    }
    pos += 2;
    let key = normalize_label(&label_raw)?;

    // 2. Optional spaces/tabs and up to one line ending before the destination.
    skip_opt_ws_one_nl(bytes, lines, &mut li, &mut pos);
    if pos >= lines[li].end {
        return None;
    }

    // 3. Link destination (angle-bracketed or bare with balanced parentheses).
    let (dest_start, dest_end, next_pos) = parse_destination(bytes, pos, lines[li].end)?;
    pos = next_pos;
    let dest = unescape_and_decode(&src[dest_start..dest_end]);
    let dest_li = li;
    let dest_ends_line = is_blank_slice(&bytes[pos..lines[li].end]);

    // 4. Optional title separated by at least one whitespace character.
    let saw_ws = skip_opt_ws_one_nl(bytes, lines, &mut li, &mut pos);
    if saw_ws && pos < lines[li].end && matches!(bytes[pos], b'"' | b'\'' | b'(') {
        if let Some((title, title_li, title_end_pos)) = parse_title(src, lines, li, pos) {
            if is_blank_slice(&bytes[title_end_pos..lines[title_li].end]) {
                let span = def_start..lines[title_li].end;
                return Some((
                    title_li + 1,
                    key,
                    LinkDef {
                        dest,
                        title: Some(title),
                        span,
                    },
                ));
            }
        }
    }

    if dest_ends_line {
        let span = def_start..lines[dest_li].end;
        return Some((
            dest_li + 1,
            key,
            LinkDef {
                dest,
                title: None,
                span,
            },
        ));
    }
    None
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

fn parse_title<'a>(
    src: &'a str,
    lines: &[SpanLine],
    start_li: usize,
    start_pos: usize,
) -> Option<(Cow<'a, str>, usize, usize)> {
    let bytes = src.as_bytes();
    let open = bytes[start_pos];
    let close = if open == b'(' { b')' } else { open };
    let mut li = start_li;
    let mut pos = start_pos + 1;
    let first_inner = pos;
    let mut multi: Option<String> = None;
    loop {
        if pos >= lines[li].end {
            let buf = multi.get_or_insert_with(|| String::from(&src[first_inner..lines[start_li].end]));
            li += 1;
            if li >= lines.len() {
                return None;
            }
            buf.push('\n');
            pos = lines[li].start;
            continue;
        }
        let b = bytes[pos];
        if b == close {
            let cow = match multi {
                None => unescape_and_decode(&src[first_inner..pos]),
                Some(buf) => Cow::Owned(unescape_and_decode(&buf).into_owned()),
            };
            return Some((cow, li, pos + 1));
        }
        if open == b'(' && b == b'(' {
            return None;
        }
        if b == b'\\' && pos + 1 < lines[li].end && bytes[pos + 1].is_ascii_punctuation() {
            if let Some(buf) = &mut multi {
                buf.push('\\');
                buf.push(bytes[pos + 1] as char);
            }
            pos += 2;
            continue;
        }
        let ch = src[pos..lines[li].end].chars().next()?;
        if let Some(buf) = &mut multi {
            buf.push(ch);
        }
        pos += ch.len_utf8();
    }
}
