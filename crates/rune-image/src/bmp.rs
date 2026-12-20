#![forbid(unsafe_code)]
//! Pure-Rust BMP (and ICO-embedded DIB) decoder supporting 1/4/8/16/24/32-bit `BI_RGB`,
//! `BI_BITFIELDS`, `BI_ALPHABITFIELDS`, and `BI_RLE8` / `BI_RLE4` bitmaps with strict bounds
//! checking against [`ImageLimits`].

use crate::{ImageError, ImageLimits};

const BI_RGB: u32 = 0;
const BI_RLE8: u32 = 1;
const BI_RLE4: u32 = 2;
const BI_BITFIELDS: u32 = 3;
const BI_ALPHABITFIELDS: u32 = 6;
/// Stack scratch tile width (in RGBA pixels, 1 KiB) reused across 1-bpp and 4-bpp scanlines.
const ROW_TILE_PX: usize = 256;

#[cold]
#[inline(never)]
fn invalid(msg: &str) -> ImageError {
    ImageError(format!("BMP: {msg}"))
}

#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("image exceeds pixel budget".into())
}

#[inline]
fn le_u16(b: &[u8], at: usize) -> Option<u16> {
    let s: [u8; 2] = b.get(at..at.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(s))
}

#[inline]
fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    let s: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(s))
}

#[inline]
fn le_i32(b: &[u8], at: usize) -> Option<i32> {
    let s: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(i32::from_le_bytes(s))
}

#[derive(Clone, Copy)]
struct BitMask {
    mask: u32,
    shift: u32,
    bits: u32,
}

impl BitMask {
    const ZERO: Self = Self { mask: 0, shift: 0, bits: 0 };

    fn from_raw(mask: u32) -> Option<Self> {
        if mask == 0 {
            return Some(Self { mask: 0, shift: 0, bits: 0 });
        }
        let shift = mask.trailing_zeros();
        let shifted = mask >> shift;
        let bits = shifted.count_ones();
        if (shifted & (shifted.wrapping_add(1))) != 0 {
            return None; // non-contiguous mask
        }
        Some(Self { mask, shift, bits })
    }

    #[inline]
    fn extract(self, word: u32) -> u8 {
        if self.bits == 0 {
            return 0;
        }
        let val = (word & self.mask) >> self.shift;
        if self.bits == 8 {
            val as u8
        } else if self.bits > 8 {
            (val >> (self.bits - 8)) as u8
        } else {
            let max = (1u32 << self.bits) - 1;
            ((val * 255 + max / 2) / max) as u8
        }
    }
}

struct DibHeader {
    width: u32,
    height: u32,
    top_down: bool,
    bpp: u16,
    compression: u32,
    header_size: usize,
    colors_used: usize,
    palette_entry_size: usize,
    masks: [BitMask; 4],
    extra_masks_bytes: usize,
    has_alpha: bool,
}

