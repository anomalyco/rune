//! Media targets accepted by Media Foundation, validated before anything loads or touches the
//! network or filesystem.

use super::super::source::looks_like_hls_url;
use super::super::{MediaSource, MediaStream};
use crate::win_com::{wide_nul, wide_os_nul};
use std::path::{Component, Path, PathBuf, Prefix};

/// Diagnostic returned when a Windows Media Foundation target is a remote HLS playlist URL.
pub(super) const HLS_UNSUPPORTED_ERROR: &str =
    "HLS (.m3u8) is not supported by Windows Media Foundation; use progressive MP4/WebM or Player::stream";

/// Returns an explicit error when `ext` (lowercase, no leading dot) cannot be played from a
/// non-seekable, unknown-length live `IMFByteStream` on Windows Media Foundation.
pub(super) const LIVE_SEGMENTS_UNSUPPORTED_ERROR: &str = "segment-based live streams (MediaStream::live_segments) are currently supported on macOS and iOS; use MediaStream::live on Windows";

pub(super) fn unsupported_live_container(ext: &str) -> Option<String> {
    let lower = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    if lower.is_empty() {
        return Some("in-memory media has no container extension".into());
    }
    match lower.as_str() {
        "flv" | "f4v" => Some(format!(
            "live .{lower} streams aren't supported on Windows (Media Foundation has no FLV demuxer); transmux to MPEG-TS (.ts)"
        )),
        "mp4" | "m4v" | "mp4v" | "mov" | "qt" | "m4a" | "m4b" | "m4p" | "3gp" | "3g2" | "3gp2" | "3gpp" => Some(format!(
            "live .{lower} byte streams aren't supported on Windows (Media Foundation's MP4/MOV source requires a seekable, known-length stream); transmux to MPEG-TS (.ts) or pass a finite MediaStream"
        )),
        "ogg" | "oga" | "ogv" | "opus" | "spx" | "webm" | "weba" | "mkv" | "mka" | "mk3d" => Some(format!(
            "live .{lower} byte streams aren't supported on Windows (requires a finite or seekable stream); transmux to MPEG-TS (.ts) or pass a finite MediaStream"
        )),
        _ => None,
    }
}

/// Returns `true` when `url` is a remote `http(s)://` URL whose path ends in `.m3u8`.
pub(super) fn is_remote_hls_url(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://")) && looks_like_hls_url(url)
}

/// Validated media target before Media Foundation loads or touches the network/filesystem.
pub(super) enum Target {
    /// NUL-terminated UTF-16 absolute local path and lowercase container extension.
    Local { path: Vec<u16>, ext: String },
    /// NUL-terminated UTF-16 HTTP(S) URL.
    Remote(Vec<u16>),
    Stream { stream: MediaStream, ext: String },
}

impl Target {
    pub(super) fn from_source(source: &MediaSource) -> Result<Self, String> {
        match source {
            MediaSource::File(path) => {
                let (path, ext) = validate_local_file(path)?;
                Ok(Self::Local { path, ext })
            }
            MediaSource::Url(url) if url.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("file:")) => {
                let path = parse_file_url(url)?;
                let (path, ext) = validate_local_file(&path)?;
                Ok(Self::Local { path, ext })
            }
            MediaSource::Url(url) if url.starts_with("http://") || url.starts_with("https://") => {
                if looks_like_hls_url(url) {
                    return Err(HLS_UNSUPPORTED_ERROR.to_owned());
                }
                Ok(Self::Remote(wide_nul(url.as_str())))
            }
            MediaSource::Url(url) => Err(url_err_cold("unsupported URL", url)),
            MediaSource::Stream(stream) => {
                // Validate the borrowed extension first; lowercase it into an owned `String` once.
                let ext = stream.ext();
                if ext.is_empty() {
                    return Err("in-memory media has no container extension".into());
                }
                if stream.is_live_segments() {
                    return Err(LIVE_SEGMENTS_UNSUPPORTED_ERROR.to_owned());
                }
                if stream.is_live()
                    && let Some(err) = unsupported_live_container(ext)
                {
                    return Err(err);
                }
                Ok(Self::Stream { stream: stream.clone(), ext: ext.to_ascii_lowercase() })
            }
        }
    }
}

