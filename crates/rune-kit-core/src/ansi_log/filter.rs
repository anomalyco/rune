//! Structured log helpers: OSC 8 hyperlinks, severity levels, timestamp detection, bare file-path
//! detection, and line filtering for [`AnsiLog`](super::AnsiLog).

use std::fmt;
use std::ops::Range;

/// One OSC 8 hyperlink UTF-8 byte span within an [`AnsiLine`](super::AnsiLine).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AnsiLink {
    pub start: usize,
    pub end: usize,
    pub uri: String,
}

/// Severity level detected on a log line, ordered from lowest (`Trace`) to highest (`Fatal`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Trace => "TRACE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Fatal => "FATAL",
        })
    }
}

/// One detected bare file-path reference (`path/to/file.ext[:line[:col]]`) inside a log line.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FilePathSpan {
    pub range: Range<usize>,
    pub path: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

/// Parses an accumulated OSC payload (`pending` starting with `ESC ]`) as an OSC 8 hyperlink.
///
/// Returns `Some(Some(uri))` when opening a valid hyperlink, `Some(None)` when closing one
/// (`8;...;`) or rejecting a disallowed URI (control characters, embedded or non-ASCII whitespace,
/// missing or invalid RFC 3986 scheme, or `javascript:` / `data:` / `vbscript:`, closing any
/// previously open link), and `None` when the sequence is not OSC 8.
pub(super) fn parse_osc8(pending: &[u8]) -> Option<Option<String>> {
    let body = pending.strip_prefix(b"\x1b]8;")?;
    let semi = body.iter().position(|&b| b == b';')?;
    let uri_bytes = &body[semi + 1..];
    if uri_bytes.is_empty() {
        return Some(None);
    }
    let Ok(raw) = std::str::from_utf8(uri_bytes) else {
        return Some(None);
    };
    if raw.chars().any(char::is_control) {
        return Some(None);
    }
    let uri = raw.trim_matches(' ');
    if uri.is_empty() || uri.chars().any(char::is_whitespace) {
        return Some(None);
    }
    let Some(colon) = uri.find([':', '/', '?', '#']) else {
        return Some(None);
    };
    if uri.as_bytes()[colon] != b':' {
        return Some(None);
    }
    let (scheme, rest) = uri.split_at(colon);
    let uri_body = &rest[1..];
    if scheme.len() < 2
        || uri_body.is_empty()
        || !scheme.as_bytes()[0].is_ascii_alphabetic()
        || !scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Some(None);
    }
    if scheme.eq_ignore_ascii_case("javascript")
        || scheme.eq_ignore_ascii_case("data")
        || scheme.eq_ignore_ascii_case("vbscript")
    {
        return Some(None);
    }
    Some(Some(uri.to_owned()))
}

/// Detects the first ASCII word-bounded log severity keyword in `line` (case-insensitive).
pub fn detect_log_level(line: &str) -> Option<LogLevel> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
        }
        let prev_ok = start == 0 || (!bytes[start - 1].is_ascii_alphanumeric() && bytes[start - 1] != b'_');
        let next_ok = i == bytes.len() || (!bytes[i].is_ascii_alphanumeric() && bytes[i] != b'_');
        if !prev_ok || !next_ok {
            continue;
        }
        let word = &line[start..i];
        let level = if word.eq_ignore_ascii_case("TRACE") {
            Some(LogLevel::Trace)
        } else if word.eq_ignore_ascii_case("DEBUG") || word.eq_ignore_ascii_case("DBG") {
            Some(LogLevel::Debug)
        } else if word.eq_ignore_ascii_case("INFO") {
            Some(LogLevel::Info)
        } else if word.eq_ignore_ascii_case("WARN") || word.eq_ignore_ascii_case("WARNING") {
            Some(LogLevel::Warn)
        } else if word.eq_ignore_ascii_case("ERROR") || word.eq_ignore_ascii_case("ERR") {
            Some(LogLevel::Error)
        } else if word.eq_ignore_ascii_case("FATAL")
            || word.eq_ignore_ascii_case("CRITICAL")
            || word.eq_ignore_ascii_case("PANIC")
        {
            Some(LogLevel::Fatal)
        } else {
            None
        };
        if level.is_some() {
            return level;
        }
    }
    None
}

