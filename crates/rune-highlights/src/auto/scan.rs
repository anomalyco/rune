//! Token-family scanners and sorted keyword/type/directive tables for [`super`].

use std::num::NonZeroU8;

use crate::Token;

use super::{
    AutoRun, BUILTIN_CONSTANTS, BUILTIN_TYPES, CONTROL_KEYWORDS, KEYWORDS, LexCtx, LineState,
    PREPROC_DIRECTIVES, ScanState, TOK_COMMENT, TOK_COMMENT_DOC, TOK_CONSTANT,
    TOK_CONSTANT_BUILTIN, TOK_FUNCTION, TOK_KEYWORD, TOK_KEYWORD_CONTROL, TOK_LABEL, TOK_STRING,
    TOK_STRING_ESCAPE, TOK_TYPE,
};

#[inline]
pub(super) fn push_run(
    out: &mut Option<&mut Vec<AutoRun>>,
    start: usize,
    end: usize,
    token: Token,
) {
    if start >= end || token == Token::NONE {
        return;
    }
    let Some(runs) = out.as_deref_mut() else {
        return;
    };
    let (s, e) = (start as u32, end as u32);
    if let Some(last) = runs.last_mut()
        && last.end == s
        && last.token == token
    {
        last.end = e;
        return;
    }
    runs.push(AutoRun { start: s, end: e, token });
}

#[inline]
pub(super) const fn is_ascii_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
pub(super) const fn is_ascii_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
pub(super) const fn is_value_end_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b')' | b']')
}

#[inline]
pub(super) fn floor_or_ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

pub(super) fn scan_ascii_or_unicode_ident(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() && is_ascii_ident_continue(bytes[i]) {
        i += 1;
    }
    if i < bytes.len() && bytes[i] >= 0x80 {
        return scan_ident_from(line, i);
    }
    i
}

