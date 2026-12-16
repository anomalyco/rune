use core::cmp::Ordering;

use crate::be::{GlyphId, Tag, slice_at, tags, tail_at, u8_at, u16_at, u32_at};
use crate::bitmap::BitmapMetrics;
use crate::error::FontError;

const BITMAP_SIZE_LEN: usize = 48;
const INDEX_SUBTABLE_REC_LEN: usize = 8;

/// Pixel payload encoding stored inside `CBDT`/`EBDT` glyph image data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BitmapDataFormat {
    /// Row-byte-aligned monochrome/grayscale/alpha bitmap (formats 1 and 6).
    ByteAligned,
    /// Bit-packed bitmap with no row padding (formats 2, 5, and 7).
    BitAligned,
    /// Raw PNG-encoded color bitmap (formats 17, 18, and 19).
    Png,
}

/// Zero-copy bitmap glyph returned by [`BitmapStrike::glyph`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitmapGlyph<'a> {
    pub metrics: BitmapMetrics,
    /// Vertical glyph metrics when provided by `BigGlyphMetrics` (formats 5, 6, 7, 18, 19).
    pub vert_metrics: Option<BitmapMetrics>,
    pub image_format: u16,
    pub format: BitmapDataFormat,
    pub bit_depth: u8,
    pub data: &'a [u8],
}

/// Zero-copy view of a single `CBLC`/`EBLC` bitmap strike paired with its `CBDT`/`EBDT` data.
#[derive(Clone, Copy, Debug)]
pub struct BitmapStrike<'a> {
    loc_tag: Tag,
    data_tag: Tag,
    data: &'a [u8],
    subtable_list: &'a [u8],
    subtable_count: u32,
    start_glyph_id: GlyphId,
    end_glyph_id: GlyphId,
    ppem_x: u8,
    ppem_y: u8,
    bit_depth: u8,
    flags: i8,
}

impl<'a> BitmapStrike<'a> {
    #[inline]
    pub const fn ppem_x(&self) -> u8 {
        self.ppem_x
    }

    #[inline]
    pub const fn ppem_y(&self) -> u8 {
        self.ppem_y
    }

    #[inline]
    pub const fn bit_depth(&self) -> u8 {
        self.bit_depth
    }

    #[inline]
    pub const fn flags(&self) -> i8 {
        self.flags
    }

    #[inline]
    pub const fn start_glyph_id(&self) -> GlyphId {
        self.start_glyph_id
    }

    #[inline]
    pub const fn end_glyph_id(&self) -> GlyphId {
        self.end_glyph_id
    }

    /// Looks up and decodes the zero-copy glyph bitmap for `gid`, or `Ok(None)` if absent.
    pub fn glyph(&self, gid: GlyphId) -> Result<Option<BitmapGlyph<'a>>, FontError> {
        if gid.0 < self.start_glyph_id.0 || gid.0 > self.end_glyph_id.0 {
            return Ok(None);
        }
        let loc_err = FontError::InvalidTable(self.loc_tag);
        let data_err = FontError::InvalidTable(self.data_tag);

        let Some(rec_idx) = self.find_subtable_record(gid) else {
            return Ok(None);
        };
        let rec_base = rec_idx * INDEX_SUBTABLE_REC_LEN;
        let first = u16_at(self.subtable_list, rec_base).ok_or(loc_err)?;
        let last = u16_at(self.subtable_list, rec_base + 2).ok_or(loc_err)?;
        if last < first || gid.0 < first || gid.0 > last {
            return Ok(None);
        }
        let sub_off = u32_at(self.subtable_list, rec_base + 4).ok_or(loc_err)? as usize;
        let sub = tail_at(self.subtable_list, sub_off).ok_or(loc_err)?;
        let index_format = u16_at(sub, 0).ok_or(loc_err)?;
        let image_format = u16_at(sub, 2).ok_or(loc_err)?;
        let image_data_off = u32_at(sub, 4).ok_or(loc_err)? as usize;

        let Some(loc) = resolve_index_subtable(sub, index_format, first, last, gid, image_data_off, loc_err)? else {
            return Ok(None);
        };
        let raw = slice_at(self.data, loc.start, loc.len).ok_or(data_err)?;
        decode_image(raw, image_format, loc.shared_metrics, self.bit_depth, data_err).map(Some)
    }

    fn find_subtable_record(&self, gid: GlyphId) -> Option<usize> {
        let count = self.subtable_count as usize;
        for i in 0..count {
            let base = i * INDEX_SUBTABLE_REC_LEN;
            let first = u16_at(self.subtable_list, base)?;
            let last = u16_at(self.subtable_list, base + 2)?;
            if first <= gid.0 && gid.0 <= last {
                return Some(i);
            }
        }
        None
    }
}

