//! Hardened, zero-dependency pure-Rust ZIP reader and bounded RFC 1951 DEFLATE inflater for
//! `.lottie` (dotLottie) archives.
//!
//! Enforces strict anti-ZIP-bomb and anti-path-traversal invariants before and during extraction:
//! - Archive total byte ceiling (`max_archive_bytes`)
//! - Maximum central-directory entry count (`max_entries`)
//! - Per-entry and cumulative archive decompressed byte caps (`max_entry_bytes`,
//!   `max_total_decompressed_bytes`), enforced both on declared headers and mid-stream during
//!   inflation so crafted headers cannot force unbounded allocation
//! - Compression ratio ceiling (`max_compression_ratio`) enforced on both declared and actual
//!   inflated byte counts
//! - Strict UTF-8 relative path validation rejecting `..`, `.`, leading `/`, backslashes `\`,
//!   drive/scheme colons `:`, NUL/control characters, duplicate paths, Unix/Darwin symlinks,
//!   encrypted entries, overlapping entry ranges, and Local-vs-Central-Directory header mismatches
//! - Exact CRC-32 verification for every extracted entry

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::deflate::{MIN_RATIO_CHECK_BYTES, crc32, inflate_raw_bounded};
use super::dotlottie::DotLottieLimits;
use super::limits::LottieError;

const SIG_LFH: u32 = 0x0403_4b50;
const SIG_CD: u32 = 0x0201_4b50;
const SIG_EOCD: u32 = 0x0605_4b50;

const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

const MAX_ENTRY_NAME_BYTES: usize = 512;
/// Validates and normalizes an archive-relative path (rejecting traversal, absolute paths,
/// backslashes, Windows drive letters, NUL/control characters, and empty segments).
///
/// Returns `Ok(None)` for valid directory entries (trailing `/`), `Ok(Some(path))` for valid
/// file paths, or `Err(LottieError::ArchivePathTraversal(_))` for unsafe paths.
pub(super) fn normalize_archive_path(raw: &str) -> Result<Option<String>, LottieError> {
    if raw.is_empty() || raw.len() > MAX_ENTRY_NAME_BYTES {
        return Err(LottieError::ArchivePathTraversal(
            "archive entry path is empty or exceeds 512 bytes".into(),
        ));
    }
    if raw.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f || b == b'\\') {
        return Err(LottieError::ArchivePathTraversal(format!(
            "archive entry path contains forbidden characters: {raw:?}"
        )));
    }
    if raw.starts_with('/') {
        return Err(path_traversal("absolute archive entry path is forbidden: ", raw));
    }
    if raw.contains(':') {
        return Err(path_traversal("drive or scheme prefix is forbidden in archive path: ", raw));
    }

    let is_dir = raw.ends_with('/');
    let trimmed = if is_dir { &raw[..raw.len() - 1] } else { raw };
    if trimmed.is_empty() {
        return Err(LottieError::ArchivePathTraversal(
            "root directory entry is forbidden".into(),
        ));
    }

    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(path_traversal("unsafe path segment in archive entry: ", raw));
        }
    }

    if is_dir {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_owned()))
    }
}

/// Validates an untrusted relative asset path (for example Bodymovin `u + p` or manifest id).
pub(super) fn validate_relative_path(raw: &str) -> Result<String, LottieError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(LottieError::ArchivePathTraversal("empty relative path".into()));
    }
    let stripped = trimmed.strip_prefix("./").unwrap_or(trimmed);
    match normalize_archive_path(stripped)? {
        Some(clean) => Ok(clean),
        None => Err(path_traversal("expected file path, found directory: ", raw)),
    }
}

/// Builds an `ArchivePathTraversal` error as `prefix` followed by `raw`, sized exactly and
/// kept out of line so the validators' accept paths stay small.
#[cold]
#[inline(never)]
fn path_traversal(prefix: &str, raw: &str) -> LottieError {
    LottieError::ArchivePathTraversal([prefix, raw].concat())
}

/// Builds an `InvalidArchive` error naming the entry `path` between `prefix` and `suffix`.
#[cold]
#[inline(never)]
fn invalid_entry(prefix: &str, path: &str, suffix: &str) -> LottieError {
    LottieError::InvalidArchive([prefix, path, suffix].concat())
}

