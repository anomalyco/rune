//! KTX2 container sniffing, header/DFD/KVD parsing, level-selective file reads, Zstandard
//! supercompression (scheme 2), and pure-Rust ASTC LDR / BC7 software fallback decoders.

mod astc;
mod bc7;
#[cfg(all(test, feature = "png"))]
mod codec_tests;
#[cfg(all(test, feature = "png"))]
mod tests;
mod zstd;

use std::sync::Arc;

use crate::blocks::{BlockFormat, BlockMipChain, Blocks};
use crate::{ColorGamut, Decoded, ImageError, ImageLimits, MAX_ALLOC, MAX_SIDE};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::DecodeFailure;

/// 12-byte KTX2 file identifier (`«KTX 20»\r\n\x1A\n`).
pub(crate) const KTX2_IDENTIFIER: [u8; 12] = [
    0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
];

const HEADER_BYTES: usize = 80;
const LEVEL_INDEX_ENTRY_BYTES: usize = 24;
const MAX_METADATA_BYTES: usize = 1024 * 1024;

/// Whether `bytes` begins with the 12-byte KTX2 file identifier.
#[inline]
pub(crate) fn is_ktx2(bytes: &[u8]) -> bool {
    bytes.starts_with(&KTX2_IDENTIFIER)
}