fn parse_dib(dib: &[u8], ico_embedded: bool) -> Result<DibHeader, ImageError> {
    let header_size = le_u32(dib, 0).ok_or_else(|| invalid("truncated DIB header"))? as usize;
    if dib.len() < header_size {
        return Err(invalid("DIB header extends past end of file"));
    }

    if header_size == 12 {
        // OS/2 BITMAPCOREHEADER
        let w = u32::from(le_u16(dib, 4).ok_or_else(|| invalid("truncated core header"))?);
        let raw_h = u32::from(le_u16(dib, 6).ok_or_else(|| invalid("truncated core header"))?);
        let planes = le_u16(dib, 8).ok_or_else(|| invalid("truncated core header"))?;
        let bpp = le_u16(dib, 10).ok_or_else(|| invalid("truncated core header"))?;
        let h = if ico_embedded { raw_h / 2 } else { raw_h };
        if w == 0 || h == 0 || planes != 1 || !matches!(bpp, 1 | 4 | 8 | 24) {
            return Err(invalid("invalid OS/2 BMP header"));
        }
        return Ok(DibHeader {
            width: w,
            height: h,
            top_down: false,
            bpp,
            compression: BI_RGB,
            header_size: 12,
            colors_used: if bpp <= 8 { 1usize << bpp } else { 0 },
            palette_entry_size: 3,
            masks: [BitMask::ZERO; 4],
            extra_masks_bytes: 0,
            has_alpha: false,
        });
    }

    if header_size < 40 {
        return Err(invalid("unsupported DIB header size"));
    }
    let raw_w = le_i32(dib, 4).ok_or_else(|| invalid("truncated DIB width"))?;
    let raw_h = le_i32(dib, 8).ok_or_else(|| invalid("truncated DIB height"))?;
    let planes = le_u16(dib, 12).ok_or_else(|| invalid("truncated DIB planes"))?;
    let bpp = le_u16(dib, 14).ok_or_else(|| invalid("truncated DIB bpp"))?;
    let compression = le_u32(dib, 16).ok_or_else(|| invalid("truncated DIB compression"))?;
    let raw_clr_used = le_u32(dib, 32).ok_or_else(|| invalid("truncated DIB colors"))? as usize;

    if raw_w <= 0 || raw_h == 0 || raw_h == i32::MIN || planes != 1 {
        return Err(invalid("invalid BMP dimensions or plane count"));
    }
    let top_down = raw_h < 0;
    let abs_h = raw_h.unsigned_abs();
    let height = if ico_embedded { abs_h / 2 } else { abs_h };
    if height == 0 {
        return Err(invalid("zero BMP height"));
    }
    if !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(invalid("unsupported BMP bit depth"));
    }
    if top_down && matches!(compression, BI_RLE8 | BI_RLE4) {
        return Err(invalid("top-down RLE BMP is invalid"));
    }

    let (raw_masks, extra_masks_bytes, has_alpha) = match compression {
        BI_RGB => {
            if bpp == 16 {
                ([0x7C00, 0x03E0, 0x001F, 0], 0, false)
            } else if bpp == 32 {
                // V4/V5 BMPs (header >= 108) or ICO 32bpp carry a real alpha channel;
                // V1 40-byte BI_RGB 32bpp carries BGRA in ICO or BGRX in standalone BMPs.
                let alpha = ico_embedded || header_size >= 108;
                ([0x00FF_0000, 0x0000_FF00, 0x0000_00FF, if alpha { 0xFF00_0000 } else { 0 }], 0, alpha)
            } else {
                ([0, 0, 0, 0], 0, false)
            }
        }
        BI_BITFIELDS | BI_ALPHABITFIELDS => {
            if !matches!(bpp, 16 | 32) {
                return Err(invalid("BI_BITFIELDS only supported for 16bpp and 32bpp"));
            }
            let want_alpha_mask = compression == BI_ALPHABITFIELDS || header_size >= 56;
            if header_size >= 52 {
                let r = le_u32(dib, 40).ok_or_else(|| invalid("missing R mask"))?;
                let g = le_u32(dib, 44).ok_or_else(|| invalid("missing G mask"))?;
                let b = le_u32(dib, 48).ok_or_else(|| invalid("missing B mask"))?;
                let a = if want_alpha_mask { le_u32(dib, 52).unwrap_or(0) } else { 0 };
                ([r, g, b, a], 0, a != 0)
            } else {
                let count = if compression == BI_ALPHABITFIELDS { 4 } else { 3 };
                let r = le_u32(dib, header_size).ok_or_else(|| invalid("missing trailing R mask"))?;
                let g = le_u32(dib, header_size + 4).ok_or_else(|| invalid("missing trailing G mask"))?;
                let b = le_u32(dib, header_size + 8).ok_or_else(|| invalid("missing trailing B mask"))?;
                let a = if count == 4 {
                    le_u32(dib, header_size + 12).ok_or_else(|| invalid("missing trailing A mask"))?
                } else {
                    0
                };
                ([r, g, b, a], count * 4, a != 0)
            }
        }
        BI_RLE8 if bpp == 8 => ([0, 0, 0, 0], 0, false),
        BI_RLE4 if bpp == 4 => ([0, 0, 0, 0], 0, false),
        _ => return Err(invalid("unsupported BMP compression")),
    };

    let mut masks = [BitMask::ZERO; 4];
    if matches!(compression, BI_BITFIELDS | BI_ALPHABITFIELDS) || (compression == BI_RGB && matches!(bpp, 16 | 32)) {
        for i in 0..4 {
            masks[i] = BitMask::from_raw(raw_masks[i])
                .ok_or_else(|| invalid("non-contiguous bitfield mask"))?;
        }
        if matches!(compression, BI_BITFIELDS | BI_ALPHABITFIELDS) {
            if raw_masks[0] == 0 || raw_masks[1] == 0 || raw_masks[2] == 0 {
                return Err(invalid("zero RGB bitfield mask"));
            }
            if bpp == 16 && raw_masks.iter().any(|&m| m > 0xFFFF) {
                return Err(invalid("16bpp bitfield mask exceeds 16 bits"));
            }
        }
    }

    let colors_used = if bpp <= 8 {
        if raw_clr_used == 0 { 1usize << bpp } else { raw_clr_used.min(256) }
    } else {
        raw_clr_used.min(65_536)
    };

    Ok(DibHeader {
        width: raw_w as u32,
        height,
        top_down,
        bpp,
        compression,
        header_size,
        colors_used,
        palette_entry_size: 4,
        masks,
        extra_masks_bytes,
        has_alpha,
    })
}

