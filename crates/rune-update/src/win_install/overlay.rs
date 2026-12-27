//! Authenticode-safe `RNWINSETUP_V1` PE overlay format, reader/writer, PE certificate-table
//! stripper, and strict archive extractor (`.zip` via `rune_deflate`, plus `.tar.zst` when
//! `feature = "tar-zst"` is enabled).
//!
//! Compiles cross-OS on all desktop targets so bundlers (`rune bundle --format win-setup`) and
//! CI unit tests can construct, sign-simulate, and verify Windows setup executables on Linux,
//! macOS, and Windows alike.
//!
//! ## Authenticode-Safe Binary Layout
//!
//! ```text
//! [ PE32 / PE32+ executable image (unsigned, padded to 8-byte alignment) ]
//! [ Payload archive bytes (.zip or .tar.zst), padded to 8-byte alignment ]
//! [ SetupMeta JSON bytes (UTF-8), padded to 8-byte alignment             ]
//! [ 80-byte RNWINSETUP_V1 footer (8-byte aligned)                        ]
//! [ Optional Authenticode WIN_CERTIFICATE table (DataDirectory[4])       ]
//! ```
//!
//! Because Authenticode signs the PE image plus any appended overlay and places the
//! `WIN_CERTIFICATE` attribute table at `DataDirectory[IMAGE_DIRECTORY_ENTRY_SECURITY].VirtualAddress`
//! (a raw file offset), reading `overlay_end` from `cert_offset` (when signed) or `file_len`
//! (when unsigned) locates the exact footer both before and after `signtool`.

#![forbid(unsafe_code)]

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use rune_sha::Sha256;

use super::product::{ProductSpec, WinFileAssoc};

/// 16-byte magic identifying an `RNWINSETUP_V1` self-extracting installer overlay.
pub const OVERLAY_MAGIC: [u8; 16] = *b"RNWINSETUP_V1\0\0\0";

/// Exact byte length of the 8-byte aligned `RNWINSETUP_V1` footer:
/// `16 (magic) + 8 (payload_offset) + 8 (payload_len) + 8 (meta_offset) + 8 (meta_len) + 32 (payload_sha256)`.
pub const OVERLAY_FOOTER_SIZE: usize = 80;

/// Maximum permitted `SetupMeta` JSON payload length (256 KiB).
pub const MAX_SETUP_META_BYTES: u64 = 256 * 1024;

#[cfg(any(test, feature = "test-hooks"))]
pub use super::zip::build_test_zip;
pub use super::zip::extract_zip_bytes;
use super::zip::MAX_ZIP_TOTAL_BYTES;
#[cfg(feature = "tar-zst")]
use super::zip::reject_reparse_or_symlink;

const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

const PE32_MAGIC: u16 = 0x010B;
const PE32_PLUS_MAGIC: u16 = 0x020B;
const IMAGE_DIRECTORY_ENTRY_SECURITY: usize = 4;
const IMAGE_SIZEOF_SECTION_HEADER: u64 = 40;

/// Parsed PE32/PE32+ security directory and checksum header locations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    pub fn overlay_end(&self, file_len: u64) -> Result<u64, String> {
        match (self.cert_offset, self.cert_size) {
            (0, 0) => Ok(file_len),
            (off, sz) if off > 0 && sz > 0 => {
                if off < self.headers_end {
                    return Err(format!(
                        "PE security directory offset {off} overlaps PE headers (end {})",
                        self.headers_end
                    ));
                }
                let end = off
                    .checked_add(sz)
                    .ok_or_else(|| "PE security directory offset + size overflow".to_owned())?;
                if end > file_len {
                    return Err(format!(
                        "PE security directory ({off}..{end}) extends past EOF ({file_len})"
                    ));
                }
                Ok(off)
            }
            (off, sz) => Err(format!(
                "malformed PE security directory: offset={off}, size={sz}"
            )),
        }
    }
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}
const _: Option<&dyn ReadSeek> = None;

