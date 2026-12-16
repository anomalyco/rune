//! Owned, insertion-order-preserving TOML value type.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use crate::datetime::Datetime;

/// Owned TOML value preserving table key insertion order without map overhead.
///
/// `Drop`, `Clone`, `PartialEq`, and `Debug` are implemented iteratively using
/// an explicit heap stack so deeply nested values never overflow the OS call
/// stack.
pub enum Value {
    /// Owned UTF-8 string.
    String(String),
    /// Signed 64-bit integer.
    Integer(i64),
    /// IEEE-754 `f64` floating-point number.
    Float(f64),
    /// Boolean value.
    Bool(bool),
    /// RFC 3339 date, time, or date-time value.
    Datetime(Datetime),
    /// Ordered array of TOML values.
    Array(Vec<Value>),
    /// Insertion-ordered table of `(key, value)` pairs.
    Table(Vec<(String, Value)>),
}

impl Default for Value {
    #[inline]
    fn default() -> Self {
        Self::Table(Vec::new())
    }
}

impl Value {
    /// Returns `true` if this value is `String`.
    #[inline]
    #[must_use]
    pub const fn is_str(&self) -> bool {
        matches!(self, Self::String(_))
    }

    /// Returns `true` if this value is `Integer`.
    #[inline]
    #[must_use]
    pub const fn is_integer(&self) -> bool {
        matches!(self, Self::Integer(_))
    }

    /// Returns `true` if this value is `Float`.
    #[inline]
    #[must_use]
    pub const fn is_float(&self) -> bool {
        matches!(self, Self::Float(_))
    }

    /// Returns `true` if this value is `Bool`.
    #[inline]
    #[must_use]
    pub const fn is_bool(&self) -> bool {
        matches!(self, Self::Bool(_))
    }

    /// Returns `true` if this value is `Datetime`.
    #[inline]
    #[must_use]
    pub const fn is_datetime(&self) -> bool {
        matches!(self, Self::Datetime(_))
    }

