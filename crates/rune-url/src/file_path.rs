//! Conversion between `file://` URLs and filesystem paths (Unix, Windows drive letters, and UNC).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::str;
use std::path::{Path, PathBuf};

use crate::Url;
use crate::host::{Host, HostInternal, parse_host};
use crate::parser::builder::{ParsedPath, UrlBuilder};
use crate::percent::{AsciiSet, SPECIAL_PATH_SEGMENT, append_percent_encoded, percent_decode_str};

/// Path-segment encode set for `file://` URLs (`SPECIAL_PATH_SEGMENT` plus `|`, so segments such
/// as `/C|` or `\\fileserver\C|` stay percent-encoded instead of being read as Windows drives).
const FILE_PATH_SEGMENT: &AsciiSet = &SPECIAL_PATH_SEGMENT.add(b'|');

fn encode_file_segment(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    append_percent_encoded(&mut out, bytes, FILE_PATH_SEGMENT);
    out
}

fn finish_file_url(host: Option<Host<String>>, segments: Vec<String>) -> Result<Url, ()> {
    let mut builder = UrlBuilder::new();
    builder.scheme = String::from("file");
    match host {
        Some(host) => builder.set_parsed_host(host),
        None => builder.clear_host(true),
    }
    builder.path = ParsedPath::List(segments);
    builder.finish().map_err(|_| ())
}

/// Converts an absolute platform-native filesystem path into a `file://` [`Url`].
///
/// Returns `Err(())` for relative paths, paths containing NUL bytes, non-UTF-8 paths on Windows,
/// or unsupported targets (such as `wasm32`).
#[cfg(unix)]
pub(crate) fn from_file_path(path: &Path) -> Result<Url, ()> {
    use std::os::unix::ffi::OsStrExt;
    from_unix_bytes(path.as_os_str().as_bytes())
}

#[cfg(windows)]
pub(crate) fn from_file_path(path: &Path) -> Result<Url, ()> {
    let raw = path.to_str().ok_or(())?;
    from_windows_str(raw)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn from_file_path(_path: &Path) -> Result<Url, ()> {
    Err(())
}

/// Converts a `file://` [`Url`] into a platform-native filesystem [`PathBuf`].
#[cfg(unix)]
pub(crate) fn to_file_path(url: &Url) -> Result<PathBuf, ()> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    to_unix_bytes(url).map(|bytes| PathBuf::from(OsString::from_vec(bytes)))
}

#[cfg(windows)]
pub(crate) fn to_file_path(url: &Url) -> Result<PathBuf, ()> {
    to_windows_string(url).map(PathBuf::from)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn to_file_path(_url: &Url) -> Result<PathBuf, ()> {
    Err(())
}

/// Converts an absolute platform-native directory path into a `file://` [`Url`] ending with `/`.
pub(crate) fn from_directory_path(path: &Path) -> Result<Url, ()> {
    let mut url = from_file_path(path)?;
    if !url.path().ends_with('/') {
        let mut next = String::with_capacity(url.path().len() + 1);
        next.push_str(url.path());
        next.push('/');
        url.set_path(&next);
    }
    Ok(url)
}

/// Converts an absolute POSIX path (`/...`) byte slice into a `file:///` [`Url`].
pub(crate) fn from_unix_bytes(bytes: &[u8]) -> Result<Url, ()> {
    if bytes.first() != Some(&b'/') || bytes.contains(&0) {
        return Err(());
    }
    let mut segments = Vec::new();
    let mut parts = bytes[1..].split(|&b| b == b'/').peekable();
    while let Some(segment) = parts.next() {
        let is_last = parts.peek().is_none();
        if segment == b"." {
            if is_last {
                segments.push(String::new());
            }
        } else if segment == b".." {
            segments.pop();
            if is_last {
                segments.push(String::new());
            }
        } else {
            segments.push(encode_file_segment(segment));
        }
    }
    if segments.is_empty() {
        segments.push(String::new());
    }
    finish_file_url(None, segments)
}

/// Converts a local `file://` [`Url`] (empty or `localhost` host) into raw POSIX path bytes.
pub(crate) fn to_unix_bytes(url: &Url) -> Result<Vec<u8>, ()> {
    if url.scheme() != "file" || url.host != HostInternal::None {
        return Err(());
    }
    let path = url.path();
    let rest = path.strip_prefix('/').ok_or(())?;
    let mut out = Vec::with_capacity(path.len());
    for segment in rest.split('/') {
        let decoded = percent_decode_str(segment).decode_strict().ok_or(())?;
        if decoded.iter().any(|&b| matches!(b, b'\0' | b'/')) {
            return Err(());
        }
        out.push(b'/');
        out.extend_from_slice(&decoded);
    }
    Ok(out)
}

/// Converts a local `file://` [`Url`] into a UTF-8 POSIX path string.
pub(crate) fn to_unix_string(url: &Url) -> Result<String, ()> {
    String::from_utf8(to_unix_bytes(url)?).map_err(|_| ())
}

/// Converts an absolute Windows path (drive letter `C:\...` / `C:/...` or UNC `\\server\share\...`,
/// including optional `\\?\` and `\\?\UNC\` verbatim prefixes) into a `file://` [`Url`].
pub(crate) fn from_windows_str(path: &str) -> Result<Url, ()> {
    if path.is_empty() || path.contains('\0') {
        return Err(());
    }
    let (normalized, is_verbatim) = match path.strip_prefix(r"\\?\") {
        Some(rest) => {
            if rest.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("UNC"))
                && rest.as_bytes().get(3).is_some_and(|&b| matches!(b, b'\\' | b'/'))
            {
                return from_windows_unc(&rest[4..]);
            }
            (rest, true)
        }
        None => (path, false),
    };
    if !is_verbatim
        && let Some(unc) = normalized
            .strip_prefix(r"\\")
            .or_else(|| normalized.strip_prefix("//"))
    {
        return from_windows_unc(unc);
    }
    let bytes = normalized.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        let mut drive = String::with_capacity(2);
        drive.push(bytes[0] as char);
        drive.push(':');
        let mut segments = vec![drive];
        let rest = &normalized[3..];
        if !rest.is_empty() {
            push_normalized_windows_tail(&mut segments, rest)?;
        }
        if segments.len() == 1 {
            segments.push(String::new());
        }
        return finish_file_url(None, segments);
    }
    Err(())
}

