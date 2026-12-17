//! Self-extracting Windows `win-setup` (`RNWINSETUP_V1` PE overlay) bundler.
//!
//! Wire-compatible with `crates/rune-update/src/win_install/overlay.rs`:
//!
//! ```text
//! [ PE32 / PE32+ launcher image (WIN_CERTIFICATE stripped, padded to 8 bytes) ]
//! [ Deterministic ZIP payload bytes, padded to 8 bytes                        ]
//! [ SetupMeta JSON bytes (UTF-8), padded to 8 bytes                           ]
//! [ 80-byte RNWINSETUP_V1 footer (8-byte aligned)                             ]
//! [ Optional Authenticode WIN_CERTIFICATE table (DataDirectory[4])            ]
//! ```

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rune_json::Value;

use crate::CliError;
use crate::args::error_fmt;
use crate::bundle::BundleFormat;
use crate::bundle::archive::{
    collect_dir_entries, non_symlink_metadata, sha256, write_bundle_zip,
};
use crate::bundle::config::ResolvedBundleConfig;
use crate::json::{json, parse_slice, sorted_object};

use super::msix::publisher_display_name;
use super::{planned_output_path, windows_exe_name};

/// 16-byte magic identifying an `RNWINSETUP_V1` self-extracting installer overlay.
pub const OVERLAY_MAGIC: [u8; 16] = *b"RNWINSETUP_V1\0\0\0";

/// Exact byte length of the 8-byte aligned `RNWINSETUP_V1` footer.
pub const OVERLAY_FOOTER_SIZE: usize = 80;

/// Maximum permitted `SetupMeta` JSON payload length (256 KiB).
pub const MAX_SETUP_META_BYTES: u64 = 256 * 1024;

/// Maximum ZIP entry count accepted by `rune-update`'s `win_install` overlay extractor.
pub const MAX_SETUP_ZIP_ENTRIES: usize = 32_768;

/// Maximum uncompressed size per ZIP entry accepted by `rune-update` (1 GiB).
pub const MAX_SETUP_ZIP_ENTRY_BYTES: u64 = 1024 * 1024 * 1024;

/// Maximum total uncompressed ZIP payload size accepted by `rune-update` (2 GiB).
pub const MAX_SETUP_ZIP_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Maximum serialized overlay payload archive size accepted by `rune-update` (2 GiB).
pub const MAX_OVERLAY_PAYLOAD_BYTES: u64 = MAX_SETUP_ZIP_TOTAL_BYTES;

/// 16-byte marker embedded in Windows binaries compiled with `rune-update`'s `win-install` CLI.
pub const WIN_INSTALL_MARKER: [u8; 16] = *b"RNWININSTALL_V1\0";

const PE32_MAGIC: u16 = 0x010B;
const PE32_PLUS_MAGIC: u16 = 0x020B;
const IMAGE_DIRECTORY_ENTRY_SECURITY: usize = 4;
const IMAGE_SIZEOF_SECTION_HEADER: u64 = 40;

/// Parsed PE32/PE32+ security directory and checksum header locations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeLayout {
    pub is_pe32_plus: bool,
    pub headers_end: u64,
    pub checksum_offset: u64,
    pub security_dir_offset: Option<u64>,
    pub cert_offset: u64,
    pub cert_size: u64,
}

impl PeLayout {
    /// Returns the byte offset where any PE overlay ends (`cert_offset` when signed, `file_len`
    /// when unsigned), rejecting malformed security directories.
    pub fn overlay_end(&self, file_len: u64) -> Result<u64, CliError> {
        match (self.cert_offset, self.cert_size) {
            (0, 0) => Ok(file_len),
            (off, sz) if off > 0 && sz > 0 => {
                if off < self.headers_end {
                    return Err(error_fmt(format_args!(
                        "PE security directory offset {off} overlaps PE headers (end {})",
                        self.headers_end
                    )));
                }
                let end = off
                    .checked_add(sz)
                    .ok_or_else(|| CliError::new("PE security directory offset + size overflow"))?;
                if end > file_len {
                    return Err(error_fmt(format_args!(
                        "PE security directory ({off}..{end}) extends past EOF ({file_len})"
                    )));
                }
                Ok(off)
            }
            (off, sz) => Err(error_fmt(format_args!(
                "malformed PE security directory: offset={off}, size={sz}"
            ))),
        }
    }
}

