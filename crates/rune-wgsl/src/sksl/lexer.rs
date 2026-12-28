//! Bounded zero-dependency SkSL/AGSL lexer.

#![forbid(unsafe_code)]

use super::{MAX_SOURCE_BYTES, MAX_TOKENS, SkslError};
use crate::lexer::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TokKind {
    Ident,
    Int,
    Float,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Dot,
    Question,
    Colon,
    Plus,
    PlusPlus,
    PlusEq,
    Minus,
    MinusMinus,
    MinusEq,
    Star,
    StarEq,
    Slash,
    SlashEq,
    Percent,
    PercentEq,
    Eq,
    EqEq,
    Bang,
    BangEq,
    Lt,
    LtEq,
    Shl,
    ShlEq,
    Gt,
    GtEq,
    Shr,
    ShrEq,
    Amp,
    AmpAmp,
    AmpEq,
    Pipe,
    PipePipe,
    PipeEq,
    Caret,
    CaretCaret,
    CaretEq,
    Tilde,
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Token {
    pub kind: TokKind,
    pub span: Span,
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: u32,
    col: u32,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, bytes: src.as_bytes(), pos: 0, line: 1, col: 1 }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn peek_at(&self, off: usize) -> Option<u8> {
        self.bytes.get(self.pos + off).copied()
    }

    #[inline]
    fn bump(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), SkslError> {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c) {
                self.bump();
            } else if b == b'/' && self.peek_at(1) == Some(b'/') {
                self.bump();
                self.bump();
                while let Some(c) = self.peek() {
                    self.bump();
                    if c == b'\n' {
                        break;
                    }
                }
            } else if b == b'/' && self.peek_at(1) == Some(b'*') {
                let (start, line, col) = (self.pos, self.line, self.col);
                self.bump();
                self.bump();
                let mut closed = false;
                while let Some(c) = self.bump() {
                    if c == b'*' && self.peek() == Some(b'/') {
                        self.bump();
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return Err(SkslError::at(
                        Span { start, end: self.pos, line, col },
                        "unterminated block comment",
                    ));
                }
            } else {
                break;
            }
        }
        Ok(())
    }

    fn lex_number(&mut self, start: usize, line: u32, col: u32) -> Result<Token, SkslError> {
        if self.peek() == Some(b'0') && matches!(self.peek_at(1), Some(b'x' | b'X')) {
            self.bump();
            self.bump();
            let digits_start = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                self.bump();
            }
            if self.pos == digits_start {
                return Err(SkslError::at(
                    Span { start, end: self.pos, line, col },
                    "expected hex digits after 0x",
                ));
            }
            if matches!(self.peek(), Some(b'u' | b'U')) {
                self.bump();
            }
            return Ok(Token { kind: TokKind::Int, span: Span { start, end: self.pos, line, col } });
        }

        let mut is_float = false;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
        }
        if self.peek() == Some(b'.') {
            is_float = true;
            self.bump();
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.bump();
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.bump();
            }
            let exp_start = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.bump();
            }
            if self.pos == exp_start {
                return Err(SkslError::at(
                    Span { start, end: self.pos, line, col },
                    "expected exponent digits in float literal",
                ));
            }
        }
        if matches!(self.peek(), Some(b'f' | b'F' | b'h' | b'H')) {
            is_float = true;
            self.bump();
        } else if !is_float && matches!(self.peek(), Some(b'u' | b'U')) {
            self.bump();
        }
        let kind = if is_float { TokKind::Float } else { TokKind::Int };
        Ok(Token { kind, span: Span { start, end: self.pos, line, col } })
    }

    fn next_token(&mut self) -> Result<Token, SkslError> {
        self.skip_ws_and_comments()?;
        let (start, line, col) = (self.pos, self.line, self.col);
        let Some(b) = self.peek() else {
            return Ok(Token { kind: TokKind::Eof, span: Span { start, end: start, line, col } });
        };

        if b.is_ascii_alphabetic() || b == b'_' {
            self.bump();
            while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_') {
                self.bump();
            }
            return Ok(Token {
                kind: TokKind::Ident,
                span: Span { start, end: self.pos, line, col },
            });
        }
        if b.is_ascii_digit() || (b == b'.' && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()))
        {
            return self.lex_number(start, line, col);
        }
        if b == b'#' {
            return Err(SkslError::at(
                Span { start, end: start + 1, line, col },
                "preprocessor directives are not supported in SkSL/AGSL",
            ));
        }

        self.bump();
        let kind = match b {
            b'(' => TokKind::LParen,
            b')' => TokKind::RParen,
            b'{' => TokKind::LBrace,
            b'}' => TokKind::RBrace,
            b'[' => TokKind::LBracket,
            b']' => TokKind::RBracket,
            b';' => TokKind::Semi,
            b',' => TokKind::Comma,
            b'.' => TokKind::Dot,
            b'?' => TokKind::Question,
            b':' => TokKind::Colon,
            b'~' => TokKind::Tilde,
            b'+' => match self.peek() {
                Some(b'+') => { self.bump(); TokKind::PlusPlus }
                Some(b'=') => { self.bump(); TokKind::PlusEq }
                _ => TokKind::Plus,
            },
            b'-' => match self.peek() {
                Some(b'-') => { self.bump(); TokKind::MinusMinus }
                Some(b'=') => { self.bump(); TokKind::MinusEq }
                _ => TokKind::Minus,
            },
            b'*' => self.eat_eq(TokKind::StarEq, TokKind::Star),
            b'/' => self.eat_eq(TokKind::SlashEq, TokKind::Slash),
            b'%' => self.eat_eq(TokKind::PercentEq, TokKind::Percent),
            b'=' => self.eat_eq(TokKind::EqEq, TokKind::Eq),
            b'!' => self.eat_eq(TokKind::BangEq, TokKind::Bang),
            b'<' => match self.peek() {
                Some(b'<') => { self.bump(); self.eat_eq(TokKind::ShlEq, TokKind::Shl) }
                Some(b'=') => { self.bump(); TokKind::LtEq }
                _ => TokKind::Lt,
            },
            b'>' => match self.peek() {
                Some(b'>') => { self.bump(); self.eat_eq(TokKind::ShrEq, TokKind::Shr) }
                Some(b'=') => { self.bump(); TokKind::GtEq }
                _ => TokKind::Gt,
            },
            b'&' => match self.peek() {
                Some(b'&') => { self.bump(); TokKind::AmpAmp }
                Some(b'=') => { self.bump(); TokKind::AmpEq }
                _ => TokKind::Amp,
            },
            b'|' => match self.peek() {
                Some(b'|') => { self.bump(); TokKind::PipePipe }
                Some(b'=') => { self.bump(); TokKind::PipeEq }
                _ => TokKind::Pipe,
            },
            b'^' => match self.peek() {
                Some(b'^') => { self.bump(); TokKind::CaretCaret }
                Some(b'=') => { self.bump(); TokKind::CaretEq }
                _ => TokKind::Caret,
            },
            _ => {
                let ch = self.src[start..].chars().next().unwrap_or('?');
                return Err(SkslError::at(
                    Span { start, end: start + ch.len_utf8(), line, col },
                    format!("unexpected character '{ch}'"),
                ));
            }
        };
        Ok(Token { kind, span: Span { start, end: self.pos, line, col } })
    }

    #[inline]
    fn eat_eq(&mut self, with_eq: TokKind, without: TokKind) -> TokKind {
        if self.peek() == Some(b'=') {
            self.bump();
            with_eq
        } else {
            without
        }
    }
}