    /// Returns `true` if this value is `Array`.
    #[inline]
    #[must_use]
    pub const fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }

    /// Returns `true` if this value is `Table`.
    #[inline]
    #[must_use]
    pub const fn is_table(&self) -> bool {
        matches!(self, Self::Table(_))
    }

    /// Returns the string slice if this value is `String`.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the integer payload if this value is `Integer`.
    #[inline]
    #[must_use]
    pub const fn as_integer(&self) -> Option<i64> {
        match *self {
            Self::Integer(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the float payload if this value is `Float`.
    #[inline]
    #[must_use]
    pub const fn as_float(&self) -> Option<f64> {
        match *self {
            Self::Float(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the boolean payload if this value is `Bool`.
    #[inline]
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::Bool(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the datetime payload if this value is `Datetime`.
    #[inline]
    #[must_use]
    pub const fn as_datetime(&self) -> Option<Datetime> {
        match *self {
            Self::Datetime(v) => Some(v),
            _ => None,
        }
    }

    /// Returns the element slice if this value is `Array`.
    #[inline]
    #[must_use]
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// Returns the mutable element vector if this value is `Array`.
    #[inline]
    #[must_use]
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// Returns the entry slice if this value is `Table`.
    #[inline]
    #[must_use]
    pub fn as_table(&self) -> Option<&[(String, Value)]> {
        match self {
            Self::Table(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    /// Returns the mutable entry vector if this value is `Table`.
    #[inline]
    #[must_use]
    pub fn as_table_mut(&mut self) -> Option<&mut Vec<(String, Value)>> {
        match self {
            Self::Table(entries) => Some(entries),
            _ => None,
        }
    }

    /// Returns the element count of an `Array` or entry count of a `Table`, or `0` for scalars.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Array(items) => items.len(),
            Self::Table(entries) => entries.len(),
            _ => 0,
        }
    }

    /// Returns `true` if `self.len() == 0`.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Looks up `key` in a `Table`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        let entries = self.as_table()?;
        entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Looks up `key` mutably in a `Table`.
    #[must_use]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        let entries = self.as_table_mut()?;
        entries
            .iter_mut()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// Returns `true` if this value is a `Table` containing `key`.
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Walks a slice of nested table keys starting at `self`.
    #[must_use]
    pub fn get_path(&self, path: &[&str]) -> Option<&Value> {
        let mut cur = self;
        for key in path {
            cur = cur.get(key)?;
        }
        Some(cur)
    }

    /// Walks a slice of nested table keys starting at `self`, returning a mutable reference.
    #[must_use]
    pub fn get_path_mut(&mut self, path: &[&str]) -> Option<&mut Value> {
        let mut cur = self;
        for key in path {
            cur = cur.get_mut(key)?;
        }
        Some(cur)
    }

    /// Returns the `i`-th element of an `Array`.
    #[must_use]
    pub fn index(&self, i: usize) -> Option<&Value> {
        self.as_array()?.get(i)
    }

    /// Returns a mutable reference to the `i`-th element of an `Array`.
    #[must_use]
    pub fn index_mut(&mut self, i: usize) -> Option<&mut Value> {
        self.as_array_mut()?.get_mut(i)
    }

    /// Inserts or replaces `key` in a `Table`, returning the previous value if present.
    pub fn insert(&mut self, key: impl Into<String>, value: Value) -> Option<Value> {
        let entries = self.as_table_mut()?;
        let key = key.into();
        if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| *k == key) {
            return Some(core::mem::replace(existing, value));
        }
        entries.push((key, value));
        None
    }

    /// Removes `key` from a `Table` while preserving the order of remaining entries.
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let entries = self.as_table_mut()?;
        let idx = entries.iter().position(|(k, _)| k == key)?;
        Some(entries.remove(idx).1)
    }
}

impl From<String> for Value { fn from(v: String) -> Self { Self::String(v) } }
impl From<&str> for Value { fn from(v: &str) -> Self { Self::String(v.to_string()) } }
impl From<i64> for Value { fn from(v: i64) -> Self { Self::Integer(v) } }
impl From<i32> for Value { fn from(v: i32) -> Self { Self::Integer(i64::from(v)) } }
impl From<u32> for Value { fn from(v: u32) -> Self { Self::Integer(i64::from(v)) } }
impl From<f64> for Value { fn from(v: f64) -> Self { Self::Float(v) } }
impl From<bool> for Value { fn from(v: bool) -> Self { Self::Bool(v) } }
impl From<Datetime> for Value { fn from(v: Datetime) -> Self { Self::Datetime(v) } }
impl From<Vec<Value>> for Value { fn from(v: Vec<Value>) -> Self { Self::Array(v) } }
impl From<Vec<(String, Value)>> for Value { fn from(v: Vec<(String, Value)>) -> Self { Self::Table(v) } }

fn has_non_empty_children(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty(),
        Value::Table(entries) => !entries.is_empty(),
        _ => false,
    }
}

fn push_non_empty_children(value: &mut Value, stack: &mut Vec<Value>) {
    match value {
        Value::Array(items) => {
            for child in items.drain(..) {
                if has_non_empty_children(&child) {
                    stack.push(child);
                }
            }
        }
        Value::Table(entries) => {
            for (_, child) in entries.drain(..) {
                if has_non_empty_children(&child) {
                    stack.push(child);
                }
            }
        }
        _ => {}
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        if !has_non_empty_children(self) {
            return;
        }
        let mut stack = Vec::new();
        push_non_empty_children(self, &mut stack);
        while let Some(mut value) = stack.pop() {
            push_non_empty_children(&mut value, &mut stack);
        }
    }
}

fn values_eq(a: &Value, b: &Value, exact_float_bits: bool) -> bool {
    let mut stack = Vec::new();
    let mut pair = (a, b);
    loop {
        match pair {
            (Value::String(x), Value::String(y)) if x == y => {}
            (Value::Integer(x), Value::Integer(y)) if x == y => {}
            (Value::Float(x), Value::Float(y)) => {
                let same = if exact_float_bits {
                    x.to_bits() == y.to_bits()
                } else {
                    x == y
                };
                if !same {
                    return false;
                }
            }
            (Value::Bool(x), Value::Bool(y)) if x == y => {}
            (Value::Datetime(x), Value::Datetime(y)) if x == y => {}
            (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                stack.extend(x.iter().zip(y.iter()));
            }
            (Value::Table(x), Value::Table(y)) if x.len() == y.len() => {
                for ((kx, vx), (ky, vy)) in x.iter().zip(y.iter()) {
                    if kx != ky {
                        return false;
                    }
                    stack.push((vx, vy));
                }
            }
            _ => return false,
        }
        let Some(next) = stack.pop() else {
            return true;
        };
        pair = next;
    }
}

/// Bit-exact structural equality used by [`crate::DocumentMut`] to skip no-op edits.
pub(crate) fn values_identical(a: &Value, b: &Value) -> bool {
    values_eq(a, b, true)
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        values_eq(self, other, false)
    }
}

impl Clone for Value {
    fn clone(&self) -> Self {
        enum Frame<'a> {
            Array {
                iter: core::slice::Iter<'a, Value>,
                items: Vec<Value>,
            },
            Table {
                iter: core::slice::Iter<'a, (String, Value)>,
                entries: Vec<(String, Value)>,
                key: &'a str,
            },
        }

        let mut stack: Vec<Frame<'_>> = Vec::new();
        let mut current = self;
        loop {
            let mut produced = match current {
                Self::String(s) => Self::String(s.clone()),
                Self::Integer(v) => Self::Integer(*v),
                Self::Float(v) => Self::Float(*v),
                Self::Bool(v) => Self::Bool(*v),
                Self::Datetime(v) => Self::Datetime(*v),
                Self::Array(items) => {
                    let mut iter = items.iter();
                    if let Some(first) = iter.next() {
                        stack.push(Frame::Array {
                            iter,
                            items: Vec::with_capacity(items.len()),
                        });
                        current = first;
                        continue;
                    }
                    Self::Array(Vec::new())
                }
                Self::Table(entries) => {
                    let mut iter = entries.iter();
                    if let Some((key, first)) = iter.next() {
                        stack.push(Frame::Table {
                            iter,
                            entries: Vec::with_capacity(entries.len()),
                            key: key.as_str(),
                        });
                        current = first;
                        continue;
                    }
                    Self::Table(Vec::new())
                }
            };

            loop {
                let Some(top) = stack.last_mut() else {
                    return produced;
                };
                match top {
                    Frame::Array { iter, items } => {
                        items.push(produced);
                        if let Some(next) = iter.next() {
                            current = next;
                            break;
                        }
                        match stack.pop() {
                            Some(Frame::Array { items, .. }) => produced = Self::Array(items),
                            _ => unreachable!(),
                        }
                    }
                    Frame::Table { iter, entries, key } => {
                        entries.push(((*key).to_string(), produced));
                        if let Some((next_key, next)) = iter.next() {
                            *key = next_key.as_str();
                            current = next;
                            break;
                        }
                        match stack.pop() {
                            Some(Frame::Table { entries, .. }) => produced = Self::Table(entries),
                            _ => unreachable!(),
                        }
                    }
                }
            }
        }
    }
}

fn write_debug_indent(f: &mut fmt::Formatter<'_>, depth: usize) -> fmt::Result {
    for _ in 0..depth {
        f.write_str("    ")?;
    }
    Ok(())
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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

        let pretty = f.alternate();
        let mut stack: Vec<Frame<'_>> = Vec::new();
        let mut current = Some(self);
        loop {
            if let Some(value) = current.take() {
                match value {
                    Self::String(s) => write!(f, "String({s:?})")?,
                    Self::Integer(v) => write!(f, "Integer({v:?})")?,
                    Self::Float(v) => write!(f, "Float({v:?})")?,
                    Self::Bool(v) => write!(f, "Bool({v:?})")?,
                    Self::Datetime(v) => write!(f, "Datetime({v:?})")?,
                    Self::Array(items) if items.is_empty() => f.write_str("Array([])")?,
                    Self::Array(items) => {
                        f.write_str(if pretty { "Array([\n" } else { "Array([" })?;
                        stack.push(Frame::Array {
                            iter: items.iter(),
                            first: true,
                        });
                    }
                    Self::Table(entries) if entries.is_empty() => f.write_str("Table([])")?,
                    Self::Table(entries) => {
                        f.write_str(if pretty { "Table([\n" } else { "Table([" })?;
                        stack.push(Frame::Table {
                            iter: entries.iter(),
                            first: true,
                        });
                    }
                }
                continue;
            }
            let depth = stack.len();
            match stack.last_mut() {
                None => return Ok(()),
                Some(Frame::Array { iter, first }) => {
                    if let Some(next) = iter.next() {
                        if *first {
                            *first = false;
                        } else {
                            f.write_str(if pretty { ",\n" } else { ", " })?;
                        }
                        if pretty {
                            write_debug_indent(f, depth)?;
                        }
                        current = Some(next);
                    } else {
                        stack.pop();
                        if pretty {
                            f.write_str(",\n")?;
                            write_debug_indent(f, depth - 1)?;
                        }
                        f.write_str("])")?;
                    }
                }
                Some(Frame::Table { iter, first }) => {
                    if let Some((key, next)) = iter.next() {
                        if *first {
                            *first = false;
                        } else {
                            f.write_str(if pretty { "),\n" } else { "), " })?;
                        }
                        if pretty {
                            write_debug_indent(f, depth)?;
                        }
                        write!(f, "({key:?}, ")?;
                        current = Some(next);
                    } else {
                        stack.pop();
                        if pretty {
                            f.write_str("),\n")?;
                            write_debug_indent(f, depth - 1)?;
                            f.write_str("])")?;
                        } else {
                            f.write_str(")])")?;
                        }
                    }
                }
            }
        }
    }
}