/// Maps a Vulkan `VkFormat` to `(BlockFormat, default_srgb)` for supported ASTC LDR and BC7 formats.
fn vk_format_to_block(vk_format: u32) -> Option<(BlockFormat, bool)> {
    use BlockFormat::{Astc, Bc7};
    match vk_format {
        145 => Some((Bc7, false)),
        146 => Some((Bc7, true)),
        157 => Some((Astc { w: 4, h: 4 }, false)),
        158 => Some((Astc { w: 4, h: 4 }, true)),
        159 => Some((Astc { w: 5, h: 4 }, false)),
        160 => Some((Astc { w: 5, h: 4 }, true)),
        161 => Some((Astc { w: 5, h: 5 }, false)),
        162 => Some((Astc { w: 5, h: 5 }, true)),
        163 => Some((Astc { w: 6, h: 5 }, false)),
        164 => Some((Astc { w: 6, h: 5 }, true)),
        165 => Some((Astc { w: 6, h: 6 }, false)),
        166 => Some((Astc { w: 6, h: 6 }, true)),
        167 => Some((Astc { w: 8, h: 5 }, false)),
        168 => Some((Astc { w: 8, h: 5 }, true)),
        169 => Some((Astc { w: 8, h: 6 }, false)),
        170 => Some((Astc { w: 8, h: 6 }, true)),
        171 => Some((Astc { w: 8, h: 8 }, false)),
        172 => Some((Astc { w: 8, h: 8 }, true)),
        173 => Some((Astc { w: 10, h: 5 }, false)),
        174 => Some((Astc { w: 10, h: 5 }, true)),
        175 => Some((Astc { w: 10, h: 6 }, false)),
        176 => Some((Astc { w: 10, h: 6 }, true)),
        177 => Some((Astc { w: 10, h: 8 }, false)),
        178 => Some((Astc { w: 10, h: 8 }, true)),
        179 => Some((Astc { w: 10, h: 10 }, false)),
        180 => Some((Astc { w: 10, h: 10 }, true)),
        181 => Some((Astc { w: 12, h: 10 }, false)),
        182 => Some((Astc { w: 12, h: 10 }, true)),
        183 => Some((Astc { w: 12, h: 12 }, false)),
        184 => Some((Astc { w: 12, h: 12 }, true)),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Ktx2Header {
    format: BlockFormat,
    default_srgb: bool,
    width: u32,
    height: u32,
    level_count: usize,
    supercompression: u32,
    dfd_offset: u32,
    dfd_length: u32,
    kvd_offset: u32,
    kvd_length: u32,
}

#[derive(Clone, Copy)]
struct LevelEntry {
    byte_offset: u64,
    byte_length: u64,
    uncompressed_byte_length: u64,
}

#[inline]
fn le_u32(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
}

#[inline]
fn le_u64(bytes: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap())
}

fn parse_header(hdr: &[u8; HEADER_BYTES]) -> Result<Ktx2Header, ImageError> {
    if hdr[..12] != KTX2_IDENTIFIER {
        return Err(ImageError("invalid KTX2 identifier".into()));
    }
    let vk_format = le_u32(hdr, 12);
    let (format, default_srgb) = vk_format_to_block(vk_format).ok_or_else(|| {
        ImageError(format!("unsupported KTX2 vkFormat {vk_format} (expected ASTC LDR or BC7)"))
    })?;
    let type_size = le_u32(hdr, 16);
    if type_size != 1 {
        return Err(ImageError(format!("invalid KTX2 typeSize {type_size} for block format")));
    }
    let width = le_u32(hdr, 20);
    let height = le_u32(hdr, 24);
    let depth = le_u32(hdr, 28);
    let layers = le_u32(hdr, 32);
    let faces = le_u32(hdr, 36);
    let level_count_raw = le_u32(hdr, 40);
    let supercompression = le_u32(hdr, 44);
    let dfd_offset = le_u32(hdr, 48);
    let dfd_length = le_u32(hdr, 52);
    let kvd_offset = le_u32(hdr, 56);
    let kvd_length = le_u32(hdr, 60);

    if width == 0 || height == 0 {
        return Err(ImageError("KTX2 image has zero dimension".into()));
    }
    if depth != 0 || layers != 0 || faces != 1 {
        return Err(ImageError(format!(
            "unsupported KTX2 dimensionality (depth={depth}, layers={layers}, faces={faces}; 2D single-face only)"
        )));
    }
    if supercompression != 0 && supercompression != 2 {
        return Err(ImageError(format!(
            "unsupported KTX2 supercompressionScheme {supercompression} (expected 0=none or 2=zstd)"
        )));
    }
    let level_count = if level_count_raw == 0 { 1 } else { level_count_raw as usize };
    let max_mips = crate::mips::mip_count_for(width, height);
    if level_count > max_mips {
        return Err(ImageError(format!(
            "KTX2 levelCount {level_count} exceeds maximum {max_mips} for {width}x{height}"
        )));
    }
    if dfd_length as usize > MAX_METADATA_BYTES || kvd_length as usize > MAX_METADATA_BYTES {
        return Err(ImageError("KTX2 metadata section exceeds size limit".into()));
    }
    Ok(Ktx2Header {
        format,
        default_srgb,
        width,
        height,
        level_count,
        supercompression,
        dfd_offset,
        dfd_length,
        kvd_offset,
        kvd_length,
    })
}

fn parse_level_index(bytes: &[u8], level_count: usize) -> Result<Vec<LevelEntry>, ImageError> {
    let need = level_count
        .checked_mul(LEVEL_INDEX_ENTRY_BYTES)
        .ok_or_else(|| ImageError("KTX2 level index overflow".into()))?;
    if bytes.len() < need {
        return Err(ImageError("truncated KTX2 level index".into()));
    }
    let mut entries = Vec::with_capacity(level_count);
    for i in 0..level_count {
        let base = i * LEVEL_INDEX_ENTRY_BYTES;
        entries.push(LevelEntry {
            byte_offset: le_u64(bytes, base),
            byte_length: le_u64(bytes, base + 8),
            uncompressed_byte_length: le_u64(bytes, base + 16),
        });
    }
    Ok(entries)
}

#[derive(Clone, Copy)]
struct DfdInfo {
    gamut: ColorGamut,
    srgb: bool,
    premultiplied: bool,
}

/// Parses the KTX2 Data Format Descriptor (Khronos Data Format Specification 1.3),
/// requiring a valid Khronos Basic DFD block (`vendorId == 0`, `descriptorType == 0`).
fn parse_dfd(dfd: &[u8], default_srgb: bool) -> Result<DfdInfo, ImageError> {
    if dfd.len() < 28 {
        return Err(ImageError("missing or truncated KTX2 basic DFD".into()));
    }
    let total_size = le_u32(dfd, 0) as usize;
    if total_size < 28 || total_size != dfd.len() || !total_size.is_multiple_of(4) {
        return Err(ImageError("invalid KTX2 DFD totalSize".into()));
    }
    let mut pos = 4usize;
    let mut basic: Option<DfdInfo> = None;
    while pos < total_size {
        if total_size - pos < 8 {
            return Err(ImageError("truncated KTX2 DFD descriptor block".into()));
        }
        let w0 = le_u32(dfd, pos);
        let w1 = le_u32(dfd, pos + 4);
        let vendor_id = w0 & 0x1_FFFF;
        let desc_type = (w0 >> 17) & 0x7FFF;
        let block_size = ((w1 >> 16) & 0xFFFF) as usize;
        if block_size < 8 || !block_size.is_multiple_of(4) || pos + block_size > total_size {
            return Err(ImageError("invalid KTX2 DFD descriptor block size".into()));
        }
        if vendor_id == 0 && desc_type == 0 {
            if block_size < 24 || !(block_size - 24).is_multiple_of(16) {
                return Err(ImageError("invalid KTX2 basic DFD block size".into()));
            }
            if basic.is_none() {
                let w2 = le_u32(dfd, pos + 8);
                let primaries = (w2 >> 8) & 0xFF;
                let transfer = (w2 >> 16) & 0xFF;
                let flags = (w2 >> 24) & 0xFF;
                let gamut = match primaries {
                    0 | 1 => ColorGamut::Srgb,
                    4 => ColorGamut::Bt2020,
                    10 => ColorGamut::DisplayP3,
                    _ => ColorGamut::Srgb,
                };
                let srgb = match transfer {
                    0 => default_srgb,
                    1 => false,
                    2 => true,
                    other => {
                        return Err(ImageError(format!(
                            "unsupported KTX2 DFD transferFunction {other} (expected linear or sRGB)"
                        )));
                    }
                };
                let premultiplied = (flags & 1) != 0;
                basic = Some(DfdInfo { gamut, srgb, premultiplied });
            }
        }
        pos += block_size;
    }
    basic.ok_or_else(|| ImageError("missing KTX2 basic DFD block".into()))
}

/// Validates KTX2 Key/Value Data, enforcing 4-byte alignment padding rules, rejecting incomplete
/// entries or malformed trailing bytes, and rejecting non-top-left `KTXorientation` values (only
/// `"rd"` is accepted; absent defaults to `"rd"` per the KTX2 specification).
fn validate_kvd(kvd: &[u8]) -> Result<(), ImageError> {
    if !kvd.len().is_multiple_of(4) {
        return Err(ImageError("KTX2 KVD length is not 4-byte aligned".into()));
    }
    let mut pos = 0usize;
    while pos < kvd.len() {
        if kvd.len() - pos < 4 {
            return Err(ImageError("truncated KTX2 key/value header".into()));
        }
        let kv_len = le_u32(kvd, pos) as usize;
        pos += 4;
        let padded = kv_len
            .checked_add(3)
            .map(|v| v & !3)
            .ok_or_else(|| ImageError("KTX2 KVD overflow".into()))?;
        let entry_end = pos
            .checked_add(kv_len)
            .ok_or_else(|| ImageError("KTX2 KVD overflow".into()))?;
        let padded_end = pos
            .checked_add(padded)
            .ok_or_else(|| ImageError("KTX2 KVD overflow".into()))?;
        if padded_end > kvd.len() {
            return Err(ImageError("truncated KTX2 key/value entry or alignment padding".into()));
        }
        let entry = &kvd[pos..entry_end];
        if kvd[entry_end..padded_end].iter().any(|&b| b != 0) {
            return Err(ImageError("non-zero KTX2 KVD alignment padding".into()));
        }
        let Some(nul) = entry.iter().position(|&b| b == 0) else {
            return Err(ImageError("incomplete KTX2 key/value entry (missing NUL)".into()));
        };
        if nul == 0 {
            return Err(ImageError("empty KTX2 key/value key".into()));
        }
        let key = &entry[..nul];
        let val = &entry[nul + 1..];
        if key == b"KTXorientation" {
            let mut trimmed = val;
            while let Some(rest) = trimmed.strip_suffix(&[0]) {
                trimmed = rest;
            }
            if trimmed != b"rd" {
                let orient = String::from_utf8_lossy(trimmed);
                return Err(ImageError(format!(
                    "unsupported KTX2 KTXorientation '{orient}' (expected top-left 'rd')"
                )));
            }
        }
        pos = padded_end;
    }
    Ok(())
}

/// Picks the first mip level index to load for `max_px`: all levels whose long side `<= max_px`,
/// plus the next larger level when no level's long side equals `max_px`.
pub(crate) fn pick_start_level(w: u32, h: u32, level_count: usize, max_px: u32) -> usize {
    let mut first_le = None;
    for lv in 0..level_count {
        let (mw, mh) = crate::mips::mip_dimensions(w, h, lv);
        let long = mw.max(mh);
        if long <= max_px {
            first_le = Some((lv, long));
            break;
        }
    }
    match first_le {
        None => level_count.saturating_sub(1),
        Some((0, _)) => 0,
        Some((lv, long)) if long == max_px => lv,
        Some((lv, _)) => lv - 1,
    }
}

fn validate_limits(
    hdr: &Ktx2Header,
    max_px: Option<u32>,
    limits: ImageLimits,
) -> Result<(usize, usize, [u32; 2]), ImageError> {
    let src_side = if max_px.is_some() { limits.max_source_side() } else { limits.max_side().min(MAX_SIDE) };
    let src_pixels = if max_px.is_some() { limits.max_source_pixels() } else { limits.max_pixels() };
    if hdr.width > src_side || hdr.height > src_side || u64::from(hdr.width) * u64::from(hdr.height) > src_pixels {
        return Err(ImageError("image exceeds pixel budget".into()));
    }
    let first_level = max_px.map_or(0, |m| pick_start_level(hdr.width, hdr.height, hdr.level_count, m));
    let end_level = if limits.mips() { hdr.level_count } else { (first_level + 1).min(hdr.level_count) };
    let (out_w, out_h) = crate::mips::mip_dimensions(hdr.width, hdr.height, first_level);
    let out_side = limits.max_side().min(MAX_SIDE);
    if out_w > out_side || out_h > out_side || u64::from(out_w) * u64::from(out_h) > limits.max_pixels() {
        return Err(ImageError("image exceeds pixel budget".into()));
    }
    Ok((first_level, end_level, [out_w, out_h]))
}

fn decompress_level(
    hdr: &Ktx2Header,
    entry: LevelEntry,
    raw: &[u8],
    mw: u32,
    mh: u32,
) -> Result<Arc<[u8]>, ImageError> {
    let expected = hdr
        .format
        .level_byte_len(mw, mh)
        .ok_or_else(|| ImageError("KTX2 level byte length overflow".into()))?;
    if entry.uncompressed_byte_length != expected as u64 {
        return Err(ImageError(format!(
            "KTX2 level uncompressedByteLength {} does not match expected {expected} for {mw}x{mh}",
            entry.uncompressed_byte_length
        )));
    }
    match hdr.supercompression {
        0 => {
            if raw.len() != expected {
                return Err(ImageError(format!(
                    "KTX2 level byteLength {} does not match expected {expected}",
                    raw.len()
                )));
            }
            Ok(Arc::from(raw))
        }
        2 => {
            let decompressed = zstd::decompress(raw, expected)?;
            if decompressed.len() != expected {
                return Err(ImageError(format!(
                    "KTX2 zstd level decoded {} bytes, expected {expected}",
                    decompressed.len()
                )));
            }
            Ok(Arc::from(decompressed))
        }
        _ => Err(ImageError("unsupported KTX2 supercompression scheme".into())),
    }
}

/// Validates a KTX2 header from `bytes` under `limits` and returns its declared `(width, height)`.
pub(crate) fn probe_dimensions_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    let hdr_bytes: &[u8; HEADER_BYTES] = bytes
        .get(..HEADER_BYTES)
        .ok_or_else(|| ImageError("truncated KTX2 header".into()))?
        .try_into()
        .unwrap();
    let hdr = parse_header(hdr_bytes)?;
    validate_limits(&hdr, None, limits)?;
    Ok((hdr.width, hdr.height))
}

