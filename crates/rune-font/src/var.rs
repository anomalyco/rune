use alloc::vec::Vec;

use crate::be::{
    F2Dot14, Fixed, Tag, f2dot14_at, i32_at, slice_at, tags, tail_at, try_resize_fill, u16_at,
    u32_at,
};
use crate::error::FontError;

/// Single variation axis entry from an `fvar` table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AxisRecord {
    pub tag: Tag,
    pub min_value: Fixed,
    pub default_value: Fixed,
    pub max_value: Fixed,
    pub flags: u16,
    pub axis_name_id: u16,
}

impl AxisRecord {
    /// OpenType `HIDDEN_AXIS` flag indicating the axis should stay hidden in UI.
    pub const FLAG_HIDDEN: u16 = 0x0001;

    /// Returns `true` when the axis carries `flags & 0x0001 != 0`.
    #[inline]
    pub const fn is_hidden(&self) -> bool {
        (self.flags & Self::FLAG_HIDDEN) != 0
    }

    /// Normalizes a user-space axis value to `[-1.0, 1.0]` before `avar` mapping.
    pub fn normalize(&self, value: f32) -> f32 {
        let min = self.min_value.to_f32();
        let def = self.default_value.to_f32();
        let max = self.max_value.to_f32();
        if !value.is_finite() {
            return 0.0;
        }
        let clamped = if min <= max {
            value.clamp(min, max)
        } else {
            def
        };
        if clamped < def {
            let span = def - min;
            if span > 0.0 { (clamped - def) / span } else { 0.0 }
        } else if clamped > def {
            let span = max - def;
            if span > 0.0 { (clamped - def) / span } else { 0.0 }
        } else {
            0.0
        }
    }
}

/// Zero-copy view of a single named instance in an `fvar` table.
#[derive(Clone, Copy, Debug)]
pub struct NamedInstanceRef<'a> {
    pub subfamily_name_id: u16,
    pub flags: u16,
    pub postscript_name_id: Option<u16>,
    coords: &'a [u8],
    axis_count: u16,
}

impl NamedInstanceRef<'_> {
    /// Returns the number of user-space coordinates stored for this instance.
    #[inline]
    pub const fn axis_count(&self) -> u16 {
        self.axis_count
    }

    /// Returns the user-space coordinate for `axis_index`.
    #[inline]
    pub fn coordinate(&self, axis_index: u16) -> Option<Fixed> {
        if axis_index >= self.axis_count {
            return None;
        }
        i32_at(self.coords, axis_index as usize * 4).map(Fixed)
    }
}

/// Zero-copy `fvar` (font variations) table reader.
#[derive(Clone, Copy, Debug)]
pub struct Fvar<'a> {
    axes: &'a [u8],
    axis_count: u16,
    axis_size: u16,
    instances: &'a [u8],
    instance_count: u16,
    instance_size: u16,
}

