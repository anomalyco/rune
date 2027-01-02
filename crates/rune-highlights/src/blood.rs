//! Dedicated zero-dependency pure-Rust syntax lexer for Blood (`Lang::BLOOD`).
//!
//! Matches the canonical `anomalyco/blood-textmate` grammar (`syntaxes/blood.tmLanguage.json`)
//! and maps captures to Highlights' Zed token names. Uses a compact 2-byte cross-line
//! [`LineState`] and a resumable [`ScanState`] so one-shot [`crate::Highlighter`] and incremental
//! [`crate::HighlightSession`] (including sub-line byte budgets, CRLF/CR, and early state
//! convergence) produce identical token runs with zero WebAssembly linear memory.

mod scan;

use std::ops::Range;

use crate::Token;
use crate::auto::{AutoRun, next_line_span};
use crate::langs::token_bytes_eq;
use crate::session::LineEnding;

use scan::{
    ceil_char_boundary, classify_word, is_assign_prefix_byte, is_ident_start, is_word,
    next_char_len, push_run, scan_attribute, scan_char_literal, scan_escape, scan_ident_end,
    scan_number, scan_operator_len, scan_raw_string_open,
};

pub(super) const TOK_ATTRIBUTE: Token = Token(1);
pub(super) const TOK_BOOLEAN: Token = Token(3);
pub(super) const TOK_COMMENT: Token = Token(4);
pub(super) const TOK_COMMENT_DOC: Token = Token(5);
pub(super) const TOK_FUNCTION: Token = Token(14);
pub(super) const TOK_KEYWORD: Token = Token(17);
pub(super) const TOK_KEYWORD_CONTROL: Token = Token(18);
pub(super) const TOK_KEYWORD_DECL: Token = Token(19);
pub(super) const TOK_NUMBER: Token = Token(24);
pub(super) const TOK_OPERATOR: Token = Token(25);
pub(super) const TOK_PUNCT_BRACKET: Token = Token(32);
pub(super) const TOK_PUNCT_DELIMITER: Token = Token(35);
pub(super) const TOK_PUNCT_SPECIAL: Token = Token(40);
pub(super) const TOK_STRING: Token = Token(44);
pub(super) const TOK_STRING_ESCAPE: Token = Token(45);
pub(super) const TOK_TYPE: Token = Token(55);
pub(super) const TOK_TYPE_BUILTIN: Token = Token(56);
pub(super) const TOK_VARIABLE: Token = Token(58);
pub(super) const TOK_VARIABLE_SPECIAL: Token = Token(60);
pub(super) const TOK_VARIANT: Token = Token(72);

const _: () = {
    assert!(token_bytes_eq(TOK_ATTRIBUTE.0, b"attribute"));
    assert!(token_bytes_eq(TOK_BOOLEAN.0, b"boolean"));
    assert!(token_bytes_eq(TOK_COMMENT.0, b"comment"));
    assert!(token_bytes_eq(TOK_COMMENT_DOC.0, b"comment.doc"));
    assert!(token_bytes_eq(TOK_FUNCTION.0, b"function"));
    assert!(token_bytes_eq(TOK_KEYWORD.0, b"keyword"));
    assert!(token_bytes_eq(TOK_KEYWORD_CONTROL.0, b"keyword.control"));
    assert!(token_bytes_eq(TOK_KEYWORD_DECL.0, b"keyword.declaration"));
    assert!(token_bytes_eq(TOK_NUMBER.0, b"number"));
    assert!(token_bytes_eq(TOK_OPERATOR.0, b"operator"));
    assert!(token_bytes_eq(TOK_PUNCT_BRACKET.0, b"punctuation.bracket"));
    assert!(token_bytes_eq(
        TOK_PUNCT_DELIMITER.0,
        b"punctuation.delimiter"
    ));
    assert!(token_bytes_eq(TOK_PUNCT_SPECIAL.0, b"punctuation.special"));
    assert!(token_bytes_eq(TOK_STRING.0, b"string"));
    assert!(token_bytes_eq(TOK_STRING_ESCAPE.0, b"string.escape"));
    assert!(token_bytes_eq(TOK_TYPE.0, b"type"));
    assert!(token_bytes_eq(TOK_TYPE_BUILTIN.0, b"type.builtin"));
    assert!(token_bytes_eq(TOK_VARIABLE.0, b"variable"));
    assert!(token_bytes_eq(TOK_VARIABLE_SPECIAL.0, b"variable.special"));
    assert!(token_bytes_eq(TOK_VARIANT.0, b"variant"));
};

