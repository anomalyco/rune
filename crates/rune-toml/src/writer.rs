//! Iterative TOML v1.0 formatter for documents and inline values.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::{self, Write};

use crate::error::{TomlError, TomlErrorKind};
use crate::lex::is_bare_key_byte;
use crate::value::Value;

const SWAR_LO: u64 = 0x0101_0101_0101_0101;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
static HEX_UPPER: [u8; 16] = *b"0123456789ABCDEF";
static DEC_DIGITS_LUT: [u8; 200] = *b"\
    0001020304050607080910111213141516171819\
    2021222324252627282930313233343536373839\
    4041424344454647484950515253545556575859\
    6061626364656667686970717273747576777879\
    8081828384858687888990919293949596979899";

// Carry-free SWAR predicates setting bit 7 of each matching byte lane (`lo <= hi <= 0x7f`).
#[inline]
const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}
#[inline]
const fn in_ascii_range(w: u64, lo: u8, hi: u8) -> u64 {
    let lo7 = w & SWAR_LO7;
    !w & lo7.wrapping_add(((0x80 - lo) as u64) * SWAR_LO)
        & !lo7.wrapping_add(((0x7f - hi) as u64) * SWAR_LO)
        & SWAR_HI
}
#[inline]
const fn non_bare_key_mask(w: u64) -> u64 {
    let ok = in_ascii_range(w | (0x20 * SWAR_LO), b'a', b'z')
        | in_ascii_range(w, b'0', b'9')
        | eq_byte(w, b'_')
        | eq_byte(w, b'-');
    !ok & SWAR_HI
}
#[inline]
const fn escape_mask(w: u64) -> u64 {
    let lo = w & SWAR_LO7;
    let ctrl = !w & !lo.wrapping_add(0x60 * SWAR_LO) & SWAR_HI;
    let del = !w & lo.wrapping_add(SWAR_LO) & SWAR_HI;
    ctrl | del | eq_byte(w, b'"') | eq_byte(w, b'\\')
}
#[inline]
fn find_escape_byte(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mask = escape_mask(u64::from_le_bytes(*chunk));
        if mask != 0 {
            return idx * 8 + (mask.trailing_zeros() >> 3) as usize;
        }
    }
    tail.iter()
        .position(|&b| b < 0x20 || b == b'"' || b == b'\\' || b == 0x7F)
        .map_or(bytes.len(), |idx| chunks.len() * 8 + idx)
}

/// Returns `true` if `key` can be emitted as an unquoted TOML v1.0 bare key.
#[inline]
pub(crate) fn is_bare_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let (chunks, tail) = bytes.as_chunks::<8>();
    chunks.iter().all(|c| non_bare_key_mask(u64::from_le_bytes(*c)) == 0)
        && tail.iter().copied().all(is_bare_key_byte)
}

/// Formats a root [`Value::Table`] as a clean TOML v1.0 document using `\n` line endings.
///
/// Delegates to [`try_to_string`], validating the tree for duplicate table keys and
/// invalid [`crate::Datetime`] values and preserving exact key insertion order (emitting
/// sub-tables or table arrays inline whenever a non-section entry follows them).
pub fn to_string(value: &Value) -> Result<String, TomlError> {
    try_to_string(value)
}

/// Validates and formats a root [`Value::Table`] as a TOML v1.0 document using `\n` endings.
///
/// Rejects non-table roots ([`TomlErrorKind::InvalidRootValue`]), duplicate keys in any
/// [`Value::Table`] ([`TomlErrorKind::DuplicateKey`]), and empty or out-of-range
/// [`crate::Datetime`] values ([`TomlErrorKind::InvalidDatetime`]).
pub fn try_to_string(value: &Value) -> Result<String, TomlError> {
    let Some(entries) = value.as_table() else {
        return Err(TomlError::synthetic(TomlErrorKind::InvalidRootValue));
    };
    validate_value(value)?;
    let mut out = String::new();
    let mut wrote_any = false;
    write_table_tree(&mut out, &[], entries, false, "\n", &mut wrote_any)
        .expect("writing to String is infallible");
    Ok(out)
}