/// Decodes a KTX2 image from an in-memory byte slice, loading all levels (`max_px == None`) or
/// only the levels required for `max_px` (`Some(max_px)`), without reading past the required
/// levels' byte ranges.
pub(crate) fn decode_bytes_with_limits(
    bytes: &[u8],
    max_px: Option<u32>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() {
        return None;
    }
    let hdr_slice = match bytes.get(..HEADER_BYTES) {
        Some(s) => s,
        None => return Some(Err(ImageError("truncated KTX2 header".into()))),
    };
    let hdr_arr: &[u8; HEADER_BYTES] = hdr_slice.try_into().unwrap();
    let hdr = match parse_header(hdr_arr) {
        Ok(h) => h,
        Err(e) => return Some(Err(e)),
    };
    let (first_level, end_level, out_size) = match validate_limits(&hdr, max_px, limits) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let entries = match parse_level_index(&bytes[HEADER_BYTES..], hdr.level_count) {
        Ok(e) => e,
        Err(e) => return Some(Err(e)),
    };
    let dfd_slice = if hdr.dfd_length > 0 {
        let start = hdr.dfd_offset as usize;
        let Some(end) = start.checked_add(hdr.dfd_length as usize) else {
            return Some(Err(ImageError("KTX2 DFD offset overflow".into())));
        };
        match bytes.get(start..end) {
            Some(s) => s,
            None => return Some(Err(ImageError("truncated KTX2 DFD".into()))),
        }
    } else {
        &[]
    };
    let dfd = match parse_dfd(dfd_slice, hdr.default_srgb) {
        Ok(d) => d,
        Err(e) => return Some(Err(e)),
    };
    if hdr.kvd_length > 0 {
        let start = hdr.kvd_offset as usize;
        let Some(end) = start.checked_add(hdr.kvd_length as usize) else {
            return Some(Err(ImageError("KTX2 KVD offset overflow".into())));
        };
        let Some(kvd_slice) = bytes.get(start..end) else {
            return Some(Err(ImageError("truncated KTX2 KVD".into())));
        };
        if let Err(e) = validate_kvd(kvd_slice) {
            return Some(Err(e));
        }
    }

    let max_alloc = limits.max_alloc().min(MAX_ALLOC);
    let mut total_bytes = 0u64;
    let mut levels = Vec::with_capacity(end_level - first_level);
    for (lv, &entry) in entries.iter().enumerate().take(end_level).skip(first_level) {
        if !alive() {
            return None;
        }
        let (mw, mh) = crate::mips::mip_dimensions(hdr.width, hdr.height, lv);
        let Some(expected) = hdr.format.level_byte_len(mw, mh) else {
            return Some(Err(ImageError("KTX2 level byte length overflow".into())));
        };
        total_bytes = total_bytes.saturating_add(expected as u64);
        if total_bytes > max_alloc {
            return Some(Err(ImageError("image exceeds pixel budget".into())));
        }
        let Ok(start) = usize::try_from(entry.byte_offset) else {
            return Some(Err(ImageError("KTX2 level offset overflow".into())));
        };
        let Ok(len) = usize::try_from(entry.byte_length) else {
            return Some(Err(ImageError("KTX2 level length overflow".into())));
        };
        let Some(end) = start.checked_add(len) else {
            return Some(Err(ImageError("KTX2 level range overflow".into())));
        };
        let Some(raw) = bytes.get(start..end) else {
            return Some(Err(ImageError(format!("truncated KTX2 level {lv} data"))));
        };
        match decompress_level(&hdr, entry, raw, mw, mh) {
            Ok(arc) => levels.push(arc),
            Err(e) => return Some(Err(e)),
        }
    }
    let blocks = Blocks {
        format: hdr.format,
        size: out_size,
        levels,
        gamut: dfd.gamut,
        srgb: dfd.srgb,
        premultiplied: dfd.premultiplied,
    };
    Some(BlockMipChain::from_blocks(blocks, limits))
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static FS_OPS_ON_THREAD: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-hooks"))]
static KTX2_BODY_DECODES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Returns and resets the count of image filesystem operations executed on the calling thread.
#[cfg(any(test, feature = "test-hooks"))]
pub fn take_fs_ops_on_current_thread() -> u64 {
    FS_OPS_ON_THREAD.with(|c| c.replace(0))
}

#[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[inline]
pub(crate) fn note_fs_op_on_current_thread() {
    FS_OPS_ON_THREAD.with(|c| c.set(c.get().saturating_add(1)));
}

/// Process-wide count of KTX2 file body reads/decompressions started after header validation.
#[cfg(any(test, feature = "test-hooks"))]
pub fn ktx2_body_decodes() -> u64 {
    KTX2_BODY_DECODES.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
static KTX2_BODY_DECODES_BY_PATH: std::sync::Mutex<Option<std::collections::HashMap<std::path::PathBuf, u64>>> =
    std::sync::Mutex::new(None);

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(crate) fn ktx2_body_decodes_for_path(path: &std::path::Path) -> u64 {
    let map = KTX2_BODY_DECODES_BY_PATH.lock().unwrap_or_else(|e| e.into_inner());
    map.as_ref().and_then(|m| m.get(path)).copied().unwrap_or(0)
}

/// Minimal KTX2 mip-chain dimensions cached by [`crate::ImageCache`] after reading the 80-byte
/// header so subsequent `file_scaled*` widths picking the same start level share one `Image` (#6505).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Ktx2FileHeader {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) level_count: usize,
}

/// Pre-body deduplication decision returned by the cache callback right after parsing the 80-byte
/// KTX2 header and selecting `start_level`, before any level-index/DFD/body I/O or decompression.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) enum Ktx2PreBodyDecision {
    DecodeBody,
    Follow(Arc<crate::State>),
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) enum FileOrKtx2 {
    Ktx2 { decoded: Decoded },
    Followed(Arc<crate::State>),
    Bytes(Vec<u8>),
}

