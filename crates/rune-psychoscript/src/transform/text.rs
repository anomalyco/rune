//! Low-level source scanning, line/column mapping, and line-preserving edit application for
//! [`super::transform`].

mod esm;

pub(super) use esm::contains_esm_keyword;

use std::borrow::Cow;
use std::cmp::Reverse;

use oxc_ast::ast::{BindingPattern, ModuleExportName, StringLiteral};

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_SPACE: u64 = 0x2020_2020_2020_2020;
const UTF8_LINE_SEP_LEAD: u8 = 0xE2;

/// Sets bit 7 of each byte lane matching `needle` with zero carries (valid for all `u8`).
#[inline]
const fn eq_byte_mask(word: u64, needle: u8) -> u64 {
    let x = word ^ ((needle as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Sets bit 7 of each ASCII byte lane in `lo..=hi` with zero carries (`1 <= lo <= hi <= 0x7f`).
#[inline]
const fn in_ascii_range(word: u64, lo: u8, hi: u8) -> u64 {
    let lo7 = word & SWAR_LO7;
    !word
        & lo7.wrapping_add(((0x80 - lo) as u64) * SWAR_LO)
        & !lo7.wrapping_add(((0x7f - hi) as u64) * SWAR_LO)
        & SWAR_HI
}

#[inline]
const fn ident_continue_mask(word: u64) -> u64 {
    in_ascii_range(word | (0x20 * SWAR_LO), b'a', b'z')
        | in_ascii_range(word, b'0', b'9')
        | eq_byte_mask(word, b'_')
        | eq_byte_mask(word, b'$')
}

#[inline]
const fn ascii_ws_mask(word: u64) -> u64 {
    eq_byte_mask(word, b' ')
        | eq_byte_mask(word, b'\t')
        | eq_byte_mask(word, b'\n')
        | eq_byte_mask(word, b'\r')
        | eq_byte_mask(word, b'\x0C')
}

#[inline]
const fn line_break_candidate_mask(word: u64) -> u64 {
    eq_byte_mask(word, b'\n')
        | eq_byte_mask(word, b'\r')
        | eq_byte_mask(word, UTF8_LINE_SEP_LEAD)
}

#[inline]
const fn is_line_break_candidate(b: u8) -> bool {
    matches!(b, b'\n' | b'\r' | UTF8_LINE_SEP_LEAD)
}

#[inline]
const fn js_string_escape_mask(word: u64) -> u64 {
    eq_byte_mask(word, b'\\')
        | eq_byte_mask(word, b'"')
        | eq_byte_mask(word, b'\t')
        | line_break_candidate_mask(word)
}

#[inline]
const fn is_js_string_escape_candidate(b: u8) -> bool {
    matches!(b, b'\\' | b'"' | b'\t') || is_line_break_candidate(b)
}

#[inline]
fn swar_find(
    bytes: &[u8],
    word_mask: impl Fn(u64) -> u64,
    byte_pred: impl Fn(u8) -> bool,
) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, &chunk) in chunks.iter().enumerate() {
        let mask = word_mask(u64::from_le_bytes(chunk));
        if mask != 0 {
            return Some(idx * 8 + (mask.trailing_zeros() >> 3) as usize);
        }
    }
    tail.iter()
        .position(|&b| byte_pred(b))
        .map(|lane| chunks.len() * 8 + lane)
}

#[inline]
fn find_byte(bytes: &[u8], needle: u8) -> Option<usize> {
    swar_find(bytes, |w| eq_byte_mask(w, needle), |b| b == needle)
}

#[inline]
fn find_line_break_candidate(bytes: &[u8]) -> Option<usize> {
    swar_find(bytes, line_break_candidate_mask, is_line_break_candidate)
}

/// Advances `i` past ASCII whitespace (`u8::is_ascii_whitespace`) within `b[..limit]`.
#[inline]
fn skip_ascii_ws(b: &[u8], mut i: usize, limit: usize) -> usize {
    let slice = &b[..limit.min(b.len())];
    if i >= slice.len() || !slice[i].is_ascii_whitespace() {
        return i;
    }
    i += 1;
    if i >= slice.len() || !slice[i].is_ascii_whitespace() {
        return i;
    }
    let (chunks, tail) = slice[i..].as_chunks::<8>();
    for (idx, &chunk) in chunks.iter().enumerate() {
        let word = u64::from_le_bytes(chunk);
        if word != SWAR_SPACE {
            let non_ws = !ascii_ws_mask(word) & SWAR_HI;
            if non_ws != 0 {
                return i + idx * 8 + (non_ws.trailing_zeros() >> 3) as usize;
            }
        }
    }
    i += chunks.len() * 8;
    i + tail
        .iter()
        .take_while(|&&c| c.is_ascii_whitespace())
        .count()
}

/// Advances `i` past ASCII identifier-continue bytes (`[A-Za-z0-9_$]`) in `b`.
#[inline]
fn skip_ascii_ident_continue(b: &[u8], mut i: usize) -> usize {
    let (chunks, tail) = b[i..].as_chunks::<8>();
    for (idx, &chunk) in chunks.iter().enumerate() {
        let non_ident = !ident_continue_mask(u64::from_le_bytes(chunk)) & SWAR_HI;
        if non_ident != 0 {
            return i + idx * 8 + (non_ident.trailing_zeros() >> 3) as usize;
        }
    }
    i += chunks.len() * 8;
    i + tail.iter().take_while(|&&c| is_ident_continue(c)).count()
}

/// Advances `i` (just after `/*`) past the closing `*/` within `b[..limit]`, or to `limit`.
#[inline]
fn skip_block_comment(b: &[u8], mut i: usize, limit: usize) -> usize {
    let end = limit.min(b.len());
    while i + 1 < end {
        let Some(rel) = find_byte(&b[i..end - 1], b'*') else {
            return end;
        };
        let star = i + rel;
        if b[star + 1] == b'/' {
            return star + 2;
        }
        i = star + 1;
    }
    end
}

/// Replacement payload for a source [`Edit`], keeping erasures and semicolons inline and indexing
/// arbitrary replacement text into `Collector::arena`.
#[derive(Clone, Copy)]
pub(super) enum EditKind {
    Erase,
    Semicolon,
    Span { off: u32, len: u32 },
}

/// Arena-backed source-range edit (`start == end` denotes a zero-width insertion).
///
/// `seq` preserves insertion order for equal sort keys under `sort_unstable_by_key`.
#[derive(Clone, Copy)]
pub(super) struct Edit {
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) seq: u32,
    pub(super) kind: EditKind,
}

