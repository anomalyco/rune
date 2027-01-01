//! Guarded pure-Rust ZIP extraction for Android `.aar` archives.

use std::fs;
use std::io;
use std::path::Path;

use crate::CliError;
use crate::android::zip::{
    METHOD_DEFLATED, METHOD_STORED, ParsedZipEntry, decode_zip_entry, parse_zip_archive,
};
use crate::args::error_fmt;

const FLAG_ENCRYPTED: u16 = 0x0001;
const HOST_OS_DOS: u8 = 0;
const HOST_OS_UNIX: u8 = 3;
const HOST_OS_NTFS: u8 = 10;
const HOST_OS_DARWIN: u8 = 19;
const S_IFMT: u32 = 0o170_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;
const S_IFLNK: u32 = 0o120_000;
const DOS_ATTR_DIR: u32 = 0x10;
const WIN_ATTR_REPARSE_POINT: u32 = 0x0400;

/// Safety limits enforced when unpacking a ZIP archive (such as an `.aar`) to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipExtractLimits {
    pub max_entries: usize,
    pub max_entry_bytes: u64,
    pub max_total_bytes: u64,
    pub max_compression_ratio: u64,
    pub ratio_check_min_bytes: u64,
}

impl Default for ZipExtractLimits {
    fn default() -> Self {
        Self {
            max_entries: 16_384,
            max_entry_bytes: 128 * 1024 * 1024,
            max_total_bytes: 512 * 1024 * 1024,
            max_compression_ratio: 200,
            ratio_check_min_bytes: 1024 * 1024,
        }
    }
}

/// Safely extracts a ZIP archive (such as an Android `.aar`) into `dest_dir`.
///
/// Validates every Central Directory header before writing to disk: rejects path traversal (`..`,
/// absolute paths, drive prefixes, NUL/control characters, `:` stream suffixes), excessive nesting,
/// encrypted entries, ZIP64 sentinels, symlinks/reparse points/special files, unsupported
/// compression methods, and entries exceeding `limits` (count, per-entry, total, or deflate ratio).
pub fn extract_zip_to_dir(
    bytes: &[u8],
    dest_dir: &Path,
    limits: ZipExtractLimits,
) -> Result<(), CliError> {
    let parsed = parse_zip_archive(bytes)?;
    if parsed.len() > limits.max_entries {
        return Err(error_fmt(format_args!(
            "ZIP archive contains {} entries, exceeding limit of {}",
            parsed.len(),
            limits.max_entries
        )));
    }

    let mut is_dir_flags = Vec::with_capacity(parsed.len());
    let mut total_uncompressed: u64 = 0;
    for entry in &parsed {
        let name = &entry.name;
        if entry.flags & FLAG_ENCRYPTED != 0 {
            return Err(error_fmt(format_args!(
                "refusing encrypted ZIP entry `{name}`"
            )));
        }
        if name.chars().any(char::is_control) || name.contains(':') {
            return Err(error_fmt(format_args!(
                "ZIP entry path contains forbidden character: {name:?}"
            )));
        }
        if name.split('/').count() > crate::fs_safe::MAX_WALK_DEPTH {
            return Err(error_fmt(format_args!(
                "ZIP entry path exceeds maximum nesting depth {}: `{name}`",
                crate::fs_safe::MAX_WALK_DEPTH
            )));
        }
        if entry.compressed_size == u32::MAX || entry.uncompressed_size == u32::MAX {
            return Err(error_fmt(format_args!(
                "ZIP64 entry `{name}` is not supported"
            )));
        }
        let is_dir = classify_zip_entry_kind(entry)?;
        if is_dir {
            if entry.uncompressed_size != 0 {
                return Err(error_fmt(format_args!(
                    "ZIP directory entry `{name}` has non-zero uncompressed size {}",
                    entry.uncompressed_size
                )));
            }
            is_dir_flags.push(true);
            continue;
        }
        let uncompressed = u64::from(entry.uncompressed_size);
        let compressed = u64::from(entry.compressed_size);
        if uncompressed > limits.max_entry_bytes {
            return Err(error_fmt(format_args!(
                "ZIP entry `{name}` exceeds maximum uncompressed size ({uncompressed} > {} bytes)",
                limits.max_entry_bytes
            )));
        }
        total_uncompressed = total_uncompressed.saturating_add(uncompressed);
        if total_uncompressed > limits.max_total_bytes {
            return Err(error_fmt(format_args!(
                "ZIP archive exceeds maximum total uncompressed size ({total_uncompressed} > {} bytes)",
                limits.max_total_bytes
            )));
        }
        match entry.compression_method {
            METHOD_STORED => {}
            METHOD_DEFLATED => {
                if compressed == 0 && uncompressed > 0 {
                    return Err(error_fmt(format_args!(
                        "ZIP entry `{name}` has zero compressed size for {uncompressed} uncompressed bytes"
                    )));
                }
                if uncompressed >= limits.ratio_check_min_bytes
                    && compressed > 0
                    && uncompressed / compressed > limits.max_compression_ratio
                {
                    return Err(error_fmt(format_args!(
                        "ZIP entry `{name}` exceeds maximum compression ratio ({}:1 > {}:1)",
                        uncompressed / compressed,
                        limits.max_compression_ratio
                    )));
                }
            }
            other => {
                return Err(error_fmt(format_args!(
                    "unsupported ZIP compression method {other} for `{name}`"
                )));
            }
        }
        is_dir_flags.push(false);
    }

    fs::create_dir_all(dest_dir).map_err(|err| {
        error_fmt(format_args!("failed to create {}: {err}", dest_dir.display()))
    })?;
    for (entry, &is_dir) in parsed.iter().zip(&is_dir_flags) {
        let mut out_path = dest_dir.to_path_buf();
        let mut segs = entry.name.split('/').peekable();
        while let Some(seg) = segs.next() {
            out_path.push(seg);
            if !out_path.starts_with(dest_dir) {
                return Err(error_fmt(format_args!(
                    "ZIP entry `{}` escapes destination directory",
                    entry.name
                )));
            }
            let is_last = segs.peek().is_none();
            if !is_last || is_dir {
                ensure_real_dir(&out_path)?;
            }
        }
        if is_dir {
            continue;
        }
        if fs::symlink_metadata(&out_path).is_ok() {
            return Err(error_fmt(format_args!(
                "ZIP entry `{}` collides with an existing path at {}",
                entry.name,
                out_path.display()
            )));
        }
        let data = decode_zip_entry(entry, limits.max_entry_bytes)?;
        fs::write(&out_path, &data).map_err(|err| {
            error_fmt(format_args!("failed to write {}: {err}", out_path.display()))
        })?;
    }
    Ok(())
}

