#[allow(dead_code)] // Re-exported from `lib.rs` in the follow-up integration PR.
mod brush;
mod paint;
#[allow(dead_code)] // Re-exported from `lib.rs` in the follow-up integration PR.
mod traverse;
#[cfg(test)]
mod traverse_tests;

use core::cmp::Ordering;

use crate::be::{
    F2Dot14, GlyphId, i16_at, slice_at, tags, tail_at, u8_at, u16_at, u24_at, u32_at,
};
use crate::error::FontError;
use crate::hvar::{DeltaSetIndexMap, ItemVariationStore};

pub use brush::{Brush, Point2D};
pub use paint::{Affine2D, ClipBox, ColorLine, ColorStop, CompositeMode, Extend, Paint, PaintRef};
pub use traverse::{ColorPainter, MAX_COLR_NODES};

/// Sentinel `COLR` palette index indicating the caller's current foreground text color.
pub const FOREGROUND_PALETTE_INDEX: u16 = 0xFFFF;
/// Recommended maximum traversal depth for `COLR` v1 `Paint` trees.
pub const MAX_COLR_DEPTH: usize = 64;

/// Unpremultiplied 8-bit sRGBA color decoded from a `CPAL` BGRA record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

/// Iterator over [`Rgba8`] entries belonging to a single `CPAL` palette.
#[derive(Clone, Debug)]
pub struct PaletteIter<'a> {
    records: &'a [u8],
    index: usize,
    count: usize,
}

impl Iterator for PaletteIter<'_> {
    type Item = Rgba8;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.count {
            return None;
        }
        let base = self.index * 4;
        let b = u8_at(self.records, base)?;
        let g = u8_at(self.records, base + 1)?;
        let r = u8_at(self.records, base + 2)?;
        let a = u8_at(self.records, base + 3)?;
        self.index += 1;
        Some(Rgba8 { r, g, b, a })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.count.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for PaletteIter<'_> {}

/// Zero-copy `CPAL` (color palette) table reader (v0 header; v1 extends v0 identically).
#[derive(Clone, Copy, Debug)]
pub struct Cpal<'a> {
    version: u16,
    num_palette_entries: u16,
    num_palettes: u16,
    num_color_records: u16,
    color_records: &'a [u8],
    palette_indices: &'a [u8],
}

impl<'a> Cpal<'a> {
    /// Parses a `CPAL` table (version 0 or 1) from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::CPAL);
        if data.len() < 12 {
            return Err(err);
        }
        let version = u16_at(data, 0).ok_or(err)?;
        if version > 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let num_palette_entries = u16_at(data, 2).ok_or(err)?;
        let num_palettes = u16_at(data, 4).ok_or(err)?;
        let num_color_records = u16_at(data, 6).ok_or(err)?;
        let records_off = u32_at(data, 8).ok_or(err)? as usize;
        let indices_len = (num_palettes as usize)
            .checked_mul(2)
            .ok_or(FontError::Overflow)?;
        let palette_indices = slice_at(data, 12, indices_len).ok_or(err)?;
        let records_len = (num_color_records as usize)
            .checked_mul(4)
            .ok_or(FontError::Overflow)?;
        let color_records = slice_at(data, records_off, records_len).ok_or(err)?;
        Ok(Self {
            version,
            num_palette_entries,
            num_palettes,
            num_color_records,
            color_records,
            palette_indices,
        })
    }

    #[inline]
    pub const fn version(&self) -> u16 {
        self.version
    }

    #[inline]
    pub const fn num_palette_entries(&self) -> u16 {
        self.num_palette_entries
    }

    #[inline]
    pub const fn num_palettes(&self) -> u16 {
        self.num_palettes
    }

    /// Returns the RGBA color at `(palette_index, entry_index)` converted from BGRA.
    pub fn color(&self, palette_index: u16, entry_index: u16) -> Option<Rgba8> {
        if palette_index >= self.num_palettes || entry_index >= self.num_palette_entries {
            return None;
        }
        let first = u16_at(self.palette_indices, palette_index as usize * 2)? as usize;
        let idx = first.checked_add(entry_index as usize)?;
        if idx >= self.num_color_records as usize {
            return None;
        }
        let base = idx * 4;
        Some(Rgba8 {
            r: u8_at(self.color_records, base + 2)?,
            g: u8_at(self.color_records, base + 1)?,
            b: u8_at(self.color_records, base)?,
            a: u8_at(self.color_records, base + 3)?,
        })
    }

    /// Returns the raw `CPAL` `ColorRecord` bytes (`num_palette_entries * 4`, in BGRA order) for
    /// `palette_index`, or `None` if out of bounds.
    pub fn palette_slice(&self, palette_index: u16) -> Option<&'a [u8]> {
        if palette_index >= self.num_palettes {
            return None;
        }
        let first = u16_at(self.palette_indices, palette_index as usize * 2)? as usize;
        let count = self.num_palette_entries as usize;
        if first.checked_add(count)? > self.num_color_records as usize {
            return None;
        }
        slice_at(self.color_records, first * 4, count * 4)
    }

    /// Iterates over all RGBA entries in `palette_index`.
    pub fn palette(&self, palette_index: u16) -> Option<PaletteIter<'a>> {
        let records = self.palette_slice(palette_index)?;
        Some(PaletteIter {
            records,
            index: 0,
            count: self.num_palette_entries as usize,
        })
    }
}