struct GlyphLocation {
    start: usize,
    len: usize,
    shared_metrics: Option<(BitmapMetrics, BitmapMetrics)>,
}

fn resolve_index_subtable(
    sub: &[u8],
    index_format: u16,
    first: u16,
    last: u16,
    gid: GlyphId,
    image_data_off: usize,
    err: FontError,
) -> Result<Option<GlyphLocation>, FontError> {
    let glyph_count = (last as usize - first as usize) + 1;
    let rel_idx = (gid.0 - first) as usize;
    match index_format {
        1 => {
            let need = 8usize
                .checked_add((glyph_count + 1).checked_mul(4).ok_or(FontError::Overflow)?)
                .ok_or(FontError::Overflow)?;
            if need > sub.len() {
                return Err(err);
            }
            let a = u32_at(sub, 8 + rel_idx * 4).ok_or(err)? as usize;
            let b = u32_at(sub, 8 + (rel_idx + 1) * 4).ok_or(err)? as usize;
            range_loc(image_data_off, a, b, None, err)
        }
        2 => {
            let image_size = u32_at(sub, 8).ok_or(err)? as usize;
            let metrics = read_big_metrics(sub, 12).ok_or(err)?;
            fixed_loc(image_data_off, rel_idx, image_size, metrics)
        }
        3 => {
            let need = 8usize
                .checked_add((glyph_count + 1).checked_mul(2).ok_or(FontError::Overflow)?)
                .ok_or(FontError::Overflow)?;
            if need > sub.len() {
                return Err(err);
            }
            let a = u16_at(sub, 8 + rel_idx * 2).ok_or(err)? as usize;
            let b = u16_at(sub, 8 + (rel_idx + 1) * 2).ok_or(err)? as usize;
            range_loc(image_data_off, a, b, None, err)
        }
        4 => {
            let num_glyphs = u32_at(sub, 8).ok_or(err)? as usize;
            let need = 12usize
                .checked_add(
                    num_glyphs
                        .checked_add(1)
                        .and_then(|n| n.checked_mul(4))
                        .ok_or(FontError::Overflow)?,
                )
                .ok_or(FontError::Overflow)?;
            if need > sub.len() {
                return Err(err);
            }
            let mut lo = 0usize;
            let mut hi = num_glyphs;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let id = u16_at(sub, 12 + mid * 4).ok_or(err)?;
                match id.cmp(&gid.0) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => {
                        let a = u16_at(sub, 12 + mid * 4 + 2).ok_or(err)? as usize;
                        let b = u16_at(sub, 12 + (mid + 1) * 4 + 2).ok_or(err)? as usize;
                        return range_loc(image_data_off, a, b, None, err);
                    }
                }
            }
            Ok(None)
        }
        5 => {
            let image_size = u32_at(sub, 8).ok_or(err)? as usize;
            let metrics = read_big_metrics(sub, 12).ok_or(err)?;
            let num_glyphs = u32_at(sub, 20).ok_or(err)? as usize;
            let need = 24usize
                .checked_add(num_glyphs.checked_mul(2).ok_or(FontError::Overflow)?)
                .ok_or(FontError::Overflow)?;
            if need > sub.len() {
                return Err(err);
            }
            let mut lo = 0usize;
            let mut hi = num_glyphs;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let id = u16_at(sub, 24 + mid * 2).ok_or(err)?;
                match id.cmp(&gid.0) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => return fixed_loc(image_data_off, mid, image_size, metrics),
                }
            }
            Ok(None)
        }
        _ => Err(FontError::UnsupportedFormat),
    }
}

fn range_loc(
    base: usize,
    a: usize,
    b: usize,
    shared_metrics: Option<(BitmapMetrics, BitmapMetrics)>,
    err: FontError,
) -> Result<Option<GlyphLocation>, FontError> {
    if a == b {
        return Ok(None);
    }
    if b < a {
        return Err(err);
    }
    let start = base.checked_add(a).ok_or(FontError::Overflow)?;
    Ok(Some(GlyphLocation {
        start,
        len: b - a,
        shared_metrics,
    }))
}

fn fixed_loc(
    base: usize,
    index: usize,
    image_size: usize,
    metrics: (BitmapMetrics, BitmapMetrics),
) -> Result<Option<GlyphLocation>, FontError> {
    if image_size == 0 {
        return Ok(None);
    }
    let off = index.checked_mul(image_size).ok_or(FontError::Overflow)?;
    let start = base.checked_add(off).ok_or(FontError::Overflow)?;
    Ok(Some(GlyphLocation {
        start,
        len: image_size,
        shared_metrics: Some(metrics),
    }))
}

