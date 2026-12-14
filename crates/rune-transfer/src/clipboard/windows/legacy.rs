#![forbid(unsafe_code)]
//! Pure-Rust decoder for legacy Windows clipboard DIBs that [`super::unpack_dib`] leaves for
//! fallback: 1/4/8-bit palettized `BI_RGB`, `BI_RLE8`, `BI_RLE4`, and 12-byte OS/2
//! `BITMAPCOREHEADER` bitmaps.

use crate::clipboard::valid_image_size;

const BI_RGB: u32 = 0;
const BI_RLE8: u32 = 1;
const BI_RLE4: u32 = 2;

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

/// Decodes a legacy Windows clipboard DIB (1/4/8bpp `BI_RGB`, `BI_RLE8`, `BI_RLE4`, or 12-byte
/// OS/2 `BITMAPCOREHEADER` 1/4/8/24bpp) into straight-alpha RGBA8 `(width, height, rgba)`,
/// enforcing [`valid_image_size`] before allocating.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn unpack_legacy_dib(raw: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let header_size = usize::try_from(le_u32(raw, 0)?).ok()?;
    if raw.len() < header_size {
        return None;
    }

    if header_size == 12 {
        // OS/2 BITMAPCOREHEADER (12 bytes): u16 width, u16 height, u16 planes, u16 bpp
        let width = u32::from(le_u16(raw, 4)?);
        let height = u32::from(le_u16(raw, 6)?);
        let planes = le_u16(raw, 8)?;
        let bpp = le_u16(raw, 10)?;
        if planes != 1 || !valid_image_size(width, height) || !matches!(bpp, 1 | 4 | 8 | 24) {
            return None;
        }
        let palette_entries = if bpp <= 8 { 1usize << bpp } else { 0 };
        let palette_end = 12usize.checked_add(palette_entries.checked_mul(3)?)?;
        if palette_end > raw.len() {
            return None;
        }
        let palette = read_palette(raw, 12, palette_entries, 3)?;
        return decode_uncompressed(width, height, false, bpp, &palette, &raw[palette_end..]);
    }

    if !matches!(header_size, 40 | 52 | 56 | 108 | 124) || raw.len() < 40 {
        return None;
    }
    let width_i32 = le_i32(raw, 4)?;
    let height_i32 = le_i32(raw, 8)?;
    let planes = le_u16(raw, 12)?;
    let bpp = le_u16(raw, 14)?;
    let comp = le_u32(raw, 16)?;
    let raw_clr_used = usize::try_from(le_u32(raw, 32)?).ok()?;

    if width_i32 <= 0 || height_i32 == 0 || height_i32 == i32::MIN || planes != 1 {
        return None;
    }
    let width = width_i32 as u32;
    let height = height_i32.unsigned_abs();
    let top_down = height_i32 < 0;
    if !valid_image_size(width, height) {
        return None;
    }

    let valid_combo = matches!(
        (bpp, comp),
        (1 | 4 | 8, BI_RGB) | (8, BI_RLE8) | (4, BI_RLE4)
    );
    if !valid_combo || (top_down && matches!(comp, BI_RLE8 | BI_RLE4)) {
        return None;
    }

    let max_palette = 1usize << bpp;
    let palette_entries = if raw_clr_used == 0 { max_palette } else { raw_clr_used.min(256) };
    let palette_bytes = palette_entries.checked_mul(4)?;
    let pixel_offset = header_size.checked_add(palette_bytes)?;
    if pixel_offset > raw.len() {
        return None;
    }
    let palette = read_palette(raw, header_size, palette_entries, 4)?;
    let data = &raw[pixel_offset..];

    if matches!(comp, BI_RLE8 | BI_RLE4) {
        decode_rle(width, height, &palette, data, comp == BI_RLE4)
    } else {
        decode_uncompressed(width, height, top_down, bpp, &palette, data)
    }
}

fn read_palette(raw: &[u8], start: usize, count: usize, entry_size: usize) -> Option<Vec<[u8; 4]>> {
    let end = start.checked_add(count.checked_mul(entry_size)?)?;
    let slice = raw.get(start..end)?;
    let mut pal = Vec::with_capacity(count);
    for entry in slice.chunks_exact(entry_size) {
        pal.push([entry[2], entry[1], entry[0], 255]);
    }
    Some(pal)
}

fn alloc_rgba(w: usize, h: usize) -> Option<Vec<u8>> {
    let out_len = w.checked_mul(h)?.checked_mul(4)?;
    let mut out = Vec::new();
    out.try_reserve_exact(out_len).ok()?;
    out.resize(out_len, 0);
    Some(out)
}

fn decode_uncompressed(
    width: u32,
    height: u32,
    top_down: bool,
    bpp: u16,
    palette: &[[u8; 4]],
    data: &[u8],
) -> Option<(u32, u32, Vec<u8>)> {
    let w = width as usize;
    let h = height as usize;
    let row_bits = w.checked_mul(usize::from(bpp))?;
    let stride = row_bits.div_ceil(32).checked_mul(4)?;
    let needed = stride.checked_mul(h)?;
    if data.len() < needed {
        return None;
    }
    let mut out = alloc_rgba(w, h)?;
    let max_idx = palette.len();
    for row_i in 0..h {
        let dst_y = if top_down { row_i } else { h - 1 - row_i };
        let src_row = &data[row_i * stride..row_i * stride + stride];
        let dst_row = &mut out[dst_y * w * 4..(dst_y + 1) * w * 4];
        match bpp {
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
            24 => {
                for x in 0..w {
                    let o = x * 3;
                    dst_row[x * 4..x * 4 + 4]
                        .copy_from_slice(&[src_row[o + 2], src_row[o + 1], src_row[o], 255]);
                }
            }
            _ => return None,
        }
    }
    Some((width, height, out))
}

fn decode_rle(
    width: u32,
    height: u32,
    palette: &[[u8; 4]],
    data: &[u8],
    rle4: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    let w = width as usize;
    let h = height as usize;
    let mut out = alloc_rgba(w, h)?;
    let mut pos = 0usize;
    let mut x = 0usize;
    let mut y = 0usize;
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
                    put(&mut out, x, y, if i % 2 == 0 { hi } else { lo });
                    x = x.saturating_add(1);
                }
            } else {
                let idx = usize::from(value);
                for _ in 0..count {
                    put(&mut out, x, y, idx);
                    x = x.saturating_add(1);
                }
            }
        } else {
            match value {
                0 => {
                    x = 0;
                    y = y.saturating_add(1);
                }
                1 => return Some((width, height, out)),
                2 => {
                    if pos + 2 > data.len() {
                        return None;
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
                        return None;
                    }
                    for i in 0..n {
                        let idx = if rle4 {
                            let b = data[pos + i / 2];
                            usize::from(if i % 2 == 0 { b >> 4 } else { b & 0x0F })
                        } else {
                            usize::from(data[pos + i])
                        };
                        put(&mut out, x, y, idx);
                        x = x.saturating_add(1);
                    }
                    pos += padded;
                }
            }
        }
    }
    Some((width, height, out))
}