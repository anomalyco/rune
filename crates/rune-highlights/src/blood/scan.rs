//! Token-family scanners and keyword classification for [`super`].

use crate::Token;
use crate::auto::AutoRun;

use super::{
    CondState, ScanState, TOK_BOOLEAN, TOK_FUNCTION, TOK_KEYWORD, TOK_KEYWORD_CONTROL,
    TOK_KEYWORD_DECL, TOK_TYPE, TOK_TYPE_BUILTIN, TOK_VARIABLE_SPECIAL,
};

pub(super) fn classify_word(
    word: &[u8],
    bytes: &[u8],
    end: usize,
    prev: Option<u8>,
    state: &mut ScanState,
) -> Option<Token> {
    let blocked_prefix = matches!(prev, Some(b'.' | b'#' | b'$'));
    match word {
        // storage-type
        b"fn" | b"struct" | b"enum" | b"trait" | b"impl" | b"service" | b"layer" | b"bundle"
        | b"type" | b"test" | b"prop" | b"namespace" => Some(TOK_KEYWORD_DECL),
        // storage-modifier
        b"pub" | b"priv" | b"mut" | b"move" | b"view" | b"linear" | b"shareable" | b"extern"
        | b"default" | b"dyn" => Some(TOK_KEYWORD),
        // condition-head openers (control)
        b"if" | b"while" | b"match" | b"for" => {
            if !blocked_prefix && state.cond == CondState::None {
                state.cond = CondState::Head { group_depth: 0 };
            }
            Some(TOK_KEYWORD_CONTROL)
        }
        // keyword-control
        b"else" | b"loop" | b"in" | b"continue" | b"return" | b"break" | b"try" | b"catch"
        | b"defer" | b"errdefer" | b"provide" => Some(TOK_KEYWORD_CONTROL),
        // condition-head openers (other)
        b"requires" | b"ensures" => {
            if !blocked_prefix && state.cond == CondState::None {
                state.cond = CondState::Head { group_depth: 0 };
            }
            Some(TOK_KEYWORD)
        }
        // keyword-other
        b"let" | b"const" | b"needs" | b"fails" | b"where" | b"from" | b"is" | b"assert"
        | b"fail" | b"quote" => Some(TOK_KEYWORD),
        // constant-language
        b"true" | b"false" => Some(TOK_BOOLEAN),
        // self
        b"self" | b"Self" => Some(TOK_VARIABLE_SPECIAL),
        // contextual concurrency keywords
        b"scope" if !blocked_prefix && !state.in_bare_cond_head() && is_scope_kw(bytes, end) => {
            Some(TOK_KEYWORD_CONTROL)
        }
        b"with_timeout"
            if !blocked_prefix
                && !state.in_bare_cond_head()
                && bytes.get(skip_ws(bytes, end)) == Some(&b'(') =>
        {
            Some(TOK_KEYWORD_CONTROL)
        }
        b"fork" | b"all" | b"race_ok" | b"race"
            if !blocked_prefix
                && !state.in_bare_cond_head()
                && bytes.get(skip_ws(bytes, end)) == Some(&b'{') =>
        {
            Some(TOK_KEYWORD_CONTROL)
        }
        // scalar/primitive types (not preceded by `.`)
        b"bool" | b"str" | b"u8" | b"u16" | b"u32" | b"u64" | b"i8" | b"i16" | b"i32" | b"i64"
        | b"f16" | b"f32" | b"f64"
            if prev != Some(b'.') =>
        {
            Some(TOK_TYPE_BUILTIN)
        }
        b"simd" | b"buf" if bytes.get(skip_ws(bytes, end)) == Some(&b'<') => Some(TOK_TYPE_BUILTIN),
        _ if word[0].is_ascii_uppercase() => Some(TOK_TYPE),
        _ if bytes.get(skip_ws(bytes, end)) == Some(&b'(') => Some(TOK_FUNCTION),
        _ => None,
    }
}

fn is_scope_kw(bytes: &[u8], after: usize) -> bool {
    let p = skip_ws(bytes, after);
    match bytes.get(p) {
        Some(b'{') => true,
        Some(b'(') => {
            let p = skip_ws(bytes, p + 1);
            let Some(rest) = bytes.get(p..) else {
                return false;
            };
            if !rest.starts_with(b"max_concurrency") {
                return false;
            }
            bytes.get(skip_ws(bytes, p + b"max_concurrency".len())) == Some(&b'=')
        }
        _ => false,
    }
}

