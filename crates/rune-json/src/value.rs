//! Owned, insertion-order-preserving JSON value type.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;
use core::ops::{Index, IndexMut};

use crate::error::JsonError;
use crate::tape::Kind;

pub(crate) static NULL: Value = Value::Null;

/// Owned JSON value preserving object member insertion order without `HashMap`
/// or `BTreeMap` overhead.
///
/// When produced by parsing:
/// - `Int` holds integers in `i64::MIN..=i64::MAX`.
/// - `Uint` holds integers in `(i64::MAX as u64 + 1)..=u64::MAX`.
/// - `Float` holds `-0`, numbers with fractional/exponent syntax, and integers
///   outside `i64::MIN..=u64::MAX` that remain finite in `f64`.
///
/// `Drop`, `Clone`, `PartialEq`, `Debug`, and `Display` are implemented
/// iteratively using an explicit heap stack so deeply nested values (when
/// `ParseOptions::max_depth` is raised) never overflow the OS call stack.
#[derive(Default)]
pub enum Value {
    /// JSON `null`.
    #[default]
    Null,
    /// JSON boolean.
    Bool(bool),
    /// Signed 64-bit integer.
    Int(i64),
    /// Unsigned 64-bit integer.
    Uint(u64),
    /// IEEE-754 `f64` number.
    Float(f64),
    /// Owned UTF-8 string.
    String(String),
    /// Ordered JSON array.
    Array(Vec<Value>),
    /// Insertion-ordered JSON object members.
    Object(Vec<(String, Value)>),
}

impl Value {
    /// Returns the JSON value [`Kind`].
    #[inline]
    #[must_use]
    pub const fn kind(&self) -> Kind {
        match self {
            Self::Null => Kind::Null,
            Self::Bool(_) => Kind::Bool,
            Self::Int(_) => Kind::Int,
            Self::Uint(_) => Kind::Uint,
            Self::Float(_) => Kind::Float,
            Self::String(_) => Kind::String,
            Self::Array(_) => Kind::Array,
            Self::Object(_) => Kind::Object,
        }
    }

    /// Returns `true` if this value is `Null`.
    #[inline]
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Returns `true` if this value is `Bool`.
    #[inline]
    #[must_use]
    pub const fn is_bool(&self) -> bool {
        matches!(self, Self::Bool(_))
    }

    /// Returns `true` if this value is `Bool`.
    ///
    /// Alias for [`Self::is_bool`].
    #[inline]
    #[must_use]
    pub const fn is_boolean(&self) -> bool {
        self.is_bool()
    }

    /// Returns `true` if this value is `Int`, `Uint`, or `Float`.
    #[inline]
    #[must_use]
    pub const fn is_number(&self) -> bool {
        matches!(self, Self::Int(_) | Self::Uint(_) | Self::Float(_))
    }

    /// Returns `true` if this value is an integer that fits in `i64`.
    #[inline]
    #[must_use]
    pub fn is_i64(&self) -> bool {
        self.as_i64().is_some()
    }

    /// Returns `true` if this value is an integer that fits in `u64`.
    #[inline]
    #[must_use]
    pub fn is_u64(&self) -> bool {
        self.as_u64().is_some()
    }

    /// Returns `true` if this value is `Float`.
    #[inline]
    #[must_use]
    pub const fn is_f64(&self) -> bool {
        matches!(self, Self::Float(_))
    }

    /// Returns `true` if this value is `String`.
    #[inline]
    #[must_use]
    pub const fn is_str(&self) -> bool {
        matches!(self, Self::String(_))
    }

    /// Returns `true` if this value is `String`.
    ///
    /// Alias for [`Self::is_str`].
    #[inline]
    #[must_use]
    pub const fn is_string(&self) -> bool {
        self.is_str()
    }

