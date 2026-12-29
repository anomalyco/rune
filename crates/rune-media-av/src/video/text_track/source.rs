//! Native WebVTT source loader for `Player::add_text_track`: `data:text/vtt` URLs, local
//! `file://` URLs, and local regular filesystem paths. Network schemes are intentionally rejected.

use super::MAX_WEBVTT_BYTES;
use std::fs::OpenOptions;
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// Maximum byte length accepted for a percent-decoded local `file://` URL path.
const MAX_FILE_URL_PATH_BYTES: usize = 32 * 1024;

/// Format hint inferred from a native subtitle source's MIME type (for `data:` URLs) or left to
/// header sniffing (for local files).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SourceFormat {
    Auto,
    WebVtt,
    Ass,
}

/// Loads UTF-8 WebVTT or ASS/SSA text from a local path, local `file://` URL, or `data:` URL
/// (`text/vtt`, `text/x-ssa`, `text/x-ass`, `text/ass`, `text/ssa`), returning
/// `(normalized_key, text, format_hint)`. Returns `None` for empty strings, network schemes,
/// remote `file://` hosts, symlinks/non-regular files, oversized payloads, or invalid UTF-8.
pub(super) fn load_native_track_source(url: &str) -> Option<(String, String, SourceFormat)> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    if starts_with_ignore_ascii_case(trimmed, "data:") {
        let (text, fmt) = parse_data_track_url(trimmed)?;
        return Some((trimmed.to_owned(), text, fmt));
    }
    if starts_with_ignore_ascii_case(trimmed, "file:") {
        let path = parse_file_url_to_path(trimmed)?;
        let text = read_local_vtt(&path)?;
        return Some((trimmed.to_owned(), text, SourceFormat::Auto));
    }
    if has_unsupported_scheme(trimmed)
        || trimmed.starts_with("\\\\")
        || trimmed.starts_with("//")
    {
        return None;
    }
    let text = read_local_vtt(Path::new(trimmed))?;
    Some((trimmed.to_owned(), text, SourceFormat::Auto))
}

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Returns `true` if `s` starts with an RFC 3986 URI scheme other than a single-letter Windows
/// drive prefix (such as `C:\subs.vtt` or `C:/subs.vtt`).
fn has_unsupported_scheme(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    let Some(colon) = bytes.iter().position(|&b| b == b':') else {
        return false;
    };
    if colon == 0 || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    bytes[1..colon]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Decodes a `data:text/vtt` URL (percent-encoded or `;base64`, optional UTF-8 charset).
#[cfg(test)]
pub(super) fn parse_data_vtt_url(url: &str) -> Option<String> {
    let (text, fmt) = parse_data_track_url(url)?;
    (fmt == SourceFormat::WebVtt).then_some(text)
}

/// Decodes a `data:` subtitle URL (`text/vtt`, `text/x-ssa`, `text/x-ass`, `text/ass`, or
/// `text/ssa`; percent-encoded or `;base64`, optional UTF-8 charset).
fn parse_data_track_url(url: &str) -> Option<(String, SourceFormat)> {
    if !starts_with_ignore_ascii_case(url, "data:") {
        return None;
    }
    let (meta, payload) = url[5..].split_once(',')?;
    let mut parts = meta.split(';').map(str::trim);
    let mime = parts.next()?;
    let fmt = if mime.eq_ignore_ascii_case("text/vtt") {
        SourceFormat::WebVtt
    } else if mime.eq_ignore_ascii_case("text/x-ssa")
        || mime.eq_ignore_ascii_case("text/x-ass")
        || mime.eq_ignore_ascii_case("text/ass")
        || mime.eq_ignore_ascii_case("text/ssa")
    {
        SourceFormat::Ass
    } else {
        return None;
    };
    let params: Vec<&str> = parts.collect();
    let is_base64 = params.last().is_some_and(|p| p.eq_ignore_ascii_case("base64"));
    let param_end = if is_base64 { params.len() - 1 } else { params.len() };
    for &param in &params[..param_end] {
        if param.is_empty() {
            continue;
        }
        let (key, value) = param.split_once('=')?;
        if key.trim().eq_ignore_ascii_case("charset")
            && !value.trim().eq_ignore_ascii_case("utf-8")
            && !value.trim().eq_ignore_ascii_case("utf8")
        {
            return None;
        }
    }
    let bytes = if is_base64 {
        decode_base64_bounded(payload, MAX_WEBVTT_BYTES)?
    } else {
        percent_decode_bounded(payload, MAX_WEBVTT_BYTES)?
    };
    String::from_utf8(bytes).ok().map(|text| (text, fmt))
}

/// Converts a local `file:///...` or `file://localhost/...` URL into a local filesystem path,
/// rejecting remote hosts, UNC escapes, queries, fragments, NUL bytes, and malformed escapes.
pub(in crate::video) fn parse_file_url_to_path(url: &str) -> Option<PathBuf> {
    if !starts_with_ignore_ascii_case(url, "file://") {
        return None;
    }
    let rest = &url[7..];
    let after_host = if let Some(stripped) = rest.strip_prefix('/') {
        stripped
    } else if starts_with_ignore_ascii_case(rest, "localhost/") {
        &rest[10..]
    } else {
        return None;
    };
    if after_host.is_empty()
        || after_host.starts_with(['/', '\\'])
        || after_host.contains(['?', '#'])
    {
        return None;
    }
    let bytes = percent_decode_bounded(after_host, MAX_FILE_URL_PATH_BYTES)?;
    let decoded = String::from_utf8(bytes).ok()?;
    if decoded.is_empty() || decoded.contains('\0') || decoded.starts_with(['/', '\\']) {
        return None;
    }
    #[cfg(target_os = "windows")]
    {
        let path = if decoded.as_bytes().contains(&b'/') {
            decoded.replace('/', "\\")
        } else {
            decoded
        };
        Some(PathBuf::from(path))
    }
    #[cfg(not(target_os = "windows"))]
    {
        Some(PathBuf::from(format!("/{decoded}")))
    }
}

fn percent_decode_bounded(input: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.len() > max_bytes.saturating_mul(3) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len().min(max_bytes));
    let mut i = 0;
    while i < bytes.len() {
        if out.len() >= max_bytes {
            return None;
        }
        if bytes[i] == b'%' {
            let hi = (*bytes.get(i + 1)? as char).to_digit(16)? as u8;
            let lo = (*bytes.get(i + 2)? as char).to_digit(16)? as u8;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

fn base64_value(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub(super) fn decode_base64_bounded(input: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut pad = 0usize;
    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            pad += 1;
            if pad > 2 || qlen + pad > 4 {
                return None;
            }
            continue;
        }
        if pad > 0 {
            return None;
        }
        quad[qlen] = base64_value(b)?;
        qlen += 1;
        if qlen == 4 {
            if 3 > max_bytes - out.len() {
                return None;
            }
            out.push((quad[0] << 2) | (quad[1] >> 4));
            out.push((quad[1] << 4) | (quad[2] >> 2));
            out.push((quad[2] << 6) | quad[3]);
            qlen = 0;
        }
    }
    match (qlen, pad) {
        (0, 0) => Some(out),
        (2, 2) | (2, 0) => {
            if 1 > max_bytes - out.len() {
                return None;
            }
            out.push((quad[0] << 2) | (quad[1] >> 4));
            Some(out)
        }
        (3, 1) | (3, 0) => {
            if 2 > max_bytes - out.len() {
                return None;
            }
            out.push((quad[0] << 2) | (quad[1] >> 4));
            out.push((quad[1] << 4) | (quad[2] >> 2));
            Some(out)
        }
        _ => None,
    }
}

fn read_local_vtt(path: &Path) -> Option<String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // Darwin ABI: O_NOFOLLOW (0x0100) and O_NONBLOCK (0x0004).
        opts.custom_flags(0x0100 | 0x0004);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Win32 FILE_FLAG_OPEN_REPARSE_POINT (0x0020_0000) prevents symlink/junction traversal.
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
    }
    if meta.len() > MAX_WEBVTT_BYTES as u64 {
        return None;
    }
    let limit = (MAX_WEBVTT_BYTES as u64).saturating_add(1);
    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(limit).read_to_end(&mut buf).ok()?;
    if buf.len() > MAX_WEBVTT_BYTES {
        return None;
    }
    String::from_utf8(buf).ok()
}
