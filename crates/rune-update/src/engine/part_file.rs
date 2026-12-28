//! Partial-download keying, stale-file pruning, RFC 9110 `Content-Range` / `If-Range` validation,
//! and symlink-safe file helpers for [`super::resume`].

#![forbid(unsafe_code)]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::crypto::DigestProvider;
use crate::feed::FeedCandidate;
use crate::model::{Payload, UpdateError};
use crate::transport::HttpResponse;

pub(super) const PART_PREFIX: &str = "rune-dl-";
pub(super) const PART_SUFFIX: &str = ".part";
pub(super) const META_SUFFIX: &str = ".part.meta";
const META_HEADER: &str = "v1\nif-range:";
const MAX_META_BYTES: usize = 512;
const MAX_ETAG_BYTES: usize = 256;
const MAX_HTTP_DATE_BYTES: usize = 128;

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

/// RAII temporary file guard that unlinks the file on drop unless disarmed.
pub(crate) struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(crate) fn path(&self) -> &Path {
        self.path.as_deref().unwrap_or(Path::new(""))
    }

    pub(crate) fn disarm(&mut self) -> PathBuf {
        self.path.take().unwrap_or_default()
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            fs::remove_file(path).ok();
        }
    }
}

/// Computes a filesystem-safe lowercase-hex key binding `payload`'s checksum, size, and URL.
pub(super) fn part_key(payload: &Payload, digest: &dyn DigestProvider) -> String {
    let tagged = payload.checksum.to_tagged_string();
    if let Ok(mut h) = digest.sha256() {
        h.update(b"rune-update-part-v1\0");
        h.update(tagged.as_bytes());
        h.update(b"\0");
        h.update(&payload.size.to_le_bytes());
        h.update(b"\0");
        h.update(payload.url.as_bytes());
        if let Ok(cs) = h.finalize() {
            return cs.to_hex();
        }
    }
    let mut fnv: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in payload
        .size
        .to_le_bytes()
        .iter()
        .chain(payload.url.as_bytes())
    {
        fnv ^= u64::from(b);
        fnv = fnv.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{}{fnv:016x}", payload.checksum.to_hex())
}

pub(super) fn prune_partials_for_candidate_in(
    dir: &Path,
    cand: &FeedCandidate,
    digest: &dyn DigestProvider,
) {
    let mut keep = Vec::with_capacity(2);
    if let Some(ref primary) = cand.offer.payload {
        keep.push(part_key(primary, digest));
    }
    if let Some(ref fallback) = cand.fallback {
        keep.push(part_key(fallback, digest));
    }
    prune_partials_in(dir, &keep);
}

pub(super) fn prune_partials_in(dir: &Path, keep_keys: &[String]) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(key) = extract_part_key(name_str) else {
            continue;
        };
        if !keep_keys.iter().any(|k| k == key) {
            fs::remove_file(entry.path()).ok();
        }
    }
}

fn extract_part_key(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(PART_PREFIX)?;
    let key = rest
        .strip_suffix(META_SUFFIX)
        .or_else(|| rest.strip_suffix(PART_SUFFIX))?;
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Some(key)
    } else {
        None
    }
}

/// Validates a `206 Partial Content` response against the requested `offset`, declared
/// `expected_size`, and any previously saved strong `ETag`.
pub(super) fn is_valid_partial_response(
    resp: &HttpResponse,
    offset: u64,
    expected_size: u64,
    saved_validator: Option<&str>,
) -> bool {
    if expected_size == 0 || offset >= expected_size {
        return false;
    }
    let Some(raw_cr) = resp.header("content-range") else {
        return false;
    };
    let Some((first, last, total)) = parse_content_range(raw_cr) else {
        return false;
    };
    if first != offset || total != expected_size || last != expected_size - 1 {
        return false;
    }
    if let Some(raw_cl) = resp.header("content-length") {
        let expected_rem = expected_size - offset;
        if parse_ascii_u64(raw_cl.trim_ascii()) != Some(expected_rem) {
            return false;
        }
    }
    if let Some(saved) = saved_validator
        && is_strong_etag(saved)
        && let Some(raw_etag) = resp.header("etag")
        && raw_etag.trim_ascii() != saved
    {
        return false;
    }
    true
}

/// Parses an RFC 9110 `Content-Range: bytes <first>-<last>/<total>` header with a known total.
fn parse_content_range(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim_ascii();
    let split = trimmed.find(|c: char| c.is_ascii_whitespace())?;
    let (unit, rest) = trimmed.split_at(split);
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range_spec, total_str) = rest.trim_ascii().split_once('/')?;
    let (first_str, last_str) = range_spec.split_once('-')?;
    let first = parse_ascii_u64(first_str)?;
    let last = parse_ascii_u64(last_str)?;
    let total = parse_ascii_u64(total_str)?;
    (first <= last && last < total).then_some((first, last, total))
}

fn parse_ascii_u64(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

/// Extracts an RFC 9110 `If-Range` validator: prefers a strong `ETag` (never `W/"..."`), falling
/// back to a printable `Last-Modified` HTTP-date.
pub(super) fn extract_if_range_validator(resp: &HttpResponse) -> Option<String> {
    if let Some(etag) = resp.header("etag").map(str::trim_ascii)
        && is_strong_etag(etag)
    {
        return Some(etag.to_owned());
    }
    if let Some(lm) = resp.header("last-modified").map(str::trim_ascii)
        && is_valid_http_date(lm)
    {
        return Some(lm.to_owned());
    }
    None
}

fn is_strong_etag(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2
        && bytes.len() <= MAX_ETAG_BYTES
        && bytes[0] == b'"'
        && bytes[bytes.len() - 1] == b'"'
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|&b| b == 0x21 || (0x23..=0x7e).contains(&b))
}

