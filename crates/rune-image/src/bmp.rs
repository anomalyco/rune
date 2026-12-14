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
            masks: [BitMask::from_raw(0).unwrap(); 4],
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

    let mut masks = [BitMask::from_raw(0).unwrap(); 4];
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

fn read_palette(dib: &[u8], start: usize, count: usize, entry_size: usize) -> Result<Vec<[u8; 4]>, ImageError> {
    let byte_len = count.checked_mul(entry_size).ok_or_else(|| invalid("palette overflow"))?;
    let end = start.checked_add(byte_len).ok_or_else(|| invalid("palette overflow"))?;
    let raw = dib.get(start..end).ok_or_else(|| invalid("truncated color palette"))?;
    let mut pal = Vec::with_capacity(count);
    for entry in raw.chunks_exact(entry_size) {
        pal.push([entry[2], entry[1], entry[0], 255]);
    }
    Ok(pal)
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
    let out_len = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(over_budget)?;
    let mut out = Vec::new();
    out.try_reserve_exact(out_len).map_err(|_| over_budget())?;
    out.resize(out_len, 0);

    let data = &dib[pixel_rel..];
    if matches!(hdr.compression, BI_RLE8 | BI_RLE4) {
        let palette = read_palette(dib, palette_start, hdr.colors_used, hdr.palette_entry_size)?;
        let consumed = decode_rle(data, &palette, w, h, hdr.compression == BI_RLE4, &mut out)?;
        return Ok((out, consumed));
    }

    let row_bits = w.checked_mul(usize::from(hdr.bpp)).ok_or_else(|| invalid("stride overflow"))?;
    let stride = row_bits.div_ceil(32).checked_mul(4).ok_or_else(|| invalid("stride overflow"))?;
    let pixel_bytes = stride.checked_mul(h).ok_or_else(|| invalid("pixel size overflow"))?;
    if data.len() < pixel_bytes {
        return Err(invalid("truncated BMP pixel data"));
    }

    if hdr.bpp <= 8 {
        let palette = read_palette(dib, palette_start, hdr.colors_used, hdr.palette_entry_size)?;
        let max_idx = palette.len();
        for row_i in 0..h {
            let dst_y = if hdr.top_down { row_i } else { h - 1 - row_i };
            let src_row = &data[row_i * stride..row_i * stride + stride];
            let dst_row = &mut out[dst_y * w * 4..(dst_y + 1) * w * 4];
            match hdr.bpp {
                1 => {
                    for x in 0..w {
                        let idx = ((src_row[x / 8] >> (7 - (x % 8))) & 1) as usize;
                        let px = if idx < max_idx { palette[idx] } else { [0, 0, 0, 255] };
                        dst_row[x * 4..x * 4 + 4].copy_from_slice(&px);
                    }
                }
                4 => {
                    for x in 0..w {
                        let byte = src_row[x / 2];
                        let idx = (if x % 2 == 0 { byte >> 4 } else { byte & 0x0F }) as usize;
                        let px = if idx < max_idx { palette[idx] } else { [0, 0, 0, 255] };
                        dst_row[x * 4..x * 4 + 4].copy_from_slice(&px);
                    }
                }
                8 => {
                    for x in 0..w {
                        let idx = usize::from(src_row[x]);
                        let px = if idx < max_idx { palette[idx] } else { [0, 0, 0, 255] };
                        dst_row[x * 4..x * 4 + 4].copy_from_slice(&px);
                    }
                }
                _ => unreachable!(),
            }
        }
        return Ok((out, pixel_bytes));
    }

    let mut any_nonzero_alpha = false;
    for row_i in 0..h {
        let dst_y = if hdr.top_down { row_i } else { h - 1 - row_i };
        let src_row = &data[row_i * stride..row_i * stride + stride];
        let dst_row = &mut out[dst_y * w * 4..(dst_y + 1) * w * 4];
        match hdr.bpp {
            16 => {
                for x in 0..w {
                    let word = u32::from(u16::from_le_bytes([src_row[x * 2], src_row[x * 2 + 1]]));
                    let r = hdr.masks[0].extract(word);
                    let g = hdr.masks[1].extract(word);
                    let b = hdr.masks[2].extract(word);
                    let a = if hdr.has_alpha { hdr.masks[3].extract(word) } else { 255 };
                    dst_row[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, a]);
                }
            }
            24 => {
                for x in 0..w {
                    let o = x * 3;
                    dst_row[x * 4..x * 4 + 4].copy_from_slice(&[src_row[o + 2], src_row[o + 1], src_row[o], 255]);
                }
            }
            32 => {
                for x in 0..w {
                    let o = x * 4;
                    let word = u32::from_le_bytes([src_row[o], src_row[o + 1], src_row[o + 2], src_row[o + 3]]);
                    let r = hdr.masks[0].extract(word);
                    let g = hdr.masks[1].extract(word);
                    let b = hdr.masks[2].extract(word);
                    let a = if hdr.has_alpha {
                        let v = hdr.masks[3].extract(word);
                        if v != 0 { any_nonzero_alpha = true; }
                        v
                    } else {
                        255
                    };
                    dst_row[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, a]);
                }
            }
            _ => unreachable!(),
        }
    }

    // Standard 32bpp BI_RGB BMPs (including V4/V5 BGRX bitmaps and legacy ICO 32bpp DIBs)
    // often store 0 in every reserved/alpha byte when opaque; promote alpha to 255 whenever
    // every pixel has alpha == 0 under BI_RGB so BGRX bitmaps render opaque (and ICO AND masks
    // control transparency) while genuine BGRA bitmaps with non-zero alpha stay intact.
    if hdr.bpp == 32
        && hdr.has_alpha
        && !any_nonzero_alpha
        && (ico_embedded || hdr.compression == BI_RGB)
    {
        for px in out.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Ok((out, pixel_bytes))
}

fn decode_rle(
    data: &[u8],
    palette: &[[u8; 4]],
    w: usize,
    h: usize,
    rle4: bool,
    out: &mut [u8],
) -> Result<usize, ImageError> {
    let mut pos = 0usize;
    let mut x = 0usize;
    let mut y = 0usize; // bottom-up row index (0 = bottom)
    let put = |out: &mut [u8], x: usize, y: usize, idx: usize| {
        if x < w && y < h {
            let dst_y = h - 1 - y;
            let px = palette.get(idx).copied().unwrap_or([0, 0, 0, 255]);
            let off = (dst_y * w + x) * 4;
            out[off..off + 4].copy_from_slice(&px);
        }
    };
    while pos + 2 <= data.len() {
        let count = usize::from(data[pos]);
        let value = data[pos + 1];
        pos += 2;
        if count > 0 {
            if rle4 {
                let hi = usize::from(value >> 4);
                let lo = usize::from(value & 0x0F);
                for i in 0..count {
                    put(out, x, y, if i % 2 == 0 { hi } else { lo });
                    x = x.saturating_add(1);
                }
            } else {
                let idx = usize::from(value);
                for _ in 0..count {
                    put(out, x, y, idx);
                    x = x.saturating_add(1);
                }
            }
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
                    for i in 0..n {
                        let idx = if rle4 {
                            let b = data[pos + i / 2];
                            usize::from(if i % 2 == 0 { b >> 4 } else { b & 0x0F })
                        } else {
                            usize::from(data[pos + i])
                        };
                        put(out, x, y, idx);
                        x = x.saturating_add(1);
                    }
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