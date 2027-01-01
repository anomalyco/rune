//! Zero-dependency pure-Rust ZIP merger/writer for Android APKs and JARs.
//!
//! Copies all existing entries from `aapt2 link`'s base APK verbatim (preserving compression
//! methods, CRCs, and resource alignment) and appends new uncompressed (`STORED`) entries for
//! `classes*.dex` and `lib/<abi>/*.so` so `zipalign -P 16 4` can align every native library on
//! 16 KiB page boundaries across Windows, macOS, and Linux without an external `zip` binary.

use std::collections::BTreeSet;

use crate::CliError;
use crate::args::error_fmt;

const LFH_SIG: u32 = 0x0403_4b50;
const CDH_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;

pub const METHOD_STORED: u16 = 0;
pub const METHOD_DEFLATED: u16 = 8;
const FLAG_DATA_DESCRIPTOR: u16 = 0x0008;
/// Deterministic DOS timestamp: 1980-01-01 00:00:00.
const DETERMINISTIC_DOS_TIME: u16 = 0x0000;
const DETERMINISTIC_DOS_DATE: u16 = 0x0021;
/// Maximum uncompressed size permitted when extracting a single ZIP/APK entry (512 MiB).
pub const MAX_ZIP_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum total uncompressed bytes permitted when extracting an entire library archive (512 MiB).
pub const MAX_ZIP_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// Parsed read-only view over a ZIP/JAR/AAR archive parsed once from memory.
pub struct ZipArchive<'a> {
    entries: Vec<ZipArchiveEntry<'a>>,
}

/// One validated entry inside a [`ZipArchive`].
pub struct ZipArchiveEntry<'a> {
    pub name: String,
    pub is_dir: bool,
    pub compression_method: u16,
    pub crc32: u32,
    pub uncompressed_size: u32,
    payload: &'a [u8],
}

impl<'a> ZipArchive<'a> {
    /// Parses a ZIP/JAR/AAR archive from `bytes`, rejecting path traversal, symlinks, and
    /// duplicate file entries while tolerating directory entries (including `./` and duplicate
    /// directory records emitted by some JAR packagers).
    pub fn parse(bytes: &'a [u8]) -> Result<Self, CliError> {
        let parsed = parse_zip_entries_raw(
            bytes,
            ZipParseOptions {
                allow_lenient_dirs: true,
                reject_symlinks: true,
            },
        )?;
        let entries = parsed
            .into_iter()
            .map(|e| ZipArchiveEntry {
                name: e.name,
                is_dir: e.is_dir,
                compression_method: e.compression_method,
                crc32: e.crc32,
                uncompressed_size: e.uncompressed_size,
                payload: e.payload,
            })
            .collect();
        Ok(Self { entries })
    }

    pub fn entries(&self) -> &[ZipArchiveEntry<'a>] {
        &self.entries
    }
}

impl ZipArchiveEntry<'_> {
    /// Extracts and CRC-verifies this entry's uncompressed bytes.
    pub fn read_data(&self) -> Result<Vec<u8>, CliError> {
        inflate_zip_entry(
            &self.name,
            self.compression_method,
            self.uncompressed_size,
            self.crc32,
            self.payload,
        )
    }
}

/// Compression mode for an entry written into a ZIP/APK archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZipCompression {
    /// Uncompressed (`STORED`, method 0) — default for 16 KiB page-aligned `.so` libraries.
    Stored,
    /// RFC 1951 DEFLATE (method 8) at level 9 (maximum compression) via `rune_deflate`.
    DeflateLevel9,
}

/// An uncompressed (`STORED`) entry to write into a ZIP/APK/JAR archive.
#[derive(Debug, Clone)]
pub struct StoredEntry<'a> {
    pub name: String,
    pub data: &'a [u8],
}

/// An entry with explicit compression mode to write into a ZIP/APK archive.
#[derive(Debug, Clone)]
pub struct ApkZipEntry<'a> {
    pub name: String,
    pub data: &'a [u8],
    pub compression: ZipCompression,
}

/// Summary of an entry parsed from a ZIP archive's Central Directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntrySummary {
    pub name: String,
    pub compression_method: u16,
    pub crc32: u32,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
}

