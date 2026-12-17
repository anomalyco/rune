#![forbid(unsafe_code)]

//! Bounded temporary file/image byte staging, URL/text decoding, leaf filename sanitization, and
//! ordered batch assembly for iOS `UIDropInteraction`.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rune_transfer::clipboard::uri_list::{self, MAX_URL_BYTES};

use super::MAX_DROP_TEXT_BYTES;

/// Streaming copy buffer size for bounded file staging (64 KiB).
const COPY_CHUNK_BYTES: usize = 64 * 1024;

static DROP_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Validates and sanitizes a dropped non-file URL string via Rune's shared URL sanitizer
/// (`rune_transfer::clipboard::uri_list::sanitize_url`).
pub(crate) fn sanitize_dropped_url(raw: &str) -> Option<String> {
    uri_list::sanitize_url(raw).map(str::to_owned)
}

/// Decodes raw `public.url` bytes from `NSItemProvider`, enforcing [`MAX_URL_BYTES`] and the
/// shared drop batch `*remaining_budget`, and sanitizes the resulting URL.
pub(crate) fn decode_dropped_url_bytes_capped(
    mut bytes: &[u8],
    remaining_budget: &mut u64,
) -> Option<String> {
    while bytes.last() == Some(&0) {
        bytes = &bytes[..bytes.len() - 1];
    }
    let raw_len = bytes.len() as u64;
    if bytes.is_empty() || bytes.len() > MAX_URL_BYTES || raw_len > *remaining_budget {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let clean = sanitize_dropped_url(text)?;
    let charged = raw_len.max(clean.len() as u64);
    if charged > *remaining_budget {
        return None;
    }
    *remaining_budget = remaining_budget.saturating_sub(charged);
    Some(clean)
}

/// Decodes raw plain-text bytes from `NSItemProvider`, enforcing [`MAX_DROP_TEXT_BYTES`] and the
/// shared drop batch `*remaining_budget`.
pub(crate) fn decode_dropped_text_bytes_capped(
    mut bytes: &[u8],
    remaining_budget: &mut u64,
) -> Option<String> {
    while bytes.last() == Some(&0) {
        bytes = &bytes[..bytes.len() - 1];
    }
    let raw_len = bytes.len() as u64;
    if bytes.is_empty() || bytes.len() > MAX_DROP_TEXT_BYTES || raw_len > *remaining_budget {
        return None;
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    };
    if text.is_empty() {
        return None;
    }
    let charged = raw_len.max(text.len() as u64);
    if charged > *remaining_budget {
        return None;
    }
    *remaining_budget = remaining_budget.saturating_sub(charged);
    Some(text)
}

/// Strips directory segments, path separators, colons, control characters, and leading dots to
/// produce a safe single-component filename (capped at 120 chars).
pub(crate) fn sanitize_leaf_name(raw: &str) -> String {
    let tail = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut out = String::with_capacity(tail.len().min(120));
    for ch in tail.chars() {
        if !ch.is_control() && ch != ':' && ch != '\0' {
            out.push(ch);
            if out.len() >= 120 {
                break;
            }
        }
    }
    let trimmed = out.trim().trim_start_matches('.').trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        String::new()
    } else if trimmed.len() == out.len() {
        out
    } else {
        trimmed.to_owned()
    }
}

/// Chooses a safe single-component filename for a staged dropped file or image.
pub(crate) fn sanitize_drop_file_name(
    index: usize,
    suggested: Option<&str>,
    url_name: Option<&str>,
    fallback_ext: Option<&str>,
) -> String {
    let clean_url = url_name.map(sanitize_leaf_name).filter(|s| !s.is_empty());
    let url_ext = clean_url
        .as_deref()
        .and_then(|n| Path::new(n).extension())
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .map(str::to_owned);
    let clean_suggested = suggested.map(sanitize_leaf_name).filter(|s| !s.is_empty());

    match (clean_suggested, url_ext.as_deref().or(fallback_ext)) {
        (Some(name), Some(ext)) => {
            if let Some(existing_ext) = Path::new(&name).extension().and_then(|e| e.to_str())
                && !existing_ext.is_empty()
                && url_ext.is_none()
            {
                return name;
            }
            let stem = Path::new(&name)
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&name);
            format!("{stem}.{ext}")
        }
        (Some(name), None) => name,
        (None, Some(ext)) => {
            if let Some(u) = clean_url {
                if Path::new(&u).extension().is_some() {
                    u
                } else {
                    format!("{u}.{ext}")
                }
            } else {
                format!("drop-{}.{ext}", index + 1)
            }
        }
        (None, None) => clean_url.unwrap_or_else(|| format!("drop-{}", index + 1)),
    }
}

/// Creates a fresh temporary directory under `temp_dir()/rune-ios-drops/` for one drop batch.
pub(crate) fn create_drop_temp_dir() -> io::Result<PathBuf> {
    let seq = DROP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = crate::time::system_now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let dir = std::env::temp_dir()
        .join("rune-ios-drops")
        .join(format!("{}-{stamp}-{seq}", std::process::id()));
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        drop(fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)));
    }
    Ok(dir)
}

