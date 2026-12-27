//! Validated D-Bus object paths, type signatures, and alignment/nesting rules.

use std::fmt;
use std::ops::Deref;

use crate::error::{Error, Result};

/// Maximum byte length of a D-Bus signature (excluding trailing NUL).
pub const MAX_SIGNATURE_LEN: usize = 255;

/// Maximum container nesting depth permitted by the wire codec.
pub const MAX_DEPTH: usize = 64;

/// Maximum D-Bus name length (bus name, interface name, member name).
const MAX_NAME_LEN: usize = 255;

/// Validated owned D-Bus object path (e.g. `"/org/a11y/atspi/accessible/root"`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectPath(String);

impl ObjectPath {
    /// Validates and constructs an [`ObjectPath`].
    pub fn new(path: impl Into<String>) -> Result<Self> {
        let path = path.into();
        validate_object_path(&path)?;
        Ok(Self(path))
    }

    /// Constructs an [`ObjectPath`] from a static string literal (debug-asserted valid).
    pub fn from_static(path: &'static str) -> Self {
        debug_assert!(validate_object_path(path).is_ok(), "invalid static D-Bus object path: {path}");
        Self(path.to_owned())
    }

    /// Constructs an [`ObjectPath`] from a string already known to be valid.
    pub fn from_string_unchecked(path: String) -> Self {
        debug_assert!(validate_object_path(&path).is_ok(), "invalid D-Bus object path: {path}");
        Self(path)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }

    /// Moves the path out, leaving an empty placeholder solely for an
    /// immediately-dropped `Value::ObjectPath` slot.
    pub(crate) fn take_for_drop(&mut self) -> Self {
        Self(std::mem::take(&mut self.0))
    }
}

impl Deref for ObjectPath {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for ObjectPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ObjectPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl PartialEq<str> for ObjectPath {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for ObjectPath {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl TryFrom<String> for ObjectPath {
    type Error = Error;
    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl TryFrom<&str> for ObjectPath {
    type Error = Error;
    fn try_from(value: &str) -> Result<Self> {
        Self::new(value)
    }
}

impl From<ObjectPath> for String {
    fn from(value: ObjectPath) -> Self {
        value.0
    }
}

/// Validates a D-Bus object path per the D-Bus specification.
pub fn validate_object_path(path: &str) -> Result<()> {
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes[0] != b'/' {
        return Err(Error::Protocol(format!("invalid D-Bus object path: {path:?}")));
    }
    if bytes.len() == 1 {
        return Ok(());
    }
    if *bytes.last().unwrap() == b'/' {
        return Err(Error::Protocol(format!("trailing slash in D-Bus object path: {path:?}")));
    }
    let mut prev_slash = false;
    for &b in bytes {
        if b == b'/' {
            if prev_slash {
                return Err(Error::Protocol(format!("empty segment in D-Bus object path: {path:?}")));
            }
            prev_slash = true;
        } else if b.is_ascii_alphanumeric() || b == b'_' {
            prev_slash = false;
        } else {
            return Err(Error::Protocol(format!("invalid character in D-Bus object path: {path:?}")));
        }
    }
    Ok(())
}

/// Validated owned D-Bus type signature (0..=255 ASCII bytes of complete types).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Signature(String);

impl Signature {
    /// Empty signature `""` (valid for empty message bodies).
    pub const fn empty() -> Self {
        Self(String::new())
    }

    /// Validates and constructs a [`Signature`] containing zero or more complete types.
    pub fn new(sig: impl Into<String>) -> Result<Self> {
        let sig = sig.into();
        validate_signature(&sig)?;
        Ok(Self(sig))
    }

    /// Validates and constructs a [`Signature`] containing exactly one complete type.
    pub fn new_single(sig: impl Into<String>) -> Result<Self> {
        let sig = sig.into();
        validate_single_complete_type(&sig)?;
        Ok(Self(sig))
    }

