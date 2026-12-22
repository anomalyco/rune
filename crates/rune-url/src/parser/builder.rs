//! Structured URL builders and path-normalization helpers shared by the parser and setters.

use alloc::borrow::{Cow, ToOwned};
use alloc::string::String;
use alloc::vec::Vec;
use core::str;

use crate::Url;
use crate::error::ParseError;
#[cfg(feature = "std")]
use crate::host::{Host, write_ipv4_into, write_ipv6_into};
use crate::host::{HostInternal, parse_host_into};
use crate::percent::{AsciiSet, PATH, append_percent_encoded, find_byte, find_either};

const SMALL_SCHEME_CAP: usize = 16;

/// Stack-allocated URL scheme up to 16 bytes, spilling to a heap `String` only for longer schemes.
#[derive(Clone, Debug)]
pub(crate) enum SmallScheme {
    Inline { buf: [u8; SMALL_SCHEME_CAP], len: u8 },
    Heap(String),
}

impl SmallScheme {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self::Inline {
            buf: [0; SMALL_SCHEME_CAP],
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Inline { buf, len } => {
                str::from_utf8(&buf[..usize::from(*len)]).expect("SmallScheme stores ASCII UTF-8")
            }
            Self::Heap(s) => s.as_str(),
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        match self {
            Self::Inline { len, .. } => *len = 0,
            Self::Heap(s) => s.clear(),
        }
    }

    #[inline]
    pub(crate) fn set_str(&mut self, value: &str) {
        debug_assert!(value.is_ascii());
        let bytes = value.as_bytes();
        if bytes.len() <= SMALL_SCHEME_CAP {
            let mut buf = [0u8; SMALL_SCHEME_CAP];
            buf[..bytes.len()].copy_from_slice(bytes);
            *self = Self::Inline {
                buf,
                len: bytes.len() as u8,
            };
            return;
        }
        match self {
            Self::Heap(s) => {
                s.clear();
                s.push_str(value);
            }
            Self::Inline { .. } => *self = Self::Heap(value.to_owned()),
        }
    }

    #[inline]
    pub(crate) fn push_ascii(&mut self, byte: u8) {
        debug_assert!(byte.is_ascii());
        match self {
            Self::Inline { buf, len } => {
                let idx = usize::from(*len);
                if idx < SMALL_SCHEME_CAP {
                    buf[idx] = byte;
                    *len += 1;
                    return;
                }
                let mut s = String::with_capacity(SMALL_SCHEME_CAP + 8);
                s.push_str(str::from_utf8(buf).expect("SmallScheme stores ASCII UTF-8"));
                s.push(byte as char);
                *self = Self::Heap(s);
            }
            Self::Heap(s) => s.push(byte as char),
        }
    }
}

/// Returns the default port for a WHATWG special scheme, or `None` if it has none.
#[inline]
#[must_use]
pub(crate) fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

/// Returns `true` if `scheme` (lowercase) is a WHATWG special scheme.
#[inline]
#[must_use]
pub(crate) fn is_special_scheme(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp" | "file")
}

/// Strips leading/trailing C0 controls and spaces, plus all embedded ASCII tab/LF/CR.
pub(crate) fn preprocess_input(input: &str) -> Cow<'_, str> {
    let trimmed = input.trim_matches(|c: char| (c as u32) <= 0x20);
    strip_tab_and_newline(trimmed)
}

