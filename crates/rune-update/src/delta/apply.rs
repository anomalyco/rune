//! Streaming dual-magic (`rnpatch-v1` + `ocpatch-v1`) bundle patch applier.
//!
//! Reads unchanged and base files read-only from `base_dir`, streams compressed delta/literal
//! payloads through Zstd and `rune_patch::Reader` in O(1) memory (`PageCache` = 2 MiB), writes the
//! reconstructed bundle into `out_dir` in two passes (directories and regular files first via
//! `create_new` or optional CoW cloning, then symlinks), and verifies every output file's exact
//! byte length and SHA-256 digest.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::crypto::{DigestProvider, ShaDigestProvider, finish_sha256};

#[cfg(unix)]
use super::cow::stream_hash_patch_cow;
use super::cow::{CloneFileFn, PageCache, PagedBaseReader, Tally, failed, io_failed};
use super::format::{self, Entry, PatchManifest};
use crate::model::PatchFormat;

const IO_BUF_BYTES: usize = 64 * 1024;

/// Optional callbacks for [`apply_patch_reader_with`].
#[derive(Default)]
pub struct ApplyHooks<'a> {
    pub on_progress: Option<&'a mut dyn FnMut(u64, u64)>,
    pub clone_file: Option<CloneFileFn<'a>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplyStats {
    pub copied_files: usize,
    pub cloned_files: usize,
    pub patched_files: usize,
    pub replaced_files: usize,
    pub symlinks: usize,
    pub total_bytes: u64,
    pub cow_reused_bytes: u64,
    pub written_bytes: u64,
}

impl ApplyStats {
    fn add_bytes(&mut self, size: u64) -> Result<(), String> {
        self.total_bytes = self.total_bytes.checked_add(size).ok_or_else(overflow)?;
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn overflow() -> String {
    "total byte count overflow".to_owned()
}

pub fn inspect_patch(patch_path: &Path) -> Result<PatchManifest, String> {
    inspect_patch_with_format(patch_path).map(|(_, m)| m)
}

pub fn inspect_patch_with_format(
    patch_path: &Path,
) -> Result<(PatchFormat, PatchManifest), String> {
    let file = File::open(patch_path)
        .map_err(|e| format!("could not open patch {}: {e}", patch_path.display()))?;
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, file);
    format::read_header_with_format(&mut reader)
}

struct ApplyCtx<'a, 'h, 'd> {
    base_dir: &'a Path,
    out_dir: &'a Path,
    made_dirs: HashSet<PathBuf>,
    clone_file: Option<CloneFileFn<'h>>,
    can_clone: bool,
    digest: &'d dyn DigestProvider,
    buf: Vec<u8>,
    #[cfg(unix)]
    base_buf: Vec<u8>,
    page_cache: Option<PageCache>,
    tally: Tally<'h>,
}

/// Applies `patch_path` using `base_dir` as the read-only installed base bundle and writes the
/// reconstructed target bundle into `out_dir`.
///
/// Both `expected_from_sha256` and `expected_to_sha256` fail closed: when `Some(want)` is passed,
/// the patch manifest must carry a matching digest (a missing field is rejected).
pub fn apply_patch(
    base_dir: &Path,
    patch_path: &Path,
    out_dir: &Path,
    expected_from_sha256: Option<&str>,
    expected_to_sha256: Option<&str>,
    progress: Option<&mut dyn FnMut(u64, u64)>,
) -> Result<ApplyStats, String> {
    let patch_file = File::open(patch_path)
        .map_err(|e| format!("could not open patch {}: {e}", patch_path.display()))?;
    apply_patch_reader_with(
        base_dir,
        patch_file,
        out_dir,
        expected_from_sha256,
        expected_to_sha256,
        ApplyHooks {
            on_progress: progress,
            clone_file: None,
        },
    )
}

