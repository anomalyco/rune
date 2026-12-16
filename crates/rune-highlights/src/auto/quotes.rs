//! String, raw-string, character-literal, lifetime, and escape scanners for [`super`].

use super::scan::{is_ascii_ident_continue, push_run, scan_strict_ident};
use super::{AutoRun, LexCtx, LineState, ScanState, TOK_LABEL, TOK_STRING, TOK_STRING_ESCAPE};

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

pub(super) fn scan_raw_double_quote(
    line: &str,
    mut i: usize,
    budget_origin: usize,
    hashes: u8,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let need = hashes as usize;
    let seg_start = i;
    while i < len {
        #[cfg(test)]
        super::record_scan_ops(1);
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
        {
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::Line(LineState::RawDoubleQuote { hashes }));
        }
        if bytes[i] == b'"' {
            let mut got = 0usize;
            while got < need && bytes.get(i + 1 + got) == Some(&b'#') {
                got += 1;
            }
            #[cfg(test)]
            super::record_scan_ops(got);
            if got == need {
                i += 1 + need;
                push_run(out, seg_start, i, TOK_STRING);
                return (i, ScanState::Line(LineState::Normal));
            }
            i += 1 + got;
        } else if bytes[i] < 0x80 {
            i += 1;
        } else {
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    push_run(out, seg_start, len, TOK_STRING);
    (len, ScanState::Line(LineState::RawDoubleQuote { hashes }))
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

pub(super) fn scan_single_quote(
    line: &str,
    mut seg_start: usize,
    mut i: usize,
    close: usize,
    budget_origin: usize,
    max_bytes: Option<usize>,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let end = close.min(len);
    while i < end {
        if let Some(limit) = max_bytes
            && i > budget_origin
            && i - budget_origin >= limit
            && line.is_char_boundary(i)
            && let Ok(close_u32) = u32::try_from(end)
        {
            push_run(out, seg_start, i, TOK_STRING);
            return (i, ScanState::SingleLineSingleQuote { close: close_u32 });
        }
        match bytes[i] {
            b'\\' => {
                push_run(out, seg_start, i, TOK_STRING);
                let esc_end = scan_escape(line, i).min(end);
                push_run(out, i, esc_end, TOK_STRING_ESCAPE);
                i = esc_end;
                seg_start = i;
            }
            b if b < 0x80 => i += 1,
            _ => i += line[i..].chars().next().map_or(1, char::len_utf8),
        }
    }
    let finish = if close < len { close + 1 } else { len };
    push_run(out, seg_start, finish, TOK_STRING);
    (finish, ScanState::Line(LineState::Normal))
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
pub(super) fn char_literal_end_at(line: &str, at: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    if bytes.get(at) != Some(&b'\'') {
        return None;
    }
    let inner_end = match *bytes.get(at + 1)? {
        b'\'' => return None,
        b'\\' => scan_escape(line, at + 1),
        b if b < 0x80 => at + 2,
        _ => at + 1 + line[at + 1..].chars().next().map_or(1, char::len_utf8),
    };
    (bytes.get(inner_end) == Some(&b'\'')).then_some(inner_end + 1)
}

#[inline]
pub(super) fn is_word_char_before(line: &str, idx: usize) -> bool {
    if idx == 0 {
        return false;
    }
    let prev = line.as_bytes()[idx - 1];
    if prev < 0x80 {
        is_ascii_ident_continue(prev)
    } else {
        line[..idx].chars().next_back().is_some_and(rune_unicode::is_xid_continue)
    }
}

#[inline]
fn is_word_char_at(line: &str, idx: usize) -> bool {
    let bytes = line.as_bytes();
    let Some(&b) = bytes.get(idx) else {
        return false;
    };
    if b < 0x80 {
        is_ascii_ident_continue(b)
    } else {
        line[idx..].chars().next().is_some_and(rune_unicode::is_xid_continue)
    }
}

fn can_open_char_literal_at(line: &str, at: usize) -> bool {
    let Some(lit_end) = char_literal_end_at(line, at) else {
        return false;
    };
    let bytes = line.as_bytes();
    if is_word_char_before(line, at) {
        let standalone_b = bytes[at - 1] == b'b' && !is_word_char_before(line, at - 1);
        if !standalone_b {
            return false;
        }
    }
    if is_word_char_at(line, lit_end) || matches!(bytes.get(lit_end), Some(&b'\'' | &b'\\')) {
        return false;
    }
    let mut j = lit_end;
    while j < bytes.len() {
        match bytes[j] {
            b'/' if matches!(bytes.get(j + 1), Some(&b'/' | &b'*')) => return true,
            b'"' => {
                j += 1;
                while j < bytes.len() {
                    if bytes[j] == b'\\' {
                        j = scan_escape(line, j);
                    } else if bytes[j] == b'"' {
                        j += 1;
                        break;
                    } else {
                        j += 1;
                    }
                }
            }
            b'\\' => j = scan_escape(line, j),
            b'\'' => {
                let is_lifetime = scan_strict_ident(line, j + 1) > j + 1;
                return is_lifetime || find_single_quote_close(line, j).is_some();
            }
            _ => j += 1,
        }
    }
    true
}

fn find_single_quote_close(line: &str, open: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut j = open + 1;
    while j < bytes.len() {
        #[cfg(test)]
        super::record_scan_ops(1);
        match bytes[j] {
            b'\\' => j = scan_escape(line, j),
            b'\'' => return Some(j),
            _ => j += 1,
        }
    }
    None
}

fn cached_single_quote_close(line: &str, open: usize, ctx: &mut LexCtx) -> Option<(usize, bool)> {
    if ctx.no_sq_close {
        return None;
    }
    let cached = ctx.sq_next_close as usize;
    if cached > open {
        return Some((cached, ctx.sq_close_opens_char));
    }
    match find_single_quote_close(line, open) {
        Some(close) => {
            let opens_char = can_open_char_literal_at(line, close);
            ctx.sq_blocker_checked = false;
            ctx.sq_last_blocker = u32::MAX;
            if let Ok(close_u32) = u32::try_from(close) {
                ctx.sq_next_close = close_u32;
                ctx.sq_close_opens_char = opens_char;
            }
            Some((close, opens_char))
        }
        None => {
            ctx.no_sq_close = true;
            None
        }
    }
}

fn last_ident_single_quote_blocker(line: &str, ident_end: usize, close: usize) -> Option<usize> {
    let bytes = line.as_bytes();
    let limit = close.min(bytes.len());
    let mut last = None;
    let mut j = ident_end;
    while j < limit {
        #[cfg(test)]
        super::record_scan_ops(1);
        let b = bytes[j];
        if b == b'\\' {
            j = scan_escape(line, j).min(limit);
            continue;
        }
        let preceded_by_ws = j > 0 && bytes[j - 1].is_ascii_whitespace();
        let is_blocker = match b {
            b'"' | b'`' | b'{' | b'}' | b';' => true,
            b'/' => {
                j + 1 < limit
                    && (bytes[j + 1] == b'*' || (preceded_by_ws && bytes[j + 1] == b'/'))
            }
            b'-' => preceded_by_ws && j + 1 < limit && bytes[j + 1] == b'-',
            b'#' => preceded_by_ws,
            _ => false,
        };
        if is_blocker {
            last = Some(j);
        }
        j += 1;
    }
    last
}

fn can_close_ident_single_quote(
    line: &str,
    ident_end: usize,
    close: usize,
    ctx: &mut LexCtx,
) -> bool {
    if ctx.sq_blocker_checked && ctx.sq_next_close as usize == close {
        return ctx.sq_last_blocker == u32::MAX || (ctx.sq_last_blocker as usize) < ident_end;
    }
    let last = last_ident_single_quote_blocker(line, ident_end, close);
    if let Ok(close_u32) = u32::try_from(close)
        && ctx.sq_next_close == close_u32
    {
        ctx.sq_last_blocker = last.map_or(u32::MAX, |idx| idx as u32);
        ctx.sq_blocker_checked = true;
    }
    last.is_none()
}

fn start_single_quoted_string(
    line: &str,
    open: usize,
    close: usize,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    if let Ok(close_u32) = u32::try_from(close) {
        push_run(out, open, open + 1, TOK_STRING);
        (open + 1, ScanState::SingleLineSingleQuote { close: close_u32 })
    } else {
        scan_single_quote(line, open, open + 1, close, open, None, out)
    }
}

pub(super) fn scan_single_quote_or_lifetime(
    line: &str,
    i: usize,
    ctx: &mut LexCtx,
    out: &mut Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    if bytes.get(i + 1) == Some(&b'\'') {
        push_run(out, i, i + 2, TOK_STRING);
        return (i + 2, ScanState::Line(LineState::Normal));
    }
    if bytes.get(i + 1) == Some(&b'\\') {
        let esc_end = scan_escape(line, i + 1);
        if bytes.get(esc_end) == Some(&b'\'') {
            push_run(out, i, i + 1, TOK_STRING);
            push_run(out, i + 1, esc_end, TOK_STRING_ESCAPE);
            push_run(out, esc_end, esc_end + 1, TOK_STRING);
            return (esc_end + 1, ScanState::Line(LineState::Normal));
        }
    }
    if let Some(ch) = line[i + 1..].chars().next()
        && ch != '\\'
        && ch != '\''
    {
        let after_ch = i + 1 + ch.len_utf8();
        if bytes.get(after_ch) == Some(&b'\'') {
            push_run(out, i, after_ch + 1, TOK_STRING);
            return (after_ch + 1, ScanState::Line(LineState::Normal));
        }
    }
    let ident_end = scan_strict_ident(line, i + 1);
    if ident_end > i + 1 {
        if bytes.get(ident_end) == Some(&b'\'') {
            return start_single_quoted_string(line, i, ident_end, out);
        }
        let is_label_colon =
            bytes.get(ident_end) == Some(&b':') && bytes.get(ident_end + 1) != Some(&b':');
        let lifetime_prefix =
            ctx.in_lifetime_params || matches!(ctx.prev_non_ws, b'&' | b'<');
        if is_label_colon || lifetime_prefix {
            if ctx.prev_non_ws == b'<' {
                ctx.in_lifetime_params = true;
            }
            push_run(out, i, ident_end, TOK_LABEL);
            return (ident_end, ScanState::Line(LineState::Normal));
        }
        if let Some((close, opens_char)) = cached_single_quote_close(line, i, ctx) {
            let next_is_ident = scan_strict_ident(line, close + 1) > close + 1;
            if !next_is_ident
                && !opens_char
                && can_close_ident_single_quote(line, ident_end, close, ctx)
            {
                return start_single_quoted_string(line, i, close, out);
            }
        }
        push_run(out, i, ident_end, TOK_LABEL);
        return (ident_end, ScanState::Line(LineState::Normal));
    }
    if let Some((close, _)) = cached_single_quote_close(line, i, ctx) {
        return start_single_quoted_string(line, i, close, out);
    }
    (i + 1, ScanState::Line(LineState::Normal))
}

pub(super) fn try_prefixed_literal(
    line: &str,
    i: usize,
    ctx: &mut LexCtx,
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
        while hashes <= u8::MAX as usize && bytes.get(p_end + hashes) == Some(&b'#') {
            hashes += 1;
        }
        if hashes <= u8::MAX as usize && bytes.get(p_end + hashes) == Some(&b'"') {
            let open_end = p_end + hashes + 1;
            push_run(out, i, open_end, TOK_STRING);
            return Some((
                open_end,
                ScanState::Line(LineState::RawDoubleQuote { hashes: hashes as u8 }),
            ));
        }
        return None;
    }

    match bytes.get(p_end) {
        Some(&b'"') => {
            if bytes[p_end..].starts_with(b"\"\"\"") {
                push_run(out, i, p_end + 3, TOK_STRING);
                Some((p_end + 3, ScanState::Line(LineState::TripleDoubleQuote)))
            } else if has_r {
                push_run(out, i, p_end + 1, TOK_STRING);
                Some((p_end + 1, ScanState::Line(LineState::RawDoubleQuote { hashes: 0 })))
            } else {
                push_run(out, i, p_end + 1, TOK_STRING);
                Some((p_end + 1, ScanState::SingleLineDoubleQuote))
            }
        }
        Some(&b'\'')
            if prefix_len == 1 && bytes[i] == b'b' && char_literal_end_at(line, p_end).is_some() =>
        {
            push_run(out, i, p_end, TOK_STRING);
            Some(scan_single_quote_or_lifetime(line, p_end, ctx, out))
        }
        _ => None,
    }
}