/// Fixed 80-byte little-endian `RNWINSETUP_V1` overlay footer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayFooter {
    pub payload_offset: u64,
    pub payload_len: u64,
    pub meta_offset: u64,
    pub meta_len: u64,
    pub payload_sha256: [u8; 32],
}

impl OverlayFooter {
    pub fn to_bytes(&self) -> [u8; OVERLAY_FOOTER_SIZE] {
        let mut out = [0u8; OVERLAY_FOOTER_SIZE];
        out[0..16].copy_from_slice(&OVERLAY_MAGIC);
        out[16..24].copy_from_slice(&self.payload_offset.to_le_bytes());
        out[24..32].copy_from_slice(&self.payload_len.to_le_bytes());
        out[32..40].copy_from_slice(&self.meta_offset.to_le_bytes());
        out[40..48].copy_from_slice(&self.meta_len.to_le_bytes());
        out[48..80].copy_from_slice(&self.payload_sha256);
        out
    }

    pub fn from_bytes(raw: &[u8; OVERLAY_FOOTER_SIZE]) -> Option<Self> {
        if raw[0..16] != OVERLAY_MAGIC {
            return None;
        }
        let u64_at = |start: usize| {
            u64::from_le_bytes([
                raw[start],
                raw[start + 1],
                raw[start + 2],
                raw[start + 3],
                raw[start + 4],
                raw[start + 5],
                raw[start + 6],
                raw[start + 7],
            ])
        };
        let mut payload_sha256 = [0u8; 32];
        payload_sha256.copy_from_slice(&raw[48..80]);
        Some(Self {
            payload_offset: u64_at(16),
            payload_len: u64_at(24),
            meta_offset: u64_at(32),
            meta_len: u64_at(40),
            payload_sha256,
        })
    }
}

/// Verified `RNWINSETUP_V1` overlay parsed back from a setup executable.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSetupOverlay {
    pub overlay_end: u64,
    pub footer: OverlayFooter,
    pub meta: Value,
}

/// Returns `true` if `binary_bytes` contains [`WIN_INSTALL_MARKER`] (`RNWININSTALL_V1\0`).
pub fn has_win_install_marker(binary_bytes: &[u8]) -> bool {
    binary_bytes
        .windows(WIN_INSTALL_MARKER.len())
        .any(|window| window == WIN_INSTALL_MARKER)
}