/// Streaming variant of [`apply_patch`] that reads a `rnpatch-v1` or `ocpatch-v1` stream directly
/// from any [`Read`] source and optionally uses copy-on-write cloning via [`ApplyHooks::clone_file`].
pub fn apply_patch_reader_with<R: Read>(
    base_dir: &Path,
    mut patch_reader: R,
    out_dir: &Path,
    expected_from_sha256: Option<&str>,
    expected_to_sha256: Option<&str>,
    hooks: ApplyHooks<'_>,
) -> Result<ApplyStats, String> {
    apply_patch_reader_inner(
        base_dir,
        &mut patch_reader,
        out_dir,
        expected_from_sha256,
        expected_to_sha256,
        hooks,
        &ShaDigestProvider,
    )
}

/// Like [`apply_patch_reader_with`], verifying entry SHA-256 digests through `digest`.
pub fn apply_patch_reader_with_digest<R: Read>(
    base_dir: &Path,
    mut patch_reader: R,
    out_dir: &Path,
    expected_from_sha256: Option<&str>,
    expected_to_sha256: Option<&str>,
    hooks: ApplyHooks<'_>,
    digest: &dyn DigestProvider,
) -> Result<ApplyStats, String> {
    apply_patch_reader_inner(
        base_dir,
        &mut patch_reader,
        out_dir,
        expected_from_sha256,
        expected_to_sha256,
        hooks,
        digest,
    )
}