fn classify_zip_entry_kind(entry: &ParsedZipEntry<'_>) -> Result<bool, CliError> {
    let host_os = (entry.version_made_by >> 8) as u8;
    let unix_type = (entry.external_attrs >> 16) & S_IFMT;
    if unix_type == S_IFLNK {
        return Err(error_fmt(format_args!(
            "refusing symlink ZIP entry `{}`",
            entry.name
        )));
    }
    let is_unix_host = host_os == HOST_OS_UNIX || host_os == HOST_OS_DARWIN;
    if is_unix_host && unix_type != 0 && unix_type != S_IFREG && unix_type != S_IFDIR {
        return Err(error_fmt(format_args!(
            "refusing special-file ZIP entry `{}` (mode {unix_type:#o})",
            entry.name
        )));
    }
    let is_win_host = host_os == HOST_OS_DOS || host_os == HOST_OS_NTFS;
    if is_win_host && (entry.external_attrs & WIN_ATTR_REPARSE_POINT) != 0 {
        return Err(error_fmt(format_args!(
            "refusing symlink/reparse-point ZIP entry `{}`",
            entry.name
        )));
    }
    let is_dir = entry.raw_is_dir
        || (is_unix_host && unix_type == S_IFDIR)
        || (is_win_host
            && (entry.external_attrs & DOS_ATTR_DIR) != 0
            && entry.uncompressed_size == 0);
    Ok(is_dir)
}

fn ensure_real_dir(path: &Path) -> Result<(), CliError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => Ok(()),
        Ok(_) => Err(error_fmt(format_args!(
            "ZIP directory path collides with non-directory or symlink at {}",
            path.display()
        ))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => fs::create_dir(path)
            .map_err(|e| error_fmt(format_args!("failed to create {}: {e}", path.display()))),
        Err(err) => Err(error_fmt(format_args!(
            "failed to inspect {}: {err}",
            path.display()
        ))),
    }
}