/// Parses DOS + PE32/PE32+ headers from a seekable file to locate `IMAGE_DIRECTORY_ENTRY_SECURITY`.
pub fn parse_pe_layout_reader<R: Read + Seek>(reader: &mut R) -> Result<(PeLayout, u64), String> {
    parse_pe_layout_reader_inner(reader)
}

#[inline(never)]
fn parse_pe_layout_reader_inner(reader: &mut dyn ReadSeek) -> Result<(PeLayout, u64), String> {
    let file_len = reader
        .seek(SeekFrom::End(0))
        .map_err(|e| format!("seeking PE EOF: {e}"))?;
    if file_len < 0x40 {
        return Err("file too small to be a PE executable".to_owned());
    }
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| format!("seeking PE start: {e}"))?;
    let mut dos = [0u8; 0x40];
    reader
        .read_exact(&mut dos)
        .map_err(|e| format!("reading DOS header: {e}"))?;
    if &dos[0..2] != b"MZ" {
        return Err("missing DOS 'MZ' signature".to_owned());
    }
    let lfanew = u64::from(u32::from_le_bytes([
        dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F],
    ]));
    let coff_end = lfanew
        .checked_add(24)
        .ok_or_else(|| "PE header offset overflow".to_owned())?;
    if coff_end > file_len {
        return Err("PE COFF header extends past EOF".to_owned());
    }
    reader
        .seek(SeekFrom::Start(lfanew))
        .map_err(|e| format!("seeking PE header: {e}"))?;
    let mut pe_coff = [0u8; 24];
    reader
        .read_exact(&mut pe_coff)
        .map_err(|e| format!("reading PE/COFF header: {e}"))?;
    if &pe_coff[0..4] != b"PE\0\0" {
        return Err("missing PE signature".to_owned());
    }
    let num_sections = u64::from(u16::from_le_bytes([pe_coff[6], pe_coff[7]]));
    let opt_size = u64::from(u16::from_le_bytes([pe_coff[20], pe_coff[21]]));
    if opt_size < 96 {
        return Err(format!("PE optional header too small ({opt_size} bytes)"));
    }
    let opt_start = coff_end;
    let opt_end = opt_start
        .checked_add(opt_size)
        .ok_or_else(|| "PE optional header size overflow".to_owned())?;
    if opt_end > file_len {
        return Err("PE optional header extends past EOF".to_owned());
    }
    let section_table_bytes = num_sections
        .checked_mul(IMAGE_SIZEOF_SECTION_HEADER)
        .ok_or_else(|| "PE section table size overflow".to_owned())?;
    let headers_end = opt_end
        .checked_add(section_table_bytes)
        .ok_or_else(|| "PE section table offset overflow".to_owned())?;
    if headers_end > file_len {
        return Err("PE section table extends past EOF".to_owned());
    }
    // Cap optional header read at 4 KiB (standard PE32+ is 240 bytes).
    let read_len = usize::try_from(opt_size.min(4096)).unwrap_or(4096);
    let mut opt = vec![0u8; read_len];
    reader
        .read_exact(&mut opt)
        .map_err(|e| format!("reading PE optional header: {e}"))?;
    let magic = u16::from_le_bytes([opt[0], opt[1]]);
    let (is_pe32_plus, num_rva_rel, data_dir_rel) = match magic {
        PE32_MAGIC => (false, 92usize, 96usize),
        PE32_PLUS_MAGIC => (true, 108usize, 112usize),
        other => {
            return Err(format!("unsupported PE optional header magic {other:#06x}"));
        }
    };
    if opt.len() < num_rva_rel + 4 {
        return Err("truncated PE optional header".to_owned());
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
/// `DataDirectory[IMAGE_DIRECTORY_ENTRY_SECURITY]` and the PE optional-header `CheckSum` so the
/// image can have an overlay appended and be cleanly re-signed with `signtool`.
///
/// Returns `Ok(true)` if a certificate table was stripped, or `Ok(false)` if already unsigned.
pub fn strip_pe_cert_table(pe_bytes: &mut Vec<u8>) -> Result<bool, String> {
    let mut cursor = io::Cursor::new(pe_bytes.as_slice());
    let (layout, file_len) = parse_pe_layout_reader_inner(&mut cursor)?;
    layout.overlay_end(file_len)?;
    if layout.cert_offset == 0 && layout.cert_size == 0 {
        return Ok(false);
    }
    let cert_end = layout
        .cert_offset
        .checked_add(layout.cert_size)
        .ok_or_else(|| "PE certificate table overflow".to_owned())?;
    let tail = &pe_bytes[cert_end as usize..];
    if !tail.iter().all(|&b| b == 0) {
        return Err("non-zero trailing data exists after PE certificate table".to_owned());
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

/// Fixed 80-byte little-endian `RNWINSETUP_V1` overlay footer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayFooter {
    pub payload_offset: u64,
    pub payload_len: u64,
    pub meta_offset: u64,
    pub meta_len: u64,
    pub payload_sha256: [u8; 32],
}

impl OverlayFooter {
    /// Serializes this footer to its exact 80-byte binary representation.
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

    /// Parses an 80-byte footer if its magic matches [`OVERLAY_MAGIC`].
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

/// JSON metadata embedded inside an `RNWINSETUP_V1` PE overlay carrying product identity,
/// URL protocol schemes, and file-type associations.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetupMeta {
    pub name: String,
    pub shortcut_basename: Option<String>,
    pub folder: String,
    pub app_id: String,
    pub family_prefix: String,
    pub family_ids: Vec<String>,
    pub scheme: String,
    pub extra_schemes: Vec<String>,
    pub file_types: Vec<WinFileAssoc>,
    pub version: String,
    pub exe: String,
    pub companion_dll: Option<String>,
    pub app: String,
    pub artifact: String,
    pub feed_channel: String,
    pub build_channel: String,
    pub publisher: String,
    pub homepage: String,
    pub notification_icon: String,
    pub accepted_artifacts: Vec<String>,
    pub allowed_existing_exes: Vec<String>,
    /// Optional payload archive format hint (`"zip"` or `"tar.zst"`).
    pub payload_format: Option<String>,
}

impl SetupMeta {
    /// Serializes this metadata record to compact UTF-8 JSON.
    pub fn to_json_string(&self) -> Result<String, String> {
        crate::json::to_string(self)
    }

    /// Parses a [`SetupMeta`] record from a UTF-8 JSON string.
    pub fn from_json_str(json: &str) -> Result<Self, String> {
        crate::json::from_str(json)
    }

    /// Captures all serializable fields from a [`ProductSpec`].
    pub fn from_product(spec: &ProductSpec) -> Self {
        Self {
            name: spec.name.clone(),
            shortcut_basename: spec.shortcut_basename.clone(),
            folder: spec.folder.clone(),
            app_id: spec.app_id.clone(),
            family_prefix: spec.family_prefix.clone(),
            family_ids: spec.family_ids.clone(),
            scheme: spec.scheme.clone(),
            extra_schemes: spec.extra_schemes.clone(),
            file_types: spec.file_types.clone(),
            version: spec.version.clone(),
            exe: spec.exe.clone(),
            companion_dll: spec.companion_dll.clone(),
            app: spec.app.clone(),
            artifact: spec.artifact.clone(),
            feed_channel: spec.feed_channel.clone(),
            build_channel: spec.build_channel.clone(),
            publisher: spec.publisher.clone(),
            homepage: spec.homepage.clone(),
            notification_icon: spec.notification_icon.clone(),
            accepted_artifacts: spec.accepted_artifacts.clone(),
            allowed_existing_exes: spec.allowed_existing_exes.clone(),
            payload_format: None,
        }
    }

    /// Converts this overlay metadata into a standalone [`ProductSpec`].
    pub fn to_product(&self) -> ProductSpec {
        let mut spec = ProductSpec::new(&self.name, &self.app_id, &self.exe, &self.version);
        self.apply_overrides(&mut spec);
        spec
    }

    /// Merges non-empty overlay metadata fields onto a host-supplied [`ProductSpec`], preserving
    /// host `protected_data_dirs` and any defaults not overridden in the overlay.
    pub fn merge_onto(&self, base: &ProductSpec) -> ProductSpec {
        let mut spec = base.clone();
        if !self.name.is_empty() {
            spec.name = self.name.clone();
        }
        if !self.app_id.is_empty() {
            spec.app_id = self.app_id.clone();
        }
        if !self.exe.is_empty() {
            spec.exe = self.exe.clone();
        }
        if !self.version.is_empty() {
            spec.version = self.version.clone();
        }
        self.apply_overrides(&mut spec);
        spec
    }

    fn apply_overrides(&self, spec: &mut ProductSpec) {
        if self.shortcut_basename.is_some() {
            spec.shortcut_basename = self.shortcut_basename.clone();
        }
        if !self.folder.is_empty() {
            spec.folder = self.folder.clone();
        }
        if !self.family_prefix.is_empty() {
            spec.family_prefix = self.family_prefix.clone();
        }
        if !self.family_ids.is_empty() {
            spec.family_ids = self.family_ids.clone();
        }
        if !self.scheme.is_empty() {
            spec.scheme = self.scheme.to_ascii_lowercase();
        }
        if !self.extra_schemes.is_empty() {
            spec.extra_schemes = self
                .extra_schemes
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect();
        }
        if !self.file_types.is_empty() {
            spec.file_types = self.file_types.clone();
        }
        if self.companion_dll.is_some() {
            spec.companion_dll = self.companion_dll.clone();
        }
        if !self.app.is_empty() {
            spec.app = self.app.clone();
        }
        if !self.artifact.is_empty() {
            spec.artifact = self.artifact.clone();
        }
        if !self.feed_channel.is_empty() {
            spec.feed_channel = self.feed_channel.clone();
        }
        if !self.build_channel.is_empty() {
            spec.build_channel = self.build_channel.clone();
        }
        if !self.publisher.is_empty() {
            spec.publisher = self.publisher.clone();
        }
        if !self.homepage.is_empty() {
            spec.homepage = self.homepage.clone();
        }
        if !self.notification_icon.is_empty() {
            spec.notification_icon = self.notification_icon.clone();
        }
        if !self.accepted_artifacts.is_empty() {
            spec.accepted_artifacts = self.accepted_artifacts.clone();
        }
        if !self.allowed_existing_exes.is_empty() {
            spec.allowed_existing_exes = self.allowed_existing_exes.clone();
        }
    }
}

/// Verified `RNWINSETUP_V1` overlay discovered at the end of a PE image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayInfo {
    pub overlay_end: u64,
    pub footer: OverlayFooter,
    pub meta: SetupMeta,
}

fn pad_to_8(buf: &mut Vec<u8>) {
    let rem = buf.len() % 8;
    if rem != 0 {
        buf.resize(buf.len() + (8 - rem), 0);
    }
}

/// Strips any pre-existing Authenticode certificate table from `pe_bytes` and appends an
/// 8-byte aligned `RNWINSETUP_V1` payload, `SetupMeta` JSON, and 80-byte footer.
///
/// The resulting buffer ends on an 8-byte boundary so subsequent Authenticode signing appends
/// `WIN_CERTIFICATE` immediately after the footer with zero extra padding.
pub fn append_overlay(
    pe_bytes: &mut Vec<u8>,
    payload: &[u8],
    meta: &SetupMeta,
) -> Result<OverlayFooter, String> {
    if payload.is_empty() {
        return Err("setup overlay payload must not be empty".to_owned());
    }
    strip_pe_cert_table(pe_bytes)?;
    let meta_bytes =
        crate::json::to_vec(meta).map_err(|e| format!("serializing SetupMeta JSON: {e}"))?;
    if meta_bytes.is_empty() || meta_bytes.len() as u64 > MAX_SETUP_META_BYTES {
        return Err(format!(
            "SetupMeta JSON length {} out of bounds (1..={MAX_SETUP_META_BYTES})",
            meta_bytes.len()
        ));
    }

    pad_to_8(pe_bytes);
    let payload_offset = pe_bytes.len() as u64;
    let payload_len = payload.len() as u64;
    let mut hasher = Sha256::new();
    hasher.update(payload);
    let payload_sha256: [u8; 32] = hasher.finalize();
    pe_bytes.extend_from_slice(payload);

    pad_to_8(pe_bytes);
    let meta_offset = pe_bytes.len() as u64;
    let meta_len = meta_bytes.len() as u64;
    pe_bytes.extend_from_slice(&meta_bytes);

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

/// Reads and SHA-256-verifies an `RNWINSETUP_V1` overlay from `reader`.
///
/// Returns `Ok(None)` when `reader` is a normal PE binary without an attached overlay, and
/// `Err(_)` when an overlay footer is present but corrupted, out-of-bounds, or tampered.
pub fn read_overlay<R: Read + Seek>(reader: &mut R) -> Result<Option<OverlayInfo>, String> {
    read_overlay_inner(reader)
}

#[inline(never)]
fn read_overlay_header_inner(reader: &mut dyn ReadSeek) -> Result<Option<OverlayInfo>, String> {
    let (layout, file_len) = parse_pe_layout_reader_inner(reader)?;
    let overlay_end = layout.overlay_end(file_len)?;
    if overlay_end < OVERLAY_FOOTER_SIZE as u64 {
        return Ok(None);
    }

    // Check exact `overlay_end - 80`, plus up to 7 zero alignment pad bytes if an external
    // signer inserted 8-byte alignment padding before `WIN_CERTIFICATE`.
    let max_probe = overlay_end.min((OVERLAY_FOOTER_SIZE + 7) as u64) as usize;
    let probe_start = overlay_end - max_probe as u64;
    reader
        .seek(SeekFrom::Start(probe_start))
        .map_err(|e| format!("seeking overlay footer: {e}"))?;
    let mut tail = vec![0u8; max_probe];
    reader
        .read_exact(&mut tail)
        .map_err(|e| format!("reading overlay footer: {e}"))?;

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
            found = Some((footer, probe_start + start as u64));
            break;
        }
    }
    let Some((footer, footer_start)) = found else {
        return Ok(None);
    };

    validate_overlay_bounds(&layout, &footer, footer_start)?;

    reader
        .seek(SeekFrom::Start(footer.meta_offset))
        .map_err(|e| format!("seeking SetupMeta: {e}"))?;
    let mut meta_buf = vec![0u8; footer.meta_len as usize];
    reader
        .read_exact(&mut meta_buf)
        .map_err(|e| format!("reading SetupMeta: {e}"))?;
    let meta: SetupMeta =
        crate::json::from_slice(&meta_buf).map_err(|e| format!("invalid SetupMeta JSON: {e}"))?;

    Ok(Some(OverlayInfo { overlay_end, footer, meta }))
}