fn is_digits(b: &[u8]) -> bool {
    !b.is_empty() && b.iter().all(u8::is_ascii_digit)
}

/// Detects a leading (optionally bracketed) ISO-8601 (`YYYY-MM-DD[T ]HH:MM:SS...`) or
/// `HH:MM:SS[.fff]` timestamp in `line`, returning its UTF-8 byte range.
pub fn detect_timestamp(line: &str) -> Option<Range<usize>> {
    let b = line.as_bytes();
    let mut start = b.iter().position(|&c| !c.is_ascii_whitespace())?;
    if b[start] == b'[' {
        start += 1;
    }
    let rem = b.get(start..)?;
    let (mut end, ok) = if rem.len() >= 19
        && is_digits(&rem[0..4])
        && rem[4] == b'-'
        && is_digits(&rem[5..7])
        && rem[7] == b'-'
        && is_digits(&rem[8..10])
        && matches!(rem[10], b'T' | b't' | b' ')
        && is_digits(&rem[11..13])
        && rem[13] == b':'
        && is_digits(&rem[14..16])
        && rem[16] == b':'
        && is_digits(&rem[17..19])
    {
        (start + 19, true)
    } else if rem.len() >= 8
        && is_digits(&rem[0..2])
        && rem[2] == b':'
        && is_digits(&rem[3..5])
        && rem[5] == b':'
        && is_digits(&rem[6..8])
    {
        (start + 8, true)
    } else {
        (0, false)
    };
    if !ok {
        return None;
    }
    if b.get(end) == Some(&b'.') || b.get(end) == Some(&b',') {
        let frac_start = end + 1;
        let mut f = frac_start;
        while f < b.len() && b[f].is_ascii_digit() {
            f += 1;
        }
        if f > frac_start {
            end = f;
        }
    }
    if matches!(b.get(end), Some(b'Z' | b'z')) {
        end += 1;
    } else if matches!(b.get(end), Some(b'+' | b'-')) && b.get(end + 1..end + 3).is_some_and(is_digits) {
        end += 3;
        if b.get(end) == Some(&b':') && b.get(end + 1..end + 3).is_some_and(is_digits) {
            end += 3;
        } else if b.get(end..end + 2).is_some_and(is_digits) {
            end += 2;
        }
    }
    Some(start..end)
}

/// Detects bare file paths (`dir/file.ext[:line[:col]]`) in `text`, skipping `scheme://` URLs.
pub fn detect_file_paths(text: &str) -> Vec<FilePathSpan> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len()
            && (bytes[i].is_ascii_whitespace()
                || matches!(
                    bytes[i],
                    b'(' | b'[' | b'{' | b')' | b']' | b'}' | b'"' | b'\'' | b'`' | b'<' | b'>' | b',' | b';'
                ))
        {
            i += 1;
        }
        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b')' | b']' | b'}' | b'"' | b'\'' | b'`' | b'>' | b',' | b';')
        {
            i += 1;
        }
        if i == start {
            break;
        }
        let mut end = i;
        while end > start && matches!(bytes[end - 1], b':' | b'.') {
            end -= 1;
        }
        let token = &text[start..end];
        if token.contains("://") || !token.contains(['/', '\\']) {
            continue;
        }
        let mut path_str = token;
        let mut line = None;
        let mut column = None;
        if let Some((rest, last)) = path_str.rsplit_once(':')
            && let Ok(n) = last.parse::<u32>()
        {
            if let Some((rest2, prev)) = rest.rsplit_once(':')
                && let Ok(l) = prev.parse::<u32>()
            {
                path_str = rest2;
                line = Some(l);
                column = Some(n);
            } else {
                path_str = rest;
                line = Some(n);
            }
        }
        let base = path_str.rsplit(['/', '\\']).next().unwrap_or("");
        if let Some((stem, ext)) = base.rsplit_once('.')
            && !stem.is_empty()
            && !ext.is_empty()
            && ext.len() <= 16
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            out.push(FilePathSpan { range: start..end, path: path_str.to_owned(), line, column });
        }
    }
    out
}
