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

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlashContext {
    /// `/` starts a RegExp literal (start of input, operator, `(`, `[`, `{`, statement keyword).
    Regex,
    /// `/` is the division operator (after identifier, number, string, template, `]`, `++`, `--`, regex).
    Div,
    /// `/` could be either a RegExp literal or division (e.g. after `}` or deeply nested `)`).
    Ambiguous,
}

enum ScanOutcome {
    /// Finished cleanly (EOF for top-level, or matching `}` at `usize` for `${...}`).
    Done(usize),
    /// Found a real ESM `import`/`export` keyword or an ambiguous construct requiring Oxc.
    NeedsParser,
}

/// Fast zero-allocation lexical pre-filter for plain `.js` files: returns `true` if `source`
/// contains an `import` or `export` keyword outside comments, string/template/regex literals,
/// member accesses (`obj.import`, `obj.export`), and object property keys (`import: x`, `export: {}`).
///
/// Designed to be strictly false-negative-free: whenever a lexical boundary is ambiguous (such as
/// a regex-like `/.../` after `}`, deeply nested template expressions, or an unclosed regex),
/// returns `true` so Oxc parses with full ECMAScript grammar precision.
pub(super) fn contains_esm_keyword(source: &str) -> bool {
    if !source.contains("import") && !source.contains("export") {
        return false;
    }
    matches!(scan_js(source, 0, false, 0), ScanOutcome::NeedsParser)
}

const MAX_TEMPLATE_DEPTH: u8 = 16;

