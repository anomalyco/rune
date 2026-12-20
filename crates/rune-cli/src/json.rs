//! Internal `rune-json` helpers shared across `rune-cli`.
//!
//! Preserves deterministic lexicographic object-key ordering (last key wins on duplicates) and
//! maps non-finite floats to `null` (matching prior `serde_json` output semantics), while
//! avoiding intermediate DOM buffering on streaming writes and read-only slice parses.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, BufWriter, Write};

use rune_json::{Document, JsonError, JsonSink, JsonWriter, Value};

use crate::CliError;
use crate::args::error_fmt;

static NULL: Value = Value::Null;

/// Parses a UTF-8 JSON byte slice into a zero-copy flat-tape [`Document`].
pub(crate) fn parse_doc_slice(bytes: &[u8]) -> Result<Document<'_>, String> {
    let text = std::str::from_utf8(bytes).map_err(|err| err.to_string())?;
    rune_json::parse(text).map_err(|err| err.to_string())
}

/// Parses a UTF-8 JSON string into a normalized owned [`Value`] (sorted object keys, last key wins).
pub(crate) fn parse_str(text: &str) -> Result<Value, JsonError> {
    let mut value = rune_json::parse_owned(text)?;
    normalize_value(&mut value);
    Ok(value)
}

/// Parses a UTF-8 JSON byte slice into a normalized owned [`Value`].
pub(crate) fn parse_slice(bytes: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|err| err.to_string())?;
    parse_str(text).map_err(|err| err.to_string())
}

/// Returns `value[key]`, or a reference to [`Value::Null`] when absent or not an object.
pub(crate) fn get_or_null<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap_or(&NULL)
}

/// Looks up `key` in a `rune_json` object entry slice (last matching key wins).
pub(crate) fn obj_get<'a>(entries: &'a [(String, Value)], key: &str) -> Option<&'a Value> {
    entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// Sorts `entries` lexicographically by key in place, keeping the last entry on duplicate keys.
fn normalize_entries(entries: &mut Vec<(String, Value)>) {
    if entries.windows(2).all(|w| w[0].0 < w[1].0) {
        return;
    }
    let mut indexed: Vec<(usize, (String, Value))> = entries.drain(..).enumerate().collect();
    rune_core::sort::small_sort_unstable_by(&mut indexed, |(ia, (ka, _)), (ib, (kb, _))| {
        (ka, ia) < (kb, ib)
    });
    for (_, (key, val)) in indexed {
        if let Some(last) = entries.last_mut()
            && last.0 == key
        {
            last.1 = val;
        } else {
            entries.push((key, val));
        }
    }
}

/// Iteratively sorts every object's keys lexicographically and deduplicates duplicate keys with
/// last-key-wins semantics (using an explicit heap stack to avoid recursion overflow).
pub(crate) fn normalize_value(root: &mut Value) {
    let mut stack = vec![root];
    while let Some(value) = stack.pop() {
        match value {
            Value::Array(items) => stack.extend(items.iter_mut()),
            Value::Object(entries) => {
                normalize_entries(entries);
                stack.extend(entries.iter_mut().map(|(_, v)| v));
            }
            _ => {}
        }
    }
}

/// Replaces `key` in place or inserts it at its sorted index in `entries`, normalizing first if
/// `entries` is not already strictly sorted by key (last key wins on duplicates).
pub(crate) fn obj_set(entries: &mut Vec<(String, Value)>, key: impl Into<String>, value: Value) {
    let key = key.into();
    normalize_entries(entries);
    match entries.binary_search_by(|(k, _)| k.as_str().cmp(key.as_str())) {
        Ok(idx) => entries[idx].1 = value,
        Err(idx) => entries.insert(idx, (key, value)),
    }
}

/// Removes all entries matching `key` in a single pass and returns the last removed value, if any.
pub(crate) fn obj_remove(entries: &mut Vec<(String, Value)>, key: &str) -> Option<Value> {
    let mut removed = None;
    entries.retain_mut(|entry| {
        if entry.0 == key {
            removed = Some(std::mem::take(&mut entry.1));
            false
        } else {
            true
        }
    });
    removed
}

