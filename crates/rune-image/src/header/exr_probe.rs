//! Zero-dependency, bounded OpenEXR header sniffing and `box2i`/`chlist` dimension validation.
//!
//! Compiles under `feature = "runtime"` independently of the `exr` decode module so `probe_raster`
//! and `probe_raster_with_format` validate OpenEXR headers without linking `rune-exr` or decoding
//! pixel buffers.
#![forbid(unsafe_code)]

use super::bytes_at;
use crate::{ImageError, ImageLimits};

/// OpenEXR 4-byte file identifier (`0x76, 0x2f, 0x31, 0x01`, little-endian `20000630`).
pub(crate) const EXR_MAGIC: [u8; 4] = [0x76, 0x2f, 0x31, 0x01];

/// Maximum number of parts scanned in a multipart OpenEXR header.
const MAX_EXR_PARTS: usize = 64;
/// Maximum number of attributes scanned per OpenEXR header.
const MAX_EXR_ATTRIBUTES: usize = 1024;
/// Maximum number of channels scanned in a single `chlist` attribute.
const MAX_EXR_CHANNELS: usize = 256;
/// Maximum header prefix length (bytes) scanned during bounded preflight.
const MAX_EXR_HEADER_BYTES: usize = 2 * 1024 * 1024;

/// Whether `bytes` begin with the OpenEXR magic bytes (`76 2f 31 01`).
pub(crate) fn is_exr(bytes: &[u8]) -> bool {
    bytes.starts_with(&EXR_MAGIC)
}

#[cold]
#[inline(never)]
pub(crate) fn invalid(msg: &str) -> ImageError {
    ImageError(format!("OpenEXR: {msg}"))
}

#[cold]
#[inline(never)]
pub(crate) fn over_budget() -> ImageError {
    ImageError("OpenEXR image exceeds pixel budget".into())
}

fn read_le_u32(bytes: &[u8], pos: &mut usize) -> Result<u32, ImageError> {
    let raw: [u8; 4] = bytes_at(bytes, *pos).ok_or_else(|| invalid("truncated header"))?;
    *pos += 4;
    Ok(u32::from_le_bytes(raw))
}

fn read_le_i32(bytes: &[u8], pos: &mut usize) -> Result<i32, ImageError> {
    let raw: [u8; 4] = bytes_at(bytes, *pos).ok_or_else(|| invalid("truncated header"))?;
    *pos += 4;
    Ok(i32::from_le_bytes(raw))
}

fn read_cstr<'a>(bytes: &'a [u8], pos: &mut usize, max_len: usize) -> Result<&'a [u8], ImageError> {
    let start = *pos;
    let limit = start
        .saturating_add(max_len)
        .saturating_add(1)
        .min(bytes.len());
    let slice = bytes
        .get(start..limit)
        .ok_or_else(|| invalid("truncated header"))?;
    let rel = slice
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| invalid("unterminated or overlong header string"))?;
    if rel == 0 {
        return Err(invalid("empty header string"));
    }
    *pos = start + rel + 1;
    Ok(&slice[..rel])
}

fn parse_box2i(val: &[u8]) -> Result<(u32, u32), ImageError> {
    if val.len() != 16 {
        return Err(invalid("invalid box2i attribute length"));
    }
    let x_min = i32::from_le_bytes(val[0..4].try_into().unwrap());
    let y_min = i32::from_le_bytes(val[4..8].try_into().unwrap());
    let x_max = i32::from_le_bytes(val[8..12].try_into().unwrap());
    let y_max = i32::from_le_bytes(val[12..16].try_into().unwrap());
    if x_max < x_min || y_max < y_min {
        return Err(invalid("inverted box2i bounds"));
    }
    let w64 = i64::from(x_max) - i64::from(x_min) + 1;
    let h64 = i64::from(y_max) - i64::from(y_min) + 1;
    let w = u32::try_from(w64).map_err(|_| over_budget())?;
    let h = u32::try_from(h64).map_err(|_| over_budget())?;
    Ok((w, h))
}

#[derive(Clone, Copy)]
struct ExrChannels {
    has_r: bool,
    has_g: bool,
    has_b: bool,
    has_a: bool,
}

impl ExrChannels {
    fn has_rgb(self) -> bool {
        self.has_r && self.has_g && self.has_b
    }

    fn decoded_bpp(self) -> u64 {
        if self.has_a { 16 } else { 12 }
    }
}

fn parse_chlist(val: &[u8], max_name_len: usize) -> Result<ExrChannels, ImageError> {
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut out = ExrChannels {
        has_r: false,
        has_g: false,
        has_b: false,
        has_a: false,
    };
    while pos < val.len() {
        if val[pos] == 0 {
            pos += 1;
            if count == 0 || pos != val.len() {
                return Err(invalid("malformed channel list"));
            }
            return Ok(out);
        }
        if count >= MAX_EXR_CHANNELS {
            return Err(invalid("channel list exceeds limit"));
        }
        let name = read_cstr(val, &mut pos, max_name_len)?;
        let desc_end = pos
            .checked_add(16)
            .filter(|&e| e <= val.len())
            .ok_or_else(|| invalid("truncated channel entry"))?;
        let desc = &val[pos..desc_end];
        let pixel_type = i32::from_le_bytes(desc[0..4].try_into().unwrap());
        if !matches!(pixel_type, 0..=2) {
            return Err(invalid("unsupported channel pixel type"));
        }
        let x_sampling = i32::from_le_bytes(desc[8..12].try_into().unwrap());
        let y_sampling = i32::from_le_bytes(desc[12..16].try_into().unwrap());
        if x_sampling <= 0 || y_sampling <= 0 {
            return Err(invalid("invalid channel sampling"));
        }
        match name {
            b"R" => out.has_r = true,
            b"G" => out.has_g = true,
            b"B" => out.has_b = true,
            b"A" => out.has_a = true,
            _ => {}
        }
        pos = desc_end;
        count += 1;
    }
    Err(invalid("unterminated channel list"))
}