pub(super) fn str_lit<'a>(s: &StringLiteral<'a>) -> Cow<'a, str> {
    s.value
        .as_str()
        .map_or_else(|| Cow::Owned(s.value.display().to_string()), Cow::Borrowed)
}

pub(super) fn export_name_str<'a>(name: &'a ModuleExportName<'a>) -> Cow<'a, str> {
    match name {
        ModuleExportName::IdentifierName(id) => Cow::Borrowed(id.name.as_str()),
        ModuleExportName::IdentifierReference(id) => Cow::Borrowed(id.name.as_str()),
        ModuleExportName::StringLiteral(s) => str_lit(s),
    }
}

pub(super) fn collect_binding_names<'a>(pat: &BindingPattern<'a>, out: &mut Vec<&'a str>) {
    let mut stack = vec![pat];
    while let Some(cur) = stack.pop() {
        match cur {
            BindingPattern::BindingIdentifier(id) => out.push(id.name.as_str()),
            BindingPattern::ObjectPattern(o) => {
                if let Some(r) = &o.rest {
                    stack.push(&r.argument);
                }
                for p in o.properties.iter().rev() {
                    stack.push(&p.value);
                }
            }
            BindingPattern::ArrayPattern(a) => {
                if let Some(r) = &a.rest {
                    stack.push(&r.argument);
                }
                for e in a.elements.iter().rev().flatten() {
                    stack.push(e);
                }
            }
            BindingPattern::AssignmentPattern(a) => stack.push(&a.left),
        }
    }
}

pub(super) fn apply_edits(source: &str, mut edits: Vec<Edit>, arena: &str) -> String {
    let mut out = String::with_capacity(source.len() + 128);
    apply_edits_into(source, 0, &mut edits, arena, &mut out);
    out
}

/// Applies `edits` (whose byte offsets index the full source, with `source` starting at `base`)
/// and appends the result directly into `out`, sorting `edits` in place if needed.
pub(super) fn apply_edits_into(
    source: &str,
    base: usize,
    edits: &mut [Edit],
    arena: &str,
    out: &mut String,
) {
    // Zero-width inserts at `pos` sort BEFORE non-empty edits starting at `pos` so
    // trailing `; exports.a = a;` on statement A is never skipped by adjacent statement B.
    let key = |e: &Edit| (e.start, e.start != e.end, Reverse(e.end), e.seq);
    if !edits.is_sorted_by_key(key) {
        edits.sort_unstable_by_key(key);
    }
    out.reserve(source.len());
    let mut cursor = 0usize;
    for edit in edits.iter() {
        let edit_start = edit.start as usize;
        let edit_end = edit.end as usize;
        debug_assert!(
            edit_start >= base && edit_end <= base + source.len(),
            "edit {edit_start}..{edit_end} outside {base}..{}",
            base + source.len(),
        );
        let start = edit_start - base;
        let end = edit_end - base;
        if start < cursor {
            debug_assert!(
                matches!(edit.kind, EditKind::Erase),
                "unexpected overlapping replacement/insert edit at {start}..{end} (cursor {cursor})"
            );
            continue;
        }
        out.push_str(&source[cursor..start]);
        let text = match edit.kind {
            EditKind::Erase => None,
            EditKind::Semicolon => Some(";"),
            EditKind::Span { off, len } => {
                let off = off as usize;
                Some(&arena[off..off + len as usize])
            }
        };
        match text {
            None => {
                for ch in source[start..end].chars() {
                    out.push(if ch == '\n' || ch == '\r' { ch } else { ' ' });
                }
                cursor = end;
            }
            Some(s) if start == end => {
                out.push_str(s);
                cursor = start;
            }
            Some(s) => {
                let orig = source[start..end].bytes().filter(|&b| b == b'\n').count();
                let next = s.bytes().filter(|&b| b == b'\n').count();
                out.push_str(s);
                for _ in next..orig {
                    out.push('\n');
                }
                cursor = end;
            }
        }
    }
    out.push_str(&source[cursor..]);
}