/// Validates via an explicit stack that `root` contains no duplicate table keys and no
/// empty or out-of-range [`crate::Datetime`] values.
pub(crate) fn validate_value(root: &Value) -> Result<(), TomlError> {
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::Datetime(dt) if !dt.is_valid() => {
                return Err(TomlError::synthetic(TomlErrorKind::InvalidDatetime));
            }
            Value::Array(items) => stack.extend(items.iter()),
            Value::Table(entries) => {
                if entries.len() <= 32 {
                    for (i, (key, _)) in entries.iter().enumerate() {
                        if entries[..i].iter().any(|(prev, _)| prev == key) {
                            return Err(TomlError::synthetic(TomlErrorKind::DuplicateKey));
                        }
                    }
                } else {
                    let mut keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
                    keys.sort_unstable();
                    if keys.windows(2).any(|pair| pair[0] == pair[1]) {
                        return Err(TomlError::synthetic(TomlErrorKind::DuplicateKey));
                    }
                }
                for (_, child) in entries {
                    stack.push(child);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Formats any [`Value`] in inline TOML syntax (tables are emitted as `{ k = v }`).
///
/// Prefer [`try_to_string`] when validating manually constructed documents.
#[must_use]
pub fn format_value(value: &Value) -> String {
    let mut out = String::new();
    write_inline_value(&mut out, value).expect("writing to String is infallible");
    out
}

/// Formats a table section rooted at `prefix` (emitting `[prefix]` and any nested tables).
pub(crate) fn format_table_section(
    prefix: &[&str],
    entries: &[(String, Value)],
    eol: &str,
) -> String {
    let mut out = String::new();
    let mut wrote_any = false;
    write_table_tree(&mut out, prefix, entries, true, eol, &mut wrote_any)
        .expect("writing to String is infallible");
    out
}

/// Formats a single key-value line `k1.k2 = <value><eol>`.
pub(crate) fn format_kv_line(keys: &[&str], value: &Value, eol: &str) -> String {
    let mut out = String::new();
    write_dotted_key(&mut out, keys).expect("writing to String is infallible");
    out.push_str(" = ");
    write_inline_value(&mut out, value).expect("writing to String is infallible");
    out.push_str(eol);
    out
}

/// Writes a single bare or escaped-basic TOML key.
pub(crate) fn write_key(out: &mut String, key: &str) -> fmt::Result {
    if is_bare_key(key) {
        out.push_str(key);
    } else {
        write_string(out, key);
    }
    Ok(())
}

/// Writes a sequence of key segments joined by `.`.
pub(crate) fn write_dotted_key(out: &mut String, keys: &[&str]) -> fmt::Result {
    for (i, key) in keys.iter().enumerate() {
        if i > 0 {
            out.push('.');
        }
        write_key(out, key)?;
    }
    Ok(())
}

fn write_string(out: &mut String, s: &str) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut last = 0usize;
    while last < bytes.len() {
        let clean = find_escape_byte(&bytes[last..]);
        let end = last + clean;
        if clean > 0 {
            out.push_str(&s[last..end]);
        }
        let Some(&b) = bytes.get(end) else {
            break;
        };
        match b {
            0x08 => out.push_str("\\b"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            0x0C => out.push_str("\\f"),
            b'\r' => out.push_str("\\r"),
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            ctrl => {
                let hi = HEX_UPPER[(ctrl >> 4) as usize];
                let lo = HEX_UPPER[(ctrl & 0x0F) as usize];
                if let Ok(seq) = core::str::from_utf8(&[b'\\', b'u', b'0', b'0', hi, lo]) {
                    out.push_str(seq);
                }
            }
        }
        last = end + 1;
    }
    out.push('"');
}

#[inline]
fn write_i64(out: &mut String, n: i64) {
    let mut value = n.unsigned_abs();
    let mut buf = [0u8; 20];
    let mut pos = buf.len();
    while value >= 100 {
        let rem = (value % 100) as usize * 2;
        value /= 100;
        pos -= 2;
        buf[pos..pos + 2].copy_from_slice(&DEC_DIGITS_LUT[rem..rem + 2]);
    }
    if value >= 10 {
        let rem = value as usize * 2;
        pos -= 2;
        buf[pos..pos + 2].copy_from_slice(&DEC_DIGITS_LUT[rem..rem + 2]);
    } else {
        pos -= 1;
        buf[pos] = b'0' + value as u8;
    }
    if n < 0 {
        pos -= 1;
        buf[pos] = b'-';
    }
    if let Ok(digits) = core::str::from_utf8(&buf[pos..]) {
        out.push_str(digits);
    }
}

fn write_float(out: &mut String, v: f64) -> fmt::Result {
    if v.is_nan() {
        out.push_str(if v.is_sign_negative() { "-nan" } else { "nan" });
        return Ok(());
    }
    if v == f64::INFINITY {
        out.push_str("inf");
        return Ok(());
    }
    if v == f64::NEG_INFINITY {
        out.push_str("-inf");
        return Ok(());
    }
    if v == 0.0 {
        out.push_str(if v.is_sign_negative() { "-0.0" } else { "0.0" });
        return Ok(());
    }
    let start = out.len();
    write!(out, "{v}")?;
    if !out[start..].bytes().any(|b| matches!(b, b'.' | b'e' | b'E')) {
        out.push_str(".0");
    }
    Ok(())
}

fn write_inline_value(out: &mut String, root: &Value) -> fmt::Result {
    enum Frame<'a> {
        Array {
            iter: core::slice::Iter<'a, Value>,
            first: bool,
        },
        Table {
            iter: core::slice::Iter<'a, (String, Value)>,
            first: bool,
        },
    }

    let mut stack: Vec<Frame<'_>> = Vec::new();
    let mut current = Some(root);
    loop {
        if let Some(value) = current.take() {
            match value {
                Value::String(s) => write_string(out, s),
                Value::Integer(v) => write_i64(out, *v),
                Value::Float(v) => write_float(out, *v)?,
                Value::Bool(v) => out.push_str(if *v { "true" } else { "false" }),
                Value::Datetime(dt) => write!(out, "{dt}")?,
                Value::Array(items) if items.is_empty() => out.push_str("[]"),
                Value::Array(items) => {
                    out.push('[');
                    stack.push(Frame::Array {
                        iter: items.iter(),
                        first: true,
                    });
                }
                Value::Table(entries) if entries.is_empty() => out.push_str("{}"),
                Value::Table(entries) => {
                    out.push_str("{ ");
                    stack.push(Frame::Table {
                        iter: entries.iter(),
                        first: true,
                    });
                }
            }
            continue;
        }
        match stack.last_mut() {
            None => return Ok(()),
            Some(Frame::Array { iter, first }) => {
                if let Some(next) = iter.next() {
                    if *first {
                        *first = false;
                    } else {
                        out.push_str(", ");
                    }
                    current = Some(next);
                } else {
                    stack.pop();
                    out.push(']');
                }
            }
            Some(Frame::Table { iter, first }) => {
                if let Some((key, next)) = iter.next() {
                    if *first {
                        *first = false;
                    } else {
                        out.push_str(", ");
                    }
                    write_key(out, key)?;
                    out.push_str(" = ");
                    current = Some(next);
                } else {
                    stack.pop();
                    out.push_str(" }");
                }
            }
        }
    }
}

fn is_array_of_tables(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty() && items.iter().all(Value::is_table),
        _ => false,
    }
}

fn is_section_value(value: &Value) -> bool {
    value.is_table() || is_array_of_tables(value)
}

enum HeaderKind {
    None,
    Table,
    ArrayElement,
}

struct SectionTask<'a> {
    depth: usize,
    key: Option<&'a str>,
    entries: &'a [(String, Value)],
    header: HeaderKind,
}