pub(super) fn scan_ident_from(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if is_ascii_ident_continue(b) {
            i += 1;
        } else if b >= 0x80 {
            let ch = line[i..].chars().next().unwrap_or('\0');
            if unicode_ident::is_xid_continue(ch) {
                i += ch.len_utf8();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    i
}

#[inline]
pub(super) fn scan_strict_ident(line: &str, start: usize) -> usize {
    let bytes = line.as_bytes();
    if start >= bytes.len() {
        return start;
    }
    let b = bytes[start];
    if is_ascii_ident_start(b) {
        scan_ascii_or_unicode_ident(line, start)
    } else if b >= 0x80 {
        let ch = line[start..].chars().next().unwrap_or('\0');
        if unicode_ident::is_xid_start(ch) {
            scan_ident_from(line, start + ch.len_utf8())
        } else {
            start
        }
    } else {
        start
    }
}

pub(super) fn scan_block_comment(
    line: &str,
    mut i: usize,
    budget_origin: usize,
    mut depth: NonZeroU8,
    doc: bool,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let tok = if doc { TOK_COMMENT_DOC } else { TOK_COMMENT };
    let seg_start = i;
    while i < len {
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
        {
            push_run(out, seg_start, i, tok);
            return (i, ScanState::Line(LineState::BlockComment { depth, doc }));
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth = NonZeroU8::new(depth.get().saturating_add(1)).unwrap_or(NonZeroU8::MAX);
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            if depth.get() == 1 {
                push_run(out, seg_start, i, tok);
                return (i, ScanState::Line(LineState::Normal));
            }
            depth = NonZeroU8::new(depth.get() - 1).unwrap_or(NonZeroU8::MIN);
        } else if bytes[i] < 0x80 {
            i += 1;
        } else {
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    push_run(out, seg_start, len, tok);
    (len, ScanState::Line(LineState::BlockComment { depth, doc }))
}

pub(super) fn scan_multiline_string(
    line: &str,
    mut i: usize,
    budget_origin: usize,
    delim: LineState,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut seg_start = i;
    while i < len {
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
        {
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::Line(delim));
        }
        if bytes[i] == b'\\' {
            push_run(out, seg_start, i, TOK_STRING);
            let esc_end = scan_escape(line, i);
            push_run(out, i, esc_end, TOK_STRING_ESCAPE);
            i = esc_end;
            seg_start = i;
            continue;
        }
        let close_len = match delim {
            LineState::TripleDoubleQuote if bytes[i..].starts_with(b"\"\"\"") => 3,
            LineState::TripleSingleQuote if bytes[i..].starts_with(b"'''") => 3,
            LineState::BacktickString if bytes[i] == b'`' => 1,
            _ => 0,
        };
        if close_len > 0 {
            i += close_len;
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::Line(LineState::Normal));
        }
        if bytes[i] < 0x80 {
            i += 1;
        } else {
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    push_run(out, seg_start, len, TOK_STRING);
    (len, ScanState::Line(delim))
}

pub(super) fn scan_double_quote(
    line: &str,
    mut seg_start: usize,
    mut i: usize,
    budget_origin: usize,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    while i < len {
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
        {
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::SingleLineDoubleQuote);
        }
        match bytes[i] {
            b'\\' => {
                push_run(out, seg_start, i, TOK_STRING);
                let esc_end = scan_escape(line, i);
                push_run(out, i, esc_end, TOK_STRING_ESCAPE);
                i = esc_end;
                seg_start = i;
            }
            b'"' => {
                i += 1;
                push_run(out, seg_start, i, TOK_STRING);
                return (i, ScanState::Line(LineState::Normal));
            }
            b if b < 0x80 => i += 1,
            _ => i += line[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    push_run(out, seg_start, len, TOK_STRING);
    (len, ScanState::Line(LineState::Normal))
}

fn scan_escape(line: &str, slash: usize) -> usize {
    let bytes = line.as_bytes();
    let Some(&next) = bytes.get(slash + 1) else {
        return slash + 1;
    };
    match next {
        b'u' if bytes.get(slash + 2) == Some(&b'{') => {
            let mut j = slash + 3;
            let mut digits = 0usize;
            while j < bytes.len()
                && digits < 8
                && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'_')
            {
                j += 1;
                digits += 1;
            }
            if digits > 0 && bytes.get(j) == Some(&b'}') { j + 1 } else { slash + 2 }
        }
        b'u' => consume_fixed_hex(bytes, slash + 2, 4).unwrap_or(slash + 2),
        b'U' => consume_fixed_hex(bytes, slash + 2, 8).unwrap_or(slash + 2),
        b'x' => consume_fixed_hex(bytes, slash + 2, 2).unwrap_or(slash + 2),
        b'0'..=b'7' => {
            let mut j = slash + 2;
            while j < bytes.len() && j < slash + 4 && matches!(bytes[j], b'0'..=b'7') {
                j += 1;
            }
            j
        }
        b if b < 0x80 => slash + 2,
        _ => slash + 1 + line[slash + 1..].chars().next().map_or(1, char::len_utf8),
    }
}

#[inline]
fn consume_fixed_hex(bytes: &[u8], start: usize, count: usize) -> Option<usize> {
    let end = start.checked_add(count)?;
    bytes.get(start..end)?.iter().all(u8::is_ascii_hexdigit).then_some(end)
}

#[inline]
fn is_char_literal_at(line: &str, at: usize) -> bool {
    let bytes = line.as_bytes();
    if bytes.get(at) != Some(&b'\'') {
        return false;
    }
    match bytes.get(at + 1) {
        None | Some(&b'\'') => false,
        Some(&b'\\') => bytes.get(scan_escape(line, at + 1)) == Some(&b'\''),
        Some(_) => {
            let ch_len = line[at + 1..].chars().next().map_or(1, char::len_utf8);
            bytes.get(at + 1 + ch_len) == Some(&b'\'')
        }
    }
}

fn find_single_quote_close(line: &str, open: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut j = open + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j = scan_escape(line, j),
            b'\'' => return Some(j),
            _ => j += 1,
        }
    }
    None
}

pub(super) fn scan_single_quote_or_lifetime(
    line: &str,
    i: usize,
    prev_non_ws: u8,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> usize {
    let bytes = line.as_bytes();
    if bytes.get(i + 1) == Some(&b'\'') {
        push_run(out, i, i + 2, TOK_STRING);
        return i + 2;
    }
    if bytes.get(i + 1) == Some(&b'\\') {
        let esc_end = scan_escape(line, i + 1);
        if bytes.get(esc_end) == Some(&b'\'') {
            push_run(out, i, i + 1, TOK_STRING);
            push_run(out, i + 1, esc_end, TOK_STRING_ESCAPE);
            push_run(out, esc_end, esc_end + 1, TOK_STRING);
            return esc_end + 1;
        }
    }
    if let Some(ch) = line[i + 1..].chars().next()
        && ch != '\\'
        && ch != '\''
    {
        let after_ch = i + 1 + ch.len_utf8();
        if bytes.get(after_ch) == Some(&b'\'') {
            push_run(out, i, after_ch + 1, TOK_STRING);
            return after_ch + 1;
        }
    }
    let ident_end = scan_strict_ident(line, i + 1);
    if ident_end > i + 1 {
        if bytes.get(ident_end) == Some(&b'\'') {
            push_run(out, i, ident_end + 1, TOK_STRING);
            return ident_end + 1;
        }
        let is_label_colon =
            bytes.get(ident_end) == Some(&b':') && bytes.get(ident_end + 1) != Some(&b':');
        let lifetime_prefix = matches!(prev_non_ws, b'&' | b'<');
        if is_label_colon || lifetime_prefix {
            push_run(out, i, ident_end, TOK_LABEL);
            return ident_end;
        }
        if let Some(close) = find_single_quote_close(line, i) {
            let next_is_ident = scan_strict_ident(line, close + 1) > close + 1;
            if !next_is_ident && !is_char_literal_at(line, close) {
                return emit_single_quoted_string(line, i, close, out);
            }
        }
        push_run(out, i, ident_end, TOK_LABEL);
        return ident_end;
    }
    if let Some(close) = find_single_quote_close(line, i) {
        return emit_single_quoted_string(line, i, close, out);
    }
    i + 1
}

fn emit_single_quoted_string(
    line: &str,
    open: usize,
    close: usize,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> usize {
    let bytes = line.as_bytes();
    let mut seg = open;
    let mut j = open + 1;
    while j < close {
        if bytes[j] == b'\\' {
            push_run(out, seg, j, TOK_STRING);
            let esc_end = scan_escape(line, j).min(close);
            push_run(out, j, esc_end, TOK_STRING_ESCAPE);
            j = esc_end;
            seg = j;
        } else {
            j += 1;
        }
    }
    push_run(out, seg, close + 1, TOK_STRING);
    close + 1
}

pub(super) fn try_prefixed_literal(
    line: &str,
    i: usize,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> Option<(usize, ScanState)> {
    let bytes = line.as_bytes();
    let prefix_len = match (bytes[i], bytes.get(i + 1)) {
        (b'b' | b'c' | b'f', Some(&b'r')) | (b'r', Some(&(b'b' | b'f'))) => 2,
        (b'r' | b'b' | b'c' | b'f', _) => 1,
        _ => return None,
    };
    let p_end = i + prefix_len;
    let has_r = bytes[i] == b'r' || bytes.get(i + 1) == Some(&b'r');

    if has_r && bytes.get(p_end) == Some(&b'#') {
        let mut hashes = 0usize;
        while hashes < 16 && bytes.get(p_end + hashes) == Some(&b'#') {
            hashes += 1;
        }
        if bytes.get(p_end + hashes) == Some(&b'"') {
            let mut k = p_end + hashes + 1;
            while k + hashes < bytes.len() {
                if bytes[k] == b'"' && bytes[k + 1..k + 1 + hashes].iter().all(|&h| h == b'#') {
                    let end = k + 1 + hashes;
                    push_run(out, i, end, TOK_STRING);
                    return Some((end, ScanState::Line(LineState::Normal)));
                }
                k += 1;
            }
        }
        return None;
    }

    match bytes.get(p_end) {
        Some(&b'"') => {
            if bytes[p_end..].starts_with(b"\"\"\"") {
                push_run(out, i, p_end + 3, TOK_STRING);
                Some((p_end + 3, ScanState::Line(LineState::TripleDoubleQuote)))
            } else if has_r {
                let mut k = p_end + 1;
                while k < bytes.len() && bytes[k] != b'"' {
                    k += 1;
                }
                let end = (k + 1).min(bytes.len());
                push_run(out, i, end, TOK_STRING);
                Some((end, ScanState::Line(LineState::Normal)))
            } else {
                push_run(out, i, p_end + 1, TOK_STRING);
                Some((p_end + 1, ScanState::SingleLineDoubleQuote))
            }
        }
        Some(&b'\'') if prefix_len == 1 && bytes[i] == b'b' && is_char_literal_at(line, p_end) => {
            push_run(out, i, p_end, TOK_STRING);
            let end = scan_single_quote_or_lifetime(line, p_end, b'b', out);
            Some((end, ScanState::Line(LineState::Normal)))
        }
        _ => None,
    }
}

pub(super) fn try_hash_attribute(bytes: &[u8], i: usize) -> Option<usize> {
    let bracket_at = if bytes.get(i + 1) == Some(&b'[') {
        i + 1
    } else if bytes.get(i + 1) == Some(&b'!') && bytes.get(i + 2) == Some(&b'[') {
        i + 2
    } else {
        return None;
    };
    let mut depth = 1u32;
    let mut j = bracket_at + 1;
    let mut in_str = false;
    while j < bytes.len() {
        let b = bytes[j];
        if in_str {
            if b == b'\\' {
                j = (j + 2).min(bytes.len());
                continue;
            }
            if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j + 1);
                    }
                }
                _ => {}
            }
        }
        j += 1;
    }
    let mut end = bracket_at + 1;
    while end < bytes.len() && (is_ascii_ident_continue(bytes[end]) || bytes[end] == b':') {
        end += 1;
    }
    Some(end)
}

pub(super) fn try_hex_color(bytes: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
        j += 1;
    }
    if !matches!(j - (i + 1), 3 | 4 | 6 | 8)
        || bytes.get(j).is_some_and(|&b| is_ascii_ident_continue(b))
    {
        return None;
    }
    Some(j)
}

pub(super) fn try_hash_directive(bytes: &[u8], i: usize) -> Option<(usize, bool)> {
    let start = i + 1;
    if !bytes.get(start).is_some_and(|&b| b.is_ascii_lowercase() || b == b'_') {
        return None;
    }
    let mut end = start + 1;
    while end < bytes.len()
        && (bytes[end].is_ascii_lowercase() || bytes[end].is_ascii_digit() || bytes[end] == b'_')
    {
        end += 1;
    }
    if bytes.get(end).is_some_and(|&b| is_ascii_ident_continue(b)) {
        return None;
    }
    let word = std::str::from_utf8(&bytes[start..end]).ok()?;
    if PREPROC_DIRECTIVES.binary_search(&word).is_ok() {
        let is_odin_attr = matches!(
            word,
            "align"
                | "assert"
                | "bounds_check"
                | "caller_location"
                | "config"
                | "force_inline"
                | "force_no_inline"
                | "load"
                | "location"
                | "no_bounds_check"
                | "optional_ok"
                | "packed"
                | "partial"
                | "raw_union"
                | "shared_nil"
                | "simd"
                | "soa"
                | "type"
        );
        return Some((end, is_odin_attr));
    }
    None
}

pub(super) fn scan_number(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut j = start;
    if bytes[start] == b'0'
        && let Some(&prefix) = bytes.get(start + 1)
    {
        match prefix {
            b'x' | b'X' => {
                j += 2;
                while j < len && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'_') {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'.') && bytes.get(j + 1).is_some_and(u8::is_ascii_hexdigit) {
                    j += 1;
                    while j < len && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'_') {
                        j += 1;
                    }
                }
                if matches!(bytes.get(j), Some(&b'p' | &b'P')) {
                    j = consume_exponent(bytes, j);
                }
                return consume_number_suffix(bytes, j);
            }
            b'b' | b'B' => {
                j += 2;
                while j < len && matches!(bytes[j], b'0' | b'1' | b'_') {
                    j += 1;
                }
                return consume_number_suffix(bytes, j);
            }
            b'o' | b'O' => {
                j += 2;
                while j < len && (matches!(bytes[j], b'0'..=b'7') || bytes[j] == b'_') {
                    j += 1;
                }
                return consume_number_suffix(bytes, j);
            }
            _ => {}
        }
    }
    while j < len && (bytes[j].is_ascii_digit() || bytes[j] == b'_') {
        j += 1;
    }
    if bytes.get(j) == Some(&b'.') && bytes.get(j + 1).is_some_and(u8::is_ascii_digit) {
        j += 1;
        while j < len && (bytes[j].is_ascii_digit() || bytes[j] == b'_') {
            j += 1;
        }
    }
    if matches!(bytes.get(j), Some(&b'e' | &b'E')) {
        j = consume_exponent(bytes, j);
    }
    consume_number_suffix(bytes, j)
}

