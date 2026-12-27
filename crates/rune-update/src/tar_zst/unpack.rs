//! Streaming `.tar.zst` archive decoder and security-hardened extractor.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::HashSet;
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use crate::path_confinement::{MAX_REL_PATH_BYTES, MAX_REL_PATH_DEPTH};
use super::symlink::SymlinkTracker;
use super::{
    DEFAULT_IO_BUF_BYTES, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_ENTRY_BYTES, DEFAULT_MAX_TOTAL_BYTES,
    Error, MAX_EXTENDED_HEADER_BYTES, MAX_TRAILER_BYTES, MAX_WINDOW_LOG, STREAM_IN_BUF_BYTES,
    ZSTD_MAGIC,
};

/// Extraction policy for `.tar.zst` archives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy<'a> {
    /// Allow relative intra-root symlinks on Unix (always rejected on non-Unix).
    pub symlinks: bool,
    /// Allow PAX (`x`/`g`) and GNU (`L`/`K`) extended headers, base-256 sizes, and empty octal fields.
    pub allow_extended_headers: bool,
    /// Enforce Windows-portable component names on every OS, not only Windows.
    pub portable_names: bool,
    /// Require every entry beneath this exact retained top-level directory (no `./`, at most one trailing `/`).
    pub required_root: Option<&'a str>,
    /// Maximum number of tar header blocks (including extended headers when enabled).
    pub max_entries: usize,
    /// Maximum uncompressed byte size of any single regular file.
    pub max_entry_bytes: u64,
    /// Maximum cumulative uncompressed byte size across all extracted regular files.
    pub max_total_bytes: u64,
    /// Size in bytes of the streaming copy buffer reserved fallibly via `try_reserve_exact`.
    pub io_buf_bytes: usize,
}

impl Default for Policy<'_> {
    fn default() -> Self {
        Self {
            symlinks: cfg!(unix),
            allow_extended_headers: true,
            portable_names: cfg!(windows),
            required_root: None,
            ..Self::strict_bundle("")
        }
    }
}

impl<'a> Policy<'a> {
    /// Strict bundle policy: POSIX `ustar` only (no extended headers or symlinks), portable
    /// component names on every OS, and every entry under the retained top-level `root`.
    pub const fn strict_bundle(root: &'a str) -> Self {
        Self {
            symlinks: false,
            allow_extended_headers: false,
            portable_names: true,
            required_root: Some(root),
            max_entries: DEFAULT_MAX_ENTRIES,
            max_entry_bytes: DEFAULT_MAX_ENTRY_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            io_buf_bytes: DEFAULT_IO_BUF_BYTES,
        }
    }
}

/// Optional callbacks fired during streaming extraction.
#[derive(Default)]
pub struct Hooks<'a> {
    /// Invoked immediately after each extracted regular file is flushed and closed.
    pub on_file: Option<&'a mut dyn FnMut(&Path)>,
    /// Invoked immediately before each output chunk write (for example, fault injection).
    pub before_write: Option<&'a mut dyn FnMut() -> io::Result<()>>,
    /// Invoked after each output chunk write with the compressed archive bytes read so far.
    pub on_progress: Option<&'a mut dyn FnMut(u64)>,
}

struct Counted<'a, R> {
    inner: R,
    read: &'a Cell<u64>,
}

impl<R: Read> Read for Counted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.set(self.read.get() + n as u64);
        Ok(n)
    }
}

/// Returns `true` when `bytes` starts with the Zstandard frame magic bytes.
pub fn is_zstd(bytes: &[u8]) -> bool {
    bytes.starts_with(&ZSTD_MAGIC)
}

/// Returns `true` when `name` is a portable single path component safe on both Unix and Windows.
pub fn is_portable_component(name: &str) -> bool {
    safe_component(name, true)
}

/// Unpacks a verified `.tar.zst` file at `archive` into a fresh real directory `dest`.
pub fn unpack_file(archive: &Path, dest: &Path, policy: Policy<'_>) -> Result<(), String> {
    unpack_file_with(archive, dest, policy, Hooks::default()).map_err(|e| e.to_string())
}

