//! Parsing of unquoted TOML scalar tokens (booleans, integers, floats, datetimes).

use alloc::string::String;

use crate::datetime::parse_datetime_with;
use crate::error::{TomlError, TomlErrorKind};
use crate::parser::TomlVersion;
use crate::value::Value;

/// Returns `true` if `b` is a 10-byte `YYYY-MM-DD` digit/hyphen pattern.
pub(crate) fn looks_like_date(b: &[u8]) -> bool {
    b.len() == 10
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b[4] == b'-'
        && b[5].is_ascii_digit()
        && b[6].is_ascii_digit()
        && b[7] == b'-'
        && b[8].is_ascii_digit()
        && b[9].is_ascii_digit()
}

fn strip_underscores(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b != b'_' {
            out.push(b as char);
        }
    }
    out
}

fn is_oct_digit(b: &u8) -> bool {
    matches!(*b, b'0'..=b'7')
}

fn is_bin_digit(b: &u8) -> bool {
    matches!(*b, b'0' | b'1')
}

/// Validates a non-empty digit run with underscores strictly between digits.
/// Returns `Some(has_underscore)` if valid.
fn validate_digits(bytes: &[u8], is_digit: fn(&u8) -> bool) -> Option<bool> {
    if bytes.is_empty() {
        return None;
    }
    let mut prev_underscore = true;
    let mut has_underscore = false;
    for b in bytes {
        if *b == b'_' {
            if prev_underscore {
                return None;
            }
            prev_underscore = true;
            has_underscore = true;
        } else if is_digit(b) {
            prev_underscore = false;
        } else {
            return None;
        }
    }
    if prev_underscore {
        return None;
    }
    Some(has_underscore)
}

/// Parses a non-empty unquoted TOML scalar token starting at byte offset `start` in `input`.
pub(crate) fn parse_unquoted_scalar(
    raw: &str,
    input: &str,
    start: usize,
    version: TomlVersion,
) -> Result<Value, TomlError> {
    match raw {
        "true" => return Ok(Value::Bool(true)),
        "false" => return Ok(Value::Bool(false)),
        "inf" | "+inf" => return Ok(Value::Float(f64::INFINITY)),
        "-inf" => return Ok(Value::Float(f64::NEG_INFINITY)),
        "nan" | "+nan" => return Ok(Value::Float(f64::NAN)),
        "-nan" => return Ok(Value::Float(-f64::NAN)),
        _ => {}
    }
    if let Some(rest) = raw.strip_prefix("0x") {
        return parse_radix_int(rest, 16, u8::is_ascii_hexdigit, input, start);
    }
    if let Some(rest) = raw.strip_prefix("0o") {
        return parse_radix_int(rest, 8, is_oct_digit, input, start);
    }
    if let Some(rest) = raw.strip_prefix("0b") {
        return parse_radix_int(rest, 2, is_bin_digit, input, start);
    }
    let b = raw.as_bytes();
    let is_time_like =
        b.len() >= 3 && b[0].is_ascii_digit() && b[1].is_ascii_digit() && b[2] == b':';
    let is_date_like = b.len() >= 5 && b[..4].iter().all(u8::is_ascii_digit) && b[4] == b'-';
    if is_time_like || is_date_like {
        return parse_datetime_with(raw, version)
            .map(Value::Datetime)
            .map_err(|err| TomlError::at(err.kind, input, start + err.offset));
    }
    if raw.bytes().any(|c| matches!(c, b'.' | b'e' | b'E')) {
        parse_float(raw, input, start)
    } else {
        parse_dec_int(raw, input, start)
    }
}

fn parse_radix_int(
    rest: &str,
    radix: u32,
    is_digit: fn(&u8) -> bool,
    input: &str,
    start: usize,
) -> Result<Value, TomlError> {
    let Some(has_us) = validate_digits(rest.as_bytes(), is_digit) else {
        return Err(TomlError::at(TomlErrorKind::InvalidNumber, input, start));
    };
    let parsed = if has_us {
        let stripped = strip_underscores(rest);
        i64::from_str_radix(&stripped, radix)
    } else {
        i64::from_str_radix(rest, radix)
    };
    let value = parsed.map_err(|_| TomlError::at(TomlErrorKind::NumberOutOfRange, input, start))?;
    Ok(Value::Integer(value))
}

