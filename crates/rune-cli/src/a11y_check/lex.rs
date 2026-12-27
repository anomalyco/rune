//! Line-preserving zero-dependency Rust lexer, delimiter matcher, and `rune-a11y-allow`
//! comment extractor for [`super::check_source`].

use rune_core::A11yAuditRule;

const MAX_DELIM_DEPTH: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TokKind {
    Ident(String),
    Str(String),
    Dot,
    ColonColon,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Eq,
    Other,
}

#[derive(Clone, Debug)]
pub(super) struct Tok {
    pub(super) kind: TokKind,
    pub(super) line: u32,
}

pub(super) struct Allow {
    pub(super) line: u32,
    pub(super) rule: A11yAuditRule,
}

fn parse_allow_comment(text: &str, line: u32, out: &mut Vec<Allow>) {
    let needle = "rune-a11y-allow(";
    let mut rest = text;
    while let Some(pos) = rest.find(needle) {
        let after = &rest[pos + needle.len()..];
        let Some(close) = after.find(')') else {
            break;
        };
        let rules_part = &after[..close];
        let tail = after[close + 1..].trim_start();
        if let Some(reason) = tail.strip_prefix(':')
            && !reason.trim().is_empty()
        {
            for slug in rules_part.split(',') {
                if let Some(rule) = A11yAuditRule::parse(slug.trim()) {
                    out.push(Allow { line, rule });
                }
            }
        }
        rest = &after[close + 1..];
    }
}