/// Parses DOS + PE32/PE32+ headers from a seekable reader to locate `IMAGE_DIRECTORY_ENTRY_SECURITY`.
pub fn parse_pe_layout_reader<R: Read + Seek>(
    reader: &mut R,
) -> Result<(PeLayout, u64), CliError> {
    let file_len = reader
        .seek(SeekFrom::End(0))
        .map_err(|e| error_fmt(format_args!("seeking PE EOF: {e}")))?;
    if file_len < 0x40 {
        return Err(CliError::new("file too small to be a PE executable"));
    }
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| error_fmt(format_args!("seeking PE start: {e}")))?;
    let mut dos = [0u8; 0x40];
    reader
        .read_exact(&mut dos)
        .map_err(|e| error_fmt(format_args!("reading DOS header: {e}")))?;
    if &dos[0..2] != b"MZ" {
        return Err(CliError::new("missing DOS 'MZ' signature"));
    }
    let lfanew = u64::from(u32::from_le_bytes([
        dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F],
    ]));
    let coff_end = lfanew
        .checked_add(24)
        .ok_or_else(|| CliError::new("PE header offset overflow"))?;
    if coff_end > file_len {
        return Err(CliError::new("PE COFF header extends past EOF"));
    }
    reader
        .seek(SeekFrom::Start(lfanew))
        .map_err(|e| error_fmt(format_args!("seeking PE header: {e}")))?;
    let mut pe_coff = [0u8; 24];
    reader
        .read_exact(&mut pe_coff)
        .map_err(|e| error_fmt(format_args!("reading PE/COFF header: {e}")))?;
    if &pe_coff[0..4] != b"PE\0\0" {
        return Err(CliError::new("missing PE signature"));
    }
    let num_sections = u64::from(u16::from_le_bytes([pe_coff[6], pe_coff[7]]));
    let opt_size = u64::from(u16::from_le_bytes([pe_coff[20], pe_coff[21]]));
    if opt_size < 96 {
        return Err(error_fmt(format_args!(
            "PE optional header too small ({opt_size} bytes)"
        )));
    }
    let opt_start = coff_end;
    let opt_end = opt_start
        .checked_add(opt_size)
        .ok_or_else(|| CliError::new("PE optional header size overflow"))?;
    if opt_end > file_len {
        return Err(CliError::new("PE optional header extends past EOF"));
    }
    let section_table_bytes = num_sections
        .checked_mul(IMAGE_SIZEOF_SECTION_HEADER)
        .ok_or_else(|| CliError::new("PE section table size overflow"))?;
    let headers_end = opt_end
        .checked_add(section_table_bytes)
        .ok_or_else(|| CliError::new("PE section table offset overflow"))?;
    if headers_end > file_len {
        return Err(CliError::new("PE section table extends past EOF"));
    }
    let read_len = usize::try_from(opt_size.min(4096)).unwrap_or(4096);
    let mut opt = vec![0u8; read_len];
    reader
        .read_exact(&mut opt)
        .map_err(|e| error_fmt(format_args!("reading PE optional header: {e}")))?;
    let magic = u16::from_le_bytes([opt[0], opt[1]]);
    let (is_pe32_plus, num_rva_rel, data_dir_rel) = match magic {
        PE32_MAGIC => (false, 92usize, 96usize),
        PE32_PLUS_MAGIC => (true, 108usize, 112usize),
        other => {
            return Err(error_fmt(format_args!(
                "unsupported PE optional header magic {other:#06x}"
            )));
        }
    };
    if opt.len() < num_rva_rel + 4 {
        return Err(CliError::new("truncated PE optional header"));
    }
    let num_rva = u32::from_le_bytes([
        opt[num_rva_rel],
        opt[num_rva_rel + 1],
        opt[num_rva_rel + 2],
        opt[num_rva_rel + 3],
    ]) as usize;
    let sec_rel = data_dir_rel + IMAGE_DIRECTORY_ENTRY_SECURITY * 8;
    let (security_dir_offset, cert_offset, cert_size) =
        if num_rva > IMAGE_DIRECTORY_ENTRY_SECURITY && opt.len() >= sec_rel + 8 {
            let off = u64::from(u32::from_le_bytes([
                opt[sec_rel],
                opt[sec_rel + 1],
                opt[sec_rel + 2],
                opt[sec_rel + 3],
            ]));
            let sz = u64::from(u32::from_le_bytes([
                opt[sec_rel + 4],
                opt[sec_rel + 5],
                opt[sec_rel + 6],
                opt[sec_rel + 7],
            ]));
            (Some(opt_start + sec_rel as u64), off, sz)
        } else {
            (None, 0, 0)
        };
    Ok((
        PeLayout {
            is_pe32_plus,
            headers_end,
            checksum_offset: opt_start + 64,
            security_dir_offset,
            cert_offset,
            cert_size,
        },
        file_len,
    ))
}

/// Strips any trailing Authenticode `WIN_CERTIFICATE` table from `pe_bytes` and zeroes both
/// `DataDirectory[IMAGE_DIRECTORY_ENTRY_SECURITY]` and the PE optional-header `CheckSum`.
///
/// Returns `Ok(true)` if a certificate table was stripped, or `Ok(false)` if already unsigned.
pub fn strip_pe_cert_table(pe_bytes: &mut Vec<u8>) -> Result<bool, CliError> {
    let mut cursor = io::Cursor::new(pe_bytes.as_slice());
    let (layout, file_len) = parse_pe_layout_reader(&mut cursor)?;
    layout.overlay_end(file_len)?;
    if layout.cert_offset == 0 && layout.cert_size == 0 {
        return Ok(false);
    }
    let cert_end = layout
        .cert_offset
        .checked_add(layout.cert_size)
        .ok_or_else(|| CliError::new("PE certificate table overflow"))?;
    let tail = &pe_bytes[cert_end as usize..];
    if !tail.iter().all(|&b| b == 0) {
        return Err(CliError::new(
            "non-zero trailing data exists after PE certificate table",
        ));
    }
    pe_bytes.truncate(layout.cert_offset as usize);
    if let Some(sec_off) = layout.security_dir_offset {
        let s = sec_off as usize;
        if s + 8 <= pe_bytes.len() {
            pe_bytes[s..s + 8].fill(0);
        }
    }
    let cs = layout.checksum_offset as usize;
    if cs + 4 <= pe_bytes.len() {
        pe_bytes[cs..cs + 4].fill(0);
    }
    Ok(true)
}