/// Decodes a standalone BMP file (`BM...`) into straight-alpha RGBA8 `(width, height, rgba)`,
/// enforcing `limits` against decoded dimensions and buffer size before allocating.
#[cfg(feature = "bmp")]
pub(crate) fn decode_bmp(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    if bytes.len() < 14 || &bytes[..2] != b"BM" {
        return Err(invalid("missing BM signature"));
    }
    let pixel_offset = le_u32(bytes, 10).ok_or_else(|| invalid("truncated file header"))? as usize;
    let dib = &bytes[14..];
    let hdr = parse_dib(dib, false)?;
    if !limits.fits(hdr.width, hdr.height, 4) {
        return Err(over_budget());
    }
    let palette_start = hdr
        .header_size
        .checked_add(hdr.extra_masks_bytes)
        .ok_or_else(|| invalid("palette offset overflow"))?;
    let pixel_rel = pixel_offset
        .checked_sub(14)
        .ok_or_else(|| invalid("pixel offset inside file header"))?;
    if pixel_rel > dib.len() {
        return Err(invalid("pixel offset past end of file"));
    }
    let (rgba, _consumed) = decode_dib_pixels(dib, &hdr, palette_start, pixel_rel, false)?;
    Ok((hdr.width, hdr.height, rgba))
}

/// Decodes a headerless DIB embedded inside an ICO/CUR entry (where `biHeight == 2 * height`),
/// returning `(width, height, rgba, bytes_consumed_for_xor_image)` so the caller can apply the
/// trailing 1-bpp AND mask.
#[cfg(feature = "ico")]
pub(crate) fn decode_ico_dib(
    dib: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, usize), ImageError> {
    let hdr = parse_dib(dib, true)?;
    if !limits.fits(hdr.width, hdr.height, 4) {
        return Err(over_budget());
    }
    let palette_start = hdr
        .header_size
        .checked_add(hdr.extra_masks_bytes)
        .ok_or_else(|| invalid("palette offset overflow"))?;
    let palette_bytes = hdr
        .colors_used
        .checked_mul(hdr.palette_entry_size)
        .ok_or_else(|| invalid("palette size overflow"))?;
    let pixel_rel = palette_start
        .checked_add(palette_bytes)
        .ok_or_else(|| invalid("pixel offset overflow"))?;
    if pixel_rel > dib.len() {
        return Err(invalid("ICO DIB truncated before pixel data"));
    }
    let (rgba, consumed) = decode_dib_pixels(dib, &hdr, palette_start, pixel_rel, true)?;
    Ok((hdr.width, hdr.height, rgba, pixel_rel + consumed))
}

