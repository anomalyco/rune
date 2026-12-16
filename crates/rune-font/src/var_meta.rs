use core::cmp::Ordering;

use crate::be::{
    F2Dot14, Fixed, GlyphId, Tag, fixed_at, slice_at, tags, tail_at, u16_at, u32_at,
};
use crate::error::FontError;
use crate::hvar::{DeltaSetIndexMap, ItemVariationStore};

/// Flags stored in `STAT` `AxisValue` subtables (OpenType `STAT` §Axis Value Table Flags).
pub mod axis_value_flags {
    /// Designates an axis value that is an older sibling font attribute (e.g. Regular).
    pub const OLDER_SIBLING_FONT_ATTRIBUTE: u16 = 0x0001;
    /// Allows the axis value's name to be elided when forming a font style name.
    pub const ELIDABLE_AXIS_VALUE_NAME: u16 = 0x0002;
}

/// Single design-axis declaration from a `STAT` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DesignAxisRecord {
    pub tag: Tag,
    pub axis_name_id: u16,
    pub axis_ordering: u16,
}

/// Single `(axis_index, value)` pair inside a `STAT` format-4 `AxisValue` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AxisValuePair {
    pub axis_index: u16,
    pub value: Fixed,
}

/// Zero-copy slice of `(axis_index, value)` records in a `STAT` format-4 `AxisValue` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AxisValuePairs<'a> {
    data: &'a [u8],
    count: u16,
}

impl AxisValuePairs<'_> {
    /// Returns the number of axis-value records.
    #[inline]
    pub const fn len(&self) -> u16 {
        self.count
    }

    /// Returns `true` when this format-4 table contains zero axis-value records.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Returns the record at `index`, if in range.
    #[inline]
    pub fn get(&self, index: u16) -> Option<AxisValuePair> {
        if index >= self.count {
            return None;
        }
        let base = index as usize * 6;
        Some(AxisValuePair {
            axis_index: u16_at(self.data, base)?,
            value: fixed_at(self.data, base + 2)?,
        })
    }

    /// Iterates over all axis-value records in declaration order.
    pub fn iter(&self) -> impl Iterator<Item = AxisValuePair> + '_ {
        (0..self.count).filter_map(|i| self.get(i))
    }
}

/// Decoded `STAT` `AxisValue` subtable (formats 1 through 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AxisValue<'a> {
    /// Format 1: single discrete coordinate on one design axis.
    Format1 {
        axis_index: u16,
        flags: u16,
        value_name_id: u16,
        value: Fixed,
    },
    /// Format 2: nominal coordinate with an inclusive `[range_min, range_max]` range.
    Format2 {
        axis_index: u16,
        flags: u16,
        value_name_id: u16,
        nominal_value: Fixed,
        range_min_value: Fixed,
        range_max_value: Fixed,
    },
    /// Format 3: single coordinate with a style-linked coordinate (e.g. Regular -> Bold).
    Format3 {
        axis_index: u16,
        flags: u16,
        value_name_id: u16,
        value: Fixed,
        linked_value: Fixed,
    },
    /// Format 4: combination of coordinates across multiple design axes.
    Format4 {
        flags: u16,
        value_name_id: u16,
        values: AxisValuePairs<'a>,
    },
}

impl AxisValue<'_> {
    /// Returns the OpenType `name` table ID describing this axis value.
    #[inline]
    pub const fn value_name_id(&self) -> u16 {
        match *self {
            Self::Format1 { value_name_id, .. }
            | Self::Format2 { value_name_id, .. }
            | Self::Format3 { value_name_id, .. }
            | Self::Format4 { value_name_id, .. } => value_name_id,
        }
    }

    /// Returns the `axis_value_flags` bitfield for this entry.
    #[inline]
    pub const fn flags(&self) -> u16 {
        match *self {
            Self::Format1 { flags, .. }
            | Self::Format2 { flags, .. }
            | Self::Format3 { flags, .. }
            | Self::Format4 { flags, .. } => flags,
        }
    }
}

/// Zero-copy `STAT` (style attributes) table reader (versions 1.0–1.2).
#[derive(Clone, Copy, Debug)]
pub struct Stat<'a> {
    minor_version: u16,
    design_axes: &'a [u8],
    design_axis_count: u16,
    design_axis_size: u16,
    axis_value_array: &'a [u8],
    axis_value_count: u16,
    elided_fallback_name_id: Option<u16>,
}

