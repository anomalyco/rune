//! RFC 8259 string, escape, surrogate-pair, and number scanners.

use crate::error::{JsonError, JsonErrorKind};
use crate::tape::Tape;

#[inline]
pub(crate) fn skip_ws(bytes: &[u8], pos: &mut usize) {
    while let Some(&b) = bytes.get(*pos) {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            *pos += 1;
        } else {
            break;
        }
    }
}

pub(crate) fn parse_literal(
    input: &str,
    bytes: &[u8],
    pos: &mut usize,
    expected: &[u8],
) -> Result<(), JsonError> {
    let rest = &bytes[*pos..];
    if rest.starts_with(expected) {
        *pos += expected.len();
        Ok(())
    } else if expected.starts_with(rest) {
        Err(JsonError::at(
            JsonErrorKind::UnexpectedEof,
            input,
            bytes.len(),
        ))
    } else {
        Err(JsonError::at(JsonErrorKind::InvalidLiteral, input, *pos))
    }
}

pub(crate) fn parse_string(
    input: &str,
    bytes: &[u8],
    pos: &mut usize,
    tape: &mut Tape,
) -> Result<(), JsonError> {
    debug_assert_eq!(bytes[*pos], b'"');
    *pos += 1;
    let start = *pos;
    while let Some(&b) = bytes.get(*pos) {
        if b == b'"' {
            let len = *pos - start;
            *pos += 1;
            tape.push_str_borrowed(start, len);
            return Ok(());
        }
        if b == b'\\' {
            return parse_string_escaped(input, bytes, pos, start, tape);
        }
        if b < 0x20 {
            return Err(JsonError::at(
                JsonErrorKind::UnescapedControlChar,
                input,
                *pos,
            ));
        }
        *pos += 1;
    }
    Err(JsonError::at(
        JsonErrorKind::UnterminatedString,
        input,
        bytes.len(),
    ))
}

fn parse_string_escaped(
    input: &str,
    bytes: &[u8],
    pos: &mut usize,
    first_chunk_start: usize,
    tape: &mut Tape,
) -> Result<(), JsonError> {
    let arena_start = tape.arena.len();
    tape.arena.push_str(&input[first_chunk_start..*pos]);

    loop {
        *pos += 1; // skip '\'
        let Some(&esc) = bytes.get(*pos) else {
            return Err(JsonError::at(
                JsonErrorKind::UnterminatedString,
                input,
                bytes.len(),
            ));
        };
        *pos += 1;
        match esc {
            b'"' => tape.arena.push('"'),
            b'\\' => tape.arena.push('\\'),
            b'/' => tape.arena.push('/'),
            b'b' => tape.arena.push('\x08'),
            b'f' => tape.arena.push('\x0c'),
            b'n' => tape.arena.push('\n'),
            b'r' => tape.arena.push('\r'),
            b't' => tape.arena.push('\t'),
            b'u' => {
                let ch = parse_unicode_escape(input, bytes, pos)?;
                tape.arena.push(ch);
            }
            _ => return Err(JsonError::at(JsonErrorKind::InvalidEscape, input, *pos - 2)),
        }

        let chunk_start = *pos;
        while let Some(&b) = bytes.get(*pos) {
            if b == b'"' {
                tape.arena.push_str(&input[chunk_start..*pos]);
                let len = tape.arena.len() - arena_start;
                *pos += 1;
                tape.push_str_escaped(arena_start, len);
                return Ok(());
            }
            if b == b'\\' {
                tape.arena.push_str(&input[chunk_start..*pos]);
                break;
            }
            if b < 0x20 {
                return Err(JsonError::at(
                    JsonErrorKind::UnescapedControlChar,
                    input,
                    *pos,
                ));
            }
            *pos += 1;
        }
        if *pos >= bytes.len() {
            return Err(JsonError::at(
                JsonErrorKind::UnterminatedString,
                input,
                bytes.len(),
            ));
        }
    }
}

