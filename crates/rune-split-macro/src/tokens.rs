//! Minimal zero-dependency Rust token tree, template lexer, and string-literal parser.
//!
//! Keeps `expand` completely decoupled from `proc_macro` so unit tests can execute expansion
//! directly without hitting `proc_macro`'s runtime panic outside a compiler invocation.

use core::fmt::{self, Write as _};
use std::sync::OnceLock;

/// Opaque index into the `proc_macro::Span` side table (`0` means `Span::call_site()`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SpanId(pub(crate) usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delim {
    Paren,
    Bracket,
    Brace,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Tok {
    Group(Delim, Vec<Tok>, SpanId),
    Ident(String, SpanId),
    Punct(char, bool, SpanId),
    Lit(String, SpanId),
    Str(String, SpanId),
    ByteStr(Vec<u8>, SpanId),
    Usize(usize, SpanId),
}

impl Tok {
    pub(crate) fn span(&self) -> SpanId {
        match self {
            Self::Group(_, _, s)
            | Self::Ident(_, s)
            | Self::Punct(_, _, s)
            | Self::Lit(_, s)
            | Self::Str(_, s)
            | Self::ByteStr(_, s)
            | Self::Usize(_, s) => *s,
        }
    }

    pub(crate) fn is_ident(&self, expected: &str) -> bool {
        matches!(self, Self::Ident(name, _) if name == expected)
    }

