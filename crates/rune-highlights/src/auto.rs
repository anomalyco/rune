//! Universal zero-dependency lexical fallback highlighter (`Lang::AUTO`).
//!
//! Tokenizes unrecognized programming, shader, query, and schema languages (`.blood`, `.capnp`,
//! `.purs`, `.jison`, `.soy`, and unknown Markdown code fences) in linear `O(n)` time using
//! compact 2-byte per-line state so
//! both one-shot [`crate::Highlighter`] and incremental [`crate::HighlightSession`] (including
//! sub-line byte budgets and early state convergence) produce bit-exact Zed capture tokens.

mod quotes;
#[cfg(test)]
mod quotes_tests;
mod scan;

use std::cmp::Ordering;
use std::num::NonZeroU8;
use std::ops::Range;

use crate::Token;
use crate::langs::token_bytes_eq;
use crate::session::LineEnding;

use quotes::{
    resume_single_quote_probe, scan_double_quote, scan_multiline_string, scan_raw_double_quote,
    scan_single_quote, scan_single_quote_or_lifetime, try_prefixed_literal,
};
use scan::{
    classify_ident, floor_or_ceil_char_boundary, is_ascii_ident_start, is_call_suffix,
    is_value_end_byte, push_run, scan_ascii_or_unicode_ident, scan_block_comment, scan_ident_from,
    scan_number, scan_strict_ident, try_hash_attribute, try_hash_directive, try_hex_color,
};

pub(super) const TOK_ATTRIBUTE: Token = Token(1);
pub(super) const TOK_COMMENT: Token = Token(4);
pub(super) const TOK_COMMENT_DOC: Token = Token(5);
pub(super) const TOK_CONSTANT: Token = Token(6);
pub(super) const TOK_CONSTANT_BUILTIN: Token = Token(7);
pub(super) const TOK_FUNCTION: Token = Token(14);
pub(super) const TOK_KEYWORD: Token = Token(17);
pub(super) const TOK_KEYWORD_CONTROL: Token = Token(18);
pub(super) const TOK_LABEL: Token = Token(22);
pub(super) const TOK_NUMBER: Token = Token(24);
pub(super) const TOK_OPERATOR: Token = Token(25);
pub(super) const TOK_PREPROC: Token = Token(27);
pub(super) const TOK_PUNCT_BRACKET: Token = Token(32);
pub(super) const TOK_PUNCT_DELIMITER: Token = Token(35);
pub(super) const TOK_STRING: Token = Token(44);
pub(super) const TOK_STRING_ESCAPE: Token = Token(45);
pub(super) const TOK_TYPE: Token = Token(55);
pub(super) const TOK_VARIABLE: Token = Token(58);

const _: () = {
    assert!(token_bytes_eq(TOK_ATTRIBUTE.0, b"attribute"));
    assert!(token_bytes_eq(TOK_COMMENT.0, b"comment"));
    assert!(token_bytes_eq(TOK_COMMENT_DOC.0, b"comment.doc"));
    assert!(token_bytes_eq(TOK_CONSTANT.0, b"constant"));
    assert!(token_bytes_eq(TOK_CONSTANT_BUILTIN.0, b"constant.builtin"));
    assert!(token_bytes_eq(TOK_FUNCTION.0, b"function"));
    assert!(token_bytes_eq(TOK_KEYWORD.0, b"keyword"));
    assert!(token_bytes_eq(TOK_KEYWORD_CONTROL.0, b"keyword.control"));
    assert!(token_bytes_eq(TOK_LABEL.0, b"label"));
    assert!(token_bytes_eq(TOK_NUMBER.0, b"number"));
    assert!(token_bytes_eq(TOK_OPERATOR.0, b"operator"));
    assert!(token_bytes_eq(TOK_PREPROC.0, b"preproc"));
    assert!(token_bytes_eq(TOK_PUNCT_BRACKET.0, b"punctuation.bracket"));
    assert!(token_bytes_eq(TOK_PUNCT_DELIMITER.0, b"punctuation.delimiter"));
    assert!(token_bytes_eq(TOK_STRING.0, b"string"));
    assert!(token_bytes_eq(TOK_STRING_ESCAPE.0, b"string.escape"));
    assert!(token_bytes_eq(TOK_TYPE.0, b"type"));
    assert!(token_bytes_eq(TOK_VARIABLE.0, b"variable"));
};

