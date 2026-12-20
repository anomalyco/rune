//! Single-resolution (`ONE_LEVEL`) tiled OpenEXR v2 descriptor parsing and tile-chunk decoding.

use crate::compress::{ChunkLayout, DecodeScratch, decompress_chunk};
use crate::decode::{
    ColorMapping, build_channel_mapping, read_chunk_header, slice_offset_table, validate_packed_len,
};
use crate::error::{ExrError, ExrLimits, try_alloc_filled};
use crate::header::ParsedHeader;
use crate::types::{Compression, ExrInfo};

/// OpenEXR `LevelMode::ONE_LEVEL` discriminant (low 4 bits of `tiledesc.mode`).
const LEVEL_MODE_ONE: u8 = 0;
/// OpenEXR `LevelMode::MIPMAP_LEVELS` discriminant.
const LEVEL_MODE_MIPMAP: u8 = 1;
/// OpenEXR `LevelMode::RIPMAP_LEVELS` discriminant.
const LEVEL_MODE_RIPMAP: u8 = 2;

/// Validated `tiles` (`tiledesc`) attribute for a single-resolution (`ONE_LEVEL`) tiled part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TileDesc {
    pub(crate) x_size: u32,
    pub(crate) y_size: u32,
}

impl TileDesc {
    /// Returns `(num_tiles_x, num_tiles_y, total_tiles)` for a `data_w × data_h` `dataWindow`.
    #[inline]
    pub(crate) fn grid(self, data_w: u32, data_h: u32) -> Result<(usize, usize, usize), ExrError> {
        let nx = usize::try_from(data_w.div_ceil(self.x_size))
            .map_err(|_| ExrError::InvalidDimensions)?;
        let ny = usize::try_from(data_h.div_ceil(self.y_size))
            .map_err(|_| ExrError::InvalidDimensions)?;
        let total = nx.checked_mul(ny).ok_or(ExrError::InvalidDimensions)?;
        Ok((nx, ny, total))
    }
}

/// Parses a 9-byte OpenEXR `tiledesc` attribute (`u32 x_size`, `u32 y_size`, `u8 mode`).
///
/// Rejects multi-resolution `MIPMAP_LEVELS` and `RIPMAP_LEVELS` with [`ExrError::UnsupportedTiled`]
/// and malformed lengths, zero tile dimensions, or unknown mode bits with
/// [`ExrError::InvalidHeader`].
pub(crate) fn parse_tiledesc(val: &[u8]) -> Result<TileDesc, ExrError> {
    if val.len() != 9 {
        return Err(ExrError::InvalidHeader);
    }
    let x_size = u32::from_le_bytes([val[0], val[1], val[2], val[3]]);
    let y_size = u32::from_le_bytes([val[4], val[5], val[6], val[7]]);
    if x_size == 0 || y_size == 0 {
        return Err(ExrError::InvalidHeader);
    }
    let mode = val[8];
    let level_mode = mode & 0x0F;
    let rounding_mode = mode >> 4;
    if rounding_mode > 1 {
        return Err(ExrError::InvalidHeader);
    }
    match level_mode {
        LEVEL_MODE_ONE => Ok(TileDesc { x_size, y_size }),
        LEVEL_MODE_MIPMAP | LEVEL_MODE_RIPMAP => Err(ExrError::UnsupportedTiled),
        _ => Err(ExrError::InvalidHeader),
    }
}

/// Validated geometry and offset-table slice for decoding a `ONE_LEVEL` tiled part.
pub(crate) struct TiledPlan<'a> {
    tile_w: usize,
    tile_h: usize,
    num_tiles_x: usize,
    num_tiles_y: usize,
    num_chunks: usize,
    part_index: Option<i32>,
    bytes_per_pixel: usize,
    data_start: usize,
    offset_table: &'a [u8],
}

struct TileChunk<'a> {
    x0: usize,
    y0: usize,
    tw: usize,
    th: usize,
    tile_row_bytes: usize,
    chunk_raw_bytes: usize,
    packed: &'a [u8],
}

fn read_tile_chunk<'a>(
    bytes: &'a [u8],
    compression: Compression,
    data_w: usize,
    data_h: usize,
    plan: &TiledPlan<'_>,
    chunk_idx: usize,
    seen: Option<&mut [u8]>,
) -> Result<TileChunk<'a>, ExrError> {
    let (chdr, hdr_end) = read_chunk_header(
        bytes,
        plan.offset_table,
        plan.data_start,
        plan.part_index,
        chunk_idx,
        20,
    )?;
    let tile_x = i32::from_le_bytes([chdr[0], chdr[1], chdr[2], chdr[3]]);
    let tile_y = i32::from_le_bytes([chdr[4], chdr[5], chdr[6], chdr[7]]);
    let level_x = i32::from_le_bytes([chdr[8], chdr[9], chdr[10], chdr[11]]);
    let level_y = i32::from_le_bytes([chdr[12], chdr[13], chdr[14], chdr[15]]);
    let packed_i32 = i32::from_le_bytes([chdr[16], chdr[17], chdr[18], chdr[19]]);
    if level_x != 0 || level_y != 0 {
        return Err(ExrError::InvalidData);
    }
    let tx = usize::try_from(tile_x).map_err(|_| ExrError::InvalidData)?;
    let ty = usize::try_from(tile_y).map_err(|_| ExrError::InvalidData)?;
    if tx >= plan.num_tiles_x || ty >= plan.num_tiles_y {
        return Err(ExrError::InvalidData);
    }
    let packed_len = usize::try_from(packed_i32).map_err(|_| ExrError::InvalidData)?;

    if let Some(seen) = seen {
        let slot = ty * plan.num_tiles_x + tx;
        let bit = 1u8 << (slot & 7);
        if (seen[slot >> 3] & bit) != 0 {
            return Err(ExrError::InvalidData);
        }
        seen[slot >> 3] |= bit;
    }

    let x0 = tx * plan.tile_w;
    let y0 = ty * plan.tile_h;
    let tw = plan.tile_w.min(data_w - x0);
    let th = plan.tile_h.min(data_h - y0);
    let tile_row_bytes = tw * plan.bytes_per_pixel;
    let chunk_raw_bytes = tile_row_bytes * th;
    validate_packed_len(compression, packed_len, chunk_raw_bytes)?;
    let payload_end = hdr_end.checked_add(packed_len).ok_or(ExrError::UnexpectedEof)?;
    let packed = bytes.get(hdr_end..payload_end).ok_or(ExrError::UnexpectedEof)?;
    Ok(TileChunk { x0, y0, tw, th, tile_row_bytes, chunk_raw_bytes, packed })
}

