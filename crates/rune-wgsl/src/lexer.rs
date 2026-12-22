//! Zero-dependency WGSL lexer with line/column diagnostics and nested block comment support.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::fmt;
use std::ops::Deref;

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

/// Compact lifetime-free token stored inside pooled scratch buffers (`&source[span.start..span.end]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawToken {
    pub(crate) kind: TokenKind,
    pub(crate) span: Span,
}

// `Span` is 24 B (64-bit) / 16 B (32-bit); omitting `&str` drops `Token` from 48 B -> 32 B (28 B -> 20 B).
const _: () = assert!(std::mem::size_of::<RawToken>() < std::mem::size_of::<Token<'static>>());
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<RawToken>() <= 32);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<RawToken>() <= 20);

const SWAR_ONE: u64 = 0x0101_0101_0101_0101;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_SPACE: u64 = 0x2020_2020_2020_2020;
const CLS_IDENT_START: u8 = 1 << 0;
const CLS_IDENT_CONT: u8 = 1 << 1;
const CLS_DIGIT: u8 = 1 << 2;
const CLS_HEX: u8 = 1 << 3;
/// ASCII letters outside `e|E|f|h` that stop `2.x` from consuming `.` as a float dot.
const CLS_DOT_STOP: u8 = 1 << 4;
const MAX_RETAINED_CAP: usize = 4_096;

const fn build_byte_class() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut b = 0usize;
    while b < 256 {
        let c = b as u8;
        let alpha = c.is_ascii_alphabetic();
        let mut bits = 0u8;
        if alpha || c == b'_' { bits |= CLS_IDENT_START | CLS_IDENT_CONT; }
        if c.is_ascii_digit() { bits |= CLS_IDENT_CONT | CLS_DIGIT | CLS_HEX; }
        if matches!(c, b'a'..=b'f' | b'A'..=b'F') { bits |= CLS_HEX; }
        if alpha && !matches!(c, b'e' | b'E' | b'f' | b'h') { bits |= CLS_DOT_STOP; }
        table[b] = bits;
        b += 1;
    }
    table
}

/// Unambiguous 1-byte delimiters/punctuation checked after the `.digit` float-literal branch.
const fn build_single_char_token() -> [Option<TokenKind>; 256] {
    const PAIRS: [(u8, TokenKind); 12] = [
        (b'(', TokenKind::LParen), (b')', TokenKind::RParen), (b'{', TokenKind::LBrace),
        (b'}', TokenKind::RBrace), (b'[', TokenKind::LBracket), (b']', TokenKind::RBracket),
        (b'@', TokenKind::At), (b':', TokenKind::Colon), (b';', TokenKind::Semi),
        (b',', TokenKind::Comma), (b'.', TokenKind::Dot), (b'~', TokenKind::Tilde),
    ];
    let mut table = [None; 256];
    let mut i = 0usize;
    while i < PAIRS.len() {
        table[PAIRS[i].0 as usize] = Some(PAIRS[i].1);
        i += 1;
    }
    table
}

static BYTE_CLASS: [u8; 256] = build_byte_class();
static SINGLE_CHAR_TOKEN: [Option<TokenKind>; 256] = build_single_char_token();

std::thread_local! {
    static RAW_TOKEN_POOL: RefCell<Option<Vec<RawToken>>> = const { RefCell::new(None) };
}

/// RAII handle owning a pooled `Vec<RawToken>` (fresh on contention/teardown, dropped on unwind).
pub(crate) struct RawTokenGuard {
    buf: Option<Vec<RawToken>>,
}

impl RawTokenGuard {
    #[inline]
    fn acquire(min_cap: usize) -> Self {
        let mut buf = RAW_TOKEN_POOL
            .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
            .ok()
            .flatten()
            .unwrap_or_default();
        buf.clear();
        if buf.capacity() < min_cap { buf.reserve(min_cap); }
        Self { buf: Some(buf) }
    }
}

impl Deref for RawTokenGuard {
    type Target = [RawToken];
    #[inline]
    fn deref(&self) -> &[RawToken] { self.buf.as_deref().unwrap_or(&[]) }
}

impl Drop for RawTokenGuard {
    fn drop(&mut self) {
        let Some(mut buf) = self.buf.take() else { return };
        if std::thread::panicking() { return; }
        buf.clear();
        if buf.capacity() > MAX_RETAINED_CAP { buf.shrink_to(MAX_RETAINED_CAP); }
        // Hold unpooled/displaced Vecs in an outer Option so they drop outside the RefCell borrow.
        let mut spill = Some(buf);
        if let Ok(Some(displaced)) = RAW_TOKEN_POOL.try_with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else { return None };
            spill.take().and_then(|returned| slot.replace(returned))
        }) {
            drop(displaced);
        }
    }
}

#[inline]
fn swar_read_u64(bytes: &[u8], i: usize) -> u64 {
    let b = &bytes[i..i + 8];
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

/// Sets `0x80` in each byte lane of `word` equal to `byte` with zero cross-lane carry.
#[inline]
fn swar_eq_byte(word: u64, byte: u8) -> u64 {
    let x = word ^ (SWAR_ONE * u64::from(byte));
    !(((x & SWAR_LO7) + SWAR_LO7) | x) & SWAR_HI
}

#[inline]
fn swar_skip_comment_ascii<const BLOCK: bool>(bytes: &[u8], i: &mut usize, col: &mut u32) {
    while *i + 8 <= bytes.len() {
        let word = swar_read_u64(bytes, *i);
        let mut hit = (word & SWAR_HI) | swar_eq_byte(word, b'\n') | swar_eq_byte(word, b'\r');
        if BLOCK {
            hit |= swar_eq_byte(word, b'/') | swar_eq_byte(word, b'*');
        }
        if hit == 0 {
            *i += 8;
            *col += 8;
            continue;
        }
        let adv = (hit.trailing_zeros() >> 3) as usize;
        *i += adv;
        *col += adv as u32;
        break;
    }
}

/// Tokenizes WGSL `source` into a flat vector terminated by `TokenKind::Eof`.
pub fn tokenize(source: &str) -> Result<Vec<Token<'_>>, super::WgslError> {
    let raw = tokenize_raw_pooled(source)?;
    Ok(raw.iter().map(|t| Token { kind: t.kind, text: &source[t.span.start..t.span.end], span: t.span }).collect())
}

