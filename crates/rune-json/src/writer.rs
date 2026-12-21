//! Compact and pretty JSON serializer backed by [`JsonSink`].
//!
//! Non-finite floats (`NaN`, `+inf`, `-inf`) are always rejected with
//! [`JsonErrorKind::NonFiniteFloat`] rather than silently emitting `null` or
//! non-RFC-8259 tokens.

use alloc::string::String;
use alloc::vec::Vec;

use crate::cursor::{ArrayIter, Node, ObjectIter};
use crate::encode::{
    ContainerKind, ContainerStack, JsonSink, write_escaped_str, write_finite_f64, write_u64_digits,
};
use crate::error::{JsonError, JsonErrorKind};
use crate::tape::Kind;
use crate::value::Value;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WriterState {
    Root,
    ArrayFirst,
    ArrayNext,
    ObjectFirst,
    ObjectNext,
    ObjectValue,
    Done,
}

/// Sized forwarding wrapper so `&mut S` for any `S: JsonSink + ?Sized`
/// (including `dyn JsonSink`) can coerce to `&mut dyn JsonSink`.
struct SinkRef<'a, S: ?Sized>(&'a mut S);

impl<S: JsonSink + ?Sized> JsonSink for SinkRef<'_, S> {
    #[inline]
    fn push_str(&mut self, s: &str) {
        self.0.push_str(s);
    }

    #[inline]
    fn push_char(&mut self, ch: char) {
        self.0.push_char(ch);
    }
}

struct WriterCore<'a> {
    indent: Option<&'a str>,
    state: WriterState,
    stack: ContainerStack,
}

const fn validate_indent(indent: &str) {
    let bytes = indent.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        assert!(
            matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n'),
            "JSON indent must contain only RFC 8259 whitespace (' ', '\\t', '\\r', '\\n')"
        );
        i += 1;
    }
}

/// Streaming RFC 8259 JSON serializer writing directly into any [`JsonSink`].
///
/// Tracks container nesting up to depth 128 in a stack-resident bitset and
/// formats integers, floats, and escaped strings with zero intermediate heap
/// allocations.
///
/// Non-finite floats (`NaN`, `+inf`, `-inf`) fail with
/// [`JsonErrorKind::NonFiniteFloat`]. Out-of-order container or key calls fail
/// with [`JsonErrorKind::InvalidWriterState`].
pub struct JsonWriter<'a, S: JsonSink + ?Sized> {
    out: &'a mut S,
    core: WriterCore<'a>,
}

impl<'a, S: JsonSink + ?Sized> JsonWriter<'a, S> {
    /// Creates a compact JSON writer with no insignificant whitespace.
    #[must_use]
    pub const fn compact(out: &'a mut S) -> Self {
        Self {
            out,
            core: WriterCore::new(None),
        }
    }

    /// Creates a pretty-printing JSON writer using two-space indentation.
    #[must_use]
    pub const fn pretty(out: &'a mut S) -> Self {
        Self::with_indent(out, "  ")
    }

    /// Creates a pretty-printing JSON writer using a custom indentation unit.
    ///
    /// # Panics
    ///
    /// Panics if `indent` contains any byte outside RFC 8259 insignificant
    /// whitespace (`' '`, `'\t'`, `'\r'`, `'\n'`), which would otherwise produce
    /// invalid JSON.
    #[must_use]
    pub const fn with_indent(out: &'a mut S, indent: &'a str) -> Self {
        validate_indent(indent);
        Self {
            out,
            core: WriterCore::new(Some(indent)),
        }
    }

    /// Writes `null`.
    #[inline]
    pub fn null(&mut self) -> Result<(), JsonError> {
        self.core.null(&mut SinkRef(self.out))
    }

    /// Writes `true` or `false`.
    #[inline]
    pub fn bool(&mut self, value: bool) -> Result<(), JsonError> {
        self.core.bool(&mut SinkRef(self.out), value)
    }

    /// Writes a signed 64-bit integer.
    #[inline]
    pub fn i64(&mut self, value: i64) -> Result<(), JsonError> {
        self.core.i64(&mut SinkRef(self.out), value)
    }

    /// Writes an unsigned 64-bit integer.
    #[inline]
    pub fn u64(&mut self, value: u64) -> Result<(), JsonError> {
        self.core.u64(&mut SinkRef(self.out), value)
    }