/// Single colored glyph layer in a `COLR` v0 base-glyph stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColrLayer {
    pub glyph: GlyphId,
    /// `CPAL` palette entry index, or [`FOREGROUND_PALETTE_INDEX`] (`0xFFFF`).
    pub palette_index: u16,
}

/// Iterator over [`ColrLayer`] entries for a `COLR` v0 base glyph.
#[derive(Clone, Debug)]
pub struct ColrLayerIter<'a> {
    records: &'a [u8],
    index: usize,
    count: usize,
}

impl Iterator for ColrLayerIter<'_> {
    type Item = ColrLayer;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.count {
            return None;
        }
        let base = self.index * 4;
        let glyph = GlyphId(u16_at(self.records, base)?);
        let palette_index = u16_at(self.records, base + 2)?;
        self.index += 1;
        Some(ColrLayer { glyph, palette_index })
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.count.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for ColrLayerIter<'_> {}

/// Zero-copy `COLR` (color glyph) table reader supporting both v0 layer stacks and v1 paint graphs.
#[derive(Clone, Copy, Debug)]
pub struct Colr<'a> {
    data: &'a [u8],
    version: u16,
    base_records: &'a [u8],
    num_base_records: usize,
    layer_records: &'a [u8],
    num_layer_records: usize,
    base_glyph_list_off: usize,
    layer_list_off: usize,
    clip_list_off: usize,
    var_index_map: Option<DeltaSetIndexMap<'a>>,
    ivs: Option<ItemVariationStore<'a>>,
}

impl<'a> Colr<'a> {
    /// Parses a `COLR` table (version 0 or 1) from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::COLR);
        if data.len() < 14 {
            return Err(err);
        }
        let version = u16_at(data, 0).ok_or(err)?;
        if version > 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let num_base_records = u16_at(data, 2).ok_or(err)? as usize;
        let base_off = u32_at(data, 4).ok_or(err)? as usize;
        let layer_off = u32_at(data, 8).ok_or(err)? as usize;
        let num_layer_records = u16_at(data, 12).ok_or(err)? as usize;
        let base_records = if num_base_records == 0 {
            &[]
        } else {
            slice_at(data, base_off, num_base_records.checked_mul(6).ok_or(FontError::Overflow)?)
                .ok_or(err)?
        };
        let layer_records = if num_layer_records == 0 {
            &[]
        } else {
            slice_at(data, layer_off, num_layer_records.checked_mul(4).ok_or(FontError::Overflow)?)
                .ok_or(err)?
        };