fn pad_to_8(buf: &mut Vec<u8>) {
    let rem = buf.len() % 8;
    if rem != 0 {
        buf.resize(buf.len() + (8 - rem), 0);
    }
}

/// Serializes `SetupMeta` JSON matching `crates/rune-update/src/win_install/overlay.rs`.
pub fn build_setup_meta_json(cfg: &ResolvedBundleConfig) -> Value {
    let exe = windows_exe_name(&cfg.bin);
    let publisher = publisher_display_name(&cfg.publisher);
    let scheme = cfg.schemes.first().cloned().unwrap_or_default();
    let extra_schemes: Vec<String> = cfg.schemes.iter().skip(1).cloned().collect();
    let file_types: Vec<Value> = cfg
        .file_types
        .iter()
        .map(|ft| {
            let prog_id = ft
                .uti
                .clone()
                .unwrap_or_else(|| format!("{}.{}", cfg.app_id, ft.ext));
            let description = format!("{} {} File", cfg.name, ft.ext.to_ascii_uppercase());
            json!({
                "ext": ft.ext,
                "mime": ft.mime,
                "prog_id": prog_id,
                "description": description,
                "role": ft.role,
            })
        })
        .collect();

    let mut obj = vec![
        ("name".to_string(), json!(cfg.name)),
        ("app_id".to_string(), json!(cfg.app_id)),
        ("scheme".to_string(), json!(scheme)),
        ("extra_schemes".to_string(), json!(extra_schemes)),
        ("file_types".to_string(), Value::Array(file_types)),
        ("version".to_string(), json!(cfg.version)),
        ("exe".to_string(), json!(exe)),
        ("publisher".to_string(), json!(publisher)),
        ("payload_format".to_string(), json!("zip")),
    ];
    if let Some(basename) = &cfg.shortcut_basename {
        obj.push(("shortcut_basename".to_string(), json!(basename)));
    }
    sorted_object(obj)
}

/// Strips any pre-existing `WIN_CERTIFICATE` table from `pe_bytes` and appends an 8-byte aligned
/// `[payload][meta_json][80-byte RNWINSETUP_V1 footer]`.
pub fn append_setup_overlay(
    pe_bytes: &mut Vec<u8>,
    payload: &[u8],
    meta_json: &[u8],
) -> Result<OverlayFooter, CliError> {
    validate_overlay_payload_len(payload.len() as u64)?;
    if meta_json.is_empty() || meta_json.len() as u64 > MAX_SETUP_META_BYTES {
        return Err(error_fmt(format_args!(
            "SetupMeta JSON length {} out of bounds (1..={MAX_SETUP_META_BYTES})",
            meta_json.len()
        )));
    }
    strip_pe_cert_table(pe_bytes)?;

    pad_to_8(pe_bytes);
    let payload_offset = pe_bytes.len() as u64;
    let payload_len = payload.len() as u64;
    let payload_sha256 = sha256(payload);
    pe_bytes.extend_from_slice(payload);

    pad_to_8(pe_bytes);
    let meta_offset = pe_bytes.len() as u64;
    let meta_len = meta_json.len() as u64;
    pe_bytes.extend_from_slice(meta_json);

    pad_to_8(pe_bytes);
    let footer = OverlayFooter {
        payload_offset,
        payload_len,
        meta_offset,
        meta_len,
        payload_sha256,
    };
    pe_bytes.extend_from_slice(&footer.to_bytes());
    Ok(footer)
}