/// Tokenizes WGSL `source` into a thread-local pooled [`RawToken`] buffer.
pub(crate) fn tokenize_raw_pooled(source: &str) -> Result<RawTokenGuard, super::WgslError> {
    let mut guard = RawTokenGuard::acquire(source.len() / 5 + 8);
    tokenize_raw_into(source, guard.buf.get_or_insert_with(Vec::new))?;
    Ok(guard)
}

/// Clears `out` and tokenizes WGSL `source` into compact [`RawToken`]s ending with `TokenKind::Eof`.
pub(crate) fn tokenize_raw_into(source: &str, out: &mut Vec<RawToken>) -> Result<(), super::WgslError> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1u32;
    let mut col = 1u32;
    out.clear();
    let est = len / 5 + 8;
    if out.capacity() < est { out.reserve(est); }

    while i < len {
        let b = bytes[i];
        // Skip horizontal whitespace (` ` and `\t`; `0x0B`/`0x0C` remain unexpected characters).
        if b == b' ' || b == b'\t' {
            if b == b' ' {
                while i + 8 <= len && swar_read_u64(bytes, i) == SWAR_SPACE { i += 8; col += 8; }
            }
            while i < len && (bytes[i] == b' ' || bytes[i] == b'\t') { i += 1; col += 1; }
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
            while i < len {
                swar_skip_comment_ascii::<false>(bytes, &mut i, &mut col);
                if i >= len || bytes[i] == b'\n' || bytes[i] == b'\r' { break; }
                if (bytes[i] & 0xC0) != 0x80 { col += 1; }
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
                swar_skip_comment_ascii::<true>(bytes, &mut i, &mut col);
                if i >= len { break; }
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
                    if (bytes[i] & 0xC0) != 0x80 { col += 1; }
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
        let cls = BYTE_CLASS[b as usize];

        // Identifier / keyword
        if (cls & CLS_IDENT_START) != 0 {
            i += 1;
            while i < len && (BYTE_CLASS[bytes[i] as usize] & CLS_IDENT_CONT) != 0 {
                i += 1;
            }
            col += (i - start) as u32;
            out.push(RawToken { kind: TokenKind::Ident, span: Span { start, end: i, line, col: start_col } });
            continue;
        }

        // Numeric literal (hex, decimal int, or float)
        if (cls & CLS_DIGIT) != 0
            || (b == b'.' && i + 1 < len && (BYTE_CLASS[bytes[i + 1] as usize] & CLS_DIGIT) != 0)
        {
            let mut is_float = b == b'.';
            if b == b'0' && i + 1 < len && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                while i < len && (BYTE_CLASS[bytes[i] as usize] & CLS_HEX) != 0 {
                    i += 1;
                }
                if i < len && (bytes[i] == b'u' || bytes[i] == b'i') {
                    i += 1;
                }
            } else {
                while i < len && (BYTE_CLASS[bytes[i] as usize] & CLS_DIGIT) != 0 {
                    i += 1;
                }
                if i < len
                    && bytes[i] == b'.'
                    && !(i + 1 < len && (BYTE_CLASS[bytes[i + 1] as usize] & CLS_DOT_STOP) != 0)
                {
                    is_float = true;
                    i += 1;
                    while i < len && (BYTE_CLASS[bytes[i] as usize] & CLS_DIGIT) != 0 {
                        i += 1;
                    }
                }
                if i < len && (bytes[i] == b'e' || bytes[i] == b'E') {
                    is_float = true;
                    i += 1;
                    if i < len && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    while i < len && (BYTE_CLASS[bytes[i] as usize] & CLS_DIGIT) != 0 {
                        i += 1;
                    }
                }
                if i < len {
                    match bytes[i] {
                        b'f' | b'h' => {
                            is_float = true;
                            i += 1;
                        }
                        b'u' | b'i' if !is_float => {
                            i += 1;
                        }
                        _ => {}
                    }
                }
            }
            col += (i - start) as u32;
            let kind = if is_float { TokenKind::FloatLit } else { TokenKind::IntLit };
            out.push(RawToken { kind, span: Span { start, end: i, line, col: start_col } });
            continue;
        }

        // Unambiguous single-character delimiters / punctuation
        if let Some(kind) = SINGLE_CHAR_TOKEN[b as usize] {
            i += 1;
            col += 1;
            out.push(RawToken { kind, span: Span { start, end: i, line, col: start_col } });
            continue;
        }

        // Operators & multi-character punctuation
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
        out.push(RawToken { kind, span: Span { start, end: i, line, col: start_col } });
    }

    out.push(RawToken { kind: TokenKind::Eof, span: Span { start: len, end: len, line, col } });
    Ok(())
}

#[cfg(test)]
#[path = "lexer_fast_tests.rs"]
mod lexer_fast_tests;