/// Validates that `path` is a plain local disk file with a direct media container extension
/// before touching disk or Media Foundation. Refuses UNC shares, Win32/NT device namespaces,
/// embedded URL schemes, NTFS alternate data streams, reserved DOS device names, trailing
/// dots/spaces, and shortcut/playlist redirectors (`.url`, `.lnk`, `.asx`, `.m3u8`, etc.).
fn validate_local_file(path: &Path) -> Result<(Vec<u16>, String), String> {
    let raw = path.to_str().ok_or_else(|| path_err_cold("unsupported local path", path))?;
    if raw.is_empty() || raw.chars().any(char::is_control) || raw.contains(['?', '*']) {
        return Err(path_err_cold("unsupported local path", path));
    }
    if has_unc_or_device_prefix(raw) || has_unc_or_device_prefix(raw.trim_start()) {
        return Err(path_err_cold("local media must be a plain local file path", path));
    }
    if !has_valid_local_colons(raw) {
        return Err(path_err_cold("local media must be a plain local file path", path));
    }
    for component in Path::new(raw).components() {
        match component {
            Component::Prefix(prefix) if matches!(prefix.kind(), Prefix::Disk(_)) => {}
            Component::Prefix(_) => return Err(path_err_cold("local media must be a plain local file path", path)),
            Component::Normal(seg) => {
                let Some(seg) = seg.to_str() else {
                    return Err(path_err_cold("unsupported local path", path));
                };
                if seg.ends_with(['.', ' ']) || is_dos_device_name(seg) {
                    return Err(path_err_cold("unsupported local path", path));
                }
            }
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
        }
    }
    let ext = local_media_extension(Path::new(raw))
        .ok_or_else(|| path_err_cold("unsupported local media file type", path))?;
    let abs = std::path::absolute(path).map_err(|e| format!("invalid local path: {e}"))?;
    let abs_str = abs.to_str().ok_or_else(|| path_err_cold("unsupported local path", path))?;
    let mut abs_components = abs.components();
    let is_plain_disk = matches!(abs_components.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        && matches!(abs_components.next(), Some(Component::RootDir));
    if !is_plain_disk || has_unc_or_device_prefix(abs_str) || !has_valid_local_colons(abs_str) {
        return Err(path_err_cold("local media must be a plain local file path", path));
    }
    let meta = std::fs::metadata(&abs).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => path_err_cold("no such file", path),
        _ => format!("can't open {}: {e}", path.display()),
    })?;
    if !meta.is_file() {
        return Err(path_err_cold("not a file", path));
    }
    Ok((wide_os_nul(abs.as_os_str()), ext))
}

/// `{what}: {path}` rejection messages, outlined off the validation fast path.
#[cold]
#[inline(never)]
fn path_err_cold(what: &str, path: &Path) -> String {
    format!("{what}: {}", path.display())
}

#[cold]
#[inline(never)]
fn url_err_cold(what: &str, url: &str) -> String {
    [what, ": ", url].concat()
}

fn has_unc_or_device_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    let two_seps = bytes.len() >= 2 && matches!(bytes[0], b'\\' | b'/') && matches!(bytes[1], b'\\' | b'/');
    let nt_prefix = bytes.len() >= 3
        && matches!(bytes[0], b'\\' | b'/')
        && bytes[1] == b'?'
        && bytes[2] == b'?'
        && (bytes.len() == 3 || matches!(bytes[3], b'\\' | b'/'));
    two_seps || nt_prefix
}

/// Only a single leading drive letter (`X:\` or `X:/`) may contain `:`; any other `:` indicates
/// a URL scheme (`http:`, `file:`, `mms:`, `rtsp:`), a drive-relative path, or an NTFS ADS.
fn has_valid_local_colons(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut colons = bytes.iter().enumerate().filter_map(|(i, &b)| (b == b':').then_some(i));
    let Some(first) = colons.next() else { return true };
    if colons.next().is_some() {
        return false;
    }
    first == 1 && bytes[0].is_ascii_alphabetic() && matches!(bytes.get(2), Some(b'\\' | b'/'))
}