    /// Writes a finite IEEE-754 `f64`.
    ///
    /// Returns `Err(JsonErrorKind::NonFiniteFloat)` for `NaN`, `+inf`, and
    /// `-inf`. Preserves `-0.0` and ensures whole finite numbers include `.0`
    /// or an exponent so they round-trip back as floats.
    #[inline]
    pub fn f64(&mut self, value: f64) -> Result<(), JsonError> {
        self.core.f64(&mut SinkRef(self.out), value)
    }

    /// Writes a quoted, RFC 8259-escaped string.
    #[inline]
    pub fn str(&mut self, value: &str) -> Result<(), JsonError> {
        self.core.str(&mut SinkRef(self.out), value)
    }

    /// Begins a JSON array (`[`).
    #[inline]
    pub fn begin_array(&mut self) -> Result<(), JsonError> {
        self.core.begin_array(&mut SinkRef(self.out))
    }

    /// Ends the current JSON array (`]`).
    #[inline]
    pub fn end_array(&mut self) -> Result<(), JsonError> {
        self.core.end_array(&mut SinkRef(self.out))
    }

    /// Begins a JSON object (`{`).
    #[inline]
    pub fn begin_object(&mut self) -> Result<(), JsonError> {
        self.core.begin_object(&mut SinkRef(self.out))
    }

    /// Writes an object member key and its separating `:`.
    #[inline]
    pub fn key(&mut self, key: &str) -> Result<(), JsonError> {
        self.core.key(&mut SinkRef(self.out), key)
    }

    /// Ends the current JSON object (`}`).
    #[inline]
    pub fn end_object(&mut self) -> Result<(), JsonError> {
        self.core.end_object(&mut SinkRef(self.out))
    }

    /// Writes `"key": null` inside an object.
    #[inline]
    pub fn field_null(&mut self, key: &str) -> Result<(), JsonError> {
        self.core.field_null(&mut SinkRef(self.out), key)
    }

    /// Writes `"key": <bool>` inside an object.
    #[inline]
    pub fn field_bool(&mut self, key: &str, value: bool) -> Result<(), JsonError> {
        self.core.field_bool(&mut SinkRef(self.out), key, value)
    }

    /// Writes `"key": <i64>` inside an object.
    #[inline]
    pub fn field_i64(&mut self, key: &str, value: i64) -> Result<(), JsonError> {
        self.core.field_i64(&mut SinkRef(self.out), key, value)
    }

    /// Writes `"key": <u64>` inside an object.
    #[inline]
    pub fn field_u64(&mut self, key: &str, value: u64) -> Result<(), JsonError> {
        self.core.field_u64(&mut SinkRef(self.out), key, value)
    }

    /// Writes `"key": <f64>` inside an object without emitting a dangling key
    /// when `value` is non-finite.
    #[inline]
    pub fn field_f64(&mut self, key: &str, value: f64) -> Result<(), JsonError> {
        self.core.field_f64(&mut SinkRef(self.out), key, value)
    }

    /// Writes `"key": "<str>"` inside an object.
    #[inline]
    pub fn field_str(&mut self, key: &str, value: &str) -> Result<(), JsonError> {
        self.core.field_str(&mut SinkRef(self.out), key, value)
    }

    /// Writes an owned [`Value`] iteratively without OS stack recursion.
    #[inline]
    pub fn value(&mut self, root: &Value) -> Result<(), JsonError> {
        self.core.value(&mut SinkRef(self.out), root)
    }

    /// Writes a borrowed tape [`Node`] iteratively without materializing a [`Value`].
    #[inline]
    pub fn node(&mut self, root: Node<'_>) -> Result<(), JsonError> {
        self.core.node(&mut SinkRef(self.out), root)
    }

    /// Verifies that a complete root JSON value was written and all containers
    /// are closed.
    #[inline]
    pub fn finish(self) -> Result<(), JsonError> {
        self.core.finish()
    }
}

impl<'a> WriterCore<'a> {
    const fn new(indent: Option<&'a str>) -> Self {
        Self {
            indent,
            state: WriterState::Root,
            stack: ContainerStack::new(),
        }
    }

    #[inline(never)]
    fn null(&mut self, out: &mut dyn JsonSink) -> Result<(), JsonError> {
        self.before_value(out)?;
        out.push_str("null");
        self.finish_value();
        Ok(())
    }

