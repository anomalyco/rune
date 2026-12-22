//! Lexical pre-filter for JavaScript module syntax.

use super::{
    UTF8_LINE_SEP_LEAD, eq_byte_mask, find_line_break_candidate, is_ident_continue, is_ident_start,
    is_line_break_candidate, line_break_candidate_mask, skip_ascii_ident_continue, skip_ascii_ws,
    skip_block_comment, swar_find,
};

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
pub(in crate::transform) fn contains_esm_keyword(source: &str) -> bool {
    if !has_standalone_esm_keyword(source) {
        return false;
    }
    matches!(scan_js(source, 0, false, 0), ScanOutcome::NeedsParser)
}

/// Single-pass 8-byte SWAR pre-filter: returns `true` iff `source` contains `"import"` or
/// `"export"` not immediately adjacent to an ASCII or non-whitespace Unicode identifier character.
///
/// Both 6-byte keywords share `b'p'` at byte index 2, so scanning `&bytes[2..len - 3]` inspects
/// each byte at most once and rejects plain CommonJS files containing only `module.exports`,
/// `exports.*`, `imported`, or `reexport` without entering `scan_js` (aligning them with other
/// non-ESM `.js` files instead of triggering incidental Oxc ASI normalization on ambiguous
/// `}` + `/.../` sequences; malformed `1import` is also skipped for the VM parser to reject).
pub(super) fn has_standalone_esm_keyword(source: &str) -> bool {
    let bytes = source.as_bytes();
    let len = bytes.len();
    if len < 6 {
        return false;
    }
    // `b'p'` sits at index 2 of both 6-byte keywords, so only `[2..len - 3]` can anchor a match.
    let (chunks, tail) = bytes[2..len - 3].as_chunks::<8>();
    for (idx, &chunk) in chunks.iter().enumerate() {
        let mut mask = eq_byte_mask(u64::from_le_bytes(chunk), b'p');
        while mask != 0 {
            let start = idx * 8 + (mask.trailing_zeros() >> 3) as usize;
            if is_standalone_esm_at(source, bytes, start) {
                return true;
            }
            mask &= mask - 1;
        }
    }
    let tail_base = chunks.len() * 8;
    for (lane, &byte) in tail.iter().enumerate() {
        if byte == b'p' && is_standalone_esm_at(source, bytes, tail_base + lane) {
            return true;
        }
    }
    false
}

#[inline]
fn is_standalone_esm_at(source: &str, bytes: &[u8], start: usize) -> bool {
    let word = &bytes[start..start + 6];
    if word != b"import" && word != b"export" {
        return false;
    }
    if start > 0 && is_ident_before(source, bytes, start) {
        return false;
    }
    start + 6 == bytes.len() || !is_ident_after(source, bytes, start + 6)
}

#[inline]
fn is_ident_before(source: &str, bytes: &[u8], pos: usize) -> bool {
    let prev = bytes[pos - 1];
    if prev < 0x80 {
        is_ident_continue(prev)
    } else {
        source[..pos]
            .chars()
            .next_back()
            .is_some_and(|ch| !is_unicode_ws(ch))
    }
}