/// Maximum nested `${...}` interpolation/hole depth tracked within a single line.
const MAX_INTERP_DEPTH: usize = 8;

/// Cross-line lexical state carried across line boundaries in [`Lang::BLOOD`](crate::Lang::BLOOD).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum LineState {
    /// Incoming state of line `0` only, so `\A#!` shebangs re-lex automatically when edits move
    /// a line onto or off line `0`. Never emitted as an outgoing state.
    StartOfFile,
    #[default]
    Normal,
    /// Inside an `if`/`while`/`match`/`for`/`requires`/`ensures` head across a line break;
    /// `group_depth` counts enclosing `(...)` and `[...]` pairs.
    CondHead { group_depth: u8 },
    /// Inside a verbatim `r"..."` or `r#"..."#` raw string (`0..=255` `#` delimiters).
    RawString { hashes: u8 },
    /// Inside a line-aligned `"""` block string.
    BlockString,
    /// Inside a regular `"..."` string literal.
    DoubleString,
    /// Inside a `b"..."` or `c"..."` string literal (escapes only, no `$` interpolation).
    BytesOrCString,
    /// Inside `${...}` of a `"""` block string, with `braces` inner `{` nesting depth.
    BlockInterp { braces: u8 },
    /// Inside `${...}` of a `"..."` string, with `braces` inner `{` nesting depth.
    DoubleInterp { braces: u8 },
    /// Inside a `${...}` quote hole outside strings, with `braces` inner `{` nesting depth.
    QuoteHole { braces: u8 },
}