    pub(crate) fn is_punct(&self, expected: char) -> bool {
        matches!(self, Self::Punct(ch, _, _) if *ch == expected)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MacroError {
    pub(crate) span: SpanId,
    pub(crate) message: String,
}

impl MacroError {
    pub(crate) fn new(span: SpanId, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
        }
    }
}

impl fmt::Display for MacroError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Builds `::core::compile_error!("...");` tokens carrying `err.span` so item-position diagnostics
/// do not trigger secondary missing-semicolon errors.
pub(crate) fn compile_error_tokens(err: &MacroError) -> Vec<Tok> {
    let s = err.span;
    vec![
        Tok::Punct(':', true, s),
        Tok::Punct(':', false, s),
        Tok::Ident("core".to_owned(), s),
        Tok::Punct(':', true, s),
        Tok::Punct(':', false, s),
        Tok::Ident("compile_error".to_owned(), s),
        Tok::Punct('!', false, s),
        Tok::Group(Delim::Paren, vec![Tok::Str(err.message.clone(), s)], s),
        Tok::Punct(';', false, s),
    ]
}

/// Formats tokens with `proc_macro2::TokenStream`-compatible spacing.
#[cfg(test)]
pub(crate) fn format_toks(tokens: &[Tok]) -> String {
    let mut out = String::new();
    write_toks(tokens, None, &mut out);
    out
}

/// Formats a Rust type token slice with canonical `syn`/`quote` punctuation spacing so equivalent
/// spellings (such as `Vec<Vec<u8>>` and `Vec<Vec<u8> >`) hash identically.
pub(crate) fn format_canonical_type(tokens: &[Tok]) -> String {
    let mut out = String::new();
    write_toks(tokens, Some(true), &mut out);
    out
}

fn canonical_joined(prev: &Tok, cur: &Tok, in_type: bool) -> bool {
    match (prev, cur) {
        (Tok::Punct('\'', true, _), Tok::Ident(_, _)) => true,
        (Tok::Punct(a, true, _), Tok::Punct(b, _, _)) => {
            matches!(
                (*a, *b),
                (':', ':')
                    | ('-', '>')
                    | ('=', '>')
                    | ('.', '.')
                    | ('.', '=')
                    | ('=', '=')
                    | ('!', '=')
                    | ('<', '=')
                    | ('>', '=')
                    | ('|', '|')
                    | ('+', '=')
                    | ('-', '=')
                    | ('*', '=')
                    | ('/', '=')
                    | ('%', '=')
                    | ('^', '=')
                    | ('&', '=')
                    | ('|', '=')
            ) || (!in_type && matches!((*a, *b), ('<', '<') | ('>', '>') | ('&', '&')))
        }
        _ => false,
    }
}

fn write_toks(tokens: &[Tok], canonical_in_type: Option<bool>, out: &mut String) {
    let mut in_type = canonical_in_type;
    for (idx, tok) in tokens.iter().enumerate() {
        if idx > 0 {
            let joined = match in_type {
                Some(flag) => canonical_joined(&tokens[idx - 1], tok, flag),
                None => matches!(tokens[idx - 1], Tok::Punct(_, true, _)),
            };
            if !joined {
                out.push(' ');
            }
        }
        match tok {
            Tok::Group(Delim::Paren, inner, _) => {
                out.push('(');
                write_toks(inner, in_type, out);
                out.push(')');
            }
            Tok::Group(Delim::Bracket, inner, _) => {
                out.push('[');
                if in_type == Some(true)
                    && let Some(semi) = inner.iter().position(|t| t.is_punct(';'))
                {
                    write_toks(&inner[..semi], Some(true), out);
                    if semi > 0 {
                        out.push(' ');
                    }
                    out.push(';');
                    if semi + 1 < inner.len() {
                        out.push(' ');
                        write_toks(&inner[semi + 1..], Some(false), out);
                    }
                } else {
                    write_toks(inner, in_type, out);
                }
                out.push(']');
            }
            Tok::Group(Delim::Brace, inner, _) => {
                let inner_mode = in_type.map(|_| false);
                if inner.is_empty() {
                    out.push_str("{}");
                } else {
                    out.push_str("{ ");
                    write_toks(inner, inner_mode, out);
                    out.push_str(" }");
                }
            }
            Tok::Group(Delim::None, inner, _) => write_toks(inner, in_type, out),
            Tok::Ident(name, _) | Tok::Lit(name, _) => out.push_str(name),
            Tok::Punct(ch, _, _) => {
                out.push(*ch);
                if *ch == ';' && in_type.is_some() {
                    in_type = Some(false);
                }
            }
            Tok::Str(value, _) => {
                write!(out, "{value:?}").ok();
            }
            Tok::ByteStr(bytes, _) => {
                out.push_str("b\"");
                for &b in bytes {
                    match b {
                        b'\\' => out.push_str("\\\\"),
                        b'"' => out.push_str("\\\""),
                        b'\n' => out.push_str("\\n"),
                        b'\r' => out.push_str("\\r"),
                        b'\t' => out.push_str("\\t"),
                        b'\0' => out.push_str("\\0"),
                        0x20..=0x7e => out.push(b as char),
                        _ => {
                            write!(out, "\\x{b:02x}").ok();
                        }
                    }
                }
                out.push('"');
            }
            Tok::Usize(value, _) => {
                write!(out, "{value}").ok();
            }
        }
    }
}

/// Parses a Rust normal (`"..."`) or raw (`r"..."`, `r#"..."#`) string literal.
pub(crate) fn parse_str_lit(raw: &str) -> Option<String> {
    if let Some(rest) = raw.strip_prefix('r') {
        let hashes = rest.bytes().take_while(|&b| b == b'#').count();
        let after_hashes = &rest[hashes..];
        let body = after_hashes.strip_prefix('"')?;
        let end_quote = body.len().checked_sub(1 + hashes)?;
        if body.as_bytes().get(end_quote) != Some(&b'"') {
            return None;
        }
        if !body.as_bytes()[end_quote + 1..].iter().all(|&b| b == b'#') {
            return None;
        }
        return Some(body[..end_quote].to_owned());
    }

    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let esc = chars.next()?;
        match esc {
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            '\'' => out.push('\''),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '0' => out.push('\0'),
            '\n' => {
                while chars
                    .peek()
                    .is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
                {
                    chars.next();
                }
            }
            '\r' => {
                if chars.next() != Some('\n') {
                    return None;
                }
                while chars
                    .peek()
                    .is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\r'))
                {
                    chars.next();
                }
            }
            'x' => {
                let hi = chars.next()?.to_digit(16)?;
                let lo = chars.next()?.to_digit(16)?;
                let val = (hi << 4) | lo;
                if val > 0x7f {
                    return None;
                }
                out.push(char::from(val as u8));
            }
            'u' => {
                if chars.next() != Some('{') {
                    return None;
                }
                let mut val: u32 = 0;
                let mut digits = 0;
                loop {
                    let c = chars.next()?;
                    if c == '}' {
                        break;
                    }
                    if c == '_' && digits > 0 {
                        continue;
                    }
                    let d = c.to_digit(16)?;
                    digits += 1;
                    if digits > 6 {
                        return None;
                    }
                    val = (val << 4) | d;
                }
                if digits == 0 {
                    return None;
                }
                out.push(char::from_u32(val)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn is_punct(ch: char) -> bool {
    matches!(
        ch,
        '!' | '#'
            | '$'
            | '%'
            | '&'
            | '*'
            | '+'
            | ','
            | '-'
            | '.'
            | '/'
            | ':'
            | ';'
            | '<'
            | '='
            | '>'
            | '?'
            | '@'
            | '^'
            | '|'
            | '~'
    )
}

/// Lexes a Rust snippet into balanced `Tok` trees (used for expansion templates and unit tests).
pub(crate) fn lex_str(src: &str) -> Result<Vec<Tok>, MacroError> {
    let bytes = src.as_bytes();
    let mut pos = 0;
    let mut stack: Vec<(Delim, Vec<Tok>)> = vec![(Delim::None, Vec::new())];

    while pos < bytes.len() {
        let ch = src[pos..].chars().next().expect("valid utf-8 boundary");
        if ch.is_whitespace() {
            pos += ch.len_utf8();
            continue;
        }
        if src[pos..].starts_with("//") {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        if src[pos..].starts_with("/*") {
            pos += 2;
            let mut depth = 1usize;
            while pos < bytes.len() && depth > 0 {
                if bytes[pos] == b'/' && bytes.get(pos + 1) == Some(&b'*') {
                    depth += 1;
                    pos += 2;
                } else if bytes[pos] == b'*' && bytes.get(pos + 1) == Some(&b'/') {
                    depth -= 1;
                    pos += 2;
                } else {
                    pos += src[pos..].chars().next().map_or(1, char::len_utf8);
                }
            }
            if depth != 0 {
                return Err(MacroError::new(SpanId::default(), "unterminated comment"));
            }
            continue;
        }

        if let Some(delim) = match ch {
            '(' => Some(Delim::Paren),
            '[' => Some(Delim::Bracket),
            '{' => Some(Delim::Brace),
            _ => None,
        } {
            stack.push((delim, Vec::new()));
            pos += 1;
            continue;
        }
        if let Some(expected) = match ch {
            ')' => Some(Delim::Paren),
            ']' => Some(Delim::Bracket),
            '}' => Some(Delim::Brace),
            _ => None,
        } {
            let (open, inner) = stack
                .pop()
                .ok_or_else(|| MacroError::new(SpanId::default(), "unmatched closing delimiter"))?;
            if open != expected || stack.is_empty() {
                return Err(MacroError::new(
                    SpanId::default(),
                    "mismatched closing delimiter",
                ));
            }
            stack
                .last_mut()
                .expect("root frame")
                .1
                .push(Tok::Group(open, inner, SpanId::default()));
            pos += 1;
            continue;
        }

        let cur = &mut stack.last_mut().expect("root frame").1;

        if let Some(end) = scan_raw_string(src, pos)? {
            cur.push(Tok::Lit(src[pos..end].to_owned(), SpanId::default()));
            pos = end;
            continue;
        }
        if ch == '"' || src[pos..].starts_with("b\"") || src[pos..].starts_with("c\"") {
            let start = pos;
            if ch != '"' {
                pos += 1;
            }
            pos += 1;
            let mut closed = false;
            while pos < bytes.len() {
                if bytes[pos] == b'\\' {
                    pos += 1;
                    let Some(esc) = src[pos..].chars().next() else {
                        break;
                    };
                    pos += esc.len_utf8();
                    continue;
                }
                if bytes[pos] == b'"' {
                    pos += 1;
                    closed = true;
                    break;
                }
                pos += src[pos..].chars().next().map_or(1, char::len_utf8);
            }
            if !closed {
                return Err(MacroError::new(
                    SpanId::default(),
                    "unterminated string literal",
                ));
            }
            cur.push(Tok::Lit(src[start..pos].to_owned(), SpanId::default()));
            continue;
        }
        if ch == '\'' || src[pos..].starts_with("b'") {
            let start = pos;
            if ch == 'b' {
                pos += 1;
            }
            if let Some(end) = scan_char_lit(src, pos) {
                cur.push(Tok::Lit(src[start..end].to_owned(), SpanId::default()));
                pos = end;
                continue;
            }
            if ch == '\'' {
                pos += 1;
                cur.push(Tok::Punct('\'', true, SpanId::default()));
                continue;
            }
            return Err(MacroError::new(
                SpanId::default(),
                "unterminated byte literal",
            ));
        }
        if src[pos..].starts_with("r#") {
            let after = pos + 2;
            if src[after..].chars().next().is_some_and(is_ident_start) {
                let mut end = after;
                while let Some(c) = src[end..].chars().next() {
                    if is_ident_continue(c) {
                        end += c.len_utf8();
                    } else {
                        break;
                    }
                }
                cur.push(Tok::Ident(src[pos..end].to_owned(), SpanId::default()));
                pos = end;
                continue;
            }
        }
        if is_ident_start(ch) {
            let start = pos;
            pos += ch.len_utf8();
            while let Some(c) = src[pos..].chars().next() {
                if is_ident_continue(c) {
                    pos += c.len_utf8();
                } else {
                    break;
                }
            }
            cur.push(Tok::Ident(src[start..pos].to_owned(), SpanId::default()));
            continue;
        }
        if ch.is_ascii_digit() {
            let start = pos;
            while let Some(c) = src[pos..].chars().next() {
                let is_dot = c == '.'
                    && !src[pos..].starts_with("..")
                    && src[pos + 1..]
                        .chars()
                        .next()
                        .is_none_or(|n| !is_ident_start(n));
                if c.is_ascii_alphanumeric() || c == '_' || is_dot {
                    pos += 1;
                } else {
                    break;
                }
            }
            cur.push(Tok::Lit(src[start..pos].to_owned(), SpanId::default()));
            continue;
        }
        if is_punct(ch) {
            pos += 1;
            let joint = src[pos..].chars().next().is_some_and(is_punct);
            cur.push(Tok::Punct(ch, joint, SpanId::default()));
            continue;
        }
        return Err(MacroError::new(
            SpanId::default(),
            format!("unexpected character `{ch}`"),
        ));
    }

    if stack.len() != 1 {
        return Err(MacroError::new(SpanId::default(), "unclosed delimiter"));
    }
    Ok(stack.pop().expect("root frame").1)
}

fn scan_raw_string(src: &str, pos: usize) -> Result<Option<usize>, MacroError> {
    let rest = &src[pos..];
    let prefix_len = if rest.starts_with("br") || rest.starts_with("cr") {
        2
    } else if rest.starts_with('r') {
        1
    } else {
        return Ok(None);
    };
    let after = &rest[prefix_len..];
    let hashes = after.bytes().take_while(|&b| b == b'#').count();
    if after.as_bytes().get(hashes) != Some(&b'"') {
        return Ok(None);
    }
    let body_start = pos + prefix_len + hashes + 1;
    let bytes = src.as_bytes();
    let mut i = body_start;
    while i < bytes.len() {
        if bytes[i] == b'"'
            && i + 1 + hashes <= bytes.len()
            && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
        {
            return Ok(Some(i + 1 + hashes));
        }
        i += 1;
    }
    Err(MacroError::new(
        SpanId::default(),
        "unterminated raw string literal",
    ))
}

fn scan_char_lit(src: &str, quote_pos: usize) -> Option<usize> {
    let mut i = quote_pos + 1;
    let bytes = src.as_bytes();
    let first = src[i..].chars().next()?;
    if first == '\\' {
        i += 1;
        let esc = src[i..].chars().next()?;
        i += esc.len_utf8();
        if esc == 'u' && bytes.get(i) == Some(&b'{') {
            while i < bytes.len() && bytes[i] != b'}' {
                i += src[i..].chars().next().map_or(1, char::len_utf8);
            }
            if bytes.get(i) != Some(&b'}') {
                return None;
            }
            i += 1;
        } else {
            while i < bytes.len() && bytes[i] != b'\'' {
                i += src[i..].chars().next().map_or(1, char::len_utf8);
            }
        }
    } else if matches!(first, '\'' | '\n' | '\r' | '\t') {
        return None;
    } else {
        i += first.len_utf8();
    }
    (bytes.get(i) == Some(&b'\'')).then_some(i + 1)
}

/// Lazily lexed static Rust template cached in a `OnceLock` for reuse across macro invocations.
pub(crate) struct CachedTemplate {
    src: &'static str,
    tokens: OnceLock<Vec<Tok>>,
}

impl CachedTemplate {
    /// Creates an uninitialized cached template backed by a static Rust snippet.
    pub(crate) const fn new(src: &'static str) -> Self {
        Self {
            src,
            tokens: OnceLock::new(),
        }
    }

    /// Returns the cached token slice, lexing `src` on first access.
    pub(crate) fn tokens(&self) -> &[Tok] {
        self.tokens
            .get_or_init(|| lex_str(self.src).expect("valid internal macro template"))
    }

    /// Expands the cached template, splicing each `$slot` placeholder from `subs`.
    pub(crate) fn expand(&self, subs: &[(&str, &[Tok])]) -> Vec<Tok> {
        substitute(self.tokens(), subs)
    }
}

fn substitute(tokens: &[Tok], subs: &[(&str, &[Tok])]) -> Vec<Tok> {
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        if let Tok::Punct('$', _, _) = tokens[i]
            && let Some(Tok::Ident(name, _)) = tokens.get(i + 1)
            && let Some((_, replacement)) = subs.iter().find(|(k, _)| k == name)
        {
            if let Some(Tok::Punct(_, joint, _)) = out.last_mut() {
                *joint = false;
            }
            out.extend_from_slice(replacement);
            i += 2;
            continue;
        }
        match &tokens[i] {
            Tok::Group(delim, inner, sid) => {
                out.push(Tok::Group(*delim, substitute(inner, subs), *sid));
            }
            other => out.push(other.clone()),
        }
        i += 1;
    }
    out
}