/// Parses and SHA-256-verifies an `RNWINSETUP_V1` overlay from an unsigned or Authenticode-signed
/// PE binary buffer.
pub fn read_setup_overlay(bytes: &[u8]) -> Result<Option<ParsedSetupOverlay>, CliError> {
    let mut cursor = io::Cursor::new(bytes);
    let (layout, file_len) = parse_pe_layout_reader(&mut cursor)?;
    let overlay_end = layout.overlay_end(file_len)?;
    if overlay_end < OVERLAY_FOOTER_SIZE as u64 {
        return Ok(None);
    }

    let max_probe = overlay_end.min((OVERLAY_FOOTER_SIZE + 7) as u64) as usize;
    let probe_start = (overlay_end - max_probe as u64) as usize;
    let tail = &bytes[probe_start..overlay_end as usize];

    let mut found: Option<(OverlayFooter, u64)> = None;
    let max_pad = max_probe - OVERLAY_FOOTER_SIZE;
    for pad in 0..=max_pad {
        if pad > 0 && tail[tail.len() - pad] != 0 {
            break;
        }
        let end = tail.len() - pad;
        let start = end - OVERLAY_FOOTER_SIZE;
        let mut raw = [0u8; OVERLAY_FOOTER_SIZE];
        raw.copy_from_slice(&tail[start..end]);
        if let Some(footer) = OverlayFooter::from_bytes(&raw) {
            found = Some((footer, probe_start as u64 + start as u64));
            break;
        }
    }
    let Some((footer, footer_start)) = found else {
        return Ok(None);
    };

    validate_overlay_bounds(&layout, &footer, footer_start)?;
    let meta_start = footer.meta_offset as usize;
    let meta_end = (footer.meta_offset + footer.meta_len) as usize;
    let meta = parse_slice(&bytes[meta_start..meta_end])
        .map_err(|e| error_fmt(format_args!("invalid SetupMeta JSON: {e}")))?;

    let payload_start = footer.payload_offset as usize;
    let payload_end = (footer.payload_offset + footer.payload_len) as usize;
    if sha256(&bytes[payload_start..payload_end]) != footer.payload_sha256 {
        return Err(CliError::new("setup overlay payload SHA-256 mismatch"));
    }

    Ok(Some(ParsedSetupOverlay {
        overlay_end,
        footer,
        meta,
    }))
}

fn validate_overlay_bounds(
    layout: &PeLayout,
    footer: &OverlayFooter,
    footer_start: u64,
) -> Result<(), CliError> {
    if footer.payload_len == 0 {
        return Err(CliError::new("setup overlay payload length is zero"));
    }
    if footer.meta_len == 0 || footer.meta_len > MAX_SETUP_META_BYTES {
        return Err(error_fmt(format_args!(
            "setup overlay metadata length {} out of bounds",
            footer.meta_len
        )));
    }
    if footer.payload_offset < layout.headers_end || footer.meta_offset < layout.headers_end {
        return Err(CliError::new("setup overlay offsets overlap PE headers"));
    }
    let payload_end = footer
        .payload_offset
        .checked_add(footer.payload_len)
        .ok_or_else(|| CliError::new("setup overlay payload range overflow"))?;
    let meta_end = footer
        .meta_offset
        .checked_add(footer.meta_len)
        .ok_or_else(|| CliError::new("setup overlay metadata range overflow"))?;
    if payload_end > footer_start || meta_end > footer_start {
        return Err(CliError::new("setup overlay range extends into footer"));
    }
    if footer.payload_offset < meta_end && footer.meta_offset < payload_end {
        return Err(CliError::new(
            "setup overlay payload and metadata ranges overlap",
        ));
    }
    Ok(())
}