#[inline(never)]
fn apply_patch_reader_inner(
    base_dir: &Path,
    patch_reader: &mut dyn Read,
    out_dir: &Path,
    expected_from_sha256: Option<&str>,
    expected_to_sha256: Option<&str>,
    hooks: ApplyHooks<'_>,
    digest: &dyn DigestProvider,
) -> Result<ApplyStats, String> {
    let mut patch_reader = BufReader::with_capacity(IO_BUF_BYTES, patch_reader);
    let manifest = format::read_header(&mut patch_reader)?;

    if let Some(want) = expected_from_sha256 {
        match manifest.from_sha256.as_deref() {
            Some(got) if got.eq_ignore_ascii_case(want) => {}
            Some(got) => {
                return Err(failed(format_args!(
                    "patch base SHA-256 {got} does not match expected {want}"
                )));
            }
            None => {
                return Err(failed(format_args!(
                    "patch manifest missing required from_sha256 (expected {want})"
                )));
            }
        }
    }
    if let Some(want) = expected_to_sha256 {
        match manifest.to_sha256.as_deref() {
            Some(got) if got.eq_ignore_ascii_case(want) => {}
            Some(got) => {
                return Err(failed(format_args!(
                    "patch target SHA-256 {got} does not match expected {want}"
                )));
            }
            None => {
                return Err(failed(format_args!(
                    "patch manifest missing required to_sha256 (expected {want})"
                )));
            }
        }
    }

    prepare_out_root(out_dir)?;
    let mut made_dirs = HashSet::from([out_dir.to_path_buf()]);
    for dir in &manifest.dirs {
        let dst = format::join_rel(out_dir, dir);
        make_dir(&dst, out_dir, &mut made_dirs)?;
    }

    // Reject non-Zstd bytes (including leading skippable frames, which `single_frame()` skips)
    // up front before feeding the stream to `Decoder` so oversized skippable bodies are never read.
    let mut magic = [0u8; 4];
    patch_reader
        .read_exact(&mut magic)
        .map_err(|e| format!("corrupt zstd payload header: {e}"))?;
    if magic != rune_zstd::ZSTD_MAGIC_BYTES {
        return Err(format!(
            "corrupt zstd payload header: expected zstd frame magic, got 0x{:08x}",
            u32::from_le_bytes(magic)
        ));
    }
    let limits = rune_zstd::DecodeLimits {
        max_frames: Some(1),
        ..rune_zstd::DecodeLimits::default()
    }
    .with_window_log_max(format::MAX_WINDOW_LOG)
    .map_err(|e| format!("could not cap zstd window: {e}"))?;
    let mut decoder =
        rune_zstd::Decoder::with_limits(magic.as_slice().chain(patch_reader), limits)
            .single_frame();

    let total = manifest
        .entries
        .iter()
        .fold(0u64, |sum, entry| match entry {
            Entry::Copy { size, .. } | Entry::Patch { size, .. } | Entry::Replace { size, .. } => {
                sum.saturating_add(*size)
            }
            Entry::Symlink { .. } => sum,
        });
    let mut ctx = ApplyCtx {
        base_dir,
        out_dir,
        made_dirs,
        clone_file: hooks.clone_file,
        can_clone: hooks.clone_file.is_some(),
        digest,
        buf: vec![0u8; IO_BUF_BYTES],
        #[cfg(unix)]
        base_buf: Vec::new(),
        page_cache: None,
        tally: Tally {
            done: 0,
            total,
            progress: hooks.on_progress,
        },
    };
    let mut deferred_symlinks: Vec<(&str, &str)> = Vec::new();
    let mut stats = ApplyStats::default();

    // Pass 1: write all regular files (never through symlinks) in exact payload stream order.
    for entry in &manifest.entries {
        match entry {
            Entry::Copy {
                path,
                source,
                size,
                sha256,
                mode,
            } => {
                let cloned = copy_entry(&mut ctx, path, source, *size, sha256, *mode)?;
                stats.copied_files += 1;
                if cloned {
                    stats.cloned_files += 1;
                    stats.cow_reused_bytes = stats.cow_reused_bytes.saturating_add(*size);
                } else {
                    stats.written_bytes = stats.written_bytes.saturating_add(*size);
                }
                stats.add_bytes(*size)?;
            }
            Entry::Patch {
                path,
                source,
                base_size,
                base_sha256,
                size,
                sha256,
                payload_size,
                mode,
            } => {
                let outcome = patch_entry(
                    &mut ctx,
                    &mut decoder,
                    path,
                    source,
                    *base_size,
                    base_sha256,
                    *size,
                    sha256,
                    *payload_size,
                    *mode,
                )?;
                stats.patched_files += 1;
                if outcome.cloned {
                    stats.cloned_files += 1;
                }
                stats.cow_reused_bytes = stats
                    .cow_reused_bytes
                    .saturating_add(outcome.cow_reused_bytes);
                stats.written_bytes = stats.written_bytes.saturating_add(outcome.written_bytes);
                stats.add_bytes(*size)?;
            }
            Entry::Replace {
                path,
                size,
                sha256,
                mode,
            } => {
                replace_entry(&mut ctx, &mut decoder, path, *size, sha256, *mode)?;
                stats.replaced_files += 1;
                stats.written_bytes = stats.written_bytes.saturating_add(*size);
                stats.add_bytes(*size)?;
            }
            Entry::Symlink { path, target } => {
                deferred_symlinks.push((path.as_str(), target.as_str()));
            }
        }
    }

    let mut trailing = [0u8; 1];
    let extra_in_frame = decoder
        .read(&mut trailing)
        .map_err(|e| format!("corrupt zstd payload trailer: {e}"))?;
    if extra_in_frame != 0 {
        return Err("unexpected trailing bytes inside zstd payload frame".into());
    }
    let mut raw_reader = decoder.finish();
    let extra_after_frame = raw_reader
        .read(&mut trailing)
        .map_err(|e| format!("corrupt patch file trailer: {e}"))?;
    if extra_after_frame != 0 {
        return Err("unexpected trailing bytes after zstd payload frame".into());
    }

    // Pass 2: create symlinks only after every directory and regular file has been written.
    for &(path, target) in &deferred_symlinks {
        symlink_entry(ctx.out_dir, &mut ctx.made_dirs, path, target)?;
        stats.symlinks += 1;
    }
    crate::path_confinement::validate_on_disk_symlinks(ctx.out_dir, &deferred_symlinks)?;

    Ok(stats)
}

fn prepare_out_root(out_dir: &Path) -> Result<(), String> {
    match fs::symlink_metadata(out_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(failed(format_args!(
                    "output root {} is not a real directory",
                    out_dir.display()
                )));
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir_all(out_dir)
            .map_err(|err| format!("could not create output dir {}: {err}", out_dir.display())),
        Err(e) => Err(failed(format_args!(
            "could not inspect output dir {}: {e}",
            out_dir.display()
        ))),
    }
}

