//! Single-part scanline OpenEXR v2 decoding entrypoints.

use alloc::vec::Vec;
use core::mem::size_of;

use crate::compress::{DecodeScratch, decompress_chunk};
use crate::error::{ExrError, ExrLimits, try_alloc_filled};
use crate::f16::{F16_ONE, F16_ZERO, f16_to_f32, f32_to_f16};
use crate::header::{ParsedHeader, parse_header};
use crate::types::{Channel, Compression, ExrInfo, PixelType};

/// Decoded RGBA image in interleaved linear `f32` (`width * height * 4` floats), sized to
/// [`ExrInfo::data_window`].
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedExrF32 {
    /// Parsed OpenEXR header metadata.
    pub info: ExrInfo,
    /// Image width in pixels (`info.data_window.width()`).
    pub width: u32,
    /// Image height in pixels (`info.data_window.height()`).
    pub height: u32,
    /// Interleaved `[R, G, B, A]` linear `f32` samples in row-major order.
    pub pixels: Vec<f32>,
}

/// Decoded RGBA image in interleaved IEEE 754 binary16 bit patterns (`width * height * 4` `u16`s),
/// sized to [`ExrInfo::data_window`].
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedExrF16 {
    /// Parsed OpenEXR header metadata.
    pub info: ExrInfo,
    /// Image width in pixels (`info.data_window.width()`).
    pub width: u32,
    /// Image height in pixels (`info.data_window.height()`).
    pub height: u32,
    /// Interleaved `[R, G, B, A]` IEEE 754 binary16 bit patterns in row-major order.
    pub pixels: Vec<u16>,
}

/// Decoded linear `f32` image placed into [`ExrInfo::display_window`].
///
/// Pixels inside `display_window` that fall outside `data_window` are zero-filled; pixels inside
/// `data_window` that fall outside `display_window` are clipped. When `has_alpha` is `false`,
/// `pixels` packs 3 floats per pixel (`[R, G, B]`); when `true`, 4 floats per pixel (`[R, G, B, A]`).
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedDisplayF32 {
    /// Parsed OpenEXR header metadata.
    pub info: ExrInfo,
    /// Width of `display_window` in pixels.
    pub width: u32,
    /// Height of `display_window` in pixels.
    pub height: u32,
    /// Whether an `A` channel was present in the file (`4` vs `3` floats per pixel).
    pub has_alpha: bool,
    /// Interleaved linear `f32` samples (`width * height * (4 if has_alpha else 3)`).
    pub pixels: Vec<f32>,
}

#[derive(Clone, Copy)]
struct ChannelPlan {
    byte_offset: usize,
    pixel_type: PixelType,
}

#[derive(Clone, Copy)]
enum ColorMapping {
    Rgba {
        r: Option<ChannelPlan>,
        g: Option<ChannelPlan>,
        b: Option<ChannelPlan>,
        a: Option<ChannelPlan>,
    },
    Luma {
        y: ChannelPlan,
        a: Option<ChannelPlan>,
    },
}

struct ScanlinePlan<'a> {
    lines_per_block: usize,
    num_chunks: usize,
    row_raw_bytes: usize,
    data_start: usize,
    offset_table: &'a [u8],
}