impl<'a> Fvar<'a> {
    /// Parses an `fvar` table (version 1.0).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::FVAR);
        if data.len() < 16 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let axes_offset = u16_at(data, 4).ok_or(err)? as usize;
        let axis_count = u16_at(data, 8).ok_or(err)?;
        let axis_size = u16_at(data, 10).ok_or(err)?;
        let instance_count = u16_at(data, 12).ok_or(err)?;
        let instance_size = u16_at(data, 14).ok_or(err)?;
        if axis_size < 20 {
            return Err(err);
        }
        let min_inst = 4usize
            .checked_add((axis_count as usize).checked_mul(4).ok_or(FontError::Overflow)?)
            .ok_or(FontError::Overflow)?;
        if instance_count > 0 && (instance_size as usize) < min_inst {
            return Err(err);
        }
        let axes_len = (axis_count as usize)
            .checked_mul(axis_size as usize)
            .ok_or(FontError::Overflow)?;
        let instances_off = axes_offset.checked_add(axes_len).ok_or(FontError::Overflow)?;
        let instances_len = (instance_count as usize)
            .checked_mul(instance_size as usize)
            .ok_or(FontError::Overflow)?;
        let axes = slice_at(data, axes_offset, axes_len).ok_or(err)?;
        let instances = slice_at(data, instances_off, instances_len).ok_or(err)?;
        Ok(Self {
            axes,
            axis_count,
            axis_size,
            instances,
            instance_count,
            instance_size,
        })
    }

    #[inline]
    pub const fn axis_count(&self) -> u16 {
        self.axis_count
    }

    #[inline]
    pub const fn instance_count(&self) -> u16 {
        self.instance_count
    }

    /// Returns the axis record at `index`.
    pub fn axis(&self, index: u16) -> Option<AxisRecord> {
        if index >= self.axis_count {
            return None;
        }
        let base = index as usize * self.axis_size as usize;
        Some(AxisRecord {
            tag: Tag::from_u32(u32_at(self.axes, base)?),
            min_value: Fixed(i32_at(self.axes, base + 4)?),
            default_value: Fixed(i32_at(self.axes, base + 8)?),
            max_value: Fixed(i32_at(self.axes, base + 12)?),
            flags: u16_at(self.axes, base + 16)?,
            axis_name_id: u16_at(self.axes, base + 18)?,
        })
    }

    /// Iterates over all variation axes in declaration order.
    pub fn axes(&self) -> impl Iterator<Item = AxisRecord> + '_ {
        (0..self.axis_count).filter_map(|i| self.axis(i))
    }

    /// Returns the named instance at `index`.
    pub fn instance(&self, index: u16) -> Option<NamedInstanceRef<'a>> {
        if index >= self.instance_count {
            return None;
        }
        let base = index as usize * self.instance_size as usize;
        let subfamily_name_id = u16_at(self.instances, base)?;
        let flags = u16_at(self.instances, base + 2)?;
        let coords_len = self.axis_count as usize * 4;
        let coords = slice_at(self.instances, base + 4, coords_len)?;
        let ps_off = 4 + coords_len;
        let postscript_name_id = if self.instance_size as usize >= ps_off + 2 {
            u16_at(self.instances, base + ps_off)
        } else {
            None
        };
        Some(NamedInstanceRef {
            subfamily_name_id,
            flags,
            postscript_name_id,
            coords,
            axis_count: self.axis_count,
        })
    }

    /// Iterates over all named instances in declaration order.
    pub fn instances(&self) -> impl Iterator<Item = NamedInstanceRef<'a>> + '_ {
        (0..self.instance_count).filter_map(|i| self.instance(i))
    }

    /// Normalizes user-space axis settings into `out` without allocating, applying optional
    /// `avar` mapping and returning the number of axes written.
    #[inline]
    pub fn normalize_coords_into_slice(
        &self,
        avar: Option<&Avar<'_>>,
        settings: &[(Tag, f32)],
        out: &mut [F2Dot14],
    ) -> usize {
        normalize_coords_into_slice(self, avar, settings, out)
    }
}

/// Zero-copy `avar` (axis variations) segment-map reader.
#[derive(Clone, Copy, Debug)]
pub struct Avar<'a> {
    maps: &'a [u8],
    axis_count: u16,
}