fn consume_exponent(bytes: &[u8], exp_at: usize) -> usize {
    let mut k = exp_at + 1;
    if matches!(bytes.get(k), Some(&b'+' | &b'-')) {
        k += 1;
    }
    if !bytes.get(k).is_some_and(u8::is_ascii_digit) {
        return exp_at;
    }
    while k < bytes.len() && (bytes[k].is_ascii_digit() || bytes[k] == b'_') {
        k += 1;
    }
    k
}

#[inline]
fn consume_number_suffix(bytes: &[u8], mut j: usize) -> usize {
    if bytes.get(j).is_some_and(|&b| is_ascii_ident_start(b)) {
        j += 1;
        while j < bytes.len() && is_ascii_ident_continue(bytes[j]) {
            j += 1;
        }
    }
    j
}

#[inline]
pub(super) fn is_call_suffix(bytes: &[u8], end: usize) -> bool {
    match bytes.get(end) {
        Some(&b'(') => true,
        Some(&b':') => bytes[end..].starts_with(b"::<"),
        Some(&b'!') => matches!(bytes.get(end + 1), Some(&b'(' | &b'[' | &b'{' | &b'<')),
        _ => false,
    }
}

pub(super) fn classify_ident(
    word: &str,
    line_bytes: &[u8],
    end: usize,
    ctx: LexCtx,
) -> (Token, bool) {
    if ctx.after_dot {
        if word == "await" {
            return (TOK_KEYWORD_CONTROL, false);
        }
        if is_call_suffix(line_bytes, end) {
            return (TOK_FUNCTION, false);
        }
        if is_screaming_snake(word.as_bytes()) {
            return (TOK_CONSTANT, false);
        }
        if is_pascal_case(word.as_bytes()) {
            return (TOK_TYPE, false);
        }
        return (Token::NONE, false);
    }
    if CONTROL_KEYWORDS.binary_search(&word).is_ok() {
        return (TOK_KEYWORD_CONTROL, false);
    }
    if BUILTIN_CONSTANTS.binary_search(&word).is_ok() {
        return (TOK_CONSTANT_BUILTIN, false);
    }
    if KEYWORDS.binary_search(&word).is_ok() {
        let is_fn_def =
            matches!(word, "def" | "fn" | "fun" | "func" | "function" | "macro" | "proc" | "sub");
        return (TOK_KEYWORD, is_fn_def);
    }
    if BUILTIN_TYPES.binary_search(&word).is_ok() {
        return (TOK_TYPE, false);
    }
    let wb = word.as_bytes();
    if is_screaming_snake(wb) {
        return (TOK_CONSTANT, false);
    }
    if is_pascal_case(wb) {
        return (TOK_TYPE, false);
    }
    if ctx.after_fn_kw || is_call_suffix(line_bytes, end) {
        return (TOK_FUNCTION, false);
    }
    (Token::NONE, false)
}

#[inline]
fn is_pascal_case(wb: &[u8]) -> bool {
    wb.len() >= 2 && wb[0].is_ascii_uppercase() && wb[1..].iter().any(u8::is_ascii_lowercase)
}

#[inline]
fn is_screaming_snake(wb: &[u8]) -> bool {
    wb.len() >= 2
        && wb.iter().all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && wb.iter().any(u8::is_ascii_uppercase)
}
