//! Strict RFC 9112 HTTP/1.1 status-line and response header parser.

use std::io::Read;

use crate::error::{Error, Result};
use crate::headers::{Headers, eq_byte, is_tchar, is_valid_field_value, read_head, trim_ows};

const MAX_INTERIM_RESPONSES: usize = 8;
const MAX_PREALLOC_HEADERS: usize = 16;

/// Tracks `Transfer-Encoding` tokens without allocating on the common single `chunked` case.
enum TeState {
    None,
    Chunked,
    Unsupported(Vec<String>),
}

/// HTTP protocol version parsed from a response status line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpVersion {
    Http10,
    Http11,
}

/// Message-body framing derived from RFC 9112 section 6.3 response headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyFraming {
    /// No message body is present (for example `HEAD`, `1xx`, `204`, or `304`).
    None,
    /// Fixed-length body with an exact declared byte count.
    ContentLength(u64),
    /// Chunked transfer-coding (`Transfer-Encoding: chunked`).
    Chunked,
    /// Body extends until the peer closes the connection.
    UntilEof,
}

/// Parsed HTTP/1.x response status line, headers, and validated body framing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedHead {
    pub version: HttpVersion,
    pub status: u16,
    pub reason: String,
    pub headers: Headers,
    pub content_length: Option<u64>,
    pub framing: BodyFraming,
}

/// Parses a raw HTTP/1.x response head terminated by `\r\n\r\n`.
///
/// Enforces RFC 9112 anti-smuggling rules:
/// - Accepts only `HTTP/1.1` and `HTTP/1.0` status lines with a 3-digit status code (`100..=599`).
/// - Requires strict `\r\n` line endings and rejects bare `\r`, bare `\n`, and NUL/control bytes.
/// - Rejects obsolete line folding (`obs-fold`) and whitespace between `field-name` and `:`.
/// - Enforces `max_headers`.
/// - Rejects dual `Transfer-Encoding` + `Content-Length` responses.
/// - Rejects `Transfer-Encoding` in `HTTP/1.0` responses and any coding other than a single
///   `chunked` token.
/// - Rejects duplicate or comma-separated `Content-Length` values that disagree, as well as
///   non-digit, signed, empty, or overflowing values.
pub fn parse_response_head(raw: &[u8], max_headers: usize) -> Result<ParsedHead> {
    parse_response_head_inner(raw, max_headers, false)
}