fn make_dir(path: &Path, root: &Path, made: &mut HashSet<PathBuf>) -> Result<(), String> {
    let mut pending = Vec::new();
    let mut cur = path;
    while !made.contains(cur) {
        let Some(parent) = cur.parent() else {
            return Err(failed(format_args!("directory {} has no parent", cur.display())));
        };
        if !parent.starts_with(root) {
            return Err(failed(format_args!("directory {} escapes output root", cur.display())));
        }
        pending.push(cur);
        cur = parent;
    }
    let mut builder = DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o755);
    }
    for dir in pending.into_iter().rev() {
        builder
            .create(dir)
            .map_err(|e| format!("could not create dir {}: {e}", dir.display()))?;
        made.insert(dir.to_path_buf());
    }
    Ok(())
}

fn open_base_regular_file(base_dir: &Path, source: &str) -> Result<(PathBuf, File, u64), String> {
    let src_path = format::join_rel(base_dir, source);
    let meta = fs::symlink_metadata(&src_path)
        .map_err(|e| format!("base file {source} unavailable: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(failed(format_args!(
            "base file {source} is not a regular file"
        )));
    }
    let file =
        File::open(&src_path).map_err(|e| format!("could not open base file {source}: {e}"))?;
    Ok((src_path, file, meta.len()))
}

fn create_new_output_file(
    out_dir: &Path,
    made_dirs: &mut HashSet<PathBuf>,
    path: &str,
    mode: u32,
) -> Result<BufWriter<File>, String> {
    let dst = format::join_rel(out_dir, path);
    if let Some(parent) = dst.parent() {
        make_dir(parent, out_dir, made_dirs)?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(format::safe_file_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = mode;
    let file = opts
        .open(&dst)
        .map_err(|e| format!("could not create {path}: {e}"))?;
    Ok(BufWriter::with_capacity(IO_BUF_BYTES, file))
}

fn stream_hash_only(
    reader: &mut dyn Read,
    max_bytes: u64,
    path: &str,
    buf: &mut [u8],
    digest: &dyn DigestProvider,
) -> Result<(u64, String), String> {
    let mut hasher = digest
        .sha256()
        .map_err(|e| failed(format_args!("{path}: {e}")))?;
    let mut total = 0u64;
    loop {
        let n = match reader.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_failed(path, "read", e)),
        };
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| format!("{path}: output size overflow"))?;
        if total > max_bytes {
            return Err(failed(format_args!(
                "{path}: output exceeded expected {max_bytes} bytes"
            )));
        }
        hasher.update(&buf[..n]);
    }
    let sum = finish_sha256(hasher).map_err(|e| failed(format_args!("{path}: {e}")))?;
    Ok((total, format::hex_encode(&sum)))
}

fn copy_entry(
    ctx: &mut ApplyCtx<'_, '_, '_>,
    path: &str,
    source: &str,
    expected_size: u64,
    expected_sha256: &str,
    mode: u32,
) -> Result<bool, String> {
    let (_, mut file, actual_len) = open_base_regular_file(ctx.base_dir, source)?;
    if actual_len != expected_size {
        return Err(failed(format_args!(
            "base file {source} size {actual_len} differs from expected {expected_size}"
        )));
    }
    if ctx.can_clone
        && let Some(clone_fn) = ctx.clone_file
    {
        let (read_bytes, digest) =
            stream_hash_only(&mut file, expected_size, path, &mut ctx.buf, ctx.digest)?;
        if read_bytes != expected_size {
            return Err(failed(format_args!(
                "{path}: copied {read_bytes} bytes, expected {expected_size}"
            )));
        }
        if digest != expected_sha256 {
            return Err(failed(format_args!(
                "{path}: SHA-256 mismatch after copy from base"
            )));
        }
        let dst = format::join_rel(ctx.out_dir, path);
        if let Some(parent) = dst.parent() {
            make_dir(parent, ctx.out_dir, &mut ctx.made_dirs)?;
        }
        match clone_fn(&file, &dst, format::safe_file_mode(mode)) {
            Ok(Some(_cloned)) => {
                ctx.tally.add(expected_size);
                return Ok(true);
            }
            Ok(None) => {
                ctx.can_clone = false;
                file.seek(SeekFrom::Start(0))
                    .map_err(|e| io_failed(path, "rewind", e))?;
            }
            Err(e) => return Err(io_failed(path, "clone", e)),
        }
    }
    let mut reader = BufReader::with_capacity(IO_BUF_BYTES, file);
    let mut writer = create_new_output_file(ctx.out_dir, &mut ctx.made_dirs, path, mode)?;
    let (written, digest) = stream_hash_write(
        &mut reader,
        &mut writer,
        expected_size,
        path,
        &mut ctx.buf,
        &mut ctx.tally,
        ctx.digest,
    )?;
    if written != expected_size {
        return Err(failed(format_args!(
            "{path}: copied {written} bytes, expected {expected_size}"
        )));
    }
    if digest != expected_sha256 {
        return Err(failed(format_args!(
            "{path}: SHA-256 mismatch after copy from base"
        )));
    }
    Ok(false)
}