/// Builds a deterministic key-sorted [`Value::Object`] where the last entry wins on duplicate keys.
pub(crate) fn sorted_object(mut entries: Vec<(String, Value)>) -> Value {
    normalize_entries(&mut entries);
    Value::Object(entries)
}

/// Compares two optional [`Value`] trees iteratively with order-independent, last-key-wins object
/// equality (matching `serde_json::Value` for externally parsed objects).
pub(crate) fn opt_values_eq(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => values_eq(x, y),
        _ => false,
    }
}

fn values_eq(a: &Value, b: &Value) -> bool {
    let mut stack = vec![(a, b)];
    while let Some(pair) = stack.pop() {
        match pair {
            (Value::Null, Value::Null) => {}
            (Value::Bool(x), Value::Bool(y)) if x == y => {}
            (Value::Int(x), Value::Int(y)) if x == y => {}
            (Value::Uint(x), Value::Uint(y)) if x == y => {}
            (Value::Int(x), Value::Uint(y)) if i64::try_from(*y) == Ok(*x) => {}
            (Value::Uint(x), Value::Int(y)) if i64::try_from(*x) == Ok(*y) => {}
            (Value::Float(x), Value::Float(y)) if x == y => {}
            (Value::String(x), Value::String(y)) if x == y => {}
            (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                stack.extend(x.iter().zip(y.iter()));
            }
            (Value::Object(x), Value::Object(y)) => {
                let mx: BTreeMap<&str, &Value> = x.iter().map(|(k, v)| (k.as_str(), v)).collect();
                let my: BTreeMap<&str, &Value> = y.iter().map(|(k, v)| (k.as_str(), v)).collect();
                if mx.len() != my.len() {
                    return false;
                }
                for ((kx, vx), (ky, vy)) in mx.into_iter().zip(my) {
                    if kx != ky {
                        return false;
                    }
                    stack.push((vx, vy));
                }
            }
            _ => return false,
        }
    }
    true
}

const IO_SINK_BUF_CAP: usize = 2_048;

/// Stack-buffered adapter from `&mut dyn Write` to [`JsonSink`], latching the first I/O error.
struct IoJsonSink<'a> {
    writer: &'a mut dyn Write,
    buf: [u8; IO_SINK_BUF_CAP],
    len: usize,
    error: Option<io::Error>,
}

impl<'a> IoJsonSink<'a> {
    fn new(writer: &'a mut dyn Write) -> Self {
        Self {
            writer,
            buf: [0; IO_SINK_BUF_CAP],
            len: 0,
            error: None,
        }
    }

    fn flush_buf(&mut self) {
        if self.error.is_some() || self.len == 0 {
            return;
        }
        let len = self.len;
        self.len = 0;
        if let Err(err) = self.writer.write_all(&self.buf[..len]) {
            self.error = Some(err);
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if self.error.is_some() {
            return;
        }
        if bytes.len() >= self.buf.len() {
            self.flush_buf();
            if self.error.is_none()
                && let Err(err) = self.writer.write_all(bytes)
            {
                self.error = Some(err);
            }
            return;
        }
        if bytes.len() > self.buf.len() - self.len {
            self.flush_buf();
            if self.error.is_some() {
                return;
            }
        }
        let end = self.len + bytes.len();
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
    }

    fn finish_line(mut self) -> io::Result<()> {
        self.push_bytes(b"\n");
        self.flush_buf();
        if let Some(err) = self.error {
            return Err(err);
        }
        self.writer.flush()
    }
}

impl JsonSink for IoJsonSink<'_> {
    fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    fn push_char(&mut self, ch: char) {
        if ch.is_ascii() {
            if self.error.is_some() {
                return;
            }
            if self.len == self.buf.len() {
                self.flush_buf();
                if self.error.is_some() {
                    return;
                }
            }
            self.buf[self.len] = ch as u8;
            self.len += 1;
        } else {
            let mut buf = [0u8; 4];
            self.push_bytes(ch.encode_utf8(&mut buf).as_bytes());
        }
    }
}

