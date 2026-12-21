//! Context-driven TOML v1.0 lexer for whitespace, comments, keys, and strings.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::{Span, TomlError, TomlErrorKind};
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

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

#[inline]
const fn splat(b: u8) -> u64 {
    (b as u64) * SWAR_LO
}

/// Sets bit 7 of each byte lane iff that lane differs from `b` (no cross-lane carry).
#[inline]
const fn neq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ splat(b);
    ((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane equals `b` (no cross-lane carry).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    !neq_byte(w, b) & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane falls outside printable ASCII `0x20..=0x7e`
/// (no cross-lane carry).
#[inline]
const fn not_printable_ascii(w: u64) -> u64 {
    let lo7 = w & SWAR_LO7;
    let lt_20 = !lo7.wrapping_add(splat(0x60));
    let ge_7f = lo7.wrapping_add(SWAR_LO);
    (w | lt_20 | ge_7f) & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane lies within `lo..=hi` (`lo <= hi <= 0x7f`),
/// with no cross-lane carry.
#[inline]
const fn in_ascii_range(w: u64, lo: u8, hi: u8) -> u64 {
    let lo7 = w & SWAR_LO7;
    let ge_lo = lo7.wrapping_add(splat(0x80 - lo));
    let le_hi = !lo7.wrapping_add(splat(0x7f - hi));
    !w & ge_lo & le_hi & SWAR_HI
}

#[inline(always)]
fn find_stop(
    bytes: &[u8],
    word_mask: impl Fn(u64) -> u64,
    byte_stop: impl Fn(u8) -> bool,
) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = word_mask(u64::from_le_bytes(*chunk));
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if byte_stop(b) {
            return base + idx;
        }
    }
    bytes.len()
}

#[inline]
fn find_comment_stop(bytes: &[u8]) -> usize {
    find_stop(bytes, not_printable_ascii, |b| !(0x20..=0x7e).contains(&b))
}

#[inline]
fn find_basic_string_stop(bytes: &[u8]) -> usize {
    find_stop(
        bytes,
        |w| not_printable_ascii(w) | eq_byte(w, b'"') | eq_byte(w, b'\\'),
        |b| !(0x20..=0x7e).contains(&b) || b == b'"' || b == b'\\',
    )
}

#[inline]
fn find_literal_string_stop(bytes: &[u8]) -> usize {
    find_stop(
        bytes,
        |w| not_printable_ascii(w) | eq_byte(w, b'\''),
        |b| !(0x20..=0x7e).contains(&b) || b == b'\'',
    )
}

#[inline]
fn find_non_bare_key(bytes: &[u8]) -> usize {
    find_stop(
        bytes,
        |w| {
            let folded = w | splat(0x20);
            let is_bare = in_ascii_range(folded, b'a', b'z')
                | in_ascii_range(w, b'0', b'9')
                | eq_byte(w, b'_')
                | eq_byte(w, b'-');
            !is_bare & SWAR_HI
        },
        |b| !is_bare_key_byte(b),
    )
}

/// Byte-oriented TOML v1.0 lexer operating over a valid UTF-8 source slice.
pub(crate) struct Lexer<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    /// Creates a lexer positioned at the start of `input`.
    #[inline]
    pub(crate) const fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
        }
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
        loop {
            self.pos += find_comment_stop(&self.bytes[self.pos..]);
            let Some(b) = self.peek() else {
                return Ok(());
            };
            match b {
                b'\n' => return Ok(()),
                b'\r' => {
                    if self.peek_at(1) == Some(b'\n') {
                        return Ok(());
                    }
                    return Err(self.err(TomlErrorKind::BareCarriageReturn, self.pos));
                }
                _ if is_disallowed_ctrl(b) => {
                    return Err(self.err(TomlErrorKind::InvalidControlChar, self.pos));
                }
                _ => self.pos += 1,
            }
        }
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
    fn scan_simple_key(&mut self) -> Result<Cow<'a, str>, TomlError> {
        let start = self.pos;
        match self.peek() {
            Some(b'"') => {
                if self.starts_with(b"\"\"\"") {
                    return Err(self.err(TomlErrorKind::MultilineKey, start));
                }
                self.scan_basic_string()
            }
            Some(b'\'') => {
                if self.starts_with(b"'''") {
                    return Err(self.err(TomlErrorKind::MultilineKey, start));
                }
                Ok(Cow::Borrowed(self.scan_literal_string()?))
            }
            Some(b) if is_bare_key_byte(b) => {
                self.pos += 1;
                self.pos += find_non_bare_key(&self.bytes[self.pos..]);
                Ok(Cow::Borrowed(&self.input[start..self.pos]))
            }
            _ => Err(self.err(TomlErrorKind::ExpectedKey, start)),
        }
    }

    /// Scans a simple or dotted key (`simple (ws '.' ws simple)*`) into `out`,
    /// clearing prior entries so the caller can reuse the backing buffer.
    pub(crate) fn scan_key_into(&mut self, out: &mut Vec<Cow<'a, str>>) -> Result<(), TomlError> {
        out.clear();
        out.push(self.scan_simple_key()?);
        loop {
            let saved = self.pos;
            self.skip_ws();
            if self.peek() == Some(b'.') {
                self.pos += 1;
                self.skip_ws();
                out.push(self.scan_simple_key()?);
            } else {
                self.pos = saved;
                break;
            }
        }
        Ok(())
    }

    fn scan_basic_string(&mut self) -> Result<Cow<'a, str>, TomlError> {
        let start = self.pos;
        self.pos += 1;
        let mut out = String::new();
        let mut escaped = false;
        let mut chunk_start = self.pos;
        loop {
            self.pos += find_basic_string_stop(&self.bytes[self.pos..]);
            let Some(b) = self.peek() else {
                return Err(self.err(TomlErrorKind::UnterminatedString, start));
            };
            match b {
                b'"' => {
                    let tail = &self.input[chunk_start..self.pos];
                    self.pos += 1;
                    if !escaped {
                        return Ok(Cow::Borrowed(tail));
                    }
                    out.push_str(tail);
                    return Ok(Cow::Owned(out));
                }
                b'\\' => {
                    escaped = true;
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

    fn scan_literal_string(&mut self) -> Result<&'a str, TomlError> {
        let start = self.pos;
        self.pos += 1;
        let body_start = self.pos;
        loop {
            self.pos += find_literal_string_stop(&self.bytes[self.pos..]);
            let Some(b) = self.peek() else {
                return Err(self.err(TomlErrorKind::UnterminatedString, start));
            };
            match b {
                b'\'' => {
                    let text = &self.input[body_start..self.pos];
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
                    self.scan_basic_string()?.into_owned()
                };
                Ok((Value::String(s), Span::new(start, self.pos)))
            }
            Some(b'\'') => {
                let s = if self.starts_with(b"'''") {
                    self.scan_multiline_literal_string()?
                } else {
                    String::from(self.scan_literal_string()?)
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
                let value = parse_unquoted_scalar(raw, self.input, start)?;
                Ok((value, Span::new(start, self.pos)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::borrow::Cow;
    use alloc::format;
    use alloc::vec;
    use alloc::vec::Vec;

    use crate::error::TomlErrorKind;

    use super::{
        Lexer, find_basic_string_stop, find_comment_stop, find_literal_string_stop,
        find_non_bare_key, is_bare_key_byte,
    };

    #[test]
    fn swar_scanners_match_scalar_across_lengths_and_lanes() {
        let stops = [
            0x00, 0x08, 0x09, 0x0a, 0x0d, 0x1f, b'"', b'\'', b'\\', 0x7f, 0x80, 0xff,
        ];
        for len in 0..=32 {
            let clean = vec![b'a'; len];
            assert_eq!(find_comment_stop(&clean), len);
            assert_eq!(find_basic_string_stop(&clean), len);
            assert_eq!(find_literal_string_stop(&clean), len);
            assert_eq!(find_non_bare_key(&clean), len);
            for pos in 0..len {
                for &stop in &stops {
                    let mut buf = vec![b'a'; len];
                    buf[pos] = stop;
                    let c_exp = if (0x20..=0x7e).contains(&stop) {
                        len
                    } else {
                        pos
                    };
                    let b_exp = if stop == b'"' || stop == b'\\' {
                        pos
                    } else {
                        c_exp
                    };
                    let l_exp = if stop == b'\'' { pos } else { c_exp };
                    assert_eq!(find_comment_stop(&buf), c_exp);
                    assert_eq!(find_basic_string_stop(&buf), b_exp);
                    assert_eq!(find_literal_string_stop(&buf), l_exp);
                    assert_eq!(find_non_bare_key(&buf), pos);
                }
            }
        }
        assert_eq!(find_comment_stop(b" !      "), 8);
        assert_eq!(find_basic_string_stop(b" !\x1f     "), 2);
        assert_eq!(find_literal_string_stop(b" !'     "), 2);
        assert_eq!(find_non_bare_key(b" !      "), 0);
        assert_eq!(find_non_bare_key(b"Az09_- !"), 6);

        for bg in [b'a', b'0', b'_', b'-'] {
            for lane in 0..8 {
                for b in 0u8..=255 {
                    let mut buf = [bg; 8];
                    buf[lane] = b;
                    let c_exp = if (0x20..=0x7e).contains(&b) { 8 } else { lane };
                    let b_exp = if b == b'"' || b == b'\\' { lane } else { c_exp };
                    let l_exp = if b == b'\'' { lane } else { c_exp };
                    let k_exp = if is_bare_key_byte(b) { 8 } else { lane };
                    assert_eq!(find_comment_stop(&buf), c_exp);
                    assert_eq!(find_basic_string_stop(&buf), b_exp);
                    assert_eq!(find_literal_string_stop(&buf), l_exp);
                    assert_eq!(find_non_bare_key(&buf), k_exp);
                }
            }
        }
    }

    #[test]
    fn swar_comments_strings_and_error_offsets() {
        for len in 0..=32 {
            let body = "x".repeat(len);
            let comment = format!("#{body}\tcafé\r\n");
            let mut lex = Lexer::new(&comment);
            assert_eq!(lex.skip_comment(), Ok(()));
            assert_eq!(lex.pos(), comment.len() - 2);

            let basic = format!("\"{body}\tcafé\"");
            let mut lex = Lexer::new(&basic);
            let res = lex.scan_basic_string();
            assert!(res.is_ok(), "len={len}: {res:?}");
            let expected_basic = format!("{body}\tcafé");
            if let Ok(text) = res {
                assert!(matches!(text, Cow::Borrowed(_)));
                assert_eq!(text.as_ref(), expected_basic.as_str());
            }

            let lit = format!("'{body}\tcafé\"\\'");
            let expected = format!("{body}\tcafé\"\\");
            let mut lex = Lexer::new(&lit);
            assert_eq!(lex.scan_literal_string(), Ok(expected.as_str()));
        }

        let mut lex = Lexer::new("\"0123456789\\\"\\\\\\n\"");
        let escaped = lex.scan_basic_string();
        assert!(escaped.is_ok(), "escaped failed: {escaped:?}");
        if let Ok(text) = escaped {
            assert!(matches!(text, Cow::Owned(_)));
            assert_eq!(text.as_ref(), "0123456789\"\\\n");
        }

        let mut lex = Lexer::new("# ok123456789\x7fend\n");
        let err = lex.skip_comment().err();
        assert!(err.is_some_and(|e| e.kind == TomlErrorKind::InvalidControlChar && e.offset == 13));

        let mut lex = Lexer::new("# ok123456789\rx");
        let err = lex.skip_comment().err();
        assert!(err.is_some_and(|e| e.kind == TomlErrorKind::BareCarriageReturn && e.offset == 13));

        let mut lex = Lexer::new("\"0123456789\\\"\\\\\\n\x00\"");
        let err = lex.scan_basic_string().err();
        assert!(err.is_some_and(|e| e.kind == TomlErrorKind::InvalidControlChar && e.offset == 17));
    }

    #[test]
    fn scan_key_into_borrows_and_reuses_buffer() {
        let mut keys = Vec::new();
        let mut lex = Lexer::new("bare_0123456789 . 'lit_key' . \"basic_key\" . \"esc\\nkey\"");
        assert_eq!(lex.scan_key_into(&mut keys), Ok(()));
        assert_eq!(keys.len(), 4);
        assert!(matches!(keys[0], Cow::Borrowed(_)));
        assert_eq!(keys[0].as_ref(), "bare_0123456789");
        assert!(matches!(keys[1], Cow::Borrowed(_)));
        assert_eq!(keys[1].as_ref(), "lit_key");
        assert!(matches!(keys[2], Cow::Borrowed(_)));
        assert_eq!(keys[2].as_ref(), "basic_key");
        assert!(matches!(keys[3], Cow::Owned(_)));
        assert_eq!(keys[3].as_ref(), "esc\nkey");

        let ptr = keys.as_ptr();
        let cap = keys.capacity();
        let mut lex2 = Lexer::new("short.next");
        assert_eq!(lex2.scan_key_into(&mut keys), Ok(()));
        assert_eq!(keys.len(), 2);
        assert_eq!(keys.as_ptr(), ptr);
        assert_eq!(keys.capacity(), cap);
        assert_eq!(keys[0].as_ref(), "short");
        assert_eq!(keys[1].as_ref(), "next");
    }
}