/// Unpacks an in-memory `.tar.zst` byte slice directly into a fresh real directory `dest`.
pub fn unpack_slice(mut bytes: &[u8], dest: &Path, policy: Policy<'_>) -> Result<(), String> {
    unpack_with_inner(&mut bytes, dest, policy, Hooks::default()).map_err(|e| e.to_string())
}

/// Unpacks a `.tar.zst` stream from a buffered reader into a fresh real directory `dest`.
pub fn unpack<R: BufRead>(mut reader: R, dest: &Path, policy: Policy<'_>) -> Result<(), String> {
    unpack_with_inner(&mut reader, dest, policy, Hooks::default()).map_err(|e| e.to_string())
}

/// Unpacks a `.tar.zst` file into a fresh real directory `dest` with typed errors and callbacks.
pub fn unpack_file_with(
    archive: &Path,
    dest: &Path,
    policy: Policy<'_>,
    hooks: Hooks<'_>,
) -> Result<(), Error> {
    let file = File::open(archive).map_err(|e| Error::write("could not open archive", e))?;
    let mut reader = BufReader::with_capacity(DEFAULT_IO_BUF_BYTES, file);
    unpack_with_inner(&mut reader, dest, policy, hooks)
}

/// Unpacks an unbuffered `.tar.zst` `Read` stream into `dest` with typed errors and callbacks.
pub fn unpack_reader_with<R: Read>(
    mut reader: R,
    dest: &Path,
    policy: Policy<'_>,
    hooks: Hooks<'_>,
) -> Result<(), Error> {
    unpack_reader_inner(&mut reader, dest, policy, hooks)
}

#[inline(never)]
fn unpack_reader_inner(
    reader: &mut dyn Read,
    dest: &Path,
    policy: Policy<'_>,
    hooks: Hooks<'_>,
) -> Result<(), Error> {
    let mut reader = BufReader::with_capacity(STREAM_IN_BUF_BYTES, reader);
    unpack_with_inner(&mut reader, dest, policy, hooks)
}

/// Unpacks a buffered `.tar.zst` stream into `dest` with typed errors and callbacks.
pub fn unpack_with<R: BufRead>(
    mut reader: R,
    dest: &Path,
    policy: Policy<'_>,
    hooks: Hooks<'_>,
) -> Result<(), Error> {
    unpack_with_inner(&mut reader, dest, policy, hooks)
}

