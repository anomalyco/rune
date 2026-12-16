//! HTTP header map, RFC 9110 name/value validation, and bounded header-block reader.

use std::io::{self, Read};

use crate::error::{Error, Result};

/// Default maximum size of an HTTP status line + header block, including `\r\n\r\n` (64 KiB).
pub const DEFAULT_MAX_HEADER_BYTES: usize = 64 * 1024;

/// Default maximum number of header lines permitted in a single request or response.
pub const DEFAULT_MAX_HEADERS: usize = 128;

const HEADER_READ_CHUNK: usize = 4 * 1024;

/// Returns `true` for RFC 9110 section 5.6.2 `tchar` token bytes.
pub(crate) const fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Returns `true` for RFC 9110 optional whitespace (`SP` or `HTAB`).
pub(crate) const fn is_ows(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

/// Returns `true` for bytes permitted inside an incoming RFC 9110 `field-value` or `reason-phrase`
/// (`HTAB`, `SP`, `VCHAR`, and `obs-text`).
pub(crate) const fn is_field_value_byte(b: u8) -> bool {
    b == b'\t' || (b >= 0x20 && b != 0x7F)
}

/// Strips leading and trailing `SP` and `HTAB` (RFC 9110 `OWS`) from `bytes`.
pub(crate) fn trim_ows(bytes: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end && is_ows(bytes[start]) {
        start += 1;
    }
    while end > start && is_ows(bytes[end - 1]) {
        end -= 1;
    }
    &bytes[start..end]
}

/// Validates an outgoing HTTP header name against RFC 9110 `token` (`1*tchar`).
///
/// Rejects empty names, CR/LF, NUL, whitespace, colons, delimiters, control bytes, and non-ASCII
/// bytes to prevent header injection and request smuggling.
pub fn validate_header_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(Error::InvalidHeader(
            "header name must not be empty".to_owned(),
        ));
    }
    for b in name.bytes() {
        if b == b'\r' || b == b'\n' {
            return Err(Error::InvalidHeader(
                "header name contains CR or LF".to_owned(),
            ));
        }
        if !is_tchar(b) {
            return Err(Error::InvalidHeader(format!(
                "header name contains disallowed byte 0x{b:02X}"
            )));
        }
    }
    Ok(())
}

/// Validates an outgoing HTTP header value against visible ASCII plus `SP` and `HTAB`.
///
/// Rejects CR/LF, NUL, all other ASCII control bytes, DEL (`0x7F`), and non-ASCII bytes.
pub fn validate_header_value(value: &str) -> Result<()> {
    for b in value.bytes() {
        if b == b'\r' || b == b'\n' {
            return Err(Error::InvalidHeader(
                "header value contains CR or LF".to_owned(),
            ));
        }
        if b != b'\t' && b != b' ' && !b.is_ascii_graphic() {
            return Err(Error::InvalidHeader(format!(
                "header value contains disallowed byte 0x{b:02X}"
            )));
        }
    }
    Ok(())
}

/// Ordered collection of HTTP header name/value pairs with ASCII case-insensitive lookup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers {
    entries: Vec<(String, String)>,
}

/// Iterator over all header values matching a given ASCII case-insensitive name.
#[derive(Clone, Debug)]
pub struct GetAll<'a> {
    iter: std::slice::Iter<'a, (String, String)>,
    name: &'a str,
}

impl<'a> Iterator for GetAll<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        self.iter
            .find(|(k, _)| k.eq_ignore_ascii_case(self.name))
            .map(|(_, v)| v.as_str())
    }
}