const _: () = assert!(size_of::<LineState>() <= 2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StringKind {
    Double,
    Block,
    BytesOrC,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InterpKind {
    Double,
    Block,
    Quote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CondState {
    None,
    Head { group_depth: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InterpFrame {
    kind: InterpKind,
    braces: u8,
    saved_cond: CondState,
}

const EMPTY_FRAME: InterpFrame = InterpFrame {
    kind: InterpKind::Quote,
    braces: 0,
    saved_cond: CondState::None,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Code,
    LineComment { doc: bool },
    RawString { hashes: u8 },
    String(StringKind),
}

/// Sub-line resumable scanner state for [`lex_line_slice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ScanState {
    mode: Mode,
    at_sof: bool,
    cond: CondState,
    stack: [InterpFrame; MAX_INTERP_DEPTH],
    depth: u8,
}

impl ScanState {
    #[inline]
    pub(crate) const fn from_line(state: LineState) -> Self {
        let mut s = Self {
            mode: Mode::Code,
            at_sof: false,
            cond: CondState::None,
            stack: [EMPTY_FRAME; MAX_INTERP_DEPTH],
            depth: 0,
        };
        match state {
            LineState::StartOfFile => s.at_sof = true,
            LineState::Normal => {}
            LineState::CondHead { group_depth } => s.cond = CondState::Head { group_depth },
            LineState::RawString { hashes } => s.mode = Mode::RawString { hashes },
            LineState::BlockString => s.mode = Mode::String(StringKind::Block),
            LineState::DoubleString => s.mode = Mode::String(StringKind::Double),
            LineState::BytesOrCString => s.mode = Mode::String(StringKind::BytesOrC),
            LineState::BlockInterp { braces } => {
                s.stack[0] = InterpFrame {
                    kind: InterpKind::Block,
                    braces,
                    saved_cond: CondState::None,
                };
                s.depth = 1;
            }
            LineState::DoubleInterp { braces } => {
                s.stack[0] = InterpFrame {
                    kind: InterpKind::Double,
                    braces,
                    saved_cond: CondState::None,
                };
                s.depth = 1;
            }
            LineState::QuoteHole { braces } => {
                s.stack[0] = InterpFrame {
                    kind: InterpKind::Quote,
                    braces,
                    saved_cond: CondState::None,
                };
                s.depth = 1;
            }
        }
        s
    }

    #[inline]
    pub(crate) const fn finish_line(self) -> LineState {
        match self.mode {
            Mode::RawString { hashes } => LineState::RawString { hashes },
            Mode::String(StringKind::Block) => LineState::BlockString,
            Mode::String(StringKind::Double) => LineState::DoubleString,
            Mode::String(StringKind::BytesOrC) => LineState::BytesOrCString,
            Mode::Code | Mode::LineComment { .. } => {
                if self.depth > 0 {
                    let top = self.stack[(self.depth - 1) as usize];
                    match top.kind {
                        InterpKind::Block => LineState::BlockInterp { braces: top.braces },
                        InterpKind::Double => LineState::DoubleInterp { braces: top.braces },
                        InterpKind::Quote => LineState::QuoteHole { braces: top.braces },
                    }
                } else if let CondState::Head { group_depth } = self.cond {
                    LineState::CondHead { group_depth }
                } else {
                    LineState::Normal
                }
            }
        }
    }

    #[inline]
    fn push_interp(&mut self, kind: InterpKind) {
        let d = usize::from(self.depth);
        if d < MAX_INTERP_DEPTH {
            self.stack[d] = InterpFrame {
                kind,
                braces: 0,
                saved_cond: self.cond,
            };
            self.depth += 1;
            self.cond = CondState::None;
        }
        self.mode = Mode::Code;
    }

    #[inline]
    fn in_bare_cond_head(&self) -> bool {
        matches!(self.cond, CondState::Head { group_depth: 0 })
    }

    #[inline]
    fn end_bare_cond_head(&mut self) {
        if self.in_bare_cond_head() {
            self.cond = CondState::None;
        }
    }
}

/// Stateless one-shot [`Lang::BLOOD`](crate::Lang::BLOOD) highlighting over `src`, appending token
/// runs to `out` without clearing it. Matches [`crate::HighlightSession`] token for token.
pub(crate) fn highlight_into(src: &str, out: &mut Vec<(Range<usize>, Token)>) {
    if src.is_empty() {
        return;
    }
    let bytes = src.as_bytes();
    out.reserve(src.len() / 6);
    let mut line_runs = Vec::new();
    let mut state = LineState::StartOfFile;
    let mut line_start = 0usize;
    loop {
        let (line_end, next_start, ending) = next_line_span(bytes, line_start);
        let line = &src[line_start..line_end];
        line_runs.clear();
        let (_, end_scan) =
            lex_line_slice(line, 0, ScanState::from_line(state), None, &mut line_runs);
        state = end_scan.finish_line();
        out.extend(line_runs.iter().map(|r| {
            (
                line_start + r.start as usize..line_start + r.end as usize,
                r.token,
            )
        }));
        if ending == LineEnding::None {
            break;
        }
        line_start = next_start;
    }
}

/// Scans `line` (without its line terminator) starting at `start_byte`, stopping at `line.len()`
/// or once at least `max_bytes` bytes have been scanned on a token/UTF-8 boundary.
pub(crate) fn lex_line_slice(
    line: &str,
    start_byte: usize,
    mut state: ScanState,
    max_bytes: Option<usize>,
    out: &mut Vec<AutoRun>,
) -> (usize, ScanState) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = start_byte.min(len);
    if i >= len {
        state.at_sof = false;
        return (len, state);
    }
    let limit = match max_bytes {
        Some(b) => i.saturating_add(b.max(1)).min(len),
        None => len,
    };

    if state.at_sof {
        state.at_sof = false;
        if i == 0 && bytes.starts_with(b"#!") {
            state.mode = Mode::LineComment { doc: false };
        }
    }

    while i < len {
        if i >= limit && i > start_byte {
            break;
        }
        match state.mode {
            Mode::LineComment { doc } => {
                let end = ceil_char_boundary(line, limit);
                let tok = if doc { TOK_COMMENT_DOC } else { TOK_COMMENT };
                push_run(out, i, end, tok);
                i = end;
                if i >= len {
                    state.mode = Mode::Code;
                }
            }
            Mode::RawString { hashes } => {
                i = scan_raw_string(line, i, limit, hashes, &mut state, out);
            }
            Mode::String(kind) => {
                i = scan_string(line, i, limit, kind, &mut state, out);
            }
            Mode::Code => {
                i = scan_code_step(line, i, limit, &mut state, out);
            }
        }
    }
    (i, state)
}

fn scan_raw_string(
    line: &str,
    start: usize,
    limit: usize,
    hashes: u8,
    state: &mut ScanState,
    out: &mut Vec<AutoRun>,
) -> usize {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let need = usize::from(hashes);
    let mut i = start;
    while i < len {
        if i >= limit && i > start {
            break;
        }
        if bytes[i] == b'"'
            && i + 1 + need <= len
            && bytes[i + 1..i + 1 + need].iter().all(|&b| b == b'#')
        {
            let end = i + 1 + need;
            push_run(out, start, end, TOK_STRING);
            state.mode = Mode::Code;
            return end;
        }
        i += next_char_len(line, i);
    }
    push_run(out, start, i, TOK_STRING);
    i
}

fn scan_string(
    line: &str,
    start: usize,
    limit: usize,
    kind: StringKind,
    state: &mut ScanState,
    out: &mut Vec<AutoRun>,
) -> usize {
    let bytes = line.as_bytes();
    let len = bytes.len();
    if kind == StringKind::Block && start == 0 {
        let mut j = 0;
        while j < len && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        if bytes[j..].starts_with(b"\"\"\"") && bytes.get(j + 3) != Some(&b'"') {
            let end = j + 3;
            push_run(out, 0, end, TOK_STRING);
            state.mode = Mode::Code;
            return end;
        }
    }

    let closes_on_quote = matches!(kind, StringKind::Double | StringKind::BytesOrC);
    let allow_interp = matches!(kind, StringKind::Double | StringKind::Block);
    let mut seg = start;
    let mut i = start;
    while i < len {
        if i >= limit && i > start {
            break;
        }
        let b = bytes[i];
        if closes_on_quote && b == b'"' {
            push_run(out, seg, i + 1, TOK_STRING);
            state.mode = Mode::Code;
            return i + 1;
        }
        if b == b'\\' {
            if let Some(esc_end) = scan_escape(bytes, i) {
                push_run(out, seg, i, TOK_STRING);
                push_run(out, i, esc_end, TOK_STRING_ESCAPE);
                i = esc_end;
                seg = i;
                continue;
            }
            i += 1;
            continue;
        }
        if allow_interp && b == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                push_run(out, seg, i, TOK_STRING);
                push_run(out, i, i + 2, TOK_STRING_ESCAPE);
                i += 2;
                seg = i;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'{') {
                push_run(out, seg, i, TOK_STRING);
                push_run(out, i, i + 2, TOK_PUNCT_SPECIAL);
                let interp = if kind == StringKind::Block {
                    InterpKind::Block
                } else {
                    InterpKind::Double
                };
                state.push_interp(interp);
                return i + 2;
            }
            if bytes.get(i + 1).is_some_and(|&c| is_ident_start(c)) {
                let end = scan_ident_end(bytes, i + 2);
                push_run(out, seg, i, TOK_STRING);
                push_run(out, i, end, TOK_VARIABLE);
                i = end;
                seg = i;
                continue;
            }
            i += 1;
            continue;
        }
        i += next_char_len(line, i);
    }
    push_run(out, seg, i, TOK_STRING);
    i
}

fn scan_code_step(
    line: &str,
    i: usize,
    limit: usize,
    state: &mut ScanState,
    out: &mut Vec<AutoRun>,
) -> usize {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let b = bytes[i];

    // Skip ASCII whitespace in one bounded chunk.
    if b.is_ascii_whitespace() {
        let mut j = i + 1;
        while j < len && j < limit && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        return j;
    }

    // Line and doc comments (`/* ... */` is NOT a comment in Blood).
    if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
        let doc = bytes.get(i + 2) == Some(&b'/');
        state.mode = Mode::LineComment { doc };
        let end = ceil_char_boundary(line, limit.max(i + 2));
        push_run(out, i, end, if doc { TOK_COMMENT_DOC } else { TOK_COMMENT });
        if end >= len {
            state.mode = Mode::Code;
        }
        return end;
    }

    // Attributes: `@name`, `@#name`, `@a.b.c`.
    if b == b'@'
        && let Some(end) = scan_attribute(bytes, i)
    {
        push_run(out, i, end, TOK_ATTRIBUTE);
        return end;
    }

    let at_word_start = i == 0 || !is_word(bytes[i - 1]);

    // Raw strings (`r"..."`, `r#"..."#`) and raw identifiers (`r#fn`).
    if b == b'r' && at_word_start {
        if let Some((open_end, hashes)) = scan_raw_string_open(bytes, i) {
            push_run(out, i, open_end, TOK_STRING);
            state.mode = Mode::RawString { hashes };
            return open_end;
        }
        if bytes.get(i + 1) == Some(&b'#') && bytes.get(i + 2).is_some_and(|&c| is_ident_start(c)) {
            let end = scan_ident_end(bytes, i + 3);
            push_run(out, i, end, TOK_VARIABLE);
            return end;
        }
    }

    // Byte/C strings (`b"..."`, `c"..."`), excluding `b"""` / `c"""`.
    if matches!(b, b'b' | b'c')
        && at_word_start
        && bytes.get(i + 1) == Some(&b'"')
        && bytes.get(i + 2..i + 4) != Some(b"\"\"")
    {
        push_run(out, i, i + 2, TOK_STRING);
        state.mode = Mode::String(StringKind::BytesOrC);
        return i + 2;
    }

    // Block strings (line-aligned `"""` ending its line, not preceded by a word char) and `"..."`.
    if b == b'"' {
        if at_word_start
            && bytes[i..].starts_with(b"\"\"\"")
            && bytes[i + 3..].iter().all(|&c| matches!(c, b' ' | b'\t'))
        {
            push_run(out, i, i + 3, TOK_STRING);
            state.mode = Mode::String(StringKind::Block);
            return i + 3;
        }
        push_run(out, i, i + 1, TOK_STRING);
        state.mode = Mode::String(StringKind::Double);
        return i + 1;
    }

    // Character literals: `'a'`, `'\n'`, `'\x41'`, `'\u{1f600}'`.
    if b == b'\'' {
        if let Some(end) = scan_char_literal(line, i) {
            push_run(out, i, end, TOK_STRING);
            return end;
        }
        return i + 1;
    }

    // Quote holes / splices outside strings: `${expr}`, `$(name)`, `$name`.
    if b == b'$' {
        if bytes.get(i + 1) == Some(&b'{') {
            push_run(out, i, i + 2, TOK_PUNCT_SPECIAL);
            state.push_interp(InterpKind::Quote);
            return i + 2;
        }
        if bytes.get(i + 1) == Some(&b'(') && bytes.get(i + 2).is_some_and(|&c| is_ident_start(c)) {
            let id_end = scan_ident_end(bytes, i + 3);
            if bytes.get(id_end) == Some(&b')') {
                push_run(out, i, id_end + 1, TOK_VARIABLE);
                return id_end + 1;
            }
        }
        if bytes.get(i + 1).is_some_and(|&c| is_ident_start(c)) {
            let end = scan_ident_end(bytes, i + 2);
            push_run(out, i, end, TOK_VARIABLE);
            return end;
        }
        return i + 1;
    }

    // Numbers (must start at a word boundary; skip invalid digit-led words so `1f16` never
    // highlights its trailing `f16` as a scalar type).
    if b.is_ascii_digit() {
        if at_word_start && let Some(end) = scan_number(bytes, i) {
            push_run(out, i, end, TOK_NUMBER);
            return end;
        }
        return scan_ident_end(bytes, i + 1);
    }

    // Identifiers, keywords, booleans, self, scalar/primitive types, calls, and PascalCase types.
    if is_ident_start(b) {
        let end = scan_ident_end(bytes, i + 1);
        let word = &bytes[i..end];
        let prev = (i > 0).then(|| bytes[i - 1]);
        if let Some(tok) = classify_word(word, bytes, end, prev, state) {
            push_run(out, i, end, tok);
        }
        return end;
    }

    // Brackets and interpolation/condition-head delimiters.
    match b {
        b'{' => {
            state.end_bare_cond_head();
            if state.depth > 0 {
                let top = &mut state.stack[usize::from(state.depth - 1)];
                top.braces = top.braces.saturating_add(1);
            }
            push_run(out, i, i + 1, TOK_PUNCT_BRACKET);
            return i + 1;
        }
        b'}' => {
            state.end_bare_cond_head();
            if state.depth > 0 {
                let idx = usize::from(state.depth - 1);
                if state.stack[idx].braces > 0 {
                    state.stack[idx].braces -= 1;
                    push_run(out, i, i + 1, TOK_PUNCT_BRACKET);
                } else {
                    let frame = state.stack[idx];
                    state.depth -= 1;
                    state.cond = frame.saved_cond;
                    state.mode = match frame.kind {
                        InterpKind::Double => Mode::String(StringKind::Double),
                        InterpKind::Block => Mode::String(StringKind::Block),
                        InterpKind::Quote => Mode::Code,
                    };
                    push_run(out, i, i + 1, TOK_PUNCT_SPECIAL);
                }
            } else {
                push_run(out, i, i + 1, TOK_PUNCT_BRACKET);
            }
            return i + 1;
        }
        b'(' | b'[' => {
            if let CondState::Head { group_depth } = &mut state.cond {
                *group_depth = group_depth.saturating_add(1);
            }
            push_run(out, i, i + 1, TOK_PUNCT_BRACKET);
            return i + 1;
        }
        b')' | b']' => {
            if let CondState::Head { group_depth } = &mut state.cond {
                if *group_depth > 0 {
                    *group_depth -= 1;
                } else {
                    state.cond = CondState::None;
                }
            }
            push_run(out, i, i + 1, TOK_PUNCT_BRACKET);
            return i + 1;
        }
        b';' => {
            state.end_bare_cond_head();
            push_run(out, i, i + 1, TOK_PUNCT_DELIMITER);
            return i + 1;
        }
        b',' | b':' => {
            push_run(out, i, i + 1, TOK_PUNCT_DELIMITER);
            return i + 1;
        }
        _ => {}
    }

    // Variant members (`.Some`, `.Ok`) vs range/dot operators (`..=`, `...`, `..`, `.`).
    if b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_uppercase) {
        let end = scan_ident_end(bytes, i + 2);
        push_run(out, i, end, TOK_VARIANT);
        return end;
    }

    // Operators.
    if let Some(op_len) = scan_operator_len(bytes, i) {
        if state.in_bare_cond_head() {
            let op = &bytes[i..i + op_len];
            let ends_cond = op == b"=>"
                || (op == b"="
                    && !(i > 0 && is_assign_prefix_byte(bytes[i - 1]))
                    && !matches!(bytes.get(i + 1), Some(b'=' | b'>')));
            if ends_cond {
                state.cond = CondState::None;
            }
        }
        push_run(out, i, i + op_len, TOK_OPERATOR);
        return i + op_len;
    }

    i + next_char_len(line, i)
}
