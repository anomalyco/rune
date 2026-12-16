//! OpenEXR v2 single-part scanline header parser.

use alloc::string::String;
use alloc::vec::Vec;
use core::str;

use crate::error::{ExrError, ExrLimits, oom};
use crate::types::{Box2i, Channel, Chromaticities, Compression, ExrInfo, LineOrder, PixelType};
use crate::{EXR_MAGIC, EXR_VERSION};

/// Maximum number of attributes accepted in a single OpenEXR header.
const MAX_ATTRIBUTES: usize = 4_096;

/// Version/flags bit: single-part tiled file.
const FLAG_TILED: u32 = 0x0200;
/// Version/flags bit: attribute and channel names may be up to 255 bytes (instead of 31).
const FLAG_LONG_NAMES: u32 = 0x0400;
/// Version/flags bit: file contains deep data.
const FLAG_DEEP: u32 = 0x0800;
/// Version/flags bit: file contains multiple parts.
const FLAG_MULTIPART: u32 = 0x1000;

/// Parsed header plus the byte offset of the scanline offset table immediately after it.
pub(crate) struct ParsedHeader {
    pub(crate) info: ExrInfo,
    pub(crate) offset_table_pos: usize,
    pub(crate) chunk_count_attr: Option<i32>,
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
    part_type_seen: bool,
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
) -> Result<Vec<Channel>, ExrError> {
    let mut pos = 0usize;
    let mut channels: Vec<Channel> = Vec::new();
    while pos < val.len() {
        if val[pos] == 0 {
            pos += 1;
            if channels.is_empty() || pos != val.len() {
                return Err(ExrError::InvalidHeader);
            }
            channels.sort_unstable_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
            for pair in channels.windows(2) {
                if pair[0].name == pair[1].name {
                    return Err(ExrError::InvalidHeader);
                }
            }
            return Ok(channels);
        }
        if channels.len() >= max_channels {
            return Err(ExrError::ChannelsExceeded { max: max_channels });
        }
        let name_bytes =
            read_cstr(val, &mut pos, max_name_len, val.len()).map_err(|_| ExrError::InvalidHeader)?;
        let name_str = str::from_utf8(name_bytes).map_err(|_| ExrError::InvalidHeader)?;
        let desc_end = pos.checked_add(16).ok_or(ExrError::InvalidHeader)?;
        let desc = val.get(pos..desc_end).ok_or(ExrError::InvalidHeader)?;
        let raw_type = i32::from_le_bytes([desc[0], desc[1], desc[2], desc[3]]);
        let pixel_type = PixelType::from_i32(raw_type).ok_or(ExrError::InvalidHeader)?;
        let p_linear = desc[4] != 0;
        let x_sampling = i32::from_le_bytes([desc[8], desc[9], desc[10], desc[11]]);
        let y_sampling = i32::from_le_bytes([desc[12], desc[13], desc[14], desc[15]]);
        if x_sampling <= 0 || y_sampling <= 0 {
            return Err(ExrError::InvalidHeader);
        }
        let mut name = String::new();
        name.try_reserve_exact(name_str.len()).map_err(|_| oom())?;
        name.push_str(name_str);
        channels.try_reserve(1).map_err(|_| oom())?;
        channels.push(Channel { name, pixel_type, p_linear, x_sampling, y_sampling });
        pos = desc_end;
    }
    Err(ExrError::InvalidHeader)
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
    max_channels: usize,
) -> Result<(), ExrError> {
    match name {
        b"channels" => {
            require_kind(kind, b"chlist")?;
            set_once(&mut attrs.channels, parse_chlist(val, max_name_len, max_channels)?)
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
            if order == LineOrder::RandomY {
                return Err(ExrError::InvalidHeader);
            }
            set_once(&mut attrs.line_order, order)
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
            if attrs.part_type_seen {
                return Err(ExrError::InvalidHeader);
            }
            match val {
                b"scanlineimage" => {
                    attrs.part_type_seen = true;
                    Ok(())
                }
                b"tiledimage" => Err(ExrError::UnsupportedTiled),
                b"deepscanline" | b"deeptile" => Err(ExrError::UnsupportedDeep),
                _ => Err(ExrError::InvalidHeader),
            }
        }
        _ => Ok(()),
    }
}