fn build_channel_mapping(
    channels: &[Channel],
    data_w: usize,
) -> Result<(ColorMapping, usize, bool), ExrError> {
    let mut r = None;
    let mut g = None;
    let mut b = None;
    let mut a = None;
    let mut y = None;
    let mut row_bytes: u64 = 0;

    for ch in channels {
        if ch.x_sampling != 1 || ch.y_sampling != 1 {
            return Err(ExrError::UnsupportedSubsampling);
        }
        let byte_offset = usize::try_from(row_bytes).map_err(|_| ExrError::InvalidDimensions)?;
        let plan = ChannelPlan { byte_offset, pixel_type: ch.pixel_type };
        match ch.name.as_str() {
            "R" => r = Some(plan),
            "G" => g = Some(plan),
            "B" => b = Some(plan),
            "A" => a = Some(plan),
            "Y" => y = Some(plan),
            _ => {}
        }
        let ch_bytes = (data_w as u64)
            .checked_mul(ch.pixel_type.byte_size() as u64)
            .ok_or(ExrError::InvalidDimensions)?;
        row_bytes = row_bytes.checked_add(ch_bytes).ok_or(ExrError::InvalidDimensions)?;
    }

    let row_bytes = usize::try_from(row_bytes).map_err(|_| ExrError::InvalidDimensions)?;
    let has_alpha = a.is_some();
    let mapping = if r.is_some() || g.is_some() || b.is_some() {
        ColorMapping::Rgba { r, g, b, a }
    } else if let Some(y_plan) = y {
        ColorMapping::Luma { y: y_plan, a }
    } else {
        return Err(ExrError::MissingChannels);
    };
    Ok((mapping, row_bytes, has_alpha))
}

/// Validates compression support, `chunkCount`, per-chunk byte budget, and offset-table bounds
/// before any pixel output buffer is allocated.
fn prepare_scanlines<'a>(
    bytes: &'a [u8],
    parsed: &ParsedHeader,
    data_h: usize,
    row_raw_bytes: usize,
    limits: ExrLimits,
) -> Result<ScanlinePlan<'a>, ExrError> {
    let compression = parsed.info.compression;
    if !matches!(
        compression,
        Compression::None | Compression::Rle | Compression::Zips | Compression::Zip | Compression::Piz
    ) {
        return Err(ExrError::UnsupportedCompression(compression.to_byte()));
    }
    let lines_per_block = compression.scanlines_per_block();
    let num_chunks = data_h.div_ceil(lines_per_block);
    if let Some(attr) = parsed.chunk_count_attr {
        if usize::try_from(attr).ok() != Some(num_chunks) {
            return Err(ExrError::InvalidHeader);
        }
    }

    let max_lines = lines_per_block.min(data_h);
    let max_chunk_bytes = (row_raw_bytes as u64)
        .checked_mul(max_lines as u64)
        .ok_or(ExrError::InvalidDimensions)?;
    if max_chunk_bytes > i32::MAX as u64 {
        return Err(ExrError::InvalidDimensions);
    }
    let _ = limits.check_bytes(max_chunk_bytes)?;

    let table_bytes = num_chunks.checked_mul(8).ok_or(ExrError::UnexpectedEof)?;
    let data_start = parsed.offset_table_pos.checked_add(table_bytes).ok_or(ExrError::UnexpectedEof)?;
    let offset_table =
        bytes.get(parsed.offset_table_pos..data_start).ok_or(ExrError::UnexpectedEof)?;

    Ok(ScanlinePlan { lines_per_block, num_chunks, row_raw_bytes, data_start, offset_table })
}

#[inline]
fn read_sample_f32(scanline: &[u8], plan: ChannelPlan, x: usize) -> f32 {
    let off = plan.byte_offset + x * plan.pixel_type.byte_size();
    match plan.pixel_type {
        PixelType::Half => f16_to_f32(u16::from_le_bytes([scanline[off], scanline[off + 1]])),
        PixelType::Float => f32::from_le_bytes([
            scanline[off],
            scanline[off + 1],
            scanline[off + 2],
            scanline[off + 3],
        ]),
        PixelType::Uint => u32::from_le_bytes([
            scanline[off],
            scanline[off + 1],
            scanline[off + 2],
            scanline[off + 3],
        ]) as f32,
    }
}

#[inline]
fn read_sample_f16(scanline: &[u8], plan: ChannelPlan, x: usize) -> u16 {
    let off = plan.byte_offset + x * plan.pixel_type.byte_size();
    match plan.pixel_type {
        PixelType::Half => u16::from_le_bytes([scanline[off], scanline[off + 1]]),
        PixelType::Float => f32_to_f16(f32::from_le_bytes([
            scanline[off],
            scanline[off + 1],
            scanline[off + 2],
            scanline[off + 3],
        ])),
        PixelType::Uint => f32_to_f16(u32::from_le_bytes([
            scanline[off],
            scanline[off + 1],
            scanline[off + 2],
            scanline[off + 3],
        ]) as f32),
    }
}

