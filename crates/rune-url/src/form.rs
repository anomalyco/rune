//! Parser and serializer for `application/x-www-form-urlencoded` (WHATWG URL §5).

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::borrow::Borrow;
use core::str;

use crate::percent::{percent_decode, percent_encode_byte};

/// Returns `true` if `byte` is serialized verbatim in `application/x-www-form-urlencoded`.
#[inline]
const fn is_form_unencoded(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'*' | b'-' | b'.' | b'_')
}

/// Iterator yielding `application/x-www-form-urlencoded`-encoded string chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByteSerialize<'a> {
    bytes: &'a [u8],
}

impl<'a> Iterator for ByteSerialize<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let &first = self.bytes.first()?;
        if first == b' ' {
            self.bytes = &self.bytes[1..];
            return Some("+");
        }
        if !is_form_unencoded(first) {
            self.bytes = &self.bytes[1..];
            return Some(percent_encode_byte(first));
        }
        let mut end = 1;
        while end < self.bytes.len() && is_form_unencoded(self.bytes[end]) {
            end += 1;
        }
        let (head, tail) = self.bytes.split_at(end);
        self.bytes = tail;
        Some(str::from_utf8(head).expect("unencoded form bytes are strictly ASCII"))
    }
}

/// Encodes raw bytes using the WHATWG `application/x-www-form-urlencoded` byte serializer.
#[inline]
#[must_use]
pub fn byte_serialize(input: &[u8]) -> ByteSerialize<'_> {
    ByteSerialize { bytes: input }
}

fn append_encoded(target: &mut String, input: &str) {
    for chunk in byte_serialize(input.as_bytes()) {
        target.push_str(chunk);
    }
}

fn decode_component(input: &[u8]) -> Cow<'_, str> {
    if !input.contains(&b'+') {
        return percent_decode(input).decode_utf8_lossy();
    }
    let replaced: Vec<u8> = input
        .iter()
        .map(|&b| if b == b'+' { b' ' } else { b })
        .collect();
    Cow::Owned(percent_decode(&replaced).decode_utf8_lossy().into_owned())
}

/// Parses an `application/x-www-form-urlencoded` byte slice into `(name, value)` pairs.
#[inline]
#[must_use]
pub fn parse(input: &[u8]) -> Parse<'_> {
    Parse { input }
}

/// Iterator over `(name, value)` pairs returned by [`parse`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parse<'a> {
    input: &'a [u8],
}

impl<'a> Parse<'a> {
    /// Adapts this iterator to yield owned `(String, String)` pairs.
    #[inline]
    #[must_use]
    pub fn into_owned(self) -> ParseIntoOwned<'a> {
        ParseIntoOwned { inner: self }
    }
}

impl<'a> Iterator for Parse<'a> {
    type Item = (Cow<'a, str>, Cow<'a, str>);

    fn next(&mut self) -> Option<Self::Item> {
        while !self.input.is_empty() {
            let (sequence, rest) = match self.input.iter().position(|&b| b == b'&') {
                Some(idx) => (&self.input[..idx], &self.input[idx + 1..]),
                None => (self.input, &self.input[self.input.len()..]),
            };
            self.input = rest;
            if sequence.is_empty() {
                continue;
            }
            let (name, value) = match sequence.iter().position(|&b| b == b'=') {
                Some(idx) => (&sequence[..idx], &sequence[idx + 1..]),
                None => (sequence, &sequence[sequence.len()..]),
            };
            return Some((decode_component(name), decode_component(value)));
        }
        None
    }
}

/// Owned-string adapter returned by [`Parse::into_owned`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseIntoOwned<'a> {
    inner: Parse<'a>,
}

impl Iterator for ParseIntoOwned<'_> {
    type Item = (String, String);

    fn next(&mut self) -> Option<Self::Item> {
        self.inner
            .next()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
    }
}

/// Output buffer accepted by [`Serializer`].
pub trait Target {
    /// Value returned by [`Serializer::finish`].
    type Finished;