#[inline]
const fn expand5(v: u32) -> u8 {
    ((v * 255 + 15) / 31) as u8
}

#[inline]
const fn expand6(v: u32) -> u8 {
    ((v * 255 + 31) / 63) as u8
}

/// Visits `data` (`h * stride` bytes, `stride >= 4`) in top-to-bottom destination row order so
/// uncompressed decoders can append directly into an unzeroed output `Vec`.
#[inline]
fn for_each_row(data: &[u8], stride: usize, top_down: bool, mut f: impl FnMut(&[u8])) {
    if top_down {
        for row in data.chunks_exact(stride) {
            f(row);
        }
    } else {
        for row in data.chunks_exact(stride).rev() {
            f(row);
        }
    }
}

/// Reads up to 256 BGR/BGRX palette entries into a stack-resident RGBA8 LUT; entries past `count`
/// stay opaque black (`[0, 0, 0, 255]`) so pixel lookups index without a per-pixel bounds branch.
fn read_palette(
    dib: &[u8],
    start: usize,
    count: usize,
    entry_size: usize,
) -> Result<[[u8; 4]; 256], ImageError> {
    let byte_len = count.checked_mul(entry_size).ok_or_else(|| invalid("palette overflow"))?;
    let end = start.checked_add(byte_len).ok_or_else(|| invalid("palette overflow"))?;
    let raw = dib.get(start..end).ok_or_else(|| invalid("truncated color palette"))?;
    let mut pal = [[0, 0, 0, 255]; 256];
    if entry_size == 3 {
        for (dst, &[b, g, r]) in pal.iter_mut().zip(raw.as_chunks::<3>().0) {
            *dst = [r, g, b, 255];
        }
    } else {
        for (dst, &[b, g, r, _]) in pal.iter_mut().zip(raw.as_chunks::<4>().0) {
            *dst = [r, g, b, 255];
        }
    }
    Ok(pal)
}

fn alloc_pixels(px_count: usize) -> Result<Vec<[u8; 4]>, ImageError> {
    let mut out = Vec::new();
    out.try_reserve_exact(px_count).map_err(|_| over_budget())?;
    Ok(out)
}

fn decode_dib_pixels(
    dib: &[u8],
    hdr: &DibHeader,
    palette_start: usize,
    pixel_rel: usize,
    ico_embedded: bool,
) -> Result<(Vec<u8>, usize), ImageError> {
    let w = hdr.width as usize;
    let h = hdr.height as usize;
    let px_count = w.checked_mul(h).ok_or_else(over_budget)?;
    px_count
        .checked_mul(4)
        .filter(|&len| len <= isize::MAX as usize)
        .ok_or_else(over_budget)?;

    let data = &dib[pixel_rel..];
    if matches!(hdr.compression, BI_RLE8 | BI_RLE4) {
        let palette = read_palette(dib, palette_start, hdr.colors_used, hdr.palette_entry_size)?;
        let mut out = alloc_pixels(px_count)?;
        // RLE delta escapes, short rows, and early EOF leave unwritten pixels transparent black.
        out.resize(px_count, [0; 4]);
        let consumed = decode_rle(data, &palette, w, h, hdr.compression == BI_RLE4, &mut out)?;
        return Ok((out.into_flattened(), consumed));
    }

    let row_bits = w.checked_mul(usize::from(hdr.bpp)).ok_or_else(|| invalid("stride overflow"))?;
    let stride = row_bits.div_ceil(32).checked_mul(4).ok_or_else(|| invalid("stride overflow"))?;
    let pixel_bytes = stride.checked_mul(h).ok_or_else(|| invalid("pixel size overflow"))?;
    if data.len() < pixel_bytes {
        return Err(invalid("truncated BMP pixel data"));
    }
    let src_rows = &data[..pixel_bytes];

    // Uncompressed rows write every pixel unconditionally in top-to-bottom order, so reserve
    // exact capacity without pre-zeroing and flatten `[u8; 4]` back to `Vec<u8>` in O(1).
    let out = if hdr.bpp <= 8 {
        let palette = read_palette(dib, palette_start, hdr.colors_used, hdr.palette_entry_size)?;
        let mut out = alloc_pixels(px_count)?;
        decode_indexed(src_rows, &palette, w, stride, hdr.bpp, hdr.top_down, &mut out);
        out
    } else {
        let mut out = alloc_pixels(px_count)?;
        decode_direct(src_rows, hdr, w, stride, ico_embedded, &mut out);
        out
    };
    debug_assert_eq!(out.len(), px_count);
    Ok((out.into_flattened(), pixel_bytes))
}