fn decode_scanlines(
    bytes: &[u8],
    info: &ExrInfo,
    data_w: usize,
    data_h: usize,
    plan: &ScanlinePlan<'_>,
    max_bytes: usize,
    scratch: &mut DecodeScratch,
    mut on_row: impl FnMut(usize, &[u8]),
) -> Result<(), ExrError> {
    for chunk_idx in 0..plan.num_chunks {
        let entry = &plan.offset_table[chunk_idx * 8..chunk_idx * 8 + 8];
        let off_u64 = u64::from_le_bytes([
            entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6], entry[7],
        ]);
        let off = usize::try_from(off_u64).map_err(|_| ExrError::InvalidData)?;
        if off < plan.data_start {
            return Err(ExrError::InvalidData);
        }
        let hdr_end = off.checked_add(8).ok_or(ExrError::UnexpectedEof)?;
        let chdr = bytes.get(off..hdr_end).ok_or(ExrError::UnexpectedEof)?;
        let chunk_y = i32::from_le_bytes([chdr[0], chdr[1], chdr[2], chdr[3]]);
        let packed_len = usize::try_from(i32::from_le_bytes([chdr[4], chdr[5], chdr[6], chdr[7]]))
            .map_err(|_| ExrError::InvalidData)?;

        let first_row = chunk_idx * plan.lines_per_block;
        let expected_y = i64::from(info.data_window.y_min) + (first_row as i64);
        if i64::from(chunk_y) != expected_y {
            return Err(ExrError::InvalidData);
        }
        let lines_in_chunk = plan.lines_per_block.min(data_h - first_row);
        let chunk_raw_bytes = plan.row_raw_bytes * lines_in_chunk;
        let payload_end = hdr_end.checked_add(packed_len).ok_or(ExrError::UnexpectedEof)?;
        let packed = bytes.get(hdr_end..payload_end).ok_or(ExrError::UnexpectedEof)?;

        decompress_chunk(
            info.compression,
            packed,
            chunk_raw_bytes,
            data_w,
            lines_in_chunk,
            &info.channels,
            max_bytes,
            scratch,
        )?;

        for rel_y in 0..lines_in_chunk {
            let start = rel_y * plan.row_raw_bytes;
            on_row(first_row + rel_y, &scratch.raw[start..start + plan.row_raw_bytes]);
        }
    }
    Ok(())
}

/// Parses and validates an OpenEXR v2 single-part scanline header under `limits` without decoding
/// pixel chunks.
pub fn decode_info(bytes: &[u8], limits: ExrLimits) -> Result<ExrInfo, ExrError> {
    Ok(parse_header(bytes, limits)?.info)
}

/// Decodes a single-part scanline OpenEXR image into interleaved linear `f32` RGBA samples sized
/// to its `dataWindow`.
///
/// Missing `A` defaults to `1.0`. Grayscale `Y`-only images expand to `(Y, Y, Y, A)`.
pub fn decode_rgba_f32(bytes: &[u8], limits: ExrLimits) -> Result<DecodedExrF32, ExrError> {
    let mut scratch = DecodeScratch::new();
    decode_rgba_f32_with_scratch(bytes, limits, &mut scratch)
}

