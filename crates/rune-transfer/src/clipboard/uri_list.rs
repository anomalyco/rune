#![forbid(unsafe_code)]

//! One RFC 2483 `text/uri-list` codec shared by the clipboard, drag and drop, X11 drag
//! sources and Linux launch `file:` URIs.
//!
//! `encode` writes absolute local paths as `file://…` lines, percent-encoding `#`, `?`, `%` and
//! every other unsafe byte (a drive letter's `:` and each `/` stay literal). `parse` reads lines
//! separated by CRLF or LF, ignores comments and trailing NULs, and accepts only local
//! `file://` URIs (an empty authority or `localhost`); a malformed percent escape drops the line
//! instead of inventing a wrong path.

use std::borrow::Cow;
use std::path::PathBuf;

/// Encodes absolute local paths as an RFC 2483 `text/uri-list` (`file://…\r\n`).
///
/// Empty, relative, UNC and NUL-containing paths are skipped.
pub fn encode(paths: &[PathBuf]) -> Vec<u8> {
    let estimated: usize = paths.iter().map(|p| p.as_os_str().len().saturating_add(10)).sum();
    let mut out = Vec::with_capacity(estimated);
    for path in paths {
        let Some(raw) = absolute_path(path) else { continue };
        if raw.is_empty() || raw[0] != b'/' || raw.contains(&0) {
            continue;
        }
        out.extend_from_slice(b"file://");
        for &byte in raw.as_ref() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~' | b':') {
                out.push(byte);
            } else {
                push_percent(byte, &mut out);
            }
        }
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// Parses an RFC 2483 `text/uri-list` payload into local filesystem paths.
///
/// Ignores comment lines (`#…`), blank lines, trailing NULs, non-`file://` schemes, foreign
/// hosts, malformed percent escapes and paths containing NUL bytes. A query or fragment after the
/// path is dropped, as RFC 2483 URIs carry neither.
pub fn parse(bytes: &[u8]) -> Vec<PathBuf> {
    let mut bytes = bytes;
    while bytes.last() == Some(&0) {
        bytes = &bytes[..bytes.len() - 1];
    }
    let mut paths = Vec::new();
    for raw_line in bytes.split(|&byte| byte == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line).trim_ascii();
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        if let Some(path) = file_path(line) {
            paths.push(path);
        }
    }
    paths
}

/// A single local `file://` URI as a path; `None` for another scheme, a foreign host, a relative
/// path, a malformed percent escape or a NUL byte.
pub fn file_path(uri: &[u8]) -> Option<PathBuf> {
    if uri.len() < 8 || !uri[..7].eq_ignore_ascii_case(b"file://") {
        return None;
    }
    let rest = &uri[7..];
    let slash = rest.iter().position(|&byte| byte == b'/')?;
    let host = &rest[..slash];
    if !host.is_empty() && !host.eq_ignore_ascii_case(b"localhost") {
        return None;
    }
    let path = &rest[slash..];
    let end = path.iter().position(|&byte| byte == b'?' || byte == b'#').unwrap_or(path.len());
    let decoded = percent_decode(&path[..end])?;
    if decoded.is_empty() || decoded[0] != b'/' || decoded.contains(&0) {
        return None;
    }
    bytes_to_path(decoded)
}

#[cfg(unix)]
fn absolute_path(path: &std::path::Path) -> Option<Cow<'_, [u8]>> {
    use std::os::unix::ffi::OsStrExt as _;
    Some(Cow::Borrowed(path.as_os_str().as_bytes()))
}