/// Strips all ASCII tab, LF, and CR bytes from `input`, borrowing when unchanged.
pub(crate) fn strip_tab_and_newline(input: &str) -> Cow<'_, str> {
    if !input.bytes().any(|b| matches!(b, b'\t' | b'\n' | b'\r')) {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if !matches!(ch, '\t' | '\n' | '\r') {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

#[inline]
pub(crate) fn encode_char(out: &mut String, ch: char, set: &'static AsciiSet) {
    let mut tmp = [0u8; 4];
    append_percent_encoded(out, ch.encode_utf8(&mut tmp).as_bytes(), set);
}

#[inline]
pub(crate) fn is_windows_drive_letter(segment: &str) -> bool {
    let b = segment.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && matches!(b[1], b':' | b'|')
}

#[inline]
pub(crate) fn is_normalized_windows_drive_letter(segment: &str) -> bool {
    let b = segment.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

#[inline]
pub(crate) fn starts_with_windows_drive_letter(rest: &str) -> bool {
    let b = rest.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && matches!(b[1], b':' | b'|')
        && (b.len() == 2 || matches!(b[2], b'/' | b'\\' | b'?' | b'#'))
}

#[inline]
fn is_single_dot(segment: &str) -> bool {
    segment == "." || segment.eq_ignore_ascii_case("%2e")
}

#[inline]
fn is_double_dot(segment: &str) -> bool {
    segment == ".."
        || segment.eq_ignore_ascii_case(".%2e")
        || segment.eq_ignore_ascii_case("%2e.")
        || segment.eq_ignore_ascii_case("%2e%2e")
}

/// Pops the final segment from a flat slash-prefixed path, keeping a `file:` Windows drive root.
pub(crate) fn shorten_flat_path(scheme: &str, flat: &mut String) {
    if scheme == "file"
        && let Some(rest) = flat.strip_prefix('/')
        && is_normalized_windows_drive_letter(rest)
    {
        return;
    }
    if let Some(slash) = flat.rfind('/') {
        flat.truncate(slash);
    }
}

fn push_flat_path_segment_str(scheme: &str, flat: &mut String, segment: &str, is_sep: bool) {
    if is_double_dot(segment) {
        shorten_flat_path(scheme, flat);
        if !is_sep {
            flat.push('/');
        }
    } else if is_single_dot(segment) {
        if !is_sep {
            flat.push('/');
        }
    } else if scheme == "file" && flat.is_empty() && is_windows_drive_letter(segment) {
        flat.push('/');
        flat.push(segment.as_bytes()[0] as char);
        flat.push(':');
    } else {
        flat.push('/');
        flat.push_str(segment);
    }
}

/// Appends and normalizes `buffer` into a flat slash-prefixed path, reusing `buffer`'s capacity.
pub(crate) fn push_flat_path_segment(
    scheme: &str,
    flat: &mut String,
    buffer: &mut String,
    is_sep: bool,
) {
    push_flat_path_segment_str(scheme, flat, buffer, is_sep);
    buffer.clear();
}

/// Parses and normalizes a replacement path string into a flat slash-prefixed buffer for
/// [`Url::set_path`], skipping intermediate segment allocation when a segment needs no encoding.
pub(crate) fn parse_flat_path_override(scheme: &str, has_authority: bool, input: &str) -> String {
    let cleaned = strip_tab_and_newline(input);
    let special = is_special_scheme(scheme);
    if !special && cleaned.is_empty() {
        return if has_authority {
            String::new()
        } else {
            String::from("/")
        };
    }
    let start = usize::from(cleaned.starts_with('/') || (special && cleaned.starts_with('\\')));
    let rest = &cleaned[start..];
    let bytes = rest.as_bytes();
    let mut flat = String::with_capacity(bytes.len() + 1);
    let mut buffer = String::new();
    let mut cursor = 0usize;
    loop {
        let tail = &bytes[cursor..];
        let sep = if special {
            find_either(tail, b'/', b'\\')
        } else {
            find_byte(tail, b'/')
        };
        let (seg_end, is_sep) = match sep {
            Some(off) => (cursor + off, true),
            None => (bytes.len(), false),
        };
        let raw = &rest[cursor..seg_end];
        let first_enc = PATH.find_encoded(raw.as_bytes());
        if first_enc == raw.len() {
            push_flat_path_segment_str(scheme, &mut flat, raw, is_sep);
        } else {
            buffer.push_str(&raw[..first_enc]);
            append_percent_encoded(&mut buffer, &raw.as_bytes()[first_enc..], PATH);
            push_flat_path_segment(scheme, &mut flat, &mut buffer, is_sep);
        }
        if !is_sep {
            break;
        }
        cursor = seg_end + 1;
    }
    flat
}

#[cfg(test)]
pub(crate) fn parse_path_override(scheme: &str, has_authority: bool, input: &str) -> Vec<String> {
    parse_flat_path_override(scheme, has_authority, input)
        .strip_prefix('/')
        .map_or_else(Vec::new, |rest| rest.split('/').map(ToOwned::to_owned).collect())
}

/// Extracts the structured [`ParsedPath`] from an existing [`Url`].
pub(crate) fn path_from_url(url: &Url) -> ParsedPath {
    if url.has_opaque_path {
        return ParsedPath::Opaque(url.path().to_owned());
    }
    let path = url.path();
    if path.is_empty() {
        return ParsedPath::List(Vec::new());
    }
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    ParsedPath::List(trimmed.split('/').map(ToOwned::to_owned).collect())
}

/// Parsed URL path representation kept for `lib.rs`, `mutate.rs`, and `file_path.rs` callers.
#[derive(Clone, Debug)]
pub(crate) enum ParsedPath {
    Opaque(String),
    List(Vec<String>),
}

/// Flat path representation used by [`FlatUrlBuilder`] during parsing.
///
/// `List(buf)` stores slash-prefixed segments (`""` for 0 segments, `"/"` for `[""]`, `"//"` for
/// `["", ""]`, `"/a/b"` for `["a", "b"]`). Because no segment contains `'/'`, this matches
/// `Vec<String>` 1:1 without per-segment heap allocations.
#[derive(Clone, Debug)]
pub(crate) enum BuilderPath {
    Opaque(String),
    List(String),
}

impl BuilderPath {
    #[inline]
    pub(crate) fn from_url(url: &Url) -> Self {
        let path = url.path();
        if url.has_opaque_path {
            Self::Opaque(path.to_owned())
        } else {
            debug_assert!(path.is_empty() || path.starts_with('/'));
            Self::List(path.to_owned())
        }
    }
}

/// Structured builder preserving `String` and [`ParsedPath`] fields for `file_path`.
#[cfg(feature = "std")]
#[derive(Clone, Debug)]
pub(crate) struct UrlBuilder {
    pub(crate) scheme: String,
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) has_authority: bool,
    pub(crate) host_str: String,
    pub(crate) host_internal: HostInternal,
    pub(crate) port: Option<u16>,
    pub(crate) path: ParsedPath,
    pub(crate) query: Option<String>,
    pub(crate) fragment: Option<String>,
}

#[cfg(feature = "std")]
impl UrlBuilder {
    pub(crate) fn new() -> Self {
        Self {
            scheme: String::new(),
            username: String::new(),
            password: String::new(),
            has_authority: false,
            host_str: String::new(),
            host_internal: HostInternal::None,
            port: None,
            path: ParsedPath::List(Vec::new()),
            query: None,
            fragment: None,
        }
    }

    pub(crate) fn clear_host(&mut self, keep_authority: bool) {
        self.has_authority = keep_authority;
        self.host_str.clear();
        self.host_internal = HostInternal::None;
    }

    pub(crate) fn set_parsed_host(&mut self, host: Host<String>) {
        assign_parsed_host(
            &mut self.has_authority,
            &mut self.host_str,
            &mut self.host_internal,
            host,
        );
    }

    /// Serializes this builder into a flat [`Url`], checking every byte offset fits in `u32`.
    pub(crate) fn finish(self) -> Result<Url, ParseError> {
        let path = match &self.path {
            ParsedPath::Opaque(opaque) => SerializedPath::Opaque(opaque.as_str()),
            ParsedPath::List(segments) => SerializedPath::Segments(segments.as_slice()),
        };
        serialize_url(UrlParts {
            scheme: self.scheme.as_str(),
            username: self.username.as_str(),
            password: self.password.as_str(),
            has_authority: self.has_authority,
            host_str: self.host_str.as_str(),
            host_internal: self.host_internal,
            port: self.port,
            path,
            query: self.query.as_deref(),
            fragment: self.fragment.as_deref(),
        })
    }
}

/// Parser-internal URL builder backed by an inline [`SmallScheme`] and flat [`BuilderPath`].
#[derive(Clone, Debug)]
pub(crate) struct FlatUrlBuilder {
    pub(crate) scheme: SmallScheme,
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) has_authority: bool,
    pub(crate) host_str: String,
    pub(crate) host_internal: HostInternal,
    pub(crate) port: Option<u16>,
    pub(crate) path: BuilderPath,
    pub(crate) query: Option<String>,
    pub(crate) fragment: Option<String>,
}

impl FlatUrlBuilder {
    pub(crate) fn new() -> Self {
        Self {
            scheme: SmallScheme::new(),
            username: String::new(),
            password: String::new(),
            has_authority: false,
            host_str: String::new(),
            host_internal: HostInternal::None,
            port: None,
            path: BuilderPath::List(String::new()),
            query: None,
            fragment: None,
        }
    }

    #[inline]
    pub(crate) fn is_special(&self) -> bool {
        is_special_scheme(self.scheme.as_str())
    }

    pub(crate) fn clear_host(&mut self, keep_authority: bool) {
        self.has_authority = keep_authority;
        self.host_str.clear();
        self.host_internal = HostInternal::None;
    }

    pub(crate) fn parse_host(&mut self, input: &str, is_opaque: bool) -> Result<(), ParseError> {
        self.host_internal = parse_host_into(input, is_opaque, &mut self.host_str)?;
        self.has_authority = true;
        Ok(())
    }

    pub(crate) fn copy_authority_from(&mut self, base: &Url) {
        self.username = base.username().to_owned();
        self.password = base.password().unwrap_or("").to_owned();
        self.has_authority = base.has_authority();
        self.copy_host_from(base);
        self.port = base.port;
    }

    pub(crate) fn copy_host_from(&mut self, base: &Url) {
        self.host_str = base.host_str().unwrap_or("").to_owned();
        self.host_internal = base.host;
    }

    pub(crate) fn path_list_mut(&mut self) -> &mut String {
        match &mut self.path {
            BuilderPath::List(flat) => flat,
            BuilderPath::Opaque(_) => unreachable!("expected list path"),
        }
    }

    pub(crate) fn opaque_path_mut(&mut self) -> &mut String {
        match &mut self.path {
            BuilderPath::Opaque(s) => s,
            BuilderPath::List(_) => unreachable!("expected opaque path"),
        }
    }

    /// Serializes this builder into a flat [`Url`], checking every byte offset fits in `u32`.
    pub(crate) fn finish(self) -> Result<Url, ParseError> {
        let path = match &self.path {
            BuilderPath::Opaque(opaque) => SerializedPath::Opaque(opaque.as_str()),
            BuilderPath::List(flat) => SerializedPath::Flat(flat.as_str()),
        };
        serialize_url(UrlParts {
            scheme: self.scheme.as_str(),
            username: self.username.as_str(),
            password: self.password.as_str(),
            has_authority: self.has_authority,
            host_str: self.host_str.as_str(),
            host_internal: self.host_internal,
            port: self.port,
            path,
            query: self.query.as_deref(),
            fragment: self.fragment.as_deref(),
        })
    }
}

#[cfg(feature = "std")]
fn assign_parsed_host(
    has_authority: &mut bool,
    host_str: &mut String,
    host_internal: &mut HostInternal,
    host: Host<String>,
) {
    *has_authority = true;
    match host {
        Host::Domain(domain) if domain.is_empty() => {
            host_str.clear();
            *host_internal = HostInternal::None;
        }
        Host::Domain(domain) => {
            *host_str = domain;
            *host_internal = HostInternal::Domain;
        }
        Host::Ipv4(addr) => {
            host_str.clear();
            write_ipv4_into(addr, host_str);
            *host_internal = HostInternal::Ipv4(addr);
        }
        Host::Ipv6(addr) => {
            host_str.clear();
            write_ipv6_into(addr, host_str);
            *host_internal = HostInternal::Ipv6(addr);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum SerializedPath<'a> {
    Opaque(&'a str),
    Flat(&'a str),
    Segments(&'a [String]),
}

#[derive(Clone, Copy)]
pub(crate) struct UrlParts<'a> {
    pub(crate) scheme: &'a str,
    pub(crate) username: &'a str,
    pub(crate) password: &'a str,
    pub(crate) has_authority: bool,
    pub(crate) host_str: &'a str,
    pub(crate) host_internal: HostInternal,
    pub(crate) port: Option<u16>,
    pub(crate) path: SerializedPath<'a>,
    pub(crate) query: Option<&'a str>,
    pub(crate) fragment: Option<&'a str>,
}

impl<'a> UrlParts<'a> {
    /// Borrows every component slice directly from `url` without allocating.
    #[inline]
    pub(crate) fn from_url(url: &'a Url) -> Self {
        let path = if url.has_opaque_path {
            SerializedPath::Opaque(url.path())
        } else {
            SerializedPath::Flat(url.path())
        };
        Self {
            scheme: url.scheme(),
            username: url.username(),
            password: url.password().unwrap_or(""),
            has_authority: url.has_authority(),
            host_str: url.host_str().unwrap_or(""),
            host_internal: url.host,
            port: url.port,
            path,
            query: url.query(),
            fragment: url.fragment(),
        }
    }

    #[inline]
    pub(crate) fn clear_host(&mut self, keep_authority: bool) {
        self.has_authority = keep_authority;
        self.host_str = "";
        self.host_internal = HostInternal::None;
    }
}

#[inline]
fn format_port(mut port: u16, buf: &mut [u8; 5]) -> &str {
    let mut idx = buf.len();
    loop {
        idx -= 1;
        buf[idx] = b'0' + (port % 10) as u8;
        port /= 10;
        if port == 0 {
            break;
        }
    }
    str::from_utf8(&buf[idx..]).expect("formatted port is pure ASCII digits")
}

#[inline]
fn path_needs_dot_prefix(has_authority: bool, path: SerializedPath<'_>) -> bool {
    if has_authority {
        return false;
    }
    match path {
        SerializedPath::Opaque(_) => false,
        SerializedPath::Flat(flat) => flat.starts_with("//"),
        SerializedPath::Segments(segments) => segments.len() > 1 && segments[0].is_empty(),
    }
}

fn serialized_len(
    parts: &UrlParts<'_>,
    port_len: usize,
    needs_dot: bool,
) -> Result<usize, ParseError> {
    let mut len = checked_add(parts.scheme.len(), 1)?;
    if parts.has_authority {
        len = checked_add(len, 2)?;
        if !parts.username.is_empty() || !parts.password.is_empty() {
            len = checked_add(len, parts.username.len())?;
            if !parts.password.is_empty() {
                len = checked_add(len, 1)?;
                len = checked_add(len, parts.password.len())?;
            }
            len = checked_add(len, 1)?;
        }
        len = checked_add(len, parts.host_str.len())?;
        if port_len > 0 {
            len = checked_add(len, 1 + port_len)?;
        }
    }
    if needs_dot {
        len = checked_add(len, 2)?;
    }
    match parts.path {
        SerializedPath::Opaque(opaque) => len = checked_add(len, opaque.len())?,
        SerializedPath::Flat(flat) => len = checked_add(len, flat.len())?,
        SerializedPath::Segments(segments) => {
            for seg in segments {
                len = checked_add(len, 1)?;
                len = checked_add(len, seg.len())?;
            }
        }
    }
    if let Some(query) = parts.query {
        len = checked_add(len, 1)?;
        len = checked_add(len, query.len())?;
    }
    if let Some(fragment) = parts.fragment {
        len = checked_add(len, 1)?;
        len = checked_add(len, fragment.len())?;
    }
    to_u32(len)?;
    Ok(len)
}

pub(crate) fn serialize_url(parts: UrlParts<'_>) -> Result<Url, ParseError> {
    let mut port_buf = [0u8; 5];
    let port_str = match parts.port {
        Some(port) if parts.has_authority => Some(format_port(port, &mut port_buf)),
        _ => None,
    };
    let needs_dot = path_needs_dot_prefix(parts.has_authority, parts.path);
    let exact_len = serialized_len(&parts, port_str.map_or(0, str::len), needs_dot)?;
    let mut s = String::with_capacity(exact_len);
    s.push_str(parts.scheme);
    let scheme_end = to_u32(s.len())?;
    s.push(':');

    let (username_end, host_start, host_end) = if parts.has_authority {
        s.push_str("//");
        let (u_end, h_start) = if !parts.username.is_empty() || !parts.password.is_empty() {
            s.push_str(parts.username);
            let u_end = to_u32(s.len())?;
            if !parts.password.is_empty() {
                s.push(':');
                s.push_str(parts.password);
            }
            s.push('@');
            (u_end, to_u32(s.len())?)
        } else {
            let pos = to_u32(s.len())?;
            (pos, pos)
        };
        s.push_str(parts.host_str);
        let h_end = to_u32(s.len())?;
        if let Some(port_text) = port_str {
            s.push(':');
            s.push_str(port_text);
        }
        (u_end, h_start, h_end)
    } else {
        let pos = to_u32(s.len())?;
        (pos, pos, pos)
    };

    let path_start;
    let has_opaque_path = match parts.path {
        SerializedPath::Opaque(opaque) => {
            path_start = to_u32(s.len())?;
            s.push_str(opaque);
            true
        }
        SerializedPath::Flat(flat) => {
            if needs_dot {
                s.push_str("/.");
            }
            path_start = to_u32(s.len())?;
            s.push_str(flat);
            !parts.has_authority && flat.is_empty()
        }
        SerializedPath::Segments(segments) => {
            if needs_dot {
                s.push_str("/.");
            }
            path_start = to_u32(s.len())?;
            for seg in segments {
                s.push('/');
                s.push_str(seg);
            }
            !parts.has_authority && segments.is_empty()
        }
    };

    let query_start = match parts.query {
        Some(query) => {
            let pos = to_u32(s.len())?;
            s.push('?');
            s.push_str(query);
            Some(pos)
        }
        None => None,
    };
    let fragment_start = match parts.fragment {
        Some(fragment) => {
            let pos = to_u32(s.len())?;
            s.push('#');
            s.push_str(fragment);
            Some(pos)
        }
        None => None,
    };

    debug_assert_eq!(s.len(), exact_len);
    Ok(Url {
        serialization: s,
        scheme_end,
        username_end,
        host_start,
        host_end,
        host: parts.host_internal,
        port: parts.port,
        path_start,
        query_start,
        fragment_start,
        has_opaque_path,
    })
}

#[inline]
fn checked_add(a: usize, b: usize) -> Result<usize, ParseError> {
    a.checked_add(b).ok_or(ParseError::Overflow)
}

#[inline]
fn to_u32(len: usize) -> Result<u32, ParseError> {
    u32::try_from(len).map_err(|_| ParseError::Overflow)
}