/// Cross-line lexical state carried across line boundaries in [`Lang::AUTO`](crate::Lang::AUTO).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum LineState {
    #[default]
    Normal,
    /// Nested `/* ... */` block comment (`depth >= 1`, saturating at `u8::MAX`).
    BlockComment { depth: NonZeroU8, doc: bool },
    /// Multiline `""" ... """` string literal.
    TripleDoubleQuote,
    /// Multiline `''' ... '''` string literal.
    TripleSingleQuote,
    /// Multiline `` ` ... ` `` raw/template string literal.
    BacktickString,
    /// Multiline `r" ... "` or `r#" ... "#` raw string literal (`0..=255` `#` delimiters).
    RawDoubleQuote { hashes: u8 },
}

const _: () = assert!(size_of::<LineState>() <= 2);

/// Sub-phase for bounded lookahead after a candidate char literal closing a single quote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CharTailMode {
    Normal,
    DoubleQuote,
    FindQuote,
}

/// Resumable sub-line lookahead state for distinguishing `'ident` lifetimes from `'...'` strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SingleQuoteProbe {
    /// Scanning a leading strict identifier starting at `open + 1` up to `probe`.
    Ident { probe: u32 },
    /// Scanning for the next unescaped `'` from `probe`, tracking the latest blocker offset
    /// (`u32::MAX` when none has been seen) after `ident_end`.
    Close { ident_end: u32, probe: u32, last_blocker: u32 },
    /// Checking whether a candidate char literal at `close` can stand alone by scanning from `probe`.
    CharTail { ident_end: u32, close: u32, last_blocker: u32, probe: u32, mode: CharTailMode },
}

/// Sub-line resumable scanner state (adds single-line `"..."`, `'...'`, and line-comment preemption
/// without spilling single-line constructs across line boundaries).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScanState {
    Line(LineState),
    SingleLineDoubleQuote,
    SingleLineSingleQuote { close: u32 },
    SingleLineSingleQuoteProbe(SingleQuoteProbe),
    SingleLineLabel { end: u32 },
    SingleLineComment { doc: bool },
}

impl Default for ScanState {
    fn default() -> Self {
        Self::Line(LineState::Normal)
    }
}

impl ScanState {
    #[inline]
    pub(crate) const fn finish_line(self) -> LineState {
        match self {
            Self::Line(s) => s,
            Self::SingleLineDoubleQuote
            | Self::SingleLineSingleQuote { .. }
            | Self::SingleLineSingleQuoteProbe(_)
            | Self::SingleLineLabel { .. }
            | Self::SingleLineComment { .. } => LineState::Normal,
        }
    }
}

/// Intra-line context preserved across sub-line budget slices within a single line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LexCtx {
    pub(super) after_fn_kw: bool,
    pub(super) after_dot: bool,
    pub(super) in_lifetime_params: bool,
    pub(super) prev_non_ws: u8,
    pub(super) no_sq_close: bool,
    pub(super) sq_close_opens_char: bool,
    pub(super) sq_blocker_checked: bool,
    pub(super) no_close_bracket_before: u32,
    pub(super) sq_next_close: u32,
    pub(super) sq_last_blocker: u32,
}

impl LexCtx {
    #[inline]
    const fn advance(mut self, prev_non_ws: u8) -> Self {
        self.after_fn_kw = false;
        self.after_dot = false;
        if matches!(prev_non_ws, b'>' | b';' | b'{' | b'}' | b'(' | b')') {
            self.in_lifetime_params = false;
        }
        self.prev_non_ws = prev_non_ws;
        self
    }

    #[inline]
    const fn advance_fn(mut self, after_fn_kw: bool, prev_non_ws: u8) -> Self {
        self.after_fn_kw = after_fn_kw;
        self.after_dot = false;
        self.prev_non_ws = prev_non_ws;
        self
    }

    #[inline]
    const fn advance_dot(mut self) -> Self {
        self.after_fn_kw = false;
        self.after_dot = true;
        self.prev_non_ws = b'.';
        self
    }
}

#[cfg(test)]
thread_local! {
    static SCAN_OPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[inline]
pub(super) fn record_scan_ops(n: usize) {
    SCAN_OPS.with(|c| c.set(c.get().saturating_add(n)));
}

#[cfg(test)]
pub(crate) fn take_scan_ops() -> usize {
    SCAN_OPS.with(|c| c.replace(0))
}

/// Compact 12-byte line-relative token run (`start < end`, UTF-8 byte offsets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AutoRun {
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) token: Token,
}