fn read_overlay_inner(reader: &mut dyn ReadSeek) -> Result<Option<OverlayInfo>, String> {
    let Some(info) = read_overlay_header_inner(reader)? else { return Ok(None); };
    verify_overlay_payload_inner(reader, &info)?;
    Ok(Some(info))
}

fn verify_overlay_payload_inner(reader: &mut dyn ReadSeek, info: &OverlayInfo) -> Result<(), String> {
    let actual_sha = hash_range(reader, info.footer.payload_offset, info.footer.payload_len)?;
    if actual_sha != info.footer.payload_sha256 {
        return Err("setup overlay payload SHA-256 mismatch".to_owned());
    }
    Ok(())
}

/// Reads and validates an overlay's footer and `SetupMeta` without hashing the payload yet, so
/// interactive installers can display a progress window before verifying large payloads.
pub fn peek_overlay_from_path(path: &Path) -> Result<Option<OverlayInfo>, String> {
    let mut file = File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    read_overlay_header_inner(&mut file)
}

/// Verifies the SHA-256 digest of a previously peeked overlay payload on disk.
pub fn verify_overlay_payload_at_path(path: &Path, info: &OverlayInfo) -> Result<(), String> {
    let mut file = File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    verify_overlay_payload_inner(&mut file, info)
}