/// Computes standard IEEE 802.3 CRC-32 checksum.
pub fn crc32(bytes: &[u8]) -> u32 {
    rune_deflate::crc32(bytes)
}

/// Normalizes a ZIP entry path to POSIX `/` separators and rejects empty paths, NUL bytes,
/// leading root separators (`/` or `\`), Windows drive prefixes (`C:\...`, `C:/...`),
/// and parent-directory traversal (`..`).
pub fn normalize_zip_path(raw: &str) -> Result<String, CliError> {
    if raw.is_empty() {
        return Err(CliError::new("ZIP entry path cannot be empty"));
    }
    if raw.contains('\0') {
        return Err(error_fmt(format_args!(
            "ZIP entry path contains forbidden NUL byte: {raw:?}"
        )));
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(error_fmt(format_args!(
            "ZIP entry path must be relative (cannot start with root separator): {raw}"
        )));
    }
    if has_windows_drive_prefix(raw) {
        return Err(error_fmt(format_args!(
            "ZIP entry path cannot contain a Windows drive prefix: {raw}"
        )));
    }

    let replaced = raw.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(error_fmt(format_args!(
                "ZIP entry path contains forbidden `..` segment: {raw}"
            )));
        }
        if has_windows_drive_prefix(seg) {
            return Err(error_fmt(format_args!(
                "ZIP entry path cannot contain a Windows drive prefix: {raw}"
            )));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(error_fmt(format_args!("invalid ZIP entry path: {raw}")));
    }
    Ok(parts.join("/"))
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Creates a brand-new ZIP/JAR containing only `STORED` entries.
pub fn write_stored_zip(entries: &[StoredEntry<'_>]) -> Result<Vec<u8>, CliError> {
    let mut out = Vec::new();
    let mut cd_records = Vec::with_capacity(entries.len());
    let mut seen = BTreeSet::new();

    for entry in entries {
        let name = normalize_zip_path(&entry.name)?;
        if !seen.insert(name.clone()) {
            return Err(error_fmt(format_args!(
                "duplicate ZIP entry path: {name}"
            )));
        }
        let rec = write_stored_entry(&mut out, &name, entry.data)?;
        cd_records.push(rec);
    }

    finish_zip(&mut out, &cd_records)?;
    Ok(out)
}

/// Merges an existing base APK ZIP (`base_apk_bytes`, e.g. from `aapt2 link`) with newly appended
/// uncompressed (`STORED`) entries (`classes*.dex`, `lib/<abi>/*.so`).
///
/// Existing entries whose normalized names collide with `extra_entries` are replaced by the new
/// entry so the resulting APK never contains duplicate archive members.
pub fn merge_apk_zip(
    base_apk_bytes: &[u8],
    extra_entries: &[StoredEntry<'_>],
) -> Result<Vec<u8>, CliError> {
    let entries: Vec<ApkZipEntry<'_>> = extra_entries
        .iter()
        .map(|entry| ApkZipEntry {
            name: entry.name.clone(),
            data: entry.data,
            compression: ZipCompression::Stored,
        })
        .collect();
    merge_apk_zip_with_compression(base_apk_bytes, &entries)
}

/// Merges an existing base APK ZIP (`base_apk_bytes`) with newly appended entries written using
/// each entry's configured [`ZipCompression`] (`STORED` or level-9 `DEFLATED`).
pub fn merge_apk_zip_with_compression(
    base_apk_bytes: &[u8],
    extra_entries: &[ApkZipEntry<'_>],
) -> Result<Vec<u8>, CliError> {
    let parsed = parse_zip_archive(base_apk_bytes)?;

    let mut normalized_extras: Vec<(String, &[u8], ZipCompression)> =
        Vec::with_capacity(extra_entries.len());
    let mut extra_names = BTreeSet::new();
    for entry in extra_entries {
        let name = normalize_zip_path(&entry.name)?;
        if !extra_names.insert(name.clone()) {
            return Err(error_fmt(format_args!(
                "duplicate APK entry path: {name}"
            )));
        }
        normalized_extras.push((name, entry.data, entry.compression));
    }

    let extra_payload_len: usize = normalized_extras.iter().map(|(_, d, _)| d.len()).sum();
    let mut out = Vec::with_capacity(
        base_apk_bytes
            .len()
            .saturating_add(extra_payload_len)
            .saturating_add(4096),
    );
    let mut cd_records = Vec::with_capacity(parsed.len() + normalized_extras.len());

    for entry in parsed {
        if extra_names.contains(&entry.name) {
            continue;
        }
        let offset = u32::try_from(out.len())
            .map_err(|_| CliError::new("APK exceeds 4 GiB standard ZIP limit"))?;
        let clean_flags = entry.flags & !FLAG_DATA_DESCRIPTOR;
        let name_bytes = entry.name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| CliError::new("ZIP entry name exceeds 65535 bytes"))?;
        let local_extra_len = u16::try_from(entry.local_extra.len())
            .map_err(|_| CliError::new("ZIP local extra field exceeds 65535 bytes"))?;

        push_u32(&mut out, LFH_SIG);
        push_u16(&mut out, entry.version_needed);
        push_u16(&mut out, clean_flags);
        push_u16(&mut out, entry.compression_method);
        push_u16(&mut out, entry.mod_time);
        push_u16(&mut out, entry.mod_date);
        push_u32(&mut out, entry.crc32);
        push_u32(&mut out, entry.compressed_size);
        push_u32(&mut out, entry.uncompressed_size);
        push_u16(&mut out, name_len);
        push_u16(&mut out, local_extra_len);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(entry.local_extra);
        out.extend_from_slice(entry.payload);

        cd_records.push(CentralDirRecord {
            version_made_by: entry.version_made_by,
            version_needed: entry.version_needed,
            flags: clean_flags,
            compression_method: entry.compression_method,
            mod_time: entry.mod_time,
            mod_date: entry.mod_date,
            crc32: entry.crc32,
            compressed_size: entry.compressed_size,
            uncompressed_size: entry.uncompressed_size,
            name: entry.name,
            cd_extra: entry.cd_extra.to_vec(),
            comment: entry.comment.to_vec(),
            internal_attrs: entry.internal_attrs,
            external_attrs: entry.external_attrs,
            local_header_offset: offset,
        });
    }

    for (name, data, compression) in normalized_extras {
        let rec = write_zip_entry(&mut out, &name, data, compression)?;
        cd_records.push(rec);
    }

    finish_zip(&mut out, &cd_records)?;
    Ok(out)
}

/// Reads and validates all Central Directory entries from a ZIP/APK byte slice.
pub fn read_zip_entries(bytes: &[u8]) -> Result<Vec<ZipEntrySummary>, CliError> {
    let parsed = parse_zip_archive(bytes)?;
    Ok(parsed
        .into_iter()
        .map(|e| ZipEntrySummary {
            name: e.name,
            compression_method: e.compression_method,
            crc32: e.crc32,
            compressed_size: e.compressed_size,
            uncompressed_size: e.uncompressed_size,
        })
        .collect())
}

/// Extracts and CRC-verifies a single `STORED` or `DEFLATED` entry from a ZIP/APK byte slice.
pub fn read_zip_entry_data(bytes: &[u8], entry_name: &str) -> Result<Vec<u8>, CliError> {
    let target = normalize_zip_path(entry_name)?;
    let parsed = parse_zip_archive(bytes)?;
    let entry = parsed
        .into_iter()
        .find(|e| e.name == target)
        .ok_or_else(|| error_fmt(format_args!("ZIP entry not found: {target}")))?;
    inflate_zip_entry(
        &target,
        entry.compression_method,
        entry.uncompressed_size,
        entry.crc32,
        entry.payload,
    )
}

fn inflate_zip_entry(
    target: &str,
    compression_method: u16,
    uncompressed_size: u32,
    expected_crc: u32,
    payload: &[u8],
) -> Result<Vec<u8>, CliError> {
    let uncompressed_u64 = u64::from(uncompressed_size);
    if uncompressed_u64 > MAX_ZIP_ENTRY_BYTES {
        return Err(error_fmt(format_args!(
            "ZIP entry `{target}` exceeds maximum uncompressed size ({uncompressed_u64} > {MAX_ZIP_ENTRY_BYTES} bytes)"
        )));
    }
    let data = match compression_method {
        METHOD_STORED => payload.to_vec(),
        METHOD_DEFLATED => rune_deflate::decompress_raw_limit(payload, uncompressed_size as usize)
            .map_err(|err| {
                error_fmt(format_args!(
                    "failed to inflate ZIP entry `{target}`: {err}"
                ))
            })?,
        other => {
            return Err(error_fmt(format_args!(
                "unsupported ZIP compression method {other} for `{target}`"
            )));
        }
    };
    if data.len() != uncompressed_size as usize {
        return Err(error_fmt(format_args!(
            "ZIP entry `{target}` uncompressed size mismatch: expected {uncompressed_size}, got {}",
            data.len()
        )));
    }
    let actual_crc = crc32(&data);
    if actual_crc != expected_crc {
        return Err(error_fmt(format_args!(
            "ZIP entry `{target}` CRC-32 mismatch: expected {expected_crc:#010x}, got {actual_crc:#010x}"
        )));
    }
    Ok(data)
}

struct ParsedZipEntry<'a> {
    version_made_by: u16,
    version_needed: u16,
    flags: u16,
    compression_method: u16,
    mod_time: u16,
    mod_date: u16,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    name: String,
    is_dir: bool,
    local_extra: &'a [u8],
    cd_extra: &'a [u8],
    comment: &'a [u8],
    internal_attrs: u16,
    external_attrs: u32,
    payload: &'a [u8],
}

#[derive(Clone, Copy)]
struct ZipParseOptions {
    allow_lenient_dirs: bool,
    reject_symlinks: bool,
}

struct CentralDirRecord {
    version_made_by: u16,
    version_needed: u16,
    flags: u16,
    compression_method: u16,
    mod_time: u16,
    mod_date: u16,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    name: String,
    cd_extra: Vec<u8>,
    comment: Vec<u8>,
    internal_attrs: u16,
    external_attrs: u32,
    local_header_offset: u32,
}

fn write_stored_entry(
    out: &mut Vec<u8>,
    name: &str,
    data: &[u8],
) -> Result<CentralDirRecord, CliError> {
    write_zip_entry(out, name, data, ZipCompression::Stored)
}

fn write_zip_entry(
    out: &mut Vec<u8>,
    name: &str,
    data: &[u8],
    compression: ZipCompression,
) -> Result<CentralDirRecord, CliError> {
    let offset = u32::try_from(out.len())
        .map_err(|_| CliError::new("APK exceeds 4 GiB standard ZIP limit"))?;
    let uncompressed_size = u32::try_from(data.len())
        .map_err(|_| error_fmt(format_args!("ZIP entry `{name}` exceeds 4 GiB limit")))?;
    let name_bytes = name.as_bytes();
    let name_len = u16::try_from(name_bytes.len())
        .map_err(|_| CliError::new("ZIP entry name exceeds 65535 bytes"))?;
    let checksum = crc32(data);

    let deflated_buf: Vec<u8>;
    let (method, payload) = match compression {
        ZipCompression::Stored => (METHOD_STORED, data),
        ZipCompression::DeflateLevel9 => {
            deflated_buf = rune_deflate::compress_raw(data, 9);
            (METHOD_DEFLATED, deflated_buf.as_slice())
        }
    };
    let compressed_size = u32::try_from(payload.len())
        .map_err(|_| error_fmt(format_args!("ZIP entry `{name}` exceeds 4 GiB limit")))?;

    push_u32(out, LFH_SIG);
    push_u16(out, 20); // version needed: 2.0
    push_u16(out, 0); // flags
    push_u16(out, method);
    push_u16(out, DETERMINISTIC_DOS_TIME);
    push_u16(out, DETERMINISTIC_DOS_DATE);
    push_u32(out, checksum);
    push_u32(out, compressed_size);
    push_u32(out, uncompressed_size);
    push_u16(out, name_len);
    push_u16(out, 0); // extra len
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(payload);

    Ok(CentralDirRecord {
        version_made_by: 20,
        version_needed: 20,
        flags: 0,
        compression_method: method,
        mod_time: DETERMINISTIC_DOS_TIME,
        mod_date: DETERMINISTIC_DOS_DATE,
        crc32: checksum,
        compressed_size,
        uncompressed_size,
        name: name.to_string(),
        cd_extra: Vec::new(),
        comment: Vec::new(),
        internal_attrs: 0,
        external_attrs: 0,
        local_header_offset: offset,
    })
}

fn finish_zip(out: &mut Vec<u8>, records: &[CentralDirRecord]) -> Result<(), CliError> {
    let cd_offset = u32::try_from(out.len())
        .map_err(|_| CliError::new("APK exceeds 4 GiB standard ZIP limit"))?;
    let total_entries = u16::try_from(records.len())
        .map_err(|_| CliError::new("APK exceeds 65535 ZIP entries"))?;

    for rec in records {
        let name_bytes = rec.name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| CliError::new("ZIP entry name exceeds 65535 bytes"))?;
        let extra_len = u16::try_from(rec.cd_extra.len())
            .map_err(|_| CliError::new("ZIP central directory extra exceeds 65535 bytes"))?;
        let comment_len = u16::try_from(rec.comment.len())
            .map_err(|_| CliError::new("ZIP entry comment exceeds 65535 bytes"))?;

        push_u32(out, CDH_SIG);
        push_u16(out, rec.version_made_by);
        push_u16(out, rec.version_needed);
        push_u16(out, rec.flags);
        push_u16(out, rec.compression_method);
        push_u16(out, rec.mod_time);
        push_u16(out, rec.mod_date);
        push_u32(out, rec.crc32);
        push_u32(out, rec.compressed_size);
        push_u32(out, rec.uncompressed_size);
        push_u16(out, name_len);
        push_u16(out, extra_len);
        push_u16(out, comment_len);
        push_u16(out, 0); // disk start
        push_u16(out, rec.internal_attrs);
        push_u32(out, rec.external_attrs);
        push_u32(out, rec.local_header_offset);
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&rec.cd_extra);
        out.extend_from_slice(&rec.comment);
    }

    let cd_end = u32::try_from(out.len())
        .map_err(|_| CliError::new("APK exceeds 4 GiB standard ZIP limit"))?;
    let cd_size = cd_end.saturating_sub(cd_offset);

    push_u32(out, EOCD_SIG);
    push_u16(out, 0); // disk number
    push_u16(out, 0); // cd start disk
    push_u16(out, total_entries);
    push_u16(out, total_entries);
    push_u32(out, cd_size);
    push_u32(out, cd_offset);
    push_u16(out, 0); // archive comment len
    Ok(())
}