fn push_normalized_windows_tail(segments: &mut Vec<String>, tail: &str) -> Result<(), ()> {
    let root = segments.len();
    let mut parts = tail.split(['\\', '/']).peekable();
    while let Some(seg) = parts.next() {
        if seg.contains(':') {
            return Err(());
        }
        let is_last = parts.peek().is_none();
        if seg == "." {
            if is_last {
                segments.push(String::new());
            }
        } else if seg == ".." {
            if segments.len() > root {
                segments.pop();
            }
            if is_last {
                segments.push(String::new());
            }
        } else {
            segments.push(encode_file_segment(seg.as_bytes()));
        }
    }
    Ok(())
}

fn is_dot_only(host: &str) -> bool {
    !host.is_empty() && host.bytes().all(|b| b == b'.')
}

fn from_windows_unc(unc_body: &str) -> Result<Url, ()> {
    let (raw_host, rest) = unc_body.split_once(['\\', '/']).ok_or(())?;
    if matches!(raw_host, "" | "?")
        || is_dot_only(raw_host)
        || raw_host.contains('%')
        || rest.is_empty()
        || rest.starts_with(['\\', '/'])
    {
        return Err(());
    }
    let host = parse_host(raw_host, false).map_err(|_| ())?;
    match &host {
        Host::Ipv6(_) => return Err(()),
        Host::Domain(domain) if domain == "localhost" || is_dot_only(domain) => return Err(()),
        Host::Domain(_) | Host::Ipv4(_) => {}
    }
    let (share, tail) = match rest.split_once(['\\', '/']) {
        Some((share, tail)) => (share, Some(tail)),
        None => (rest, None),
    };
    if matches!(share, "" | "." | "..") || share.contains(':') {
        return Err(());
    }
    let mut segments = vec![encode_file_segment(share.as_bytes())];
    if let Some(tail) = tail {
        push_normalized_windows_tail(&mut segments, tail)?;
    }
    finish_file_url(Some(host), segments)
}

fn push_windows_segment(out: &mut String, segment: &str) -> Result<(), ()> {
    let decoded = percent_decode_str(segment).decode_strict().ok_or(())?;
    if decoded
        .iter()
        .any(|&b| matches!(b, b'\0' | b'/' | b'\\' | b':'))
    {
        return Err(());
    }
    let text = str::from_utf8(&decoded).map_err(|_| ())?;
    out.push('\\');
    out.push_str(text);
    Ok(())
}

/// Converts a `file://` [`Url`] into a Windows drive-letter (`C:\...`) or UNC (`\\server\share\...`)
/// path string.
pub(crate) fn to_windows_string(url: &Url) -> Result<String, ()> {
    if url.scheme() != "file" {
        return Err(());
    }
    let path = url.path();
    let rest = path.strip_prefix('/').ok_or(())?;
    let mut segs = rest.split('/');
    match url.host {
        HostInternal::Domain | HostInternal::Ipv4(_) => {
            let host = url.host_str().filter(|h| !h.is_empty()).ok_or(())?;
            if is_dot_only(host) {
                return Err(());
            }
            let share = segs.next().ok_or(())?;
            if matches!(share, "" | "." | "..") {
                return Err(());
            }
            let mut out = String::with_capacity(2 + host.len() + path.len());
            out.push_str(r"\\");
            out.push_str(host);
            push_windows_segment(&mut out, share)?;
            for seg in segs {
                push_windows_segment(&mut out, seg)?;
            }
            Ok(out)
        }
        HostInternal::None => {
            let drive = segs.next().ok_or(())?;
            let b = drive.as_bytes();
            if b.len() != 2 || !b[0].is_ascii_alphabetic() || !matches!(b[1], b':' | b'|') {
                return Err(());
            }
            let mut out = String::with_capacity(rest.len() + 1);
            out.push(b[0] as char);
            out.push(':');
            let mut has_tail = false;
            for seg in segs {
                has_tail = true;
                push_windows_segment(&mut out, seg)?;
            }
            if !has_tail {
                out.push('\\');
            }
            Ok(out)
        }
        HostInternal::Ipv6(_) => Err(()),
    }
}