fn scan_js(source: &str, mut i: usize, in_template_expr: bool, depth: u8) -> ScanOutcome {
    let b = source.as_bytes();
    let len = b.len();
    let mut slash = SlashContext::Regex;
    let mut prev_is_dot = false;
    let mut prev_paren_stmt_kw = false;
    // Tracks whether enclosing `(` belonged to `if`/`while`/`for`/`with` (up to 64 levels).
    let mut paren_depth: u32 = 0;
    let mut paren_stmt_bits: u64 = 0;
    let mut brace_depth: usize = usize::from(in_template_expr);

    while i < len {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c >= 0x80 {
            let Some(ch) = source[i..].chars().next() else {
                return ScanOutcome::NeedsParser;
            };
            if is_unicode_ws(ch) {
                i += ch.len_utf8();
                continue;
            }
            // Non-ASCII identifier (e.g. `café`): consume entire identifier.
            i += ch.len_utf8();
            i = skip_ident_tail(source, i);
            slash = SlashContext::Div;
            prev_is_dot = false;
            prev_paren_stmt_kw = false;
            continue;
        }
        if c == b'/' {
            if i + 1 < len && b[i + 1] == b'/' {
                i = skip_line_comment(source, i + 2);
                continue;
            }
            if i + 1 < len && b[i + 1] == b'*' {
                i = skip_block_comment(b, i + 2);
                continue;
            }
            match slash {
                SlashContext::Regex => {
                    let Some(after) = skip_regex_literal(source, i) else {
                        return ScanOutcome::NeedsParser;
                    };
                    i = after;
                    slash = SlashContext::Div;
                }
                SlashContext::Div => {
                    i += 1;
                    slash = SlashContext::Regex;
                }
                SlashContext::Ambiguous => {
                    if skip_regex_literal(source, i).is_some() {
                        return ScanOutcome::NeedsParser;
                    }
                    i += 1;
                    slash = SlashContext::Regex;
                }
            }
            prev_is_dot = false;
            prev_paren_stmt_kw = false;
            continue;
        }
        if c == b'\'' || c == b'"' {
            i = skip_quoted_string(source, i, c);
            slash = SlashContext::Div;
            prev_is_dot = false;
            prev_paren_stmt_kw = false;
            continue;
        }
        if c == b'`' {
            match skip_template_literal(source, i + 1, depth) {
                ScanOutcome::Done(after) => i = after,
                ScanOutcome::NeedsParser => return ScanOutcome::NeedsParser,
            }
            slash = SlashContext::Div;
            prev_is_dot = false;
            prev_paren_stmt_kw = false;
            continue;
        }
        if c.is_ascii_digit() {
            i = skip_number_literal(b, i);
            slash = SlashContext::Div;
            prev_is_dot = false;
            prev_paren_stmt_kw = false;
            continue;
        }
        if is_ident_start(c) {
            let start = i;
            i = skip_ident_tail(source, i + 1);
            let word = &b[start..i];
            if !in_template_expr && (word == b"import" || word == b"export") && !prev_is_dot {
                let next = skip_ws_and_comments_unicode(source, i);
                if next >= len || b[next] != b':' {
                    return ScanOutcome::NeedsParser;
                }
            }
            let is_kw = !prev_is_dot;
            slash = if is_kw && is_regex_preceding_keyword(word) {
                SlashContext::Regex
            } else {
                SlashContext::Div
            };
            prev_paren_stmt_kw = is_kw && matches!(word, b"if" | b"while" | b"for" | b"with");
            prev_is_dot = false;
            continue;
        }
        match c {
            b'.' => {
                if i + 2 < len && b[i + 1] == b'.' && b[i + 2] == b'.' {
                    i += 3;
                    slash = SlashContext::Regex;
                    prev_is_dot = false;
                } else {
                    i += 1;
                    slash = SlashContext::Div;
                    prev_is_dot = true;
                }
                prev_paren_stmt_kw = false;
            }
            b'+' | b'-' => {
                if i + 1 < len && b[i + 1] == c {
                    // `++` or `--`: after postfix (`a++ / 2`) `/` is division; prefix `++ /re/`
                    // is a SyntaxError in JS.
                    i += 2;
                    slash = SlashContext::Div;
                } else {
                    i += 1;
                    slash = SlashContext::Regex;
                }
                prev_is_dot = false;
                prev_paren_stmt_kw = false;
            }
            b'(' => {
                if paren_depth < 64 {
                    if prev_paren_stmt_kw {
                        paren_stmt_bits |= 1u64 << paren_depth;
                    } else {
                        paren_stmt_bits &= !(1u64 << paren_depth);
                    }
                }
                paren_depth += 1;
                i += 1;
                slash = SlashContext::Regex;
                prev_is_dot = false;
                prev_paren_stmt_kw = false;
            }
            b')' => {
                if paren_depth > 0 {
                    paren_depth -= 1;
                    slash = if paren_depth < 64 {
                        if (paren_stmt_bits & (1u64 << paren_depth)) != 0 {
                            SlashContext::Regex
                        } else {
                            SlashContext::Div
                        }
                    } else {
                        SlashContext::Ambiguous
                    };
                } else {
                    slash = SlashContext::Ambiguous;
                }
                i += 1;
                prev_is_dot = false;
                prev_paren_stmt_kw = false;
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
                slash = SlashContext::Regex;
                prev_is_dot = false;
                prev_paren_stmt_kw = false;
            }
            b'}' => {
                i += 1;
                if in_template_expr && brace_depth == 1 {
                    return ScanOutcome::Done(i);
                }
                brace_depth = brace_depth.saturating_sub(1);
                slash = SlashContext::Ambiguous;
                prev_is_dot = false;
                prev_paren_stmt_kw = false;
            }
            b']' => {
                i += 1;
                slash = SlashContext::Div;
                prev_is_dot = false;
                prev_paren_stmt_kw = false;
            }
            _ => {
                i += 1;
                slash = SlashContext::Regex;
                prev_is_dot = false;
                prev_paren_stmt_kw = false;
            }
        }
    }

    if in_template_expr {
        ScanOutcome::NeedsParser
    } else {
        ScanOutcome::Done(len)
    }
}

#[inline]
fn is_unicode_ws(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{FEFF}' | '\u{2028}' | '\u{2029}')
}