/// Returns `true` when `name` explicitly names plain text, logs, prose markup, or other
/// non-code output. A plain tag stays plain even when Highlights has a lexer under that name.
pub(crate) fn is_plain_tag(name: &str) -> bool {
    PLAIN_TAGS.contains_ignore_ascii_case(name)
}

/// Splits the next line from `bytes[from..]`, returning `(line_end_byte, next_line_start_byte, ending)`.
#[inline]
pub(crate) fn next_line_span(bytes: &[u8], from: usize) -> (usize, usize, LineEnding) {
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => return (i, i + 1, LineEnding::Lf),
            b'\r' => {
                return if bytes.get(i + 1) == Some(&b'\n') {
                    (i, i + 2, LineEnding::Crlf)
                } else {
                    (i, i + 1, LineEnding::Cr)
                };
            }
            _ => i += 1,
        }
    }
    (bytes.len(), bytes.len(), LineEnding::None)
}

/// Stateless one-shot [`Lang::AUTO`](crate::Lang::AUTO) highlighting over `src`, appending token
/// runs to `out` without clearing it (allocates zero WebAssembly linear memory and matches
/// [`crate::HighlightSession`] token for token).
pub(crate) fn highlight_into(src: &str, out: &mut Vec<(Range<usize>, Token)>) {
    if src.is_empty() {
        return;
    }
    let bytes = src.as_bytes();
    out.reserve(src.len() / 6);
    let mut line_runs = Vec::new();
    let mut state = LineState::Normal;
    let mut line_start = 0usize;
    loop {
        let (line_end, next_start, ending) = next_line_span(bytes, line_start);
        let line = &src[line_start..line_end];
        line_runs.clear();
        let (_, end_scan, _) = lex_line_slice(
            line,
            0,
            ScanState::Line(state),
            LexCtx::default(),
            None,
            Some(&mut line_runs),
        );
        state = end_scan.finish_line();
        out.extend(
            line_runs
                .iter()
                .map(|r| (line_start + r.start as usize..line_start + r.end as usize, r.token)),
        );
        if ending == LineEnding::None {
            break;
        }
        line_start = next_start;
    }
}

