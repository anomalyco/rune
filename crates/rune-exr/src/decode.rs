//! OpenEXR v2 decoding entrypoints (single-part scanline, single-part `ONE_LEVEL` tiled, and
//! multipart flat files).

use alloc::vec::Vec;
use core::mem::size_of;

use crate::compress::{DecodeScratch, decompress_chunk};
use crate::error::{ExrError, ExrLimits, try_alloc_filled};
use crate::f16::{F16_ONE, F16_ZERO, f16_to_f32, f32_to_f16};
use crate::header::{ParsedHeader, parse_header};
use crate::tiled::{TiledPlan, decode_tiles, prepare_tiles};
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
pub(crate) struct ChannelPlan {
    byte_offset: usize,
    pixel_type: PixelType,
}

#[derive(Clone, Copy)]
pub(crate) enum ColorMapping {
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
    part_index: Option<i32>,
    row_raw_bytes: usize,
    data_start: usize,
    offset_table: &'a [u8],
}

enum PartPlan<'a> {
    Scanline(ScanlinePlan<'a>, ColorMapping),
    Tiled(TiledPlan<'a>),
}

pub(crate) fn build_channel_mapping(
    channels: &[Channel],
    row_width: usize,
) -> Result<(ColorMapping, usize, bool), ExrError> {
    let mut r = None;
    let mut g = None;
    let mut b = None;
    let mut a = None;
    let mut y = None;
    let mut row_bytes: u64 = 0;

    for ch in channels {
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
        let ch_bytes = (row_width as u64)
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

/// Returns `(selected_offset_table, data_start)` after validating that every part's offset table
/// fits inside `bytes`.
pub(crate) fn slice_offset_table<'a>(
    bytes: &'a [u8],
    parsed: &ParsedHeader,
) -> Result<(&'a [u8], usize), ExrError> {
    let before_bytes = parsed.chunks_before.checked_mul(8).ok_or(ExrError::UnexpectedEof)?;
    let table_start =
        parsed.tables_start.checked_add(before_bytes).ok_or(ExrError::UnexpectedEof)?;
    let table_bytes = parsed.chunk_count.checked_mul(8).ok_or(ExrError::UnexpectedEof)?;
    let table_end = table_start.checked_add(table_bytes).ok_or(ExrError::UnexpectedEof)?;
    let total_bytes = parsed.total_chunks.checked_mul(8).ok_or(ExrError::UnexpectedEof)?;
    let data_start = parsed.tables_start.checked_add(total_bytes).ok_or(ExrError::UnexpectedEof)?;
    if data_start > bytes.len() {
        return Err(ExrError::UnexpectedEof);
    }
    let offset_table = bytes.get(table_start..table_end).ok_or(ExrError::UnexpectedEof)?;
    Ok((offset_table, data_start))
}

/// Reads `chunk_idx`'s offset-table entry, checks that its header (including the optional
/// multipart index) starts at or after `data_start` and fits inside `bytes`, verifies
/// `part_index`, and returns `(fields_after_part, hdr_end)`.
pub(crate) fn read_chunk_header<'a>(
    bytes: &'a [u8],
    offset_table: &[u8],
    data_start: usize,
    part_index: Option<i32>,
    chunk_idx: usize,
    fields_size: usize,
) -> Result<(&'a [u8], usize), ExrError> {
    let hdr_size = if part_index.is_some() { fields_size + 4 } else { fields_size };
    let entry = &offset_table[chunk_idx * 8..chunk_idx * 8 + 8];
    let off_u64 = u64::from_le_bytes([
        entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6], entry[7],
    ]);
    let off = usize::try_from(off_u64).map_err(|_| ExrError::InvalidData)?;
    if off < data_start {
        return Err(ExrError::InvalidData);
    }
    let hdr_end = off.checked_add(hdr_size).ok_or(ExrError::UnexpectedEof)?;
    let chdr = bytes.get(off..hdr_end).ok_or(ExrError::UnexpectedEof)?;
    let fields = if let Some(expected_part) = part_index {
        let part_num = i32::from_le_bytes([chdr[0], chdr[1], chdr[2], chdr[3]]);
        if part_num != expected_part {
            return Err(ExrError::InvalidData);
        }
        &chdr[4..]
    } else {
        chdr
    };
    Ok((fields, hdr_end))
}