    #[inline(never)]
    fn bool(&mut self, out: &mut dyn JsonSink, value: bool) -> Result<(), JsonError> {
        self.before_value(out)?;
        out.push_str(if value { "true" } else { "false" });
        self.finish_value();
        Ok(())
    }

    #[inline(never)]
    fn i64(&mut self, out: &mut dyn JsonSink, value: i64) -> Result<(), JsonError> {
        self.before_value(out)?;
        if value < 0 {
            out.push_char('-');
        }
        write_u64_digits(out, value.unsigned_abs());
        self.finish_value();
        Ok(())
    }

    #[inline(never)]
    fn u64(&mut self, out: &mut dyn JsonSink, value: u64) -> Result<(), JsonError> {
        self.before_value(out)?;
        write_u64_digits(out, value);
        self.finish_value();
        Ok(())
    }

    #[inline(never)]
    fn f64(&mut self, out: &mut dyn JsonSink, value: f64) -> Result<(), JsonError> {
        if !value.is_finite() {
            return Err(JsonError::writer(JsonErrorKind::NonFiniteFloat));
        }
        self.before_value(out)?;
        write_finite_f64(out, value);
        self.finish_value();
        Ok(())
    }

    #[inline(never)]
    fn str(&mut self, out: &mut dyn JsonSink, value: &str) -> Result<(), JsonError> {
        self.before_value(out)?;
        write_escaped_str(out, value);
        self.finish_value();
        Ok(())
    }

    #[inline(never)]
    fn begin_array(&mut self, out: &mut dyn JsonSink) -> Result<(), JsonError> {
        self.before_value(out)?;
        out.push_char('[');
        self.stack.push(ContainerKind::Array);
        self.state = WriterState::ArrayFirst;
        Ok(())
    }

    #[inline(never)]
    fn end_array(&mut self, out: &mut dyn JsonSink) -> Result<(), JsonError> {
        let nonempty = match self.state {
            WriterState::ArrayFirst => false,
            WriterState::ArrayNext => true,
            _ => return Err(JsonError::writer(JsonErrorKind::InvalidWriterState)),
        };
        let popped = self.stack.pop();
        debug_assert_eq!(popped, Some(ContainerKind::Array));
        if nonempty {
            self.write_newline_indent(out);
        }
        out.push_char(']');
        self.finish_value();
        Ok(())
    }

    #[inline(never)]
    fn begin_object(&mut self, out: &mut dyn JsonSink) -> Result<(), JsonError> {
        self.before_value(out)?;
        out.push_char('{');
        self.stack.push(ContainerKind::Object);
        self.state = WriterState::ObjectFirst;
        Ok(())
    }

    #[inline(never)]
    fn key(&mut self, out: &mut dyn JsonSink, key: &str) -> Result<(), JsonError> {
        match self.state {
            WriterState::ObjectFirst => {}
            WriterState::ObjectNext => out.push_char(','),
            _ => return Err(JsonError::writer(JsonErrorKind::InvalidWriterState)),
        }
        self.write_newline_indent(out);
        write_escaped_str(out, key);
        if self.indent.is_some() {
            out.push_str(": ");
        } else {
            out.push_char(':');
        }
        self.state = WriterState::ObjectValue;
        Ok(())
    }

    #[inline(never)]
    fn end_object(&mut self, out: &mut dyn JsonSink) -> Result<(), JsonError> {
        let nonempty = match self.state {
            WriterState::ObjectFirst => false,
            WriterState::ObjectNext => true,
            _ => return Err(JsonError::writer(JsonErrorKind::InvalidWriterState)),
        };
        let popped = self.stack.pop();
        debug_assert_eq!(popped, Some(ContainerKind::Object));
        if nonempty {
            self.write_newline_indent(out);
        }
        out.push_char('}');
        self.finish_value();
        Ok(())
    }

    #[inline(never)]
    fn field_null(&mut self, out: &mut dyn JsonSink, key: &str) -> Result<(), JsonError> {
        self.key(out, key)?;
        self.null(out)
    }

    #[inline(never)]
    fn field_bool(
        &mut self,
        out: &mut dyn JsonSink,
        key: &str,
        value: bool,
    ) -> Result<(), JsonError> {
        self.key(out, key)?;
        self.bool(out, value)
    }

