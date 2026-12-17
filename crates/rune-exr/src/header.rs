//! OpenEXR v2 header parser supporting single-part scanline/tiled and multipart flat files.

use alloc::string::String;
use alloc::vec::Vec;
use core::mem::size_of;
use core::str;

use crate::error::{ExrError, ExrLimits, oom};
use crate::tiled::{TileDesc, parse_tiledesc};
use crate::types::{Box2i, Channel, Chromaticities, Compression, ExrInfo, LineOrder, PixelType};
use crate::{EXR_MAGIC, EXR_VERSION};

/// Maximum number of attributes accepted in a single OpenEXR header.
const MAX_ATTRIBUTES: usize = 4_096;
/// Maximum number of parts accepted in a multipart OpenEXR file.
const MAX_PARTS: usize = 64;

/// Version/flags bit: single-part tiled file.
const FLAG_TILED: u32 = 0x0200;
/// Version/flags bit: attribute and channel names may be up to 255 bytes (instead of 31).
const FLAG_LONG_NAMES: u32 = 0x0400;
/// Version/flags bit: file contains deep data.
const FLAG_DEEP: u32 = 0x0800;
/// Version/flags bit: file contains multiple parts.
const FLAG_MULTIPART: u32 = 0x1000;

/// Parsed selected part header plus offset-table coordinates across all parts.
pub(crate) struct ParsedHeader {
    pub(crate) info: ExrInfo,
    pub(crate) tile: Option<TileDesc>,
    /// Zero-based part index for multipart files (matching each chunk's leading `part_number`).
    pub(crate) part_index: Option<i32>,
    /// Number of 8-byte offset-table entries belonging to parts before the selected part.
    pub(crate) chunks_before: usize,
    /// Number of 8-byte offset-table entries belonging to the selected part.
    pub(crate) chunk_count: usize,
    /// Total number of 8-byte offset-table entries across every part in the file.
    pub(crate) total_chunks: usize,
    /// Byte offset where the first part's offset table begins.
    pub(crate) tables_start: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PartType {
    Scanline,
    Tiled,
}

struct ParsedPart {
    info: ExrInfo,
    tile: Option<TileDesc>,
    chunk_count: usize,
}

#[derive(Default)]
struct HeaderAttrs {
    channels: Option<Vec<Channel>>,
    compression: Option<Compression>,
    data_window: Option<Box2i>,
    display_window: Option<Box2i>,
    line_order: Option<LineOrder>,
    pixel_aspect_ratio: Option<f32>,
    screen_window_center: Option<[f32; 2]>,
    screen_window_width: Option<f32>,
    chromaticities: Option<Chromaticities>,
    adopted_neutral: Option<[f32; 2]>,
    white_luminance: Option<f32>,
    chunk_count_attr: Option<i32>,
    part_type: Option<PartType>,
    tiles: Option<TileDesc>,
}

fn read_le_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, ExrError> {
    let end = pos.checked_add(4).ok_or(ExrError::UnexpectedEof)?;
    let slice = bytes.get(*pos..end).ok_or(ExrError::UnexpectedEof)?;
    *pos = end;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_le_i32(bytes: &[u8], pos: &mut usize) -> Result<i32, ExrError> {
    Ok(read_le_u32(bytes, pos)? as i32)
}

fn parse_f32(val: &[u8]) -> Result<f32, ExrError> {
    if val.len() != 4 {
        return Err(ExrError::InvalidHeader);
    }
    Ok(f32::from_le_bytes([val[0], val[1], val[2], val[3]]))
}

fn parse_v2f(val: &[u8]) -> Result<[f32; 2], ExrError> {
    if val.len() != 8 {
        return Err(ExrError::InvalidHeader);
    }
    Ok([
        f32::from_le_bytes([val[0], val[1], val[2], val[3]]),
        f32::from_le_bytes([val[4], val[5], val[6], val[7]]),
    ])
}

fn parse_box2i(val: &[u8]) -> Result<Box2i, ExrError> {
    if val.len() != 16 {
        return Err(ExrError::InvalidHeader);
    }
    let bx = Box2i {
        x_min: i32::from_le_bytes([val[0], val[1], val[2], val[3]]),
        y_min: i32::from_le_bytes([val[4], val[5], val[6], val[7]]),
        x_max: i32::from_le_bytes([val[8], val[9], val[10], val[11]]),
        y_max: i32::from_le_bytes([val[12], val[13], val[14], val[15]]),
    };
    let _ = bx.dimensions()?;
    Ok(bx)
}

fn parse_chromaticities(val: &[u8]) -> Result<Chromaticities, ExrError> {
    if val.len() != 32 {
        return Err(ExrError::InvalidHeader);
    }
    let f = |off: usize| f32::from_le_bytes([val[off], val[off + 1], val[off + 2], val[off + 3]]);
    let chr = Chromaticities {
        red_x: f(0),
        red_y: f(4),
        green_x: f(8),
        green_y: f(12),
        blue_x: f(16),
        blue_y: f(20),
        white_x: f(24),
        white_y: f(28),
    };
    if !chr.is_finite() {
        return Err(ExrError::InvalidHeader);
    }
    Ok(chr)
}

fn read_cstr<'a>(
    bytes: &'a [u8],
    pos: &mut usize,
    max_len: usize,
    header_cap: usize,
) -> Result<&'a [u8], ExrError> {
    let start = *pos;
    if start > header_cap {
        return Err(ExrError::HeaderTooLarge { max: header_cap });
    }
    let window_end = start.saturating_add(max_len).saturating_add(1);
    let capped_end = window_end.min(header_cap).min(bytes.len());
    let slice = bytes.get(start..capped_end).ok_or(ExrError::UnexpectedEof)?;
    let Some(rel) = slice.iter().position(|&b| b == 0) else {
        if window_end > header_cap && bytes.len() >= header_cap {
            return Err(ExrError::HeaderTooLarge { max: header_cap });
        }
        if bytes.len() < window_end {
            return Err(ExrError::UnexpectedEof);
        }
        return Err(ExrError::InvalidHeader);
    };
    if rel == 0 {
        return Err(ExrError::InvalidHeader);
    }
    *pos = start + rel + 1;
    Ok(&slice[..rel])
}