/// Scans `line` starting at `start_byte` (`0 <= start_byte <= line.len()`), stopping either at
/// `line.len()` or once at least `max_bytes` bytes have been scanned on a token/UTF-8 boundary.
pub(crate) fn lex_line_slice(
    line: &str,
    start_byte: usize,
    mut state: ScanState,
    mut ctx: LexCtx,
    max_bytes: Option<usize>,
    mut out: Option<&mut Vec<AutoRun>>,
) -> (usize, ScanState, LexCtx) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = start_byte;
    let mut probe_bytes = 0usize;

    while i < len {
        #[cfg(test)]
        record_scan_ops(1);
        let advanced = i - start_byte;
        if let Some(limit) = max_bytes
            && (advanced > 0 || probe_bytes > 0)
            && advanced.saturating_add(probe_bytes) >= limit
        {
            break;
        }
        let step_max = max_bytes.map(|limit| limit.saturating_sub(probe_bytes));
        let probe_limit = max_bytes.map(|limit| limit.saturating_sub(advanced));
        match state {
            ScanState::Line(LineState::BlockComment { depth, doc }) => {
                let (next_i, next_state) =
                    scan_block_comment(line, i, start_byte, depth, doc, step_max, &mut out);
                i = next_i;
                state = next_state;
                if matches!(state, ScanState::Line(LineState::Normal)) {
                    ctx.after_fn_kw = false;
                    ctx.after_dot = false;
                }
            }
            ScanState::Line(
                delim @ (LineState::TripleDoubleQuote
                | LineState::TripleSingleQuote
                | LineState::BacktickString),
            ) => {
                let (next_i, next_state) =
                    scan_multiline_string(line, i, start_byte, delim, step_max, &mut out);
                i = next_i;
                state = next_state;
                if matches!(state, ScanState::Line(LineState::Normal)) {
                    ctx = ctx.advance(b'"');
                }
            }
            ScanState::Line(LineState::RawDoubleQuote { hashes }) => {
                let (next_i, next_state) =
                    scan_raw_double_quote(line, i, start_byte, hashes, step_max, &mut out);
                i = next_i;
                state = next_state;
                if matches!(state, ScanState::Line(LineState::Normal)) {
                    ctx = ctx.advance(b'"');
                }
            }
            ScanState::SingleLineDoubleQuote => {
                let (next_i, next_state) =
                    scan_double_quote(line, i, i, start_byte, step_max, &mut out);
                i = next_i;
                state = next_state;
                if matches!(state, ScanState::Line(LineState::Normal)) {
                    ctx = ctx.advance(b'"');
                }
            }
            ScanState::SingleLineSingleQuote { close } => {
                let (next_i, next_state) =
                    scan_single_quote(line, i, i, close as usize, start_byte, step_max, &mut out);
                i = next_i;
                state = next_state;
                if matches!(state, ScanState::Line(LineState::Normal)) {
                    ctx = ctx.advance(b'\'');
                }
            }
            ScanState::SingleLineSingleQuoteProbe(probe) => {
                let (next_i, next_state) = resume_single_quote_probe(
                    line,
                    i,
                    probe,
                    &mut ctx,
                    probe_limit,
                    &mut probe_bytes,
                    &mut out,
                );
                i = next_i;
                state = next_state;
                if matches!(state, ScanState::Line(LineState::Normal)) && i > 0 {
                    ctx = ctx.advance(bytes[i - 1]);
                }
            }
            ScanState::SingleLineLabel { end } => {
                let end = floor_or_ceil_char_boundary(line, (end as usize).min(len));
                if i >= end {
                    state = ScanState::Line(LineState::Normal);
                    continue;
                }
                let stop = match step_max {
                    Some(limit) if end - start_byte > limit => {
                        floor_or_ceil_char_boundary(line, start_byte.saturating_add(limit).max(i + 1))
                            .min(end)
                    }
                    _ => end,
                };
                push_run(&mut out, i, stop, TOK_LABEL);
                i = stop;
                if i >= end {
                    ctx = ctx.advance(bytes[i - 1]);
                    state = ScanState::Line(LineState::Normal);
                }
            }
            ScanState::SingleLineComment { doc } => {
                let tok = if doc { TOK_COMMENT_DOC } else { TOK_COMMENT };
                let end = match step_max {
                    Some(limit) if len - start_byte > limit => {
                        floor_or_ceil_char_boundary(line, start_byte.saturating_add(limit).max(i + 1))
                    }
                    _ => len,
                };
                push_run(&mut out, i, end, tok);
                i = end;
                if i >= len {
                    state = ScanState::Line(LineState::Normal);
                }
            }
            ScanState::Line(LineState::Normal) => {
                let b = bytes[i];

                if b.is_ascii_whitespace() {
                    i += 1;
                    while i < len && bytes[i].is_ascii_whitespace() {
                        if let Some(limit) = step_max
                            && i - start_byte >= limit
                        {
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }

                if b == b'/' {
                    if bytes.get(i + 1) == Some(&b'/') {
                        let doc = (bytes.get(i + 2) == Some(&b'/')
                            && bytes.get(i + 3) != Some(&b'/'))
                            || bytes.get(i + 2) == Some(&b'!');
                        state = ScanState::SingleLineComment { doc };
                        continue;
                    }
                    if bytes.get(i + 1) == Some(&b'*') {
                        let doc = bytes.get(i + 2) == Some(&b'!')
                            || (bytes.get(i + 2) == Some(&b'*')
                                && !matches!(bytes.get(i + 3), Some(&b'*' | &b'/')));
                        push_run(&mut out, i, i + 2, if doc { TOK_COMMENT_DOC } else { TOK_COMMENT });
                        i += 2;
                        state = ScanState::Line(LineState::BlockComment {
                            depth: NonZeroU8::MIN,
                            doc,
                        });
                        continue;
                    }
                }

                if b == b'-'
                    && bytes.get(i + 1) == Some(&b'-')
                    && !(i > 0 && is_value_end_byte(bytes[i - 1]))
                    && matches!(bytes.get(i + 2), None | Some(&b' ' | &b'\t' | &b'-' | &b'!' | &b'|'))
                {
                    let doc = matches!(bytes.get(i + 2), Some(&b'!' | &b'|'));
                    state = ScanState::SingleLineComment { doc };
                    continue;
                }

                if b == b'#' {
                    if let Some(attr_end) = try_hash_attribute(line, i, &mut ctx) {
                        push_run(&mut out, i, attr_end, TOK_ATTRIBUTE);
                        ctx = ctx.advance(bytes[attr_end - 1]);
                        i = attr_end;
                        continue;
                    }
                    if i == 0 && bytes.get(1) == Some(&b'!') {
                        state = ScanState::SingleLineComment { doc: false };
                        continue;
                    }
                    if let Some(hex_end) = try_hex_color(bytes, i) {
                        push_run(&mut out, i, hex_end, TOK_NUMBER);
                        ctx = ctx.advance(bytes[hex_end - 1]);
                        i = hex_end;
                        continue;
                    }
                    if i == 0 || bytes[i - 1].is_ascii_whitespace() {
                        if let Some((dir_end, is_attr)) = try_hash_directive(bytes, i) {
                            push_run(&mut out, i, dir_end, if is_attr { TOK_ATTRIBUTE } else { TOK_PREPROC });
                            ctx = ctx.advance(bytes[dir_end - 1]);
                            i = dir_end;
                        } else {
                            state = ScanState::SingleLineComment { doc: false };
                        }
                        continue;
                    }
                    push_run(&mut out, i, i + 1, TOK_OPERATOR);
                    ctx = ctx.advance(b'#');
                    i += 1;
                    continue;
                }

                if b == b'@' {
                    let ident_end = scan_strict_ident(line, i + 1);
                    if ident_end > i + 1 {
                        push_run(&mut out, i, ident_end, TOK_ATTRIBUTE);
                        ctx = ctx.advance(bytes[ident_end - 1]);
                        i = ident_end;
                        continue;
                    }
                    if ctx.prev_non_ws == 0 && matches!(bytes.get(i + 1), Some(&b'(' | &b'[')) {
                        push_run(&mut out, i, i + 1, TOK_ATTRIBUTE);
                    } else {
                        push_run(&mut out, i, i + 1, TOK_OPERATOR);
                    }
                    ctx = ctx.advance(b'@');
                    i += 1;
                    continue;
                }

                if b == b'"' {
                    if bytes[i..].starts_with(b"\"\"\"") {
                        push_run(&mut out, i, i + 3, TOK_STRING);
                        i += 3;
                        state = ScanState::Line(LineState::TripleDoubleQuote);
                    } else {
                        push_run(&mut out, i, i + 1, TOK_STRING);
                        i += 1;
                        state = ScanState::SingleLineDoubleQuote;
                    }
                    continue;
                }
                if b == b'`' {
                    push_run(&mut out, i, i + 1, TOK_STRING);
                    i += 1;
                    state = ScanState::Line(LineState::BacktickString);
                    continue;
                }
                if b == b'\'' {
                    if bytes[i..].starts_with(b"'''") {
                        push_run(&mut out, i, i + 3, TOK_STRING);
                        i += 3;
                        state = ScanState::Line(LineState::TripleSingleQuote);
                        continue;
                    }
                    let (next_i, next_state) = scan_single_quote_or_lifetime(
                        line,
                        i,
                        &mut ctx,
                        probe_limit,
                        &mut probe_bytes,
                        &mut out,
                    );
                    i = next_i;
                    state = next_state;
                    if matches!(state, ScanState::Line(LineState::Normal)) && i > 0 {
                        ctx = ctx.advance(bytes[i - 1]);
                    }
                    continue;
                }

                if b.is_ascii_digit() {
                    let num_end = scan_number(bytes, i);
                    push_run(&mut out, i, num_end, TOK_NUMBER);
                    ctx = ctx.advance(bytes[num_end - 1]);
                    i = num_end;
                    continue;
                }

                if b == b'$' {
                    if bytes.get(i + 1) == Some(&b'"') {
                        push_run(&mut out, i, i + 2, TOK_STRING);
                        i += 2;
                        state = ScanState::SingleLineDoubleQuote;
                        continue;
                    }
                    let ident_end = scan_strict_ident(line, i + 1);
                    if ident_end > i + 1 {
                        let tok = if is_call_suffix(bytes, ident_end) { TOK_FUNCTION } else { TOK_VARIABLE };
                        push_run(&mut out, i, ident_end, tok);
                        ctx = ctx.advance(bytes[ident_end - 1]);
                        i = ident_end;
                        continue;
                    }
                    push_run(&mut out, i, i + 1, TOK_OPERATOR);
                    ctx = ctx.advance(b'$');
                    i += 1;
                    continue;
                }

                if matches!(b, b'r' | b'b' | b'c' | b'f')
                    && let Some((next_i, next_state)) = try_prefixed_literal(line, i, &mut ctx, &mut out)
                {
                    i = next_i;
                    state = next_state;
                    if matches!(state, ScanState::Line(LineState::Normal)) {
                        ctx = ctx.advance(bytes[i - 1]);
                    }
                    continue;
                }

                if is_ascii_ident_start(b) {
                    let end = scan_ascii_or_unicode_ident(line, i);
                    let word = &line[i..end];
                    let (tok, sets_fn) = classify_ident(word, bytes, end, ctx);
                    push_run(&mut out, i, end, tok);
                    ctx = ctx.advance_fn(sets_fn, bytes[end - 1]);
                    i = end;
                    continue;
                }

                if b >= 0x80 {
                    let ch = line[i..].chars().next().unwrap_or('\u{FFFD}');
                    let ch_len = ch.len_utf8();
                    if rune_unicode::is_xid_start(ch) {
                        let end = scan_ident_from(line, i + ch_len);
                        let tok = if ctx.after_fn_kw || is_call_suffix(bytes, end) {
                            TOK_FUNCTION
                        } else {
                            Token::NONE
                        };
                        push_run(&mut out, i, end, tok);
                        ctx = ctx.advance(b'a');
                        i = end;
                    } else {
                        ctx = ctx.advance(b);
                        i += ch_len;
                    }
                    continue;
                }

                match b {
                    b'(' | b')' | b'[' | b']' | b'{' | b'}' => {
                        push_run(&mut out, i, i + 1, TOK_PUNCT_BRACKET);
                        ctx = ctx.advance(b);
                        i += 1;
                    }
                    b'.' => {
                        if bytes.get(i + 1) == Some(&b'.') {
                            let mut end = i + 2;
                            while bytes.get(end) == Some(&b'.') {
                                end += 1;
                            }
                            if bytes.get(end) == Some(&b'=') {
                                end += 1;
                            }
                            push_run(&mut out, i, end, TOK_OPERATOR);
                            ctx = ctx.advance(bytes[end - 1]);
                            i = end;
                        } else {
                            push_run(&mut out, i, i + 1, TOK_PUNCT_DELIMITER);
                            ctx = ctx.advance_dot();
                            i += 1;
                        }
                    }
                    b':' => {
                        if bytes.get(i + 1) == Some(&b'=') {
                            push_run(&mut out, i, i + 2, TOK_OPERATOR);
                            ctx = ctx.advance(b'=');
                            i += 2;
                        } else if bytes.get(i + 1) == Some(&b':') {
                            push_run(&mut out, i, i + 2, TOK_PUNCT_DELIMITER);
                            ctx = ctx.advance(b':');
                            i += 2;
                        } else {
                            push_run(&mut out, i, i + 1, TOK_PUNCT_DELIMITER);
                            ctx = ctx.advance(b':');
                            i += 1;
                        }
                    }
                    b',' | b';' => {
                        push_run(&mut out, i, i + 1, TOK_PUNCT_DELIMITER);
                        ctx = ctx.advance(b);
                        i += 1;
                    }
                    b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'!' | b'<' | b'>' | b'&'
                    | b'|' | b'^' | b'~' | b'?' | b'\\' => {
                        push_run(&mut out, i, i + 1, TOK_OPERATOR);
                        ctx = ctx.advance(b);
                        i += 1;
                    }
                    _ => {
                        ctx = ctx.advance(b);
                        i += 1;
                    }
                }
            }
        }
    }

    (i, state, ctx)
}

/// Sorted sub-range of packed keyword entries inside `KW_POOL` / `KW_OFFS`.
#[derive(Clone, Copy)]
pub(super) struct KwSet {
    start: usize,
    end: usize,
}

impl KwSet {
    #[inline]
    pub(super) fn contains(self, needle: &str) -> bool {
        self.contains_by(|k| k.cmp(needle))
    }

    #[inline]
    fn contains_ignore_ascii_case(self, needle: &str) -> bool {
        self.contains_by(|k| k.bytes().cmp(needle.bytes().map(|b| b.to_ascii_lowercase())))
    }

    fn contains_by(self, mut cmp: impl FnMut(&str) -> Ordering) -> bool {
        let mut lo = self.start;
        let mut hi = self.end;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match cmp(kw_at(mid)) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return true,
            }
        }
        false
    }

    #[cfg(test)]
    pub(super) fn iter(self) -> impl Iterator<Item = &'static str> {
        (self.start..self.end).map(kw_at)
    }
}