fn parse_response_head_inner(
    raw: &[u8],
    max_headers: usize,
    is_connect: bool,
) -> Result<ParsedHead> {
    let head = raw.strip_suffix(b"\r\n\r\n").ok_or_else(|| {
        Error::InvalidResponse("response head missing CRLFCRLF terminator".to_owned())
    })?;

    let (status_line, mut rest) = match find_crlf(head) {
        Some(pos) => (&head[..pos], &head[pos + 2..]),
        None => (head, &[][..]),
    };

    let (version, status, reason) = parse_status_line(status_line)?;
    // RFC 9110 section 9.3.6: ignore Transfer-Encoding and Content-Length on 2xx CONNECT responses.
    let connect_2xx = is_connect && (200..=299).contains(&status);

    let mut entries = Vec::with_capacity(max_headers.min(MAX_PREALLOC_HEADERS));
    let mut transfer_encoding = TeState::None;
    let mut content_length: Option<u64> = None;

    while !rest.is_empty() {
        let (line, next) = match find_crlf(rest) {
            Some(pos) => (&rest[..pos], &rest[pos + 2..]),
            None => (rest, &[][..]),
        };
        rest = next;

        if line.is_empty() {
            return Err(Error::InvalidResponse(
                "unexpected empty line inside response headers".to_owned(),
            ));
        }
        if line[0] == b' ' || line[0] == b'\t' {
            return Err(Error::InvalidResponse(
                "obsolete header folding (obs-fold) is not allowed".to_owned(),
            ));
        }
        let colon = line.iter().position(|&b| b == b':').ok_or_else(|| {
            Error::InvalidResponse("response header line missing ':' separator".to_owned())
        })?;
        let name_bytes = &line[..colon];
        if name_bytes.is_empty() || !name_bytes.iter().copied().all(is_tchar) {
            return Err(Error::InvalidResponse(
                "response header name is empty or contains invalid bytes".to_owned(),
            ));
        }
        if entries.len() >= max_headers {
            return Err(Error::TooManyHeaders {
                count: entries.len() + 1,
                max: max_headers,
            });
        }

        let trimmed = trim_ows(&line[colon + 1..]);
        if !is_valid_field_value(trimmed) {
            return Err(Error::InvalidResponse(
                "response header value contains disallowed control byte".to_owned(),
            ));
        }

        // `is_tchar` guarantees `name_bytes` is pure ASCII.
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| Error::InvalidResponse("response header name is not UTF-8".to_owned()))?;

        if !connect_2xx {
            if name.eq_ignore_ascii_case("transfer-encoding") {
                if version == HttpVersion::Http10 {
                    return Err(Error::InvalidResponse(
                        "Transfer-Encoding is not permitted in HTTP/1.0 responses".to_owned(),
                    ));
                }
                parse_transfer_encoding(trimmed, &mut transfer_encoding)?;
            } else if name.eq_ignore_ascii_case("content-length") {
                parse_content_length(trimmed, &mut content_length)?;
            }
        }

        entries.push((name.to_owned(), decode_field_text(trimmed)));
    }

    // RFC 9112 section 6.3 and RFC 9110 section 9.3.6: 1xx, 204, 304, and 2xx CONNECT responses
    // never carry a message body.
    let is_bodyless = connect_2xx || matches!(status, 100..=199 | 204 | 304);
    let framing = match (transfer_encoding, content_length) {
        (TeState::Chunked | TeState::Unsupported(_), Some(_)) => {
            return Err(Error::InvalidResponse(
                "response contains both Transfer-Encoding and Content-Length".to_owned(),
            ));
        }
        (TeState::Chunked | TeState::Unsupported(_), None) if is_bodyless => BodyFraming::None,
        (TeState::Chunked, None) => BodyFraming::Chunked,
        (TeState::Unsupported(codings), None) => {
            return Err(Error::InvalidResponse(format!(
                "unsupported Transfer-Encoding: {}",
                codings.join(", ")
            )));
        }
        (TeState::None, _) if is_bodyless => BodyFraming::None,
        (TeState::None, Some(len)) => BodyFraming::ContentLength(len),
        (TeState::None, None) => BodyFraming::UntilEof,
    };

    Ok(ParsedHead {
        version,
        status,
        reason,
        headers: Headers::from_entries(entries),
        content_length,
        framing,
    })
}

/// Reads and parses response heads from `reader`, skipping up to `MAX_INTERIM_RESPONSES` `1xx`
/// interim responses (other than `101 Switching Protocols`).
pub(crate) fn read_final_response_head(
    reader: &mut dyn Read,
    seed: &mut Vec<u8>,
    max_header_bytes: usize,
    max_headers: usize,
) -> Result<ParsedHead> {
    read_response_head_inner(reader, seed, max_header_bytes, max_headers, false)
}

/// Reads and parses `CONNECT` response heads from `reader`, skipping up to
/// `MAX_INTERIM_RESPONSES` `1xx` interim responses (other than `101 Switching Protocols`) and
/// ignoring `Transfer-Encoding` / `Content-Length` on `2xx` responses per RFC 9110 section 9.3.6.
pub(crate) fn read_connect_response_head(
    reader: &mut dyn Read,
    seed: &mut Vec<u8>,
    max_header_bytes: usize,
    max_headers: usize,
) -> Result<ParsedHead> {
    read_response_head_inner(reader, seed, max_header_bytes, max_headers, true)
}

fn read_response_head_inner(
    reader: &mut dyn Read,
    seed: &mut Vec<u8>,
    max_header_bytes: usize,
    max_headers: usize,
    is_connect: bool,
) -> Result<ParsedHead> {
    let mut interim_count = 0usize;
    loop {
        let raw = read_head(reader, seed, max_header_bytes)?;
        let parsed = parse_response_head_inner(&raw, max_headers, is_connect)?;
        if (100..=199).contains(&parsed.status) && parsed.status != 101 {
            interim_count += 1;
            if interim_count > MAX_INTERIM_RESPONSES {
                return Err(Error::InvalidResponse(
                    "too many 1xx interim responses".to_owned(),
                ));
            }
            continue;
        }
        return Ok(parsed);
    }
}