pub(super) fn lex(source: &str) -> Result<Vec<Token>, SkslError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(SkslError::msg(format!(
            "SkSL source exceeds {MAX_SOURCE_BYTES}-byte limit ({} bytes)",
            source.len()
        )));
    }
    let mut lexer = Lexer::new(source);
    let mut tokens = Vec::new();
    loop {
        let tok = lexer.next_token()?;
        if tok.kind == TokKind::Eof {
            tokens.push(tok);
            break;
        }
        if tokens.len() >= MAX_TOKENS {
            return Err(SkslError::at(
                tok.span,
                format!("SkSL source exceeds {MAX_TOKENS}-token limit"),
            ));
        }
        tokens.push(tok);
    }
    Ok(tokens)
}

pub(super) fn parse_int_lit(raw_tok: &str, span: Span) -> Result<i64, SkslError> {
    let raw = raw_tok.trim_end_matches(['u', 'U']);
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        let val = u32::from_str_radix(hex, 16)
            .map_err(|_| SkslError::at(span, format!("invalid hex integer literal '{raw}'")))?;
        return Ok(i64::from(val as i32));
    }
    let val = raw
        .parse::<i64>()
        .map_err(|_| SkslError::at(span, format!("invalid integer literal '{raw}'")))?;
    if val > i64::from(i32::MAX) || val < i64::from(i32::MIN) {
        return Err(SkslError::at(span, format!("integer literal '{raw}' out of i32 range")));
    }
    Ok(val)
}

pub(super) fn normalize_float_lit(raw: &str, span: Span) -> Result<String, SkslError> {
    let trimmed = raw.trim_end_matches(['f', 'F', 'h', 'H']);
    let parsed: f64 = trimmed
        .parse()
        .map_err(|_| SkslError::at(span, format!("invalid float literal '{raw}'")))?;
    if !parsed.is_finite() || !(parsed as f32).is_finite() {
        return Err(SkslError::at(span, format!("float literal '{raw}' overflows f32")));
    }
    let (mant, exp) = match trimmed.find(['e', 'E']) {
        Some(i) => (&trimmed[..i], Some(&trimmed[i + 1..])),
        None => (trimmed, None),
    };
    let mut out = String::with_capacity(trimmed.len() + 3);
    if mant.starts_with('.') {
        out.push('0');
        out.push_str(mant);
    } else if mant.ends_with('.') {
        out.push_str(mant);
        out.push('0');
    } else if !mant.contains('.') {
        out.push_str(mant);
        out.push_str(".0");
    } else {
        out.push_str(mant);
    }
    if let Some(e) = exp {
        out.push('e');
        out.push_str(e);
    }
    Ok(out)
}