/// Validates entry count, per-entry and total uncompressed sizes, Windows-safe relative path
/// segments, and Windows 1-to-1 uppercase case-folded path/prefix collisions against
/// `rune-update`'s `win_install` overlay extractor limits (`<= 32,768` entries, `<= 1 GiB` per
/// entry, `<= 2 GiB` total).
pub fn validate_setup_archive_limits<'a, I>(entries: I) -> Result<(), CliError>
where
    I: IntoIterator<Item = (&'a str, u64)>,
{
    let mut count: usize = 0;
    let mut total_bytes: u64 = 0;
    let mut seen_files = HashSet::new();
    let mut seen_dirs = HashSet::new();
    for (path, size) in entries {
        count += 1;
        if count > MAX_SETUP_ZIP_ENTRIES {
            return Err(error_fmt(format_args!(
                "win-setup payload exceeds maximum {MAX_SETUP_ZIP_ENTRIES} ZIP entries supported by the Windows overlay installer"
            )));
        }
        validate_setup_entry_path(path, &mut seen_files, &mut seen_dirs)?;
        if size > MAX_SETUP_ZIP_ENTRY_BYTES {
            return Err(error_fmt(format_args!(
                "win-setup entry `{path}` ({size} bytes) exceeds maximum single-entry size ({MAX_SETUP_ZIP_ENTRY_BYTES} bytes) supported by the Windows overlay installer"
            )));
        }
        total_bytes = total_bytes
            .checked_add(size)
            .filter(|&total| total <= MAX_SETUP_ZIP_TOTAL_BYTES)
            .ok_or_else(|| {
                error_fmt(format_args!(
                    "win-setup payload exceeds maximum total uncompressed size ({MAX_SETUP_ZIP_TOTAL_BYTES} bytes) supported by the Windows overlay installer"
                ))
            })?;
    }
    Ok(())
}

fn validate_setup_entry_path(
    path: &str,
    seen_files: &mut HashSet<String>,
    seen_dirs: &mut HashSet<String>,
) -> Result<(), CliError> {
    let mut folded = String::with_capacity(path.len());
    for (idx, seg) in path.split('/').enumerate() {
        validate_setup_path_segment(path, seg)?;
        if idx > 0 {
            if seen_files.contains(folded.as_str()) {
                return Err(error_fmt(format_args!(
                    "win-setup entry `{path}` collides with a file at directory prefix `{folded}`"
                )));
            }
            if !seen_dirs.contains(folded.as_str()) {
                seen_dirs.insert(folded.clone());
            }
            folded.push('/');
        }
        if seg.is_ascii() {
            for b in seg.bytes() {
                folded.push(b.to_ascii_uppercase() as char);
            }
        } else {
            for ch in seg.chars() {
                folded.push(fold_windows_char(ch));
            }
        }
    }
    if seen_dirs.contains(folded.as_str()) {
        return Err(error_fmt(format_args!(
            "win-setup entry `{path}` collides with a directory of the same path"
        )));
    }
    if !seen_files.insert(folded) {
        return Err(error_fmt(format_args!(
            "win-setup entry `{path}` collides with another entry on case-insensitive filesystems"
        )));
    }
    Ok(())
}

/// Applies 1-to-1 Unicode simple uppercase matching Windows ordinal (`$UpCase`) folding, leaving
/// multi-char mappings intact so `İ` (`U+0130`) stays distinct from `i\u{0307}` and `ß` from `ss`.
fn fold_windows_char(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

fn validate_setup_path_segment(path: &str, seg: &str) -> Result<(), CliError> {
    if seg.is_empty()
        || seg == "."
        || seg == ".."
        || seg.ends_with(['.', ' '])
        || seg.chars().any(char::is_control)
        || seg.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
        || is_reserved_windows_device_name(seg)
    {
        return Err(error_fmt(format_args!(
            "win-setup entry `{path}` contains invalid Windows path segment {seg:?}"
        )));
    }
    Ok(())
}

fn is_reserved_windows_device_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).trim_end_matches(' ');
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return true;
    }
    let Some(prefix) = stem.get(..3) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case("COM") && !prefix.eq_ignore_ascii_case("LPT") {
        return false;
    }
    let suffix = &stem[3..];
    matches!(suffix.as_bytes(), [b'0'..=b'9'])
        || matches!(suffix, "\u{00b9}" | "\u{00b2}" | "\u{00b3}")
}

fn validate_win_dir_limits(root: &Path) -> Result<(), CliError> {
    let mut sizes = Vec::new();
    collect_file_sizes_recursive(root, root, &mut sizes)?;
    validate_setup_archive_limits(sizes.iter().map(|(rel, sz)| (rel.as_str(), *sz)))
}