struct PatchOutcome {
    cloned: bool,
    cow_reused_bytes: u64,
    written_bytes: u64,
}

#[allow(clippy::too_many_arguments)]
fn patch_entry(
    ctx: &mut ApplyCtx<'_, '_, '_>,
    decoder: &mut dyn Read,
    path: &str,
    source: &str,
    expected_base_size: u64,
    expected_base_sha256: &str,
    expected_size: u64,
    expected_sha256: &str,
    payload_size: u64,
    mode: u32,
) -> Result<PatchOutcome, String> {
    let (src_path, old_file, actual_base_len) = open_base_regular_file(ctx.base_dir, source)?;
    if actual_base_len != expected_base_size {
        return Err(failed(format_args!(
            "base file {source} size {actual_base_len} differs from expected {expected_base_size}"
        )));
    }

    #[cfg(unix)]
    let cloned_dst: Option<File> = if ctx.can_clone
        && let Some(clone_fn) = ctx.clone_file
    {
        let dst = format::join_rel(ctx.out_dir, path);
        if let Some(parent) = dst.parent() {
            make_dir(parent, ctx.out_dir, &mut ctx.made_dirs)?;
        }
        match clone_fn(&old_file, &dst, format::safe_file_mode(mode)) {
            Ok(Some(file)) => Some(file),
            Ok(None) => {
                ctx.can_clone = false;
                None
            }
            Err(e) => return Err(io_failed(path, "clone", e)),
        }
    } else {
        None
    };

    let cache = ctx.page_cache.get_or_insert_with(PageCache::new);
    #[cfg(unix)]
    let old_reader = PagedBaseReader::new(&old_file, actual_base_len, cache);
    #[cfg(not(unix))]
    let old_reader = PagedBaseReader::new(old_file, actual_base_len, cache);

    let mut limited = decoder.take(payload_size);
    let mut patcher = rune_patch::Reader::new(&mut limited, old_reader)
        .map_err(|e| format!("{path}: invalid binary patch stream: {e}"))?;

    #[cfg(unix)]
    let (written, digest, outcome) = if let Some(dst_file) = cloned_dst.as_ref() {
        let (written, digest, cow_reused_bytes, written_bytes) = stream_hash_patch_cow(
            &mut patcher,
            &old_file,
            actual_base_len,
            dst_file,
            expected_size,
            path,
            &mut ctx.buf,
            &mut ctx.base_buf,
            &mut ctx.tally,
            ctx.digest,
        )?;
        (
            written,
            digest,
            PatchOutcome {
                cloned: true,
                cow_reused_bytes,
                written_bytes,
            },
        )
    } else {
        let mut writer = create_new_output_file(ctx.out_dir, &mut ctx.made_dirs, path, mode)?;
        let (written, digest) = stream_hash_write(
            &mut patcher,
            &mut writer,
            expected_size,
            path,
            &mut ctx.buf,
            &mut ctx.tally,
            ctx.digest,
        )?;
        (
            written,
            digest,
            PatchOutcome {
                cloned: false,
                cow_reused_bytes: 0,
                written_bytes: written,
            },
        )
    };

    #[cfg(not(unix))]
    let (written, digest, outcome) = {
        let mut writer = create_new_output_file(ctx.out_dir, &mut ctx.made_dirs, path, mode)?;
        let (written, digest) = stream_hash_write(
            &mut patcher,
            &mut writer,
            expected_size,
            path,
            &mut ctx.buf,
            &mut ctx.tally,
            ctx.digest,
        )?;
        (
            written,
            digest,
            PatchOutcome {
                cloned: false,
                cow_reused_bytes: 0,
                written_bytes: written,
            },
        )
    };

    if limited.limit() != 0 {
        return Err(failed(format_args!(
            "{path}: {} unread bytes left in patch payload",
            limited.limit()
        )));
    }
    if written != expected_size {
        return Err(failed(format_args!(
            "{path}: patched {written} bytes, expected {expected_size}"
        )));
    }
    if digest != expected_sha256 {
        if let Ok((_, actual_base_sha)) =
            format::sha256_file_with_buf_and_digest(&src_path, &mut ctx.buf, ctx.digest)
            && actual_base_sha != expected_base_sha256
        {
            return Err(failed(format_args!(
                "{path}: installed base file {source} does not match expected SHA-256"
            )));
        }
        return Err(failed(format_args!(
            "{path}: SHA-256 mismatch after binary patch"
        )));
    }
    #[cfg(unix)]
    if let Some(dst_file) = cloned_dst
        && expected_size < actual_base_len
    {
        dst_file
            .set_len(expected_size)
            .map_err(|e| io_failed(path, "truncate", e))?;
    }
    Ok(outcome)
}