#[inline]
fn kw_at(idx: usize) -> &'static str {
    let start = usize::from(KW_OFFS[idx]);
    let end = usize::from(KW_OFFS[idx + 1]);
    &KW_POOL[start..end]
}

const KW_COUNT: usize = 306;
pub(super) const PLAIN_TAGS: KwSet = KwSet { start: 0, end: 23 };
pub(super) const CONTROL_KEYWORDS: KwSet = KwSet { start: 23, end: 57 };
pub(super) const BUILTIN_CONSTANTS: KwSet = KwSet { start: 57, end: 70 };
pub(super) const KEYWORDS: KwSet = KwSet { start: 70, end: 214 };
pub(super) const BUILTIN_TYPES: KwSet = KwSet { start: 214, end: 272 };
pub(super) const PREPROC_DIRECTIVES: KwSet = KwSet { start: 272, end: 306 };

const _: () = {
    assert!(KW_POOL.len() <= u16::MAX as usize);
};

const KW_POOL: &str = concat!(
    "adocansiasciiasciidocimbalogsmarkomathno-highlightnohighlightnoneoffoutputplainplaintextr",
    "awrestructuredtextrststderrstdoutterminaltexttxtawaitbreakcasecatchcontinuedefaultdeferdo",
    "elifelseerrdeferexceptfallthroughfinallyforgotohandleifloopmatchperformraiseresumereturns",
    "electswitchthenthrowtryunlessuntilwhenwhileyieldErrFalseNoneOkSomeTruefalseiotanilnonenul",
    "ltrueundefinedSelfabstractaliasalignasalignofandasasyncautobeginbit_setborrowedboxbychanc",
    "lasscomptimeconceptconstconstexprcontextcratedatadefderivingdistinctdyneffectendensuresen",
    "umexportextendextendsexternfinalfnforallforeignfriendfromfunfuncfunctionglobalgohashaveim",
    "plimplementsimportininductiveinfixinitinlineinoutinstanceinterfaceinternalintoinvariantis",
    "lemmaletlibrarylocalmacromodmodelmodulemovemutmutablenamespacenativenewnoinlinenotofopaqu",
    "eopenoperatororoutoverrideownedpackageparallelprivprivateprocprotectedprotocolpubpublicpu",
    "rerawreadonlyrecordrefregionregisterrequiresresourcescopedsealedselfsharedsizeofsorryspaw",
    "nstaticstructstructuresubsupersyntaxtemplatetesttheoremthisthrowstotraittypetypedeftypena",
    "metypeofuncheckeduniformunionunsafeuseusingvalvarvariablevirtualvolatilewherewithworldxor",
    "anyb16b32b64b8boolbooleanbytecharcomplex128complex64cstringdoublef128f16f32f64floatfloat1",
    "6float32float64i128i16i32i64i8intint16int32int64int8isizemat2mat3mat4natneverrawptrrunest",
    "rstringu128u16u32u64u8uintuint16uint32uint64uint8uintptrunknownusizevec2vec3vec4voidalign",
    "assertbounds_checkcaller_locationconfigdefineelifelseendiferrorextensionforce_inlineforce",
    "_no_inlineififdefifndefimportincludelineloadlocationno_bounds_checkoptional_okpackedparti",
    "alpragmaraw_unionshared_nilsimdsoatypeundefversionwarning",
);