    /// Returns mutable access to the underlying encoded query buffer.
    fn as_mut_string(&mut self) -> &mut String;

    /// Consumes the target and returns the finished value.
    fn finish(self) -> Self::Finished;
}

impl Target for String {
    type Finished = String;

    #[inline]
    fn as_mut_string(&mut self) -> &mut String {
        self
    }

    #[inline]
    fn finish(self) -> String {
        self
    }
}

impl<'a> Target for &'a mut String {
    type Finished = &'a mut String;

    #[inline]
    fn as_mut_string(&mut self) -> &mut String {
        self
    }

    #[inline]
    fn finish(self) -> &'a mut String {
        self
    }
}

/// Incremental `application/x-www-form-urlencoded` serializer.
#[derive(Debug)]
pub struct Serializer<T: Target> {
    target: Option<T>,
    start_position: usize,
}

impl<T: Target> Serializer<T> {
    /// Creates a new serializer writing into `target`, preserving any bytes already present.
    #[inline]
    #[must_use]
    pub fn new(target: T) -> Self {
        Self::for_suffix(target, 0)
    }

    /// Creates a serializer whose query segment begins at byte index `start_position`.
    ///
    /// # Panics
    ///
    /// Panics if `start_position` exceeds the target's byte length or does not lie on a UTF-8
    /// character boundary.
    #[inline]
    #[must_use]
    pub fn for_suffix(mut target: T, start_position: usize) -> Self {
        let s = target.as_mut_string();
        assert!(
            start_position <= s.len() && s.is_char_boundary(start_position),
            "start_position out of bounds or not on a UTF-8 char boundary"
        );
        Self {
            target: Some(target),
            start_position,
        }
    }

    /// Clears all pairs starting at `start_position`.
    pub fn clear(&mut self) -> &mut Self {
        let start = self.start_position;
        self.string().truncate(start);
        self
    }

    /// Appends a `name=value` pair, inserting `&` when another pair precedes it.
    pub fn append_pair(&mut self, name: &str, value: &str) -> &mut Self {
        let start = self.start_position;
        let out = self.string();
        if out.len() > start {
            out.push('&');
        }
        append_encoded(out, name);
        out.push('=');
        append_encoded(out, value);
        self
    }

    /// Appends a bare `name` (without `=`), inserting `&` when another pair precedes it.
    pub fn append_key_only(&mut self, name: &str) -> &mut Self {
        let start = self.start_position;
        let out = self.string();
        if out.len() > start {
            out.push('&');
        }
        append_encoded(out, name);
        self
    }

    /// Appends every `(name, value)` pair produced by `iter`.
    pub fn extend_pairs<I, K, V>(&mut self, iter: I) -> &mut Self
    where
        I: IntoIterator,
        I::Item: Borrow<(K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        for pair in iter {
            let (k, v) = pair.borrow();
            self.append_pair(k.as_ref(), v.as_ref());
        }
        self
    }

    /// Appends every bare key produced by `iter`.
    pub fn extend_keys_only<I, K>(&mut self, iter: I) -> &mut Self
    where
        I: IntoIterator,
        I::Item: Borrow<K>,
        K: AsRef<str>,
    {
        for key in iter {
            self.append_key_only(key.borrow().as_ref());
        }
        self
    }

    /// Finishes serialization and returns the underlying target's finished value.
    pub fn finish(&mut self) -> T::Finished {
        self.target
            .take()
            .expect("form::Serializer::finish called more than once")
            .finish()
    }

    #[inline]
    fn string(&mut self) -> &mut String {
        self.target
            .as_mut()
            .expect("form::Serializer used after finish")
            .as_mut_string()
    }
}

/// Convenience helper returning an owned `application/x-www-form-urlencoded` string for `pairs`.
#[must_use]
pub fn encode_pairs<I, K, V>(pairs: I) -> String
where
    I: IntoIterator,
    I::Item: Borrow<(K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut ser = Serializer::new(String::new());
    ser.extend_pairs(pairs);
    ser.finish()
}
