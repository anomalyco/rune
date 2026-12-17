use super::{BitmapDataFormat, BitmapStrike, EmbeddedBitmaps, Sbix, SbixStrike, sbix_type};
use crate::be::{GlyphId, i16_at, slice_at, tags, u16_at, u32_at};
use crate::sfnt::FontRef;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Embedded bitmap table format queried by [`select_bitmap_glyph`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitmapFormat {
    /// Apple/OpenType `sbix` table.
    Sbix,
    /// Color `CBLC`/`CBDT` table pair.
    Cbdt,
    /// Embedded monochrome/grayscale `EBLC`/`EBDT` table pair.
    Ebdt,
}

/// Placement origin convention for a [`SelectedBitmap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitmapOrigin {
    /// Bearings place the top-left corner of the bitmap (`CBDT`/`EBDT`).
    TopLeft,
    /// Bearings place the bottom-left corner of the bitmap (`sbix`).
    BottomLeft,
}

/// Single-channel alpha mask payload from a `1`, `2`, `4`, or `8` bpp `CBDT`/`EBDT` strike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaskData<'a> {
    /// Bits per pixel (`1`, `2`, `4`, or `8`).
    pub bpp: u8,
    /// `true` when pixels are tightly bit-packed across rows without byte padding.
    pub is_packed: bool,
    /// Raw encoded mask bytes.
    pub data: &'a [u8],
}

/// Pixel payload returned by [`select_bitmap_glyph`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitmapData<'a> {
    /// Uncompressed 32-bit BGRA color pixels (`width * height * 4` bytes).
    Bgra(&'a [u8]),
    /// Raw PNG-encoded image bytes.
    Png(&'a [u8]),
    /// Single-channel `1`, `2`, `4`, or `8` bpp alpha mask.
    Mask(MaskData<'a>),
}

/// Selected embedded bitmap glyph with metrics and origin matching `skrifa::bitmap::BitmapGlyph`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectedBitmap<'a> {
    /// Raw bitmap payload.
    pub data: BitmapData<'a>,
    /// Outer horizontal bearing in font units (`hmtx` LSB for `sbix`, read independently of
    /// whether `glyf` is empty or absent; `0.0` otherwise).
    pub bearing_x: f32,
    /// Outer vertical bearing in font units (`glyf` header `y_min` for `sbix` when `loca`
    /// points to a non-empty entry; `0.0` otherwise).
    pub bearing_y: f32,
    /// Inner horizontal bearing in strike pixels.
    pub inner_bearing_x: f32,
    /// Inner vertical bearing in strike pixels.
    pub inner_bearing_y: f32,
    /// Strike horizontal pixels-per-em.
    pub ppem_x: f32,
    /// Strike vertical pixels-per-em.
    pub ppem_y: f32,
    /// Horizontal advance width in strike pixels when supplied (`CBDT`/`EBDT`).
    pub advance: Option<f32>,
    /// Bitmap width in pixels.
    pub width: u32,
    /// Bitmap height in pixels.
    pub height: u32,
    /// Placement origin convention (`BottomLeft` for `sbix`, `TopLeft` for `CBDT`/`EBDT`).
    pub placement_origin: BitmapOrigin,
}

/// Selects the best matching embedded bitmap glyph for `gid` at `ppem` in `kind`, matching
/// `skrifa::bitmap::BitmapStrikes::glyph_for_size`.
///
/// Passing `ppem = None` selects the largest available strike (unscaled). Otherwise preference is
/// exact match, then smallest strike with `ppem >= target`, then largest strike with
/// `ppem < target`, skipping strikes that lack a usable bitmap for `gid`. `CBDT` and `EBDT`
/// strikes are keyed by `ppem_y`.
pub fn select_bitmap_glyph<'a>(
    font: &FontRef<'a>,
    kind: BitmapFormat,
    ppem: Option<f32>,
    gid: GlyphId,
) -> Option<SelectedBitmap<'a>> {
    let target = ppem.unwrap_or(f32::MAX);
    if target.is_nan() {
        return None;
    }
    match kind {
        BitmapFormat::Sbix => {
            let sbix = font.sbix().ok()??;
            select_sbix(font, &sbix, target, gid)
        }
        BitmapFormat::Cbdt => {
            let table = font.color_bitmaps().ok()??;
            select_embedded(&table, target, gid)
        }
        BitmapFormat::Ebdt => {
            let table = font.embedded_bitmaps().ok()??;
            select_embedded(&table, target, gid)
        }
    }
}

#[inline]
fn is_better_strike(entry_size: f32, best_size: f32, target: f32) -> bool {
    (entry_size >= target && entry_size < best_size)
        || (best_size < target && entry_size > best_size)
}

fn select_sbix<'a>(
    font: &FontRef<'a>,
    sbix: &Sbix<'a>,
    target: f32,
    gid: GlyphId,
) -> Option<SelectedBitmap<'a>> {
    let mut best: Option<SelectedBitmap<'a>> = None;
    let mut outer: Option<(f32, f32)> = None;
    for i in 0..sbix.strike_count() {
        let Ok(Some(strike)) = sbix.strike(i) else {
            continue;
        };
        let entry_size = strike.ppem() as f32;
        if let Some(cur) = best {
            if !is_better_strike(entry_size, cur.ppem_y, target) {
                continue;
            }
        }
        if let Some(candidate) = decode_sbix_glyph(font, &strike, gid, &mut outer) {
            best = Some(candidate);
        }
    }
    best
}

