//! Single-pass PNG scanline expansion to RGBA8 (straight or premultiplied) and RGB8.

use alloc::vec::Vec;

use crate::{AlphaMode, CodecError, premultiply_channel};

use super::{BitDepth, ColorType, PngInfo, Transparency};

/// Precomputed 256-entry RGBA8 palette table (premultiplied upfront when requested).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PaletteLut {
    entries: [[u8; 4]; 256],
    len: usize,
}

impl PaletteLut {
    /// Builds a lookup table from `info.palette` and `info.trns` for `Indexed` PNGs.
    pub(crate) fn from_info(info: &PngInfo, alpha: AlphaMode) -> Result<Option<Self>, CodecError> {
        if info.color_type != ColorType::Indexed {
            return Ok(None);
        }
        let Some(palette) = info.palette.as_deref() else {
            return Err(CodecError::MissingData);
        };
        if palette.is_empty() || palette.len() > 256 {
            return Err(CodecError::InvalidPalette);
        }
        let alphas: &[u8] = match &info.trns {
            Some(Transparency::Indexed(a)) => a.as_slice(),
            None => &[],
            _ => return Err(CodecError::InvalidTransparency),
        };
        let mut entries = [[0u8; 4]; 256];
        for (i, &[r, g, b]) in palette.iter().enumerate() {
            let a = alphas.get(i).copied().unwrap_or(255);
            entries[i] = match alpha {
                AlphaMode::Straight => [r, g, b, a],
                AlphaMode::Premultiplied => premul_px(r, g, b, a),
            };
        }
        Ok(Some(Self { entries, len: palette.len() }))
    }

    #[inline]
    fn get(&self, idx: u8) -> Result<[u8; 4], CodecError> {
        let i = usize::from(idx);
        if i >= self.len {
            return Err(CodecError::InvalidPalette);
        }
        Ok(self.entries[i])
    }
}

/// Rounds a big-endian 16-bit PNG sample to 8 bits (`round(v * 255 / 65535)`).
#[inline]
pub(crate) const fn round_u16_to_u8(v: u16) -> u8 {
    ((v as u32 + 128) / 257) as u8
}

#[inline]
const fn premul_px(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
    if a == 0 {
        [0, 0, 0, 0]
    } else if a == 255 {
        [r, g, b, 255]
    } else {
        [premultiply_channel(r, a), premultiply_channel(g, a), premultiply_channel(b, a), a]
    }
}