fn decode_indexed(
    src_rows: &[u8],
    palette: &[[u8; 4]; 256],
    w: usize,
    stride: usize,
    bpp: u16,
    top_down: bool,
    out: &mut Vec<[u8; 4]>,
) {
    match bpp {
        1 => {
            let c0 = palette[0];
            let c1 = palette[1];
            let full_bytes = w / 8;
            let rem_bits = w & 7;
            let mut tile = [[0u8; 4]; ROW_TILE_PX];
            let tile_bytes = ROW_TILE_PX / 8;
            for_each_row(src_rows, stride, top_down, |row| {
                for chunk in row[..full_bytes].chunks(tile_bytes) {
                    for (oct, &byte) in tile.as_chunks_mut::<8>().0.iter_mut().zip(chunk) {
                        let mut b = byte;
                        for slot in oct {
                            *slot = if (b & 0x80) != 0 { c1 } else { c0 };
                            b <<= 1;
                        }
                    }
                    out.extend_from_slice(&tile[..chunk.len() * 8]);
                }
                if rem_bits != 0 {
                    let mut b = row[full_bytes];
                    for slot in &mut tile[..rem_bits] {
                        *slot = if (b & 0x80) != 0 { c1 } else { c0 };
                        b <<= 1;
                    }
                    out.extend_from_slice(&tile[..rem_bits]);
                }
            });
        }
        4 => {
            let pairs = w / 2;
            let has_odd = w & 1 != 0;
            let mut tile = [[0u8; 4]; ROW_TILE_PX];
            let tile_bytes = ROW_TILE_PX / 2;
            for_each_row(src_rows, stride, top_down, |row| {
                for chunk in row[..pairs].chunks(tile_bytes) {
                    for (pair, &byte) in tile.as_chunks_mut::<2>().0.iter_mut().zip(chunk) {
                        pair[0] = palette[usize::from(byte >> 4)];
                        pair[1] = palette[usize::from(byte & 0x0F)];
                    }
                    out.extend_from_slice(&tile[..chunk.len() * 2]);
                }
                if has_odd {
                    out.push(palette[usize::from(row[pairs] >> 4)]);
                }
            });
        }
        _ => {
            debug_assert_eq!(bpp, 8);
            for_each_row(src_rows, stride, top_down, |row| {
                out.extend(row[..w].iter().map(|&idx| palette[usize::from(idx)]));
            });
        }
    }
}

fn decode_direct(
    src_rows: &[u8],
    hdr: &DibHeader,
    w: usize,
    stride: usize,
    ico_embedded: bool,
    out: &mut Vec<[u8; 4]>,
) {
    match hdr.bpp {
        16 => decode_16bpp(src_rows, hdr, w, stride, out),
        24 => {
            let row_bytes = w * 3;
            for_each_row(src_rows, stride, hdr.top_down, |row| {
                out.extend(
                    row[..row_bytes].as_chunks::<3>().0.iter().map(|&[b, g, r]| [r, g, b, 255]),
                );
            });
        }
        _ => {
            debug_assert_eq!(hdr.bpp, 32);
            decode_32bpp(src_rows, hdr, stride, ico_embedded, out);
        }
    }
}

