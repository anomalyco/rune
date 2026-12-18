//! Zero-copy typed cursor over a parsed [`Tape`].

use alloc::string::ToString;
use alloc::vec::Vec;
use core::fmt;
use core::iter::FusedIterator;
use core::ops::Range;

use crate::tape::{
    Kind, TAG_F64, TAG_FALSE, TAG_I64, TAG_NULL, TAG_OPEN_ARRAY, TAG_OPEN_OBJECT,
    TAG_STR_BORROWED_INLINE, TAG_STR_BORROWED_WIDE, TAG_STR_ESCAPED_INLINE, TAG_STR_ESCAPED_WIDE,
    TAG_TRUE, TAG_U64, Tape,
};
use crate::value::Value;

/// Borrowed cursor pointing to a single JSON value inside a [`Tape`].
///
/// `Node` is `Copy` and borrows both the tape and the original input slice.
/// Skipping an unused array or object while iterating or indexing is `O(1)`.
#[derive(Clone, Copy)]
pub struct Node<'a> {
    tape: &'a Tape,
    input: &'a str,
    index: usize,
}

impl<'a> Node<'a> {
    #[inline]
    pub(crate) const fn new(tape: &'a Tape, input: &'a str, index: usize) -> Self {
        Self { tape, input, index }
    }

    /// Returns the JSON value [`Kind`] of this node.
    #[inline]
    #[must_use]
    pub fn kind(self) -> Kind {
        match self.tape.tag(self.index) {
            TAG_NULL => Kind::Null,
            TAG_FALSE | TAG_TRUE => Kind::Bool,
            TAG_I64 => Kind::Int,
            TAG_U64 => Kind::Uint,
            TAG_F64 => Kind::Float,
            TAG_STR_BORROWED_INLINE
            | TAG_STR_BORROWED_WIDE
            | TAG_STR_ESCAPED_INLINE
            | TAG_STR_ESCAPED_WIDE => Kind::String,
            TAG_OPEN_ARRAY => Kind::Array,
            TAG_OPEN_OBJECT => Kind::Object,
            _ => unreachable!("invalid node tape tag"),
        }
    }

    /// Returns `true` if this node is `null`.
    #[inline]
    #[must_use]
    pub fn is_null(self) -> bool {
        self.tape.tag(self.index) == TAG_NULL
    }

    /// Returns `true` if this node is a boolean.
    #[inline]
    #[must_use]
    pub fn is_bool(self) -> bool {
        matches!(self.tape.tag(self.index), TAG_FALSE | TAG_TRUE)
    }

    /// Returns `true` if this node is any JSON number (`Int`, `Uint`, or `Float`).
    #[inline]
    #[must_use]
    pub fn is_number(self) -> bool {
        matches!(self.tape.tag(self.index), TAG_I64 | TAG_U64 | TAG_F64)
    }

    /// Returns `true` if this node is a string.
    #[inline]
    #[must_use]
    pub fn is_str(self) -> bool {
        matches!(
            self.tape.tag(self.index),
            TAG_STR_BORROWED_INLINE
                | TAG_STR_BORROWED_WIDE
                | TAG_STR_ESCAPED_INLINE
                | TAG_STR_ESCAPED_WIDE
        )
    }

    /// Returns `true` if this node is a string borrowed directly from the input
    /// without escaping into the tape arena.
    #[inline]
    #[must_use]
    pub fn is_borrowed_str(self) -> bool {
        matches!(
            self.tape.tag(self.index),
            TAG_STR_BORROWED_INLINE | TAG_STR_BORROWED_WIDE
        )
    }

    /// Returns `true` if this node is an array.
    #[inline]
    #[must_use]
    pub fn is_array(self) -> bool {
        self.tape.tag(self.index) == TAG_OPEN_ARRAY
    }

    /// Returns `true` if this node is an object.
    #[inline]
    #[must_use]
    pub fn is_object(self) -> bool {
        self.tape.tag(self.index) == TAG_OPEN_OBJECT
    }

    /// Returns the boolean value if this node is a boolean.
    #[inline]
    #[must_use]
    pub fn as_bool(self) -> Option<bool> {
        match self.tape.tag(self.index) {
            TAG_FALSE => Some(false),
            TAG_TRUE => Some(true),
            _ => None,
        }
    }

    /// Returns the integer value if this node is an integer fitting in `i64`.
    #[inline]
    #[must_use]
    pub fn as_i64(self) -> Option<i64> {
        match self.tape.tag(self.index) {
            TAG_I64 => Some(self.tape.words[self.index + 1].cast_signed()),
            TAG_U64 => i64::try_from(self.tape.words[self.index + 1]).ok(),
            _ => None,
        }
    }