#[inline]
fn is_line_terminator_at(source: &str, i: usize) -> bool {
    let b = source.as_bytes();
    if i >= b.len() {
        return false;
    }
    match b[i] {
        b'\n' | b'\r' => true,
        0xE2 => i + 2 < b.len() && b[i + 1] == 0x80 && matches!(b[i + 2], 0xA8 | 0xA9),
        _ => false,
    }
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

fn skip_ident_tail(source: &str, mut i: usize) -> usize {
    let b = source.as_bytes();
    let len = b.len();
    while i < len {
        let c = b[i];
        if is_ident_continue(c) {
            i += 1;
        } else if c >= 0x80 {
            let Some(ch) = source[i..].chars().next() else {
                break;
            };
            if is_unicode_ws(ch) {
                break;
            }
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    i
}

fn skip_number_literal(b: &[u8], mut i: usize) -> usize {
    let len = b.len();
    if b[i] == b'0' && i + 1 < len {
        match b[i + 1] {
            b'x' | b'X' => {
                i += 2;
                while i < len && (b[i].is_ascii_hexdigit() || b[i] == b'_') {
                    i += 1;
                }
                if i < len && b[i] == b'n' {
                    i += 1;
                }
                return i;
            }
            b'b' | b'B' => {
                i += 2;
                while i < len && matches!(b[i], b'0' | b'1' | b'_') {
                    i += 1;
                }
                if i < len && b[i] == b'n' {
                    i += 1;
                }
                return i;
            }
            b'o' | b'O' => {
                i += 2;
                while i < len && (matches!(b[i], b'0'..=b'7') || b[i] == b'_') {
                    i += 1;
                }
                if i < len && b[i] == b'n' {
                    i += 1;
                }
                return i;
            }
            _ => {}
        }
    }
    while i < len && (b[i].is_ascii_digit() || b[i] == b'_') {
        i += 1;
    }
    if i < len && b[i] == b'.' && !(i + 1 < len && b[i + 1] == b'.') {
        i += 1;
        while i < len && (b[i].is_ascii_digit() || b[i] == b'_') {
            i += 1;
        }
    }
    if i < len && matches!(b[i], b'e' | b'E') {
        i += 1;
        if i < len && matches!(b[i], b'+' | b'-') {
            i += 1;
        }
        while i < len && (b[i].is_ascii_digit() || b[i] == b'_') {
            i += 1;
        }
    }
    if i < len && b[i] == b'n' {
        i += 1;
    }
    i
}

fn skip_line_comment(source: &str, mut i: usize) -> usize {
    let b = source.as_bytes();
    let len = b.len();
    while i < len && !is_line_terminator_at(source, i) {
        i += 1;
    }
    i
}

fn skip_block_comment(b: &[u8], mut i: usize) -> usize {
    let len = b.len();
    while i + 1 < len && !(b[i] == b'*' && b[i + 1] == b'/') {
        i += 1;
    }
    (i + 2).min(len)
}

fn skip_ws_and_comments_unicode(source: &str, mut i: usize) -> usize {
    let b = source.as_bytes();
    let len = b.len();
    while i < len {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c >= 0x80 {
            let Some(ch) = source[i..].chars().next() else {
                break;
            };
            if is_unicode_ws(ch) {
                i += ch.len_utf8();
            } else {
                break;
            }
        } else if i + 1 < len && c == b'/' && b[i + 1] == b'/' {
            i = skip_line_comment(source, i + 2);
        } else if i + 1 < len && c == b'/' && b[i + 1] == b'*' {
            i = skip_block_comment(b, i + 2);
        } else {
            break;
        }
    }
    i
}

fn skip_escape(source: &str, i: usize) -> usize {
    let b = source.as_bytes();
    let len = b.len();
    if i + 2 < len && b[i + 1] == b'\r' && b[i + 2] == b'\n' {
        return i + 3;
    }
    if i + 1 >= len {
        return len;
    }
    if b[i + 1] >= 0x80 {
        let step = source[i + 1..].chars().next().map_or(1, char::len_utf8);
        return (i + 1 + step).min(len);
    }
    i + 2
}

fn skip_quoted_string(source: &str, start: usize, quote: u8) -> usize {
    let b = source.as_bytes();
    let len = b.len();
    let mut i = start + 1;
    while i < len {
        let c = b[i];
        if c == b'\\' {
            i = skip_escape(source, i);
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

fn skip_regex_literal(source: &str, start: usize) -> Option<usize> {
    let b = source.as_bytes();
    let len = b.len();
    let mut i = start + 1;
    let mut in_class = false;
    while i < len {
        let c = b[i];
        if c == b'\\' {
            if i + 1 >= len || is_line_terminator_at(source, i + 1) {
                return None;
            }
            i = skip_escape(source, i);
        } else if is_line_terminator_at(source, i) {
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

fn skip_template_literal(source: &str, mut i: usize, depth: u8) -> ScanOutcome {
    if depth >= MAX_TEMPLATE_DEPTH {
        return ScanOutcome::NeedsParser;
    }
    let b = source.as_bytes();
    let len = b.len();
    while i < len {
        let c = b[i];
        if c == b'\\' {
            i = skip_escape(source, i);
        } else if c == b'`' {
            return ScanOutcome::Done(i + 1);
        } else if c == b'$' && i + 1 < len && b[i + 1] == b'{' {
            match scan_js(source, i + 2, true, depth + 1) {
                ScanOutcome::Done(after) => i = after,
                ScanOutcome::NeedsParser => return ScanOutcome::NeedsParser,
            }
        } else {
            i += 1;
        }
    }
    ScanOutcome::NeedsParser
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
