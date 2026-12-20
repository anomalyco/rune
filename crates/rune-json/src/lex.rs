//! RFC 8259 string, escape, surrogate-pair, and number scanners.

use crate::error::{JsonError, JsonErrorKind};
use crate::tape::Tape;

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Sets bit 7 of each byte lane iff that lane differs from `b` (no cross-lane carry).
#[inline]
const fn neq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    ((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane equals `b` (no cross-lane carry).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    !neq_byte(w, b) & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane is `< 0x20` (no cross-lane carry).
#[inline]
const fn lt_0x20(w: u64) -> u64 {
    !w & !(w & SWAR_LO7).wrapping_add(SWAR_LO * 0x60) & SWAR_HI
}

#[inline]
const fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// Returns the offset of the first byte in `bytes` that terminates or requires
/// escaping in an RFC 8259 string (`< 0x20`, `'"'`, or `'\\'`), or `bytes.len()`
/// when the entire slice is clean.
#[inline]
pub(crate) fn find_string_special(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mask = lt_0x20(w) | eq_byte(w, b'"') | eq_byte(w, b'\\');
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b < 0x20 || b == b'"' || b == b'\\' {
            return base + idx;
        }
    }
    bytes.len()
}

/// Returns the offset of the first non-RFC-8259-whitespace byte in `bytes`, or
/// `bytes.len()` when every byte is whitespace.
#[inline]
fn find_non_ws(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let mask =
            neq_byte(w, b' ') & neq_byte(w, b'\n') & neq_byte(w, b'\r') & neq_byte(w, b'\t');
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if !is_ws(b) {
            return base + idx;
        }
    }
    bytes.len()
}

#[inline]
pub(crate) fn skip_ws(bytes: &[u8], pos: &mut usize) {
    let Some(rest) = bytes.get(*pos..) else {
        return;
    };
    if rest.first().is_none_or(|&b| !is_ws(b)) {
        return;
    }
    *pos += find_non_ws(rest);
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
    *pos += find_string_special(&bytes[start..]);
    match bytes.get(*pos).copied() {
        Some(b'"') => {
            let len = *pos - start;
            *pos += 1;
            tape.push_str_borrowed(start, len);
            Ok(())
        }
        Some(b'\\') => parse_string_escaped(input, bytes, pos, start, tape),
        Some(_) => Err(JsonError::at(
            JsonErrorKind::UnescapedControlChar,
            input,
            *pos,
        )),
        None => Err(JsonError::at(
            JsonErrorKind::UnterminatedString,
            input,
            bytes.len(),
        )),
    }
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
        *pos += find_string_special(&bytes[chunk_start..]);
        match bytes.get(*pos).copied() {
            Some(b'"') => {
                tape.arena.push_str(&input[chunk_start..*pos]);
                let len = tape.arena.len() - arena_start;
                *pos += 1;
                tape.push_str_escaped(arena_start, len);
                return Ok(());
            }
            Some(b'\\') => {
                tape.arena.push_str(&input[chunk_start..*pos]);
            }
            Some(_) => {
                return Err(JsonError::at(
                    JsonErrorKind::UnescapedControlChar,
                    input,
                    *pos,
                ));
            }
            None => {
                return Err(JsonError::at(
                    JsonErrorKind::UnterminatedString,
                    input,
                    bytes.len(),
                ));
            }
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

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::vec;

    use crate::{JsonErrorKind, parse};

    use super::{find_non_ws, find_string_special, skip_ws};

    #[test]
    fn swar_find_string_special_lengths_and_bytes() {
        for len in 0..=64 {
            let clean = vec![b'a'; len];
            assert_eq!(find_string_special(&clean), len);
            for pos in 0..len {
                for special in [0x00, 0x01, 0x08, 0x09, 0x0a, 0x0c, 0x0d, 0x1f, b'"', b'\\'] {
                    let mut buf = vec![b'x'; len];
                    buf[pos] = special;
                    assert_eq!(find_string_special(&buf), pos);
                }
            }
        }
        for lane in 0..8 {
            for b in 0u8..=255 {
                let mut buf = [b' '; 8];
                buf[lane] = b;
                let expected = if b < 0x20 || b == b'"' || b == b'\\' {
                    lane
                } else {
                    8
                };
                assert_eq!(find_string_special(&buf), expected);
            }
        }
        assert_eq!(find_string_special(b"\x1f\"\\     "), 0);
        assert_eq!(
            find_string_special(b"\x80\x9f\xa2\xdc\x80\x9f\xa2\xdc"),
            8
        );
    }

    #[test]
    fn swar_skip_ws_boundaries_and_non_ws() {
        assert_eq!(find_non_ws(b" !      "), 1);
        assert_eq!(find_non_ws(b"!       "), 0);
        let ws = [b' ', b'\t', b'\r', b'\n'];
        for len in 0..=64 {
            let mut buf = vec![b' '; len];
            for (i, slot) in buf.iter_mut().enumerate() {
                *slot = ws[i % ws.len()];
            }
            let mut pos = 0;
            skip_ws(&buf, &mut pos);
            assert_eq!(pos, len);

            buf.push(b'!');
            buf.extend_from_slice(b"        ");
            pos = 0;
            skip_ws(&buf, &mut pos);
            assert_eq!(pos, len);
        }
        let mut past_end = 10;
        skip_ws(b"   ", &mut past_end);
        assert_eq!(past_end, 10);

        for lane in 0..8 {
            for b in 0u8..=255 {
                let mut buf = [b' '; 8];
                buf[lane] = b;
                let expected = if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    8
                } else {
                    lane
                };
                assert_eq!(find_non_ws(&buf), expected);
            }
        }
    }

    #[test]
    fn swar_parse_strings_escaped_utf8_and_controls() {
        let utf8 = "\"prefix_01234567_caf\u{00e9}_\u{1f680}_\u{2028}_\u{2029}_\x7f_tail\"";
        let doc = parse(utf8).unwrap();
        assert!(doc.root().is_borrowed_str());
        assert_eq!(doc.root().as_str(), Some(&utf8[1..utf8.len() - 1]));

        let escaped = "\"0123456789\\n\\\"\\\\abcdefghij\\tklmnopqr\"";
        let doc = parse(escaped).unwrap();
        assert!(!doc.root().is_borrowed_str());
        assert_eq!(
            doc.root().as_str(),
            Some("0123456789\n\"\\abcdefghij\tklmnopqr")
        );

        for ctrl in 0x00u8..=0x1f {
            let input = format!("\"01234567{}tail\"", char::from(ctrl));
            let err = parse(&input).err().unwrap();
            assert_eq!(err.kind, JsonErrorKind::UnescapedControlChar);
            assert_eq!(err.offset, 9);

            let input_esc = format!("\"a\\n01234567{}tail\"", char::from(ctrl));
            let err_esc = parse(&input_esc).err().unwrap();
            assert_eq!(err_esc.kind, JsonErrorKind::UnescapedControlChar);
            assert_eq!(err_esc.offset, 12);
        }
    }
}