#[inline(never)]
fn unpack_with_inner(
    reader: &mut dyn BufRead,
    dest: &Path,
    policy: Policy<'_>,
    mut hooks: Hooks<'_>,
) -> Result<(), Error> {
    if let Some(root) = policy.required_root
        && !safe_component(root, policy.portable_names)
    {
        return Err(Error::format(format!(
            "invalid required archive root: {root:?}"
        )));
    }
    let dest_meta = std::fs::symlink_metadata(dest)
        .map_err(|e| Error::write("could not inspect unpack dir", e))?;
    if dest_meta.file_type().is_symlink() || !dest_meta.is_dir() {
        return Err(Error::format("unpack destination is not a real directory"));
    }
    let compressed_read = Cell::new(0u64);
    let mut decoder = rune_zstd::Decoder::new(Counted {
        inner: reader,
        read: &compressed_read,
    });
    decoder
        .window_log_max(MAX_WINDOW_LOG)
        .map_err(|e| Error::format(format!("could not configure zstd window: {e}")))?;

    let mut made_dirs = HashSet::from([dest.to_owned()]);
    let mut symlinks = SymlinkTracker::new();
    let mut buf = alloc_buf(
        policy.io_buf_bytes.max(512),
        "could not allocate unpack buffer",
    )?;
    let mut header = [0u8; 512];
    let mut overrides = NextEntryOverrides::default();
    let (mut total_bytes, mut entry_count) = (0u64, 0usize);

    loop {
        if !read_header_block(&mut decoder, &mut header)? {
            return Err(Error::format("archive ended before tar EOF marker"));
        }
        if header.iter().all(|&b| b == 0) {
            if overrides.is_pending() {
                return Err(Error::format(
                    "archive ended with dangling extended tar header",
                ));
            }
            drain_trailing_zero_blocks(&mut decoder)?;
            break;
        }
        entry_count += 1;
        if entry_count > policy.max_entries {
            return Err(Error::format("archive exceeds maximum entry count"));
        }
        let raw = parse_raw_header(&header, policy.allow_extended_headers)?;
        if policy.allow_extended_headers && matches!(raw.typeflag, b'x' | b'g' | b'L' | b'K') {
            let data = read_bounded_bytes(&mut decoder, raw.size, MAX_EXTENDED_HEADER_BYTES)?;
            skip_padding(&mut decoder, raw.size)?;
            match raw.typeflag {
                b'x' => parse_pax_records(&data, &mut overrides)?,
                b'g' => {}
                b'L' => overrides.path = Some(decode_nul_trimmed(&data, "GNU long path")?),
                b'K' => overrides.linkpath = Some(decode_nul_trimmed(&data, "GNU long link")?),
                _ => unreachable!(),
            }
            continue;
        }
        let ov = std::mem::take(&mut overrides);
        let size = ov.size.unwrap_or(raw.size);
        let raw_path = ov.path.unwrap_or(raw.path);
        let raw_link = ov.linkpath.unwrap_or(raw.linkpath);

        match raw.typeflag {
            b'5' => {
                if size != 0 {
                    return Err(Error::format("archive directory entry has non-zero size"));
                }
                if let Some(rel) = normalize_rel_path(&raw_path, true, policy)? {
                    symlinks.check_not_under_symlink(&rel)?;
                    make_dir(&dest.join(&rel), &mut made_dirs)?;
                }
            }
            b'0' | 0 => {
                if size > policy.max_entry_bytes {
                    return Err(Error::format("archive file exceeds size limit"));
                }
                total_bytes = total_bytes
                    .checked_add(size)
                    .filter(|&t| t <= policy.max_total_bytes)
                    .ok_or_else(|| Error::format("archive exceeds total unpacked size limit"))?;
                let rel = normalize_rel_path(&raw_path, false, policy)?
                    .ok_or_else(|| Error::format("archive contains empty file path"))?;
                symlinks.check_not_under_symlink(&rel)?;
                let path = dest.join(&rel);
                let parent = path
                    .parent()
                    .ok_or_else(|| Error::format("archive file has no parent directory"))?;
                make_dir(parent, &mut made_dirs)?;
                let mut options = OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(if raw.mode & 0o111 != 0 { 0o755 } else { 0o644 });
                let mut out = options
                    .open(&path)
                    .map_err(|e| create_error(&rel, "file", e))?;
                let mut left = size;
                while left > 0 {
                    let n = left.min(buf.len() as u64) as usize;
                    read_exact_zstd(&mut decoder, &mut buf[..n])?;
                    if let Some(before_write) = hooks.before_write.as_deref_mut() {
                        before_write().map_err(|e| {
                            Error::write(format!("could not write {}", rel.display()), e)
                        })?;
                    }
                    out.write_all(&buf[..n]).map_err(|e| {
                        Error::write(format!("could not write {}", rel.display()), e)
                    })?;
                    if let Some(on_progress) = hooks.on_progress.as_deref_mut() {
                        on_progress(compressed_read.get());
                    }
                    left -= n as u64;
                }
                out.flush()
                    .map_err(|e| Error::write(format!("could not flush {}", rel.display()), e))?;
                drop(out);
                if let Some(on_file) = hooks.on_file.as_deref_mut() {
                    on_file(&path);
                }
                skip_padding(&mut decoder, size)?;
            }
            b'2' => {
                if size != 0 {
                    return Err(Error::format("archive symlink entry has non-zero size"));
                }
                symlinks.extract(dest, &raw_path, &raw_link, policy, &mut made_dirs)?;
            }
            other => {
                return Err(Error::format(format!(
                    "archive contains unsupported tar entry type '{}'",
                    char::from(other)
                )));
            }
        }
    }
    symlinks.validate_chains(dest, policy.required_root)
}