/// Picks a collision-free filename inside `dir` starting from `file_name`.
fn free_file_path(dir: &Path, file_name: &str) -> PathBuf {
    let initial = dir.join(file_name);
    if !initial.exists() {
        return initial;
    }
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("drop");
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty());
    let mut candidate = String::with_capacity(file_name.len() + 12);
    for n in 2u64..10_000 {
        candidate.clear();
        if let Some(ext) = ext {
            _ = write!(candidate, "{stem}-{n}.{ext}");
        } else {
            _ = write!(candidate, "{stem}-{n}");
        }
        let path = dir.join(&candidate);
        if !path.exists() {
            return path;
        }
    }
    initial
}

/// Streams bytes from `src` into `dest`, aborting and deleting `dest` if the payload exceeds
/// `max_bytes` or `*remaining_budget`.
///
/// Prevents hostile `NSItemProvider` sources (giant sparse files, infinite pipes, or zip bombs)
/// from exhausting memory or disk storage.
pub(crate) fn copy_reader_capped(
    src: &mut dyn Read,
    dest: &Path,
    max_bytes: u64,
    remaining_budget: &mut u64,
) -> io::Result<u64> {
    let limit = max_bytes.min(*remaining_budget);
    let mut out = File::create(dest)?;
    let mut buf = vec![0u8; COPY_CHUNK_BYTES];
    let mut written: u64 = 0;

    loop {
        let read_n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                drop(out);
                drop(fs::remove_file(dest));
                return Err(err);
            }
        };
        let next = written.saturating_add(read_n as u64);
        if next > limit {
            drop(out);
            drop(fs::remove_file(dest));
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "dropped file exceeds maximum allowed byte size",
            ));
        }
        if let Err(err) = out.write_all(&buf[..read_n]) {
            drop(out);
            drop(fs::remove_file(dest));
            return Err(err);
        }
        written = next;
    }
    if let Err(err) = out.flush() {
        drop(out);
        drop(fs::remove_file(dest));
        return Err(err);
    }
    *remaining_budget = remaining_budget.saturating_sub(written);
    Ok(written)
}

/// Writes in-memory `bytes` to `dest` if non-empty and within both `max_bytes` and
/// `*remaining_budget`.
pub(crate) fn write_bytes_capped(
    bytes: &[u8],
    dest: &Path,
    max_bytes: usize,
    remaining_budget: &mut u64,
) -> io::Result<u64> {
    let len_u64 = bytes.len() as u64;
    if bytes.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "dropped payload is empty",
        ));
    }
    if bytes.len() > max_bytes || len_u64 > *remaining_budget {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "dropped payload exceeds maximum allowed byte size",
        ));
    }
    fs::write(dest, bytes)?;
    *remaining_budget = remaining_budget.saturating_sub(len_u64);
    Ok(len_u64)
}

/// Copies a regular file at `src_path` into a collision-free file inside `dest_dir`, enforcing
/// `max_bytes` and `*remaining_budget`. Rejects directories, FIFOs, and oversized files before
/// reading.
pub(crate) fn stage_dropped_file_capped(
    src_path: &Path,
    dest_dir: &Path,
    file_name: &str,
    max_bytes: u64,
    remaining_budget: &mut u64,
) -> io::Result<PathBuf> {
    // Windows `File::open` fails with `PermissionDenied` on directories; reject non-regular
    // paths before opening and keep the post-open `file.metadata()` check against TOCTOU.
    if !fs::metadata(src_path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dropped provider URL does not point to a regular file",
        ));
    }
    let mut file = File::open(src_path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "dropped provider URL does not point to a regular file",
        ));
    }
    let limit = max_bytes.min(*remaining_budget);
    if meta.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "dropped file exceeds maximum allowed byte size",
        ));
    }
    let clean = sanitize_leaf_name(file_name);
    let leaf = if clean.is_empty() {
        "drop".to_owned()
    } else {
        clean
    };
    let dest = free_file_path(dest_dir, &leaf);
    copy_reader_capped(&mut file, &dest, max_bytes, remaining_budget)?;
    Ok(dest)
}

/// Writes raw dropped bytes (such as an in-memory image) into a collision-free file inside
/// `dest_dir`, enforcing `max_bytes` and `*remaining_budget`.
pub(crate) fn stage_dropped_bytes_capped(
    bytes: &[u8],
    dest_dir: &Path,
    file_name: &str,
    max_bytes: usize,
    remaining_budget: &mut u64,
) -> io::Result<PathBuf> {
    let clean = sanitize_leaf_name(file_name);
    let leaf = if clean.is_empty() {
        "drop.png".to_owned()
    } else {
        clean
    };
    let dest = free_file_path(dest_dir, &leaf);
    write_bytes_capped(bytes, &dest, max_bytes, remaining_budget)?;
    Ok(dest)
}

/// One asynchronously loaded item from a `UIDropSession`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LoadedDropItem {
    File(PathBuf),
    Text(String),
}

/// Final ordered payload delivered on the main thread after all `NSItemProvider` loads finish.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AssembledDrop {
    pub(crate) paths: Vec<PathBuf>,
    pub(crate) text: Option<String>,
}

/// Combines ordered slot results from a drop batch into files and newline-joined text.
pub(crate) fn assemble_loaded_drop(items: Vec<Option<LoadedDropItem>>) -> AssembledDrop {
    let mut paths = Vec::new();
    let mut text = String::new();
    for item in items.into_iter().flatten() {
        match item {
            LoadedDropItem::File(path) => paths.push(path),
            LoadedDropItem::Text(chunk) => {
                if !chunk.is_empty() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&chunk);
                }
            }
        }
    }
    AssembledDrop {
        paths,
        text: (!text.is_empty()).then_some(text),
    }
}