impl<'a> Stat<'a> {
    /// Parses a `STAT` table (versions 1.0 through 1.2).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::STAT);
        if data.len() < 18 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let minor_version = u16_at(data, 2).ok_or(err)?;
        let design_axis_size = u16_at(data, 4).ok_or(err)?;
        let design_axis_count = u16_at(data, 6).ok_or(err)?;
        let design_axes_off = u32_at(data, 8).ok_or(err)? as usize;
        let axis_value_count = u16_at(data, 12).ok_or(err)?;
        let axis_values_off = u32_at(data, 14).ok_or(err)? as usize;
        let elided_fallback_name_id = if minor_version >= 1 {
            Some(u16_at(data, 18).ok_or(err)?)
        } else {
            None
        };

        let design_axes = if design_axis_count > 0 {
            if design_axis_size < 8 {
                return Err(err);
            }
            let len = (design_axis_count as usize)
                .checked_mul(design_axis_size as usize)
                .ok_or(FontError::Overflow)?;
            slice_at(data, design_axes_off, len).ok_or(err)?
        } else {
            &[]
        };

        let axis_value_array = if axis_value_count > 0 {
            let tail = tail_at(data, axis_values_off).ok_or(err)?;
            let offsets_len = (axis_value_count as usize)
                .checked_mul(2)
                .ok_or(FontError::Overflow)?;
            if offsets_len > tail.len() {
                return Err(err);
            }
            tail
        } else {
            &[]
        };

