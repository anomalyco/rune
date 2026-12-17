use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::be::{
    F2Dot14, GlyphId, Tag, f2dot14_at, i16_at, i32_at, slice_at, tags, tail_at, try_reserve, u8_at,
    u16_at, u32_at,
};
use crate::error::FontError;

const LONG_WORDS: u16 = 0x8000;
const WORD_DELTA_COUNT_MASK: u16 = 0x7FFF;

/// Zero-copy OpenType `DeltaSetIndexMap` (formats 0 and 1).
#[derive(Clone, Copy, Debug)]
pub struct DeltaSetIndexMap<'a> {
    entries: &'a [u8],
    map_count: u32,
    entry_size: usize,
    inner_bits: u32,
    inner_mask: u32,
}

impl<'a> DeltaSetIndexMap<'a> {
    /// Parses a `DeltaSetIndexMap` table from its start slice.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        Self::parse_with_tag(data, tags::HVAR)
    }

    pub(crate) fn parse_with_tag(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let format = u8_at(data, 0).ok_or(err)?;
        let entry_format = u8_at(data, 1).ok_or(err)?;
        let (map_count, header_len) = match format {
            0 => (u16_at(data, 2).ok_or(err)? as u32, 4usize),
            1 => (u32_at(data, 2).ok_or(err)?, 6usize),
            _ => return Err(FontError::UnsupportedFormat),
        };
        let inner_bits = ((entry_format & 0x0F) + 1) as u32;
        let entry_size = (((entry_format >> 4) & 0x03) + 1) as usize;
        let inner_mask = (1u32 << inner_bits) - 1;
        let entries_len = (map_count as usize)
            .checked_mul(entry_size)
            .ok_or(FontError::Overflow)?;
        let entries = slice_at(data, header_len, entries_len).ok_or(err)?;
        Ok(Self {
            entries,
            map_count,
            entry_size,
            inner_bits,
            inner_mask,
        })
    }

    /// Returns `true` when the map contains zero entries.
    #[inline]
    pub(crate) const fn is_empty(&self) -> bool {
        self.map_count == 0
    }

    /// Maps an input index (such as a glyph ID) to `(outer_index, inner_index)`.
    pub fn get(&self, index: u32) -> (u16, u16) {
        if self.map_count == 0 {
            return (0, 0);
        }
        let clamped = index.min(self.map_count - 1) as usize;
        let base = clamped * self.entry_size;
        let Some(bytes) = slice_at(self.entries, base, self.entry_size) else {
            return (0, 0);
        };
        let mut raw = 0u32;
        for &b in bytes {
            raw = (raw << 8) | b as u32;
        }
        let outer = (raw >> self.inner_bits) as u16;
        let inner = (raw & self.inner_mask) as u16;
        (outer, inner)
    }
}

/// Zero-copy OpenType `ItemVariationStore` (format 1).
#[derive(Clone, Copy, Debug)]
pub struct ItemVariationStore<'a> {
    data: &'a [u8],
    axis_count: u16,
    region_count: u16,
    regions: &'a [u8],
    data_count: u16,
}