/// Opens a regular file, sniffs its first 12 bytes for KTX2, and either reads ONLY the header,
/// metadata, and needed mip levels (supporting prefix-truncated KTX2 files on `file_scaled*`) or
/// reads the full file bytes for all other formats (so a PNG named `.ktx2` loads as a PNG).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn read_file_or_ktx2(
    path: &std::path::Path,
    max_file_bytes: u64,
    max_px: Option<u32>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<FileOrKtx2, DecodeFailure>> {
    read_file_or_ktx2_with_hook(
        path,
        max_file_bytes,
        max_px,
        limits,
        alive,
        &|_, _| Ktx2PreBodyDecision::DecodeBody,
    )
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn read_file_or_ktx2_with_hook(
    path: &std::path::Path,
    max_file_bytes: u64,
    max_px: Option<u32>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
    on_header: &dyn Fn(Ktx2FileHeader, usize) -> Ktx2PreBodyDecision,
) -> Option<Result<FileOrKtx2, DecodeFailure>> {
    use std::io::{Read, Seek, SeekFrom};
    if !alive() {
        return None;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    note_fs_op_on_current_thread();
    let io_err = |e: std::io::Error| {
        let msg = format!("{}: {e}", path.display());
        if e.kind() == std::io::ErrorKind::NotFound {
            DecodeFailure::not_found(msg)
        } else {
            DecodeFailure::from(ImageError(msg))
        }
    };
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return Some(Err(io_err(e))),
    };
    if !meta.is_file() {
        return Some(Err(DecodeFailure::from(ImageError(format!(
            "{}: not a regular file",
            path.display()
        )))));
    }
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return Some(Err(io_err(e))),
    };
    let handle_meta = match file.metadata() {
        Ok(m) => m,
        Err(e) => return Some(Err(io_err(e))),
    };
    if !handle_meta.is_file() {
        return Some(Err(DecodeFailure::from(ImageError(format!(
            "{}: not a regular file",
            path.display()
        )))));
    }

    let mut prefix = [0u8; 12];
    let mut prefix_len = 0usize;
    while prefix_len < 12 {
        match file.read(&mut prefix[prefix_len..]) {
            Ok(0) => break,
            Ok(n) => prefix_len += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Some(Err(io_err(e))),
        }
    }
    if prefix_len < 12 || prefix != KTX2_IDENTIFIER {
        if handle_meta.len() > max_file_bytes {
            return Some(Err(DecodeFailure::from(ImageError(format!(
                "{}: file is too large",
                path.display()
            )))));
        }
        let cap = handle_meta.len().min(max_file_bytes) as usize;
        let mut out = Vec::with_capacity(cap.min(64 * 1024).max(prefix_len));
        out.extend_from_slice(&prefix[..prefix_len]);
        let rem_limit = max_file_bytes.saturating_sub(prefix_len as u64).saturating_add(1);
        if let Err(e) = file.take(rem_limit).read_to_end(&mut out) {
            return Some(Err(io_err(e)));
        }
        if out.len() as u64 > max_file_bytes {
            return Some(Err(DecodeFailure::from(ImageError(format!(
                "{}: file is too large",
                path.display()
            )))));
        }
        return Some(Ok(FileOrKtx2::Bytes(out)));
    }

    // KTX2 path: read only the header, level index, DFD/KVD, and the required levels.
    let mut hdr_arr = [0u8; HEADER_BYTES];
    hdr_arr[..12].copy_from_slice(&prefix);
    if let Err(e) = file.read_exact(&mut hdr_arr[12..]) {
        return Some(Err(io_err(e)));
    }
    let hdr = match parse_header(&hdr_arr) {
        Ok(h) => h,
        Err(e) => return Some(Err(DecodeFailure::from(e))),
    };
    let (first_level, end_level, out_size) = match validate_limits(&hdr, max_px, limits) {
        Ok(v) => v,
        Err(e) => return Some(Err(DecodeFailure::from(e))),
    };
    let header = Ktx2FileHeader {
        width: hdr.width,
        height: hdr.height,
        level_count: hdr.level_count,
    };
    if let Ktx2PreBodyDecision::Follow(canonical) = on_header(header, first_level) {
        drop(file);
        return Some(Ok(FileOrKtx2::Followed(canonical)));
    }
    #[cfg(any(test, feature = "test-hooks"))]
    KTX2_BODY_DECODES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(test)]
    {
        let mut map = KTX2_BODY_DECODES_BY_PATH.lock().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(std::collections::HashMap::new).entry(path.to_path_buf()).or_insert(0) += 1;
    }
    let mut idx_buf = vec![0u8; hdr.level_count * LEVEL_INDEX_ENTRY_BYTES];
    if let Err(e) = file.read_exact(&mut idx_buf) {
        return Some(Err(io_err(e)));
    }
    let entries = match parse_level_index(&idx_buf, hdr.level_count) {
        Ok(e) => e,
        Err(e) => return Some(Err(DecodeFailure::from(e))),
    };
    let file_len = handle_meta.len();
    let mut read_range = |offset: u64, len: usize| -> Result<Vec<u8>, DecodeFailure> {
        let Some(end) = offset.checked_add(len as u64) else {
            return Err(DecodeFailure::from(ImageError("KTX2 range offset overflow".into())));
        };
        if end > file_len {
            return Err(DecodeFailure::from(ImageError("truncated KTX2 file".into())));
        }
        file.seek(SeekFrom::Start(offset)).map_err(io_err)?;
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf).map_err(io_err)?;
        Ok(buf)
    };
    let dfd_buf = if hdr.dfd_length > 0 {
        match read_range(u64::from(hdr.dfd_offset), hdr.dfd_length as usize) {
            Ok(b) => b,
            Err(e) => return Some(Err(e)),
        }
    } else {
        Vec::new()
    };
    let dfd = match parse_dfd(&dfd_buf, hdr.default_srgb) {
        Ok(d) => d,
        Err(e) => return Some(Err(DecodeFailure::from(e))),
    };
    if hdr.kvd_length > 0 {
        let kvd_buf = match read_range(u64::from(hdr.kvd_offset), hdr.kvd_length as usize) {
            Ok(b) => b,
            Err(e) => return Some(Err(e)),
        };
        if let Err(e) = validate_kvd(&kvd_buf) {
            return Some(Err(DecodeFailure::from(e)));
        }
    }

    let max_alloc = limits.max_alloc().min(MAX_ALLOC);
    let mut total_bytes = 0u64;
    let mut levels = Vec::with_capacity(end_level - first_level);
    for (lv, &entry) in entries.iter().enumerate().take(end_level).skip(first_level) {
        if !alive() {
            return None;
        }
        let (mw, mh) = crate::mips::mip_dimensions(hdr.width, hdr.height, lv);
        let Some(expected) = hdr.format.level_byte_len(mw, mh) else {
            return Some(Err(DecodeFailure::from(ImageError("KTX2 level byte length overflow".into()))));
        };
        total_bytes = total_bytes.saturating_add(expected as u64);
        if total_bytes > max_alloc || entry.byte_length > max_file_bytes {
            return Some(Err(DecodeFailure::from(ImageError("image exceeds pixel budget".into()))));
        }
        let Ok(len) = usize::try_from(entry.byte_length) else {
            return Some(Err(DecodeFailure::from(ImageError("KTX2 level length overflow".into()))));
        };
        let raw = match read_range(entry.byte_offset, len) {
            Ok(b) => b,
            Err(e) => return Some(Err(e)),
        };
        match decompress_level(&hdr, entry, &raw, mw, mh) {
            Ok(arc) => levels.push(arc),
            Err(e) => return Some(Err(DecodeFailure::from(e))),
        }
    }
    let blocks = Blocks {
        format: hdr.format,
        size: out_size,
        levels,
        gamut: dfd.gamut,
        srgb: dfd.srgb,
        premultiplied: dfd.premultiplied,
    };
    Some(
        BlockMipChain::from_blocks(blocks, limits)
            .map(|decoded| FileOrKtx2::Ktx2 { decoded })
            .map_err(DecodeFailure::from),
    )
}

/// Software-decodes a block-compressed mip level (`ASTC` LDR or `BC7`) into tightly packed
/// `width × height × 4` RGBA8 bytes (sRGB-encoded when `srgb == true`, linear UNORM otherwise),
/// enforcing `max_alloc` before allocating the output buffer.
pub(crate) fn decode_blocks_to_rgba(
    format: BlockFormat,
    width: u32,
    height: u32,
    blocks: &[u8],
    srgb: bool,
    max_alloc: u64,
) -> Result<Vec<u8>, ImageError> {
    match format {
        BlockFormat::Astc { w, h } => astc::decode_image(width, height, w, h, blocks, srgb, max_alloc),
        BlockFormat::Bc7 => bc7::decode_image(width, height, blocks, max_alloc),
    }
}