#[derive(Default)]
struct NextEntryOverrides {
    path: Option<String>,
    linkpath: Option<String>,
    size: Option<u64>,
}

impl NextEntryOverrides {
    fn is_pending(&self) -> bool {
        self.path.is_some() || self.linkpath.is_some() || self.size.is_some()
    }
}

struct RawHeader {
    path: String,
    linkpath: String,
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: u32,
    size: u64,
    typeflag: u8,
}

fn parse_raw_header(h: &[u8; 512], allow_extended: bool) -> Result<RawHeader, Error> {
    if &h[257..262] != b"ustar" {
        return Err(Error::format("archive is not a valid ustar tar stream"));
    }
    let stored_sum = parse_octal(&h[148..156], allow_extended)
        .ok_or_else(|| Error::format("archive has malformed header checksum"))?;
    let sum_bytes = |slice: &[u8]| slice.iter().map(|&b| u64::from(b)).sum::<u64>();
    let computed_sum: u64 = sum_bytes(&h[..148]) + 8 * 32 + sum_bytes(&h[156..]);
    if stored_sum != computed_sum {
        return Err(Error::format("archive tar header checksum mismatch"));
    }
    let mode_u64 = parse_octal(&h[100..108], allow_extended)
        .ok_or_else(|| Error::format("archive has malformed file mode"))?;
    let mode = u32::try_from(mode_u64).map_err(|_| Error::format("archive mode out of range"))?;
    let size = if allow_extended {
        parse_size_field(&h[124..136])
    } else {
        parse_octal(&h[124..136], false)
    }
    .ok_or_else(|| Error::format("archive has malformed file size"))?;
    let name = decode_nul_trimmed(&h[0..100], "path")?;
    let path = if h[262] == 0 {
        let prefix = decode_nul_trimmed(&h[345..500], "path")?;
        if prefix.is_empty() {
            name
        } else {
            [prefix.as_str(), "/", name.as_str()].concat()
        }
    } else {
        name
    };
    let linkpath = decode_nul_trimmed(&h[157..257], "path")?;
    Ok(RawHeader {
        path,
        linkpath,
        mode,
        size,
        typeflag: h[156],
    })
}

fn parse_octal(bytes: &[u8], allow_empty: bool) -> Option<u64> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let s = std::str::from_utf8(&bytes[..end]).ok()?.trim();
    if s.is_empty() {
        allow_empty.then_some(0)
    } else if s.starts_with('+') {
        None
    } else {
        u64::from_str_radix(s, 8).ok()
    }
}

fn parse_size_field(bytes: &[u8]) -> Option<u64> {
    if let Some((&first, tail)) = bytes.split_first()
        && first & 0x80 != 0
    {
        if first & 0x40 != 0 {
            return None;
        }
        let mut val = u64::from(first & 0x3f);
        for &b in tail {
            val = val.checked_mul(256)?.checked_add(u64::from(b))?;
        }
        Some(val)
    } else {
        parse_octal(bytes, true)
    }
}

fn parse_pax_records(data: &[u8], out: &mut NextEntryOverrides) -> Result<(), Error> {
    let mut rest = data;
    while !rest.is_empty() {
        let Some(sp) = rest.iter().position(|&b| b == b' ') else {
            return Err(Error::format("malformed PAX extended header"));
        };
        let len_str = std::str::from_utf8(&rest[..sp])
            .map_err(|_| Error::format("malformed PAX record length"))?;
        let len: usize = len_str
            .parse()
            .map_err(|_| Error::format("invalid PAX record length"))?;
        if len <= sp + 1 || len > rest.len() || rest[len - 1] != b'\n' {
            return Err(Error::format("truncated PAX extended header record"));
        }
        let body = std::str::from_utf8(&rest[sp + 1..len - 1])
            .map_err(|_| Error::format("non-UTF-8 PAX record"))?;
        if let Some((key, val)) = body.split_once('=') {
            match key {
                "path" => out.path = Some(val.to_owned()),
                "linkpath" => out.linkpath = Some(val.to_owned()),
                "size" => {
                    out.size = Some(
                        val.parse::<u64>()
                            .map_err(|_| Error::format("invalid PAX size"))?,
                    );
                }
                _ => {}
            }
        }
        rest = &rest[len..];
    }
    Ok(())
}