/// Parses and validates an OpenEXR v2 single-part scanline header under `limits`.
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
        return Err(ExrError::InvalidHeader);
    }
    let is_tiled = (flags & FLAG_TILED) != 0;
    let has_long_names = (flags & FLAG_LONG_NAMES) != 0;
    let is_deep = (flags & FLAG_DEEP) != 0;
    let is_multipart = (flags & FLAG_MULTIPART) != 0;
    if is_tiled && (is_deep || is_multipart) {
        return Err(ExrError::InvalidHeader);
    }
    if is_multipart {
        return Err(ExrError::UnsupportedMultipart);
    }
    if is_deep {
        return Err(ExrError::UnsupportedDeep);
    }
    if is_tiled {
        return Err(ExrError::UnsupportedTiled);
    }

    let max_name_len = if has_long_names { 255 } else { 31 };
    let header_cap = limits.max_header_bytes;
    let mut attrs = HeaderAttrs::default();

    for _ in 0..MAX_ATTRIBUTES {
        if pos >= header_cap {
            return Err(ExrError::HeaderTooLarge { max: header_cap });
        }
        let &marker = bytes.get(pos).ok_or(ExrError::UnexpectedEof)?;
        if marker == 0 {
            pos += 1;
            let data_window = attrs.data_window.ok_or(ExrError::InvalidHeader)?;
            let display_window = attrs.display_window.ok_or(ExrError::InvalidHeader)?;
            let (dw, dh) = data_window.dimensions()?;
            let (pw, ph) = display_window.dimensions()?;
            limits.check_dimensions(dw, dh)?;
            limits.check_dimensions(pw, ph)?;

            return Ok(ParsedHeader {
                info: ExrInfo {
                    version,
                    has_long_names,
                    channels: attrs.channels.ok_or(ExrError::InvalidHeader)?,
                    compression: attrs.compression.ok_or(ExrError::InvalidHeader)?,
                    data_window,
                    display_window,
                    line_order: attrs.line_order.ok_or(ExrError::InvalidHeader)?,
                    pixel_aspect_ratio: attrs.pixel_aspect_ratio.ok_or(ExrError::InvalidHeader)?,
                    screen_window_center: attrs
                        .screen_window_center
                        .ok_or(ExrError::InvalidHeader)?,
                    screen_window_width: attrs.screen_window_width.ok_or(ExrError::InvalidHeader)?,
                    chromaticities: attrs.chromaticities,
                    adopted_neutral: attrs.adopted_neutral,
                    white_luminance: attrs.white_luminance,
                },
                offset_table_pos: pos,
                chunk_count_attr: attrs.chunk_count_attr,
            });
        }

        let name = read_cstr(bytes, &mut pos, max_name_len, header_cap)?;
        let kind = read_cstr(bytes, &mut pos, max_name_len, header_cap)?;
        if pos.checked_add(4).is_none_or(|e| e > header_cap) {
            return Err(ExrError::HeaderTooLarge { max: header_cap });
        }
        let raw_size = read_le_i32(bytes, &mut pos)?;
        let size = usize::try_from(raw_size).map_err(|_| ExrError::InvalidHeader)?;
        let val_end = pos.checked_add(size).ok_or(ExrError::HeaderTooLarge { max: header_cap })?;
        if val_end > header_cap {
            return Err(ExrError::HeaderTooLarge { max: header_cap });
        }
        let val = bytes.get(pos..val_end).ok_or(ExrError::UnexpectedEof)?;
        pos = val_end;

        apply_attribute(&mut attrs, name, kind, val, max_name_len, limits.max_channels)?;
    }

    Err(ExrError::InvalidHeader)
}
