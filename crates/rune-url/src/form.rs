//! Parser and serializer for `application/x-www-form-urlencoded` (WHATWG URL §5).

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;
use core::borrow::Borrow;
use core::str;

use crate::percent::{
    decode_hex_pair, find_byte, find_either, find_form_encoded, percent_encode_byte,
    vec_to_utf8_lossy,
};

/// Iterator yielding `application/x-www-form-urlencoded`-encoded string chunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByteSerialize<'a> {
    bytes: &'a [u8],
}

impl<'a> Iterator for ByteSerialize<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let &first = self.bytes.first()?;
        let end = find_form_encoded(self.bytes);
        if end == 0 {
            self.bytes = &self.bytes[1..];
            return Some(if first == b' ' {
                "+"
            } else {
                percent_encode_byte(first)
            });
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

/// Returns the extra bytes added when form-encoding `bytes` (`2` per `%XX` byte; `0` for ` `).
#[inline]
fn form_encoded_extra_len(mut bytes: &[u8]) -> usize {
    let mut extra = 0usize;
    while !bytes.is_empty() {
        let skip = find_form_encoded(bytes);
        if skip == bytes.len() {
            break;
        }
        if bytes[skip] != b' ' {
            extra = extra.saturating_add(2);
        }
        bytes = &bytes[skip + 1..];
    }
    extra
}

/// Appends form-encoded `input` starting after its already-scanned clean ASCII prefix `..first`.
fn append_encoded_from(target: &mut String, input: &str, first: usize) {
    let bytes = input.as_bytes();
    if first == bytes.len() {
        target.push_str(input);
        return;
    }
    if first > 0 {
        target.push_str(&input[..first]);
    }
    let mut pos = first;
    while pos < bytes.len() {
        let byte = bytes[pos];
        target.push_str(if byte == b' ' {
            "+"
        } else {
            percent_encode_byte(byte)
        });
        pos += 1;
        let skip = find_form_encoded(&bytes[pos..]);
        if skip > 0 {
            target.push_str(&input[pos..pos + skip]);
            pos += skip;
        }
    }
}

/// Fuses `+` -> ` ` substitution, `%XX` decoding, and UTF-8 conversion into a single `Vec`
/// allocation on valid UTF-8 hits, borrowing `input` directly when no effective escape exists.
fn decode_component(input: &[u8]) -> Cow<'_, str> {
    let mut scan = 0;
    let (first, first_byte, next_cursor) = loop {
        let Some(off) = find_either(&input[scan..], b'+', b'%') else {
            return String::from_utf8_lossy(input);
        };
        let pos = scan + off;
        if input[pos] == b'+' {
            break (pos, b' ', pos + 1);
        }
        if pos + 2 < input.len()
            && let Some(decoded) = decode_hex_pair(input[pos + 1], input[pos + 2])
        {
            break (pos, decoded, pos + 3);
        }
        scan = pos + 1;
    };
    let mut out = Vec::with_capacity(input.len() - (next_cursor - first - 1));
    out.extend_from_slice(&input[..first]);
    out.push(first_byte);
    let mut cursor = next_cursor;
    while let Some(off) = find_either(&input[cursor..], b'+', b'%') {
        let pos = cursor + off;
        out.extend_from_slice(&input[cursor..pos]);
        if input[pos] == b'+' {
            out.push(b' ');
            cursor = pos + 1;
        } else if pos + 2 < input.len()
            && let Some(decoded) = decode_hex_pair(input[pos + 1], input[pos + 2])
        {
            out.push(decoded);
            cursor = pos + 3;
        } else {
            out.push(b'%');
            cursor = pos + 1;
        }
    }
    out.extend_from_slice(&input[cursor..]);
    Cow::Owned(vec_to_utf8_lossy(out))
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
            let input = self.input;
            match find_either(input, b'&', b'=') {
                Some(idx) if input[idx] == b'&' => {
                    self.input = &input[idx + 1..];
                    if idx == 0 {
                        continue;
                    }
                    return Some((decode_component(&input[..idx]), Cow::Borrowed("")));
                }
                Some(eq) => {
                    let name = &input[..eq];
                    let after_eq = &input[eq + 1..];
                    let (value, rest) = match find_byte(after_eq, b'&') {
                        Some(amp) => (&after_eq[..amp], &after_eq[amp + 1..]),
                        None => (after_eq, &after_eq[after_eq.len()..]),
                    };
                    self.input = rest;
                    return Some((decode_component(name), decode_component(value)));
                }
                None => {
                    self.input = &input[input.len()..];
                    return Some((decode_component(input), Cow::Borrowed("")));
                }
            }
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
        let sep = usize::from(out.len() > start);
        let name_bytes = name.as_bytes();
        let value_bytes = value.as_bytes();
        let name_first = find_form_encoded(name_bytes);
        let value_first = find_form_encoded(value_bytes);
        let name_extra = form_encoded_extra_len(&name_bytes[name_first..]);
        let value_extra = form_encoded_extra_len(&value_bytes[value_first..]);
        out.reserve(
            sep.saturating_add(name.len())
                .saturating_add(name_extra)
                .saturating_add(1)
                .saturating_add(value.len())
                .saturating_add(value_extra),
        );
        if sep != 0 {
            out.push('&');
        }
        append_encoded_from(out, name, name_first);
        out.push('=');
        append_encoded_from(out, value, value_first);
        self
    }

    /// Appends a bare `name` (without `=`), inserting `&` when another pair precedes it.
    pub fn append_key_only(&mut self, name: &str) -> &mut Self {
        let start = self.start_position;
        let out = self.string();
        let sep = usize::from(out.len() > start);
        let name_bytes = name.as_bytes();
        let name_first = find_form_encoded(name_bytes);
        let name_extra = form_encoded_extra_len(&name_bytes[name_first..]);
        out.reserve(sep.saturating_add(name.len()).saturating_add(name_extra));
        if sep != 0 {
            out.push('&');
        }
        append_encoded_from(out, name, name_first);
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