    #[inline(never)]
    fn field_i64(
        &mut self,
        out: &mut dyn JsonSink,
        key: &str,
        value: i64,
    ) -> Result<(), JsonError> {
        self.key(out, key)?;
        self.i64(out, value)
    }

    #[inline(never)]
    fn field_u64(
        &mut self,
        out: &mut dyn JsonSink,
        key: &str,
        value: u64,
    ) -> Result<(), JsonError> {
        self.key(out, key)?;
        self.u64(out, value)
    }

    #[inline(never)]
    fn field_f64(
        &mut self,
        out: &mut dyn JsonSink,
        key: &str,
        value: f64,
    ) -> Result<(), JsonError> {
        if !matches!(
            self.state,
            WriterState::ObjectFirst | WriterState::ObjectNext
        ) {
            return Err(JsonError::writer(JsonErrorKind::InvalidWriterState));
        }
        if !value.is_finite() {
            return Err(JsonError::writer(JsonErrorKind::NonFiniteFloat));
        }
        self.key(out, key)?;
        self.f64(out, value)
    }

    #[inline(never)]
    fn field_str(
        &mut self,
        out: &mut dyn JsonSink,
        key: &str,
        value: &str,
    ) -> Result<(), JsonError> {
        self.key(out, key)?;
        self.str(out, value)
    }