/// Expands one unfiltered PNG scanline of `width` pixels directly into packed RGBA8 (`width * 4`
/// bytes), fusing `tRNS`, 16-to-8-bit rounding, and optional alpha premultiplication.
pub(crate) fn expand_row_rgba8(
    color_type: ColorType,
    bit_depth: BitDepth,
    trns: Option<&Transparency>,
    palette: Option<&PaletteLut>,
    width: usize,
    alpha: AlphaMode,
    src: &[u8],
    dst: &mut [u8],
) -> Result<(), CodecError> {
    let out = dst.chunks_exact_mut(4);
    let trns_gray = match trns {
        Some(&Transparency::Gray(g)) => Some(g),
        _ => None,
    };
    let trns_rgb = match trns {
        Some(&Transparency::Rgb(r, g, b)) => Some((r, g, b)),
        _ => None,
    };
    let premul = matches!(alpha, AlphaMode::Premultiplied);

    match (color_type, bit_depth) {
        (ColorType::Grayscale, BitDepth::One) => {
            for (x, px) in out.take(width).enumerate() {
                let raw = (src[x >> 3] >> (7 - (x & 7))) & 1;
                let g = raw * 255;
                px.copy_from_slice(&gray_trns_px(g, u16::from(raw), trns_gray, premul));
            }
        }
        (ColorType::Grayscale, BitDepth::Two) => {
            for (x, px) in out.take(width).enumerate() {
                let raw = (src[x >> 2] >> (6 - 2 * (x & 3))) & 3;
                let g = raw * 85;
                px.copy_from_slice(&gray_trns_px(g, u16::from(raw), trns_gray, premul));
            }
        }
        (ColorType::Grayscale, BitDepth::Four) => {
            for (x, px) in out.take(width).enumerate() {
                let raw = (src[x >> 1] >> (4 - 4 * (x & 1))) & 15;
                let g = raw * 17;
                px.copy_from_slice(&gray_trns_px(g, u16::from(raw), trns_gray, premul));
            }
        }
        (ColorType::Grayscale, BitDepth::Eight) => {
            for (&g, px) in src.iter().zip(out.take(width)) {
                px.copy_from_slice(&gray_trns_px(g, u16::from(g), trns_gray, premul));
            }
        }
        (ColorType::Grayscale, BitDepth::Sixteen) => {
            for (s, px) in src.chunks_exact(2).zip(out.take(width)) {
                let raw = u16::from_be_bytes([s[0], s[1]]);
                let g = round_u16_to_u8(raw);
                px.copy_from_slice(&gray_trns_px(g, raw, trns_gray, premul));
            }
        }
        (ColorType::Rgb, BitDepth::Eight) => {
            if let Some((tr, tg, tb)) = trns_rgb {
                for (s, px) in src.chunks_exact(3).zip(out.take(width)) {
                    let is_trans =
                        u16::from(s[0]) == tr && u16::from(s[1]) == tg && u16::from(s[2]) == tb;
                    let a = if is_trans { 0 } else { 255 };
                    px.copy_from_slice(&if premul && is_trans {
                        [0, 0, 0, 0]
                    } else {
                        [s[0], s[1], s[2], a]
                    });
                }
            } else {
                for (s, px) in src.chunks_exact(3).zip(out.take(width)) {
                    px[0] = s[0];
                    px[1] = s[1];
                    px[2] = s[2];
                    px[3] = 255;
                }
            }
        }
        (ColorType::Rgb, BitDepth::Sixteen) => {
            for (s, px) in src.chunks_exact(6).zip(out.take(width)) {
                let rr = u16::from_be_bytes([s[0], s[1]]);
                let rg = u16::from_be_bytes([s[2], s[3]]);
                let rb = u16::from_be_bytes([s[4], s[5]]);
                let is_trans = trns_rgb == Some((rr, rg, rb));
                if premul && is_trans {
                    px.copy_from_slice(&[0, 0, 0, 0]);
                } else {
                    px[0] = round_u16_to_u8(rr);
                    px[1] = round_u16_to_u8(rg);
                    px[2] = round_u16_to_u8(rb);
                    px[3] = if is_trans { 0 } else { 255 };
                }
            }
        }
        (ColorType::Indexed, BitDepth::One) => {
            let lut = palette.ok_or(CodecError::MissingData)?;
            for (x, px) in out.take(width).enumerate() {
                let idx = (src[x >> 3] >> (7 - (x & 7))) & 1;
                px.copy_from_slice(&lut.get(idx)?);
            }
        }
        (ColorType::Indexed, BitDepth::Two) => {
            let lut = palette.ok_or(CodecError::MissingData)?;
            for (x, px) in out.take(width).enumerate() {
                let idx = (src[x >> 2] >> (6 - 2 * (x & 3))) & 3;
                px.copy_from_slice(&lut.get(idx)?);
            }
        }
        (ColorType::Indexed, BitDepth::Four) => {
            let lut = palette.ok_or(CodecError::MissingData)?;
            for (x, px) in out.take(width).enumerate() {
                let idx = (src[x >> 1] >> (4 - 4 * (x & 1))) & 15;
                px.copy_from_slice(&lut.get(idx)?);
            }
        }
        (ColorType::Indexed, BitDepth::Eight) => {
            let lut = palette.ok_or(CodecError::MissingData)?;
            for (&idx, px) in src.iter().zip(out.take(width)) {
                px.copy_from_slice(&lut.get(idx)?);
            }
        }
        (ColorType::GrayscaleAlpha, BitDepth::Eight) => {
            for (s, px) in src.chunks_exact(2).zip(out.take(width)) {
                let (g, a) = (s[0], s[1]);
                let c = if premul { premultiply_channel(g, a) } else { g };
                px.copy_from_slice(&[c, c, c, a]);
            }
        }
        (ColorType::GrayscaleAlpha, BitDepth::Sixteen) => {
            for (s, px) in src.chunks_exact(4).zip(out.take(width)) {
                let g = round_u16_to_u8(u16::from_be_bytes([s[0], s[1]]));
                let a = round_u16_to_u8(u16::from_be_bytes([s[2], s[3]]));
                let c = if premul { premultiply_channel(g, a) } else { g };
                px.copy_from_slice(&[c, c, c, a]);
            }
        }
        (ColorType::Rgba, BitDepth::Eight) => {
            if premul {
                for (s, px) in src.chunks_exact(4).zip(out.take(width)) {
                    px.copy_from_slice(&premul_px(s[0], s[1], s[2], s[3]));
                }
            } else {
                dst[..width * 4].copy_from_slice(&src[..width * 4]);
            }
        }
        (ColorType::Rgba, BitDepth::Sixteen) => {
            for (s, px) in src.chunks_exact(8).zip(out.take(width)) {
                let r = round_u16_to_u8(u16::from_be_bytes([s[0], s[1]]));
                let g = round_u16_to_u8(u16::from_be_bytes([s[2], s[3]]));
                let b = round_u16_to_u8(u16::from_be_bytes([s[4], s[5]]));
                let a = round_u16_to_u8(u16::from_be_bytes([s[6], s[7]]));
                px.copy_from_slice(&if premul { premul_px(r, g, b, a) } else { [r, g, b, a] });
            }
        }
        _ => return Err(CodecError::UnsupportedFormat),
    }
    Ok(())
}