/// Convenience wrapper reading and verifying an overlay from a file on disk.
pub fn read_overlay_from_path(path: &Path) -> Result<Option<OverlayInfo>, String> {
    let mut file = File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    read_overlay_inner(&mut file)
}

/// Convenience wrapper reading and verifying an overlay from an in-memory PE byte slice.
pub fn read_overlay_from_bytes(bytes: &[u8]) -> Result<Option<OverlayInfo>, String> {
    let mut cursor = io::Cursor::new(bytes);
    read_overlay_inner(&mut cursor)
}

fn validate_overlay_bounds(
    layout: &PeLayout,
    footer: &OverlayFooter,
    footer_start: u64,
) -> Result<(), String> {
    if footer.payload_len == 0 {
        return Err("setup overlay payload length is zero".to_owned());
    }
    if footer.meta_len == 0 || footer.meta_len > MAX_SETUP_META_BYTES {
        return Err(format!(
            "setup overlay metadata length {} out of bounds",
            footer.meta_len
        ));
    }
    if footer.payload_offset < layout.headers_end || footer.meta_offset < layout.headers_end {
        return Err("setup overlay offsets overlap PE headers".to_owned());
    }
    let payload_end = footer
        .payload_offset
        .checked_add(footer.payload_len)
        .ok_or_else(|| "setup overlay payload range overflow".to_owned())?;
    let meta_end = footer
        .meta_offset
        .checked_add(footer.meta_len)
        .ok_or_else(|| "setup overlay metadata range overflow".to_owned())?;
    if payload_end > footer_start || meta_end > footer_start {
        return Err("setup overlay range extends into footer".to_owned());
    }
    let overlaps = footer.payload_offset < meta_end && footer.meta_offset < payload_end;
    if overlaps {
        return Err("setup overlay payload and metadata ranges overlap".to_owned());
    }
    Ok(())
}