/// Streams `value` as compact or pretty JSON followed by `'\n'`, then flushes `writer`.
#[inline]
pub(crate) fn write_line<W: Write>(mut writer: W, value: &Value, pretty: bool) -> io::Result<()> {
    write_line_dyn(&mut writer, value, pretty)
}

#[inline(never)]
fn write_line_dyn(writer: &mut dyn Write, value: &Value, pretty: bool) -> io::Result<()> {
    let mut sink = IoJsonSink::new(writer);
    let mut jw = if pretty {
        JsonWriter::pretty(&mut sink)
    } else {
        JsonWriter::compact(&mut sink)
    };
    let res = jw.value(value).and_then(|()| jw.finish());
    if res.is_err() {
        sink.flush_buf();
    }
    if let Some(err) = sink.error {
        return Err(err);
    }
    res.map_err(io::Error::other)?;
    sink.finish_line()
}

/// Streams `value` as pretty JSON with a trailing newline to stdout, prefixing any failure.
pub(crate) fn write_pretty_stdout(value: &Value, err_prefix: &str) -> Result<(), CliError> {
    let stdout = io::stdout();
    write_line(BufWriter::new(stdout.lock()), value, true)
        .map_err(|e| error_fmt(format_args!("{err_prefix}: {e}")))
}

/// Serializes `value` to compact JSON, falling back to `"null"` on non-finite floats.
pub(crate) fn to_compact_lossy(value: &Value) -> String {
    rune_json::to_string(value).unwrap_or_else(|_| "null".to_owned())
}

/// Formats a [`Value`] as compact JSON (matching `serde_json::Value`'s `Display` output).
pub(crate) struct DisplayValue<'a>(pub(crate) &'a Value);

impl fmt::Display for DisplayValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match rune_json::to_string(self.0) {
            Ok(s) => f.write_str(&s),
            Err(_) => f.write_str("null"),
        }
    }
}

/// Converts a Rust value into an owned [`Value`] by reference for [`json!`].
pub(crate) trait ToJson {
    fn to_json(&self) -> Value;
}

impl ToJson for Value {
    fn to_json(&self) -> Value {
        self.clone()
    }
}

impl ToJson for bool {
    fn to_json(&self) -> Value {
        Value::Bool(*self)
    }
}

impl ToJson for i8 {
    fn to_json(&self) -> Value {
        Value::Int(i64::from(*self))
    }
}

impl ToJson for i16 {
    fn to_json(&self) -> Value {
        Value::Int(i64::from(*self))
    }
}

impl ToJson for i32 {
    fn to_json(&self) -> Value {
        Value::Int(i64::from(*self))
    }
}

impl ToJson for i64 {
    fn to_json(&self) -> Value {
        Value::Int(*self)
    }
}

impl ToJson for isize {
    fn to_json(&self) -> Value {
        Value::Int(*self as i64)
    }
}

impl ToJson for u8 {
    fn to_json(&self) -> Value {
        Value::Int(i64::from(*self))
    }
}

impl ToJson for u16 {
    fn to_json(&self) -> Value {
        Value::Int(i64::from(*self))
    }
}

impl ToJson for u32 {
    fn to_json(&self) -> Value {
        Value::Int(i64::from(*self))
    }
}

impl ToJson for u64 {
    fn to_json(&self) -> Value {
        Value::from(*self)
    }
}

impl ToJson for usize {
    fn to_json(&self) -> Value {
        Value::from(*self as u64)
    }
}

impl ToJson for f32 {
    fn to_json(&self) -> Value {
        let v = f64::from(*self);
        if v.is_finite() {
            Value::Float(v)
        } else {
            Value::Null
        }
    }
}

