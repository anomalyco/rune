//! Zero-dependency Rust lexer, balanced delimiter tree, and canonical token renderer for `guard`.

use std::collections::HashSet;
use std::fmt::Write as _;

use super::GuardError;

/// Maximum balanced delimiter nesting depth (`(`, `[`, `{`) accepted by the guard lexer.
///
/// Matches the 128-level nesting limit used across Rune's other parsers (`rune-wgsl`, `rune-toml`,
/// `rune-markdown`) so downstream recursive `Token::Group` walkers stay well within thread stacks.
pub(crate) const MAX_DELIM_DEPTH: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delim {
    Paren,
    Bracket,
    Brace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LitKind {
    Int(String),
    Float(String),
    Str,
    ByteStr,
    CStr,
    Byte,
    Char,
    Bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Token {
    Ident(String),
    Lifetime(String),
    Lit { kind: LitKind, raw: String },
    Punct(char, bool),
    Group(Delim, Vec<Token>),
}

impl Token {
    pub(crate) fn is_ident(&self, expected: &str) -> bool {
        matches!(self, Self::Ident(name) if name == expected)
    }

    pub(crate) fn is_punct(&self, expected: char) -> bool {
        matches!(self, Self::Punct(ch, _) if *ch == expected)
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        let Self::Group(_, first) = self else {
            return;
        };
        if first.is_empty() {
            return;
        }
        let mut work = std::mem::take(first);
        while let Some(mut tok) = work.pop() {
            if let Self::Group(_, ref mut inner) = tok {
                work.append(inner);
            }
        }
    }
}

pub(crate) fn is_single_punct(tokens: &[Token], idx: usize, ch: char) -> bool {
    matches!(tokens.get(idx), Some(Token::Punct(c, false)) if *c == ch)
        && (idx == 0 || !matches!(tokens[idx - 1], Token::Punct(prev, true) if prev == ch))
}

pub(crate) fn is_standalone_punct(tokens: &[Token], idx: usize, ch: char) -> bool {
    matches!(tokens.get(idx), Some(Token::Punct(c, false)) if *c == ch)
        && (idx == 0 || !matches!(tokens[idx - 1], Token::Punct(_, true)))
}

pub(crate) fn is_punct_pair(tokens: &[Token], idx: usize, a: char, b: char) -> bool {
    matches!(tokens.get(idx), Some(Token::Punct(c, true)) if *c == a)
        && matches!(tokens.get(idx + 1), Some(Token::Punct(c, _)) if *c == b)
}

pub(crate) fn is_exact_punct_pair(tokens: &[Token], idx: usize, a: char, b: char) -> bool {
    is_punct_pair(tokens, idx, a, b)
        && matches!(tokens.get(idx + 1), Some(Token::Punct(_, false)))
        && (idx == 0 || !matches!(tokens[idx - 1], Token::Punct(_, true)))
}

pub(crate) fn canonical_ident(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

pub(crate) fn collect_idents(tokens: &[Token], out: &mut HashSet<String>) {
    for tok in tokens {
        match tok {
            Token::Ident(name) => {
                out.insert(canonical_ident(name).to_owned());
            }
            Token::Lit {
                kind: LitKind::Str,
                raw,
            } => collect_format_str_idents(raw, out),
            Token::Group(_, inner) => collect_idents(inner, out),
            Token::Lifetime(_) | Token::Lit { .. } | Token::Punct(_, _) => {}
        }
    }
}

fn str_lit_body(raw: &str) -> (bool, &str) {
    if let Some(after_r) = raw.strip_prefix('r') {
        let hashes = after_r.bytes().take_while(|&b| b == b'#').count();
        let start = 2 + hashes;
        let end = raw.len().saturating_sub(1 + hashes);
        (true, raw.get(start..end).unwrap_or(""))
    } else {
        (
            false,
            raw.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(raw),
        )
    }
}

fn take_fmt_param<'a>(s: &'a str, out: &mut HashSet<String>) -> &'a str {
    let (ident_start, had_raw) = if s.starts_with("r#") { (2, true) } else { (0, false) };
    let end = scan_ident_end(s, ident_start);
    if end > ident_start
        && let Some(rest) = s[end..].strip_prefix('$')
    {
        out.insert(s[ident_start..end].to_owned());
        return rest;
    }
    if !had_raw {
        let digits = s.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            return s[digits..].strip_prefix('$').unwrap_or(&s[digits..]);
        }
    }
    s
}