pub(super) fn lex(src: &str) -> (Vec<Tok>, Vec<Allow>) {
    let b = src.as_bytes();
    let n = b.len();
    let mut i = 0usize;
    let mut line = 1u32;
    let mut toks = Vec::new();
    let mut allows = Vec::new();

    while i < n {
        let c = b[i];
        if c == b'\n' {
            line = line.saturating_add(1);
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment.
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            let start = i + 2;
            i += 2;
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            if let Some(text) = src.get(start..i) {
                parse_allow_comment(text, line, &mut allows);
            }
            continue;
        }
        // Nested block comment.
        if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let start_line = line;
            let start = i + 2;
            i += 2;
            let mut depth = 1usize;
            while i < n && depth > 0 {
                if b[i] == b'\n' {
                    line = line.saturating_add(1);
                    i += 1;
                } else if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            let end = i.saturating_sub(2).max(start);
            if let Some(text) = src.get(start..end) {
                parse_allow_comment(text, start_line, &mut allows);
            }
            continue;
        }
        // Raw string literals: r"...", r#"..."#, br#"..."#, cr#"..."#.
        if let Some((is_str, next_i, body, new_line)) = try_lex_raw_str(src, i, line) {
            if is_str {
                toks.push(Tok { kind: TokKind::Str(body), line });
            } else {
                toks.push(Tok { kind: TokKind::Other, line });
            }
            line = new_line;
            i = next_i;
            continue;
        }
        // Normal / byte / c string literals.
        if c == b'"' || (matches!(c, b'b' | b'c') && b.get(i + 1) == Some(&b'"')) {
            let is_str = c == b'"';
            let tok_line = line;
            i += if is_str { 1 } else { 2 };
            let mut val = String::new();
            while i < n {
                let ch = b[i];
                if ch == b'\\' {
                    if let Some(&esc) = b.get(i + 1) {
                        if esc == b'\n' {
                            line = line.saturating_add(1);
                        } else if is_str {
                            match esc {
                                b'n' => val.push('\n'),
                                b't' => val.push('\t'),
                                b'r' => val.push('\r'),
                                b'"' => val.push('"'),
                                b'\\' => val.push('\\'),
                                _ => val.push(' '),
                            }
                        }
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                if ch == b'"' {
                    i += 1;
                    break;
                }
                if ch == b'\n' {
                    line = line.saturating_add(1);
                }
                if let Some(rest) = src.get(i..)
                    && let Some(uc) = rest.chars().next()
                {
                    if is_str {
                        val.push(uc);
                    }
                    i += uc.len_utf8();
                } else {
                    i += 1;
                }
            }
            toks.push(Tok {
                kind: if is_str { TokKind::Str(val) } else { TokKind::Other },
                line: tok_line,
            });
            continue;
        }
        // Char literal or lifetime.
        if c == b'\'' {
            let tok_line = line;
            if b.get(i + 1) == Some(&b'\\') {
                i = (i + 3).min(n);
                while i < n && b[i] != b'\'' && b[i] != b'\n' {
                    i += 1;
                }
                if b.get(i) == Some(&b'\'') {
                    i += 1;
                }
            } else if let Some(rest) = src.get(i + 1..)
                && let Some(uc) = rest.chars().next()
                && b.get(i + 1 + uc.len_utf8()) == Some(&b'\'')
            {
                i += 2 + uc.len_utf8();
            } else {
                // Lifetime: skip `'` and identifier bytes.
                i += 1;
                while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
            }
            toks.push(Tok { kind: TokKind::Other, line: tok_line });
            continue;
        }
        // Identifier (including `r#ident`).
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            if c == b'r' && b.get(i + 1) == Some(&b'#')
                && b.get(i + 2).is_some_and(|x| x.is_ascii_alphabetic() || *x == b'_')
            {
                i += 2;
            }
            while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let raw = src.get(start..i).unwrap_or("");
            let name = raw.strip_prefix("r#").unwrap_or(raw).to_owned();
            toks.push(Tok { kind: TokKind::Ident(name), line });
            continue;
        }
        let kind = match c {
            b'.' if b.get(i + 1) != Some(&b'.') => { i += 1; TokKind::Dot }
            b':' if b.get(i + 1) == Some(&b':') => { i += 2; TokKind::ColonColon }
            b'(' => { i += 1; TokKind::LParen }
            b')' => { i += 1; TokKind::RParen }
            b'[' => { i += 1; TokKind::LBracket }
            b']' => { i += 1; TokKind::RBracket }
            b'{' => { i += 1; TokKind::LBrace }
            b'}' => { i += 1; TokKind::RBrace }
            b'=' if !matches!(b.get(i + 1), Some(b'=' | b'>')) => { i += 1; TokKind::Eq }
            _ => {
                if let Some(rest) = src.get(i..)
                    && let Some(uc) = rest.chars().next()
                {
                    i += uc.len_utf8();
                } else {
                    i += 1;
                }
                TokKind::Other
            }
        };
        toks.push(Tok { kind, line });
    }
    (toks, allows)
}

fn try_lex_raw_str(src: &str, i: usize, mut line: u32) -> Option<(bool, usize, String, u32)> {
    let b = src.as_bytes();
    let (is_str, mut j) = match b[i] {
        b'r' => (true, i + 1),
        b'b' | b'c' if b.get(i + 1) == Some(&b'r') => (false, i + 2),
        _ => return None,
    };
    let hash_start = j;
    while b.get(j) == Some(&b'#') {
        j += 1;
    }
    let hashes = j - hash_start;
    if b.get(j) != Some(&b'"') {
        return None;
    }
    j += 1;
    let body_start = j;
    while j < b.len() {
        if b[j] == b'\n' {
            line = line.saturating_add(1);
            j += 1;
            continue;
        }
        if b[j] == b'"'
            && j + hashes < b.len()
            && b[j + 1..=j + hashes].iter().all(|&x| x == b'#')
        {
            let body = if is_str {
                src.get(body_start..j).unwrap_or("").to_owned()
            } else {
                String::new()
            };
            return Some((is_str, j + 1 + hashes, body, line));
        }
        j += 1;
    }
    None
}

pub(super) fn match_delims(toks: &[Tok]) -> Vec<Option<usize>> {
    let mut pairs = vec![None; toks.len()];
    let mut stack: Vec<(usize, u8)> = Vec::new();
    for (idx, t) in toks.iter().enumerate() {
        match t.kind {
            TokKind::LParen | TokKind::LBracket | TokKind::LBrace => {
                if stack.len() >= MAX_DELIM_DEPTH {
                    return pairs;
                }
                let tag = match t.kind {
                    TokKind::LParen => 0,
                    TokKind::LBracket => 1,
                    _ => 2,
                };
                stack.push((idx, tag));
            }
            TokKind::RParen | TokKind::RBracket | TokKind::RBrace => {
                let tag = match t.kind {
                    TokKind::RParen => 0,
                    TokKind::RBracket => 1,
                    _ => 2,
                };
                if let Some(&(open, otag)) = stack.last()
                    && otag == tag
                {
                    stack.pop();
                    pairs[open] = Some(idx);
                }
            }
            _ => {}
        }
    }
    pairs
}