    #[inline(never)]
    fn value(&mut self, out: &mut dyn JsonSink, root: &Value) -> Result<(), JsonError> {
        enum Frame<'v> {
            Array(core::slice::Iter<'v, Value>),
            Object(core::slice::Iter<'v, (String, Value)>),
        }

        let mut stack: Vec<Frame<'_>> = Vec::new();
        let mut current = Some(root);
        loop {
            if let Some(val) = current.take() {
                match val {
                    Value::Null => self.null(out)?,
                    Value::Bool(v) => self.bool(out, *v)?,
                    Value::Int(v) => self.i64(out, *v)?,
                    Value::Uint(v) => self.u64(out, *v)?,
                    Value::Float(v) => self.f64(out, *v)?,
                    Value::String(s) => self.str(out, s)?,
                    Value::Array(items) => {
                        self.begin_array(out)?;
                        if items.is_empty() {
                            self.end_array(out)?;
                        } else {
                            stack.push(Frame::Array(items.iter()));
                        }
                    }
                    Value::Object(entries) => {
                        self.begin_object(out)?;
                        if entries.is_empty() {
                            self.end_object(out)?;
                        } else {
                            stack.push(Frame::Object(entries.iter()));
                        }
                    }
                }
            } else {
                match stack.last_mut() {
                    None => return Ok(()),
                    Some(Frame::Array(iter)) => {
                        if let Some(next) = iter.next() {
                            current = Some(next);
                        } else {
                            stack.pop();
                            self.end_array(out)?;
                        }
                    }
                    Some(Frame::Object(iter)) => {
                        if let Some((k, next)) = iter.next() {
                            self.key(out, k)?;
                            current = Some(next);
                        } else {
                            stack.pop();
                            self.end_object(out)?;
                        }
                    }
                }
            }
        }
    }

    #[inline(never)]
    fn node(&mut self, out: &mut dyn JsonSink, root: Node<'_>) -> Result<(), JsonError> {
        enum Frame<'n> {
            Array(ArrayIter<'n>),
            Object(ObjectIter<'n>),
        }

        let mut stack: Vec<Frame<'_>> = Vec::new();
        let mut current = Some(root);
        loop {
            if let Some(node) = current.take() {
                match node.kind() {
                    Kind::Null => self.null(out)?,
                    Kind::Bool => self.bool(out, node.as_bool().unwrap_or(false))?,
                    Kind::Int => self.i64(out, node.as_i64().unwrap_or(0))?,
                    Kind::Uint => self.u64(out, node.as_u64().unwrap_or(0))?,
                    Kind::Float => self.f64(out, node.as_f64().unwrap_or(0.0))?,
                    Kind::String => self.str(out, node.as_str().unwrap_or(""))?,
                    Kind::Array => {
                        self.begin_array(out)?;
                        let iter = node.iter_array().expect("array node");
                        if iter.len() == 0 {
                            self.end_array(out)?;
                        } else {
                            stack.push(Frame::Array(iter));
                        }
                    }
                    Kind::Object => {
                        self.begin_object(out)?;
                        let iter = node.iter_object().expect("object node");
                        if iter.len() == 0 {
                            self.end_object(out)?;
                        } else {
                            stack.push(Frame::Object(iter));
                        }
                    }
                }
            } else {
                match stack.last_mut() {
                    None => return Ok(()),
                    Some(Frame::Array(iter)) => {
                        if let Some(next) = iter.next() {
                            current = Some(next);
                        } else {
                            stack.pop();
                            self.end_array(out)?;
                        }
                    }
                    Some(Frame::Object(iter)) => {
                        if let Some((k, next)) = iter.next() {
                            self.key(out, k)?;
                            current = Some(next);
                        } else {
                            stack.pop();
                            self.end_object(out)?;
                        }
                    }
                }
            }
        }
    }

    #[inline(never)]
    fn finish(self) -> Result<(), JsonError> {
        if self.state == WriterState::Done {
            Ok(())
        } else {
            Err(JsonError::writer(JsonErrorKind::InvalidWriterState))
        }
    }

    #[inline]
    fn before_value(&mut self, out: &mut dyn JsonSink) -> Result<(), JsonError> {
        match self.state {
            WriterState::Root | WriterState::ObjectValue => Ok(()),
            WriterState::ArrayFirst => {
                self.write_newline_indent(out);
                Ok(())
            }
            WriterState::ArrayNext => {
                out.push_char(',');
                self.write_newline_indent(out);
                Ok(())
            }
            WriterState::ObjectFirst | WriterState::ObjectNext | WriterState::Done => {
                Err(JsonError::writer(JsonErrorKind::InvalidWriterState))
            }
        }
    }

    #[inline]
    fn finish_value(&mut self) {
        self.state = match self.stack.top() {
            None => WriterState::Done,
            Some(ContainerKind::Array) => WriterState::ArrayNext,
            Some(ContainerKind::Object) => WriterState::ObjectNext,
        };
    }

    #[inline]
    fn write_newline_indent(&mut self, out: &mut dyn JsonSink) {
        if let Some(indent) = self.indent {
            out.push_char('\n');
            for _ in 0..self.stack.depth() {
                out.push_str(indent);
            }
        }
    }
}

/// Serializes `value` to a compact JSON [`String`].
pub fn to_string(value: &Value) -> Result<String, JsonError> {
    let mut out = String::new();
    let mut writer = JsonWriter::compact(&mut out);
    writer.value(value)?;
    writer.finish()?;
    Ok(out)
}

/// Serializes `value` to a pretty-printed JSON [`String`] (two-space indent).
pub fn to_string_pretty(value: &Value) -> Result<String, JsonError> {
    let mut out = String::new();
    let mut writer = JsonWriter::pretty(&mut out);
    writer.value(value)?;
    writer.finish()?;
    Ok(out)
}

/// Serializes `value` to a compact UTF-8 JSON `Vec<u8>`.
pub fn to_vec(value: &Value) -> Result<Vec<u8>, JsonError> {
    let mut out = Vec::new();
    let mut writer = JsonWriter::compact(&mut out);
    writer.value(value)?;
    writer.finish()?;
    Ok(out)
}

/// Serializes `value` to a pretty-printed UTF-8 JSON `Vec<u8>`.
pub fn to_vec_pretty(value: &Value) -> Result<Vec<u8>, JsonError> {
    let mut out = Vec::new();
    let mut writer = JsonWriter::pretty(&mut out);
    writer.value(value)?;
    writer.finish()?;
    Ok(out)
}

/// Serializes a tape [`Node`] directly to a compact JSON [`String`].
pub fn node_to_string(node: Node<'_>) -> Result<String, JsonError> {
    let mut out = String::new();
    let mut writer = JsonWriter::compact(&mut out);
    writer.node(node)?;
    writer.finish()?;
    Ok(out)
}

/// Serializes a tape [`Node`] directly to a pretty-printed JSON [`String`].
pub fn node_to_string_pretty(node: Node<'_>) -> Result<String, JsonError> {
    let mut out = String::new();
    let mut writer = JsonWriter::pretty(&mut out);
    writer.node(node)?;
    writer.finish()?;
    Ok(out)
}