fn parse_chlist(
    val: &[u8],
    max_name_len: usize,
    max_channels: usize,
    max_bytes: usize,
) -> Result<Vec<Channel>, ExrError> {
    // Pass 1: validate entries and account for Vec<Channel> + String bytes before allocating.
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut total_bytes = 0usize;
    let mut terminated = false;
    while pos < val.len() {
        if val[pos] == 0 {
            pos += 1;
            if count == 0 || pos != val.len() {
                return Err(ExrError::InvalidHeader);
            }
            terminated = true;
            break;
        }
        if count >= max_channels {
            return Err(ExrError::ChannelsExceeded { max: max_channels });
        }
        let name_bytes =
            read_cstr(val, &mut pos, max_name_len, val.len()).map_err(|_| ExrError::InvalidHeader)?;
        let _ = str::from_utf8(name_bytes).map_err(|_| ExrError::InvalidHeader)?;
        let desc_end = pos.checked_add(16).ok_or(ExrError::InvalidHeader)?;
        let desc = val.get(pos..desc_end).ok_or(ExrError::InvalidHeader)?;
        let raw_type = i32::from_le_bytes([desc[0], desc[1], desc[2], desc[3]]);
        let _ = PixelType::from_i32(raw_type).ok_or(ExrError::InvalidHeader)?;
        let x_sampling = i32::from_le_bytes([desc[8], desc[9], desc[10], desc[11]]);
        let y_sampling = i32::from_le_bytes([desc[12], desc[13], desc[14], desc[15]]);
        if x_sampling <= 0 || y_sampling <= 0 {
            return Err(ExrError::InvalidHeader);
        }
        if x_sampling != 1 || y_sampling != 1 {
            return Err(ExrError::UnsupportedSubsampling);
        }
        let next = size_of::<Channel>()
            .checked_add(name_bytes.len())
            .and_then(|e| total_bytes.checked_add(e));
        match next {
            Some(n) if n <= (isize::MAX as usize) && n <= max_bytes => total_bytes = n,
            Some(n) if n <= (isize::MAX as usize) => {
                return Err(ExrError::MemoryLimitExceeded { needed: Some(n), max: max_bytes });
            }
            _ => return Err(ExrError::MemoryLimitExceeded { needed: None, max: max_bytes }),
        }
        pos = desc_end;
        count += 1;
    }
    if !terminated {
        return Err(ExrError::InvalidHeader);
    }

    // Pass 2: reserve exact capacity once.
    let mut channels: Vec<Channel> = Vec::new();
    channels.try_reserve_exact(count).map_err(|_| oom())?;
    pos = 0;
    for _ in 0..count {
        let name_bytes =
            read_cstr(val, &mut pos, max_name_len, val.len()).map_err(|_| ExrError::InvalidHeader)?;
        let name_str = str::from_utf8(name_bytes).map_err(|_| ExrError::InvalidHeader)?;
        let desc = &val[pos..pos + 16];
        let raw_type = i32::from_le_bytes([desc[0], desc[1], desc[2], desc[3]]);
        let pixel_type = PixelType::from_i32(raw_type).ok_or(ExrError::InvalidHeader)?;
        let p_linear = desc[4] != 0;
        let x_sampling = i32::from_le_bytes([desc[8], desc[9], desc[10], desc[11]]);
        let y_sampling = i32::from_le_bytes([desc[12], desc[13], desc[14], desc[15]]);
        let mut name = String::new();
        name.try_reserve_exact(name_str.len()).map_err(|_| oom())?;
        name.push_str(name_str);
        channels.push(Channel { name, pixel_type, p_linear, x_sampling, y_sampling });
        pos += 16;
    }
    channels.sort_unstable_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    for pair in channels.windows(2) {
        if pair[0].name == pair[1].name {
            return Err(ExrError::InvalidHeader);
        }
    }
    Ok(channels)
}