fn parse_unicode_escape(input: &str, bytes: &[u8], pos: &mut usize) -> Result<char, JsonError> {
    let esc_start = *pos - 2;
    let code = read_hex4(input, bytes, pos, esc_start)?;
    if (0xD800..=0xDBFF).contains(&code) {
        if bytes.get(*pos) != Some(&b'\\') || bytes.get(*pos + 1) != Some(&b'u') {
            return Err(JsonError::at(
                JsonErrorKind::LoneSurrogate,
                input,
                esc_start,
            ));
        }
        *pos += 2;
        let low = read_hex4(input, bytes, pos, *pos - 2)?;
        if !(0xDC00..=0xDFFF).contains(&low) {
            return Err(JsonError::at(
                JsonErrorKind::LoneSurrogate,
                input,
                esc_start,
            ));
        }
        let combined = 0x10000 + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
        return Ok(char::from_u32(combined).expect("valid surrogate pair scalar value"));
    }
    if (0xDC00..=0xDFFF).contains(&code) {
        return Err(JsonError::at(
            JsonErrorKind::LoneSurrogate,
            input,
            esc_start,
        ));
    }
    Ok(char::from_u32(u32::from(code)).expect("non-surrogate BMP scalar value"))
}

fn read_hex4(
    input: &str,
    bytes: &[u8],
    pos: &mut usize,
    esc_start: usize,
) -> Result<u16, JsonError> {
    let mut value = 0u16;
    for _ in 0..4 {
        let Some(&b) = bytes.get(*pos) else {
            return Err(JsonError::at(
                JsonErrorKind::UnterminatedString,
                input,
                bytes.len(),
            ));
        };
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => {
                return Err(JsonError::at(
                    JsonErrorKind::InvalidUnicodeEscape,
                    input,
                    esc_start,
                ));
            }
        };
        value = (value << 4) | u16::from(digit);
        *pos += 1;
    }
    Ok(value)
}

pub(crate) fn parse_number(
    input: &str,
    bytes: &[u8],
    pos: &mut usize,
    tape: &mut Tape,
) -> Result<(), JsonError> {
    let start = *pos;
    let negative = if bytes.get(*pos) == Some(&b'-') {
        *pos += 1;
        true
    } else {
        false
    };

    match bytes.get(*pos).copied() {
        Some(b'0') => {
            *pos += 1;
            if matches!(bytes.get(*pos).copied(), Some(b'0'..=b'9')) {
                return Err(JsonError::at(JsonErrorKind::InvalidNumber, input, *pos));
            }
        }
        Some(b'1'..=b'9') => {
            *pos += 1;
            while matches!(bytes.get(*pos).copied(), Some(b'0'..=b'9')) {
                *pos += 1;
            }
        }
        _ => return Err(JsonError::at(JsonErrorKind::InvalidNumber, input, start)),
    }

    let mut is_float = false;
    if bytes.get(*pos) == Some(&b'.') {
        is_float = true;
        *pos += 1;
        if !matches!(bytes.get(*pos).copied(), Some(b'0'..=b'9')) {
            return Err(JsonError::at(JsonErrorKind::InvalidNumber, input, start));
        }
        while matches!(bytes.get(*pos).copied(), Some(b'0'..=b'9')) {
            *pos += 1;
        }
    }

    if matches!(bytes.get(*pos).copied(), Some(b'e' | b'E')) {
        is_float = true;
        *pos += 1;
        if matches!(bytes.get(*pos).copied(), Some(b'+' | b'-')) {
            *pos += 1;
        }
        if !matches!(bytes.get(*pos).copied(), Some(b'0'..=b'9')) {
            return Err(JsonError::at(JsonErrorKind::InvalidNumber, input, start));
        }
        while matches!(bytes.get(*pos).copied(), Some(b'0'..=b'9')) {
            *pos += 1;
        }
    }

    let slice = &input[start..*pos];
    if !is_float {
        if negative {
            if slice == "-0" {
                tape.push_f64(-0.0);
                return Ok(());
            }
            if let Ok(value) = slice.parse::<i64>() {
                tape.push_i64(value);
                return Ok(());
            }
        } else if let Ok(value) = slice.parse::<u64>() {
            if let Ok(signed) = i64::try_from(value) {
                tape.push_i64(signed);
            } else {
                tape.push_u64(value);
            }
            return Ok(());
        }
    }

    let value = slice
        .parse::<f64>()
        .map_err(|_| JsonError::at(JsonErrorKind::InvalidNumber, input, start))?;
    if !value.is_finite() {
        return Err(JsonError::at(JsonErrorKind::NumberOutOfRange, input, start));
    }
    tape.push_f64(value);
    Ok(())
}