#[inline]
const fn gray_trns_px(g: u8, raw: u16, trns_gray: Option<u16>, premul: bool) -> [u8; 4] {
    if let Some(tg) = trns_gray {
        if raw == tg {
            return if premul { [0, 0, 0, 0] } else { [g, g, g, 0] };
        }
    }
    [g, g, g, 255]
}

/// Expands one unfiltered scanline of an opaque PNG into packed RGB8 (`width * 3` bytes).
pub(crate) fn expand_row_rgb8(
    color_type: ColorType,
    bit_depth: BitDepth,
    palette: Option<&PaletteLut>,
    width: usize,
    src: &[u8],
    dst: &mut [u8],
) -> Result<(), CodecError> {
    let out = dst.chunks_exact_mut(3);
    match (color_type, bit_depth) {
        (ColorType::Rgb, BitDepth::Eight) => {
            dst[..width * 3].copy_from_slice(&src[..width * 3]);
        }
        (ColorType::Rgb, BitDepth::Sixteen) => {
            for (s, px) in src.chunks_exact(6).zip(out.take(width)) {
                px[0] = round_u16_to_u8(u16::from_be_bytes([s[0], s[1]]));
                px[1] = round_u16_to_u8(u16::from_be_bytes([s[2], s[3]]));
                px[2] = round_u16_to_u8(u16::from_be_bytes([s[4], s[5]]));
            }
        }
        (ColorType::Grayscale, BitDepth::One) => {
            for (x, px) in out.take(width).enumerate() {
                let g = ((src[x >> 3] >> (7 - (x & 7))) & 1) * 255;
                px.copy_from_slice(&[g, g, g]);
            }
        }
        (ColorType::Grayscale, BitDepth::Two) => {
            for (x, px) in out.take(width).enumerate() {
                let g = ((src[x >> 2] >> (6 - 2 * (x & 3))) & 3) * 85;
                px.copy_from_slice(&[g, g, g]);
            }
        }
        (ColorType::Grayscale, BitDepth::Four) => {
            for (x, px) in out.take(width).enumerate() {
                let g = ((src[x >> 1] >> (4 - 4 * (x & 1))) & 15) * 17;
                px.copy_from_slice(&[g, g, g]);
            }
        }
        (ColorType::Grayscale, BitDepth::Eight) => {
            for (&g, px) in src.iter().zip(out.take(width)) {
                px.copy_from_slice(&[g, g, g]);
            }
        }
        (ColorType::Grayscale, BitDepth::Sixteen) => {
            for (s, px) in src.chunks_exact(2).zip(out.take(width)) {
                let g = round_u16_to_u8(u16::from_be_bytes([s[0], s[1]]));
                px.copy_from_slice(&[g, g, g]);
            }
        }
        (ColorType::Indexed, depth) => {
            let lut = palette.ok_or(CodecError::MissingData)?;
            for (x, px) in out.take(width).enumerate() {
                let idx = match depth {
                    BitDepth::One => (src[x >> 3] >> (7 - (x & 7))) & 1,
                    BitDepth::Two => (src[x >> 2] >> (6 - 2 * (x & 3))) & 3,
                    BitDepth::Four => (src[x >> 1] >> (4 - 4 * (x & 1))) & 15,
                    BitDepth::Eight => src[x],
                    BitDepth::Sixteen => return Err(CodecError::UnsupportedFormat),
                };
                let c = lut.get(idx)?;
                px.copy_from_slice(&[c[0], c[1], c[2]]);
            }
        }
        _ => return Err(CodecError::UnsupportedFormat),
    }
    Ok(())
}