fn set_once<T>(slot: &mut Option<T>, value: T) -> Result<(), ExrError> {
    if slot.is_some() {
        return Err(ExrError::InvalidHeader);
    }
    *slot = Some(value);
    Ok(())
}

fn require_kind(kind: &[u8], expected: &[u8]) -> Result<(), ExrError> {
    if kind == expected { Ok(()) } else { Err(ExrError::InvalidHeader) }
}

fn apply_attribute(
    attrs: &mut HeaderAttrs,
    name: &[u8],
    kind: &[u8],
    val: &[u8],
    max_name_len: usize,
    limits: ExrLimits,
) -> Result<(), ExrError> {
    match name {
        b"channels" => {
            require_kind(kind, b"chlist")?;
            set_once(
                &mut attrs.channels,
                parse_chlist(val, max_name_len, limits.max_channels, limits.max_bytes)?,
            )
        }
        b"compression" => {
            require_kind(kind, b"compression")?;
            if val.len() != 1 {
                return Err(ExrError::InvalidHeader);
            }
            let c = Compression::from_byte(val[0]).ok_or(ExrError::UnsupportedCompression(val[0]))?;
            set_once(&mut attrs.compression, c)
        }
        b"dataWindow" => {
            require_kind(kind, b"box2i")?;
            set_once(&mut attrs.data_window, parse_box2i(val)?)
        }
        b"displayWindow" => {
            require_kind(kind, b"box2i")?;
            set_once(&mut attrs.display_window, parse_box2i(val)?)
        }
        b"lineOrder" => {
            require_kind(kind, b"lineOrder")?;
            if val.len() != 1 {
                return Err(ExrError::InvalidHeader);
            }
            let order = LineOrder::from_byte(val[0]).ok_or(ExrError::InvalidHeader)?;
            set_once(&mut attrs.line_order, order)
        }
        b"tiles" => {
            require_kind(kind, b"tiledesc")?;
            set_once(&mut attrs.tiles, parse_tiledesc(val)?)
        }
        b"pixelAspectRatio" => {
            require_kind(kind, b"float")?;
            let v = parse_f32(val)?;
            if !v.is_finite() || v <= 0.0 {
                return Err(ExrError::InvalidHeader);
            }
            set_once(&mut attrs.pixel_aspect_ratio, v)
        }
        b"screenWindowCenter" => {
            require_kind(kind, b"v2f")?;
            let v = parse_v2f(val)?;
            if !v[0].is_finite() || !v[1].is_finite() {
                return Err(ExrError::InvalidHeader);
            }
            set_once(&mut attrs.screen_window_center, v)
        }
        b"screenWindowWidth" => {
            require_kind(kind, b"float")?;
            let v = parse_f32(val)?;
            if !v.is_finite() || v < 0.0 {
                return Err(ExrError::InvalidHeader);
            }
            set_once(&mut attrs.screen_window_width, v)
        }
        b"chromaticities" => {
            require_kind(kind, b"chromaticities")?;
            set_once(&mut attrs.chromaticities, parse_chromaticities(val)?)
        }
        b"adoptedNeutral" => {
            require_kind(kind, b"v2f")?;
            let v = parse_v2f(val)?;
            if !v[0].is_finite() || !v[1].is_finite() {
                return Err(ExrError::InvalidHeader);
            }
            set_once(&mut attrs.adopted_neutral, v)
        }
        b"whiteLuminance" => {
            require_kind(kind, b"float")?;
            let v = parse_f32(val)?;
            if !v.is_finite() {
                return Err(ExrError::InvalidHeader);
            }
            set_once(&mut attrs.white_luminance, v)
        }
        b"chunkCount" => {
            require_kind(kind, b"int")?;
            if val.len() != 4 {
                return Err(ExrError::InvalidHeader);
            }
            let n = i32::from_le_bytes([val[0], val[1], val[2], val[3]]);
            set_once(&mut attrs.chunk_count_attr, n)
        }
        b"type" => {
            require_kind(kind, b"string")?;
            let pt = match val {
                b"scanlineimage" => PartType::Scanline,
                b"tiledimage" => PartType::Tiled,
                b"deepscanline" | b"deeptile" => return Err(ExrError::UnsupportedDeep),
                _ => return Err(ExrError::InvalidHeader),
            };
            set_once(&mut attrs.part_type, pt)
        }
        _ => Ok(()),
    }
}