/// Returns `true` when a statement ending at `end` has no trailing `;` and the next significant
/// token across a newline starts with a JS continuation token (`(`, `[`, `` ` ``, `/`, `+`, `-`).
pub(super) fn needs_asi_semicolon(source: &str, end: usize) -> bool {
    let bytes = source.as_bytes();
    if end == 0 || end >= bytes.len() || bytes[end - 1] == b';' {
        return false;
    }
    let next = skip_ws_and_comments(bytes, end, bytes.len());
    next < bytes.len()
        && find_byte(&bytes[end..next], b'\n').is_some()
        && matches!(bytes[next], b'(' | b'[' | b'`' | b'/' | b'+' | b'-')
}

#[inline]
pub(super) fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

#[inline]
pub(super) fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

pub(super) fn prop_access(name: &str) -> String {
    let b = name.as_bytes();
    if !b.is_empty() && is_ident_start(b[0]) && skip_ascii_ident_continue(b, 1) == b.len() {
        [".", name].concat()
    } else {
        let mut out = String::with_capacity(name.len() + 4);
        out.push('[');
        write_js_string_literal(name, &mut out);
        out.push(']');
        out
    }
}

pub(super) fn write_js_string_literal(s: &str, out: &mut String) {
    out.reserve(s.len() + 2);
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while let Some(rel) = swar_find(
        &bytes[i..],
        js_string_escape_mask,
        is_js_string_escape_candidate,
    ) {
        i += rel;
        let (esc, width) = match bytes[i] {
            b'\\' => ("\\\\", 1),
            b'"' => ("\\\"", 1),
            b'\n' => ("\\n", 1),
            b'\r' => ("\\r", 1),
            b'\t' => ("\\t", 1),
            UTF8_LINE_SEP_LEAD => match bytes.get(i + 1..i + 3) {
                Some([0x80, 0xA8]) => ("\\u2028", 3),
                Some([0x80, 0xA9]) => ("\\u2029", 3),
                _ => {
                    // `0xE2` starts a 3-byte UTF-8 scalar whose two continuations cannot escape.
                    i = (i + 3).min(bytes.len());
                    continue;
                }
            },
            _ => {
                i += 1;
                continue;
            }
        };
        if i > start {
            out.push_str(&s[start..i]);
        }
        out.push_str(esc);
        i += width;
        start = i;
    }
    if start < bytes.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

pub(super) fn skip_ws_and_comments(b: &[u8], mut i: usize, limit: usize) -> usize {
    let end = limit.min(b.len());
    while i < end {
        if b[i].is_ascii_whitespace() {
            i = skip_ascii_ws(b, i, end);
        } else if i + 1 < end && b[i] == b'/' && b[i + 1] == b'/' {
            i = find_byte(&b[i + 2..end], b'\n').map_or(end, |rel| i + 2 + rel);
        } else if i + 1 < end && b[i] == b'/' && b[i + 1] == b'*' {
            i = skip_block_comment(b, i + 2, end);
        } else {
            break;
        }
    }
    i
}

pub(super) fn find_export_default_end(source: &str, start: usize, limit: usize) -> usize {
    let b = source.as_bytes();
    let mut i = skip_ws_and_comments(b, start, limit);
    if i + 6 <= limit && &b[i..i + 6] == b"export" {
        i += 6;
    }
    i = skip_ws_and_comments(b, i, limit);
    if i + 7 <= limit && &b[i..i + 7] == b"default" {
        i += 7;
    }
    i
}

pub(super) fn find_last_keyword(
    source: &str,
    after: usize,
    before: usize,
    kw: &str,
) -> Option<usize> {
    let b = source.as_bytes();
    let limit = before.min(b.len());
    let mut i = after.min(limit);
    let mut found = None;
    while i < limit {
        i = skip_ws_and_comments(b, i, limit);
        if i >= limit {
            break;
        }
        if is_ident_start(b[i]) {
            let s = i;
            i = skip_ascii_ident_continue(&b[..limit], i + 1);
            if &source[s..i] == kw {
                found = Some(s);
            }
        } else {
            i += 1;
        }
    }
    found
}

pub(super) fn byte_to_line_col(source: &str, offset: usize) -> (usize, usize) {
    let end = offset.min(source.len());
    let (mut line, mut col) = (1usize, 1usize);
    for (idx, ch) in source.char_indices() {
        if idx >= end {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += ch.len_utf16();
        }
    }
    (line, col)
}

#[cfg(test)]
#[path = "text_fast_tests.rs"]
mod text_fast_tests;
