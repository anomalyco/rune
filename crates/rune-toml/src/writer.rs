//! Iterative TOML v1.0 formatter for documents and inline values.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::{self, Write};

use crate::error::{TomlError, TomlErrorKind};
use crate::lex::is_bare_key_byte;
use crate::value::Value;

/// Returns `true` if `key` can be emitted as an unquoted TOML v1.0 bare key.
#[inline]
pub(crate) fn is_bare_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(is_bare_key_byte)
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
        Ok(())
    } else {
        write_string(out, key)
    }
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

fn write_string(out: &mut String, s: &str) -> fmt::Result {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\u{0008}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 || c == '\u{007F}' => {
                write!(out, "\\u{:04X}", c as u32)?;
            }
            c => out.push(c),
        }
    }
    out.push('"');
    Ok(())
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
                Value::String(s) => write_string(out, s)?,
                Value::Integer(v) => write!(out, "{v}")?,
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
    path: Vec<&'a str>,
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
    let mut stack = vec![SectionTask {
        path: prefix.to_vec(),
        entries,
        header: initial_header,
    }];

    while let Some(task) = stack.pop() {
        let last_inline = task.entries.iter().rposition(|(_, v)| !is_section_value(v));
        let has_inline = last_inline.is_some();
        let print_header = match task.header {
            HeaderKind::None => false,
            HeaderKind::Table => task.entries.is_empty() || has_inline,
            HeaderKind::ArrayElement => true,
        };
        if print_header {
            if *wrote_any {
                out.push_str(eol);
            }
            match task.header {
                HeaderKind::None => {}
                HeaderKind::Table => {
                    out.push('[');
                    write_dotted_key(out, &task.path)?;
                    out.push(']');
                    out.push_str(eol);
                }
                HeaderKind::ArrayElement => {
                    out.push_str("[[");
                    write_dotted_key(out, &task.path)?;
                    out.push_str("]]");
                    out.push_str(eol);
                }
            }
            *wrote_any = true;
        }

        let mut children: Vec<SectionTask<'a>> = Vec::new();
        for (idx, (key, value)) in task.entries.iter().enumerate() {
            if last_inline.is_some_and(|li| idx <= li) {
                write_key(out, key)?;
                out.push_str(" = ");
                write_inline_value(out, value)?;
                out.push_str(eol);
                *wrote_any = true;
                continue;
            }
            let mut child_path = Vec::with_capacity(task.path.len() + 1);
            child_path.extend_from_slice(&task.path);
            child_path.push(key.as_str());
            match value {
                Value::Table(sub) => {
                    children.push(SectionTask {
                        path: child_path,
                        entries: sub.as_slice(),
                        header: HeaderKind::Table,
                    });
                }
                Value::Array(items) => {
                    for item in items {
                        if let Some(sub) = item.as_table() {
                            children.push(SectionTask {
                                path: child_path.clone(),
                                entries: sub,
                                header: HeaderKind::ArrayElement,
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    Ok(())
}