fn is_valid_http_date(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_HTTP_DATE_BYTES
        && !s.starts_with('"')
        && !s.starts_with("W/")
        && !s.starts_with("w/")
        && s.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && s.contains(':')
        && s.contains(' ')
}

pub(super) fn read_validator(meta_path: &Path) -> Option<String> {
    let file = open_existing_regular(meta_path, false).ok()?;
    let mut raw = Vec::with_capacity(128);
    file.take((MAX_META_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() > MAX_META_BYTES {
        return None;
    }
    let text = std::str::from_utf8(&raw).ok()?;
    let val = text.strip_prefix(META_HEADER)?.trim_end_matches(['\r', '\n']);
    (is_strong_etag(val) || is_valid_http_date(val)).then(|| val.to_owned())
}

pub(super) fn write_validator(meta_path: &Path, validator: Option<&str>) {
    let Some(val) = validator else {
        fs::remove_file(meta_path).ok();
        return;
    };
    let Ok(mut file) = create_fresh_file(meta_path) else {
        return;
    };
    let mut content = String::with_capacity(META_HEADER.len() + val.len() + 1);
    content.push_str(META_HEADER);
    content.push_str(val);
    content.push('\n');
    if file.write_all(content.as_bytes()).is_err() || file.sync_data().is_err() {
        drop(file);
        fs::remove_file(meta_path).ok();
    }
}

pub(super) fn open_fresh_part_with_meta(
    part_path: &Path,
    meta_path: &Path,
    resp: &HttpResponse,
) -> Result<File, UpdateError> {
    remove_part_files(part_path, meta_path);
    let file = create_fresh_file(part_path).map_err(|e| {
        UpdateError::io(format!(
            "creating partial download file {}: {e}",
            part_path.display()
        ))
    })?;
    let validator = extract_if_range_validator(resp);
    write_validator(meta_path, validator.as_deref());
    Ok(file)
}

pub(super) fn remove_part_files(part_path: &Path, meta_path: &Path) {
    fs::remove_file(part_path).ok();
    fs::remove_file(meta_path).ok();
}

/// Opens an existing regular file without following symlinks or blocking on FIFOs.
pub(super) fn open_existing_regular(path: &Path, writable: bool) -> io::Result<File> {
    #[cfg(not(any(
        all(
            unix,
            feature = "local-tx",
            not(any(target_os = "android", target_os = "ios"))
        ),
        windows
    )))]
    {
        let sym = fs::symlink_metadata(path)?;
        if sym.file_type().is_symlink() || !sym.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing non-regular partial download file",
            ));
        }
    }

    let mut opts = OpenOptions::new();
    opts.read(true).write(writable);
    #[cfg(all(
        unix,
        feature = "local-tx",
        not(any(target_os = "android", target_os = "ios"))
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing non-regular partial download file",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing reparse-point partial download file",
            ));
        }
    }
    Ok(file)
}

fn create_fresh_file(path: &Path) -> io::Result<File> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    #[cfg(all(
        unix,
        feature = "local-tx",
        not(any(target_os = "android", target_os = "ios"))
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

pub(super) fn create_unique_temp_file(
    dir: &Path,
    prefix: &str,
) -> Result<(File, PathBuf), UpdateError> {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{prefix}-{pid}-{seq}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(f) => return Ok((f, candidate)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(UpdateError::io(format!(
                    "creating temporary download file {}: {e}",
                    candidate.display()
                )));
            }
        }
    }
    Err(UpdateError::io(
        "could not allocate unique temporary download file after 32 tries",
    ))
}

/// Moves a verified `.part` file to `dest`, returning `true` when `src` was renamed away and
/// `false` when it was copied across volumes (so the caller's guard should still remove `src`).
pub(super) fn promote_verified_file(src: &Path, dest: &Path) -> Result<bool, UpdateError> {
    if fs::rename(src, dest).is_ok() {
        return Ok(true);
    }
    let parent = dest.parent().unwrap_or(Path::new("."));
    let (mut tmp_file, tmp_path) = create_unique_temp_file(parent, "promote")?;
    let mut tmp_guard = TempFileGuard::new(tmp_path);
    let mut reader = open_existing_regular(src, false).map_err(|e| {
        UpdateError::io(format!("opening verified download {}: {e}", src.display()))
    })?;
    io::copy(&mut reader, &mut tmp_file).map_err(|e| {
        UpdateError::io(format!(
            "copying verified download to {}: {e}",
            dest.display()
        ))
    })?;
    tmp_file
        .sync_data()
        .map_err(|e| UpdateError::io(format!("syncing verified download: {e}")))?;
    drop(tmp_file);
    fs::rename(tmp_guard.path(), dest).map_err(|e| {
        UpdateError::io(format!(
            "promoting verified download to {}: {e}",
            dest.display()
        ))
    })?;
    tmp_guard.disarm();
    Ok(false)
}