        let (mut bgl_off, mut ll_off, mut cl_off, mut vim, mut ivs) = (0, 0, 0, None, None);
        if version == 1 {
            if data.len() < 34 {
                return Err(err);
            }
            bgl_off = u32_at(data, 14).ok_or(err)? as usize;
            ll_off = u32_at(data, 18).ok_or(err)? as usize;
            cl_off = u32_at(data, 22).ok_or(err)? as usize;
            let vim_off = u32_at(data, 26).ok_or(err)? as usize;
            let ivs_off = u32_at(data, 30).ok_or(err)? as usize;
            if bgl_off != 0 && tail_at(data, bgl_off).is_none() {
                return Err(err);
            }
            if ll_off != 0 && tail_at(data, ll_off).is_none() {
                return Err(err);
            }
            if cl_off != 0 && tail_at(data, cl_off).is_none() {
                return Err(err);
            }
            if vim_off != 0 {
                let slice = tail_at(data, vim_off).ok_or(err)?;
                vim = Some(DeltaSetIndexMap::parse(slice).map_err(|_| err)?);
            }
            if ivs_off != 0 {
                let slice = tail_at(data, ivs_off).ok_or(err)?;
                ivs = Some(ItemVariationStore::parse_with_tag(slice, tags::COLR)?);
            }
        }
        Ok(Self {
            data,
            version,
            base_records,
            num_base_records,
            layer_records,
            num_layer_records,
            base_glyph_list_off: bgl_off,
            layer_list_off: ll_off,
            clip_list_off: cl_off,
            var_index_map: vim,
            ivs,
        })
    }

    #[inline]
    pub const fn version(&self) -> u16 {
        self.version
    }

    /// Returns an iterator over `COLR` v0 colored layers for `gid`, if present.
    pub fn v0_layers(&self, gid: GlyphId) -> Option<ColrLayerIter<'a>> {
        let mut lo = 0usize;
        let mut hi = self.num_base_records;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let base = mid * 6;
            match u16_at(self.base_records, base)?.cmp(&gid.0) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => {
                    let first = u16_at(self.base_records, base + 2)? as usize;
                    let count = u16_at(self.base_records, base + 4)? as usize;
                    if first.checked_add(count)? > self.num_layer_records {
                        return None;
                    }
                    let records = slice_at(self.layer_records, first * 4, count * 4)?;
                    return Some(ColrLayerIter { records, index: 0, count });
                }
            }
        }
        None
    }

    /// Returns the root `COLR` v1 [`PaintRef`] for `gid`, if present.
    pub fn v1_paint_ref(&self, gid: GlyphId) -> Option<PaintRef> {
        if self.version < 1 || self.base_glyph_list_off == 0 {
            return None;
        }
        let list = tail_at(self.data, self.base_glyph_list_off)?;
        let count = u32_at(list, 0)? as usize;
        let records = slice_at(list, 4, count.checked_mul(6)?)?;
        let mut lo = 0usize;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let base = mid * 6;
            match u16_at(records, base)?.cmp(&gid.0) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => {
                    let rel = u32_at(records, base + 2)? as usize;
                    let abs = self.base_glyph_list_off.checked_add(rel)?;
                    return (abs < self.data.len()).then_some(PaintRef::new(abs));
                }
            }
        }
        None
    }

    /// Returns the `index`-th [`PaintRef`] from the `COLR` v1 `LayerList`.
    pub fn v1_layer(&self, index: u32) -> Option<PaintRef> {
        if self.version < 1 || self.layer_list_off == 0 {
            return None;
        }
        let list = tail_at(self.data, self.layer_list_off)?;
        let count = u32_at(list, 0)?;
        if index >= count {
            return None;
        }
        let off = (index as usize).checked_mul(4)?.checked_add(4)?;
        let rel = u32_at(list, off)? as usize;
        let abs = self.layer_list_off.checked_add(rel)?;
        (abs < self.data.len()).then_some(PaintRef::new(abs))
    }

    /// Returns the `COLR` v1 [`ClipBox`] for `gid` at normalized `coords`, if present.
    pub fn v1_clip_box(&self, gid: GlyphId, coords: &[F2Dot14]) -> Option<ClipBox> {
        if self.version < 1 || self.clip_list_off == 0 {
            return None;
        }
        let list = tail_at(self.data, self.clip_list_off)?;
        if u8_at(list, 0) != Some(1) {
            return None;
        }
        let count = u32_at(list, 1)? as usize;
        let clips = slice_at(list, 5, count.checked_mul(7)?)?;
        let mut lo = 0usize;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if u16_at(clips, mid * 7 + 2)? < gid.0 {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo >= count || gid.0 < u16_at(clips, lo * 7)? {
            return None;
        }
        let box_slice = tail_at(list, u24_at(clips, lo * 7 + 4)? as usize)?;
        let fmt = u8_at(box_slice, 0)?;
        let mut x_min = i16_at(box_slice, 1)? as f32;
        let mut y_min = i16_at(box_slice, 3)? as f32;
        let mut x_max = i16_at(box_slice, 5)? as f32;
        let mut y_max = i16_at(box_slice, 7)? as f32;
        if fmt == 2 {
            let vb = u32_at(box_slice, 9)?;
            x_min += self.var_delta(vb, 0, coords);
            y_min += self.var_delta(vb, 1, coords);
            x_max += self.var_delta(vb, 2, coords);
            y_max += self.var_delta(vb, 3, coords);
        } else if fmt != 1 {
            return None;
        }
        Some(ClipBox { x_min, y_min, x_max, y_max })
    }

    /// Decodes a `COLR` v1 [`Paint`] node referenced by `paint` at normalized `coords`.
    #[inline]
    pub fn v1_paint(&self, paint: PaintRef, coords: &[F2Dot14]) -> Result<Paint<'a>, FontError> {
        paint::decode_paint(self.data, self.var_index_map, self.ivs, paint, coords)
    }

    #[inline]
    fn var_delta(&self, base: u32, idx: u32, coords: &[F2Dot14]) -> f32 {
        paint::var_delta(self.var_index_map, self.ivs, base, idx, coords)
    }
}