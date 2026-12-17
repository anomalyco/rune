//! Zero-dependency WGSL lexer with line/column diagnostics and nested block comment support.

#![forbid(unsafe_code)]

use std::fmt;

/// Source span in byte offsets + 1-based `(line, col)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub line: u32,
    pub col: u32,
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

/// WGSL lexical token kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Ident,
    IntLit,
    FloatLit,
    // Delimiters
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    // Punctuation
    At,
    Colon,
    Semi,
    Comma,
    Dot,
    Arrow,
    // Assignment / operators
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
    Amp,
    AmpAmp,
    AmpEq,
    Pipe,
    PipePipe,
    PipeEq,
    Caret,
    CaretEq,
    Tilde,
    Eof,
}

/// One scanned WGSL token borrowing its slice from the source text.
#[derive(Clone, Copy, Debug)]
pub struct Token<'a> {
    pub kind: TokenKind,
    pub text: &'a str,
    pub span: Span,
}

/// Tokenizes WGSL `source` into a flat vector terminated by `TokenKind::Eof`.
pub fn tokenize(source: &str) -> Result<Vec<Token<'_>>, super::WgslError> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1u32;
    let mut col = 1u32;
    let mut out = Vec::with_capacity(len / 5 + 8);

    while i < len {
        let b = bytes[i];
        // Skip horizontal whitespace
        if b == b' ' || b == b'\t' {
            i += 1;
            col += 1;
            continue;
        }
        // Line breaks: treat `\r\n` as a single newline and bare `\r` as a newline.
        if b == b'\r' {
            i += if i + 1 < len && bytes[i + 1] == b'\n' { 2 } else { 1 };
            line += 1;
            col = 1;
            continue;
        }
        if b == b'\n' {
            i += 1;
            line += 1;
            col = 1;
            continue;
        }
        // Line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            col += 2;
            while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                if (bytes[i] & 0xC0) != 0x80 {
                    col += 1;
                }
                i += 1;
            }
            continue;
        }
        // Nested block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start_span = Span { start: i, end: i + 2, line, col };
            i += 2;
            col += 2;
            let mut depth = 1u32;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                    col += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                    col += 2;
                } else if bytes[i] == b'\r' {
                    i += if i + 1 < len && bytes[i + 1] == b'\n' { 2 } else { 1 };
                    line += 1;
                    col = 1;
                } else if bytes[i] == b'\n' {
                    i += 1;
                    line += 1;
                    col = 1;
                } else {
                    if (bytes[i] & 0xC0) != 0x80 {
                        col += 1;
                    }
                    i += 1;
                }
            }
            if depth > 0 {
                return Err(super::WgslError::at(start_span, "unterminated block comment"));
            }
            continue;
        }

        let start = i;
        let start_col = col;

        // Identifier / keyword
        if b.is_ascii_alphabetic() || b == b'_' {
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
                col += 1;
            }
            out.push(Token {
                kind: TokenKind::Ident,
                text: &source[start..i],
                span: Span { start, end: i, line, col: start_col },
            });
            continue;
        }

        // Numeric literal (hex, decimal int, or float)
        if b.is_ascii_digit() || (b == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit()) {
            let mut is_float = b == b'.';
            if b == b'0' && i + 1 < len && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                col += 2;
                while i < len && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                    col += 1;
                }
                if i < len && (bytes[i] == b'u' || bytes[i] == b'i') {
                    i += 1;
                    col += 1;
                }
            } else {
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                    col += 1;
                }
                if i < len
                    && bytes[i] == b'.'
                    && !(i + 1 < len && bytes[i + 1].is_ascii_alphabetic() && bytes[i + 1] != b'e' && bytes[i + 1] != b'E' && bytes[i + 1] != b'f' && bytes[i + 1] != b'h')
                {
                    is_float = true;
                    i += 1;
                    col += 1;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                        col += 1;
                    }
                }
                if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
                    is_float = true;
                    i += 1;
                    col += 1;
                    if i < len && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                        col += 1;
                    }
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                        col += 1;
                    }
                }
                if i < len {
                    match bytes[i] {
                        b'f' | b'h' => {
                            is_float = true;
                            i += 1;
                            col += 1;
                        }
                        b'u' | b'i' if !is_float => {
                            i += 1;
                            col += 1;
                        }
                        _ => {}
                    }
                }
            }
            out.push(Token {
                kind: if is_float { TokenKind::FloatLit } else { TokenKind::IntLit },
                text: &source[start..i],
                span: Span { start, end: i, line, col: start_col },
            });
            continue;
        }

        // Operators & punctuation
        let b1 = bytes.get(i + 1).copied().unwrap_or(0);
        let b2 = bytes.get(i + 2).copied().unwrap_or(0);
        let (kind, adv) = match (b, b1, b2) {
            (b'<', b'<', b'=') => (TokenKind::ShlEq, 3),
            (b'>', b'>', b'=') => (TokenKind::ShrEq, 3),
            (b'-', b'>', _) => (TokenKind::Arrow, 2),
            (b'=', b'=', _) => (TokenKind::EqEq, 2),
            (b'!', b'=', _) => (TokenKind::BangEq, 2),
            (b'<', b'=', _) => (TokenKind::LtEq, 2),
            (b'<', b'<', _) => (TokenKind::Shl, 2),
            (b'>', b'=', _) => (TokenKind::GtEq, 2),
            (b'>', b'>', _) => (TokenKind::Shr, 2),
            (b'+', b'+', _) => (TokenKind::PlusPlus, 2),
            (b'+', b'=', _) => (TokenKind::PlusEq, 2),
            (b'-', b'-', _) => (TokenKind::MinusMinus, 2),
            (b'-', b'=', _) => (TokenKind::MinusEq, 2),
            (b'*', b'=', _) => (TokenKind::StarEq, 2),
            (b'/', b'=', _) => (TokenKind::SlashEq, 2),
            (b'%', b'=', _) => (TokenKind::PercentEq, 2),
            (b'&', b'&', _) => (TokenKind::AmpAmp, 2),
            (b'&', b'=', _) => (TokenKind::AmpEq, 2),
            (b'|', b'|', _) => (TokenKind::PipePipe, 2),
            (b'|', b'=', _) => (TokenKind::PipeEq, 2),
            (b'^', b'=', _) => (TokenKind::CaretEq, 2),
            (b'(', _, _) => (TokenKind::LParen, 1),
            (b')', _, _) => (TokenKind::RParen, 1),
            (b'{', _, _) => (TokenKind::LBrace, 1),
            (b'}', _, _) => (TokenKind::RBrace, 1),
            (b'[', _, _) => (TokenKind::LBracket, 1),
            (b']', _, _) => (TokenKind::RBracket, 1),
            (b'@', _, _) => (TokenKind::At, 1),
            (b':', _, _) => (TokenKind::Colon, 1),
            (b';', _, _) => (TokenKind::Semi, 1),
            (b',', _, _) => (TokenKind::Comma, 1),
            (b'.', _, _) => (TokenKind::Dot, 1),
            (b'=', _, _) => (TokenKind::Eq, 1),
            (b'!', _, _) => (TokenKind::Bang, 1),
            (b'<', _, _) => (TokenKind::Lt, 1),
            (b'>', _, _) => (TokenKind::Gt, 1),
            (b'+', _, _) => (TokenKind::Plus, 1),
            (b'-', _, _) => (TokenKind::Minus, 1),
            (b'*', _, _) => (TokenKind::Star, 1),
            (b'/', _, _) => (TokenKind::Slash, 1),
            (b'%', _, _) => (TokenKind::Percent, 1),
            (b'&', _, _) => (TokenKind::Amp, 1),
            (b'|', _, _) => (TokenKind::Pipe, 1),
            (b'^', _, _) => (TokenKind::Caret, 1),
            (b'~', _, _) => (TokenKind::Tilde, 1),
            _ => {
                let ch = source[i..].chars().next().unwrap_or('?');
                return Err(super::WgslError::at(
                    Span { start, end: i + ch.len_utf8(), line, col: start_col },
                    format!("unexpected character {ch:?}"),
                ));
            }
        };
        i += adv;
        col += adv as u32;
        out.push(Token {
            kind,
            text: &source[start..i],
            span: Span { start, end: i, line, col: start_col },
        });
    }

    out.push(Token {
        kind: TokenKind::Eof,
        text: "",
        span: Span { start: len, end: len, line, col },
    });
    Ok(out)
}