#[cfg(not(unix))]
fn absolute_path(path: &std::path::Path) -> Option<Cow<'_, [u8]>> {
    let raw = path.to_str()?.as_bytes();
    if raw.is_empty() {
        return None;
    }
    let is_sep = |b: u8| b == b'/' || b == b'\\';
    // A drive-qualified absolute path (`C:/…`) needs the authority's leading slash. A single
    // rooted slash is a local path; `//server/share` is a network location, not a local file.
    let drive = raw.len() >= 3 && raw[0].is_ascii_alphabetic() && raw[1] == b':' && is_sep(raw[2]);
    let rooted = is_sep(raw[0]) && !raw.get(1).copied().is_some_and(is_sep);
    if !drive && !rooted {
        return None;
    }
    if rooted && !raw.contains(&b'\\') {
        return Some(Cow::Borrowed(raw));
    }
    let mut out = Vec::with_capacity(raw.len() + usize::from(drive));
    if drive {
        out.push(b'/');
    }
    for &b in raw {
        out.push(if b == b'\\' { b'/' } else { b });
    }
    Some(Cow::Owned(out))
}

fn push_percent(byte: u8, out: &mut Vec<u8>) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push(b'%');
    out.push(HEX[(byte >> 4) as usize]);
    out.push(HEX[(byte & 0x0f) as usize]);
}

fn percent_decode(input: &[u8]) -> Option<Cow<'_, [u8]>> {
    if !input.contains(&b'%') {
        return Some(Cow::Borrowed(input));
    }
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' {
            let hi = hex_val(*input.get(i + 1)?)?;
            let lo = hex_val(*input.get(i + 2)?)?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    Some(Cow::Owned(out))
}

const HEX_VAL: [u8; 256] = {
    let mut lut = [0xFFu8; 256];
    let mut b = b'0';
    while b <= b'9' {
        lut[b as usize] = b - b'0';
        b += 1;
    }
    let mut b = b'a';
    while b <= b'f' {
        lut[b as usize] = b - b'a' + 10;
        b += 1;
    }
    let mut b = b'A';
    while b <= b'F' {
        lut[b as usize] = b - b'A' + 10;
        b += 1;
    }
    lut
};

#[inline]
fn hex_val(byte: u8) -> Option<u8> {
    let v = HEX_VAL[byte as usize];
    (v != 0xFF).then_some(v)
}

#[cfg(unix)]
fn bytes_to_path(bytes: Cow<'_, [u8]>) -> Option<PathBuf> {
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    match bytes {
        Cow::Borrowed(raw) => Some(PathBuf::from(std::ffi::OsStr::from_bytes(raw))),
        Cow::Owned(vec) => Some(PathBuf::from(std::ffi::OsString::from_vec(vec))),
    }
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: Cow<'_, [u8]>) -> Option<PathBuf> {
    // `file:///C:/…` (a drive path) needs that leading slash for the authority's path. Only a
    // single letter plus `:` followed by the path (or nothing) is a drive; `/ab/c` is not.
    let is_drive = |raw: &[u8]| {
        raw.first() == Some(&b'/')
            && raw.get(1).is_some_and(u8::is_ascii_alphabetic)
            && raw.get(2) == Some(&b':')
            && matches!(raw.get(3), None | Some(b'/'))
    };
    match bytes {
        Cow::Borrowed(raw) => {
            let text = std::str::from_utf8(raw).ok()?;
            let slice = if is_drive(raw) { &text[1..] } else { text };
            Some(PathBuf::from(slice))
        }
        Cow::Owned(vec) => {
            let mut text = String::from_utf8(vec).ok()?;
            if is_drive(text.as_bytes()) {
                text.remove(0);
            }
            Some(PathBuf::from(text))
        }
    }
}

/// Maximum UTF-8 byte length accepted for a single non-file clipboard or drag-out URL (16 KiB).
pub const MAX_URL_BYTES: usize = 16_384;

/// Maximum UTF-8 byte length accepted for an optional URL display title (1 KiB).
pub const MAX_URL_TITLE_BYTES: usize = 1024;