fn hash_range(reader: &mut dyn ReadSeek, offset: u64, len: u64) -> Result<[u8; 32], String> {
    reader
        .seek(SeekFrom::Start(offset))
        .map_err(|e| format!("seeking overlay payload: {e}"))?;
    let mut hasher = Sha256::new();
    let mut remaining = len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = reader
            .read(&mut buf[..want])
            .map_err(|e| format!("reading overlay payload: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF while hashing overlay payload".to_owned());
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(hasher.finalize())
}

/// Extracts the verified payload from an `RNWINSETUP_V1` overlay into `dest_dir`, refusing path
/// traversal, symlinks, and Windows reparse points.
pub fn extract_overlay_payload<R: Read + Seek>(
    reader: &mut R,
    info: &OverlayInfo,
    dest_dir: &Path,
) -> Result<(), String> {
    extract_overlay_payload_inner(reader, info, dest_dir)
}

#[inline(never)]
fn extract_overlay_payload_inner(
    reader: &mut dyn ReadSeek,
    info: &OverlayInfo,
    dest_dir: &Path,
) -> Result<(), String> {
    let payload_len = usize::try_from(info.footer.payload_len)
        .map_err(|_| "setup overlay payload exceeds addressable memory".to_owned())?;
    if info.footer.payload_len > MAX_ZIP_TOTAL_BYTES {
        return Err("setup overlay payload exceeds maximum archive size".to_owned());
    }
    reader
        .seek(SeekFrom::Start(info.footer.payload_offset))
        .map_err(|e| format!("seeking overlay payload: {e}"))?;
    let mut payload = vec![0u8; payload_len];
    reader
        .read_exact(&mut payload)
        .map_err(|e| format!("reading overlay payload: {e}"))?;
    let mut hasher = Sha256::new();
    hasher.update(&payload);
    let actual: [u8; 32] = hasher.finalize();
    if actual != info.footer.payload_sha256 {
        return Err("setup overlay payload SHA-256 mismatch during extraction".to_owned());
    }
    extract_archive_bytes(&payload, dest_dir)
}

#[cfg(test)]
fn read_bounded_archive_bytes<R: Read>(
    mut reader: R,
    known_len: Option<u64>,
    max_bytes: u64,
    archive_path: &Path,
) -> Result<Vec<u8>, String> {
    read_bounded_archive(&mut reader, known_len, max_bytes, archive_path)
}

#[inline(never)]
fn read_bounded_archive(
    reader: &mut dyn Read,
    known_len: Option<u64>,
    max_bytes: u64,
    archive_path: &Path,
) -> Result<Vec<u8>, String> {
    if let Some(len) = known_len.filter(|&len| len > max_bytes) {
        return Err(format!(
            "archive {} ({len} bytes) exceeds maximum archive size ({max_bytes} bytes)",
            archive_path.display()
        ));
    }
    let cap = usize::try_from(known_len.unwrap_or(0).min(max_bytes).min(64 * 1024))
        .unwrap_or(64 * 1024);
    let mut bytes = Vec::with_capacity(cap);
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("reading {}: {e}", archive_path.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "archive {} exceeds maximum archive size ({max_bytes} bytes)",
            archive_path.display()
        ));
    }
    Ok(bytes)
}