fn decode_sbix_glyph<'a>(
    font: &FontRef<'a>,
    strike: &SbixStrike<'a>,
    gid: GlyphId,
    outer_cache: &mut Option<(f32, f32)>,
) -> Option<SelectedBitmap<'a>> {
    let glyph = strike.glyph(gid).ok()??;
    if glyph.graphic_type != sbix_type::PNG {
        return None;
    }
    let png = glyph.data;
    if png.len() < 24
        || png.get(..8) != Some(PNG_SIGNATURE.as_slice())
        || u32_at(png, 8) != Some(13)
        || png.get(12..16) != Some(b"IHDR".as_slice())
    {
        return None;
    }
    let width = u32_at(png, 16)?;
    let height = u32_at(png, 20)?;
    if width == 0 || height == 0 {
        return None;
    }
    let (bearing_x, bearing_y) = *outer_cache.get_or_insert_with(|| sbix_outer_bearings(font, gid));
    let ppem = strike.ppem() as f32;
    Some(SelectedBitmap {
        data: BitmapData::Png(png),
        bearing_x,
        bearing_y,
        inner_bearing_x: glyph.origin_offset_x as f32,
        inner_bearing_y: glyph.origin_offset_y as f32,
        ppem_x: ppem,
        ppem_y: ppem,
        advance: None,
        width,
        height,
        placement_origin: BitmapOrigin::BottomLeft,
    })
}

fn sbix_outer_bearings(font: &FontRef<'_>, gid: GlyphId) -> (f32, f32) {
    // Matches `skrifa-0.44.0/src/bitmap.rs:165-177`: `bearing_x` is always `hmtx` LSB even when
    // `glyf` is empty or absent; `bearing_y` is `glyf` `y_min` or `0.0`.
    let lsb = font.hmtx().ok().and_then(|hmtx| hmtx.lsb(gid)).unwrap_or(0) as f32;
    let y_min = glyf_y_min(font, gid).unwrap_or(0) as f32;
    (lsb, y_min)
}

fn glyf_y_min(font: &FontRef<'_>, gid: GlyphId) -> Option<i16> {
    let head = font.head().ok()?;
    let maxp = font.maxp().ok()?;
    if gid.0 >= maxp.num_glyphs {
        return None;
    }
    let loca = font.table_data(tags::LOCA)?;
    let glyf = font.table_data(tags::GLYF)?;
    let idx = gid.0 as usize;
    let (start, end) = if head.is_long_loca() {
        let s = u32_at(loca, idx.checked_mul(4)?)? as usize;
        let e = u32_at(loca, idx.checked_add(1)?.checked_mul(4)?)? as usize;
        (s, e)
    } else {
        let s = (u16_at(loca, idx.checked_mul(2)?)? as usize).checked_mul(2)?;
        let e = (u16_at(loca, idx.checked_add(1)?.checked_mul(2)?)? as usize).checked_mul(2)?;
        (s, e)
    };
    if end <= start {
        return None;
    }
    let entry = slice_at(glyf, start, end - start)?;
    let num_contours = i16_at(entry, 0)?;
    // Matches `skrifa-0.44.0/src/metrics.rs:358-364` and `read-fonts-0.41.0`
    // `generated_glyf.rs:79-85,97-102,692-696,1260-1262`: simple glyphs require 12 bytes
    // (10-byte header + `instructionLength`), while composite glyphs require 10 bytes.
    let min_len = if num_contours >= 0 { 12 } else { 10 };
    if entry.len() < min_len {
        return None;
    }
    i16_at(entry, 4)
}

fn select_embedded<'a>(
    table: &EmbeddedBitmaps<'a>,
    target: f32,
    gid: GlyphId,
) -> Option<SelectedBitmap<'a>> {
    let mut best: Option<SelectedBitmap<'a>> = None;
    for i in 0..table.strike_count() {
        let Ok(Some(strike)) = table.strike(i) else {
            continue;
        };
        let entry_size = strike.ppem_y() as f32;
        if let Some(cur) = best {
            if !is_better_strike(entry_size, cur.ppem_y, target) {
                continue;
            }
        }
        if let Some(candidate) = decode_embedded_glyph(&strike, gid) {
            best = Some(candidate);
        }
    }
    best
}

fn decode_embedded_glyph<'a>(
    strike: &BitmapStrike<'a>,
    gid: GlyphId,
) -> Option<SelectedBitmap<'a>> {
    let glyph = strike.glyph(gid).ok()??;
    let data = match glyph.bit_depth {
        32 => match glyph.format {
            BitmapDataFormat::Png => BitmapData::Png(glyph.data),
            // 32-bit pixels are 4 bytes each, so formats 1/2/5/6/7 share tight BGRA layout.
            BitmapDataFormat::ByteAligned | BitmapDataFormat::BitAligned => {
                BitmapData::Bgra(glyph.data)
            }
        },
        bpp @ (1 | 2 | 4 | 8) => match glyph.format {
            BitmapDataFormat::ByteAligned => BitmapData::Mask(MaskData {
                bpp,
                is_packed: false,
                data: glyph.data,
            }),
            BitmapDataFormat::BitAligned => BitmapData::Mask(MaskData {
                bpp,
                is_packed: true,
                data: glyph.data,
            }),
            BitmapDataFormat::Png => return None,
        },
        _ => return None,
    };
    Some(SelectedBitmap {
        data,
        bearing_x: 0.0,
        bearing_y: 0.0,
        inner_bearing_x: glyph.metrics.bearing_x as f32,
        inner_bearing_y: glyph.metrics.bearing_y as f32,
        ppem_x: strike.ppem_x() as f32,
        ppem_y: strike.ppem_y() as f32,
        advance: Some(glyph.metrics.advance as f32),
        width: glyph.metrics.width as u32,
        height: glyph.metrics.height as u32,
        placement_origin: BitmapOrigin::TopLeft,
    })
}