fn parse_dec_int(raw: &str, input: &str, start: usize) -> Result<Value, TomlError> {
    let b = raw.as_bytes();
    let body = if matches!(b[0], b'+' | b'-') {
        &b[1..]
    } else {
        b
    };
    if body.is_empty() || (body[0] == b'0' && body.len() > 1) {
        return Err(TomlError::at(TomlErrorKind::InvalidNumber, input, start));
    }
    let Some(has_us) = validate_digits(body, u8::is_ascii_digit) else {
        let kind = if b[0].is_ascii_alphabetic() {
            TomlErrorKind::InvalidLiteral
        } else {
            TomlErrorKind::InvalidNumber
        };
        return Err(TomlError::at(kind, input, start));
    };
    let parsed = if has_us {
        let stripped = strip_underscores(raw);
        stripped.parse::<i64>()
    } else {
        raw.parse::<i64>()
    };
    let value = parsed.map_err(|_| TomlError::at(TomlErrorKind::NumberOutOfRange, input, start))?;
    Ok(Value::Integer(value))
}

fn scan_digit_run(b: &[u8], i: &mut usize) {
    while *i < b.len() && (b[*i].is_ascii_digit() || b[*i] == b'_') {
        *i += 1;
    }
}

fn parse_float(raw: &str, input: &str, start: usize) -> Result<Value, TomlError> {
    let b = raw.as_bytes();
    let mut i = usize::from(matches!(b[0], b'+' | b'-'));
    let int_start = i;
    scan_digit_run(b, &mut i);
    let int_part = &b[int_start..i];
    if int_part.is_empty() || (int_part[0] == b'0' && int_part.len() > 1) {
        let kind = if b[0].is_ascii_alphabetic() {
            TomlErrorKind::InvalidLiteral
        } else {
            TomlErrorKind::InvalidNumber
        };
        return Err(TomlError::at(kind, input, start));
    }
    let Some(mut has_us) = validate_digits(int_part, u8::is_ascii_digit) else {
        return Err(TomlError::at(
            TomlErrorKind::InvalidNumber,
            input,
            start + int_start,
        ));
    };

    let mut has_frac_or_exp = false;
    if i < b.len() && b[i] == b'.' {
        has_frac_or_exp = true;
        i += 1;
        let frac_start = i;
        scan_digit_run(b, &mut i);
        let Some(u) = validate_digits(&b[frac_start..i], u8::is_ascii_digit) else {
            return Err(TomlError::at(
                TomlErrorKind::InvalidNumber,
                input,
                start + frac_start,
            ));
        };
        has_us |= u;
    }
    if i < b.len() && matches!(b[i], b'e' | b'E') {
        has_frac_or_exp = true;
        i += 1;
        if i < b.len() && matches!(b[i], b'+' | b'-') {
            i += 1;
        }
        let exp_start = i;
        scan_digit_run(b, &mut i);
        let Some(u) = validate_digits(&b[exp_start..i], u8::is_ascii_digit) else {
            return Err(TomlError::at(
                TomlErrorKind::InvalidNumber,
                input,
                start + exp_start,
            ));
        };
        has_us |= u;
    }
    if !has_frac_or_exp || i != b.len() {
        return Err(TomlError::at(
            TomlErrorKind::InvalidNumber,
            input,
            start + i,
        ));
    }
    let parsed = if has_us {
        let stripped = strip_underscores(raw);
        stripped.parse::<f64>()
    } else {
        raw.parse::<f64>()
    };
    let value = parsed.map_err(|_| TomlError::at(TomlErrorKind::InvalidNumber, input, start))?;
    Ok(Value::Float(value))
}