fn decode_nul_trimmed(bytes: &[u8], label: &str) -> Result<String, Error> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end])
        .map(str::to_owned)
        .map_err(|_| Error::format(format!("archive contains non-UTF-8 {label}")))
}

fn push_safe_parts<'a>(
    rel: &mut PathBuf,
    parts: impl Iterator<Item = &'a str>,
    raw: &str,
    portable: bool,
    max_parts: usize,
) -> Result<usize, Error> {
    let mut count = 0usize;
    for part in parts {
        if count >= max_parts {
            return Err(Error::format(format!(
                "archive path exceeds maximum depth ({MAX_REL_PATH_DEPTH})"
            )));
        }
        if !safe_component(part, portable) {
            return Err(Error::format(format!(
                "archive contains unsafe path component in {raw:?}"
            )));
        }
        rel.push(part);
        count += 1;
    }
    Ok(count)
}

pub(crate) fn normalize_rel_path(
    raw: &str,
    is_dir: bool,
    policy: Policy<'_>,
) -> Result<Option<PathBuf>, Error> {
    if raw.len() > MAX_REL_PATH_BYTES {
        return Err(Error::format(format!(
            "archive path exceeds maximum length ({MAX_REL_PATH_BYTES} bytes)"
        )));
    }
    if raw.starts_with('/') || raw.contains(['\0', '\\']) {
        return Err(Error::format(format!(
            "archive contains unsafe path: {raw:?}"
        )));
    }
    // Always reject Windows drive-relative prefixes (`C:foo`, `C:/foo`) on every OS.
    if raw.len() >= 2 && raw.as_bytes()[0].is_ascii_alphabetic() && raw.as_bytes()[1] == b':' {
        return Err(Error::format(format!(
            "archive contains drive-relative path: {raw:?}"
        )));
    }
    if let Some(root) = policy.required_root {
        let s = if is_dir {
            raw.strip_suffix('/').unwrap_or(raw)
        } else {
            raw
        };
        let mut parts = s.split('/');
        if parts.next() != Some(root) {
            return Err(Error::format(format!(
                "archive entry {raw:?} escapes required root {root:?}"
            )));
        }
        let mut rel = PathBuf::from(root);
        let depth = push_safe_parts(
            &mut rel,
            parts,
            raw,
            policy.portable_names,
            MAX_REL_PATH_DEPTH - 1,
        )?;
        if !is_dir && depth == 0 {
            return Err(Error::format(format!(
                "archive non-directory entry collides with required root {root:?}"
            )));
        }
        return Ok(Some(rel));
    }
    let mut s = raw;
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped;
    }
    if is_dir {
        s = s.trim_end_matches('/');
    }
    if s.is_empty() || s == "." {
        return if is_dir {
            Ok(None)
        } else {
            Err(Error::format(format!(
                "archive contains unsafe path: {raw:?}"
            )))
        };
    }
    let mut rel = PathBuf::new();
    push_safe_parts(
        &mut rel,
        s.split('/'),
        raw,
        policy.portable_names,
        MAX_REL_PATH_DEPTH,
    )?;
    Ok(Some(rel))
}