/// Same as [`decode_rgba_f32`], reusing `scratch` buffers across calls.
pub fn decode_rgba_f32_with_scratch(
    bytes: &[u8],
    limits: ExrLimits,
    scratch: &mut DecodeScratch,
) -> Result<DecodedExrF32, ExrError> {
    let parsed = parse_header(bytes, limits)?;
    let width = parsed.info.width();
    let height = parsed.info.height();
    let out_bytes = limits.check_image_bytes(width, height, 4 * size_of::<f32>())?;
    let w = width as usize;
    let h = height as usize;
    let (mapping, row_raw_bytes, _) = build_channel_mapping(&parsed.info.channels, w)?;
    let plan = prepare_scanlines(bytes, &parsed, h, row_raw_bytes, limits)?;
    let mut pixels = try_alloc_filled(out_bytes / size_of::<f32>(), 0.0f32, limits.max_bytes)?;

    decode_scanlines(bytes, &parsed.info, w, h, &plan, limits.max_bytes, scratch, |y, line| {
        let row_dst = &mut pixels[y * w * 4..(y + 1) * w * 4];
        match mapping {
            ColorMapping::Rgba { r, g, b, a } => {
                for (x, px) in row_dst.chunks_exact_mut(4).enumerate() {
                    px[0] = r.map_or(0.0, |p| read_sample_f32(line, p, x));
                    px[1] = g.map_or(0.0, |p| read_sample_f32(line, p, x));
                    px[2] = b.map_or(0.0, |p| read_sample_f32(line, p, x));
                    px[3] = a.map_or(1.0, |p| read_sample_f32(line, p, x));
                }
            }
            ColorMapping::Luma { y: yp, a } => {
                for (x, px) in row_dst.chunks_exact_mut(4).enumerate() {
                    let luma = read_sample_f32(line, yp, x);
                    px[0] = luma;
                    px[1] = luma;
                    px[2] = luma;
                    px[3] = a.map_or(1.0, |p| read_sample_f32(line, p, x));
                }
            }
        }
    })?;

    Ok(DecodedExrF32 { info: parsed.info, width, height, pixels })
}

/// Decodes a single-part scanline OpenEXR image into interleaved IEEE 754 binary16 (`u16`) RGBA
/// samples sized to its `dataWindow`.
///
/// `HALF` channels are copied verbatim without loss; `FLOAT` and `UINT` channels are narrowed via
/// [`f32_to_f16`]. Missing `A` defaults to [`F16_ONE`] (`0x3C00`).
pub fn decode_rgba_f16(bytes: &[u8], limits: ExrLimits) -> Result<DecodedExrF16, ExrError> {
    let mut scratch = DecodeScratch::new();
    decode_rgba_f16_with_scratch(bytes, limits, &mut scratch)
}

/// Same as [`decode_rgba_f16`], reusing `scratch` buffers across calls.
pub fn decode_rgba_f16_with_scratch(
    bytes: &[u8],
    limits: ExrLimits,
    scratch: &mut DecodeScratch,
) -> Result<DecodedExrF16, ExrError> {
    let parsed = parse_header(bytes, limits)?;
    let width = parsed.info.width();
    let height = parsed.info.height();
    let out_bytes = limits.check_image_bytes(width, height, 4 * size_of::<u16>())?;
    let w = width as usize;
    let h = height as usize;
    let (mapping, row_raw_bytes, _) = build_channel_mapping(&parsed.info.channels, w)?;
    let plan = prepare_scanlines(bytes, &parsed, h, row_raw_bytes, limits)?;
    let mut pixels = try_alloc_filled(out_bytes / size_of::<u16>(), F16_ZERO, limits.max_bytes)?;

    decode_scanlines(bytes, &parsed.info, w, h, &plan, limits.max_bytes, scratch, |y, line| {
        let row_dst = &mut pixels[y * w * 4..(y + 1) * w * 4];
        match mapping {
            ColorMapping::Rgba { r, g, b, a } => {
                for (x, px) in row_dst.chunks_exact_mut(4).enumerate() {
                    px[0] = r.map_or(F16_ZERO, |p| read_sample_f16(line, p, x));
                    px[1] = g.map_or(F16_ZERO, |p| read_sample_f16(line, p, x));
                    px[2] = b.map_or(F16_ZERO, |p| read_sample_f16(line, p, x));
                    px[3] = a.map_or(F16_ONE, |p| read_sample_f16(line, p, x));
                }
            }
            ColorMapping::Luma { y: yp, a } => {
                for (x, px) in row_dst.chunks_exact_mut(4).enumerate() {
                    let luma = read_sample_f16(line, yp, x);
                    px[0] = luma;
                    px[1] = luma;
                    px[2] = luma;
                    px[3] = a.map_or(F16_ONE, |p| read_sample_f16(line, p, x));
                }
            }
        }
    })?;

    Ok(DecodedExrF16 { info: parsed.info, width, height, pixels })
}