fn read_small_metrics(data: &[u8], off: usize) -> Option<BitmapMetrics> {
    let s = slice_at(data, off, 5)?;
    Some(BitmapMetrics {
        height: s[0],
        width: s[1],
        bearing_x: s[2] as i8,
        bearing_y: s[3] as i8,
        advance: s[4],
    })
}

fn read_big_metrics(data: &[u8], off: usize) -> Option<(BitmapMetrics, BitmapMetrics)> {
    let s = slice_at(data, off, 8)?;
    let hori = BitmapMetrics {
        height: s[0],
        width: s[1],
        bearing_x: s[2] as i8,
        bearing_y: s[3] as i8,
        advance: s[4],
    };
    let vert = BitmapMetrics {
        height: s[0],
        width: s[1],
        bearing_x: s[5] as i8,
        bearing_y: s[6] as i8,
        advance: s[7],
    };
    Some((hori, vert))
}

fn min_bitmap_bytes(metrics: BitmapMetrics, bit_depth: u8, format: BitmapDataFormat) -> Option<usize> {
    if bit_depth == 0 {
        return None;
    }
    let h = metrics.height as usize;
    let w = metrics.width as usize;
    let d = bit_depth as usize;
    match format {
        BitmapDataFormat::ByteAligned => h.checked_mul(w.checked_mul(d)?.div_ceil(8)),
        BitmapDataFormat::BitAligned => Some(h.checked_mul(w)?.checked_mul(d)?.div_ceil(8)),
        BitmapDataFormat::Png => Some(0),
    }
}

fn decode_image<'a>(
    raw: &'a [u8],
    image_format: u16,
    shared_metrics: Option<(BitmapMetrics, BitmapMetrics)>,
    bit_depth: u8,
    err: FontError,
) -> Result<BitmapGlyph<'a>, FontError> {
    let (metrics, vert_metrics, format, data) = match image_format {
        1 => (
            read_small_metrics(raw, 0).ok_or(err)?,
            None,
            BitmapDataFormat::ByteAligned,
            &raw[5..],
        ),
        2 => (
            read_small_metrics(raw, 0).ok_or(err)?,
            None,
            BitmapDataFormat::BitAligned,
            &raw[5..],
        ),
        5 => {
            let (h, v) = shared_metrics.ok_or(err)?;
            (h, Some(v), BitmapDataFormat::BitAligned, raw)
        }
        6 => {
            let (h, v) = read_big_metrics(raw, 0).ok_or(err)?;
            (h, Some(v), BitmapDataFormat::ByteAligned, &raw[8..])
        }
        7 => {
            let (h, v) = read_big_metrics(raw, 0).ok_or(err)?;
            (h, Some(v), BitmapDataFormat::BitAligned, &raw[8..])
        }
        17 => {
            let m = read_small_metrics(raw, 0).ok_or(err)?;
            let len = u32_at(raw, 5).ok_or(err)? as usize;
            let png = slice_at(raw, 9, len).ok_or(err)?;
            (m, None, BitmapDataFormat::Png, png)
        }
        18 => {
            let (h, v) = read_big_metrics(raw, 0).ok_or(err)?;
            let len = u32_at(raw, 8).ok_or(err)? as usize;
            let png = slice_at(raw, 12, len).ok_or(err)?;
            (h, Some(v), BitmapDataFormat::Png, png)
        }
        19 => {
            let (h, v) = shared_metrics.ok_or(err)?;
            let len = u32_at(raw, 0).ok_or(err)? as usize;
            let png = slice_at(raw, 4, len).ok_or(err)?;
            (h, Some(v), BitmapDataFormat::Png, png)
        }
        _ => return Err(FontError::UnsupportedFormat),
    };
    if format != BitmapDataFormat::Png {
        let required = min_bitmap_bytes(metrics, bit_depth, format).ok_or(err)?;
        if data.len() < required {
            return Err(err);
        }
    }
    Ok(BitmapGlyph {
        metrics,
        vert_metrics,
        image_format,
        format,
        bit_depth,
        data,
    })
}

/// Zero-copy reader for paired `CBLC`/`CBDT` (color, v3.0) or `EBLC`/`EBDT` (embedded, v2.0) tables.
#[derive(Clone, Copy, Debug)]
pub struct EmbeddedBitmaps<'a> {
    loc_tag: Tag,
    data_tag: Tag,
    loc: &'a [u8],
    data: &'a [u8],
    num_sizes: u32,
}

impl<'a> EmbeddedBitmaps<'a> {
    /// Parses a color bitmap table pair (`CBLC`/`CBDT`, major version 3).
    pub fn parse_color(cblc: &'a [u8], cbdt: &'a [u8]) -> Result<Self, FontError> {
        Self::parse_pair(cblc, cbdt, tags::CBLC, tags::CBDT, 3)
    }

