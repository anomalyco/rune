//! `GPOS` `ValueFormat`, `ValueRecord`, and `Device`/`VariationIndex` table audit views.

use super::req_subtable;
use crate::be::{i16_at, slice_at, tags, u16_at};
use crate::error::FontError;

const VARIATION_INDEX_FORMAT: u16 = 0x8000;

/// Bitmask describing which fields are present in a `GPOS` [`ValueRecord`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ValueFormat(pub u16);

impl ValueFormat {
    pub const EMPTY: Self = Self(0);
    pub const X_PLACEMENT: Self = Self(0x0001);
    pub const Y_PLACEMENT: Self = Self(0x0002);
    pub const X_ADVANCE: Self = Self(0x0004);
    pub const Y_ADVANCE: Self = Self(0x0008);
    pub const X_PLACEMENT_DEVICE: Self = Self(0x0010);
    pub const Y_PLACEMENT_DEVICE: Self = Self(0x0020);
    pub const X_ADVANCE_DEVICE: Self = Self(0x0040);
    pub const Y_ADVANCE_DEVICE: Self = Self(0x0080);
    pub const ANY_DEVICE_OR_VARIDX: Self = Self(0x00F0);

    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Validates that `raw` sets no reserved upper bits (`0xFF00`).
    #[inline]
    pub const fn from_raw(raw: u16) -> Result<Self, FontError> {
        if (raw & !0x00FF) != 0 {
            return Err(FontError::UnsupportedFormat);
        }
        Ok(Self(raw))
    }

    /// Returns the encoded byte length of a `ValueRecord`, rejecting reserved bits (`0xFF00`).
    #[inline]
    pub const fn byte_len(self) -> Result<usize, FontError> {
        if (self.0 & !0x00FF) != 0 {
            return Err(FontError::UnsupportedFormat);
        }
        Ok(self.0.count_ones() as usize * 2)
    }
}

/// Decoded static `GPOS` `ValueRecord` (plus raw `Offset16` device/variation-index offsets).
///
/// Device/variation-index offsets are relative to the enclosing `SinglePos` or `PairPos` Format 2
/// subtable, or to the enclosing [`super::PairSet`] (`PairSet::data()`) for `PairPos` Format 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ValueRecord {
    pub x_placement: i16,
    pub y_placement: i16,
    pub x_advance: i16,
    pub y_advance: i16,
    pub x_placement_device: u16,
    pub y_placement_device: u16,
    pub x_advance_device: u16,
    pub y_advance_device: u16,
}

impl ValueRecord {
    /// Parses a `ValueRecord` at `offset` in `data` with the given `format`.
    pub fn parse(data: &[u8], mut offset: usize, format: ValueFormat) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::GPOS);
        let size = format.byte_len()?;
        let bits = format.0;
        if bits == 0 {
            return Ok(Self::default());
        }
        let end = offset.checked_add(size).ok_or(FontError::Overflow)?;
        if end > data.len() {
            return Err(err);
        }
        let mut rec = Self::default();
        if (bits & 0x0001) != 0 {
            rec.x_placement = i16_at(data, offset).ok_or(err)?;
            offset += 2;
        }
        if (bits & 0x0002) != 0 {
            rec.y_placement = i16_at(data, offset).ok_or(err)?;
            offset += 2;
        }
        if (bits & 0x0004) != 0 {
            rec.x_advance = i16_at(data, offset).ok_or(err)?;
            offset += 2;
        }
        if (bits & 0x0008) != 0 {
            rec.y_advance = i16_at(data, offset).ok_or(err)?;
            offset += 2;
        }
        if (bits & 0x0010) != 0 {
            rec.x_placement_device = u16_at(data, offset).ok_or(err)?;
            offset += 2;
        }
        if (bits & 0x0020) != 0 {
            rec.y_placement_device = u16_at(data, offset).ok_or(err)?;
            offset += 2;
        }
        if (bits & 0x0040) != 0 {
            rec.x_advance_device = u16_at(data, offset).ok_or(err)?;
            offset += 2;
        }
        if (bits & 0x0080) != 0 {
            rec.y_advance_device = u16_at(data, offset).ok_or(err)?;
        }
        Ok(rec)
    }

    #[inline]
    pub const fn has_device_tables(self) -> bool {
        self.x_placement_device != 0
            || self.y_placement_device != 0
            || self.x_advance_device != 0
            || self.y_advance_device != 0
    }

    #[inline]
    pub const fn is_zero_static(self) -> bool {
        self.x_placement == 0 && self.y_placement == 0 && self.x_advance == 0 && self.y_advance == 0
    }
}

/// Validated `Device` (formats 1–3) or `VariationIndex` (`0x8000`) table referenced by a
/// [`ValueRecord`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceOrVariationIndex<'a> {
    Device {
        start_size: u16,
        end_size: u16,
        delta_format: u16,
        delta_values: &'a [u8],
    },
    VariationIndex {
        outer: u16,
        inner: u16,
    },
}

/// Parses an optional `Device` or `VariationIndex` table at `offset` inside `parent` (`0` = `None`).
pub fn parse_device_table(
    parent: &[u8],
    offset: u16,
) -> Result<Option<DeviceOrVariationIndex<'_>>, FontError> {
    if offset == 0 {
        return Ok(None);
    }
    let err = FontError::InvalidTable(tags::GPOS);
    let dev = req_subtable(parent, offset, tags::GPOS)?;
    let a = u16_at(dev, 0).ok_or(err)?;
    let b = u16_at(dev, 2).ok_or(err)?;
    let format = u16_at(dev, 4).ok_or(err)?;
    if format == VARIATION_INDEX_FORMAT {
        return Ok(Some(DeviceOrVariationIndex::VariationIndex {
            outer: a,
            inner: b,
        }));
    }
    let per_word = match format {
        1 => 8usize,
        2 => 4usize,
        3 => 2usize,
        _ => return Err(FontError::UnsupportedFormat),
    };
    if a > b {
        return Err(err);
    }
    let sizes = usize::from(b - a) + 1;
    let words = sizes.div_ceil(per_word);
    let len = words.checked_mul(2).ok_or(FontError::Overflow)?;
    let delta_values = slice_at(dev, 6, len).ok_or(err)?;
    Ok(Some(DeviceOrVariationIndex::Device {
        start_size: a,
        end_size: b,
        delta_format: format,
        delta_values,
    }))
}