/// Decodes a single-part scanline OpenEXR image into linear `f32` samples sized to its
/// `displayWindow` (`4` floats/pixel if `A` is present, `3` floats/pixel otherwise).
///
/// Pixels outside `dataWindow` remain `0.0`, and `dataWindow` pixels outside `displayWindow` are
/// clipped.
pub fn decode_display_f32(bytes: &[u8], limits: ExrLimits) -> Result<DecodedDisplayF32, ExrError> {
    let parsed = parse_header(bytes, limits)?;
    let data_w = parsed.info.width();
    let data_h = parsed.info.height();
    let disp_w = parsed.info.display_width();
    let disp_h = parsed.info.display_height();
    let (mapping, row_raw_bytes, has_alpha) =
        build_channel_mapping(&parsed.info.channels, data_w as usize)?;
    let comps = if has_alpha { 4usize } else { 3usize };
    let bpp = comps * size_of::<f32>();
    let _ = limits.check_image_bytes(data_w, data_h, bpp)?;
    let out_bytes = limits.check_image_bytes(disp_w, disp_h, bpp)?;
    let plan = prepare_scanlines(bytes, &parsed, data_h as usize, row_raw_bytes, limits)?;
    let mut pixels = try_alloc_filled(out_bytes / size_of::<f32>(), 0.0f32, limits.max_bytes)?;

    let dx_off =
        i64::from(parsed.info.data_window.x_min) - i64::from(parsed.info.display_window.x_min);
    let dy_off =
        i64::from(parsed.info.data_window.y_min) - i64::from(parsed.info.display_window.y_min);
    let dw_i64 = i64::from(disp_w);
    let dh_i64 = i64::from(disp_h);
    let x_start = (-dx_off).max(0).min(i64::from(data_w)) as usize;
    let x_end = (dw_i64 - dx_off).max(0).min(i64::from(data_w)) as usize;
    let disp_w_usize = disp_w as usize;

    let mut scratch = DecodeScratch::new();
    decode_scanlines(
        bytes,
        &parsed.info,
        data_w as usize,
        data_h as usize,
        &plan,
        limits.max_bytes,
        &mut scratch,
        |y, line| {
            let dy = (y as i64) + dy_off;
            if dy < 0 || dy >= dh_i64 || x_start >= x_end {
                return;
            }
            let row_base = (dy as usize) * disp_w_usize * comps;
            for x in x_start..x_end {
                let dx = ((x as i64) + dx_off) as usize;
                let dst = &mut pixels[row_base + dx * comps..row_base + (dx + 1) * comps];
                match mapping {
                    ColorMapping::Rgba { r, g, b, a } => {
                        dst[0] = r.map_or(0.0, |p| read_sample_f32(line, p, x));
                        dst[1] = g.map_or(0.0, |p| read_sample_f32(line, p, x));
                        dst[2] = b.map_or(0.0, |p| read_sample_f32(line, p, x));
                        if let Some(ap) = a {
                            dst[3] = read_sample_f32(line, ap, x);
                        }
                    }
                    ColorMapping::Luma { y: yp, a } => {
                        let luma = read_sample_f32(line, yp, x);
                        dst[0] = luma;
                        dst[1] = luma;
                        dst[2] = luma;
                        if let Some(ap) = a {
                            dst[3] = read_sample_f32(line, ap, x);
                        }
                    }
                }
            }
        },
    )?;

    Ok(DecodedDisplayF32 {
        info: parsed.info,
        width: disp_w,
        height: disp_h,
        has_alpha,
        pixels,
    })
}
