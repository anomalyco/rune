//! Structured URL builder and path-normalization helpers shared by the parser and setters.

use alloc::borrow::{Cow, ToOwned};
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::mem;

use crate::Url;
use crate::error::ParseError;
use crate::host::{Host, HostInternal};
use crate::percent::{AsciiSet, PATH, append_percent_encoded};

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

pub(crate) fn shorten_path(scheme: &str, segments: &mut Vec<String>) {
    if scheme == "file"
        && segments.len() == 1
        && is_normalized_windows_drive_letter(&segments[0])
    {
        return;
    }
    segments.pop();
}

pub(crate) fn push_path_segment(
    scheme: &str,
    segments: &mut Vec<String>,
    buffer: &mut String,
    is_sep: bool,
) {
    let seg = mem::take(buffer);
    if is_double_dot(&seg) {
        shorten_path(scheme, segments);
        if !is_sep {
            segments.push(String::new());
        }
    } else if is_single_dot(&seg) {
        if !is_sep {
            segments.push(String::new());
        }
    } else {
        let mut seg = seg;
        if scheme == "file" && segments.is_empty() && is_windows_drive_letter(&seg) {
            seg.replace_range(1..2, ":");
        }
        segments.push(seg);
    }
}

/// Parses and normalizes a replacement path string for [`Url::set_path`].
pub(crate) fn parse_path_override(scheme: &str, has_authority: bool, input: &str) -> Vec<String> {
    let cleaned = strip_tab_and_newline(input);
    let special = is_special_scheme(scheme);
    if !special && cleaned.is_empty() {
        return if has_authority {
            Vec::new()
        } else {
            vec![String::new()]
        };
    }
    let start = usize::from(
        cleaned.starts_with('/') || (special && cleaned.starts_with('\\')),
    );
    let mut segments = Vec::new();
    let mut buffer = String::new();
    let mut chars = cleaned[start..].chars();
    loop {
        let c = chars.next();
        let is_sep = c == Some('/') || (special && c == Some('\\'));
        if c.is_none() || is_sep {
            push_path_segment(scheme, &mut segments, &mut buffer, is_sep);
            if c.is_none() {
                break;
            }
        } else if let Some(ch) = c {
            encode_char(&mut buffer, ch, PATH);
        }
    }
    segments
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

/// Parsed URL path representation prior to flat serialization.
#[derive(Clone, Debug)]
pub(crate) enum ParsedPath {
    Opaque(String),
    List(Vec<String>),
}

/// Structured builder converted into a validated flat [`Url`] in a single serialization pass.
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

    pub(crate) fn from_url(url: &Url) -> Self {
        Self {
            scheme: url.scheme().to_owned(),
            username: url.username().to_owned(),
            password: url.password().unwrap_or("").to_owned(),
            has_authority: url.has_authority(),
            host_str: url.host_str().unwrap_or("").to_owned(),
            host_internal: url.host,
            port: url.port,
            path: path_from_url(url),
            query: url.query().map(ToOwned::to_owned),
            fragment: url.fragment().map(ToOwned::to_owned),
        }
    }

    #[inline]
    pub(crate) fn is_special(&self) -> bool {
        is_special_scheme(&self.scheme)
    }

    pub(crate) fn clear_host(&mut self, keep_authority: bool) {
        self.has_authority = keep_authority;
        self.host_str.clear();
        self.host_internal = HostInternal::None;
    }

    pub(crate) fn set_parsed_host(&mut self, host: Host<String>) {
        self.has_authority = true;
        match host {
            Host::Domain(domain) if domain.is_empty() => self.clear_host(true),
            Host::Domain(domain) => {
                self.host_str = domain;
                self.host_internal = HostInternal::Domain;
            }
            Host::Ipv4(addr) => {
                self.host_str = addr.to_string();
                self.host_internal = HostInternal::Ipv4(addr);
            }
            Host::Ipv6(addr) => {
                self.host_str = Host::<String>::Ipv6(addr).to_string();
                self.host_internal = HostInternal::Ipv6(addr);
            }
        }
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

    pub(crate) fn path_list_mut(&mut self) -> &mut Vec<String> {
        match &mut self.path {
            ParsedPath::List(list) => list,
            ParsedPath::Opaque(_) => unreachable!("expected list path"),
        }
    }

    pub(crate) fn opaque_path_mut(&mut self) -> &mut String {
        match &mut self.path {
            ParsedPath::Opaque(s) => s,
            ParsedPath::List(_) => unreachable!("expected opaque path"),
        }
    }

    /// Serializes this builder into a flat [`Url`], checking every byte offset fits in `u32`.
    pub(crate) fn finish(self) -> Result<Url, ParseError> {
        let mut s = String::with_capacity(self.scheme.len() + self.host_str.len() + 32);
        s.push_str(&self.scheme);
        let scheme_end = to_u32(s.len())?;
        s.push(':');

        let (username_end, host_start, host_end) = if self.has_authority {
            s.push_str("//");
            let (u_end, h_start) = if !self.username.is_empty() || !self.password.is_empty() {
                s.push_str(&self.username);
                let u_end = to_u32(s.len())?;
                if !self.password.is_empty() {
                    s.push(':');
                    s.push_str(&self.password);
                }
                s.push('@');
                (u_end, to_u32(s.len())?)
            } else {
                let pos = to_u32(s.len())?;
                (pos, pos)
            };
            s.push_str(&self.host_str);
            let h_end = to_u32(s.len())?;
            if let Some(port) = self.port {
                s.push(':');
                s.push_str(&port.to_string());
            }
            (u_end, h_start, h_end)
        } else {
            let pos = to_u32(s.len())?;
            (pos, pos, pos)
        };

        let path_start;
        let has_opaque_path = match self.path {
            ParsedPath::Opaque(opaque) => {
                path_start = to_u32(s.len())?;
                s.push_str(&opaque);
                true
            }
            ParsedPath::List(segments) => {
                if !self.has_authority && segments.len() > 1 && segments[0].is_empty() {
                    s.push_str("/.");
                }
                path_start = to_u32(s.len())?;
                for seg in &segments {
                    s.push('/');
                    s.push_str(seg);
                }
                !self.has_authority && segments.is_empty()
            }
        };

        let query_start = match self.query {
            Some(query) => {
                let pos = to_u32(s.len())?;
                s.push('?');
                s.push_str(&query);
                Some(pos)
            }
            None => None,
        };
        let fragment_start = match self.fragment {
            Some(fragment) => {
                let pos = to_u32(s.len())?;
                s.push('#');
                s.push_str(&fragment);
                Some(pos)
            }
            None => None,
        };

        let _end = to_u32(s.len())?;
        Ok(Url {
            serialization: s,
            scheme_end,
            username_end,
            host_start,
            host_end,
            host: self.host_internal,
            port: self.port,
            path_start,
            query_start,
            fragment_start,
            has_opaque_path,
        })
    }
}

#[inline]
fn to_u32(len: usize) -> Result<u32, ParseError> {
    u32::try_from(len).map_err(|_| ParseError::Overflow)
}