/// Extracts a `.zip` (or `.tar.zst` when `feature = "tar-zst"` is enabled) archive file into
/// `dest_dir`, refusing path traversal, symlinks, and Windows reparse points.
pub fn extract_archive(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let mut file =
        File::open(archive_path).map_err(|e| format!("opening {}: {e}", archive_path.display()))?;
    let known_len = file
        .metadata()
        .ok()
        .and_then(|m| m.is_file().then_some(m.len()));
    let mut magic = [0u8; 4];
    if file.read_exact(&mut magic).is_ok() && magic == ZSTD_MAGIC {
        drop(file);
        return extract_tar_zst_file(archive_path, dest_dir);
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("rewinding {}: {e}", archive_path.display()))?;
    let bytes = read_bounded_archive(&mut file, known_len, MAX_ZIP_TOTAL_BYTES, archive_path)?;
    extract_zip_bytes(&bytes, dest_dir)
}

/// Extracts an in-memory `.zip` (or `.tar.zst` when `feature = "tar-zst"` is enabled) archive
/// into `dest_dir`.
pub fn extract_archive_bytes(bytes: &[u8], dest_dir: &Path) -> Result<(), String> {
    if bytes.starts_with(&ZSTD_MAGIC) {
        return extract_tar_zst_bytes(bytes, dest_dir);
    }
    extract_zip_bytes(bytes, dest_dir)
}