#[inline]
fn read_u16(bytes: &[u8], off: usize) -> Result<u16, LottieError> {
    let slice = bytes
        .get(off..off.checked_add(2).ok_or_else(|| LottieError::InvalidArchive("offset overflow".into()))?)
        .ok_or_else(|| LottieError::InvalidArchive("unexpected end of zip archive".into()))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32(bytes: &[u8], off: usize) -> Result<u32, LottieError> {
    let slice = bytes
        .get(off..off.checked_add(4).ok_or_else(|| LottieError::InvalidArchive("offset overflow".into()))?)
        .ok_or_else(|| LottieError::InvalidArchive("unexpected end of zip archive".into()))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn check_ratio(compressed: usize, decompressed: usize, max_ratio: usize) -> Result<(), LottieError> {
    if decompressed == 0 {
        return Ok(());
    }
    if compressed == 0 {
        return Err(LottieError::ArchiveCompressionRatioExceeded {
            compressed,
            decompressed,
            max_ratio,
        });
    }
    if decompressed > MIN_RATIO_CHECK_BYTES
        && max_ratio > 0
        && decompressed > compressed.saturating_mul(max_ratio)
    {
        return Err(LottieError::ArchiveCompressionRatioExceeded {
            compressed,
            decompressed,
            max_ratio,
        });
    }
    Ok(())
}

/// Validated and extracted entries of a ZIP archive.
#[derive(Clone, Debug)]
pub(super) struct ZipEntries {
    pub(super) files: HashMap<String, Arc<[u8]>>,
    pub(super) order: Vec<String>,
    pub(super) total_decompressed_bytes: usize,
}

/// Parses and inflates all file entries in a ZIP archive under strict `DotLottieLimits`.
pub(super) fn read_zip_archive(
    bytes: &[u8],
    limits: &DotLottieLimits,
) -> Result<ZipEntries, LottieError> {
    if bytes.len() > limits.max_archive_bytes {
        return Err(LottieError::ArchiveSizeLimitExceeded {
            bytes: bytes.len(),
            max: limits.max_archive_bytes,
        });
    }
    if bytes.len() < 22 {
        return Err(LottieError::InvalidArchive("zip archive truncated (< 22 bytes)".into()));
    }

    let eocd_pos = find_eocd(bytes)?;
    let disk_num = read_u16(bytes, eocd_pos + 4)?;
    let cd_disk = read_u16(bytes, eocd_pos + 6)?;
    let entries_disk = read_u16(bytes, eocd_pos + 8)?;
    let total_entries = read_u16(bytes, eocd_pos + 10)?;
    let cd_size = read_u32(bytes, eocd_pos + 12)?;
    let cd_offset = read_u32(bytes, eocd_pos + 16)?;

    if disk_num != 0 || cd_disk != 0 || entries_disk != total_entries {
        return Err(LottieError::InvalidArchive("multi-disk zip archives are not supported".into()));
    }
    if total_entries == u16::MAX || cd_size == u32::MAX || cd_offset == u32::MAX {
        return Err(LottieError::InvalidArchive("ZIP64 archives are not supported".into()));
    }
    let entry_count = usize::from(total_entries);
    if entry_count > limits.max_entries {
        return Err(LottieError::ArchiveEntryLimitExceeded {
            count: entry_count,
            max: limits.max_entries,
        });
    }

    let cd_start = cd_offset as usize;
    let cd_len = cd_size as usize;
    let cd_end = cd_start
        .checked_add(cd_len)
        .filter(|&end| end <= eocd_pos)
        .ok_or_else(|| LottieError::InvalidArchive("central directory out of bounds".into()))?;

    struct PendingEntry<'a> {
        clean_path: String,
        method: u16,
        expected_crc: u32,
        comp_size: usize,
        uncomp_size: usize,
        data_slice: &'a [u8],
    }

    let mut pending: Vec<PendingEntry<'_>> = Vec::with_capacity(entry_count);
    let mut seen_paths: HashSet<String> = HashSet::with_capacity(entry_count);
    let mut intervals: Vec<(usize, usize)> = Vec::with_capacity(entry_count);
    let mut pos = cd_start;
    let mut total_declared: usize = 0;

    for _ in 0..entry_count {
        if pos.checked_add(46).is_none_or(|end| end > cd_end) {
            return Err(LottieError::InvalidArchive("truncated central directory entry".into()));
        }
        if read_u32(bytes, pos)? != SIG_CD {
            return Err(LottieError::InvalidArchive("invalid central directory signature".into()));
        }

        let version_made = read_u16(bytes, pos + 4)?;
        let flags = read_u16(bytes, pos + 8)?;
        let method = read_u16(bytes, pos + 10)?;
        let expected_crc = read_u32(bytes, pos + 16)?;
        let comp_u32 = read_u32(bytes, pos + 20)?;
        let uncomp_u32 = read_u32(bytes, pos + 24)?;
        let name_len = usize::from(read_u16(bytes, pos + 28)?);
        let extra_len = usize::from(read_u16(bytes, pos + 30)?);
        let comment_len = usize::from(read_u16(bytes, pos + 32)?);
        let ext_attr = read_u32(bytes, pos + 38)?;
        let lfh_offset_u32 = read_u32(bytes, pos + 42)?;

        if flags & 0x01 != 0 {
            return Err(LottieError::InvalidArchive("encrypted zip entries are not supported".into()));
        }
        if comp_u32 == u32::MAX || uncomp_u32 == u32::MAX || lfh_offset_u32 == u32::MAX {
            return Err(LottieError::InvalidArchive("ZIP64 entry sizes are not supported".into()));
        }
        if method != METHOD_STORE && method != METHOD_DEFLATE {
            return Err(LottieError::InvalidArchive(format!(
                "unsupported zip compression method: {method}"
            )));
        }
        // Reject Unix (3) and Darwin/macOS (19) symlinks (S_IFLNK = 0o120000 in upper 16 bits of
        // external attributes).
        if matches!(version_made >> 8, 3 | 19) && ((ext_attr >> 16) & 0o17_0000) == 0o12_0000 {
            return Err(LottieError::ArchivePathTraversal(
                "symbolic link entries are forbidden in .lottie archives".into(),
            ));
        }

        let name_start = pos + 46;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| LottieError::InvalidArchive("central directory filename out of bounds".into()))?;
        let next_pos = name_end
            .checked_add(extra_len)
            .and_then(|p| p.checked_add(comment_len))
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| LottieError::InvalidArchive("central directory extra/comment out of bounds".into()))?;

        let raw_name_bytes = &bytes[name_start..name_end];
        let raw_name = std::str::from_utf8(raw_name_bytes)
            .map_err(|_| LottieError::ArchivePathTraversal("non-UTF-8 archive entry path".into()))?;
        let normalized = normalize_archive_path(raw_name)?;

        let comp_size = comp_u32 as usize;
        let uncomp_size = uncomp_u32 as usize;
        let lfh_offset = lfh_offset_u32 as usize;

        if uncomp_size > limits.max_entry_bytes {
            return Err(LottieError::ArchiveSizeLimitExceeded {
                bytes: uncomp_size,
                max: limits.max_entry_bytes,
            });
        }
        total_declared = total_declared
            .checked_add(uncomp_size)
            .ok_or(LottieError::ArchiveSizeLimitExceeded {
                bytes: usize::MAX,
                max: limits.max_total_decompressed_bytes,
            })?;
        if total_declared > limits.max_total_decompressed_bytes {
            return Err(LottieError::ArchiveSizeLimitExceeded {
                bytes: total_declared,
                max: limits.max_total_decompressed_bytes,
            });
        }
        check_ratio(comp_size, uncomp_size, limits.max_compression_ratio)?;

        let (data_slice, data_end) = validate_lfh_and_slice(
            bytes,
            lfh_offset,
            cd_start,
            raw_name_bytes,
            method,
            expected_crc,
            comp_u32,
            uncomp_u32,
        )?;
        intervals.push((lfh_offset, data_end));

        if let Some(clean_path) = normalized {
            if !seen_paths.insert(clean_path.clone()) {
                return Err(invalid_entry("duplicate zip archive entry: ", &clean_path, ""));
            }
            pending.push(PendingEntry {
                clean_path,
                method,
                expected_crc,
                comp_size,
                uncomp_size,
                data_slice,
            });
        }

        pos = next_pos;
    }

    if pos != cd_end {
        return Err(LottieError::InvalidArchive(
            "central directory length mismatch".into(),
        ));
    }

    // Reject Fifield-style overlapping-entry ZIP bombs before inflating any entry payload.
    rune_core::sort::small_sort_unstable_by(&mut intervals, |a, b| a < b);
    for pair in intervals.windows(2) {
        let prev_end = pair[0].1;
        let start = pair[1].0;
        if prev_end > start {
            return Err(LottieError::InvalidArchive(
                "overlapping zip archive entries are forbidden".into(),
            ));
        }
    }

    let mut files: HashMap<String, Arc<[u8]>> = HashMap::with_capacity(pending.len());
    let mut order: Vec<String> = Vec::with_capacity(pending.len());
    let mut total_decompressed: usize = 0;

    for entry in pending {
        let PendingEntry {
            clean_path,
            method,
            expected_crc,
            comp_size,
            uncomp_size,
            data_slice,
        } = entry;

        let remaining_budget = limits
            .max_total_decompressed_bytes
            .saturating_sub(total_decompressed);
        let entry_cap = limits.max_entry_bytes.min(remaining_budget);

        let inflated = match method {
            METHOD_STORE => {
                if comp_size != uncomp_size {
                    return Err(LottieError::InvalidArchive(
                        "stored zip entry size mismatch".into(),
                    ));
                }
                if data_slice.len() > entry_cap {
                    return Err(LottieError::ArchiveSizeLimitExceeded {
                        bytes: data_slice.len(),
                        max: entry_cap,
                    });
                }
                data_slice.to_vec()
            }
            METHOD_DEFLATE => {
                let ratio_cap = if limits.max_compression_ratio > 0 {
                    comp_size
                        .saturating_mul(limits.max_compression_ratio)
                        .max(MIN_RATIO_CHECK_BYTES)
                } else {
                    usize::MAX
                };
                let hard_cap = entry_cap.min(ratio_cap);
                let out = inflate_raw_bounded(data_slice, hard_cap, comp_size, limits)?;
                if out.len() != uncomp_size {
                    return Err(invalid_entry("zip entry ", &clean_path, " decompressed size mismatch"));
                }
                out
            }
            _ => unreachable!(),
        };

        check_ratio(comp_size, inflated.len(), limits.max_compression_ratio)?;
        if crc32(&inflated) != expected_crc {
            return Err(invalid_entry("CRC-32 mismatch for zip entry: ", &clean_path, ""));
        }

        total_decompressed = total_decompressed
            .checked_add(inflated.len())
            .filter(|&n| n <= limits.max_total_decompressed_bytes)
            .ok_or(LottieError::ArchiveSizeLimitExceeded {
                bytes: usize::MAX,
                max: limits.max_total_decompressed_bytes,
            })?;

        order.push(clean_path.clone());
        files.insert(clean_path, Arc::from(inflated));
    }

    Ok(ZipEntries {
        files,
        order,
        total_decompressed_bytes: total_decompressed,
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_lfh_and_slice<'a>(
    bytes: &'a [u8],
    lfh_offset: usize,
    cd_start: usize,
    cd_raw_name: &[u8],
    cd_method: u16,
    cd_crc: u32,
    cd_comp: u32,
    cd_uncomp: u32,
) -> Result<(&'a [u8], usize), LottieError> {
    if lfh_offset.checked_add(30).is_none_or(|end| end > cd_start) {
        return Err(LottieError::InvalidArchive("local file header out of bounds".into()));
    }
    if read_u32(bytes, lfh_offset)? != SIG_LFH {
        return Err(LottieError::InvalidArchive("invalid local file header signature".into()));
    }
    let lfh_flags = read_u16(bytes, lfh_offset + 6)?;
    if lfh_flags & 0x01 != 0 {
        return Err(LottieError::InvalidArchive("encrypted zip local entry is not supported".into()));
    }
    let lfh_method = read_u16(bytes, lfh_offset + 8)?;
    if lfh_method != cd_method {
        return Err(LottieError::InvalidArchive(
            "local and central directory compression methods differ".into(),
        ));
    }
    if lfh_flags & 0x08 == 0 {
        let lfh_crc = read_u32(bytes, lfh_offset + 14)?;
        let lfh_comp = read_u32(bytes, lfh_offset + 18)?;
        let lfh_uncomp = read_u32(bytes, lfh_offset + 22)?;
        if lfh_crc != cd_crc || lfh_comp != cd_comp || lfh_uncomp != cd_uncomp {
            return Err(LottieError::InvalidArchive(
                "local and central directory entry metadata differ".into(),
            ));
        }
    }
    let lfh_name_len = usize::from(read_u16(bytes, lfh_offset + 26)?);
    let lfh_extra_len = usize::from(read_u16(bytes, lfh_offset + 28)?);
    let name_start = lfh_offset + 30;
    let name_end = name_start
        .checked_add(lfh_name_len)
        .filter(|&end| end <= cd_start)
        .ok_or_else(|| LottieError::InvalidArchive("local filename out of bounds".into()))?;
    if &bytes[name_start..name_end] != cd_raw_name {
        return Err(LottieError::InvalidArchive(
            "local and central directory filenames differ".into(),
        ));
    }
    let data_start = name_end
        .checked_add(lfh_extra_len)
        .filter(|&end| end <= cd_start)
        .ok_or_else(|| LottieError::InvalidArchive("local extra field out of bounds".into()))?;
    let data_end = data_start
        .checked_add(cd_comp as usize)
        .filter(|&end| end <= cd_start)
        .ok_or_else(|| LottieError::InvalidArchive("zip entry payload out of bounds".into()))?;
    Ok((&bytes[data_start..data_end], data_end))
}

fn find_eocd(bytes: &[u8]) -> Result<usize, LottieError> {
    let min_start = bytes.len().saturating_sub(22 + usize::from(u16::MAX));
    let mut pos = bytes.len() - 22;
    loop {
        if read_u32(bytes, pos)? == SIG_EOCD {
            let comment_len = usize::from(read_u16(bytes, pos + 20)?);
            if pos + 22 + comment_len == bytes.len() {
                return Ok(pos);
            }
        }
        if pos == min_start {
            break;
        }
        pos -= 1;
    }
    Err(LottieError::InvalidArchive(
        "missing ZIP end-of-central-directory record".into(),
    ))
}