fn is_dos_device_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment).trim_end_matches(' ');
    let bytes = stem.as_bytes();
    if bytes.len() <= 7 {
        let mut upper = [0u8; 7];
        let dst = &mut upper[..bytes.len()];
        dst.copy_from_slice(bytes);
        dst.make_ascii_uppercase();
        if matches!(
            &*dst,
            b"CON" | b"PRN" | b"AUX" | b"NUL" | b"CONIN$" | b"CONOUT$" | b"CLOCK$"
                | b"COM1" | b"COM2" | b"COM3" | b"COM4" | b"COM5" | b"COM6" | b"COM7" | b"COM8" | b"COM9"
                | b"LPT1" | b"LPT2" | b"LPT3" | b"LPT4" | b"LPT5" | b"LPT6" | b"LPT7" | b"LPT8" | b"LPT9"
        ) {
            return true;
        }
    }
    matches!(
        stem,
        "COM¹" | "COM²" | "COM³" | "LPT¹" | "LPT²" | "LPT³"
            | "com¹" | "com²" | "com³" | "lpt¹" | "lpt²" | "lpt³"
    )
}

/// Direct self-contained media container extensions accepted for local files on Windows.
/// Redirectors, shortcuts, and playlists (`.url`, `.lnk`, `.asx`, `.wax`, `.wvx`, `.wmx`, `.wpl`,
/// `.m3u`, `.m3u8`, `.pls`, `.qtl`, `.ram`, `.smil`, `.smi`, `.sami`, `.nsc`, `.xspf`, `.mpd`,
/// `.ism`, `.isml`, `.f4m`, `.sdp`) are refused before touching Media Foundation.
fn local_media_extension(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let raw_ext = name.rsplit_once('.')?.1;
    let bytes = raw_ext.as_bytes();
    if bytes.is_empty() || bytes.len() > 4 {
        return None;
    }
    let mut lower = [0u8; 4];
    let dst = &mut lower[..bytes.len()];
    dst.copy_from_slice(bytes);
    dst.make_ascii_lowercase();
    let known = matches!(
        &*dst,
        b"mp4" | b"m4v" | b"mp4v" | b"mov" | b"webm" | b"mkv" | b"mk3d" | b"avi" | b"wmv"
            | b"mpg" | b"mpeg" | b"mp2v" | b"m2t" | b"m2ts" | b"mts" | b"ts" | b"tts" | b"vob" | b"mod" | b"tod"
            | b"3gp" | b"3g2" | b"3gp2" | b"3gpp" | b"uvu" | b"ogv"
            | b"mp3" | b"mpa" | b"m4a" | b"aac" | b"adt" | b"adts" | b"ac3" | b"ec3" | b"amr"
            | b"wav" | b"aif" | b"aiff" | b"flac" | b"ogg" | b"oga" | b"opus" | b"mka" | b"weba" | b"wma"
    );
    // Every known extension is ASCII, so the lowercased stack bytes are the owned extension: one
    // copy, with no second lowercase pass over `raw_ext`.
    if !known {
        return None;
    }
    std::str::from_utf8(dst).ok().map(str::to_owned)
}

/// Converts a local `file:///X:/...` or `file://localhost/X:/...` URL to a local Windows path,
/// refusing remote hosts, UNC escapes, queries, fragments, and malformed percent escapes.
fn parse_file_url(url: &str) -> Result<PathBuf, String> {
    let rest = url
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("file://"))
        .map(|_| &url[7..])
        .ok_or_else(|| url_err_cold("unsupported file URL", url))?;
    let after_host = if let Some(s) = rest.strip_prefix('/') {
        s
    } else if rest.get(..10).is_some_and(|p| p.eq_ignore_ascii_case("localhost/")) {
        &rest[10..]
    } else {
        return Err(url_err_cold("remote file URL isn't supported", url));
    };
    if after_host.starts_with(['/', '\\']) || after_host.contains(['?', '#']) {
        return Err(url_err_cold("unsupported file URL", url));
    }
    let decoded = percent_decode(after_host).ok_or_else(|| url_err_cold("invalid file URL encoding", url))?;
    if decoded.starts_with(['/', '\\']) {
        return Err(url_err_cold("remote file URL isn't supported", url));
    }
    let path = if decoded.as_bytes().contains(&b'/') {
        decoded.replace('/', "\\")
    } else {
        decoded
    };
    Ok(PathBuf::from(path))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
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
    String::from_utf8(out).ok()
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;