    /// Parses an embedded monochrome/grayscale bitmap table pair (`EBLC`/`EBDT`, major version 2).
    pub fn parse_embedded(eblc: &'a [u8], ebdt: &'a [u8]) -> Result<Self, FontError> {
        Self::parse_pair(eblc, ebdt, tags::EBLC, tags::EBDT, 2)
    }

    fn parse_pair(
        loc: &'a [u8],
        data: &'a [u8],
        loc_tag: Tag,
        data_tag: Tag,
        expected_major: u16,
    ) -> Result<Self, FontError> {
        let loc_err = FontError::InvalidTable(loc_tag);
        let data_err = FontError::InvalidTable(data_tag);
        if loc.len() < 8 {
            return Err(loc_err);
        }
        if data.len() < 4 {
            return Err(data_err);
        }
        let loc_major = u16_at(loc, 0).ok_or(loc_err)?;
        let data_major = u16_at(data, 0).ok_or(data_err)?;
        if loc_major != expected_major || data_major != expected_major {
            return Err(FontError::UnsupportedFormat);
        }
        let num_sizes = u32_at(loc, 4).ok_or(loc_err)?;
        let sizes_end = 8usize
            .checked_add(
                (num_sizes as usize)
                    .checked_mul(BITMAP_SIZE_LEN)
                    .ok_or(FontError::Overflow)?,
            )
            .ok_or(FontError::Overflow)?;
        if sizes_end > loc.len() {
            return Err(loc_err);
        }
        Ok(Self {
            loc_tag,
            data_tag,
            loc,
            data,
            num_sizes,
        })
    }

    #[inline]
    pub const fn strike_count(&self) -> u32 {
        self.num_sizes
    }

    /// Returns the strike at `index`, validating its `IndexSubtableList` slice.
    pub fn strike(&self, index: u32) -> Result<Option<BitmapStrike<'a>>, FontError> {
        if index >= self.num_sizes {
            return Ok(None);
        }
        let loc_err = FontError::InvalidTable(self.loc_tag);
        let base = 8 + index as usize * BITMAP_SIZE_LEN;
        let list_off = u32_at(self.loc, base).ok_or(loc_err)? as usize;
        let list_size = u32_at(self.loc, base + 4).ok_or(loc_err)? as usize;
        let subtable_count = u32_at(self.loc, base + 8).ok_or(loc_err)?;
        let start_glyph_id = GlyphId(u16_at(self.loc, base + 40).ok_or(loc_err)?);
        let end_glyph_id = GlyphId(u16_at(self.loc, base + 42).ok_or(loc_err)?);
        if start_glyph_id > end_glyph_id {
            return Err(loc_err);
        }
        let ppem_x = u8_at(self.loc, base + 44).ok_or(loc_err)?;
        let ppem_y = u8_at(self.loc, base + 45).ok_or(loc_err)?;
        let bit_depth = u8_at(self.loc, base + 46).ok_or(loc_err)?;
        let flags = u8_at(self.loc, base + 47).ok_or(loc_err)? as i8;

        let recs_len = (subtable_count as usize)
            .checked_mul(INDEX_SUBTABLE_REC_LEN)
            .ok_or(FontError::Overflow)?;
        if recs_len > list_size {
            return Err(loc_err);
        }
        let subtable_list = slice_at(self.loc, list_off, list_size).ok_or(loc_err)?;
        Ok(Some(BitmapStrike {
            loc_tag: self.loc_tag,
            data_tag: self.data_tag,
            data: self.data,
            subtable_list,
            subtable_count,
            start_glyph_id,
            end_glyph_id,
            ppem_x,
            ppem_y,
            bit_depth,
            flags,
        }))
    }

    /// Selects the smallest valid strike with `ppem_y >= target_ppem`, or the largest available.
    pub fn best_strike(&self, target_ppem: u16) -> Option<BitmapStrike<'a>> {
        let mut best_ge: Option<BitmapStrike<'a>> = None;
        let mut best_lt: Option<BitmapStrike<'a>> = None;
        for i in 0..self.num_sizes {
            let Ok(Some(s)) = self.strike(i) else {
                continue;
            };
            let p = s.ppem_y as u16;
            if p >= target_ppem {
                if best_ge.is_none_or(|b| p < b.ppem_y as u16) {
                    best_ge = Some(s);
                }
            } else if best_lt.is_none_or(|b| p > b.ppem_y as u16) {
                best_lt = Some(s);
            }
        }
        best_ge.or(best_lt)
    }
}