/// Validates a non-empty chunk's packed payload length against its uncompressed byte count.
pub(crate) fn validate_packed_len(
    compression: Compression,
    packed_len: usize,
    chunk_raw_bytes: usize,
) -> Result<(), ExrError> {
    if packed_len == 0 {
        return Err(match compression {
            Compression::None | Compression::Rle => ExrError::InvalidData,
            _ => ExrError::UnexpectedEof,
        });
    }
    if packed_len > chunk_raw_bytes
        || (matches!(compression, Compression::None) && packed_len != chunk_raw_bytes)
    {
        return Err(ExrError::InvalidData);
    }
    Ok(())
}

fn read_scanline_chunk<'a>(
    bytes: &'a [u8],
    info: &ExrInfo,
    data_h: usize,
    plan: &ScanlinePlan<'_>,
    chunk_idx: usize,
) -> Result<(usize, usize, usize, &'a [u8]), ExrError> {
    let (chdr, hdr_end) = read_chunk_header(
        bytes,
        plan.offset_table,
        plan.data_start,
        plan.part_index,
        chunk_idx,
        8,
    )?;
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
    validate_packed_len(info.compression, packed_len, chunk_raw_bytes)?;
    let payload_end = hdr_end.checked_add(packed_len).ok_or(ExrError::UnexpectedEof)?;
    let packed = bytes.get(hdr_end..payload_end).ok_or(ExrError::UnexpectedEof)?;
    Ok((first_row, lines_in_chunk, chunk_raw_bytes, packed))
}

/// Validates compression support, `chunkCount`, per-chunk byte budget, and every selected
/// offset-table entry and chunk header before any pixel output buffer is allocated.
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
    if num_chunks != parsed.chunk_count {
        return Err(ExrError::InvalidHeader);
    }

    let max_lines = lines_per_block.min(data_h);
    let max_chunk_bytes = (row_raw_bytes as u64)
        .checked_mul(max_lines as u64)
        .ok_or(ExrError::InvalidDimensions)?;
    if max_chunk_bytes > i32::MAX as u64 {
        return Err(ExrError::InvalidDimensions);
    }
    let _ = limits.check_bytes(max_chunk_bytes)?;

    let (offset_table, data_start) = slice_offset_table(bytes, parsed)?;
    let plan = ScanlinePlan {
        lines_per_block,
        num_chunks,
        part_index: parsed.part_index,
        row_raw_bytes,
        data_start,
        offset_table,
    };
    for chunk_idx in 0..plan.num_chunks {
        let _ = read_scanline_chunk(bytes, &parsed.info, data_h, &plan, chunk_idx)?;
    }
    Ok(plan)
}

fn prepare_part<'a>(
    bytes: &'a [u8],
    parsed: &ParsedHeader,
    data_w: usize,
    data_h: usize,
    mapping_and_row: Option<(ColorMapping, usize)>,
    limits: ExrLimits,
) -> Result<PartPlan<'a>, ExrError> {
    if let Some(tile) = parsed.tile {
        Ok(PartPlan::Tiled(prepare_tiles(bytes, parsed, tile, data_w, data_h, limits)?))
    } else {
        let (mapping, row_raw_bytes) = mapping_and_row.ok_or(ExrError::InvalidHeader)?;
        let plan = prepare_scanlines(bytes, parsed, data_h, row_raw_bytes, limits)?;
        Ok(PartPlan::Scanline(plan, mapping))
    }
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
        let (first_row, lines_in_chunk, chunk_raw_bytes, packed) =
            read_scanline_chunk(bytes, info, data_h, plan, chunk_idx)?;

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