impl Headers {
    /// Creates an empty header list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty header list pre-allocated for `capacity` entries.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Vec::with_capacity(capacity),
        }
    }

    pub(crate) fn from_entries(entries: Vec<(String, String)>) -> Self {
        Self { entries }
    }

    /// Returns the number of header entries (including duplicates).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when there are no header entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the first value matching `name` (ASCII case-insensitive).
    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Returns an iterator over every value matching `name` (ASCII case-insensitive).
    pub fn get_all<'a>(&'a self, name: &'a str) -> GetAll<'a> {
        GetAll {
            iter: self.entries.iter(),
            name,
        }
    }

    /// Returns `true` if at least one header matches `name` (ASCII case-insensitive).
    pub fn contains(&self, name: &str) -> bool {
        self.entries
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(name))
    }

    /// Iterates over all `(name, value)` pairs in wire order.
    pub fn iter(&self) -> std::slice::Iter<'_, (String, String)> {
        self.entries.iter()
    }

    /// Returns the underlying slice of `(name, value)` pairs.
    pub fn as_slice(&self) -> &[(String, String)] {
        &self.entries
    }

    /// Consumes the collection and returns the raw `(name, value)` pairs.
    pub fn into_vec(self) -> Vec<(String, String)> {
        self.entries
    }

    /// Validates and appends a header entry without removing existing headers of the same name.
    pub fn append(&mut self, name: impl Into<String>, value: impl Into<String>) -> Result<()> {
        self.append_inner(name.into(), value.into())
    }

    fn append_inner(&mut self, name: String, value: String) -> Result<()> {
        validate_header_name(&name)?;
        validate_header_value(&value)?;
        self.entries.push((name, value));
        Ok(())
    }

    /// Validates and inserts a header entry, removing any existing entries matching `name`.
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) -> Result<()> {
        self.set_inner(name.into(), value.into())
    }

    fn set_inner(&mut self, name: String, value: String) -> Result<()> {
        validate_header_name(&name)?;
        validate_header_value(&value)?;
        self.entries.retain(|(k, _)| !k.eq_ignore_ascii_case(&name));
        self.entries.push((name, value));
        Ok(())
    }

    /// Removes every header entry matching `name` (ASCII case-insensitive).
    pub fn remove(&mut self, name: &str) {
        self.entries.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    }
}

impl IntoIterator for Headers {
    type Item = (String, String);
    type IntoIter = std::vec::IntoIter<(String, String)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a> IntoIterator for &'a Headers {
    type Item = &'a (String, String);
    type IntoIter = std::slice::Iter<'a, (String, String)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

/// Reads an HTTP header block terminated by `\r\n\r\n` without allocating past `max_header_bytes`.
///
/// Any unconsumed bytes already sitting in `seed` are inspected first. Bytes read past the
/// `\r\n\r\n` terminator (for example the start of a response body or a follow-up response after
/// `100 Continue`) are stored back into `seed`.
pub fn read_head(
    reader: &mut dyn Read,
    seed: &mut Vec<u8>,
    max_header_bytes: usize,
) -> Result<Vec<u8>> {
    if max_header_bytes == 0 {
        return Err(Error::HeaderTooLarge { size: 1, max: 0 });
    }

    let mut initial = std::mem::take(seed);
    let mut buf = if initial.is_empty() {
        Vec::new()
    } else {
        let check_len = initial.len().min(max_header_bytes);
        if let Some(rel) = find_header_end(&initial[..check_len]) {
            let end = rel + 4;
            *seed = initial.split_off(end);
            return Ok(initial);
        }
        if initial.len() >= max_header_bytes {
            return Err(Error::HeaderTooLarge {
                size: initial.len().max(max_header_bytes.saturating_add(1)),
                max: max_header_bytes,
            });
        }
        initial
    };

    let mut scratch = [0u8; HEADER_READ_CHUNK];
    loop {
        let prev_len = buf.len();
        let remaining = max_header_bytes.saturating_sub(prev_len);
        if remaining == 0 {
            return Err(Error::HeaderTooLarge {
                size: prev_len.saturating_add(1),
                max: max_header_bytes,
            });
        }
        if buf.capacity() == prev_len {
            let grow = prev_len.max(HEADER_READ_CHUNK).min(remaining);
            reserve_exact_checked(&mut buf, grow)?;
        }
        let to_read = remaining.min(buf.capacity() - prev_len).min(scratch.len());

        let n = match reader.read(&mut scratch[..to_read]) {
            Ok(0) => {
                return Err(Error::InvalidResponse(
                    "unexpected EOF while reading response headers".to_owned(),
                ));
            }
            Ok(n) if n > to_read => {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("reader reported {n} bytes for a {to_read}-byte header buffer"),
                )));
            }
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(Error::from(err)),
        };

        buf.extend_from_slice(&scratch[..n]);

        let scan_start = prev_len.saturating_sub(3);
        if let Some(rel) = find_header_end(&buf[scan_start..]) {
            let end = scan_start + rel + 4;
            *seed = buf.split_off(end);
            return Ok(buf);
        }
    }
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|w| w == b"\r\n\r\n")
}

#[cold]
#[inline(never)]
fn oom_header_error() -> Error {
    Error::Io(io::Error::new(
        io::ErrorKind::OutOfMemory,
        "failed to reserve response header buffer",
    ))
}

fn reserve_exact_checked(buf: &mut Vec<u8>, additional: usize) -> Result<()> {
    if buf.try_reserve_exact(additional).is_err() {
        return Err(oom_header_error());
    }
    Ok(())
}