fn parse_status_line(line: &[u8]) -> Result<(HttpVersion, u16, String)> {
    if line.len() < 12 {
        return Err(Error::InvalidResponse(
            "HTTP status line is too short".to_owned(),
        ));
    }
    let version = match &line[..8] {
        b"HTTP/1.1" => HttpVersion::Http11,
        b"HTTP/1.0" => HttpVersion::Http10,
        _ => {
            return Err(Error::InvalidResponse(
                "unsupported or malformed HTTP version in status line".to_owned(),
            ));
        }
    };
    if line[8] != b' ' {
        return Err(Error::InvalidResponse(
            "expected SP after HTTP version in status line".to_owned(),
        ));
    }
    let code_bytes = &line[9..12];
    if !code_bytes.iter().all(u8::is_ascii_digit) {
        return Err(Error::InvalidResponse(
            "HTTP status code must be three ASCII digits".to_owned(),
        ));
    }
    let status = u16::from(code_bytes[0] - b'0') * 100
        + u16::from(code_bytes[1] - b'0') * 10
        + u16::from(code_bytes[2] - b'0');
    if !(100..=599).contains(&status) {
        return Err(Error::InvalidResponse(format!(
            "HTTP status code out of range: {status}"
        )));
    }

    let reason_bytes = if line.len() == 12 {
        &[][..]
    } else if line[12] == b' ' {
        &line[13..]
    } else {
        return Err(Error::InvalidResponse(
            "expected SP or CRLF after HTTP status code".to_owned(),
        ));
    };
    if !is_valid_field_value(reason_bytes) {
        return Err(Error::InvalidResponse(
            "HTTP reason phrase contains disallowed control byte".to_owned(),
        ));
    }
    let reason = decode_field_text(reason_bytes);

    Ok((version, status, reason))
}

/// Decodes incoming RFC 9110 field text as UTF-8 when valid, otherwise widening each byte
/// (including `obs-text` `0x80..=0xFF`) to its ISO-8859-1 Unicode scalar value.
fn decode_field_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().copied().map(char::from).collect(),
    }
}

fn parse_transfer_encoding(value: &[u8], state: &mut TeState) -> Result<()> {
    let mut saw_token = false;
    for part in value.split(|&b| b == b',') {
        let token = trim_ows(part);
        if token.is_empty() {
            continue;
        }
        if !token.iter().copied().all(is_tchar) {
            return Err(Error::InvalidResponse(
                "malformed Transfer-Encoding header".to_owned(),
            ));
        }
        saw_token = true;
        match state {
            TeState::None if token.eq_ignore_ascii_case(b"chunked") => {
                *state = TeState::Chunked;
            }
            TeState::None => {
                *state = TeState::Unsupported(vec![ascii_token_lower(token)?]);
            }
            TeState::Chunked => {
                *state =
                    TeState::Unsupported(vec!["chunked".to_owned(), ascii_token_lower(token)?]);
            }
            TeState::Unsupported(codings) => {
                codings.push(ascii_token_lower(token)?);
            }
        }
    }
    if !saw_token {
        return Err(Error::InvalidResponse(
            "malformed Transfer-Encoding header".to_owned(),
        ));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn ascii_token_lower(token: &[u8]) -> Result<String> {
    std::str::from_utf8(token)
        .map(str::to_ascii_lowercase)
        .map_err(|_| Error::InvalidResponse("malformed Transfer-Encoding header".to_owned()))
}

fn parse_content_length(value: &[u8], slot: &mut Option<u64>) -> Result<()> {
    for part in value.split(|&b| b == b',') {
        let digits = trim_ows(part);
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
            return Err(Error::InvalidResponse(
                "malformed Content-Length header".to_owned(),
            ));
        }
        let parsed = std::str::from_utf8(digits)
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| Error::InvalidResponse("Content-Length overflows u64".to_owned()))?;
        if let Some(prev) = *slot
            && prev != parsed
        {
            return Err(Error::InvalidResponse(format!(
                "conflicting Content-Length headers ({prev} vs {parsed})"
            )));
        }
        *slot = Some(parsed);
    }
    Ok(())
}

pub(crate) fn find_crlf(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 2 {
        return None;
    }
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let mut mask = eq_byte(u64::from_le_bytes(*chunk), b'\r');
        while mask != 0 {
            let pos = idx * 8 + (mask.trailing_zeros() >> 3) as usize;
            if bytes.get(pos + 1) == Some(&b'\n') {
                return Some(pos);
            }
            mask &= mask - 1;
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b == b'\r' {
            let pos = base + idx;
            if bytes.get(pos + 1) == Some(&b'\n') {
                return Some(pos);
            }
        }
    }
    None
}