fn collect_format_str_idents(raw: &str, out: &mut HashSet<String>) {
    let (is_raw, body) = str_lit_body(raw);
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !is_raw && bytes[i] == b'\\' {
            i += 1;
            if bytes.get(i) == Some(&b'u') && bytes.get(i + 1) == Some(&b'{') {
                i += 2;
                while i < bytes.len() && bytes[i] != b'}' {
                    i += 1;
                }
                i += usize::from(i < bytes.len());
            } else if i < bytes.len() {
                i += body[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if bytes[i] == b'}' {
            i += 1 + usize::from(bytes.get(i + 1) == Some(&b'}'));
            continue;
        }
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        if bytes.get(i + 1) == Some(&b'{') {
            i += 2;
            continue;
        }
        let start = i + 1;
        let mut j = start;
        while j < bytes.len() && bytes[j] != b'}' && bytes[j] != b'{' {
            if !is_raw && bytes[j] == b'\\' {
                j += 1;
                if j < bytes.len() {
                    j += body[j..].chars().next().map_or(1, char::len_utf8);
                }
            } else {
                j += 1;
            }
        }
        if j >= bytes.len() {
            break;
        }
        if bytes[j] == b'{' {
            i = j;
            continue;
        }
        let placeholder = &body[start..j];
        let (arg, fmt_spec) = placeholder
            .split_once(':')
            .map_or((placeholder, None), |(a, s)| (a, Some(s)));
        let ident = canonical_ident(arg.trim());
        if !ident.is_empty() && scan_ident_end(ident, 0) == ident.len() {
            out.insert(ident.to_owned());
        }
        if let Some(spec) = fmt_spec {
            let fill_end = if !is_raw && spec.starts_with('\\') && spec.len() >= 2 {
                1 + spec[1..].chars().next().map_or(0, char::len_utf8)
            } else {
                spec.chars().next().map_or(0, char::len_utf8)
            };
            let mut s = if let Some(rest) = spec[fill_end..].strip_prefix(['<', '^', '>']) {
                rest
            } else {
                spec.strip_prefix(['<', '^', '>']).unwrap_or(spec)
            };
            s = s.strip_prefix(['+', '-']).unwrap_or(s);
            s = s.strip_prefix('#').unwrap_or(s);
            s = s.strip_prefix('0').unwrap_or(s);
            s = take_fmt_param(s, out);
            if let Some(after_dot) = s.strip_prefix('.')
                && !after_dot.starts_with('*')
            {
                take_fmt_param(after_dot, out);
            }
        }
        i = j + 1;
    }
}

pub(crate) fn render_tokens(tokens: &[Token]) -> String {
    let mut out = String::new();
    write_tokens(tokens, &mut out);
    out
}

pub(crate) fn write_tokens(tokens: &[Token], out: &mut String) {
    let mut prev_joint = false;
    for (idx, tok) in tokens.iter().enumerate() {
        if idx > 0 && !prev_joint {
            out.push(' ');
        }
        prev_joint = matches!(tok, Token::Punct(_, true));
        match tok {
            Token::Ident(name) => out.push_str(name),
            Token::Lifetime(name) => {
                out.push('\'');
                out.push_str(name);
            }
            Token::Lit { raw, .. } => out.push_str(raw),
            Token::Punct(ch, _) => out.push(*ch),
            Token::Group(Delim::Paren, inner) => {
                out.push('(');
                write_tokens(inner, out);
                out.push(')');
            }
            Token::Group(Delim::Bracket, inner) => {
                out.push('[');
                write_tokens(inner, out);
                out.push(']');
            }
            Token::Group(Delim::Brace, inner) => {
                if inner.is_empty() {
                    out.push_str("{}");
                } else {
                    out.push_str("{ ");
                    write_tokens(inner, out);
                    out.push_str(" }");
                }
            }
        }
    }
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn is_rust_joint(a: char, b: char) -> bool {
    matches!(
        (a, b),
        (':', ':')
            | ('-', '>')
            | ('=', '>')
            | ('.', '.')
            | ('.', '=')
            | ('=', '=')
            | ('!', '=')
            | ('<', '=')
            | ('>', '=')
            | ('&', '&')
            | ('|', '|')
            | ('<', '<')
            | ('>', '>')
            | ('+', '=')
            | ('-', '=')
            | ('*', '=')
            | ('/', '=')
            | ('%', '=')
            | ('^', '=')
            | ('&', '=')
            | ('|', '=')
            | ('<', '-')
    )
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

fn push_doc_attr(out: &mut Vec<Token>, inner: bool, text: &str) {
    out.push(Token::Punct('#', false));
    if inner {
        out.push(Token::Punct('!', false));
    }
    let mut raw = String::with_capacity(text.len() + 2);
    write!(raw, "{text:?}").ok();
    out.push(Token::Group(
        Delim::Bracket,
        vec![
            Token::Ident("doc".to_owned()),
            Token::Punct('=', false),
            Token::Lit {
                kind: LitKind::Str,
                raw,
            },
        ],
    ));
}

pub(crate) fn lex(src: &str) -> Result<Vec<Token>, GuardError> {
    let bytes = src.as_bytes();
    let mut pos = 0;
    let mut stack: Vec<(Option<Delim>, Vec<Token>)> = vec![(None, Vec::new())];

    while pos < bytes.len() {
        let rest = &src[pos..];
        let ch = rest.chars().next().expect("valid utf-8 boundary");
        if ch.is_whitespace() {
            pos += ch.len_utf8();
            continue;
        }

        if rest.starts_with("//") {
            let line_end = rest.find('\n').map_or(bytes.len(), |n| pos + n);
            let body = src[pos..line_end].strip_suffix('\r').unwrap_or(&src[pos..line_end]);
            let cur = &mut stack.last_mut().expect("root frame").1;
            if let Some(doc) = body.strip_prefix("///")
                && !doc.starts_with('/')
            {
                push_doc_attr(cur, false, doc);
            } else if let Some(doc) = body.strip_prefix("//!") {
                push_doc_attr(cur, true, doc);
            }
            pos = if line_end < bytes.len() {
                line_end + 1
            } else {
                line_end
            };
            continue;
        }

        if rest.starts_with("/*") {
            let start = pos;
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
                return Err(GuardError::new("unterminated block comment"));
            }
            let comment = &src[start..pos];
            let cur = &mut stack.last_mut().expect("root frame").1;
            if comment.len() >= 5 && comment.starts_with("/**") && !comment.starts_with("/***") {
                push_doc_attr(cur, false, &comment[3..comment.len() - 2]);
            } else if comment.len() >= 5 && comment.starts_with("/*!") {
                push_doc_attr(cur, true, &comment[3..comment.len() - 2]);
            }
            continue;
        }

        if let Some(delim) = match ch {
            '(' => Some(Delim::Paren),
            '[' => Some(Delim::Bracket),
            '{' => Some(Delim::Brace),
            _ => None,
        } {
            if stack.len() > MAX_DELIM_DEPTH {
                return Err(GuardError::depth_limit(format!(
                    "delimiter nesting exceeds maximum depth ({MAX_DELIM_DEPTH})"
                )));
            }
            stack.push((Some(delim), Vec::new()));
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
                .ok_or_else(|| GuardError::new("unmatched closing delimiter"))?;
            if open != Some(expected) {
                return Err(GuardError::new("mismatched or unmatched closing delimiter"));
            }
            stack
                .last_mut()
                .expect("root frame")
                .1
                .push(Token::Group(expected, inner));
            pos += 1;
            continue;
        }

        let cur = &mut stack.last_mut().expect("root frame").1;

        if let Some((kind, end)) = scan_raw_string(src, pos)? {
            cur.push(Token::Lit {
                kind,
                raw: src[pos..end].to_owned(),
            });
            pos = end;
            continue;
        }

        if ch == '"' || rest.starts_with("b\"") || rest.starts_with("c\"") {
            let (kind, quote_pos) = match ch {
                '"' => (LitKind::Str, pos),
                'b' => (LitKind::ByteStr, pos + 1),
                _ => (LitKind::CStr, pos + 1),
            };
            let end = scan_quoted_string(src, quote_pos)?;
            cur.push(Token::Lit {
                kind,
                raw: src[pos..end].to_owned(),
            });
            pos = end;
            continue;
        }

        if rest.starts_with("b'") {
            let end = scan_char_lit(src, pos + 1)?
                .ok_or_else(|| GuardError::new("invalid byte literal"))?;
            cur.push(Token::Lit {
                kind: LitKind::Byte,
                raw: src[pos..end].to_owned(),
            });
            pos = end;
            continue;
        }

        if ch == '\'' {
            if let Some(end) = scan_char_lit(src, pos)? {
                cur.push(Token::Lit {
                    kind: LitKind::Char,
                    raw: src[pos..end].to_owned(),
                });
                pos = end;
                continue;
            }
            let lt_start = pos + 1;
            let lt_end = if src[lt_start..].starts_with("r#") {
                scan_ident_end(src, lt_start + 2)
            } else {
                scan_ident_end(src, lt_start)
            };
            if lt_end == lt_start {
                return Err(GuardError::new("invalid lifetime or character literal"));
            }
            cur.push(Token::Lifetime(src[lt_start..lt_end].to_owned()));
            pos = lt_end;
            continue;
        }

        if rest.starts_with("r#") {
            let end = scan_ident_end(src, pos + 2);
            if end > pos + 2 {
                cur.push(Token::Ident(src[pos..end].to_owned()));
                pos = end;
                continue;
            }
        }

        if is_ident_start(ch) {
            let end = scan_ident_end(src, pos);
            let word = &src[pos..end];
            if word == "true" || word == "false" {
                cur.push(Token::Lit {
                    kind: LitKind::Bool,
                    raw: word.to_owned(),
                });
            } else {
                cur.push(Token::Ident(word.to_owned()));
            }
            pos = end;
            continue;
        }

        if ch.is_ascii_digit() {
            let (kind, end) = scan_number(src, pos)?;
            cur.push(Token::Lit {
                kind,
                raw: src[pos..end].to_owned(),
            });
            pos = end;
            continue;
        }

        if is_punct(ch) {
            pos += 1;
            let after = &src[pos..];
            let joint = !after.starts_with("//")
                && !after.starts_with("/*")
                && after.chars().next().is_some_and(|n| is_rust_joint(ch, n));
            cur.push(Token::Punct(ch, joint));
            continue;
        }

        return Err(GuardError::new(format!("unexpected character `{ch}`")));
    }

    if stack.len() != 1 {
        return Err(GuardError::new("unclosed delimiter"));
    }
    Ok(stack.pop().expect("root frame").1)
}

fn scan_ident_end(src: &str, start: usize) -> usize {
    let mut end = start;
    if let Some(first) = src[end..].chars().next()
        && is_ident_start(first)
    {
        end += first.len_utf8();
        while let Some(c) = src[end..].chars().next() {
            if is_ident_continue(c) {
                end += c.len_utf8();
            } else {
                break;
            }
        }
    }
    end
}

fn scan_raw_string(src: &str, pos: usize) -> Result<Option<(LitKind, usize)>, GuardError> {
    let rest = &src[pos..];
    let (kind, prefix_len) = if rest.starts_with("br") {
        (LitKind::ByteStr, 2)
    } else if rest.starts_with("cr") {
        (LitKind::CStr, 2)
    } else if rest.starts_with('r') {
        (LitKind::Str, 1)
    } else {
        return Ok(None);
    };
    let after = &rest[prefix_len..];
    let hashes = after.bytes().take_while(|&b| b == b'#').count();
    if after.as_bytes().get(hashes) != Some(&b'"') {
        return Ok(None);
    }
    let bytes = src.as_bytes();
    let mut i = pos + prefix_len + hashes + 1;
    while i < bytes.len() {
        if bytes[i] == b'"'
            && i + 1 + hashes <= bytes.len()
            && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
        {
            return Ok(Some((kind, i + 1 + hashes)));
        }
        i += 1;
    }
    Err(GuardError::new("unterminated raw string literal"))
}

fn scan_quoted_string(src: &str, quote_pos: usize) -> Result<usize, GuardError> {
    let mut i = quote_pos + 1;
    let bytes = src.as_bytes();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 1;
            let esc = src[i..]
                .chars()
                .next()
                .ok_or_else(|| GuardError::new("unterminated string escape"))?;
            i += esc.len_utf8();
            continue;
        }
        if b == b'"' {
            return Ok(i + 1);
        }
        let ch = src[i..].chars().next().expect("valid utf-8 boundary");
        i += ch.len_utf8();
    }
    Err(GuardError::new("unterminated string literal"))
}

fn scan_char_lit(src: &str, quote_pos: usize) -> Result<Option<usize>, GuardError> {
    let mut i = quote_pos + 1;
    let Some(first) = src[i..].chars().next() else {
        return Err(GuardError::new("unterminated character literal"));
    };
    if first == '\\' {
        i += 1;
        let esc = src[i..]
            .chars()
            .next()
            .ok_or_else(|| GuardError::new("unterminated character escape"))?;
        i += esc.len_utf8();
        let bytes = src.as_bytes();
        if esc == 'u' {
            if bytes.get(i) != Some(&b'{') {
                return Err(GuardError::new("invalid unicode escape"));
            }
            i += 1;
            while i < bytes.len() && bytes[i] != b'}' {
                i += src[i..].chars().next().map_or(1, char::len_utf8);
            }
            if bytes.get(i) != Some(&b'}') {
                return Err(GuardError::new("unterminated unicode escape"));
            }
            i += 1;
        } else if esc == 'x' {
            if bytes
                .get(i..i + 2)
                .is_none_or(|pair| !pair.iter().all(u8::is_ascii_hexdigit))
            {
                return Err(GuardError::new("invalid hex escape"));
            }
            i += 2;
        }
        if src.as_bytes().get(i) != Some(&b'\'') {
            return Err(GuardError::new("unterminated character literal"));
        }
        return Ok(Some(i + 1));
    }
    if matches!(first, '\'' | '\n' | '\r' | '\t') {
        return Ok(None);
    }
    let after = i + first.len_utf8();
    if src.as_bytes().get(after) == Some(&b'\'') {
        Ok(Some(after + 1))
    } else {
        Ok(None)
    }
}

fn scan_number(src: &str, start: usize) -> Result<(LitKind, usize), GuardError> {
    let bytes = src.as_bytes();
    let mut i = start;
    if bytes.get(i) == Some(&b'0')
        && let Some(&base) = bytes.get(i + 1)
        && matches!(base, b'x' | b'o' | b'b')
    {
        i += 2;
        let digits_start = i;
        let mut has_digit = false;
        while i < bytes.len() {
            let b = bytes[i];
            let ok = match base {
                b'x' => b.is_ascii_hexdigit(),
                b'o' => (b'0'..=b'7').contains(&b),
                _ => b == b'0' || b == b'1',
            };
            if ok {
                has_digit = true;
                i += 1;
            } else if b == b'_' {
                i += 1;
            } else {
                break;
            }
        }
        if i == digits_start || !has_digit {
            return Err(GuardError::new("missing digits in numeric literal"));
        }
        let suf_end = scan_ident_end(src, i);
        let suffix = src[i..suf_end].to_owned();
        return Ok((LitKind::Int(suffix), suf_end));
    }

    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
        i += 1;
    }
    let mut is_float = false;
    if bytes.get(i) == Some(&b'.')
        && bytes.get(i + 1) != Some(&b'.')
        && src[i + 1..].chars().next().is_none_or(|c| !is_ident_start(c))
    {
        is_float = true;
        i += 1;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
    }
    if bytes.get(i).is_some_and(|&b| b == b'e' || b == b'E') {
        is_float = true;
        i += 1;
        if bytes.get(i).is_some_and(|&b| b == b'+' || b == b'-') {
            i += 1;
        }
        let mut has_exp = false;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            if bytes[i].is_ascii_digit() {
                has_exp = true;
            }
            i += 1;
        }
        if !has_exp {
            return Err(GuardError::new("missing exponent digits in float literal"));
        }
    }
    let suf_end = scan_ident_end(src, i);
    let suffix = src[i..suf_end].to_owned();
    if suffix == "f32" || suffix == "f64" {
        is_float = true;
    }
    let kind = if is_float {
        LitKind::Float(suffix)
    } else {
        LitKind::Int(suffix)
    };
    Ok((kind, suf_end))
}