/// Validates and trims a non-file URL for native clipboard copy and drag-out.
///
/// Accepts RFC 3986 URIs with a scheme of at least two characters (so Windows drive paths such as
/// `C:/...` are never mistaken for links) and a non-empty body, rejecting empty or oversized
/// strings, scheme-relative `//...` links, empty-authority `scheme://` / `scheme:///...` forms,
/// control characters, embedded whitespace, and local-file or script schemes (`file:`,
/// `javascript:`, `vbscript:`).
pub fn sanitize_url(raw: &str) -> Option<&str> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES || trimmed.starts_with("//") {
        return None;
    }
    if trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let colon = trimmed.find([':', '/', '?', '#'])?;
    if trimmed.as_bytes()[colon] != b':' {
        return None;
    }
    let (scheme, rest) = trimmed.split_at(colon);
    let body = &rest[1..];
    if scheme.len() < 2
        || body.is_empty()
        || !scheme.as_bytes()[0].is_ascii_alphabetic()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    if scheme.eq_ignore_ascii_case("file")
        || scheme.eq_ignore_ascii_case("javascript")
        || scheme.eq_ignore_ascii_case("vbscript")
    {
        return None;
    }
    if let Some(after_slashes) = body.strip_prefix("//")
        && (after_slashes.is_empty() || after_slashes.starts_with('/'))
    {
        return None;
    }
    Some(trimmed)
}

/// Sanitizes an optional display title for a copied or dragged URL (for example macOS
/// `public.url-name`).
///
/// Collapses newlines and tabs into single spaces, strips NUL and other control characters, trims
/// leading and trailing whitespace, caps at [`MAX_URL_TITLE_BYTES`] on a UTF-8 char boundary, and
/// returns `None` when empty.
pub fn sanitize_url_title(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len().min(MAX_URL_TITLE_BYTES));
    let mut prev_space = true;
    for ch in raw.chars() {
        let mapped = if ch == '\r' || ch == '\n' || ch == '\t' {
            ' '
        } else if ch.is_control() {
            continue;
        } else {
            ch
        };
        if mapped == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if out.len() + mapped.len_utf8() > MAX_URL_TITLE_BYTES {
            break;
        }
        out.push(mapped);
    }
    let trimmed_len = out.trim_end().len();
    if trimmed_len == 0 {
        return None;
    }
    out.truncate(trimmed_len);
    Some(out)
}

/// Percent-encodes non-ASCII UTF-8 bytes in `url` while leaving ASCII bytes untouched, so
/// Foundation's `NSURL::URLWithString:` accepts IRIs with Unicode path or query segments.
pub fn percent_encode_non_ascii(url: &str) -> Cow<'_, str> {
    if url.is_ascii() {
        return Cow::Borrowed(url);
    }
    let mut out = Vec::with_capacity(url.len() + 16);
    for &b in url.as_bytes() {
        if b.is_ascii() {
            out.push(b);
        } else {
            push_percent(b, &mut out);
        }
    }
    Cow::Owned(String::from_utf8(out).unwrap_or_default())
}

/// Encodes a single non-file URL as an RFC 2483 `text/uri-list` payload (`<url>\r\n`).
pub fn encode_url(url: &str) -> Option<Vec<u8>> {
    let clean = sanitize_url(url)?;
    let mut out = Vec::with_capacity(clean.len() + 2);
    out.extend_from_slice(clean.as_bytes());
    out.extend_from_slice(b"\r\n");
    Some(out)
}

/// Extracts the first valid non-file URL from an RFC 2483 `text/uri-list` payload.
///
/// Ignores blank lines, `#` comments, trailing NULs, local `file://` URIs, and invalid or
/// unsafe URLs.
pub fn parse_first_url(mut bytes: &[u8]) -> Option<String> {
    while bytes.last() == Some(&0) {
        bytes = &bytes[..bytes.len() - 1];
    }
    for raw_line in bytes.split(|&byte| byte == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line).trim_ascii();
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        if let Ok(text) = std::str::from_utf8(line)
            && let Some(clean) = sanitize_url(text)
        {
            return Some(clean.to_owned());
        }
    }
    None
}

#[cfg(test)]
#[path = "uri_list_tests.rs"]
mod tests;