impl<'a> ItemVariationStore<'a> {
    /// Parses an `ItemVariationStore` from its start slice.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        Self::parse_with_tag(data, tags::HVAR)
    }

    /// Parses an `ItemVariationStore` tagging validation errors with `tag`.
    pub(crate) fn parse_with_tag(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if data.len() < 8 {
            return Err(err);
        }
        let format = u16_at(data, 0).ok_or(err)?;
        if format != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let region_list_off = u32_at(data, 2).ok_or(err)? as usize;
        let data_count = u16_at(data, 6).ok_or(err)?;
        let offsets_end = 8usize
            .checked_add((data_count as usize).checked_mul(4).ok_or(FontError::Overflow)?)
            .ok_or(FontError::Overflow)?;
        if offsets_end > data.len() {
            return Err(err);
        }
        let region_list = tail_at(data, region_list_off).ok_or(err)?;
        let axis_count = u16_at(region_list, 0).ok_or(err)?;
        let region_count = u16_at(region_list, 2).ok_or(err)?;
        let regions_len = (axis_count as usize)
            .checked_mul(region_count as usize)
            .and_then(|n| n.checked_mul(6))
            .ok_or(FontError::Overflow)?;
        let regions = slice_at(region_list, 4, regions_len).ok_or(err)?;
        Ok(Self {
            data,
            axis_count,
            region_count,
            regions,
            data_count,
        })
    }

    /// Evaluates the scalar weight of `region_index` at normalized `coords`.
    pub fn region_scalar(&self, region_index: u16, coords: &[F2Dot14]) -> f32 {
        if region_index >= self.region_count {
            return 0.0;
        }
        let mut scalar = 1.0f32;
        let region_stride = self.axis_count as usize * 6;
        let base = region_index as usize * region_stride;
        for axis in 0..self.axis_count as usize {
            let off = base + axis * 6;
            let (Some(start), Some(peak), Some(end)) = (
                f2dot14_at(self.regions, off).map(F2Dot14::to_f32),
                f2dot14_at(self.regions, off + 2).map(F2Dot14::to_f32),
                f2dot14_at(self.regions, off + 4).map(F2Dot14::to_f32),
            ) else {
                return 0.0;
            };
            if peak == 0.0 || start > peak || peak > end || (start < 0.0 && end > 0.0) {
                continue;
            }
            let coord = coords.get(axis).copied().unwrap_or(F2Dot14::ZERO).to_f32();
            match coord.total_cmp(&peak) {
                Ordering::Equal => continue,
                Ordering::Less => {
                    if coord <= start {
                        return 0.0;
                    }
                    scalar = (scalar * (coord - start)) / (peak - start);
                }
                Ordering::Greater => {
                    if coord >= end {
                        return 0.0;
                    }
                    scalar = (scalar * (end - coord)) / (end - peak);
                }
            }
        }
        scalar
    }

    /// Fills `out` with region scalars for `ItemVariationData[outer]`, returning its region count.
    pub(crate) fn region_scalars(
        &self,
        outer: u16,
        coords: &[F2Dot14],
        out: &mut Vec<f32>,
    ) -> Result<Option<usize>, FontError> {
        out.clear();
        if outer >= self.data_count {
            return Ok(None);
        }
        let Some(sub_off) = u32_at(self.data, 8 + outer as usize * 4).map(|o| o as usize) else {
            return Ok(None);
        };
        if sub_off == 0 {
            return Ok(Some(0));
        }
        let Some(sub) = tail_at(self.data, sub_off) else {
            return Ok(None);
        };
        let Some(count) = u16_at(sub, 4).map(|c| c as usize) else {
            return Ok(None);
        };
        let Some(indices) = count.checked_mul(2).and_then(|n| slice_at(sub, 6, n)) else {
            return Ok(None);
        };
        try_reserve(out, count)?;
        for r in 0..count {
            let region_idx = u16_at(indices, r * 2).unwrap_or(u16::MAX);
            out.push(if coords.is_empty() {
                0.0
            } else {
                self.region_scalar(region_idx, coords)
            });
        }
        Ok(Some(count))
    }

    /// Computes the accumulated delta for `(outer, inner)` at normalized `coords`.
    pub fn compute_delta(&self, outer: u16, inner: u16, coords: &[F2Dot14]) -> f32 {
        self.compute_delta_f64(outer, inner, coords) as f32
    }

    /// Computes the accumulated delta for `(outer, inner)` with `f64` accumulation (matching
    /// `read-fonts-0.41.0/src/tables/variations.rs:1517-1545`).
    pub(crate) fn compute_delta_f64(&self, outer: u16, inner: u16, coords: &[F2Dot14]) -> f64 {
        if outer >= self.data_count || coords.is_empty() {
            return 0.0;
        }
        let Some(sub_off) = u32_at(self.data, 8 + outer as usize * 4).map(|o| o as usize) else {
            return 0.0;
        };
        if sub_off == 0 {
            return 0.0;
        }
        let Some(sub) = tail_at(self.data, sub_off) else {
            return 0.0;
        };
        let (Some(item_count), Some(word_delta_raw), Some(region_idx_count)) = (
            u16_at(sub, 0),
            u16_at(sub, 2),
            u16_at(sub, 4).map(|c| c as usize),
        ) else {
            return 0.0;
        };
        if inner >= item_count {
            return 0.0;
        }
        let is_long = (word_delta_raw & LONG_WORDS) != 0;
        let word_count = (word_delta_raw & WORD_DELTA_COUNT_MASK) as usize;
        if word_count > region_idx_count {
            return 0.0;
        }
        let short_count = region_idx_count - word_count;
        let (wide_size, narrow_size) = if is_long { (4usize, 2usize) } else { (2, 1) };
        let Some(row_size) = word_count
            .checked_mul(wide_size)
            .and_then(|w| w.checked_add(short_count.checked_mul(narrow_size)?))
        else {
            return 0.0;
        };
        let Some(sets_off) = region_idx_count
            .checked_mul(2)
            .and_then(|n| 6usize.checked_add(n))
        else {
            return 0.0;
        };
        let Some(row_off) = (inner as usize)
            .checked_mul(row_size)
            .and_then(|o| sets_off.checked_add(o))
        else {
            return 0.0;
        };
        let Some(row) = slice_at(sub, row_off, row_size) else {
            return 0.0;
        };

        let mut total = 0.0f64;
        let mut pos = 0usize;
        for r in 0..region_idx_count {
            let delta = if r < word_count {
                let v = if is_long {
                    i32_at(row, pos).unwrap_or(0)
                } else {
                    i16_at(row, pos).unwrap_or(0) as i32
                };
                pos += wide_size;
                v
            } else {
                let v = if is_long {
                    i16_at(row, pos).unwrap_or(0) as i32
                } else {
                    row.get(pos).copied().unwrap_or(0) as i8 as i32
                };
                pos += narrow_size;
                v
            };
            if delta == 0 {
                continue;
            }
            let Some(region_idx) = u16_at(sub, 6 + r * 2) else {
                return 0.0;
            };
            let scalar = self.region_scalar(region_idx, coords);
            total += delta as f64 * scalar as f64;
        }
        total
    }
}