fn decode_part(
    bytes: &[u8],
    info: &ExrInfo,
    data_w: usize,
    data_h: usize,
    plan: &PartPlan<'_>,
    max_bytes: usize,
    scratch: &mut DecodeScratch,
    mut on_span: impl FnMut(usize, usize, usize, ColorMapping, &[u8]),
) -> Result<(), ExrError> {
    match plan {
        PartPlan::Scanline(scan, mapping) => {
            let mapping = *mapping;
            decode_scanlines(bytes, info, data_w, data_h, scan, max_bytes, scratch, |y, line| {
                on_span(0, y, data_w, mapping, line);
            })
        }
        PartPlan::Tiled(tiled) => {
            decode_tiles(bytes, info, data_w, data_h, tiled, max_bytes, scratch, on_span)
        }
    }
}

/// Parses and validates an OpenEXR v2 header under `limits` without decoding pixel chunks.
///
/// Supports single-part scanline, single-part `ONE_LEVEL` tiled, and multipart flat files
/// (selecting the highest-ranked part: decodable compression before non-decodable, full `R`/`G`/`B`
/// before any partial `R`/`G`/`B` or `Y` luma channel, breaking ties by earliest part; alpha-only
/// and other parts without `R`/`G`/`B`/`Y` rank lowest and fall back to part 0 because pixel decode
/// requires at least one of `R`, `G`, `B`, or `Y`).
pub fn decode_info(bytes: &[u8], limits: ExrLimits) -> Result<ExrInfo, ExrError> {
    Ok(parse_header(bytes, limits)?.info)
}

/// Decodes an OpenEXR image into interleaved linear `f32` RGBA samples sized to its `dataWindow`.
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
    let map_w = if parsed.tile.is_some() { 1 } else { w };
    let (mapping, row_raw_bytes, _) = build_channel_mapping(&parsed.info.channels, map_w)?;
    let plan = prepare_part(
        bytes,
        &parsed,
        w,
        h,
        parsed.tile.is_none().then_some((mapping, row_raw_bytes)),
        limits,
    )?;
    let mut pixels = try_alloc_filled(out_bytes / size_of::<f32>(), 0.0f32, limits.max_bytes)?;

    decode_part(
        bytes,
        &parsed.info,
        w,
        h,
        &plan,
        limits.max_bytes,
        scratch,
        |x0, y, span_w, span_map, line| {
            let row_dst = &mut pixels[(y * w + x0) * 4..(y * w + x0 + span_w) * 4];
            match span_map {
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
        },
    )?;

    Ok(DecodedExrF32 { info: parsed.info, width, height, pixels })
}

/// Decodes an OpenEXR image into interleaved IEEE 754 binary16 (`u16`) RGBA samples sized to its
/// `dataWindow`.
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
    let map_w = if parsed.tile.is_some() { 1 } else { w };
    let (mapping, row_raw_bytes, _) = build_channel_mapping(&parsed.info.channels, map_w)?;
    let plan = prepare_part(
        bytes,
        &parsed,
        w,
        h,
        parsed.tile.is_none().then_some((mapping, row_raw_bytes)),
        limits,
    )?;
    let mut pixels = try_alloc_filled(out_bytes / size_of::<u16>(), F16_ZERO, limits.max_bytes)?;

    decode_part(
        bytes,
        &parsed.info,
        w,
        h,
        &plan,
        limits.max_bytes,
        scratch,
        |x0, y, span_w, span_map, line| {
            let row_dst = &mut pixels[(y * w + x0) * 4..(y * w + x0 + span_w) * 4];
            match span_map {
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
        },
    )?;

    Ok(DecodedExrF16 { info: parsed.info, width, height, pixels })
}

