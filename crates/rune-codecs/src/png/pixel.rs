//! Single-pass PNG scanline expansion to RGBA8 (straight or premultiplied) and RGB8.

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
}

/// Rejects any active MSB-first palette index `>= len` in `src[..ceil(width * depth / 8)]`,
/// ignoring trailing padding bits on the final byte when `width` is not byte-aligned.
#[inline]
fn validate_indexed_row(
    depth: BitDepth,
    len: usize,
    width: usize,
    src: &[u8],
) -> Result<(), CodecError> {
    if len >= (1usize << depth.bits()) {
        return Ok(());
    }
    let lim = len as u8;
    let valid = match depth {
        BitDepth::One => {
            let full = width >> 3;
            let rem = width & 7;
            src[..full].iter().all(|&b| b == 0) && (rem == 0 || (src[full] >> (8 - rem)) == 0)
        }
        BitDepth::Two => {
            let full = width >> 2;
            let rem = width & 3;
            src[..full].iter().all(|&b| {
                (b >> 6) < lim && ((b >> 4) & 3) < lim && ((b >> 2) & 3) < lim && (b & 3) < lim
            }) && (0..rem).all(|k| ((src[full] >> (6 - 2 * k)) & 3) < lim)
        }
        BitDepth::Four => {
            let full = width >> 1;
            let rem = width & 1;
            src[..full].iter().all(|&b| (b >> 4) < lim && (b & 15) < lim)
                && (rem == 0 || (src[full] >> 4) < lim)
        }
        BitDepth::Eight => src[..width].iter().all(|&idx| idx < lim),
        BitDepth::Sixteen => return Err(CodecError::UnsupportedFormat),
    };
    if valid { Ok(()) } else { Err(CodecError::InvalidPalette) }
}

/// Unpacks validated MSB-first 1/2/4-bit indices one byte at a time through a 16-entry RGBA8
/// table, writing the first `N` channels (`3` for RGB8, `4` for RGBA8) per pixel.
#[inline]
fn expand_subbyte_lut<const N: usize>(
    depth: BitDepth,
    table: &[[u8; 4]; 16],
    width: usize,
    src: &[u8],
    dst: &mut [u8],
) {
    match depth {
        BitDepth::One => {
            let full = width >> 3;
            let rem = width & 7;
            let (head, tail) = dst[..width * N].split_at_mut(full * 8 * N);
            for (&b, block) in src[..full].iter().zip(head.chunks_exact_mut(8 * N)) {
                let row = [
                    table[((b >> 7) & 1) as usize],
                    table[((b >> 6) & 1) as usize],
                    table[((b >> 5) & 1) as usize],
                    table[((b >> 4) & 1) as usize],
                    table[((b >> 3) & 1) as usize],
                    table[((b >> 2) & 1) as usize],
                    table[((b >> 1) & 1) as usize],
                    table[(b & 1) as usize],
                ];
                for (px, c) in block.chunks_exact_mut(N).zip(row) {
                    px.copy_from_slice(&c[..N]);
                }
            }
            if rem > 0 {
                let b = src[full];
                for (k, px) in tail.chunks_exact_mut(N).enumerate() {
                    px.copy_from_slice(&table[((b >> (7 - k)) & 1) as usize][..N]);
                }
            }
        }
        BitDepth::Two => {
            let full = width >> 2;
            let rem = width & 3;
            let (head, tail) = dst[..width * N].split_at_mut(full * 4 * N);
            for (&b, block) in src[..full].iter().zip(head.chunks_exact_mut(4 * N)) {
                let row = [
                    table[(b >> 6) as usize],
                    table[((b >> 4) & 3) as usize],
                    table[((b >> 2) & 3) as usize],
                    table[(b & 3) as usize],
                ];
                for (px, c) in block.chunks_exact_mut(N).zip(row) {
                    px.copy_from_slice(&c[..N]);
                }
            }
            if rem > 0 {
                let b = src[full];
                for (k, px) in tail.chunks_exact_mut(N).enumerate() {
                    px.copy_from_slice(&table[((b >> (6 - 2 * k)) & 3) as usize][..N]);
                }
            }
        }
        BitDepth::Four => {
            let full = width >> 1;
            let rem = width & 1;
            let (head, tail) = dst[..width * N].split_at_mut(full * 2 * N);
            for (&b, block) in src[..full].iter().zip(head.chunks_exact_mut(2 * N)) {
                let row = [table[(b >> 4) as usize], table[(b & 15) as usize]];
                for (px, c) in block.chunks_exact_mut(N).zip(row) {
                    px.copy_from_slice(&c[..N]);
                }
            }
            if rem > 0 {
                tail.copy_from_slice(&table[(src[full] >> 4) as usize][..N]);
            }
        }
        BitDepth::Eight | BitDepth::Sixteen => unreachable!("sub-byte bit depth required"),
    }
}