pub(crate) fn safe_component(name: &str, portable: bool) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    if portable || cfg!(windows) {
        if name.ends_with(['.', ' ']) || name.contains([':', '<', '>', '"', '|', '?', '*']) {
            return false;
        }
        let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
        if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
            .iter()
            .any(|r| stem.eq_ignore_ascii_case(r))
        {
            return false;
        }
        let port = stem
            .get(..3)
            .filter(|p| p.eq_ignore_ascii_case("COM") || p.eq_ignore_ascii_case("LPT"))
            .map(|_| &stem[3..]);
        if port
            .is_some_and(|n| matches!(n.as_bytes(), [b'0'..=b'9']) || matches!(n, "¹" | "²" | "³"))
        {
            return false;
        }
    }
    true
}

pub(crate) fn make_dir(path: &Path, made_dirs: &mut HashSet<PathBuf>) -> Result<(), Error> {
    let mut pending = Vec::new();
    let mut cur = path;
    while !made_dirs.contains(cur) {
        let parent = cur
            .parent()
            .ok_or_else(|| Error::format("cannot create directory without parent"))?;
        pending.push(cur);
        cur = parent;
    }
    let mut builder = DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    builder.mode(0o755);
    for dir in pending.into_iter().rev() {
        builder
            .create(dir)
            .map_err(|e| create_error(dir, "directory", e))?;
        made_dirs.insert(dir.to_owned());
    }
    Ok(())
}

#[cold]
#[inline(never)]
pub(crate) fn create_error(path: &Path, kind: &str, source: io::Error) -> Error {
    if source.kind() == io::ErrorKind::AlreadyExists {
        Error::format(format!(
            "archive contains duplicate entry {}",
            path.display()
        ))
    } else {
        Error::write(
            format!("could not create {kind} {}", path.display()),
            source,
        )
    }
}

#[cold]
#[inline(never)]
fn classify_zstd_err(context: &str, err: io::Error) -> Error {
    let msg = format!("{context}: {err}");
    if err.kind() == io::ErrorKind::OutOfMemory || err.to_string().contains("Allocation") {
        Error::memory(msg)
    } else {
        Error::format(msg)
    }
}

fn read_zstd_buf(
    r: &mut dyn Read,
    buf: &mut [u8],
    allow_clean_eof: bool,
    eof_msg: &str,
) -> Result<bool, Error> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) if allow_clean_eof && filled == 0 => return Ok(false),
            Ok(0) => return Err(Error::format(eof_msg)),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(classify_zstd_err("could not decompress archive", e)),
        }
    }
    Ok(true)
}

fn read_header_block(r: &mut dyn Read, header: &mut [u8; 512]) -> Result<bool, Error> {
    read_zstd_buf(r, header, true, "archive ended mid-header")
}

fn read_exact_zstd(r: &mut dyn Read, buf: &mut [u8]) -> Result<(), Error> {
    read_zstd_buf(r, buf, false, "archive ended unexpectedly").map(|_| ())
}

fn alloc_buf(len: usize, msg: &str) -> Result<Vec<u8>, Error> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(len).map_err(|_| Error::memory(msg))?;
    buf.resize(len, 0);
    Ok(buf)
}

fn read_bounded_bytes(r: &mut dyn Read, size: u64, limit: u64) -> Result<Vec<u8>, Error> {
    if size > limit {
        return Err(Error::format("archive extended header exceeds size limit"));
    }
    let mut data = alloc_buf(size as usize, "could not allocate extended header buffer")?;
    read_exact_zstd(r, &mut data)?;
    Ok(data)
}

fn skip_padding(r: &mut dyn Read, size: u64) -> Result<(), Error> {
    let pad = (512 - size % 512) % 512;
    if pad == 0 {
        return Ok(());
    }
    let mut discard = [0u8; 512];
    read_exact_zstd(r, &mut discard[..pad as usize])
}

fn drain_trailing_zero_blocks(r: &mut dyn Read) -> Result<(), Error> {
    let mut buf = [0u8; 4096];
    let mut drained = 0usize;
    loop {
        match r.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                drained += n;
                if drained > MAX_TRAILER_BYTES || buf[..n].iter().any(|&b| b != 0) {
                    return Err(Error::format("archive has unexpected trailing data"));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                return Err(classify_zstd_err(
                    "could not finish decompressing archive",
                    e,
                ));
            }
        }
    }
}