/// Decodes an OpenEXR image (single-part scanline, single-part `ONE_LEVEL` tiled, or the
/// highest-ranked part of a multipart flat file—preferring decodable compression, then full
/// `R`/`G`/`B`, then any `R`/`G`/`B` or `Y` luma channel, with first-match tie-breaking and part-0
/// fallback for parts without `R`/`G`/`B`/`Y`, including alpha-only parts) into linear `f32`
/// samples sized to its `displayWindow` (`4` floats/pixel if `A` is present, `3` floats/pixel
/// otherwise).
///
/// Pixels outside `dataWindow` remain `0.0`, and `dataWindow` pixels outside `displayWindow` are
/// clipped.
pub fn decode_display_f32(bytes: &[u8], limits: ExrLimits) -> Result<DecodedDisplayF32, ExrError> {
    let parsed = parse_header(bytes, limits)?;
    let data_w = parsed.info.width();
    let data_h = parsed.info.height();
    let disp_w = parsed.info.display_width();
    let disp_h = parsed.info.display_height();
    let map_w = if parsed.tile.is_some() { 1 } else { data_w as usize };
    let (mapping, row_raw_bytes, has_alpha) = build_channel_mapping(&parsed.info.channels, map_w)?;
    let comps = if has_alpha { 4usize } else { 3usize };
    let bpp = comps * size_of::<f32>();
    let _ = limits.check_image_bytes(data_w, data_h, bpp)?;
    let out_bytes = limits.check_image_bytes(disp_w, disp_h, bpp)?;
    let plan = prepare_part(
        bytes,
        &parsed,
        data_w as usize,
        data_h as usize,
        parsed.tile.is_none().then_some((mapping, row_raw_bytes)),
        limits,
    )?;
    let mut pixels = try_alloc_filled(out_bytes / size_of::<f32>(), 0.0f32, limits.max_bytes)?;

    let dx_off =
        i64::from(parsed.info.data_window.x_min) - i64::from(parsed.info.display_window.x_min);
    let dy_off =
        i64::from(parsed.info.data_window.y_min) - i64::from(parsed.info.display_window.y_min);
    let dw_i64 = i64::from(disp_w);
    let dh_i64 = i64::from(disp_h);
    let disp_w_usize = disp_w as usize;

    let mut scratch = DecodeScratch::new();
    decode_part(
        bytes,
        &parsed.info,
        data_w as usize,
        data_h as usize,
        &plan,
        limits.max_bytes,
        &mut scratch,
        |x0, y, span_w, span_map, line| {
            let dy = (y as i64) + dy_off;
            if dy < 0 || dy >= dh_i64 {
                return;
            }
            let span_dx_off = (x0 as i64) + dx_off;
            let lx_start = (-span_dx_off).max(0).min(span_w as i64) as usize;
            let lx_end = (dw_i64 - span_dx_off).max(0).min(span_w as i64) as usize;
            if lx_start >= lx_end {
                return;
            }
            let row_base = (dy as usize) * disp_w_usize * comps;
            for lx in lx_start..lx_end {
                let dx = ((lx as i64) + span_dx_off) as usize;
                let dst = &mut pixels[row_base + dx * comps..row_base + (dx + 1) * comps];
                match span_map {
                    ColorMapping::Rgba { r, g, b, a } => {
                        dst[0] = r.map_or(0.0, |p| read_sample_f32(line, p, lx));
                        dst[1] = g.map_or(0.0, |p| read_sample_f32(line, p, lx));
                        dst[2] = b.map_or(0.0, |p| read_sample_f32(line, p, lx));
                        if let Some(ap) = a {
                            dst[3] = read_sample_f32(line, ap, lx);
                        }
                    }
                    ColorMapping::Luma { y: yp, a } => {
                        let luma = read_sample_f32(line, yp, lx);
                        dst[0] = luma;
                        dst[1] = luma;
                        dst[2] = luma;
                        if let Some(ap) = a {
                            dst[3] = read_sample_f32(line, ap, lx);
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
