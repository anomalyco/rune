//! Low-level source scanning, line/column mapping, and line-preserving edit application for
//! [`super::transform`].

mod esm;

pub(super) use esm::contains_esm_keyword;

use std::borrow::Cow;
use std::cmp::Reverse;

use oxc_ast::ast::{BindingPattern, ModuleExportName, StringLiteral};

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
    match pat {
        BindingPattern::BindingIdentifier(id) => out.push(id.name.as_str()),
        BindingPattern::ObjectPattern(o) => {
            o.properties
                .iter()
                .for_each(|p| collect_binding_names(&p.value, out));
            if let Some(r) = &o.rest {
                collect_binding_names(&r.argument, out);
            }
        }
        BindingPattern::ArrayPattern(a) => {
            a.elements
                .iter()
                .flatten()
                .for_each(|e| collect_binding_names(e, out));
            if let Some(r) = &a.rest {
                collect_binding_names(&r.argument, out);
            }
        }
        BindingPattern::AssignmentPattern(a) => collect_binding_names(&a.left, out),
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
        && bytes[end..next].contains(&b'\n')
        && matches!(bytes[next], b'(' | b'[' | b'`' | b'/' | b'+' | b'-')
}

pub(super) fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

pub(super) fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

pub(super) fn prop_access(name: &str) -> String {
    let b = name.as_bytes();
    if !b.is_empty() && is_ident_start(b[0]) && b[1..].iter().all(|&c| is_ident_continue(c)) {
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
    while i < bytes.len() {
        let (esc, width) = match bytes[i] {
            b'\\' => ("\\\\", 1),
            b'"' => ("\\\"", 1),
            b'\n' => ("\\n", 1),
            b'\r' => ("\\r", 1),
            b'\t' => ("\\t", 1),
            0xE2 if i + 2 < bytes.len() && bytes[i + 1] == 0x80 => match bytes[i + 2] {
                0xA8 => ("\\u2028", 3),
                0xA9 => ("\\u2029", 3),
                _ => {
                    i += 1;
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
    while i < limit {
        if b[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < limit && b[i] == b'/' && b[i + 1] == b'/' {
            i += 2;
            while i < limit && b[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < limit && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < limit && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(limit);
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
            while i < limit && is_ident_continue(b[i]) {
                i += 1;
            }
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