fn parse_zip_archive(bytes: &[u8]) -> Result<Vec<ParsedZipEntry<'_>>, CliError> {
    parse_zip_entries_raw(
        bytes,
        ZipParseOptions {
            allow_lenient_dirs: false,
            reject_symlinks: false,
        },
    )
}

fn parse_zip_entries_raw(
    bytes: &[u8],
    options: ZipParseOptions,
) -> Result<Vec<ParsedZipEntry<'_>>, CliError> {
    let eocd_pos = find_eocd(bytes)?;
    let total_entries = read_u16(bytes, eocd_pos + 10)?;
    let cd_size = read_u32(bytes, eocd_pos + 12)? as usize;
    let cd_offset = read_u32(bytes, eocd_pos + 16)? as usize;

    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| CliError::new("corrupt ZIP central directory bounds"))?;
    if cd_end > eocd_pos {
        return Err(CliError::new("corrupt ZIP central directory exceeds archive"));
    }

    let mut entries = Vec::with_capacity(usize::from(total_entries));
    let mut seen_names = BTreeSet::new();
    let mut seen_dirs = BTreeSet::new();
    let mut pos = cd_offset;
    for _ in 0..total_entries {
        if pos + 46 > cd_end {
            return Err(CliError::new("truncated ZIP central directory header"));
        }
        if read_u32(bytes, pos)? != CDH_SIG {
            return Err(CliError::new("invalid ZIP central directory signature"));
        }

        let version_made_by = read_u16(bytes, pos + 4)?;
        let version_needed = read_u16(bytes, pos + 6)?;
        let flags = read_u16(bytes, pos + 8)?;
        let compression_method = read_u16(bytes, pos + 10)?;
        let mod_time = read_u16(bytes, pos + 12)?;
        let mod_date = read_u16(bytes, pos + 14)?;
        let crc32 = read_u32(bytes, pos + 16)?;
        let compressed_size = read_u32(bytes, pos + 20)?;
        let uncompressed_size = read_u32(bytes, pos + 24)?;
        let name_len = read_u16(bytes, pos + 28)? as usize;
        let cd_extra_len = read_u16(bytes, pos + 30)? as usize;
        let comment_len = read_u16(bytes, pos + 32)? as usize;
        let internal_attrs = read_u16(bytes, pos + 36)?;
        let external_attrs = read_u32(bytes, pos + 38)?;
        let lfh_offset = read_u32(bytes, pos + 42)? as usize;

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        let extra_end = name_end + cd_extra_len;
        let comment_end = extra_end + comment_len;
        if comment_end > cd_end {
            return Err(CliError::new("truncated ZIP central directory variable fields"));
        }
        let cd_extra = &bytes[name_end..extra_end];
        let comment = &bytes[extra_end..comment_end];
        pos = comment_end;

        let raw_name = String::from_utf8(bytes[name_start..name_end].to_vec()).map_err(|_| {
            if options.allow_lenient_dirs {
                CliError::new("non-UTF-8 entry name in ZIP archive")
            } else {
                CliError::new("non-UTF-8 entry name in base APK ZIP")
            }
        })?;
        let is_dir = raw_name.ends_with('/') || raw_name.ends_with('\\');

        if options.reject_symlinks {
            let unix_mode = (external_attrs >> 16) & 0o170000;
            if (version_made_by >> 8) == 3 && unix_mode == 0o120000 {
                return Err(error_fmt(format_args!(
                    "refusing symlink entry in ZIP archive: {raw_name}"
                )));
            }
        }

        if options.allow_lenient_dirs
            && is_dir
            && raw_name.trim_matches(['/', '\\', '.']).is_empty()
            && !raw_name.contains("..")
        {
            continue;
        }
        let name = normalize_zip_path(&raw_name)?;
        if options.allow_lenient_dirs && is_dir {
            if !seen_dirs.insert(name.clone()) {
                continue;
            }
        } else if !seen_names.insert(name.clone()) {
            return Err(error_fmt(format_args!(
                "duplicate ZIP entry path in archive: {name}"
            )));
        }

        if lfh_offset + 30 > cd_offset {
            return Err(CliError::new("corrupt ZIP local header offset"));
        }
        if read_u32(bytes, lfh_offset)? != LFH_SIG {
            return Err(CliError::new("invalid ZIP local file header signature"));
        }
        let lfh_name_len = read_u16(bytes, lfh_offset + 26)? as usize;
        let lfh_extra_len = read_u16(bytes, lfh_offset + 28)? as usize;
        let local_extra_start = lfh_offset + 30 + lfh_name_len;
        let data_start = local_extra_start + lfh_extra_len;
        let data_end = data_start
            .checked_add(compressed_size as usize)
            .ok_or_else(|| CliError::new("corrupt ZIP entry payload length"))?;
        if data_end > cd_offset {
            return Err(CliError::new("truncated ZIP entry payload"));
        }

        entries.push(ParsedZipEntry {
            version_made_by,
            version_needed,
            flags,
            compression_method,
            mod_time,
            mod_date,
            crc32,
            compressed_size,
            uncompressed_size,
            name,
            is_dir,
            local_extra: &bytes[local_extra_start..data_start],
            cd_extra,
            comment,
            internal_attrs,
            external_attrs,
            payload: &bytes[data_start..data_end],
        });
    }

    Ok(entries)
}

fn find_eocd(bytes: &[u8]) -> Result<usize, CliError> {
    if bytes.len() < 22 {
        return Err(CliError::new("input is too small to be a valid ZIP archive"));
    }
    let min_pos = bytes.len().saturating_sub(22 + 65535);
    let mut pos = bytes.len() - 22;
    loop {
        if read_u32(bytes, pos)? == EOCD_SIG {
            let comment_len = read_u16(bytes, pos + 20)? as usize;
            if pos + 22 + comment_len == bytes.len() {
                return Ok(pos);
            }
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    Err(CliError::new("missing ZIP End of Central Directory record"))
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, CliError> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| CliError::new("unexpected EOF reading ZIP u16"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, CliError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| CliError::new("unexpected EOF reading ZIP u32"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}