static KW_OFFS: [u16; KW_COUNT + 1] = [
    0, 4, 8, 13, 21, 25, 29, 34, 38, 50, 61, 65, 68, 74, 79, 88, 91, 107, 110, 116, 122, 130, 134,
    137, 142, 147, 151, 156, 164, 171, 176, 178, 182, 186, 194, 200, 211, 218, 221, 225, 231, 233,
    237, 242, 249, 254, 260, 266, 272, 278, 282, 287, 290, 296, 301, 305, 310, 315, 318, 323, 327,
    329, 333, 337, 342, 346, 349, 353, 357, 361, 370, 374, 382, 387, 394, 401, 404, 406, 411, 415,
    420, 427, 435, 438, 440, 444, 449, 457, 464, 469, 478, 485, 490, 494, 497, 505, 513, 516, 522,
    525, 532, 536, 542, 548, 555, 561, 566, 568, 574, 581, 587, 591, 594, 598, 606, 612, 614, 617,
    621, 625, 635, 641, 643, 652, 657, 661, 667, 672, 680, 689, 697, 701, 710, 712, 717, 720, 727,
    732, 737, 740, 745, 751, 755, 758, 765, 774, 780, 783, 791, 794, 796, 802, 806, 814, 816, 819,
    827, 832, 839, 847, 851, 858, 862, 871, 879, 882, 888, 892, 895, 903, 909, 912, 918, 926, 934,
    942, 948, 954, 958, 964, 970, 975, 980, 986, 992, 1001, 1004, 1009, 1015, 1023, 1027, 1034,
    1038, 1044, 1046, 1051, 1055, 1062, 1070, 1076, 1085, 1092, 1097, 1103, 1106, 1111, 1114,
    1117, 1125, 1132, 1140, 1145, 1149, 1154, 1157, 1160, 1163, 1166, 1169, 1171, 1175, 1182,
    1186, 1190, 1200, 1209, 1216, 1222, 1226, 1229, 1232, 1235, 1240, 1247, 1254, 1261, 1265,
    1268, 1271, 1274, 1276, 1279, 1284, 1289, 1294, 1298, 1303, 1307, 1311, 1315, 1318, 1323,
    1329, 1333, 1336, 1342, 1346, 1349, 1352, 1355, 1357, 1361, 1367, 1373, 1379, 1384, 1391,
    1398, 1403, 1407, 1411, 1415, 1419, 1424, 1430, 1442, 1457, 1463, 1469, 1473, 1477, 1482,
    1487, 1496, 1508, 1523, 1525, 1530, 1536, 1542, 1549, 1553, 1557, 1565, 1580, 1591, 1597,
    1604, 1610, 1619, 1629, 1633, 1636, 1640, 1645, 1652, 1659,
];