/// Tile width (in pixels) used by the generic appending expanders.
///
/// Must stay a multiple of 8 so sub-byte (`1`/`2`/`4`-bit) scanline slices begin on whole bytes.
const EXPAND_TILE_PX: usize = 256;

/// Appends one expanded RGBA8 scanline (`width * 4` bytes) to `dst` without requiring the caller
/// to pre-zero `dst` first.
///
/// Callers that reserve the full frame via `try_alloc_vec` avoid a multi-megabyte `memset(0)`
/// before expansion and never reallocate while appending rows.
pub(crate) fn expand_row_rgba8_into(
    color_type: ColorType,
    bit_depth: BitDepth,
    trns: Option<&Transparency>,
    palette: Option<&PaletteLut>,
    width: usize,
    alpha: AlphaMode,
    src: &[u8],
    dst: &mut Vec<u8>,
) -> Result<(), CodecError> {
    match (color_type, bit_depth) {
        (ColorType::Rgb, BitDepth::Eight) if trns.is_none() => {
            let (chunks, rem) = src[..width * 3].as_chunks::<192>();
            let mut tile = [[0u8; 4]; 64];
            for chunk in chunks {
                let (pixels, _) = chunk.as_chunks::<3>();
                for (s, d) in pixels.iter().zip(&mut tile) {
                    *d = [s[0], s[1], s[2], 255];
                }
                dst.extend_from_slice(tile.as_flattened());
            }
            if !rem.is_empty() {
                let (pixels, _) = rem.as_chunks::<3>();
                for (s, d) in pixels.iter().zip(&mut tile) {
                    *d = [s[0], s[1], s[2], 255];
                }
                dst.extend_from_slice(tile[..pixels.len()].as_flattened());
            }
            return Ok(());
        }
        (ColorType::Grayscale, BitDepth::Eight) if trns.is_none() => {
            let (chunks, rem) = src[..width].as_chunks::<64>();
            let mut tile = [[0u8; 4]; 64];
            for chunk in chunks {
                for (&g, d) in chunk.iter().zip(&mut tile) {
                    *d = [g, g, g, 255];
                }
                dst.extend_from_slice(tile.as_flattened());
            }
            if !rem.is_empty() {
                for (&g, d) in rem.iter().zip(&mut tile) {
                    *d = [g, g, g, 255];
                }
                dst.extend_from_slice(tile[..rem.len()].as_flattened());
            }
            return Ok(());
        }
        (ColorType::Indexed, BitDepth::Eight) => {
            let lut = palette.ok_or(CodecError::MissingData)?;
            let (chunks, rem) = src[..width].as_chunks::<64>();
            let mut tile = [[0u8; 4]; 64];
            for chunk in chunks {
                for (&idx, d) in chunk.iter().zip(&mut tile) {
                    *d = lut.get(idx)?;
                }
                dst.extend_from_slice(tile.as_flattened());
            }
            if !rem.is_empty() {
                for (&idx, d) in rem.iter().zip(&mut tile) {
                    *d = lut.get(idx)?;
                }
                dst.extend_from_slice(tile[..rem.len()].as_flattened());
            }
            return Ok(());
        }
        _ => {}
    }

    if !color_type.valid_bit_depth(bit_depth) {
        return Err(CodecError::UnsupportedFormat);
    }
    let bpp_bits = color_type.channels() * usize::from(bit_depth.bits());
    let mut tile = [0u8; EXPAND_TILE_PX * 4];
    let mut x = 0usize;
    while x < width {
        let take = (width - x).min(EXPAND_TILE_PX);
        let src_off = (x >> 3) * bpp_bits;
        let src_len = (take * bpp_bits).div_ceil(8);
        let out_bytes = take * 4;
        expand_row_rgba8(
            color_type,
            bit_depth,
            trns,
            palette,
            take,
            alpha,
            &src[src_off..src_off + src_len],
            &mut tile[..out_bytes],
        )?;
        dst.extend_from_slice(&tile[..out_bytes]);
        x += take;
    }
    Ok(())
}