    /// Constructs a [`Signature`] from a static string literal (debug-asserted valid).
    pub fn from_static(sig: &'static str) -> Self {
        debug_assert!(validate_signature(sig).is_ok(), "invalid static D-Bus signature: {sig}");
        Self(sig.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns the wire alignment (1, 2, 4, or 8) of the first complete type in this signature.
    pub fn alignment(&self) -> usize {
        self.0
            .as_bytes()
            .first()
            .and_then(|&b| type_alignment(b).ok())
            .unwrap_or(1)
    }

    /// Iterates over each top-level complete type slice in this signature.
    pub fn complete_types(&self) -> CompleteTypes<'_> {
        CompleteTypes { rest: &self.0 }
    }
}

impl Deref for Signature {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Signature {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl PartialEq<str> for Signature {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for Signature {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl TryFrom<String> for Signature {
    type Error = Error;
    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl TryFrom<&str> for Signature {
    type Error = Error;
    fn try_from(value: &str) -> Result<Self> {
        Self::new(value)
    }
}

/// Iterator over top-level complete D-Bus types in a validated signature string.
pub struct CompleteTypes<'a> {
    rest: &'a str,
}

impl<'a> Iterator for CompleteTypes<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let end = parse_complete_type(self.rest.as_bytes(), 0, 0).ok()?;
        let (head, tail) = self.rest.split_at(end);
        self.rest = tail;
        Some(head)
    }
}

/// Returns `true` if `b` is a D-Bus basic type code (valid as a dict entry key).
pub const fn is_basic_type(b: u8) -> bool {
    matches!(
        b,
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g' | b'h'
    )
}

/// Returns the wire alignment (1, 2, 4, or 8) for a D-Bus type starting with `first_byte`.
pub fn type_alignment(first_byte: u8) -> Result<usize> {
    match first_byte {
        b'y' | b'g' | b'v' => Ok(1),
        b'n' | b'q' => Ok(2),
        b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => Ok(4),
        b'x' | b't' | b'd' | b'(' | b'{' => Ok(8),
        other => Err(Error::Protocol(format!("invalid D-Bus type byte: 0x{other:02x}"))),
    }
}

/// Validates a full D-Bus signature (zero or more complete types, length <= 255, depth <= 64).
pub fn validate_signature(sig: &str) -> Result<()> {
    let bytes = sig.as_bytes();
    if bytes.len() > MAX_SIGNATURE_LEN {
        return Err(Error::Protocol(format!("D-Bus signature exceeds {MAX_SIGNATURE_LEN} bytes")));
    }
    let mut pos = 0;
    while pos < bytes.len() {
        pos = parse_complete_type(bytes, pos, 0)?;
    }
    Ok(())
}

/// Validates that `sig` contains exactly one single complete D-Bus type.
pub fn validate_single_complete_type(sig: &str) -> Result<()> {
    let bytes = sig.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SIGNATURE_LEN {
        return Err(Error::Protocol(format!("invalid single D-Bus signature: {sig:?}")));
    }
    let end = parse_complete_type(bytes, 0, 0)?;
    if end != bytes.len() {
        return Err(Error::Protocol(format!(
            "expected single complete D-Bus type, got {sig:?}"
        )));
    }
    Ok(())
}

/// Parses one complete type starting at `pos`, returning the byte offset immediately after it.
pub(crate) fn parse_complete_type(bytes: &[u8], pos: usize, depth: usize) -> Result<usize> {
    if depth > MAX_DEPTH {
        return Err(Error::Protocol("D-Bus signature exceeds maximum nesting depth".into()));
    }
    let &b = bytes
        .get(pos)
        .ok_or_else(|| Error::Protocol("unexpected end of D-Bus signature".into()))?;
    if is_basic_type(b) || b == b'v' {
        return Ok(pos + 1);
    }
    match b {
        b'a' => {
            if bytes.get(pos + 1) == Some(&b'{') {
                parse_dict_entry(bytes, pos + 1, depth + 1)
            } else {
                parse_complete_type(bytes, pos + 1, depth + 1)
            }
        }
        b'(' => {
            let mut cur = pos + 1;
            if bytes.get(cur) == Some(&b')') {
                return Err(Error::Protocol("empty struct `()` is invalid in D-Bus".into()));
            }
            while cur < bytes.len() && bytes[cur] != b')' {
                cur = parse_complete_type(bytes, cur, depth + 1)?;
            }
            if bytes.get(cur) != Some(&b')') {
                return Err(Error::Protocol("unterminated struct in D-Bus signature".into()));
            }
            Ok(cur + 1)
        }
        b'{' => Err(Error::Protocol("dict entry `{...}` only allowed inside an array `a{...}`".into())),
        other => Err(Error::Protocol(format!("unexpected D-Bus signature byte: 0x{other:02x}"))),
    }
}

fn parse_dict_entry(bytes: &[u8], pos: usize, depth: usize) -> Result<usize> {
    if depth > MAX_DEPTH {
        return Err(Error::Protocol("D-Bus dict entry exceeds maximum nesting depth".into()));
    }
    let key = *bytes
        .get(pos + 1)
        .ok_or_else(|| Error::Protocol("unterminated dict entry in D-Bus signature".into()))?;
    if !is_basic_type(key) {
        return Err(Error::Protocol("D-Bus dict entry key must be a basic type".into()));
    }
    let after_val = parse_complete_type(bytes, pos + 2, depth + 1)?;
    if bytes.get(after_val) != Some(&b'}') {
        return Err(Error::Protocol("unterminated dict entry in D-Bus signature".into()));
    }
    Ok(after_val + 1)
}

/// Validates a D-Bus member name (method or signal name).
pub fn validate_member_name(name: &str) -> Result<()> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_NAME_LEN {
        return Err(Error::Protocol(format!("invalid D-Bus member name: {name:?}")));
    }
    if bytes[0].is_ascii_digit() {
        return Err(Error::Protocol(format!("D-Bus member name starts with digit: {name:?}")));
    }
    if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
        return Err(Error::Protocol(format!("invalid char in D-Bus member name: {name:?}")));
    }
    Ok(())
}

/// Validates a D-Bus interface name (`a.b`, at least one dot).
pub fn validate_interface_name(name: &str) -> Result<()> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_NAME_LEN {
        return Err(Error::Protocol(format!("invalid D-Bus interface name: {name:?}")));
    }
    let mut parts = 0usize;
    for part in name.split('.') {
        validate_member_name(part)?;
        parts += 1;
    }
    if parts < 2 {
        return Err(Error::Protocol(format!("D-Bus interface name needs a dot: {name:?}")));
    }
    Ok(())
}