fn replace_entry(
    ctx: &mut ApplyCtx<'_, '_, '_>,
    decoder: &mut dyn Read,
    path: &str,
    expected_size: u64,
    expected_sha256: &str,
    mode: u32,
) -> Result<(), String> {
    let mut limited = decoder.take(expected_size);
    let mut writer = create_new_output_file(ctx.out_dir, &mut ctx.made_dirs, path, mode)?;
    let (written, digest) = stream_hash_write(
        &mut limited,
        &mut writer,
        expected_size,
        path,
        &mut ctx.buf,
        &mut ctx.tally,
        ctx.digest,
    )?;
    if written != expected_size {
        return Err(failed(format_args!(
            "{path}: replaced {written} bytes, expected {expected_size}"
        )));
    }
    if digest != expected_sha256 {
        return Err(failed(format_args!(
            "{path}: SHA-256 mismatch after literal extraction"
        )));
    }
    Ok(())
}

fn stream_hash_write(
    reader: &mut dyn Read,
    writer: &mut BufWriter<File>,
    max_bytes: u64,
    path: &str,
    buf: &mut [u8],
    tally: &mut Tally<'_>,
    digest: &dyn DigestProvider,
) -> Result<(u64, String), String> {
    let mut hasher = digest
        .sha256()
        .map_err(|e| failed(format_args!("{path}: {e}")))?;
    let mut written = 0u64;
    loop {
        let n = match reader.read(buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_failed(path, "read", e)),
        };
        written = written
            .checked_add(n as u64)
            .ok_or_else(|| format!("{path}: output size overflow"))?;
        if written > max_bytes {
            return Err(failed(format_args!(
                "{path}: output exceeded expected {max_bytes} bytes"
            )));
        }
        hasher.update(&buf[..n]);
        writer
            .write_all(&buf[..n])
            .map_err(|e| io_failed(path, "write", e))?;
        tally.add(n as u64);
    }
    writer.flush().map_err(|e| io_failed(path, "flush", e))?;
    let sum = finish_sha256(hasher).map_err(|e| failed(format_args!("{path}: {e}")))?;
    Ok((written, format::hex_encode(&sum)))
}

#[cfg(unix)]
fn symlink_entry(
    out_dir: &Path,
    made_dirs: &mut HashSet<PathBuf>,
    path: &str,
    target: &str,
) -> Result<(), String> {
    let dst = format::join_rel(out_dir, path);
    if let Some(parent) = dst.parent() {
        make_dir(parent, out_dir, made_dirs)?;
    }
    std::os::unix::fs::symlink(target, &dst)
        .map_err(|e| format!("could not create symlink {path} -> {target}: {e}"))
}

#[cfg(not(unix))]
fn symlink_entry(
    _out_dir: &Path,
    _made_dirs: &mut HashSet<PathBuf>,
    path: &str,
    _target: &str,
) -> Result<(), String> {
    Err(failed(format_args!(
        "symlinks are unsupported on this platform: {path}"
    )))
}
