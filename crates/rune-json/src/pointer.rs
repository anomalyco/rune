//! RFC 6901 JSON Pointer evaluation for [`Value`], [`crate::Node`], and [`crate::Document`].

use alloc::borrow::Cow;
use alloc::string::String;

use crate::value::Value;

/// Decodes a single RFC 6901 reference token (`~1` -> `/`, `~0` -> `~`).
///
/// Borrows `token` without allocating when it contains no `~`. Returns `None` on invalid escape
/// sequences (a trailing `~` or `~` followed by anything other than `0` or `1`).
pub(crate) fn decode_token(token: &str) -> Option<Cow<'_, str>> {
    let Some(first) = token.find('~') else {
        return Some(Cow::Borrowed(token));
    };
    let mut out = String::with_capacity(token.len());
    out.push_str(&token[..first]);
    let mut rest = &token[first..];
    while let Some(after_tilde) = rest.strip_prefix('~') {
        if let Some(tail) = after_tilde.strip_prefix('0') {
            out.push('~');
            rest = tail;
        } else if let Some(tail) = after_tilde.strip_prefix('1') {
            out.push('/');
            rest = tail;
        } else {
            return None;
        }
        if let Some(next) = rest.find('~') {
            out.push_str(&rest[..next]);
            rest = &rest[next..];
        } else {
            out.push_str(rest);
            break;
        }
    }
    Some(Cow::Owned(out))
}

/// Parses an RFC 6901 array index (`"0"` or `[1-9][0-9]*`), rejecting empty strings, `"-"` (the
/// nonexistent past-the-end element), leading zeros, signs, and `usize` overflow.
pub(crate) fn parse_array_index(token: &str) -> Option<usize> {
    let bytes = token.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') {
        return None;
    }
    if !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    token.parse::<usize>().ok()
}

impl Value {
    /// Looks up a value using an RFC 6901 JSON Pointer (for example `"/a/0/b~1c"`).
    ///
    /// - `""` returns `Some(self)`.
    /// - Non-empty pointers must start with `'/'`.
    /// - `~1` unescapes to `'/'` and `~0` unescapes to `'~'` (`~01` becomes `"~1"`); malformed
    ///   escapes return `None`.
    /// - Array indices forbid leading zeros (such as `"01"`) and reject `"-"`.
    /// - Object lookup uses last-wins semantics when duplicate keys exist.
    #[must_use]
    pub fn pointer(&self, pointer: &str) -> Option<&Self> {
        if pointer.is_empty() {
            return Some(self);
        }
        let rest = pointer.strip_prefix('/')?;
        let mut current = self;
        for raw in rest.split('/') {
            let token = decode_token(raw)?;
            current = match current {
                Self::Object(_) => current.get(token.as_ref())?,
                Self::Array(items) => items.get(parse_array_index(token.as_ref())?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    /// Looks up a mutable reference to a value using an RFC 6901 JSON Pointer.
    ///
    /// Follows the exact same resolution rules as [`Self::pointer`].
    #[must_use]
    pub fn pointer_mut(&mut self, pointer: &str) -> Option<&mut Self> {
        if pointer.is_empty() {
            return Some(self);
        }
        let rest = pointer.strip_prefix('/')?;
        let mut current = self;
        for raw in rest.split('/') {
            let token = decode_token(raw)?;
            current = match current {
                Self::Object(entries) => entries
                    .iter_mut()
                    .rev()
                    .find(|(k, _)| k == token.as_ref())
                    .map(|(_, v)| v)?,
                Self::Array(items) => items.get_mut(parse_array_index(token.as_ref())?)?,
                _ => return None,
            };
        }
        Some(current)
    }
}