struct ParsedPart {
    display_window: (u32, u32),
    data_window: (u32, u32),
    channels: ExrChannels,
    is_deep: bool,
}

fn parse_part(
    bytes: &[u8],
    pos: &mut usize,
    max_name_len: usize,
    file_deep_flag: bool,
) -> Result<ParsedPart, ImageError> {
    let mut display_window = None;
    let mut data_window = None;
    let mut channels = None;
    let mut is_deep = file_deep_flag;

    for _ in 0..MAX_EXR_ATTRIBUTES {
        if *pos >= bytes.len() {
            return Err(invalid("truncated header"));
        }
        if *pos > MAX_EXR_HEADER_BYTES {
            return Err(invalid("header exceeds scan limit"));
        }
        if bytes[*pos] == 0 {
            *pos += 1;
            let display_window =
                display_window.ok_or_else(|| invalid("missing displayWindow attribute"))?;
            let data_window = data_window.ok_or_else(|| invalid("missing dataWindow attribute"))?;
            let channels = channels.ok_or_else(|| invalid("missing channels attribute"))?;
            return Ok(ParsedPart {
                display_window,
                data_window,
                channels,
                is_deep,
            });
        }
        let name = read_cstr(bytes, pos, max_name_len)?;
        let kind = read_cstr(bytes, pos, max_name_len)?;
        let raw_size = read_le_i32(bytes, pos)?;
        let size = usize::try_from(raw_size).map_err(|_| invalid("negative attribute size"))?;
        let val_end = pos
            .checked_add(size)
            .filter(|&e| e <= bytes.len() && e <= MAX_EXR_HEADER_BYTES)
            .ok_or_else(|| invalid("truncated or oversized attribute value"))?;
        let val = &bytes[*pos..val_end];
        *pos = val_end;
        match (name, kind) {
            (b"displayWindow", b"box2i") => display_window = Some(parse_box2i(val)?),
            (b"dataWindow", b"box2i") => data_window = Some(parse_box2i(val)?),
            (b"channels", b"chlist") => channels = Some(parse_chlist(val, max_name_len)?),
            (b"type", b"string") => {
                is_deep = val == b"deepscanline" || val == b"deeptile";
            }
            _ => {}
        }
    }
    Err(invalid("header exceeds attribute limit"))
}

fn check_part_limits(part: &ParsedPart, limits: ImageLimits) -> Result<(), ImageError> {
    let bpp = part.channels.decoded_bpp();
    if !limits.fits(part.display_window.0, part.display_window.1, bpp)
        || !limits.fits(part.data_window.0, part.data_window.1, bpp)
    {
        return Err(over_budget());
    }
    Ok(())
}

/// Parses and validates an OpenEXR header from `bytes` against `limits` without decoding pixel
/// blocks, returning the declared `(width, height)` of its `displayWindow`.
///
/// Validates both `displayWindow` and `dataWindow` against `limits` using the float source byte
/// stride (`16` bytes/pixel for RGBA32F, `12` bytes/pixel for RGB32F) so oversized or hostile
/// headers fail before any pixel buffer is allocated.
pub(crate) fn dimensions_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    if !is_exr(bytes) {
        return Err(invalid("missing OpenEXR magic"));
    }
    let mut pos = EXR_MAGIC.len();
    let flags = read_le_u32(bytes, &mut pos)?;
    let version = flags & 0xff;
    if version != 2 {
        return Err(invalid("unsupported OpenEXR version"));
    }
    if (flags & 0x0100) != 0 || (flags >> 13) != 0 {
        return Err(invalid("unsupported OpenEXR feature flags"));
    }
    let is_single_tile = (flags & 0x0200) != 0;
    let has_long_names = (flags & 0x0400) != 0;
    let has_deep_data = (flags & 0x0800) != 0;
    let has_multiple_layers = (flags & 0x1000) != 0;
    if is_single_tile && (has_deep_data || has_multiple_layers) {
        return Err(invalid("conflicting OpenEXR header flags"));
    }
    let max_name_len = if has_long_names { 255 } else { 31 };

    if !has_multiple_layers {
        let part = parse_part(bytes, &mut pos, max_name_len, has_deep_data)?;
        check_part_limits(&part, limits)?;
        return Ok(part.display_window);
    }

    let mut first_dims = None;
    let mut selected_dims = None;
    for _ in 0..MAX_EXR_PARTS {
        if pos >= bytes.len() {
            return Err(invalid("truncated multipart header"));
        }
        if bytes[pos] == 0 {
            let dims = selected_dims
                .or(first_dims)
                .ok_or_else(|| invalid("empty multipart header"))?;
            return Ok(dims);
        }
        let part = parse_part(bytes, &mut pos, max_name_len, false)?;
        check_part_limits(&part, limits)?;
        if first_dims.is_none() {
            first_dims = Some(part.display_window);
        }
        if selected_dims.is_none() && !part.is_deep && part.channels.has_rgb() {
            selected_dims = Some(part.display_window);
        }
    }
    Err(invalid("multipart header exceeds part limit"))
}
