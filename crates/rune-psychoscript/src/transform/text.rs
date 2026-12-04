//! Low-level source scanning, line/column mapping, and line-preserving edit application for
//! [`super::transform`].

use std::borrow::Cow;

use oxc_ast::ast::{BindingPattern, ModuleExportName, StringLiteral};

/// `text: None` erases `start..end` (preserving `\n`); `Some(s)` replaces `start..end` (or inserts when `start == end`).
pub(super) struct Edit {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) text: Option<String>,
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

pub(super) fn apply_edits(source: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by(|a, b| {
        a.start.cmp(&b.start).then_with(|| {
            // Zero-width inserts at `pos` sort BEFORE non-empty edits starting at `pos` so
            // trailing `; exports.a = a;` on statement A is never skipped by adjacent statement B.
            (b.start == b.end)
                .cmp(&(a.start == a.end))
                .then_with(|| b.end.cmp(&a.end))
        })
    });
    let mut out = String::with_capacity(source.len() + 128);
    let mut cursor = 0usize;
    for Edit { start, end, text } in edits {
        if start < cursor {
            debug_assert!(
                text.is_none(),
                "unexpected overlapping replacement/insert edit at {start}..{end} (cursor {cursor})"
            );
            continue;
        }
        out.push_str(&source[cursor..start]);
        match text {
            None => {
                for ch in source[start..end].chars() {
                    out.push(if ch == '\n' || ch == '\r' { ch } else { ' ' });
                }
                cursor = end;
            }
            Some(s) if start == end => {
                out.push_str(&s);
                cursor = start;
            }
            Some(s) => {
                let orig = source[start..end].bytes().filter(|&b| b == b'\n').count();
                let next = s.bytes().filter(|&b| b == b'\n').count();
                out.push_str(&s);
                for _ in next..orig {
                    out.push('\n');
                }
                cursor = end;
            }
        }
    }
    out.push_str(&source[cursor..]);
    out
}

/// Returns `true` when a statement ending at `end` has no trailing `;` and the next significant
/// token across a newline starts with a JS continuation token (`(`, `[`, `` ` ``, `/`, `+`, `-`).
pub(super) fn needs_asi_semicolon(source: &str, end: usize) -> bool {
    let bytes = source.as_bytes();
    if end == 0 || end >= bytes.len() || bytes[end - 1] == b';' {
        return false;
    }
    let next = skip_ws_and_comments(bytes, end, bytes.len());
    if next >= bytes.len() {
        return false;
    }
    let has_newline = bytes[end..next].contains(&b'\n');
    if !has_newline {
        return false;
    }
    matches!(bytes[next], b'(' | b'[' | b'`' | b'/' | b'+' | b'-')
}

