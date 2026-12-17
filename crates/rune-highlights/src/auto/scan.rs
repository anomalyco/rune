//! Token-family scanners and sorted keyword/type/directive tables for [`super`].

use std::num::NonZeroU8;

use crate::Token;

use super::quotes::{char_literal_end_at, is_word_char_before};
use super::{
    AutoRun, BUILTIN_CONSTANTS, BUILTIN_TYPES, CONTROL_KEYWORDS, KEYWORDS, LexCtx, LineState,
    PREPROC_DIRECTIVES, ScanState, TOK_COMMENT, TOK_COMMENT_DOC, TOK_CONSTANT,
    TOK_CONSTANT_BUILTIN, TOK_FUNCTION, TOK_KEYWORD, TOK_KEYWORD_CONTROL, TOK_TYPE,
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
            if rune_unicode::is_xid_continue(ch) {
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
        if rune_unicode::is_xid_start(ch) {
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

const MAX_ATTR_SCAN: usize = 512;
const MAX_ATTR_DEPTH: u32 = 8;

#[inline]
fn can_start_raw_string(line: &str, r_at: usize) -> bool {
    if !is_word_char_before(line, r_at) {
        return true;
    }
    matches!(line.as_bytes()[r_at - 1], b'b' | b'c') && !is_word_char_before(line, r_at - 1)
}

fn scan_attr_raw_string(bytes: &[u8], r_at: usize, limit: usize) -> Option<usize> {
    let mut hashes = 0usize;
    while hashes <= u8::MAX as usize
        && r_at + 1 + hashes < limit
        && bytes[r_at + 1 + hashes] == b'#'
    {
        hashes += 1;
    }
    if hashes > u8::MAX as usize
        || r_at + 1 + hashes >= limit
        || bytes[r_at + 1 + hashes] != b'"'
    {
        return None;
    }
    let mut k = r_at + 2 + hashes;
    #[cfg(test)]
    super::record_scan_ops(hashes + 1);
    while k < limit {
        #[cfg(test)]
        super::record_scan_ops(1);
        if bytes[k] == b'"' {
            let mut got = 0usize;
            while got < hashes && k + 1 + got < limit && bytes[k + 1 + got] == b'#' {
                got += 1;
            }
            #[cfg(test)]
            super::record_scan_ops(got);
            if got == hashes {
                return Some(k + 1 + hashes);
            }
            k += 1 + got;
        } else {
            k += 1;
        }
    }
    Some(limit)
}

pub(super) fn try_hash_attribute(line: &str, i: usize, ctx: &mut LexCtx) -> Option<usize> {
    let bytes = line.as_bytes();
    let bracket_at = if bytes.get(i + 1) == Some(&b'[') {
        i + 1
    } else if bytes.get(i + 1) == Some(&b'!') && bytes.get(i + 2) == Some(&b'[') {
        i + 2
    } else {
        return None;
    };
    let limit = bytes.len().min(i.saturating_add(MAX_ATTR_SCAN));
    let probe_start = (ctx.no_close_bracket_before as usize).max(bracket_at + 1);
    let mut probe = probe_start;
    while probe < limit && bytes[probe] != b']' {
        probe += 1;
    }
    #[cfg(test)]
    super::record_scan_ops(probe.saturating_sub(probe_start));
    ctx.no_close_bracket_before = (ctx.no_close_bracket_before as usize).max(probe) as u32;
    if (ctx.no_close_bracket_before as usize) < limit {
        let mut depth = 1u32;
        let mut j = bracket_at + 1;
        let mut in_str = false;
        while j < limit {
            #[cfg(test)]
            super::record_scan_ops(1);
            let b = bytes[j];
            if in_str {
                if b == b'\\' {
                    j = (j + 2).min(limit);
                    continue;
                }
                if b == b'"' {
                    in_str = false;
                }
            } else {
                match b {
                    b'"' => in_str = true,
                    b'/' if j + 1 < limit && bytes[j + 1] == b'/' => break,
                    b'/' if j + 1 < limit && bytes[j + 1] == b'*' => {
                        let mut cdepth = 1u32;
                        j += 2;
                        while j + 1 < limit && cdepth > 0 {
                            #[cfg(test)]
                            super::record_scan_ops(1);
                            if bytes[j] == b'/' && bytes[j + 1] == b'*' {
                                cdepth = cdepth.saturating_add(1);
                                j += 2;
                            } else if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                                cdepth -= 1;
                                j += 2;
                            } else {
                                j += 1;
                            }
                        }
                        if cdepth > 0 {
                            break;
                        }
                        continue;
                    }
                    b'\'' => {
                        if let Some(lit_end) = char_literal_end_at(line, j)
                            && lit_end <= limit
                        {
                            j = lit_end;
                            continue;
                        }
                    }
                    b'r' if can_start_raw_string(line, j) => {
                        if let Some(raw_end) = scan_attr_raw_string(bytes, j, limit) {
                            j = raw_end;
                            continue;
                        }
                    }
                    b'#' if bytes.get(j + 1) == Some(&b'[') => break,
                    b'[' => {
                        depth += 1;
                        if depth > MAX_ATTR_DEPTH {
                            break;
                        }
                    }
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
    }
    let ident_limit = bytes.len().min((bracket_at + 1).saturating_add(MAX_ATTR_SCAN));
    let mut end = bracket_at + 1;
    while end < ident_limit && (is_ascii_ident_continue(bytes[end]) || bytes[end] == b':') {
        end += 1;
    }
    #[cfg(test)]
    super::record_scan_ops(end - (bracket_at + 1));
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