#[cfg(feature = "tar-zst")]
fn overlay_tar_zst_policy() -> crate::tar_zst::Policy<'static> {
    crate::tar_zst::Policy {
        symlinks: false,
        portable_names: true,
        ..crate::tar_zst::Policy::default()
    }
}

#[cfg(feature = "tar-zst")]
fn extract_tar_zst_file(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("creating extract dir {}: {e}", dest_dir.display()))?;
    reject_reparse_or_symlink(dest_dir)?;
    crate::tar_zst::unpack_file(archive_path, dest_dir, overlay_tar_zst_policy())
        .map(|_| ())
        .map_err(|e| format!("unpacking .tar.zst archive: {e}"))
}

#[cfg(not(feature = "tar-zst"))]
fn extract_tar_zst_file(_archive_path: &Path, _dest_dir: &Path) -> Result<(), String> {
    Err(".tar.zst payload extraction requires the `tar-zst` feature".to_owned())
}

#[cfg(feature = "tar-zst")]
fn extract_tar_zst_bytes(bytes: &[u8], dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("creating extract dir {}: {e}", dest_dir.display()))?;
    reject_reparse_or_symlink(dest_dir)?;
    crate::tar_zst::unpack_slice(bytes, dest_dir, overlay_tar_zst_policy())
        .map(|_| ())
        .map_err(|e| format!("unpacking .tar.zst payload: {e}"))
}

#[cfg(not(feature = "tar-zst"))]
fn extract_tar_zst_bytes(_bytes: &[u8], _dest_dir: &Path) -> Result<(), String> {
    Err(".tar.zst payload extraction requires the `tar-zst` feature".to_owned())
}


#[cfg(test)]
#[path = "overlay_tests.rs"]
mod tests;