fn collect_file_sizes_recursive(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, u64)>,
) -> Result<(), CliError> {
    let mut children = Vec::new();
    for entry in fs::read_dir(dir).map_err(|err| {
        error_fmt(format_args!(
            "failed to read directory {}: {err}",
            dir.display()
        ))
    })? {
        let entry = entry.map_err(|err| {
            error_fmt(format_args!(
                "failed to enumerate {}: {err}",
                dir.display()
            ))
        })?;
        children.push(entry.path());
    }
    rune_core::sort::small_sort_unstable_by(&mut children, |a, b| a < b);
    for path in children {
        let meta = non_symlink_metadata(&path)?;
        if meta.is_dir() {
            collect_file_sizes_recursive(root, &path, out)?;
        } else {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, meta.len()));
        }
    }
    Ok(())
}

/// Validates that a serialized overlay payload archive stays within `rune-update`'s
/// [`MAX_OVERLAY_PAYLOAD_BYTES`] (2 GiB) ceiling.
pub fn validate_overlay_payload_len(len: u64) -> Result<(), CliError> {
    if len == 0 {
        return Err(CliError::new("setup overlay payload must not be empty"));
    }
    if len > MAX_OVERLAY_PAYLOAD_BYTES {
        return Err(error_fmt(format_args!(
            "serialized win-setup payload ({len} bytes) exceeds maximum overlay archive size ({MAX_OVERLAY_PAYLOAD_BYTES} bytes) supported by the Windows overlay installer"
        )));
    }
    Ok(())
}

/// Packs `win_dir` into deterministic flat-root ZIP bytes for an `RNWINSETUP_V1` overlay,
/// enforcing `rune-update`'s extractor entry, uncompressed, and serialized byte caps.
pub fn build_win_setup_archive(
    cfg: &ResolvedBundleConfig,
    win_dir: &Path,
) -> Result<Vec<u8>, CliError> {
    validate_win_dir_limits(win_dir)?;
    let mut exec_paths = BTreeSet::new();
    exec_paths.insert(windows_exe_name(&cfg.bin));
    let entries = collect_dir_entries(win_dir, "", &exec_paths)?;
    validate_setup_archive_limits(entries.iter().map(|e| (e.path.as_str(), e.data.len() as u64)))?;
    let zip_bytes = write_bundle_zip(&entries)?;
    validate_overlay_payload_len(zip_bytes.len() as u64)?;
    Ok(zip_bytes)
}

/// Builds `<out_dir>/<stem>-windows-<arch>-setup.exe` by packing `win_dir` into a deterministic
/// ZIP, stripping any pre-existing `WIN_CERTIFICATE` table from a fresh copy of `launcher_binary`,
/// and appending the 8-byte aligned `RNWINSETUP_V1` payload + `SetupMeta` JSON + 80-byte footer.
pub fn build_win_setup(
    cfg: &ResolvedBundleConfig,
    win_dir: &Path,
    launcher_binary: &Path,
) -> Result<PathBuf, CliError> {
    let setup_path = planned_output_path(cfg, BundleFormat::WinSetup);
    let mut pe_bytes = fs::read(launcher_binary).map_err(|err| {
        error_fmt(format_args!(
            "failed to read launcher binary {}: {err}",
            launcher_binary.display()
        ))
    })?;

    if !has_win_install_marker(&pe_bytes) {
        let setup_name = setup_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("setup.exe");
        eprintln!(
            "warning: '{}' does not contain the `RNWININSTALL_V1` marker; \
             ensure the launcher binary calls `rune_update::win_install::cli::maybe_run_cli` \
             so `{setup_name}` self-extracts on Windows",
            launcher_binary.display()
        );
    }

    let payload = build_win_setup_archive(cfg, win_dir)?;
    let meta = build_setup_meta_json(cfg);
    let meta_bytes = rune_json::to_vec(&meta)
        .map_err(|err| error_fmt(format_args!("failed to serialize SetupMeta JSON: {err}")))?;

    append_setup_overlay(&mut pe_bytes, &payload, &meta_bytes)?;
    fs::write(&setup_path, &pe_bytes).map_err(|err| {
        error_fmt(format_args!(
            "failed to write setup executable {}: {err}",
            setup_path.display()
        ))
    })?;
    Ok(setup_path)
}