    /// Returns the integer value if this node is an integer fitting in `u64`.
    #[inline]
    #[must_use]
    pub fn as_u64(self) -> Option<u64> {
        match self.tape.tag(self.index) {
            TAG_U64 => Some(self.tape.words[self.index + 1]),
            TAG_I64 => u64::try_from(self.tape.words[self.index + 1].cast_signed()).ok(),
            _ => None,
        }
    }

    /// Returns the numeric value as `f64` for `Int`, `Uint`, and `Float` nodes.
    #[inline]
    #[must_use]
    pub fn as_f64(self) -> Option<f64> {
        match self.tape.tag(self.index) {
            TAG_I64 => Some(self.tape.words[self.index + 1].cast_signed() as f64),
            TAG_U64 => Some(self.tape.words[self.index + 1] as f64),
            TAG_F64 => Some(f64::from_bits(self.tape.words[self.index + 1])),
            _ => None,
        }
    }

    /// Returns the decoded string slice if this node is a string.
    #[inline]
    #[must_use]
    pub fn as_str(self) -> Option<&'a str> {
        if self.is_str() {
            Some(self.tape.str_at(self.input, self.index))
        } else {
            None
        }
    }

    /// Returns the number of elements in an array or members in an object, or
    /// `0` for scalars.
    #[inline]
    #[must_use]
    pub fn len(self) -> usize {
        match self.tape.tag(self.index) {
            TAG_OPEN_ARRAY | TAG_OPEN_OBJECT => self.tape.container_count(self.index),
            _ => 0,
        }
    }

    /// Returns `true` if `self.len() == 0`.
    #[inline]
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// Looks up `key` in an object node.
    ///
    /// Non-matching member subtrees are skipped in `O(1)`. When duplicate keys
    /// were allowed during parsing, the last matching value wins (matching
    /// `JSON.parse` and `serde_json::Value`). When duplicate rejection was
    /// enabled, lookup returns immediately on the first match.
    #[must_use]
    pub fn get(self, key: &str) -> Option<Node<'a>> {
        let mut found = None;
        for (k, v) in self.iter_object()? {
            if k == key {
                if self.tape.unique_keys {
                    return Some(v);
                }
                found = Some(v);
            }
        }
        found
    }

    /// Looks up a descendant node using an RFC 6901 JSON Pointer.
    #[must_use]
    pub fn pointer(self, pointer: &str) -> Option<Node<'a>> {
        if pointer.is_empty() {
            return Some(self);
        }
        let rest = pointer.strip_prefix('/')?;
        let mut current = self;
        for raw in rest.split('/') {
            let token = crate::pointer::decode_token(raw)?;
            current = match current.kind() {
                Kind::Object => current.get(token.as_ref())?,
                Kind::Array => current.index(crate::pointer::parse_array_index(token.as_ref())?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    /// Returns the `i`-th element of an array node, skipping preceding element
    /// subtrees in `O(1)`.
    #[must_use]
    pub fn index(self, i: usize) -> Option<Node<'a>> {
        let mut iter = self.iter_array()?;
        if i >= iter.remaining {
            return None;
        }
        iter.nth(i)
    }

    /// Returns an iterator over an array node's direct elements.
    #[inline]
    #[must_use]
    pub fn iter_array(self) -> Option<ArrayIter<'a>> {
        if self.tape.tag(self.index) != TAG_OPEN_ARRAY {
            return None;
        }
        Some(ArrayIter {
            tape: self.tape,
            input: self.input,
            cursor: self.index + 2,
            remaining: self.tape.container_count(self.index),
        })
    }

    /// Returns an iterator over an object node's direct `(key, value)` pairs in
    /// source order.
    #[inline]
    #[must_use]
    pub fn iter_object(self) -> Option<ObjectIter<'a>> {
        if self.tape.tag(self.index) != TAG_OPEN_OBJECT {
            return None;
        }
        Some(ObjectIter {
            tape: self.tape,
            input: self.input,
            cursor: self.index + 2,
            remaining: self.tape.container_count(self.index),
        })
    }

    /// Returns the half-open `u64` word range spanned by this node in the tape.
    ///
    /// For containers, the upper bound jumps straight past the matching close
    /// word in `O(1)`.
    #[inline]
    #[must_use]
    pub fn tape_span(self) -> Range<usize> {
        self.index..self.tape.next_index(self.index)
    }

    /// Materializes this node and its subtree into an owned [`Value`] using an
    /// explicit iterative stack.
    #[must_use]
    pub fn to_value(self) -> Value {
        materialize(self)
    }
}