#[cfg(test)]
mod kw_table_tests {
    use super::{
        BUILTIN_CONSTANTS, BUILTIN_TYPES, CONTROL_KEYWORDS, KEYWORDS, KW_COUNT, KW_OFFS, KW_POOL,
        PLAIN_TAGS, PREPROC_DIRECTIVES, is_plain_tag, kw_at,
    };

    #[test]
    fn packed_keyword_sets_are_valid_sorted_and_complete() {
        assert_eq!(KW_OFFS.len(), KW_COUNT + 1);
        assert!(KW_POOL.is_ascii());
        assert_eq!(KW_OFFS[0], 0);
        assert_eq!(usize::from(KW_OFFS[KW_COUNT]), KW_POOL.len());
        for (i, pair) in KW_OFFS.windows(2).enumerate() {
            let a = usize::from(pair[0]);
            let b = usize::from(pair[1]);
            assert!(a < b, "KW_OFFS non-increasing at {i}: {a} >= {b}");
            assert!(KW_POOL.is_char_boundary(a));
            assert!(KW_POOL.is_char_boundary(b));
        }

        let sets = [
            ("PLAIN_TAGS", PLAIN_TAGS, 23usize),
            ("CONTROL_KEYWORDS", CONTROL_KEYWORDS, 34),
            ("BUILTIN_CONSTANTS", BUILTIN_CONSTANTS, 13),
            ("KEYWORDS", KEYWORDS, 144),
            ("BUILTIN_TYPES", BUILTIN_TYPES, 58),
            ("PREPROC_DIRECTIVES", PREPROC_DIRECTIVES, 34),
        ];
        let mut cursor = 0usize;
        for (label, set, expected_len) in sets {
            assert_eq!(set.start, cursor, "{label} start mismatch");
            assert_eq!(set.end - set.start, expected_len, "{label} len mismatch");
            cursor = set.end;
            let items: Vec<&str> = set.iter().collect();
            assert_eq!(items.len(), expected_len);
            for (i, &w) in items.iter().enumerate() {
                assert_eq!(w, kw_at(set.start + i));
                if i > 0 {
                    assert!(
                        items[i - 1] < w,
                        "{label} out of order: {:?} >= {w:?}",
                        items[i - 1]
                    );
                }
                assert!(set.contains(w), "{label} missing {w:?}");
            }
            assert!(!set.contains(""), "{label} matched empty");
            assert!(!set.contains("zzzz_not_a_keyword"), "{label} matched sentinel");
        }
        assert_eq!(cursor, KW_COUNT);

        for tag in PLAIN_TAGS.iter() {
            assert!(is_plain_tag(tag), "missing plain tag {tag:?}");
            assert!(is_plain_tag(&tag.to_ascii_uppercase()), "missing upper plain tag {tag:?}");
        }
        assert!(!is_plain_tag("rust"));
    }
}