impl ToJson for f64 {
    fn to_json(&self) -> Value {
        if self.is_finite() {
            Value::Float(*self)
        } else {
            Value::Null
        }
    }
}

impl ToJson for str {
    fn to_json(&self) -> Value {
        Value::String(self.to_owned())
    }
}

impl ToJson for String {
    fn to_json(&self) -> Value {
        Value::String(self.clone())
    }
}

impl ToJson for Cow<'_, str> {
    fn to_json(&self) -> Value {
        Value::String(self.as_ref().to_owned())
    }
}

impl<T: ToJson + ?Sized> ToJson for &T {
    fn to_json(&self) -> Value {
        (**self).to_json()
    }
}

impl<T: ToJson + ?Sized> ToJson for &mut T {
    fn to_json(&self) -> Value {
        (**self).to_json()
    }
}

impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Value {
        self.as_ref().map_or(Value::Null, ToJson::to_json)
    }
}

impl<T: ToJson> ToJson for [T] {
    fn to_json(&self) -> Value {
        Value::Array(self.iter().map(ToJson::to_json).collect())
    }
}

impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> Value {
        self.as_slice().to_json()
    }
}

impl<T: ToJson, const N: usize> ToJson for [T; N] {
    fn to_json(&self) -> Value {
        self.as_slice().to_json()
    }
}

