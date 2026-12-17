//! `Display`, scalar `PartialEq`, and additional `From` implementations for
//! [`Value`], complementing the core implementations in `value.rs`.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::{self, Write as _};

use crate::encode::{JsonSink, write_escaped_str, write_finite_f64, write_u64_digits};
use crate::value::Value;

struct FmtSink<'a, 'b> {
    f: &'a mut fmt::Formatter<'b>,
    result: fmt::Result,
}

impl JsonSink for FmtSink<'_, '_> {
    #[inline]
    fn push_str(&mut self, s: &str) {
        if self.result.is_ok() {
            self.result = self.f.write_str(s);
        }
    }

    #[inline]
    fn push_char(&mut self, ch: char) {
        if self.result.is_ok() {
            self.result = self.f.write_char(ch);
        }
    }
}

/// Formats a [`Value`] iteratively as compact RFC 8259 JSON, matching
/// [`crate::to_string`] except that non-finite [`Value::Float`] values format
/// as `null` so formatting and `ToString::to_string` remain infallible.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        enum Frame<'a> {
            Array {
                iter: core::slice::Iter<'a, Value>,
                first: bool,
            },
            Object {
                iter: core::slice::Iter<'a, (String, Value)>,
                first: bool,
            },
        }

        let mut sink = FmtSink { f, result: Ok(()) };
        let mut stack: Vec<Frame<'_>> = Vec::new();
        let mut current = Some(self);
        loop {
            if let Some(value) = current.take() {
                match value {
                    Self::Null => sink.push_str("null"),
                    Self::Bool(v) => sink.push_str(if *v { "true" } else { "false" }),
                    Self::Int(v) => {
                        if *v < 0 {
                            sink.push_char('-');
                        }
                        write_u64_digits(&mut sink, v.unsigned_abs());
                    }
                    Self::Uint(v) => write_u64_digits(&mut sink, *v),
                    Self::Float(v) => {
                        if v.is_finite() {
                            write_finite_f64(&mut sink, *v);
                        } else {
                            sink.push_str("null");
                        }
                    }
                    Self::String(s) => write_escaped_str(&mut sink, s),
                    Self::Array(items) if items.is_empty() => sink.push_str("[]"),
                    Self::Array(items) => {
                        sink.push_char('[');
                        stack.push(Frame::Array {
                            iter: items.iter(),
                            first: true,
                        });
                    }
                    Self::Object(entries) if entries.is_empty() => sink.push_str("{}"),
                    Self::Object(entries) => {
                        sink.push_char('{');
                        stack.push(Frame::Object {
                            iter: entries.iter(),
                            first: true,
                        });
                    }
                }
            } else {
                match stack.last_mut() {
                    None => return sink.result,
                    Some(Frame::Array { iter, first }) => {
                        if let Some(next) = iter.next() {
                            if *first {
                                *first = false;
                            } else {
                                sink.push_char(',');
                            }
                            current = Some(next);
                        } else {
                            stack.pop();
                            sink.push_char(']');
                        }
                    }
                    Some(Frame::Object { iter, first }) => {
                        if let Some((key, next)) = iter.next() {
                            if *first {
                                *first = false;
                            } else {
                                sink.push_char(',');
                            }
                            write_escaped_str(&mut sink, key);
                            sink.push_char(':');
                            current = Some(next);
                        } else {
                            stack.pop();
                            sink.push_char('}');
                        }
                    }
                }
            }
            sink.result?;
        }
    }
}

#[inline]
fn eq_i64(value: &Value, other: i64) -> bool {
    value.as_i64() == Some(other)
}

#[inline]
fn eq_u64(value: &Value, other: u64) -> bool {
    value.as_u64() == Some(other)
}

#[inline]
fn eq_f32(value: &Value, other: f32) -> bool {
    match *value {
        Value::Int(v) => v as f32 == other,
        Value::Uint(v) => v as f32 == other,
        Value::Float(v) => v as f32 == other,
        _ => false,
    }
}