#[inline]
fn expand_gray_subbyte<const N: usize>(
    depth: BitDepth,
    trns_gray: Option<u16>,
    premul: bool,
    width: usize,
    src: &[u8],
    dst: &mut [u8],
) {
    let scale: u8 = match depth {
        BitDepth::One => 255,
        BitDepth::Two => 85,
        BitDepth::Four => 17,
        BitDepth::Eight | BitDepth::Sixteen => unreachable!("sub-byte bit depth required"),
    };
    let count = 1usize << depth.bits();
    let mut table = [[0u8; 4]; 16];
    for (i, slot) in table[..count].iter_mut().enumerate() {
        *slot = gray_trns_px((i as u8) * scale, i as u16, trns_gray, premul);
    }
    expand_subbyte_lut::<N>(depth, &table, width, src, dst);
}

#[inline]
fn expand_indexed_row<const N: usize>(
    depth: BitDepth,
    lut: &PaletteLut,
    width: usize,
    src: &[u8],
    dst: &mut [u8],
) -> Result<(), CodecError> {
    validate_indexed_row(depth, lut.len, width, src)?;
    match depth {
        BitDepth::One | BitDepth::Two | BitDepth::Four => {
            let sub = lut.entries.first_chunk::<16>().expect("palette holds 256 entries");
            expand_subbyte_lut::<N>(depth, sub, width, src, dst);
        }
        BitDepth::Eight => {
            if N == 4 {
                expand_indexed8_rgba8(&lut.entries, &src[..width], &mut dst[..width * N]);
            } else {
                let entries = &lut.entries;
                for (&idx, px) in src[..width].iter().zip(dst[..width * N].chunks_exact_mut(N)) {
                    px.copy_from_slice(&entries[idx as usize][..N]);
                }
            }
        }
        BitDepth::Sixteen => return Err(CodecError::UnsupportedFormat),
    }
    Ok(())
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

/// Bitmask selecting the two alpha bytes (indices 3 and 7) inside a little-endian `u64` pixel pair.
const RGBA8_ALPHA_MASK: u64 = 0xFF00_0000_FF00_0000;

#[inline]
const fn rgba8_block_words(block: &[u8; 16]) -> (u64, u64) {
    let w0 = u64::from_le_bytes([
        block[0], block[1], block[2], block[3], block[4], block[5], block[6], block[7],
    ]);
    let w1 = u64::from_le_bytes([
        block[8], block[9], block[10], block[11], block[12], block[13], block[14], block[15],
    ]);
    (w0, w1)
}

#[inline]
fn expand_rgba8_premul(src: &[u8], dst: &mut [u8]) {
    let (src_blocks, src_tail) = src.as_chunks::<16>();
    let (dst_blocks, dst_tail) = dst.as_chunks_mut::<16>();
    for (sb, db) in src_blocks.iter().zip(dst_blocks) {
        let (w0, w1) = rgba8_block_words(sb);
        if (w0 & w1 & RGBA8_ALPHA_MASK) == RGBA8_ALPHA_MASK {
            *db = *sb;
        } else if ((w0 | w1) & RGBA8_ALPHA_MASK) == 0 {
            *db = [0u8; 16];
        } else {
            let (sp, _) = sb.as_chunks::<4>();
            let (dp, _) = db.as_chunks_mut::<4>();
            for (s, d) in sp.iter().zip(dp) {
                *d = premul_px(s[0], s[1], s[2], s[3]);
            }
        }
    }
    let (sp, _) = src_tail.as_chunks::<4>();
    let (dp, _) = dst_tail.as_chunks_mut::<4>();
    for (s, d) in sp.iter().zip(dp) {
        *d = premul_px(s[0], s[1], s[2], s[3]);
    }
}

#[inline]
fn expand_rgb8_opaque_rgba8(src: &[u8], dst: &mut [u8]) {
    let (src_blocks, src_tail) = src.as_chunks::<12>();
    let (dst_blocks, dst_tail) = dst.as_chunks_mut::<16>();
    for (s, d) in src_blocks.iter().zip(dst_blocks) {
        *d = [
            s[0], s[1], s[2], 255, s[3], s[4], s[5], 255, s[6], s[7], s[8], 255, s[9], s[10],
            s[11], 255,
        ];
    }
    let (sp, _) = src_tail.as_chunks::<3>();
    let (dp, _) = dst_tail.as_chunks_mut::<4>();
    for (s, d) in sp.iter().zip(dp) {
        *d = [s[0], s[1], s[2], 255];
    }
}

#[inline]
fn expand_indexed8_rgba8(entries: &[[u8; 4]; 256], src: &[u8], dst: &mut [u8]) {
    let (src_blocks, src_tail) = src.as_chunks::<4>();
    let (dst_blocks, dst_tail) = dst.as_chunks_mut::<16>();
    for (&[i0, i1, i2, i3], d) in src_blocks.iter().zip(dst_blocks) {
        let p0 = entries[i0 as usize];
        let p1 = entries[i1 as usize];
        let p2 = entries[i2 as usize];
        let p3 = entries[i3 as usize];
        *d = [
            p0[0], p0[1], p0[2], p0[3], p1[0], p1[1], p1[2], p1[3], p2[0], p2[1], p2[2], p2[3],
            p3[0], p3[1], p3[2], p3[3],
        ];
    }
    let (dp, _) = dst_tail.as_chunks_mut::<4>();
    for (&idx, d) in src_tail.iter().zip(dp) {
        *d = entries[idx as usize];
    }
}

/// Premultiplies packed RGBA8 pixels in place using [`premul_px`], matching [`expand_row_rgba8`].
///
/// Any trailing bytes past a multiple of 4 are ignored.
#[inline]
pub(crate) fn premultiply_rgba8_in_place(pixels: &mut [u8]) {
    let (blocks, tail) = pixels.as_chunks_mut::<16>();
    for block in blocks {
        let (w0, w1) = rgba8_block_words(block);
        if (w0 & w1 & RGBA8_ALPHA_MASK) == RGBA8_ALPHA_MASK {
            continue;
        }
        if ((w0 | w1) & RGBA8_ALPHA_MASK) == 0 {
            *block = [0u8; 16];
            continue;
        }
        let (quad, _) = block.as_chunks_mut::<4>();
        for px in quad {
            if px[3] != 255 {
                *px = premul_px(px[0], px[1], px[2], px[3]);
            }
        }
    }
    let (tail_px, _) = tail.as_chunks_mut::<4>();
    for px in tail_px {
        if px[3] != 255 {
            *px = premul_px(px[0], px[1], px[2], px[3]);
        }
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
        (ColorType::Grayscale, depth @ (BitDepth::One | BitDepth::Two | BitDepth::Four)) => {
            expand_gray_subbyte::<4>(depth, trns_gray, premul, width, src, dst);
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
                expand_rgb8_opaque_rgba8(&src[..width * 3], &mut dst[..width * 4]);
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
        (
            ColorType::Indexed,
            depth @ (BitDepth::One | BitDepth::Two | BitDepth::Four | BitDepth::Eight),
        ) => {
            let lut = palette.ok_or(CodecError::MissingData)?;
            expand_indexed_row::<4>(depth, lut, width, src, dst)?;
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
            let bytes = width * 4;
            if premul {
                expand_rgba8_premul(&src[..bytes], &mut dst[..bytes]);
            } else {
                dst[..bytes].copy_from_slice(&src[..bytes]);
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
        (ColorType::Grayscale, depth @ (BitDepth::One | BitDepth::Two | BitDepth::Four)) => {
            expand_gray_subbyte::<3>(depth, None, false, width, src, dst);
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
            expand_indexed_row::<3>(depth, lut, width, src, dst)?;
        }
        _ => return Err(CodecError::UnsupportedFormat),
    }
    Ok(())
}

#[cfg(test)]
#[path = "pixel_fast_tests.rs"]
mod pixel_fast_tests;