macro_rules! json_internal {
    // Array accumulator: emits `vec![...]` with one recursion step per element.
    (@array [$($elems:expr,)*]) => {
        ::std::vec![$($elems,)*]
    };
    (@array [$($elems:expr,)*] null) => {
        ::std::vec![$($elems,)* ::rune_json::Value::Null]
    };
    (@array [$($elems:expr,)*] null, $($rest:tt)*) => {
        $crate::json::json_internal!(@array [$($elems,)* ::rune_json::Value::Null,] $($rest)*)
    };
    (@array [$($elems:expr,)*] true) => {
        ::std::vec![$($elems,)* ::rune_json::Value::Bool(true)]
    };
    (@array [$($elems:expr,)*] true, $($rest:tt)*) => {
        $crate::json::json_internal!(@array [$($elems,)* ::rune_json::Value::Bool(true),] $($rest)*)
    };
    (@array [$($elems:expr,)*] false) => {
        ::std::vec![$($elems,)* ::rune_json::Value::Bool(false)]
    };
    (@array [$($elems:expr,)*] false, $($rest:tt)*) => {
        $crate::json::json_internal!(@array [$($elems,)* ::rune_json::Value::Bool(false),] $($rest)*)
    };
    (@array [$($elems:expr,)*] [$($array:tt)*]) => {
        ::std::vec![$($elems,)* $crate::json::json_internal!([$($array)*])]
    };
    (@array [$($elems:expr,)*] [$($array:tt)*], $($rest:tt)*) => {
        $crate::json::json_internal!(@array [$($elems,)* $crate::json::json_internal!([$($array)*]),] $($rest)*)
    };
    (@array [$($elems:expr,)*] {$($map:tt)*}) => {
        ::std::vec![$($elems,)* $crate::json::json_internal!({$($map)*})]
    };
    (@array [$($elems:expr,)*] {$($map:tt)*}, $($rest:tt)*) => {
        $crate::json::json_internal!(@array [$($elems,)* $crate::json::json_internal!({$($map)*}),] $($rest)*)
    };
    (@array [$($elems:expr,)*] $next:expr, $($rest:tt)*) => {
        $crate::json::json_internal!(@array [$($elems,)* $crate::json::ToJson::to_json(&$next),] $($rest)*)
    };
    (@array [$($elems:expr,)*] $last:expr) => {
        ::std::vec![$($elems,)* $crate::json::ToJson::to_json(&$last)]
    };

    // Object accumulator (string-literal keys): emits `vec![(key, value), ...]`.
    (@object [$($entries:expr,)*]) => {
        ::std::vec![$($entries,)*]
    };
    (@object [$($entries:expr,)*] $key:literal : null) => {
        ::std::vec![$($entries,)* (::std::string::String::from($key), ::rune_json::Value::Null)]
    };
    (@object [$($entries:expr,)*] $key:literal : null, $($rest:tt)*) => {
        $crate::json::json_internal!(@object [$($entries,)* (::std::string::String::from($key), ::rune_json::Value::Null),] $($rest)*)
    };
    (@object [$($entries:expr,)*] $key:literal : true) => {
        ::std::vec![$($entries,)* (::std::string::String::from($key), ::rune_json::Value::Bool(true))]
    };
    (@object [$($entries:expr,)*] $key:literal : true, $($rest:tt)*) => {
        $crate::json::json_internal!(@object [$($entries,)* (::std::string::String::from($key), ::rune_json::Value::Bool(true)),] $($rest)*)
    };
    (@object [$($entries:expr,)*] $key:literal : false) => {
        ::std::vec![$($entries,)* (::std::string::String::from($key), ::rune_json::Value::Bool(false))]
    };
    (@object [$($entries:expr,)*] $key:literal : false, $($rest:tt)*) => {
        $crate::json::json_internal!(@object [$($entries,)* (::std::string::String::from($key), ::rune_json::Value::Bool(false)),] $($rest)*)
    };
    (@object [$($entries:expr,)*] $key:literal : [$($array:tt)*]) => {
        ::std::vec![$($entries,)* (::std::string::String::from($key), $crate::json::json_internal!([$($array)*]))]
    };
    (@object [$($entries:expr,)*] $key:literal : [$($array:tt)*], $($rest:tt)*) => {
        $crate::json::json_internal!(@object [$($entries,)* (::std::string::String::from($key), $crate::json::json_internal!([$($array)*])),] $($rest)*)
    };
    (@object [$($entries:expr,)*] $key:literal : {$($map:tt)*}) => {
        ::std::vec![$($entries,)* (::std::string::String::from($key), $crate::json::json_internal!({$($map)*}))]
    };
    (@object [$($entries:expr,)*] $key:literal : {$($map:tt)*}, $($rest:tt)*) => {
        $crate::json::json_internal!(@object [$($entries,)* (::std::string::String::from($key), $crate::json::json_internal!({$($map)*})),] $($rest)*)
    };
    (@object [$($entries:expr,)*] $key:literal : $val:expr, $($rest:tt)*) => {
        $crate::json::json_internal!(@object [$($entries,)* (::std::string::String::from($key), $crate::json::ToJson::to_json(&$val)),] $($rest)*)
    };
    (@object [$($entries:expr,)*] $key:literal : $val:expr) => {
        ::std::vec![$($entries,)* (::std::string::String::from($key), $crate::json::ToJson::to_json(&$val))]
    };

    // Entry points.
    (null) => {
        ::rune_json::Value::Null
    };
    (true) => {
        ::rune_json::Value::Bool(true)
    };
    (false) => {
        ::rune_json::Value::Bool(false)
    };
    ([]) => {
        ::rune_json::Value::Array(::std::vec::Vec::new())
    };
    ([$($tt:tt)+]) => {
        ::rune_json::Value::Array($crate::json::json_internal!(@array [] $($tt)+))
    };
    ({}) => {
        ::rune_json::Value::Object(::std::vec::Vec::new())
    };
    ({$($tt:tt)+}) => {
        $crate::json::sorted_object($crate::json::json_internal!(@object [] $($tt)+))
    };
    ($other:expr) => {
        $crate::json::ToJson::to_json(&$other)
    };
}

/// Builds a [`Value`] using JSON literal syntax, sorting object keys lexicographically
/// (last key wins on duplicates) and mapping non-finite floats to `null`.
macro_rules! json {
    ($($json:tt)+) => {
        $crate::json::json_internal!($($json)+)
    };
}

pub(crate) use json;
pub(crate) use json_internal;