fn decode_16bpp(
    src_rows: &[u8],
    hdr: &DibHeader,
    w: usize,
    stride: usize,
    out: &mut Vec<[u8; 4]>,
) {
    let row_bytes = w * 2;
    let [mr, mg, mb, ma] = hdr.masks;
    if !hdr.has_alpha && mr.mask == 0x7C00 && mg.mask == 0x03E0 && mb.mask == 0x001F {
        for_each_row(src_rows, stride, hdr.top_down, |row| {
            out.extend(row[..row_bytes].as_chunks::<2>().0.iter().map(|&bytes| {
                let word = u32::from(u16::from_le_bytes(bytes));
                [
                    expand5((word >> 10) & 0x1F),
                    expand5((word >> 5) & 0x1F),
                    expand5(word & 0x1F),
                    255,
                ]
            }));
        });
    } else if !hdr.has_alpha && mr.mask == 0xF800 && mg.mask == 0x07E0 && mb.mask == 0x001F {
        for_each_row(src_rows, stride, hdr.top_down, |row| {
            out.extend(row[..row_bytes].as_chunks::<2>().0.iter().map(|&bytes| {
                let word = u32::from(u16::from_le_bytes(bytes));
                [
                    expand5(word >> 11),
                    expand6((word >> 5) & 0x3F),
                    expand5(word & 0x1F),
                    255,
                ]
            }));
        });
    } else if hdr.has_alpha {
        for_each_row(src_rows, stride, hdr.top_down, |row| {
            out.extend(row[..row_bytes].as_chunks::<2>().0.iter().map(|&bytes| {
                let word = u32::from(u16::from_le_bytes(bytes));
                [mr.extract(word), mg.extract(word), mb.extract(word), ma.extract(word)]
            }));
        });
    } else {
        for_each_row(src_rows, stride, hdr.top_down, |row| {
            out.extend(row[..row_bytes].as_chunks::<2>().0.iter().map(|&bytes| {
                let word = u32::from(u16::from_le_bytes(bytes));
                [mr.extract(word), mg.extract(word), mb.extract(word), 255]
            }));
        });
    }
}

fn decode_32bpp(
    src_rows: &[u8],
    hdr: &DibHeader,
    stride: usize,
    ico_embedded: bool,
    out: &mut Vec<[u8; 4]>,
) {
    // Standard 32bpp BI_RGB BMPs (including V4/V5 BGRX bitmaps and legacy ICO 32bpp DIBs)
    // often store 0 in every reserved/alpha byte when opaque; promote alpha to 255 whenever
    // every pixel has alpha == 0 under BI_RGB so BGRX bitmaps render opaque (and ICO AND masks
    // control transparency) while genuine BGRA bitmaps with non-zero alpha stay intact.
    let promote_zero_alpha = ico_embedded || hdr.compression == BI_RGB;
    let [mr, mg, mb, ma] = hdr.masks;
    let is_std_bgr = mr.mask == 0x00FF_0000 && mg.mask == 0x0000_FF00 && mb.mask == 0x0000_00FF;
    let mut alpha_or = 0u8;

    if is_std_bgr && !hdr.has_alpha {
        for_each_row(src_rows, stride, hdr.top_down, |row| {
            out.extend(row.as_chunks::<4>().0.iter().map(|&[b, g, r, _]| [r, g, b, 255]));
        });
        return;
    }
    if is_std_bgr && ma.mask == 0xFF00_0000 {
        if promote_zero_alpha {
            for_each_row(src_rows, stride, hdr.top_down, |row| {
                out.extend(row.as_chunks::<4>().0.iter().map(|&[b, g, r, a]| {
                    alpha_or |= a;
                    [r, g, b, a]
                }));
            });
        } else {
            for_each_row(src_rows, stride, hdr.top_down, |row| {
                out.extend(row.as_chunks::<4>().0.iter().map(|&[b, g, r, a]| [r, g, b, a]));
            });
            return;
        }
    } else if hdr.has_alpha {
        for_each_row(src_rows, stride, hdr.top_down, |row| {
            out.extend(row.as_chunks::<4>().0.iter().map(|&bytes| {
                let word = u32::from_le_bytes(bytes);
                let a = ma.extract(word);
                alpha_or |= a;
                [mr.extract(word), mg.extract(word), mb.extract(word), a]
            }));
        });
    } else {
        for_each_row(src_rows, stride, hdr.top_down, |row| {
            out.extend(row.as_chunks::<4>().0.iter().map(|&bytes| {
                let word = u32::from_le_bytes(bytes);
                [mr.extract(word), mg.extract(word), mb.extract(word), 255]
            }));
        });
        return;
    }

    if alpha_or == 0 && promote_zero_alpha {
        for px in out {
            px[3] = 255;
        }
    }
}

