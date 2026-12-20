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

use std::num::NonZeroU8;
use std::ops::Range;

use crate::Token;
use crate::langs::TOKENS;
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

const fn str_eq(a: &str, b: &str) -> bool {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    if ab.len() != bb.len() {
        return false;
    }
    let mut i = 0;
    while i < ab.len() {
        if ab[i] != bb[i] {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = {
    assert!(str_eq(TOKENS[TOK_ATTRIBUTE.0 as usize], "attribute"));
    assert!(str_eq(TOKENS[TOK_COMMENT.0 as usize], "comment"));
    assert!(str_eq(TOKENS[TOK_COMMENT_DOC.0 as usize], "comment.doc"));
    assert!(str_eq(TOKENS[TOK_CONSTANT.0 as usize], "constant"));
    assert!(str_eq(TOKENS[TOK_CONSTANT_BUILTIN.0 as usize], "constant.builtin"));
    assert!(str_eq(TOKENS[TOK_FUNCTION.0 as usize], "function"));
    assert!(str_eq(TOKENS[TOK_KEYWORD.0 as usize], "keyword"));
    assert!(str_eq(TOKENS[TOK_KEYWORD_CONTROL.0 as usize], "keyword.control"));
    assert!(str_eq(TOKENS[TOK_LABEL.0 as usize], "label"));
    assert!(str_eq(TOKENS[TOK_NUMBER.0 as usize], "number"));
    assert!(str_eq(TOKENS[TOK_OPERATOR.0 as usize], "operator"));
    assert!(str_eq(TOKENS[TOK_PREPROC.0 as usize], "preproc"));
    assert!(str_eq(TOKENS[TOK_PUNCT_BRACKET.0 as usize], "punctuation.bracket"));
    assert!(str_eq(TOKENS[TOK_PUNCT_DELIMITER.0 as usize], "punctuation.delimiter"));
    assert!(str_eq(TOKENS[TOK_STRING.0 as usize], "string"));
    assert!(str_eq(TOKENS[TOK_STRING_ESCAPE.0 as usize], "string.escape"));
    assert!(str_eq(TOKENS[TOK_TYPE.0 as usize], "type"));
    assert!(str_eq(TOKENS[TOK_VARIABLE.0 as usize], "variable"));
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
    let lower = || name.bytes().map(|b| b.to_ascii_lowercase());
    PLAIN_TAGS.binary_search_by(|k| k.bytes().cmp(lower())).is_ok()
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

pub(super) static PLAIN_TAGS: [&str; 23] = [
    "adoc", "ansi", "ascii", "asciidoc", "imba", "logs", "marko", "math", "no-highlight",
    "nohighlight", "none", "off", "output", "plain", "plaintext", "raw", "restructuredtext", "rst",
    "stderr", "stdout", "terminal", "text", "txt",
];

pub(super) static CONTROL_KEYWORDS: [&str; 34] = [
    "await", "break", "case", "catch", "continue", "default", "defer", "do", "elif", "else",
    "errdefer", "except", "fallthrough", "finally", "for", "goto", "handle", "if", "loop",
    "match", "perform", "raise", "resume", "return", "select", "switch", "then", "throw", "try",
    "unless", "until", "when", "while", "yield",
];

pub(super) static BUILTIN_CONSTANTS: [&str; 13] = [
    "Err", "False", "None", "Ok", "Some", "True", "false", "iota", "nil", "none", "null",
    "true", "undefined",
];

pub(super) static KEYWORDS: [&str; 144] = [
    "Self", "abstract", "alias", "alignas", "alignof", "and", "as", "async", "auto", "begin",
    "bit_set", "borrowed", "box", "by", "chan", "class", "comptime", "concept", "const",
    "constexpr", "context", "crate", "data", "def", "deriving", "distinct", "dyn", "effect",
    "end", "ensures", "enum", "export", "extend", "extends", "extern", "final", "fn", "forall",
    "foreign", "friend", "from", "fun", "func", "function", "global", "go", "has", "have",
    "impl", "implements", "import", "in", "inductive", "infix", "init", "inline", "inout",
    "instance", "interface", "internal", "into", "invariant", "is", "lemma", "let", "library",
    "local", "macro", "mod", "model", "module", "move", "mut", "mutable", "namespace", "native",
    "new", "noinline", "not", "of", "opaque", "open", "operator", "or", "out", "override",
    "owned", "package", "parallel", "priv", "private", "proc", "protected", "protocol", "pub",
    "public", "pure", "raw", "readonly", "record", "ref", "region", "register", "requires",
    "resource", "scoped", "sealed", "self", "shared", "sizeof", "sorry", "spawn", "static",
    "struct", "structure", "sub", "super", "syntax", "template", "test", "theorem", "this",
    "throws", "to", "trait", "type", "typedef", "typename", "typeof", "unchecked", "uniform",
    "union", "unsafe", "use", "using", "val", "var", "variable", "virtual", "volatile", "where",
    "with", "world", "xor",
];

pub(super) static BUILTIN_TYPES: [&str; 58] = [
    "any", "b16", "b32", "b64", "b8", "bool", "boolean", "byte", "char", "complex128",
    "complex64", "cstring", "double", "f128", "f16", "f32", "f64", "float", "float16",
    "float32", "float64", "i128", "i16", "i32", "i64", "i8", "int", "int16", "int32", "int64",
    "int8", "isize", "mat2", "mat3", "mat4", "nat", "never", "rawptr", "rune", "str", "string",
    "u128", "u16", "u32", "u64", "u8", "uint", "uint16", "uint32", "uint64", "uint8", "uintptr",
    "unknown", "usize", "vec2", "vec3", "vec4", "void",
];

pub(super) static PREPROC_DIRECTIVES: [&str; 34] = [
    "align", "assert", "bounds_check", "caller_location", "config", "define", "elif", "else",
    "endif", "error", "extension", "force_inline", "force_no_inline", "if", "ifdef", "ifndef",
    "import", "include", "line", "load", "location", "no_bounds_check", "optional_ok", "packed",
    "partial", "pragma", "raw_union", "shared_nil", "simd", "soa", "type", "undef", "version",
    "warning",
];