    /// Returns `true` if this value is `Array`.
    #[inline]
    #[must_use]
    pub const fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }

    /// Returns `true` if this value is `Object`.
    #[inline]
    #[must_use]
    pub const fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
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

    /// Returns the integer payload if it fits in `i64`.
    #[inline]
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::Int(v) => Some(v),
            Self::Uint(v) => i64::try_from(v).ok(),
            _ => None,
        }
    }

    /// Returns the integer payload if it fits in `u64`.
    #[inline]
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Self::Uint(v) => Some(v),
            Self::Int(v) => u64::try_from(v).ok(),
            _ => None,
        }
    }

    /// Returns the numeric payload as `f64` for `Int`, `Uint`, and `Float`.
    #[inline]
    #[must_use]
    pub const fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Int(v) => Some(v as f64),
            Self::Uint(v) => Some(v as f64),
            Self::Float(v) => Some(v),
            _ => None,
        }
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

    /// Consumes this value and returns its owned string if it is `String`.
    #[inline]
    #[must_use]
    pub fn into_string(mut self) -> Option<String> {
        // `Value` implements `Drop`, so swap in an empty `String` instead of moving out.
        match &mut self {
            Self::String(s) => Some(core::mem::take(s)),
            _ => None,
        }
    }

    /// Consumes this value and returns its element vector if it is `Array`.
    #[inline]
    #[must_use]
    pub fn into_array(mut self) -> Option<Vec<Value>> {
        // `Value` implements `Drop`, so swap in an empty `Vec` instead of moving out.
        match &mut self {
            Self::Array(items) => Some(core::mem::take(items)),
            _ => None,
        }
    }

    /// Consumes this value and returns its member vector if it is `Object`.
    #[inline]
    #[must_use]
    pub fn into_object(mut self) -> Option<Vec<(String, Value)>> {
        // `Value` implements `Drop`, so swap in an empty `Vec` instead of moving out.
        match &mut self {
            Self::Object(entries) => Some(core::mem::take(entries)),
            _ => None,
        }
    }

    /// Returns the member slice if this value is `Object`.
    #[inline]
    #[must_use]
    pub fn as_object(&self) -> Option<&[(String, Value)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    /// Returns the mutable member vector if this value is `Object`.
    #[inline]
    #[must_use]
    pub fn as_object_mut(&mut self) -> Option<&mut Vec<(String, Value)>> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    /// Returns the number of elements in an `Array` or members in an `Object`,
    /// or `0` for scalars.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Array(items) => items.len(),
            Self::Object(entries) => entries.len(),
            _ => 0,
        }
    }

    /// Returns `true` if `self.len() == 0`.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Looks up `key` in an `Object` via reverse linear scan (last matching key wins).
    /// For repeated lookups or bulk inserts, use [`crate::ObjectIndex`], [`crate::Object`], or
    /// [`Self::extend_object`].
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        let entries = self.as_object()?;
        entries.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Looks up `key` mutably in an `Object` (last matching key wins).
    #[must_use]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        let entries = self.as_object_mut()?;
        entries
            .iter_mut()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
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

    /// Takes the value out of `self`, leaving [`Value::Null`] in its place.
    #[inline]
    pub fn take(&mut self) -> Self {
        core::mem::replace(self, Self::Null)
    }

    /// Removes all entries matching `key` from an `Object` in a single pass
    /// (preserving the relative order of remaining entries) and returns the
    /// last matching value, or `None` if `key` is absent or `self` is not an
    /// `Object`.
    pub fn remove(&mut self, key: &str) -> Option<Self> {
        let entries = self.as_object_mut()?;
        let mut removed = None;
        entries.retain_mut(|entry| {
            if entry.0 == key {
                removed = Some(entry.1.take());
                false
            } else {
                true
            }
        });
        removed
    }

    /// Serializes this value to a pretty-printed JSON [`String`] (two-space indent).
    ///
    /// Delegates to [`crate::to_string_pretty`], returning
    /// [`JsonErrorKind::NonFiniteFloat`](crate::JsonErrorKind::NonFiniteFloat)
    /// when the value contains `NaN`, `+inf`, or `-inf`.
    #[inline]
    pub fn to_string_pretty(&self) -> Result<String, JsonError> {
        crate::writer::to_string_pretty(self)
    }
}

impl Index<&str> for Value {
    type Output = Value;

    #[inline]
    fn index(&self, key: &str) -> &Self::Output {
        self.get(key).unwrap_or(&NULL)
    }
}

impl Index<usize> for Value {
    type Output = Value;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        self.as_array()
            .and_then(|items| items.get(index))
            .unwrap_or(&NULL)
    }
}

impl IndexMut<&str> for Value {
    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn index_mut(&mut self, key: &str) -> &mut Self::Output {
        if matches!(self, Self::Null) {
            *self = Self::Object(Vec::new());
        }
        match self {
            Self::Object(entries) => {
                let pos = match entries.iter().rposition(|(k, _)| k == key) {
                    Some(pos) => pos,
                    None => {
                        entries.push((String::from(key), Self::Null));
                        entries.len() - 1
                    }
                };
                &mut entries[pos].1
            }
            other => panic_index_str(other.kind(), key),
        }
    }
}

impl IndexMut<usize> for Value {
    #[inline]
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        match self {
            Self::Array(items) => &mut items[index],
            other => panic_index_usize(other.kind(), index),
        }
    }
}

const fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Null => "null",
        Kind::Bool => "bool",
        Kind::Int | Kind::Uint | Kind::Float => "number",
        Kind::String => "string",
        Kind::Array => "array",
        Kind::Object => "object",
    }
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn panic_index_str(kind: Kind, key: &str) -> ! {
    panic!("cannot access key {key:?} in JSON {}", kind_name(kind));
}

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn panic_index_usize(kind: Kind, index: usize) -> ! {
    panic!("cannot access index {index} in JSON {}", kind_name(kind));
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i32> for Value {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<u32> for Value {
    fn from(v: u32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<u64> for Value {
    fn from(v: u64) -> Self {
        if let Ok(signed) = i64::try_from(v) {
            Self::Int(signed)
        } else {
            Self::Uint(v)
        }
    }
}

impl From<usize> for Value {
    fn from(v: usize) -> Self {
        Self::from(v as u64)
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::String(v.to_string())
    }
}

impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Null, Into::into)
    }
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Self {
        Self::Array(v.into_iter().map(Into::into).collect())
    }
}

impl From<Vec<(String, Value)>> for Value {
    fn from(v: Vec<(String, Value)>) -> Self {
        Self::Object(v)
    }
}

fn has_non_empty_children(value: &Value) -> bool {
    match value {
        Value::Array(items) => !items.is_empty(),
        Value::Object(entries) => !entries.is_empty(),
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
        Value::Object(entries) => {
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

/// Iterative structural equality for [`Value`].
///
/// Non-negative `Int(i)` and `Uint(u)` compare equal when `u64::try_from(i) == Ok(u)`. `Float`
/// uses IEEE-754 equality (`-0.0 == 0.0`, `NaN != NaN`) and never equals `Int` or `Uint`.
/// `Object` compares member `(key, value)` pairs positionally in insertion order (preserving
/// sensitivity to key order and duplicate keys).
impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = Vec::new();
        let mut pair = (self, other);
        loop {
            match pair {
                (Self::Null, Self::Null) => {}
                (Self::Bool(a), Self::Bool(b)) if a == b => {}
                (Self::Int(a), Self::Int(b)) if a == b => {}
                (Self::Uint(a), Self::Uint(b)) if a == b => {}
                (Self::Int(a), Self::Uint(b)) if u64::try_from(*a) == Ok(*b) => {}
                (Self::Uint(a), Self::Int(b)) if u64::try_from(*b) == Ok(*a) => {}
                (Self::Float(a), Self::Float(b)) if a == b => {}
                (Self::String(a), Self::String(b)) if a == b => {}
                (Self::Array(a), Self::Array(b)) if a.len() == b.len() => {
                    stack.extend(a.iter().zip(b.iter()));
                }
                (Self::Object(a), Self::Object(b)) if a.len() == b.len() => {
                    for ((ka, va), (kb, vb)) in a.iter().zip(b.iter()) {
                        if ka != kb {
                            return false;
                        }
                        stack.push((va, vb));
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
}

impl Clone for Value {
    fn clone(&self) -> Self {
        enum Frame<'a> {
            Array {
                iter: core::slice::Iter<'a, Value>,
                items: Vec<Value>,
            },
            Object {
                iter: core::slice::Iter<'a, (String, Value)>,
                entries: Vec<(String, Value)>,
                key: &'a str,
            },
        }

        let mut stack: Vec<Frame<'_>> = Vec::new();
        let mut current = self;
        loop {
            let mut produced = match current {
                Self::Null => Self::Null,
                Self::Bool(v) => Self::Bool(*v),
                Self::Int(v) => Self::Int(*v),
                Self::Uint(v) => Self::Uint(*v),
                Self::Float(v) => Self::Float(*v),
                Self::String(s) => Self::String(s.clone()),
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
                Self::Object(entries) => {
                    let mut iter = entries.iter();
                    if let Some((key, first)) = iter.next() {
                        stack.push(Frame::Object {
                            iter,
                            entries: Vec::with_capacity(entries.len()),
                            key: key.as_str(),
                        });
                        current = first;
                        continue;
                    }
                    Self::Object(Vec::new())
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
                    Frame::Object { iter, entries, key } => {
                        entries.push(((*key).to_string(), produced));
                        if let Some((next_key, next)) = iter.next() {
                            *key = next_key.as_str();
                            current = next;
                            break;
                        }
                        match stack.pop() {
                            Some(Frame::Object { entries, .. }) => {
                                produced = Self::Object(entries);
                            }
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
            Object {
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
                    Self::Null => f.write_str("Null")?,
                    Self::Bool(v) => write!(f, "Bool({v:?})")?,
                    Self::Int(v) => write!(f, "Int({v:?})")?,
                    Self::Uint(v) => write!(f, "Uint({v:?})")?,
                    Self::Float(v) => write!(f, "Float({v:?})")?,
                    Self::String(s) => write!(f, "String({s:?})")?,
                    Self::Array(items) if items.is_empty() => f.write_str("Array([])")?,
                    Self::Array(items) => {
                        f.write_str(if pretty { "Array([\n" } else { "Array([" })?;
                        stack.push(Frame::Array {
                            iter: items.iter(),
                            first: true,
                        });
                    }
                    Self::Object(entries) if entries.is_empty() => f.write_str("Object([])")?,
                    Self::Object(entries) => {
                        f.write_str(if pretty { "Object([\n" } else { "Object([" })?;
                        stack.push(Frame::Object {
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
                        if !*first {
                            f.write_str(if pretty { ",\n" } else { ", " })?;
                        } else {
                            *first = false;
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
                Some(Frame::Object { iter, first }) => {
                    if let Some((key, next)) = iter.next() {
                        if !*first {
                            f.write_str(if pretty { "),\n" } else { "), " })?;
                        } else {
                            *first = false;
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