fn parse_part(
    bytes: &[u8],
    pos: &mut usize,
    max_name_len: usize,
    header_cap: usize,
    version: u8,
    has_long_names: bool,
    is_multipart: bool,
    flag_tiled: bool,
    limits: ExrLimits,
) -> Result<ParsedPart, ExrError> {
    let mut attrs = HeaderAttrs::default();

    for _ in 0..MAX_ATTRIBUTES {
        if *pos >= header_cap {
            return Err(ExrError::HeaderTooLarge { max: header_cap });
        }
        let &marker = bytes.get(*pos).ok_or(ExrError::UnexpectedEof)?;
        if marker == 0 {
            *pos += 1;
            let part_is_tiled = if is_multipart {
                match attrs.part_type {
                    Some(PartType::Scanline) => false,
                    Some(PartType::Tiled) => true,
                    None => return Err(ExrError::InvalidHeader),
                }
            } else {
                match (flag_tiled, attrs.part_type) {
                    (false, None | Some(PartType::Scanline)) => false,
                    (true, None | Some(PartType::Tiled)) => true,
                    (false, Some(PartType::Tiled)) | (true, Some(PartType::Scanline)) => {
                        return Err(ExrError::InvalidHeader);
                    }
                }
            };
            let tile = if part_is_tiled {
                Some(attrs.tiles.ok_or(ExrError::InvalidHeader)?)
            } else if attrs.tiles.is_some() {
                return Err(ExrError::InvalidHeader);
            } else {
                None
            };
            let line_order = attrs.line_order.ok_or(ExrError::InvalidHeader)?;
            if !part_is_tiled && line_order == LineOrder::RandomY {
                return Err(ExrError::InvalidHeader);
            }
            let data_window = attrs.data_window.ok_or(ExrError::InvalidHeader)?;
            let display_window = attrs.display_window.ok_or(ExrError::InvalidHeader)?;
            let compression = attrs.compression.ok_or(ExrError::InvalidHeader)?;
            let (dw, dh) = data_window.dimensions()?;
            let (pw, ph) = display_window.dimensions()?;
            limits.check_dimensions(dw, dh)?;
            limits.check_dimensions(pw, ph)?;
            let expected_chunks = if let Some(td) = tile {
                td.grid(dw, dh)?.2
            } else {
                (dh as usize).div_ceil(compression.scanlines_per_block())
            };
            if let Some(attr) = attrs.chunk_count_attr {
                if usize::try_from(attr).ok() != Some(expected_chunks) {
                    return Err(ExrError::InvalidHeader);
                }
            }

            return Ok(ParsedPart {
                info: ExrInfo {
                    version,
                    has_long_names,
                    channels: attrs.channels.ok_or(ExrError::InvalidHeader)?,
                    compression,
                    data_window,
                    display_window,
                    line_order,
                    pixel_aspect_ratio: attrs.pixel_aspect_ratio.ok_or(ExrError::InvalidHeader)?,
                    screen_window_center: attrs
                        .screen_window_center
                        .ok_or(ExrError::InvalidHeader)?,
                    screen_window_width: attrs.screen_window_width.ok_or(ExrError::InvalidHeader)?,
                    chromaticities: attrs.chromaticities,
                    adopted_neutral: attrs.adopted_neutral,
                    white_luminance: attrs.white_luminance,
                },
                tile,
                chunk_count: expected_chunks,
            });
        }

        let name = read_cstr(bytes, pos, max_name_len, header_cap)?;
        let kind = read_cstr(bytes, pos, max_name_len, header_cap)?;
        if pos.checked_add(4).is_none_or(|e| e > header_cap) {
            return Err(ExrError::HeaderTooLarge { max: header_cap });
        }
        let raw_size = read_le_i32(bytes, pos)?;
        let size = usize::try_from(raw_size).map_err(|_| ExrError::InvalidHeader)?;
        let val_end = pos.checked_add(size).ok_or(ExrError::HeaderTooLarge { max: header_cap })?;
        if val_end > header_cap {
            return Err(ExrError::HeaderTooLarge { max: header_cap });
        }
        let val = bytes.get(*pos..val_end).ok_or(ExrError::UnexpectedEof)?;
        *pos = val_end;

        apply_attribute(&mut attrs, name, kind, val, max_name_len, limits)?;
    }

    Err(ExrError::InvalidHeader)
}

