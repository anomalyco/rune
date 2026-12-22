//! HTTP header map, RFC 9110 name/value validation, and bounded header-block reader.

use std::io::{self, Read};

use crate::error::{Error, Result};

/// Default maximum size of an HTTP status line + header block, including `\r\n\r\n` (64 KiB).
pub const DEFAULT_MAX_HEADER_BYTES: usize = 64 * 1024;

/// Default maximum number of header lines permitted in a single request or response.
pub const DEFAULT_MAX_HEADERS: usize = 128;

const HEADER_READ_CHUNK: usize = 4 * 1024;

const SWAR_LO: u64 = 0x0101_0101_0101_0101u64;
const SWAR_HI: u64 = 0x8080_8080_8080_8080u64;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7fu64;
const SWAR_LT20_BIAS: u64 = 0x6060_6060_6060_6060u64;

const CLS_TCHAR: u8 = 1 << 0;
const CLS_OWS: u8 = 1 << 1;
const CLS_FIELD_ASCII: u8 = 1 << 2;
const CLS_FIELD_VALUE: u8 = 1 << 3;

/// Per-byte RFC 9110 classification LUT (`const` so `const fn` predicates can index it).
const BYTE_CLASS: [u8; 256] = {
    let mut lut = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        let mut flags = 0u8;
        if b.is_ascii_alphanumeric()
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
        {
            flags |= CLS_TCHAR;
        }
        if b == b' ' || b == b'\t' {
            flags |= CLS_OWS;
        }
        if b == b'\t' || b == b' ' || b.is_ascii_graphic() {
            flags |= CLS_FIELD_ASCII;
        }
        if b == b'\t' || (b >= 0x20 && b != 0x7F) {
            flags |= CLS_FIELD_VALUE;
        }
        lut[i] = flags;
        i += 1;
    }
    lut
};

/// Sets bit 7 of each byte lane iff that lane equals `b` (strictly carry-free across lanes).
#[inline]
pub(crate) const fn eq_byte(w: u64, b: u8) -> u64 {
    let x = w ^ ((b as u64) * SWAR_LO);
    !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI
}

/// Sets bit 7 of each byte lane iff that lane is disallowed in RFC 9110 `field-value`
/// (`0x00..=0x08`, `0x0A..=0x1F`, or `0x7F`; strictly carry-free across lanes).
#[inline]
const fn invalid_field_value_mask(w: u64) -> u64 {
    let lo7 = w & SWAR_LO7;
    let lt_20 = !w & !lo7.wrapping_add(SWAR_LT20_BIAS) & SWAR_HI;
    (lt_20 & !eq_byte(w, b'\t')) | eq_byte(w, 0x7F)
}

/// Returns `true` for RFC 9110 section 5.6.2 `tchar` token bytes.
#[inline]
pub(crate) const fn is_tchar(b: u8) -> bool {
    (BYTE_CLASS[b as usize] & CLS_TCHAR) != 0
}

/// Returns `true` for RFC 9110 optional whitespace (`SP` or `HTAB`).
#[inline]
pub(crate) const fn is_ows(b: u8) -> bool {
    (BYTE_CLASS[b as usize] & CLS_OWS) != 0
}

/// Returns `true` for bytes permitted inside an incoming RFC 9110 `field-value` or `reason-phrase`
/// (`HTAB`, `SP`, `VCHAR`, and `obs-text`).
#[inline]
pub(crate) const fn is_field_value_byte(b: u8) -> bool {
    (BYTE_CLASS[b as usize] & CLS_FIELD_VALUE) != 0
}

/// Returns `true` when every byte in `bytes` satisfies [`is_field_value_byte`], scanning 8 bytes
/// per word via carry-free SWAR.
#[inline]
pub(crate) fn is_valid_field_value(bytes: &[u8]) -> bool {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for chunk in chunks {
        if invalid_field_value_mask(u64::from_le_bytes(*chunk)) != 0 {
            return false;
        }
    }
    tail.iter().copied().all(is_field_value_byte)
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
        if (BYTE_CLASS[b as usize] & CLS_TCHAR) == 0 {
            return Err(invalid_header_byte("name", b));
        }
    }
    Ok(())
}

/// Validates an outgoing HTTP header value against visible ASCII plus `SP` and `HTAB`.
///
/// Rejects CR/LF, NUL, all other ASCII control bytes, DEL (`0x7F`), and non-ASCII bytes.
pub fn validate_header_value(value: &str) -> Result<()> {
    let (chunks, tail) = value.as_bytes().as_chunks::<8>();
    for chunk in chunks {
        let w = u64::from_le_bytes(*chunk);
        let bad = (w & SWAR_HI) | invalid_field_value_mask(w);
        if bad != 0 {
            return Err(invalid_header_byte(
                "value",
                chunk[(bad.trailing_zeros() >> 3) as usize],
            ));
        }
    }
    for &b in tail {
        if (BYTE_CLASS[b as usize] & CLS_FIELD_ASCII) == 0 {
            return Err(invalid_header_byte("value", b));
        }
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn invalid_header_byte(kind: &str, b: u8) -> Error {
    if b == b'\r' || b == b'\n' {
        return Error::InvalidHeader(format!("header {kind} contains CR or LF"));
    }
    Error::InvalidHeader(format!("header {kind} contains disallowed byte 0x{b:02X}"))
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
    if bytes.len() < 4 {
        return None;
    }
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mut mask = eq_byte(u64::from_le_bytes(*chunk), b'\n');
        while mask != 0 {
            let pos = idx * 8 + (mask.trailing_zeros() >> 3) as usize;
            if pos >= 1 && bytes.get(pos - 1..pos + 3) == Some(b"\r\n\r\n".as_slice()) {
                return Some(pos - 1);
            }
            mask &= mask - 1;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b == b'\n' {
            let pos = base + idx;
            if pos >= 1 && bytes.get(pos - 1..pos + 3) == Some(b"\r\n\r\n".as_slice()) {
                return Some(pos - 1);
            }
        }
    }
    None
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

#[cfg(test)]
#[path = "headers_fast_tests.rs"]
mod headers_fast_tests;