/// Validates compression support, maximum tile chunk byte budget, offset-table bounds, and every
/// tile chunk's header, uniqueness, and payload bounds before allocating pixel output storage.
pub(crate) fn prepare_tiles<'a>(
    bytes: &'a [u8],
    parsed: &ParsedHeader,
    tile: TileDesc,
    data_w: usize,
    data_h: usize,
    limits: ExrLimits,
) -> Result<TiledPlan<'a>, ExrError> {
    let compression = parsed.info.compression;
    if !matches!(
        compression,
        Compression::None | Compression::Rle | Compression::Zips | Compression::Zip | Compression::Piz
    ) {
        return Err(ExrError::UnsupportedCompression(compression.to_byte()));
    }
    let tile_w = usize::try_from(tile.x_size).map_err(|_| ExrError::InvalidDimensions)?;
    let tile_h = usize::try_from(tile.y_size).map_err(|_| ExrError::InvalidDimensions)?;
    let (num_tiles_x, num_tiles_y, num_chunks) = tile.grid(data_w as u32, data_h as u32)?;
    if num_chunks != parsed.chunk_count {
        return Err(ExrError::InvalidHeader);
    }

    let mut bpp: u64 = 0;
    for ch in &parsed.info.channels {
        bpp = bpp
            .checked_add(ch.pixel_type.byte_size() as u64)
            .ok_or(ExrError::InvalidDimensions)?;
    }
    let bytes_per_pixel = usize::try_from(bpp).map_err(|_| ExrError::InvalidDimensions)?;
    let max_tw = tile_w.min(data_w);
    let max_th = tile_h.min(data_h);
    let max_chunk_bytes = (max_tw as u64)
        .checked_mul(max_th as u64)
        .and_then(|n| n.checked_mul(bpp))
        .ok_or(ExrError::InvalidDimensions)?;
    if max_chunk_bytes > i32::MAX as u64 {
        return Err(ExrError::InvalidDimensions);
    }
    let _ = limits.check_bytes(max_chunk_bytes)?;

    let (offset_table, data_start) = slice_offset_table(bytes, parsed)?;
    let plan = TiledPlan {
        tile_w,
        tile_h,
        num_tiles_x,
        num_tiles_y,
        num_chunks,
        part_index: parsed.part_index,
        bytes_per_pixel,
        data_start,
        offset_table,
    };
    let mut seen = try_alloc_filled(plan.num_chunks.div_ceil(8), 0u8, limits.max_bytes)?;
    for chunk_idx in 0..plan.num_chunks {
        let _ = read_tile_chunk(
            bytes,
            compression,
            data_w,
            data_h,
            &plan,
            chunk_idx,
            Some(seen.as_mut_slice()),
        )?;
    }
    Ok(plan)
}

/// Decodes every level-0 `(tile_x, tile_y, 0, 0)` chunk in `plan`, invoking
/// `on_span(x0, y, span_w, mapping, row_bytes)` for each decompressed tile scanline.
pub(crate) fn decode_tiles(
    bytes: &[u8],
    info: &ExrInfo,
    plan: &TiledPlan<'_>,
    max_bytes: usize,
    scratch: &mut DecodeScratch,
    mut on_span: impl FnMut(usize, usize, usize, ColorMapping, &[u8]),
) -> Result<(), ExrError> {
    let data_w = info.width() as usize;
    let data_h = info.height() as usize;
    let max_tw = plan.tile_w.min(data_w);
    let (full_mapping, _, _) = build_channel_mapping(&info.channels, max_tw)?;
    let edge_tw = data_w % plan.tile_w;
    let edge_mapping = if edge_tw > 0 && edge_tw != max_tw {
        Some(build_channel_mapping(&info.channels, edge_tw)?.0)
    } else {
        None
    };

    for chunk_idx in 0..plan.num_chunks {
        let chunk =
            read_tile_chunk(bytes, info.compression, data_w, data_h, plan, chunk_idx, None)?;

        let raw = decompress_chunk(
            info.compression,
            chunk.packed,
            ChunkLayout { expected_len: chunk.chunk_raw_bytes, width: chunk.tw, lines: chunk.th },
            &info.channels,
            max_bytes,
            scratch,
        )?;

        let mapping = if chunk.tw == max_tw {
            full_mapping
        } else {
            edge_mapping.ok_or(ExrError::InvalidData)?
        };
        for rel_y in 0..chunk.th {
            let start = rel_y * chunk.tile_row_bytes;
            on_span(
                chunk.x0,
                chunk.y0 + rel_y,
                chunk.tw,
                mapping,
                &raw[start..start + chunk.tile_row_bytes],
            );
        }
    }
    Ok(())
}