fn write_table_tree<'a>(
    out: &mut String,
    prefix: &[&'a str],
    entries: &'a [(String, Value)],
    emit_root_header: bool,
    eol: &str,
    wrote_any: &mut bool,
) -> fmt::Result {
    let initial_header = if emit_root_header && !prefix.is_empty() {
        HeaderKind::Table
    } else {
        HeaderKind::None
    };
    let mut path: Vec<&'a str> = prefix.to_vec();
    let mut stack: Vec<SectionTask<'a>> = Vec::new();
    let mut current = SectionTask {
        depth: prefix.len(),
        key: None,
        entries,
        header: initial_header,
    };

    loop {
        path.truncate(current.depth);
        if let Some(key) = current.key {
            path.push(key);
        }
        let first_section = current
            .entries
            .iter()
            .rposition(|(_, v)| !is_section_value(v))
            .map_or(0, |li| li + 1);
        let print_header = match current.header {
            HeaderKind::None => false,
            HeaderKind::Table => current.entries.is_empty() || first_section > 0,
            HeaderKind::ArrayElement => true,
        };
        if print_header {
            if *wrote_any {
                out.push_str(eol);
            }
            match current.header {
                HeaderKind::None => {}
                HeaderKind::Table => {
                    out.push('[');
                    write_dotted_key(out, &path)?;
                    out.push(']');
                    out.push_str(eol);
                }
                HeaderKind::ArrayElement => {
                    out.push_str("[[");
                    write_dotted_key(out, &path)?;
                    out.push_str("]]");
                    out.push_str(eol);
                }
            }
            *wrote_any = true;
        }

        for (key, value) in &current.entries[..first_section] {
            write_key(out, key)?;
            out.push_str(" = ");
            write_inline_value(out, value)?;
            out.push_str(eol);
            *wrote_any = true;
        }

        let child_depth = path.len();
        for (key, value) in current.entries[first_section..].iter().rev() {
            match value {
                Value::Table(sub) => stack.push(SectionTask {
                    depth: child_depth,
                    key: Some(key.as_str()),
                    entries: sub.as_slice(),
                    header: HeaderKind::Table,
                }),
                Value::Array(items) => {
                    for item in items.iter().rev() {
                        if let Some(sub) = item.as_table() {
                            stack.push(SectionTask {
                                depth: child_depth,
                                key: Some(key.as_str()),
                                entries: sub,
                                header: HeaderKind::ArrayElement,
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        let Some(next) = stack.pop() else {
            return Ok(());
        };
        current = next;
    }
}

#[cfg(test)] #[path = "writer_fast_tests.rs"] mod fast_tests;