/// Returns `true` when `compression` is supported by the pixel decoders (matching `decode.rs`,
/// `tiled.rs`, and `compress.rs`).
const fn is_decodable_compression(compression: Compression) -> bool {
    matches!(
        compression,
        Compression::None | Compression::Rle | Compression::Zips | Compression::Zip | Compression::Piz
    )
}

/// Priority rank for selecting the default part of a multipart OpenEXR file (higher wins; ties keep
/// the earliest part, falling back to part 0 when every part ranks `0`):
/// - `4`: decodable compression with full `R`, `G`, and `B`
/// - `3`: decodable compression with at least one of `R`, `G`, `B`, or `Y`
/// - `2`: non-decodable compression with full `R`, `G`, and `B`
/// - `1`: non-decodable compression with at least one of `R`, `G`, `B`, or `Y`
/// - `0`: no color or luminance channels
fn multipart_rank(info: &ExrInfo) -> u8 {
    let decodable = is_decodable_compression(info.compression);
    let has_rgb = info.has_rgb();
    let has_color_or_y = has_rgb
        || info.channels.iter().any(|c| matches!(c.name.as_str(), "R" | "G" | "B" | "Y"));
    match (decodable, has_rgb, has_color_or_y) {
        (true, true, _) => 4,
        (true, false, true) => 3,
        (false, true, _) => 2,
        (false, false, true) => 1,
        (_, false, false) => 0,
    }
}