impl<'a> Avar<'a> {
    /// Parses an `avar` table (version 1.x).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::AVAR);
        if data.len() < 8 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let axis_count = u16_at(data, 6).ok_or(err)?;
        let maps = tail_at(data, 8).ok_or(err)?;
        let mut off = 0usize;
        for _ in 0..axis_count {
            let count = u16_at(maps, off).ok_or(err)? as usize;
            let bytes = count.checked_mul(4).ok_or(FontError::Overflow)?;
            let pairs_start = off.checked_add(2).ok_or(FontError::Overflow)?;
            let next_off = pairs_start.checked_add(bytes).ok_or(FontError::Overflow)?;
            if next_off > maps.len() {
                return Err(err);
            }
            let mut prev_from: Option<i16> = None;
            for i in 0..count {
                let from = f2dot14_at(maps, pairs_start + i * 4).ok_or(err)?.to_raw();
                if let Some(prev) = prev_from && from <= prev {
                    return Err(err);
                }
                prev_from = Some(from);
            }
            off = next_off;
        }
        Ok(Self { maps, axis_count })
    }

    #[inline]
    pub const fn axis_count(&self) -> u16 {
        self.axis_count
    }

    /// Applies the piecewise-linear segment map for `axis_index` to a normalized `[-1.0, 1.0]` coordinate.
    pub fn map_axis(&self, axis_index: u16, value: f32) -> f32 {
        if axis_index >= self.axis_count {
            return value;
        }
        let mut off = 0usize;
        for _ in 0..axis_index {
            let Some(count) = u16_at(self.maps, off) else {
                return value;
            };
            off += 2 + count as usize * 4;
        }
        let Some(count) = u16_at(self.maps, off).map(|c| c as usize) else {
            return value;
        };
        if count == 0 {
            return value;
        }
        let pairs = off + 2;
        let read_pair = |idx: usize| -> Option<(f32, f32)> {
            let from = f2dot14_at(self.maps, pairs + idx * 4)?.to_f32();
            let to = f2dot14_at(self.maps, pairs + idx * 4 + 2)?.to_f32();
            Some((from, to))
        };
        let Some((first_from, first_to)) = read_pair(0) else {
            return value;
        };
        if value <= first_from {
            return first_to;
        }
        let mut prev_from = first_from;
        let mut prev_to = first_to;
        for i in 1..count {
            let Some((cur_from, cur_to)) = read_pair(i) else {
                return value;
            };
            if value <= cur_from {
                let span = cur_from - prev_from;
                if span == 0.0 {
                    return cur_to;
                }
                let t = (value - prev_from) / span;
                return prev_to + (cur_to - prev_to) * t;
            }
            prev_from = cur_from;
            prev_to = cur_to;
        }
        prev_to
    }
}

/// Normalizes user-space axis settings into `out` (one `F2Dot14` in `[-1.0, 1.0]` per `fvar` axis).
///
/// Repeated tags in `settings` apply last-wins; unknown tags are ignored; omitted axes default to `0.0`.
pub fn normalize_coords(
    fvar: &Fvar<'_>,
    avar: Option<&Avar<'_>>,
    settings: &[(Tag, f32)],
    out: &mut Vec<F2Dot14>,
) -> Result<(), FontError> {
    let count = fvar.axis_count() as usize;
    try_resize_fill(out, count, F2Dot14::ZERO)?;
    let written = normalize_coords_into_slice(fvar, avar, settings, out);
    if written != count {
        return Err(FontError::InvalidTable(tags::FVAR));
    }
    Ok(())
}

/// Normalizes user-space axis settings into caller-supplied `out` without allocating.
///
/// Writes `min(fvar.axis_count(), out.len())` coordinates (applying `avar` when its axis count
/// matches `fvar`), fills trailing slots with [`F2Dot14::ZERO`], and returns the count written.
/// Repeated tags apply last-wins; unknown tags are ignored; omitted axes default to `0.0`.
pub fn normalize_coords_into_slice(
    fvar: &Fvar<'_>,
    avar: Option<&Avar<'_>>,
    settings: &[(Tag, f32)],
    out: &mut [F2Dot14],
) -> usize {
    out.fill(F2Dot14::ZERO);
    let limit = (fvar.axis_count() as usize).min(out.len());
    let use_avar = avar.filter(|a| a.axis_count() == fvar.axis_count());
    for (i, slot) in out[..limit].iter_mut().enumerate() {
        let Some(axis) = fvar.axis(i as u16) else {
            return i;
        };
        let mut user = axis.default_value.to_f32();
        for &(tag, val) in settings {
            if tag == axis.tag {
                user = val;
            }
        }
        let mut norm = axis.normalize(user);
        if let Some(av) = use_avar {
            norm = av.map_axis(i as u16, norm);
        }
        *slot = F2Dot14::from_f32(norm.clamp(-1.0, 1.0));
    }
    limit
}

/// Returns `true` when `coords` contains at least one non-zero normalized coordinate.
#[inline]
pub(crate) fn has_non_zero_coords(coords: &[F2Dot14]) -> bool {
    coords.iter().any(|c| c.0 != 0)
}