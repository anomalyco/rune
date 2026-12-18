//! Context-driven TOML v1.0 / v1.1 lexer for whitespace, comments, keys, and strings.

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::error::{Span, TomlError, TomlErrorKind};
use crate::parser::TomlVersion;
use crate::scalar::{looks_like_date, parse_unquoted_scalar};
use crate::value::Value;

/// Returns `true` if `b` is allowed in a TOML v1.0 bare key (`A-Za-z0-9_-`).
#[inline]
pub(crate) const fn is_bare_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

#[inline]
const fn is_ws(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

#[inline]
const fn is_disallowed_ctrl(b: u8) -> bool {
    matches!(b, 0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0x7F)
}

#[inline]
const fn is_value_delim(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'#' | b',' | b']' | b'}')
}

/// Byte-oriented TOML lexer operating over a valid UTF-8 source slice.
pub(crate) struct Lexer<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    version: TomlVersion,
}

impl<'a> Lexer<'a> {
    /// Creates a lexer positioned at the start of `input`.
    #[inline]
    pub(crate) const fn new(input: &'a str, version: TomlVersion) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
            version,
        }
    }

    /// Returns the configured TOML specification version.
    #[inline]
    pub(crate) const fn version(&self) -> TomlVersion {
        self.version
    }

    /// Returns the full underlying source text.
    #[inline]
    pub(crate) const fn input(&self) -> &'a str {
        self.input
    }

    /// Returns the current byte offset.
    #[inline]
    pub(crate) const fn pos(&self) -> usize {
        self.pos
    }

    /// Returns `true` when all input bytes have been consumed.
    #[inline]
    pub(crate) const fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    /// Peeks the current byte without advancing.
    #[inline]
    pub(crate) fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    /// Peeks the byte `delta` positions ahead of the cursor without advancing.
    #[inline]
    pub(crate) fn peek_at(&self, delta: usize) -> Option<u8> {
        self.bytes.get(self.pos + delta).copied()
    }

    /// Advances the cursor by `n` ASCII bytes.
    #[inline]
    pub(crate) fn advance(&mut self, n: usize) {
        self.pos += n;
    }

    #[inline]
    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    #[inline]
    fn starts_with(&self, prefix: &[u8]) -> bool {
        self.bytes[self.pos..].starts_with(prefix)
    }

    /// Builds a [`TomlError`] pointing at byte offset `offset`.
    #[cold]
    #[inline(never)]
    pub(crate) fn err(&self, kind: TomlErrorKind, offset: usize) -> TomlError {
        TomlError::at(kind, self.input, offset)
    }

    /// Skips zero or more ASCII spaces and horizontal tabs.
    #[inline]
    pub(crate) fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if is_ws(b) {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    /// Consumes a single `\n` or `\r\n`, rejecting bare `\r`.
    pub(crate) fn consume_newline(&mut self) -> Result<bool, TomlError> {
        match self.peek() {
            Some(b'\n') => {
                self.pos += 1;
                Ok(true)
            }
            Some(b'\r') => {
                if self.peek_at(1) == Some(b'\n') {
                    self.pos += 2;
                    Ok(true)
                } else {
                    Err(self.err(TomlErrorKind::BareCarriageReturn, self.pos))
                }
            }
            _ => Ok(false),
        }
    }

    /// Skips a `# ...` comment up to (not including) the terminating newline or EOF,
    /// rejecting disallowed control characters and bare `\r`.
    pub(crate) fn skip_comment(&mut self) -> Result<(), TomlError> {
        debug_assert_eq!(self.peek(), Some(b'#'));
        self.pos += 1;
        while let Some(b) = self.peek() {
            match b {
                b'\n' => break,
                b'\r' => {
                    if self.peek_at(1) == Some(b'\n') {
                        break;
                    }
                    return Err(self.err(TomlErrorKind::BareCarriageReturn, self.pos));
                }
                _ if is_disallowed_ctrl(b) => {
                    return Err(self.err(TomlErrorKind::InvalidControlChar, self.pos));
                }
                _ => self.pos += 1,
            }
        }
        Ok(())
    }

    /// Skips whitespace, `#` comments, and newlines (including `\r\n`).
    pub(crate) fn skip_ws_comment_newlines(&mut self) -> Result<(), TomlError> {
        loop {
            self.skip_ws();
            if self.peek() == Some(b'#') {
                self.skip_comment()?;
            }
            if !self.consume_newline()? {
                return Ok(());
            }
        }
    }

    /// Consumes trailing horizontal whitespace, an optional comment, and either a newline or EOF.
    pub(crate) fn expect_eol_or_eof(&mut self) -> Result<(), TomlError> {
        self.skip_ws();
        if self.peek() == Some(b'#') {
            self.skip_comment()?;
        }
        if self.is_eof() || self.consume_newline()? {
            Ok(())
        } else {
            Err(self.err(TomlErrorKind::ExpectedNewline, self.pos))
        }
    }

    /// Scans a simple key (bare, single-line basic, or single-line literal).
    fn scan_simple_key(&mut self) -> Result<(String, Span), TomlError> {
        let start = self.pos;
        match self.peek() {
            Some(b'"') => {
                if self.starts_with(b"\"\"\"") {
                    return Err(self.err(TomlErrorKind::MultilineKey, start));
                }
                let key = self.scan_basic_string()?;
                Ok((key, Span::new(start, self.pos)))
            }
            Some(b'\'') => {
                if self.starts_with(b"'''") {
                    return Err(self.err(TomlErrorKind::MultilineKey, start));
                }
                let key = self.scan_literal_string()?;
                Ok((key, Span::new(start, self.pos)))
            }
            Some(b) if is_bare_key_byte(b) => {
                self.pos += 1;
                while let Some(next) = self.peek() {
                    if is_bare_key_byte(next) {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Ok((
                    self.input[start..self.pos].to_string(),
                    Span::new(start, self.pos),
                ))
            }
            _ => Err(self.err(TomlErrorKind::ExpectedKey, start)),
        }
    }

    /// Scans a simple or dotted key (`simple (ws '.' ws simple)*`).
    pub(crate) fn scan_key(&mut self) -> Result<(Vec<String>, Span), TomlError> {
        let (first, first_span) = self.scan_simple_key()?;
        let mut parts = vec![first];
        let mut end = first_span.end;
        loop {
            let saved = self.pos;
            self.skip_ws();
            if self.peek() == Some(b'.') {
                self.pos += 1;
                self.skip_ws();
                let (part, span) = self.scan_simple_key()?;
                parts.push(part);
                end = span.end;
            } else {
                self.pos = saved;
                break;
            }
        }
        Ok((parts, Span::new(first_span.start, end)))
    }

    fn scan_basic_string(&mut self) -> Result<String, TomlError> {
        let start = self.pos;
        self.pos += 1;
        let mut out = String::new();
        let mut chunk_start = self.pos;
        loop {
            let Some(b) = self.peek() else {
                return Err(self.err(TomlErrorKind::UnterminatedString, start));
            };
            match b {
                b'"' => {
                    out.push_str(&self.input[chunk_start..self.pos]);
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    out.push_str(&self.input[chunk_start..self.pos]);
                    self.pos += 1;
                    self.scan_escape(&mut out)?;
                    chunk_start = self.pos;
                }
                b'\n' => return Err(self.err(TomlErrorKind::UnterminatedString, self.pos)),
                b'\r' => {
                    let kind = if self.peek_at(1) == Some(b'\n') {
                        TomlErrorKind::UnterminatedString
                    } else {
                        TomlErrorKind::BareCarriageReturn
                    };
                    return Err(self.err(kind, self.pos));
                }
                _ if is_disallowed_ctrl(b) => {
                    return Err(self.err(TomlErrorKind::InvalidControlChar, self.pos));
                }
                _ => self.pos += 1,
            }
        }
    }

    fn scan_multiline_basic_string(&mut self) -> Result<String, TomlError> {
        let start = self.pos;
        self.pos += 3;
        self.consume_newline()?;
        let mut out = String::new();
        let mut chunk_start = self.pos;
        loop {
            let Some(b) = self.peek() else {
                return Err(self.err(TomlErrorKind::UnterminatedString, start));
            };
            match b {
                b'"' => {
                    if let Some(done) = self.try_close_multiline(b'"', chunk_start, &mut out)? {
                        return Ok(done);
                    }
                }
                b'\\' => {
                    out.push_str(&self.input[chunk_start..self.pos]);
                    let esc_pos = self.pos;
                    self.pos += 1;
                    if matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                        self.skip_ws();
                        if !self.consume_newline()? {
                            return Err(self.err(TomlErrorKind::InvalidEscape, esc_pos));
                        }
                        loop {
                            self.skip_ws();
                            if !self.consume_newline()? {
                                break;
                            }
                        }
                    } else {
                        self.scan_escape(&mut out)?;
                    }
                    chunk_start = self.pos;
                }
                b'\r' => {
                    if self.peek_at(1) == Some(b'\n') {
                        self.pos += 2;
                    } else {
                        return Err(self.err(TomlErrorKind::BareCarriageReturn, self.pos));
                    }
                }
                _ if is_disallowed_ctrl(b) => {
                    return Err(self.err(TomlErrorKind::InvalidControlChar, self.pos));
                }
                _ => self.pos += 1,
            }
        }
    }

    fn scan_literal_string(&mut self) -> Result<String, TomlError> {
        let start = self.pos;
        self.pos += 1;
        let body_start = self.pos;
        loop {
            let Some(b) = self.peek() else {
                return Err(self.err(TomlErrorKind::UnterminatedString, start));
            };
            match b {
                b'\'' => {
                    let text = self.input[body_start..self.pos].to_string();
                    self.pos += 1;
                    return Ok(text);
                }
                b'\n' => return Err(self.err(TomlErrorKind::UnterminatedString, self.pos)),
                b'\r' => {
                    let kind = if self.peek_at(1) == Some(b'\n') {
                        TomlErrorKind::UnterminatedString
                    } else {
                        TomlErrorKind::BareCarriageReturn
                    };
                    return Err(self.err(kind, self.pos));
                }
                _ if is_disallowed_ctrl(b) => {
                    return Err(self.err(TomlErrorKind::InvalidControlChar, self.pos));
                }
                _ => self.pos += 1,
            }
        }
    }

    fn scan_multiline_literal_string(&mut self) -> Result<String, TomlError> {
        let start = self.pos;
        self.pos += 3;
        self.consume_newline()?;
        let mut out = String::new();
        let chunk_start = self.pos;
        loop {
            let Some(b) = self.peek() else {
                return Err(self.err(TomlErrorKind::UnterminatedString, start));
            };
            match b {
                b'\'' => {
                    if let Some(done) = self.try_close_multiline(b'\'', chunk_start, &mut out)? {
                        return Ok(done);
                    }
                }
                b'\r' => {
                    if self.peek_at(1) == Some(b'\n') {
                        self.pos += 2;
                    } else {
                        return Err(self.err(TomlErrorKind::BareCarriageReturn, self.pos));
                    }
                }
                _ if is_disallowed_ctrl(b) => {
                    return Err(self.err(TomlErrorKind::InvalidControlChar, self.pos));
                }
                _ => self.pos += 1,
            }
        }
    }

    fn try_close_multiline(
        &mut self,
        quote: u8,
        chunk_start: usize,
        out: &mut String,
    ) -> Result<Option<String>, TomlError> {
        let q_start = self.pos;
        let mut run = 0usize;
        while self.peek_at(run) == Some(quote) {
            run += 1;
        }
        if run < 3 {
            self.pos += run;
            return Ok(None);
        }
        if run > 5 {
            return Err(self.err(TomlErrorKind::InvalidMultilineQuote, q_start + 5));
        }
        out.push_str(&self.input[chunk_start..q_start]);
        for _ in 0..(run - 3) {
            out.push(quote as char);
        }
        self.pos = q_start + run;
        Ok(Some(core::mem::take(out)))
    }

    fn scan_escape(&mut self, out: &mut String) -> Result<(), TomlError> {
        let esc_pos = self.pos.saturating_sub(1);
        match self.bump() {
            Some(b'b') => out.push('\u{0008}'),
            Some(b't') => out.push('\t'),
            Some(b'n') => out.push('\n'),
            Some(b'f') => out.push('\u{000C}'),
            Some(b'r') => out.push('\r'),
            Some(b'"') => out.push('"'),
            Some(b'\\') => out.push('\\'),
            Some(b'e') if self.version.is_v1_1() => out.push('\u{001B}'),
            Some(b'x') if self.version.is_v1_1() => out.push(self.scan_unicode_escape(2, esc_pos)?),
            Some(b'u') => out.push(self.scan_unicode_escape(4, esc_pos)?),
            Some(b'U') => out.push(self.scan_unicode_escape(8, esc_pos)?),
            _ => return Err(self.err(TomlErrorKind::InvalidEscape, esc_pos)),
        }
        Ok(())
    }

    fn scan_unicode_escape(&mut self, digits: usize, esc_pos: usize) -> Result<char, TomlError> {
        let mut code = 0u32;
        for _ in 0..digits {
            let Some(b) = self.bump() else {
                return Err(self.err(TomlErrorKind::InvalidUnicodeEscape, esc_pos));
            };
            let nibble = match b {
                b'0'..=b'9' => u32::from(b - b'0'),
                b'a'..=b'f' => u32::from(b - b'a' + 10),
                b'A'..=b'F' => u32::from(b - b'A' + 10),
                _ => return Err(self.err(TomlErrorKind::InvalidUnicodeEscape, esc_pos)),
            };
            code = (code << 4) | nibble;
        }
        char::from_u32(code).ok_or_else(|| self.err(TomlErrorKind::InvalidUnicodeEscape, esc_pos))
    }

    /// Scans a scalar TOML value (string, boolean, integer, float, or datetime).
    pub(crate) fn scan_scalar_value(&mut self) -> Result<(Value, Span), TomlError> {
        let start = self.pos;
        match self.peek() {
            None => Err(self.err(TomlErrorKind::ExpectedValue, start)),
            Some(b'"') => {
                let s = if self.starts_with(b"\"\"\"") {
                    self.scan_multiline_basic_string()?
                } else {
                    self.scan_basic_string()?
                };
                Ok((Value::String(s), Span::new(start, self.pos)))
            }
            Some(b'\'') => {
                let s = if self.starts_with(b"'''") {
                    self.scan_multiline_literal_string()?
                } else {
                    self.scan_literal_string()?
                };
                Ok((Value::String(s), Span::new(start, self.pos)))
            }
            Some(_) => {
                while let Some(b) = self.peek() {
                    if is_value_delim(b) {
                        break;
                    }
                    self.pos += 1;
                }
                if self.pos - start == 10
                    && looks_like_date(&self.bytes[start..self.pos])
                    && self.peek() == Some(b' ')
                    && self.peek_at(1).is_some_and(|b| b.is_ascii_digit())
                {
                    self.pos += 1;
                    while let Some(b) = self.peek() {
                        if is_value_delim(b) {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                let raw = &self.input[start..self.pos];
                if raw.is_empty() {
                    return Err(self.err(TomlErrorKind::ExpectedValue, start));
                }
                let value = parse_unquoted_scalar(raw, self.input, start, self.version)?;
                Ok((value, Span::new(start, self.pos)))
            }
        }
    }
}