#[inline]
fn eq_f64(value: &Value, other: f64) -> bool {
    value.as_f64() == Some(other)
}

#[inline]
fn eq_bool(value: &Value, other: bool) -> bool {
    value.as_bool() == Some(other)
}

#[inline]
fn eq_str(value: &Value, other: &str) -> bool {
    value.as_str() == Some(other)
}

impl PartialEq<str> for Value {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        eq_str(self, other)
    }
}

impl PartialEq<Value> for str {
    #[inline]
    fn eq(&self, other: &Value) -> bool {
        eq_str(other, self)
    }
}

impl PartialEq<&str> for Value {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        eq_str(self, *other)
    }
}

impl PartialEq<Value> for &str {
    #[inline]
    fn eq(&self, other: &Value) -> bool {
        eq_str(other, *self)
    }
}

impl PartialEq<String> for Value {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        eq_str(self, other.as_str())
    }
}

impl PartialEq<Value> for String {
    #[inline]
    fn eq(&self, other: &Value) -> bool {
        eq_str(other, self.as_str())
    }
}

macro_rules! impl_partial_eq_scalar {
    ($($ty:ty => |$v:ident| $conv:expr, $eq:ident;)*) => {
        $(
            impl PartialEq<$ty> for Value {
                #[inline]
                fn eq(&self, other: &$ty) -> bool {
                    let $v = *other;
                    $eq(self, $conv)
                }
            }

            impl PartialEq<Value> for $ty {
                #[inline]
                fn eq(&self, other: &Value) -> bool {
                    let $v = *self;
                    $eq(other, $conv)
                }
            }
        )*
    };
}

impl_partial_eq_scalar! {
    bool => |v| v, eq_bool;
    i32 => |v| i64::from(v), eq_i64;
    i64 => |v| v, eq_i64;
    isize => |v| v as i64, eq_i64;
    u32 => |v| u64::from(v), eq_u64;
    u64 => |v| v, eq_u64;
    usize => |v| v as u64, eq_u64;
    f32 => |v| v, eq_f32;
    f64 => |v| v, eq_f64;
}

impl From<f32> for Value {
    fn from(v: f32) -> Self {
        Self::Float(f64::from(v))
    }
}

impl From<i8> for Value {
    fn from(v: i8) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<i16> for Value {
    fn from(v: i16) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<isize> for Value {
    fn from(v: isize) -> Self {
        Self::Int(v as i64)
    }
}

impl From<u8> for Value {
    fn from(v: u8) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<u16> for Value {
    fn from(v: u16) -> Self {
        Self::Int(i64::from(v))
    }
}

impl<T: Into<Value>, const N: usize> From<[T; N]> for Value {
    fn from(v: [T; N]) -> Self {
        Self::Array(v.into_iter().map(Into::into).collect())
    }
}

impl<T: Clone + Into<Value>> From<&[T]> for Value {
    fn from(v: &[T]) -> Self {
        Self::Array(v.iter().cloned().map(Into::into).collect())
    }
}

impl<T: Clone + Into<Value>> From<&Vec<T>> for Value {
    fn from(v: &Vec<T>) -> Self {
        Self::from(v.as_slice())
    }
}

impl From<&String> for Value {
    fn from(v: &String) -> Self {
        Self::String(v.clone())
    }
}

impl From<&&str> for Value {
    fn from(v: &&str) -> Self {
        Self::String(String::from(*v))
    }
}

impl From<Cow<'_, str>> for Value {
    fn from(v: Cow<'_, str>) -> Self {
        Self::String(v.into_owned())
    }
}

impl From<&Value> for Value {
    fn from(v: &Value) -> Self {
        v.clone()
    }
}

macro_rules! impl_from_copy_ref {
    ($($ty:ty),* $(,)?) => {
        $(
            impl From<&$ty> for Value {
                #[inline]
                fn from(v: &$ty) -> Self {
                    Self::from(*v)
                }
            }
        )*
    };
}

impl_from_copy_ref!(bool, i32, i64, u32, u64, usize, f32, f64);