/// Appends one expanded RGB8 scanline (`width * 3` bytes) of an opaque PNG to `dst` without
/// requiring the caller to pre-zero `dst` first.
pub(crate) fn expand_row_rgb8_into(
    color_type: ColorType,
    bit_depth: BitDepth,
    palette: Option<&PaletteLut>,
    width: usize,
    src: &[u8],
    dst: &mut Vec<u8>,
) -> Result<(), CodecError> {
    match (color_type, bit_depth) {
        (ColorType::Grayscale, BitDepth::Eight) => {
            let (chunks, rem) = src[..width].as_chunks::<64>();
            let mut tile = [[0u8; 3]; 64];
            for chunk in chunks {
                for (&g, d) in chunk.iter().zip(&mut tile) {
                    *d = [g, g, g];
                }
                dst.extend_from_slice(tile.as_flattened());
            }
            if !rem.is_empty() {
                for (&g, d) in rem.iter().zip(&mut tile) {
                    *d = [g, g, g];
                }
                dst.extend_from_slice(tile[..rem.len()].as_flattened());
            }
            return Ok(());
        }
        (ColorType::Indexed, BitDepth::Eight) => {
            let lut = palette.ok_or(CodecError::MissingData)?;
            let (chunks, rem) = src[..width].as_chunks::<64>();
            let mut tile = [[0u8; 3]; 64];
            for chunk in chunks {
                for (&idx, d) in chunk.iter().zip(&mut tile) {
                    let c = lut.get(idx)?;
                    *d = [c[0], c[1], c[2]];
                }
                dst.extend_from_slice(tile.as_flattened());
            }
            if !rem.is_empty() {
                for (&idx, d) in rem.iter().zip(&mut tile) {
                    let c = lut.get(idx)?;
                    *d = [c[0], c[1], c[2]];
                }
                dst.extend_from_slice(tile[..rem.len()].as_flattened());
            }
            return Ok(());
        }
        _ => {}
    }

    if !color_type.valid_bit_depth(bit_depth) || color_type.has_alpha() {
        return Err(CodecError::UnsupportedFormat);
    }
    let bpp_bits = color_type.channels() * usize::from(bit_depth.bits());
    let mut tile = [0u8; EXPAND_TILE_PX * 3];
    let mut x = 0usize;
    while x < width {
        let take = (width - x).min(EXPAND_TILE_PX);
        let src_off = (x >> 3) * bpp_bits;
        let src_len = (take * bpp_bits).div_ceil(8);
        let out_bytes = take * 3;
        expand_row_rgb8(
            color_type,
            bit_depth,
            palette,
            take,
            &src[src_off..src_off + src_len],
            &mut tile[..out_bytes],
        )?;
        dst.extend_from_slice(&tile[..out_bytes]);
        x += take;
    }
    Ok(())
}