fn decode_rle(
    data: &[u8],
    palette: &[[u8; 4]; 256],
    w: usize,
    h: usize,
    rle4: bool,
    out: &mut [[u8; 4]],
) -> Result<usize, ImageError> {
    let mut pos = 0usize;
    let mut x = 0usize;
    let mut y = 0usize; // bottom-up row index (0 = bottom)
    while pos + 2 <= data.len() {
        let count = usize::from(data[pos]);
        let value = data[pos + 1];
        pos += 2;
        if count > 0 {
            if y < h && x < w {
                let take = count.min(w - x);
                let base = (h - 1 - y) * w + x;
                let span = &mut out[base..base + take];
                if rle4 {
                    let hi = palette[usize::from(value >> 4)];
                    let lo = palette[usize::from(value & 0x0F)];
                    let (pairs, rem) = span.as_chunks_mut::<2>();
                    for pair in pairs {
                        pair[0] = hi;
                        pair[1] = lo;
                    }
                    if let Some(last) = rem.first_mut() {
                        *last = hi;
                    }
                } else {
                    span.fill(palette[usize::from(value)]);
                }
            }
            x = x.saturating_add(count);
        } else {
            match value {
                0 => {
                    x = 0;
                    y = y.saturating_add(1);
                }
                1 => return Ok(pos),
                2 => {
                    if pos + 2 > data.len() {
                        return Err(invalid("truncated RLE delta"));
                    }
                    x = x.saturating_add(usize::from(data[pos]));
                    y = y.saturating_add(usize::from(data[pos + 1]));
                    pos += 2;
                }
                abs_n => {
                    let n = usize::from(abs_n);
                    let raw_bytes = if rle4 { n.div_ceil(2) } else { n };
                    let padded = raw_bytes + (raw_bytes & 1);
                    if pos.checked_add(padded).is_none_or(|e| e > data.len()) {
                        return Err(invalid("truncated RLE absolute run"));
                    }
                    if y < h && x < w {
                        let take = n.min(w - x);
                        let base = (h - 1 - y) * w + x;
                        let span = &mut out[base..base + take];
                        if rle4 {
                            let (pairs, rem) = span.as_chunks_mut::<2>();
                            let pair_count = pairs.len();
                            for (pair, &b) in pairs.iter_mut().zip(&data[pos..pos + pair_count]) {
                                pair[0] = palette[usize::from(b >> 4)];
                                pair[1] = palette[usize::from(b & 0x0F)];
                            }
                            if let Some(last) = rem.first_mut() {
                                *last = palette[usize::from(data[pos + pair_count] >> 4)];
                            }
                        } else {
                            for (dst, &idx) in span.iter_mut().zip(&data[pos..pos + take]) {
                                *dst = palette[usize::from(idx)];
                            }
                        }
                    }
                    x = x.saturating_add(n);
                    pos += padded;
                }
            }
        }
    }
    Ok(pos)
}

#[cfg(all(test, feature = "bmp"))]
#[path = "bmp_tests.rs"]
mod tests;