fn materialize(root: Node<'_>) -> Value {
    enum BuildFrame<'a> {
        Array {
            iter: ArrayIter<'a>,
            items: Vec<Value>,
        },
        Object {
            iter: ObjectIter<'a>,
            entries: Vec<(alloc::string::String, Value)>,
            key: &'a str,
        },
    }

    let mut stack: Vec<BuildFrame<'_>> = Vec::new();
    let mut current = root;

    loop {
        let mut produced = match current.kind() {
            Kind::Null => Value::Null,
            Kind::Bool => Value::Bool(current.as_bool().unwrap_or(false)),
            Kind::Int => Value::Int(current.as_i64().unwrap_or(0)),
            Kind::Uint => Value::Uint(current.as_u64().unwrap_or(0)),
            Kind::Float => Value::Float(current.as_f64().unwrap_or(0.0)),
            Kind::String => Value::String(current.as_str().unwrap_or("").to_string()),
            Kind::Array => {
                let mut iter = current.iter_array().expect("array node");
                if let Some(next) = iter.next() {
                    let items = Vec::with_capacity(iter.len() + 1);
                    stack.push(BuildFrame::Array { iter, items });
                    current = next;
                    continue;
                }
                Value::Array(Vec::new())
            }
            Kind::Object => {
                let mut iter = current.iter_object().expect("object node");
                if let Some((key, next)) = iter.next() {
                    let entries = Vec::with_capacity(iter.len() + 1);
                    stack.push(BuildFrame::Object { iter, entries, key });
                    current = next;
                    continue;
                }
                Value::Object(Vec::new())
            }
        };

        loop {
            let Some(top) = stack.last_mut() else {
                return produced;
            };
            match top {
                BuildFrame::Array { iter, items } => {
                    items.push(produced);
                    if let Some(next) = iter.next() {
                        current = next;
                        break;
                    }
                    match stack.pop() {
                        Some(BuildFrame::Array { items, .. }) => produced = Value::Array(items),
                        _ => unreachable!(),
                    }
                }
                BuildFrame::Object { iter, entries, key } => {
                    entries.push(((*key).to_string(), produced));
                    if let Some((next_key, next)) = iter.next() {
                        *key = next_key;
                        current = next;
                        break;
                    }
                    match stack.pop() {
                        Some(BuildFrame::Object { entries, .. }) => {
                            produced = Value::Object(entries);
                        }
                        _ => unreachable!(),
                    }
                }
            }
        }
    }
}

impl fmt::Debug for Node<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            Kind::Null => f.write_str("Null"),
            Kind::Bool => f.debug_tuple("Bool").field(&self.as_bool()).finish(),
            Kind::Int => f.debug_tuple("Int").field(&self.as_i64()).finish(),
            Kind::Uint => f.debug_tuple("Uint").field(&self.as_u64()).finish(),
            Kind::Float => f.debug_tuple("Float").field(&self.as_f64()).finish(),
            Kind::String => f.debug_tuple("String").field(&self.as_str()).finish(),
            Kind::Array => f
                .debug_struct("Array")
                .field("len", &self.len())
                .field("span", &self.tape_span())
                .finish(),
            Kind::Object => f
                .debug_struct("Object")
                .field("len", &self.len())
                .field("span", &self.tape_span())
                .finish(),
        }
    }
}

/// Iterator over direct elements of a JSON array [`Node`].
#[derive(Clone, Copy, Debug)]
pub struct ArrayIter<'a> {
    tape: &'a Tape,
    input: &'a str,
    cursor: usize,
    remaining: usize,
}

impl<'a> Iterator for ArrayIter<'a> {
    type Item = Node<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let item_idx = self.cursor;
        self.cursor = self.tape.next_index(item_idx);
        self.remaining -= 1;
        Some(Node::new(self.tape, self.input, item_idx))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for ArrayIter<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.remaining
    }
}

impl FusedIterator for ArrayIter<'_> {}

/// Iterator over direct `(key, value)` members of a JSON object [`Node`].
#[derive(Clone, Copy, Debug)]
pub struct ObjectIter<'a> {
    tape: &'a Tape,
    input: &'a str,
    cursor: usize,
    remaining: usize,
}

impl<'a> Iterator for ObjectIter<'a> {
    type Item = (&'a str, Node<'a>);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let key = self.tape.str_at(self.input, self.cursor);
        let val_idx = self.tape.next_index(self.cursor);
        self.cursor = self.tape.next_index(val_idx);
        self.remaining -= 1;
        Some((key, Node::new(self.tape, self.input, val_idx)))
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for ObjectIter<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.remaining
    }
}

impl FusedIterator for ObjectIter<'_> {}