        Ok(Self {
            minor_version,
            design_axes,
            design_axis_count,
            design_axis_size,
            axis_value_array,
            axis_value_count,
            elided_fallback_name_id,
        })
    }

    #[inline]
    pub const fn minor_version(&self) -> u16 {
        self.minor_version
    }

    #[inline]
    pub const fn design_axis_count(&self) -> u16 {
        self.design_axis_count
    }

    #[inline]
    pub const fn axis_value_count(&self) -> u16 {
        self.axis_value_count
    }

    #[inline]
    pub const fn elided_fallback_name_id(&self) -> Option<u16> {
        self.elided_fallback_name_id
    }

    /// Returns the design axis record at `index`, if in range.
    pub fn design_axis(&self, index: u16) -> Option<DesignAxisRecord> {
        if index >= self.design_axis_count {
            return None;
        }
        let base = index as usize * self.design_axis_size as usize;
        Some(DesignAxisRecord {
            tag: Tag::from_u32(u32_at(self.design_axes, base)?),
            axis_name_id: u16_at(self.design_axes, base + 4)?,
            axis_ordering: u16_at(self.design_axes, base + 6)?,
        })
    }

    /// Iterates over all design axis records in table order.
    pub fn design_axes(&self) -> impl Iterator<Item = DesignAxisRecord> + '_ {
        (0..self.design_axis_count).filter_map(|i| self.design_axis(i))
    }

    /// Parses and returns the `AxisValue` subtable at `index`.
    pub fn axis_value(&self, index: u16) -> Result<Option<AxisValue<'a>>, FontError> {
        if index >= self.axis_value_count {
            return Ok(None);
        }
        let err = FontError::InvalidTable(tags::STAT);
        let off = u16_at(self.axis_value_array, index as usize * 2).ok_or(err)? as usize;
        let sub = tail_at(self.axis_value_array, off).ok_or(err)?;
        let format = u16_at(sub, 0).ok_or(err)?;
        let decoded = match format {
            1 => AxisValue::Format1 {
                axis_index: u16_at(sub, 2).ok_or(err)?,
                flags: u16_at(sub, 4).ok_or(err)?,
                value_name_id: u16_at(sub, 6).ok_or(err)?,
                value: fixed_at(sub, 8).ok_or(err)?,
            },
            2 => AxisValue::Format2 {
                axis_index: u16_at(sub, 2).ok_or(err)?,
                flags: u16_at(sub, 4).ok_or(err)?,
                value_name_id: u16_at(sub, 6).ok_or(err)?,
                nominal_value: fixed_at(sub, 8).ok_or(err)?,
                range_min_value: fixed_at(sub, 12).ok_or(err)?,
                range_max_value: fixed_at(sub, 16).ok_or(err)?,
            },
            3 => AxisValue::Format3 {
                axis_index: u16_at(sub, 2).ok_or(err)?,
                flags: u16_at(sub, 4).ok_or(err)?,
                value_name_id: u16_at(sub, 6).ok_or(err)?,
                value: fixed_at(sub, 8).ok_or(err)?,
                linked_value: fixed_at(sub, 12).ok_or(err)?,
            },
            4 => {
                let count = u16_at(sub, 2).ok_or(err)?;
                let flags = u16_at(sub, 4).ok_or(err)?;
                let value_name_id = u16_at(sub, 6).ok_or(err)?;
                let bytes_len = (count as usize).checked_mul(6).ok_or(FontError::Overflow)?;
                let records = slice_at(sub, 8, bytes_len).ok_or(err)?;
                AxisValue::Format4 {
                    flags,
                    value_name_id,
                    values: AxisValuePairs {
                        data: records,
                        count,
                    },
                }
            }
            _ => return Err(FontError::UnsupportedFormat),
        };
        Ok(Some(decoded))
    }

    /// Finds the first single-axis `AxisValue` matching `axis_tag` and `value` (exact for formats
    /// 1/3, inclusive `[range_min, range_max]` for format 2, preferring exact nominal match).
    pub fn match_axis_value(&self, axis_tag: Tag, value: f32) -> Option<AxisValue<'a>> {
        if !value.is_finite() {
            return None;
        }
        let target_idx = (0..self.design_axis_count)
            .find(|&i| self.design_axis(i).is_some_and(|a| a.tag == axis_tag))?;
        let scaled = if value == 0.0 { 0.0 } else { (value as f64) * 65536.0 };
        let target = if scaled >= i32::MIN as f64 && scaled <= i32::MAX as f64 {
            let raw = scaled as i32;
            (scaled.total_cmp(&(raw as f64)) == Ordering::Equal).then_some(Fixed(raw))
        } else {
            None
        };
        let is_near = |v: Fixed| -> bool {
            let d = v.0 as f64 - scaled;
            d >= -1.0 && d <= 1.0
        };
        let mut near_hit = None;
        let mut range_hit = None;
        for i in 0..self.axis_value_count {
            let Ok(Some(av)) = self.axis_value(i) else {
                continue;
            };
            match av {
                AxisValue::Format1 { axis_index, value: v, .. }
                | AxisValue::Format3 { axis_index, value: v, .. }
                    if axis_index == target_idx =>
                {
                    if target == Some(v) {
                        return Some(av);
                    }
                    if near_hit.is_none() && is_near(v) {
                        near_hit = Some(av);
                    }
                }
                AxisValue::Format2 {
                    axis_index,
                    nominal_value,
                    range_min_value,
                    range_max_value,
                    ..
                } if axis_index == target_idx => {
                    if target == Some(nominal_value) {
                        return Some(av);
                    }
                    if near_hit.is_none() && is_near(nominal_value) {
                        near_hit = Some(av);
                    }
                    let lo = range_min_value.0 as f64;
                    let hi = range_max_value.0 as f64;
                    if range_hit.is_none() && lo <= scaled && scaled <= hi {
                        range_hit = Some(av);
                    }
                }
                _ => {}
            }
        }
        near_hit.or(range_hit)
    }
}

/// Zero-copy `VVAR` (vertical metrics variations) table reader.
#[derive(Clone, Copy, Debug)]
pub struct Vvar<'a> {
    store: ItemVariationStore<'a>,
    advance_map: Option<DeltaSetIndexMap<'a>>,
    tsb_map: Option<DeltaSetIndexMap<'a>>,
    bsb_map: Option<DeltaSetIndexMap<'a>>,
    vorg_map: Option<DeltaSetIndexMap<'a>>,
}