/// Zero-copy `HVAR` (horizontal metrics variations) table reader.
#[derive(Clone, Copy, Debug)]
pub struct Hvar<'a> {
    store: ItemVariationStore<'a>,
    advance_map: Option<DeltaSetIndexMap<'a>>,
    lsb_map: Option<DeltaSetIndexMap<'a>>,
}

impl<'a> Hvar<'a> {
    /// Parses an `HVAR` table (version 1.0).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::HVAR);
        if data.len() < 20 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let ivs_off = u32_at(data, 4).ok_or(err)? as usize;
        let adv_off = u32_at(data, 8).ok_or(err)? as usize;
        let lsb_off = u32_at(data, 12).ok_or(err)? as usize;
        let store = ItemVariationStore::parse(tail_at(data, ivs_off).ok_or(err)?)?;
        let advance_map = if adv_off != 0 {
            Some(DeltaSetIndexMap::parse(tail_at(data, adv_off).ok_or(err)?)?)
        } else {
            None
        };
        let lsb_map = if lsb_off != 0 {
            Some(DeltaSetIndexMap::parse(tail_at(data, lsb_off).ok_or(err)?)?)
        } else {
            None
        };
        Ok(Self {
            store,
            advance_map,
            lsb_map,
        })
    }

    /// Returns the advance-width delta in font units for `gid` at normalized `coords`.
    pub fn advance_delta(&self, gid: GlyphId, coords: &[F2Dot14]) -> f32 {
        let (outer, inner) = match self.advance_map {
            Some(map) => map.get(gid.0 as u32),
            None => (0, gid.0),
        };
        self.store.compute_delta(outer, inner, coords)
    }

    /// Returns the left-side-bearing delta if an explicit `lsbMap` is present in `HVAR`.
    pub fn lsb_delta(&self, gid: GlyphId, coords: &[F2Dot14]) -> Option<f32> {
        let map = self.lsb_map?;
        let (outer, inner) = map.get(gid.0 as u32);
        Some(self.store.compute_delta(outer, inner, coords))
    }
}