pub(super) fn scan_attribute(bytes: &[u8], start: usize) -> Option<usize> {
    let mut p = start + 1;
    if bytes.get(p) == Some(&b'#') {
        p += 1;
    }
    if !bytes.get(p).is_some_and(|&c| is_ident_start(c)) {
        return None;
    }
    p = scan_ident_end(bytes, p + 1);
    while bytes.get(p) == Some(&b'.') && bytes.get(p + 1).is_some_and(|&c| is_ident_start(c)) {
        p = scan_ident_end(bytes, p + 2);
    }
    Some(p)
}

pub(super) fn scan_raw_string_open(bytes: &[u8], start: usize) -> Option<(usize, u8)> {
    let mut hashes = 0usize;
    let p = start + 1;
    while hashes <= usize::from(u8::MAX) && bytes.get(p + hashes) == Some(&b'#') {
        hashes += 1;
    }
    if hashes <= usize::from(u8::MAX) && bytes.get(p + hashes) == Some(&b'"') {
        Some((p + hashes + 1, hashes as u8))
    } else {
        None
    }
}

/// Matches `\\(["'\\nrt0]|x[0-9a-fA-F]{2}|u\{\+?[0-9a-fA-F]+\})` starting at `bytes[i] == b'\\'`.
pub(super) fn scan_escape(bytes: &[u8], i: usize) -> Option<usize> {
    let next = *bytes.get(i + 1)?;
    match next {
        b'"' | b'\'' | b'\\' | b'n' | b'r' | b't' | b'0' => Some(i + 2),
        b'x' => {
            if bytes.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
                && bytes.get(i + 3).is_some_and(u8::is_ascii_hexdigit)
            {
                Some(i + 4)
            } else {
                None
            }
        }
        b'u' if bytes.get(i + 2) == Some(&b'{') => {
            let mut p = i + 3;
            if bytes.get(p) == Some(&b'+') {
                p += 1;
            }
            let digits_start = p;
            while bytes.get(p).is_some_and(u8::is_ascii_hexdigit) {
                p += 1;
            }
            if p > digits_start && bytes.get(p) == Some(&b'}') {
                Some(p + 1)
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(super) fn scan_char_literal(line: &str, i: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let next = *bytes.get(i + 1)?;
    let body_end = match next {
        b'\\' => scan_escape(bytes, i + 1)?,
        b'\'' | b'\n' | b'\r' => return None,
        _ => i + 1 + next_char_len(line, i + 1),
    };
    (bytes.get(body_end) == Some(&b'\'')).then_some(body_end + 1)
}

pub(super) fn scan_number(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes[start] == b'0'
        && let Some(&radix) = bytes.get(start + 1)
    {
        let pred: Option<fn(u8) -> bool> = match radix {
            b'x' | b'X' => Some(|c| c.is_ascii_hexdigit()),
            b'o' | b'O' => Some(|c| matches!(c, b'0'..=b'7')),
            b'b' | b'B' => Some(|c| matches!(c, b'0' | b'1')),
            _ => None,
        };
        if let Some(is_digit) = pred {
            let digits_end = scan_digits_sep(bytes, start + 2, is_digit)?;
            let end = scan_int_suffix(bytes, digits_end).unwrap_or(digits_end);
            return at_word_end(bytes, end).then_some(end);
        }
    }

    let is_dec = |c: u8| c.is_ascii_digit();
    let int_end = scan_digits_sep(bytes, start, is_dec)?;
    let mut p = int_end;
    let mut is_float = false;

    if bytes.get(p) == Some(&b'.')
        && let Some(frac_end) = scan_digits_sep(bytes, p + 1, is_dec)
    {
        p = frac_end;
        is_float = true;
    }
    if matches!(bytes.get(p), Some(b'e' | b'E')) {
        let mut ep = p + 1;
        if matches!(bytes.get(ep), Some(b'+' | b'-')) {
            ep += 1;
        }
        if let Some(exp_end) = scan_digits_sep(bytes, ep, is_dec) {
            p = exp_end;
            is_float = true;
        }
    }

    // Optional `_?(?:f32|f64)` float suffix (`f16` literal suffix is refused).
    let suf_start = if bytes.get(p) == Some(&b'_') {
        p + 1
    } else {
        p
    };
    if matches!(bytes.get(suf_start..suf_start + 3), Some(b"f32" | b"f64"))
        && at_word_end(bytes, suf_start + 3)
    {
        return Some(suf_start + 3);
    }

    if is_float {
        if at_word_end(bytes, p) {
            return Some(p);
        }
        // E.g. `1.0f16`: `1` ends at `.` (a word boundary), leaving `.` and `0f16` separate.
        return at_word_end(bytes, int_end).then_some(int_end);
    }

    let end = scan_int_suffix(bytes, int_end).unwrap_or(int_end);
    at_word_end(bytes, end).then_some(end)
}

/// Matches `D(?:[D_]*D)?` (starts and ends on a digit, allowing internal underscores).
fn scan_digits_sep(bytes: &[u8], start: usize, is_digit: fn(u8) -> bool) -> Option<usize> {
    if !bytes.get(start).is_some_and(|&c| is_digit(c)) {
        return None;
    }
    let mut p = start + 1;
    let mut last_digit_end = p;
    while let Some(&c) = bytes.get(p) {
        if is_digit(c) {
            p += 1;
            last_digit_end = p;
        } else if c == b'_' {
            p += 1;
        } else {
            break;
        }
    }
    Some(last_digit_end)
}

fn scan_int_suffix(bytes: &[u8], p: usize) -> Option<usize> {
    if matches!(
        bytes.get(p..p + 3),
        Some(b"u16" | b"u32" | b"u64" | b"i16" | b"i32" | b"i64")
    ) {
        Some(p + 3)
    } else if matches!(bytes.get(p..p + 2), Some(b"u8" | b"i8")) {
        Some(p + 2)
    } else {
        None
    }
}

pub(super) fn scan_operator_len(bytes: &[u8], i: usize) -> Option<usize> {
    let b0 = bytes[i];
    let b1 = bytes.get(i + 1).copied();
    let b2 = bytes.get(i + 2).copied();
    if matches!(
        (b0, b1, b2),
        (b'<', Some(b'<'), Some(b'='))
            | (b'>', Some(b'>'), Some(b'='))
            | (b'.', Some(b'.'), Some(b'=' | b'.'))
    ) {
        return Some(3);
    }
    if matches!(
        (b0, b1),
        (b'-', Some(b'>'))
            | (b'=', Some(b'>' | b'='))
            | (b'!', Some(b'='))
            | (b'<', Some(b'=' | b'<'))
            | (b'>', Some(b'=' | b'>'))
            | (b'&', Some(b'&' | b'='))
            | (b'|', Some(b'|' | b'='))
            | (b'?', Some(b'?'))
            | (b'.', Some(b'.'))
            | (b'+' | b'-' | b'*' | b'/' | b'%' | b'^', Some(b'='))
    ) {
        return Some(2);
    }
    if matches!(
        b0,
        b'+' | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'&'
            | b'|'
            | b'^'
            | b'!'
            | b'~'
            | b'='
            | b'<'
            | b'>'
            | b'.'
            | b'?'
    ) {
        return Some(1);
    }
    None
}

#[inline]
pub(super) fn is_assign_prefix_byte(b: u8) -> bool {
    matches!(
        b,
        b'=' | b'!' | b'<' | b'>' | b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' | b'.'
    )
}

#[inline]
pub(super) fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
pub(super) fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn at_word_end(bytes: &[u8], p: usize) -> bool {
    bytes.get(p).is_none_or(|&c| !is_word(c))
}

#[inline]
pub(super) fn scan_ident_end(bytes: &[u8], mut p: usize) -> usize {
    while p < bytes.len() && is_word(bytes[p]) {
        p += 1;
    }
    p
}

#[inline]
fn skip_ws(bytes: &[u8], mut p: usize) -> usize {
    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
        p += 1;
    }
    p
}

#[inline]
pub(super) fn next_char_len(line: &str, i: usize) -> usize {
    if line.as_bytes()[i] < 0x80 {
        1
    } else {
        line[i..].chars().next().map_or(1, char::len_utf8)
    }
}

#[inline]
pub(super) fn ceil_char_boundary(line: &str, pos: usize) -> usize {
    let mut p = pos.min(line.len());
    while p < line.len() && !line.is_char_boundary(p) {
        p += 1;
    }
    p
}

#[inline]
pub(super) fn push_run(out: &mut Vec<AutoRun>, start: usize, end: usize, token: Token) {
    if start >= end {
        return;
    }
    let (Ok(s), Ok(e)) = (u32::try_from(start), u32::try_from(end)) else {
        return;
    };
    if let Some(last) = out.last_mut()
        && last.end == s
        && last.token == token
    {
        last.end = e;
        return;
    }
    out.push(AutoRun {
        start: s,
        end: e,
        token,
    });
}