/// Fast zero-allocation lexical pre-filter for plain `.js` files: returns `true` if `source`
/// contains an `import` or `export` keyword outside comments, string/template/regex literals,
/// member accesses (`obj.import`, `obj.export`), and object property keys (`import: x`, `export: {}`).
pub(super) fn contains_esm_keyword(source: &str) -> bool {
    let b = source.as_bytes();
    let len = b.len();
    let mut i = 0usize;
    let mut prev_sig = 0u8;
    let mut prev_regex_kw = false;

    while i < len {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'/' {
            if i + 1 < len && b[i + 1] == b'/' {
                i += 2;
                while i < len && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if i + 1 < len && b[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }
            if (prev_regex_kw || can_precede_regex(prev_sig))
                && let Some(after) = skip_regex_literal(b, i)
            {
                i = after;
                prev_sig = b'/';
                prev_regex_kw = false;
                continue;
            }
            prev_sig = b'/';
            prev_regex_kw = false;
            i += 1;
            continue;
        }
        if c == b'\'' || c == b'"' {
            i = skip_quoted_string(b, i, c);
            prev_sig = c;
            prev_regex_kw = false;
            continue;
        }
        if c == b'`' {
            i = skip_template_literal(b, i + 1, 0);
            prev_sig = b'`';
            prev_regex_kw = false;
            continue;
        }
        if is_ident_start(c) || c >= 0x80 {
            let start = i;
            i += 1;
            while i < len && (is_ident_continue(b[i]) || b[i] >= 0x80) {
                i += 1;
            }
            let word = &b[start..i];
            if (word == b"import" || word == b"export") && prev_sig != b'.' {
                let next = skip_ws_and_comments(b, i, len);
                if next >= len || b[next] != b':' {
                    return true;
                }
            }
            prev_sig = b'a';
            prev_regex_kw = is_regex_preceding_keyword(word);
            continue;
        }
        prev_sig = c;
        prev_regex_kw = false;
        i += 1;
    }
    false
}

#[inline]
fn can_precede_regex(prev: u8) -> bool {
    matches!(
        prev,
        0 | b'('
            | b'['
            | b'{'
            | b','
            | b';'
            | b':'
            | b'='
            | b'!'
            | b'?'
            | b'&'
            | b'|'
            | b'^'
            | b'~'
            | b'+'
            | b'-'
            | b'*'
            | b'%'
            | b'<'
            | b'>'
    )
}

#[inline]
fn is_regex_preceding_keyword(word: &[u8]) -> bool {
    matches!(
        word,
        b"return"
            | b"case"
            | b"throw"
            | b"typeof"
            | b"void"
            | b"delete"
            | b"in"
            | b"of"
            | b"instanceof"
            | b"new"
            | b"yield"
            | b"await"
            | b"else"
            | b"do"
    )
}

fn skip_quoted_string(b: &[u8], start: usize, quote: u8) -> usize {
    let len = b.len();
    let mut i = start + 1;
    while i < len {
        let c = b[i];
        if c == b'\\' {
            i = (i + 2).min(len);
        } else if c == quote {
            return i + 1;
        } else if c == b'\n' || c == b'\r' {
            return i;
        } else {
            i += 1;
        }
    }
    len
}

fn skip_regex_literal(b: &[u8], start: usize) -> Option<usize> {
    let len = b.len();
    let mut i = start + 1;
    let mut in_class = false;
    while i < len {
        let c = b[i];
        if c == b'\\' {
            if i + 1 >= len || b[i + 1] == b'\n' || b[i + 1] == b'\r' {
                return None;
            }
            i += 2;
        } else if c == b'\n' || c == b'\r' {
            return None;
        } else if c == b'[' {
            in_class = true;
            i += 1;
        } else if c == b']' && in_class {
            in_class = false;
            i += 1;
        } else if c == b'/' && !in_class {
            i += 1;
            while i < len && b[i].is_ascii_alphabetic() {
                i += 1;
            }
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

fn skip_template_literal(b: &[u8], mut i: usize, depth: u8) -> usize {
    let len = b.len();
    while i < len {
        let c = b[i];
        if c == b'\\' {
            i = (i + 2).min(len);
        } else if c == b'`' {
            return i + 1;
        } else if c == b'$' && i + 1 < len && b[i + 1] == b'{' {
            i += 2;
            let mut braces = 1usize;
            while i < len && braces > 0 {
                let ec = b[i];
                if ec == b'\'' || ec == b'"' {
                    i = skip_quoted_string(b, i, ec);
                } else if ec == b'`' && depth < 16 {
                    i = skip_template_literal(b, i + 1, depth + 1);
                } else if ec == b'/' && i + 1 < len && b[i + 1] == b'/' {
                    i += 2;
                    while i < len && b[i] != b'\n' {
                        i += 1;
                    }
                } else if ec == b'/' && i + 1 < len && b[i + 1] == b'*' {
                    i += 2;
                    while i + 1 < len && !(b[i] == b'*' && b[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(len);
                } else if ec == b'{' {
                    braces += 1;
                    i += 1;
                } else if ec == b'}' {
                    braces -= 1;
                    i += 1;
                } else {
                    i += 1;
                }
            }
        } else {
            i += 1;
        }
    }
    len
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
        format!(".{name}")
    } else {
        format!("[{}]", js_string_literal(name))
    }
}

pub(super) fn js_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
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