#[inline]
fn is_ident_after(source: &str, bytes: &[u8], pos: usize) -> bool {
    let next = bytes[pos];
    if next < 0x80 {
        is_ident_continue(next)
    } else {
        source[pos..]
            .chars()
            .next()
            .is_some_and(|ch| !is_unicode_ws(ch))
    }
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
            i = skip_ascii_ws(b, i, len);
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
                i = skip_block_comment(b, i + 2, len);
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
        let literal_end = match c {
            b'\'' | b'"' => Some(skip_quoted_string(source, i, c)),
            b'`' => match skip_template_literal(source, i + 1, depth) {
                ScanOutcome::Done(after) => Some(after),
                ScanOutcome::NeedsParser => return ScanOutcome::NeedsParser,
            },
            b'0'..=b'9' => Some(skip_number_literal(b, i)),
            _ => None,
        };
        if let Some(after) = literal_end {
            i = after;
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
        // Punctuators: only a lone `.` sets `prev_is_dot`; `(` reads `prev_paren_stmt_kw` first.
        prev_is_dot = false;
        match c {
            b'.' => {
                if i + 2 < len && b[i + 1] == b'.' && b[i + 2] == b'.' {
                    i += 3;
                    slash = SlashContext::Regex;
                } else {
                    i += 1;
                    slash = SlashContext::Div;
                    prev_is_dot = true;
                }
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
            }
            b')' => {
                slash = match paren_depth.checked_sub(1) {
                    Some(d) if d < 64 && (paren_stmt_bits & (1u64 << d)) != 0 => {
                        SlashContext::Regex
                    }
                    Some(d) if d < 64 => SlashContext::Div,
                    _ => SlashContext::Ambiguous,
                };
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            b'{' => {
                brace_depth += 1;
                i += 1;
                slash = SlashContext::Regex;
            }
            b'}' => {
                i += 1;
                if in_template_expr && brace_depth == 1 {
                    return ScanOutcome::Done(i);
                }
                brace_depth = brace_depth.saturating_sub(1);
                slash = SlashContext::Ambiguous;
            }
            b']' => {
                i += 1;
                slash = SlashContext::Div;
            }
            _ => {
                i += 1;
                slash = SlashContext::Regex;
            }
        }
        prev_paren_stmt_kw = false;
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
    match b.get(i) {
        Some(b'\n' | b'\r') => true,
        Some(0xE2) => i + 2 < b.len() && b[i + 1] == 0x80 && matches!(b[i + 2], 0xA8 | 0xA9),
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
        i = skip_ascii_ident_continue(b, i);
        if i >= len || b[i] < 0x80 {
            break;
        }
        let Some(ch) = source[i..].chars().next() else {
            break;
        };
        if is_unicode_ws(ch) {
            break;
        }
        i += ch.len_utf8();
    }
    i
}

fn skip_number_literal(b: &[u8], mut i: usize) -> usize {
    let len = b.len();
    // Skips ASCII digits valid in `radix` and `_` separators starting at `i`.
    let skip_digits = |mut i: usize, radix: u32| {
        while i < len && (char::from(b[i]).is_digit(radix) || b[i] == b'_') {
            i += 1;
        }
        i
    };
    let radix = match b.get(i + 1) {
        Some(b'x' | b'X') if b[i] == b'0' => 16,
        Some(b'b' | b'B') if b[i] == b'0' => 2,
        Some(b'o' | b'O') if b[i] == b'0' => 8,
        _ => 10,
    };
    if radix != 10 {
        i = skip_digits(i + 2, radix);
    } else {
        i = skip_digits(i, 10);
        if i < len && b[i] == b'.' && !(i + 1 < len && b[i + 1] == b'.') {
            i = skip_digits(i + 1, 10);
        }
        if i < len && matches!(b[i], b'e' | b'E') {
            i += 1;
            if i < len && matches!(b[i], b'+' | b'-') {
                i += 1;
            }
            i = skip_digits(i, 10);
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
    while i < len {
        let Some(rel) = find_line_break_candidate(&b[i..]) else {
            return len;
        };
        let hit = i + rel;
        if b[hit] != UTF8_LINE_SEP_LEAD || is_line_terminator_at(source, hit) {
            return hit;
        }
        // `0xE2` starts a 3-byte UTF-8 scalar whose two continuations cannot end a line.
        i = (hit + 3).min(len);
    }
    len
}

fn skip_ws_and_comments_unicode(source: &str, mut i: usize) -> usize {
    let b = source.as_bytes();
    let len = b.len();
    while i < len {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i = skip_ascii_ws(b, i, len);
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
            i = skip_block_comment(b, i + 2, len);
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
    while let Some(rel) = swar_find(
        &b[i..],
        |w| {
            eq_byte_mask(w, quote)
                | eq_byte_mask(w, b'\\')
                | eq_byte_mask(w, b'\n')
                | eq_byte_mask(w, b'\r')
        },
        |c| c == quote || c == b'\\' || c == b'\n' || c == b'\r',
    ) {
        i += rel;
        let c = b[i];
        if c == b'\\' {
            i = skip_escape(source, i);
        } else if c == quote {
            return i + 1;
        } else {
            return i;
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
        let found = if in_class {
            swar_find(
                &b[i..],
                |w| eq_byte_mask(w, b']') | eq_byte_mask(w, b'\\') | line_break_candidate_mask(w),
                |c| c == b']' || c == b'\\' || is_line_break_candidate(c),
            )
        } else {
            swar_find(
                &b[i..],
                |w| {
                    eq_byte_mask(w, b'/')
                        | eq_byte_mask(w, b'[')
                        | eq_byte_mask(w, b'\\')
                        | line_break_candidate_mask(w)
                },
                |c| c == b'/' || c == b'[' || c == b'\\' || is_line_break_candidate(c),
            )
        };
        let rel = found?;
        i += rel;
        let c = b[i];
        if c == b'\\' {
            if i + 1 >= len || is_line_terminator_at(source, i + 1) {
                return None;
            }
            i = skip_escape(source, i);
        } else if c == UTF8_LINE_SEP_LEAD {
            if is_line_terminator_at(source, i) {
                return None;
            }
            i = (i + 3).min(len);
        } else if c == b'\n' || c == b'\r' {
            return None;
        } else if c == b'[' {
            in_class = true;
            i += 1;
        } else if c == b']' {
            in_class = false;
            i += 1;
        } else {
            // `c == b'/'` with `!in_class` (both guaranteed by the SWAR predicate above).
            i += 1;
            while i < len && b[i].is_ascii_alphabetic() {
                i += 1;
            }
            return Some(i);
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
    while let Some(rel) = swar_find(
        &b[i..],
        |w| eq_byte_mask(w, b'\\') | eq_byte_mask(w, b'`') | eq_byte_mask(w, b'$'),
        |c| matches!(c, b'\\' | b'`' | b'$'),
    ) {
        i += rel;
        let c = b[i];
        if c == b'\\' {
            i = skip_escape(source, i);
        } else if c == b'`' {
            return ScanOutcome::Done(i + 1);
        } else if i + 1 < len && b[i + 1] == b'{' {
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