/// Parses and validates an OpenEXR v2 header under `limits`, supporting single-part scanline,
/// single-part `ONE_LEVEL` tiled, and multipart flat files (selecting the highest-ranked part by
/// decodable compression and color channels, breaking ties by earliest part and falling back to
/// part 0).
pub(crate) fn parse_header(bytes: &[u8], limits: ExrLimits) -> Result<ParsedHeader, ExrError> {
    if bytes.len() < EXR_MAGIC.len() {
        return Err(ExrError::UnexpectedEof);
    }
    if !bytes.starts_with(&EXR_MAGIC) {
        return Err(ExrError::InvalidSignature);
    }
    if limits.max_header_bytes < 9 {
        return Err(ExrError::HeaderTooLarge { max: limits.max_header_bytes });
    }

    let mut pos = EXR_MAGIC.len();
    let flags = read_le_u32(bytes, &mut pos)?;
    let version = (flags & 0xFF) as u8;
    if version != EXR_VERSION {
        return Err(ExrError::UnsupportedVersion(version));
    }
    if (flags & 0x0100) != 0 || (flags >> 13) != 0 {
        return Err(ExrError::UnsupportedFlags(flags));
    }
    let is_tiled = (flags & FLAG_TILED) != 0;
    let has_long_names = (flags & FLAG_LONG_NAMES) != 0;
    let is_deep = (flags & FLAG_DEEP) != 0;
    let is_multipart = (flags & FLAG_MULTIPART) != 0;
    if is_tiled && (is_deep || is_multipart) {
        return Err(ExrError::InvalidHeader);
    }
    if is_deep {
        return Err(ExrError::UnsupportedDeep);
    }

    let max_name_len = if has_long_names { 255 } else { 31 };
    let header_cap = limits.max_header_bytes;

    if !is_multipart {
        let part = parse_part(
            bytes,
            &mut pos,
            max_name_len,
            header_cap,
            version,
            has_long_names,
            false,
            is_tiled,
            limits,
        )?;
        return Ok(ParsedHeader {
            info: part.info,
            tile: part.tile,
            part_index: None,
            chunks_before: 0,
            chunk_count: part.chunk_count,
            total_chunks: part.chunk_count,
            tables_start: pos,
        });
    }

    let mut best: Option<(u8, usize, usize, ParsedPart)> = None;
    let mut total_chunks = 0usize;

    for part_idx in 0..=MAX_PARTS {
        if pos >= header_cap {
            return Err(ExrError::HeaderTooLarge { max: header_cap });
        }
        let &marker = bytes.get(pos).ok_or(ExrError::UnexpectedEof)?;
        if marker == 0 {
            pos += 1;
            let (_, idx, chunks_before, chosen) = best.ok_or(ExrError::InvalidHeader)?;
            let part_index = i32::try_from(idx).map_err(|_| ExrError::InvalidHeader)?;
            return Ok(ParsedHeader {
                info: chosen.info,
                tile: chosen.tile,
                part_index: Some(part_index),
                chunks_before,
                chunk_count: chosen.chunk_count,
                total_chunks,
                tables_start: pos,
            });
        }
        if part_idx == MAX_PARTS {
            return Err(ExrError::InvalidHeader);
        }
        let part = parse_part(
            bytes,
            &mut pos,
            max_name_len,
            header_cap,
            version,
            has_long_names,
            true,
            false,
            limits,
        )?;
        let chunks_before = total_chunks;
        total_chunks =
            total_chunks.checked_add(part.chunk_count).ok_or(ExrError::InvalidDimensions)?;
        let rank = multipart_rank(&part.info);
        if best.as_ref().is_none_or(|b| rank > b.0) {
            best = Some((rank, part_idx, chunks_before, part));
        }
    }

    Err(ExrError::InvalidHeader)
}