impl<'a> Vvar<'a> {
    /// Parses a `VVAR` table (version 1.0).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::VVAR);
        if data.len() < 24 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let ivs_off = u32_at(data, 4).ok_or(err)? as usize;
        let store = ItemVariationStore::parse_with_tag(tail_at(data, ivs_off).ok_or(err)?, tags::VVAR)?;
        let parse_map = |off_pos: usize| -> Result<Option<DeltaSetIndexMap<'a>>, FontError> {
            let off = u32_at(data, off_pos).ok_or(err)? as usize;
            if off == 0 {
                return Ok(None);
            }
            DeltaSetIndexMap::parse_with_tag(tail_at(data, off).ok_or(err)?, tags::VVAR).map(Some)
        };
        Ok(Self {
            store,
            advance_map: parse_map(8)?,
            tsb_map: parse_map(12)?,
            bsb_map: parse_map(16)?,
            vorg_map: parse_map(20)?,
        })
    }

    /// Returns the advance-height delta in font units for `gid` at normalized `coords`.
    pub fn advance_delta(&self, gid: GlyphId, coords: &[F2Dot14]) -> f32 {
        let (outer, inner) = match self.advance_map {
            Some(map) => map.get(gid.0 as u32),
            None => (0, gid.0),
        };
        self.store.compute_delta(outer, inner, coords)
    }

    /// Returns the top-side-bearing delta if an explicit `tsbMapping` is present in `VVAR`.
    pub fn tsb_delta(&self, gid: GlyphId, coords: &[F2Dot14]) -> Option<f32> {
        let map = self.tsb_map?;
        let (outer, inner) = map.get(gid.0 as u32);
        Some(self.store.compute_delta(outer, inner, coords))
    }

    /// Returns the bottom-side-bearing delta if an explicit `bsbMapping` is present in `VVAR`.
    pub fn bsb_delta(&self, gid: GlyphId, coords: &[F2Dot14]) -> Option<f32> {
        let map = self.bsb_map?;
        let (outer, inner) = map.get(gid.0 as u32);
        Some(self.store.compute_delta(outer, inner, coords))
    }

    /// Returns the vertical-origin (`VORG`) delta if an explicit `vOrgMapping` is present in `VVAR`.
    pub fn vorg_delta(&self, gid: GlyphId, coords: &[F2Dot14]) -> Option<f32> {
        let map = self.vorg_map?;
        let (outer, inner) = map.get(gid.0 as u32);
        Some(self.store.compute_delta(outer, inner, coords))
    }
}

/// Zero-copy `MVAR` (metrics variations) table reader.
#[derive(Clone, Copy, Debug)]
pub struct Mvar<'a> {
    store: Option<ItemVariationStore<'a>>,
    records: &'a [u8],
    record_size: u16,
    record_count: u16,
}

impl<'a> Mvar<'a> {
    /// Parses an `MVAR` table (version 1.0).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::MVAR);
        if data.len() < 12 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let record_size = u16_at(data, 6).ok_or(err)?;
        let record_count = u16_at(data, 8).ok_or(err)?;
        let ivs_off = u16_at(data, 10).ok_or(err)? as usize;

        if record_count > 0 && record_size < 8 {
            return Err(err);
        }
        let records_len = (record_count as usize)
            .checked_mul(record_size as usize)
            .ok_or(FontError::Overflow)?;
        let records = slice_at(data, 12, records_len).ok_or(err)?;
        let store = if ivs_off != 0 {
            Some(ItemVariationStore::parse_with_tag(
                tail_at(data, ivs_off).ok_or(err)?,
                tags::MVAR,
            )?)
        } else if record_count == 0 {
            None
        } else {
            return Err(err);
        };
        Ok(Self {
            store,
            records,
            record_size,
            record_count,
        })
    }

    /// Returns the number of metric `ValueRecord` entries in `MVAR`.
    #[inline]
    pub const fn record_count(&self) -> u16 {
        self.record_count
    }

    /// Looks up the metric delta for `tag` (e.g. `tags::HASC`, `tags::XHGT`, `tags::STRS`)
    /// at normalized `coords` via binary search over sorted `ValueRecord` tags.
    pub fn delta(&self, tag: Tag, coords: &[F2Dot14]) -> Option<f32> {
        let store = self.store?;
        let needle = tag.to_u32();
        let stride = self.record_size as usize;
        let mut lo = 0usize;
        let mut hi = self.record_count as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let base = mid * stride;
            let rec_tag = u32_at(self.records, base)?;
            match rec_tag.cmp(&needle) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => {
                    let outer = u16_at(self.records, base + 4)?;
                    let inner = u16_at(self.records, base + 6)?;
                    return Some(store.compute_delta(outer, inner, coords));
                }
            }
        }
        None
    }
}
