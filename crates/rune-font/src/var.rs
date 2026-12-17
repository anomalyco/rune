use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::be::{
    F2Dot14, Fixed, Tag, f2dot14_at, i32_at, slice_at, tags, tail_at, try_resize_fill, u16_at,
    u32_at,
};
use crate::error::FontError;
use crate::hint::{div_16dot16, mul_div};
use crate::hvar::{DeltaSetIndexMap, ItemVariationStore};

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

    /// Normalizes a 16.16 fixed-point user coordinate to `[-1.0, 1.0]` in 16.16 fixed-point,
    /// matching `read-fonts-0.41.0/src/tables/fvar.rs:184-201`.
    fn normalize_fixed(&self, value: i32) -> i32 {
        let min_value = self.min_value.0;
        let default_value = self.default_value.0;
        let max_value = self.max_value.0.max(min_value);
        let value = value.clamp(min_value, max_value);
        let norm = match value.cmp(&default_value) {
            Ordering::Less => {
                let num = default_value.saturating_sub(value);
                let den = default_value.saturating_sub(min_value);
                if den == 0 {
                    0
                } else {
                    div_16dot16(num, den).wrapping_neg()
                }
            }
            Ordering::Greater => {
                let num = value.saturating_sub(default_value);
                let den = max_value.saturating_sub(default_value);
                if den == 0 { 0 } else { div_16dot16(num, den) }
            }
            Ordering::Equal => 0,
        };
        norm.clamp(-Fixed::ONE.0, Fixed::ONE.0)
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

    /// Normalizes user-space axis settings into `out` (without allocating for `avar` v1 or up to
    /// 64 `avar` v2 axes), applying optional `avar` mapping and returning the number of axes
    /// written.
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

/// Zero-copy `avar` (axis variations) table reader (versions 1.x and 2.0).
#[derive(Clone, Copy, Debug)]
pub struct Avar<'a> {
    maps: &'a [u8],
    axis_count: u16,
    axis_index_map: Option<DeltaSetIndexMap<'a>>,
    var_store: Option<ItemVariationStore<'a>>,
}

impl<'a> Avar<'a> {
    /// Parses an `avar` table (version 1.x or 2.0).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::AVAR);
        if data.len() < 8 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        let minor = u16_at(data, 2).ok_or(err)?;
        let reserved = u16_at(data, 4).ok_or(err)?;
        if !matches!((major, minor), (1, _) | (2, 0)) {
            return Err(FontError::UnsupportedFormat);
        }
        if reserved != 0 {
            return Err(err);
        }
        let axis_count = u16_at(data, 6).ok_or(err)?;
        let maps_tail = tail_at(data, 8).ok_or(err)?;
        let mut off = 0usize;
        for _ in 0..axis_count {
            let count = u16_at(maps_tail, off).ok_or(err)? as usize;
            let bytes = count.checked_mul(4).ok_or(FontError::Overflow)?;
            let pairs_start = off.checked_add(2).ok_or(FontError::Overflow)?;
            let next_off = pairs_start.checked_add(bytes).ok_or(FontError::Overflow)?;
            if next_off > maps_tail.len() {
                return Err(err);
            }
            let mut prev_from: Option<i16> = None;
            for i in 0..count {
                let from = f2dot14_at(maps_tail, pairs_start + i * 4)
                    .ok_or(err)?
                    .to_raw();
                if let Some(prev) = prev_from
                    && from <= prev
                {
                    return Err(err);
                }
                prev_from = Some(from);
            }
            off = next_off;
        }
        let maps = slice_at(data, 8, off).ok_or(err)?;
        let (axis_index_map, var_store) = if major == 2 {
            let maps_end = 8usize.checked_add(off).ok_or(FontError::Overflow)?;
            let v2_end = maps_end.checked_add(8).ok_or(FontError::Overflow)?;
            if v2_end > data.len() {
                return Err(err);
            }
            let map_off = u32_at(data, maps_end).ok_or(err)? as usize;
            let store_off = u32_at(data, maps_end + 4).ok_or(err)? as usize;
            let map = if map_off != 0 {
                let slice = tail_at(data, map_off).ok_or(err)?;
                Some(DeltaSetIndexMap::parse_with_tag(slice, tags::AVAR)?)
            } else {
                None
            };
            let store = if store_off != 0 {
                let slice = tail_at(data, store_off).ok_or(err)?;
                Some(ItemVariationStore::parse_with_tag(slice, tags::AVAR)?)
            } else {
                None
            };
            (map, store)
        } else {
            (None, None)
        };
        Ok(Self {
            maps,
            axis_count,
            axis_index_map,
            var_store,
        })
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

    /// Applies the piecewise-linear segment map for `axis_index` to a 16.16 fixed-point coordinate,
    /// matching `read-fonts-0.41.0/src/tables/avar.rs:10-126`.
    fn map_axis_fixed(&self, axis_index: u16, coord: i32) -> i32 {
        if axis_index >= self.axis_count {
            return coord;
        }
        let mut off = 0usize;
        for _ in 0..axis_index {
            let Some(count) = u16_at(self.maps, off) else {
                return coord;
            };
            off += 2 + count as usize * 4;
        }
        let Some(count) = u16_at(self.maps, off).map(|c| c as usize) else {
            return coord;
        };
        if count == 0 {
            return coord;
        }
        let pairs = off + 2;
        let read_pair = |idx: usize| -> Option<(i32, i32)> {
            let from = i32::from(f2dot14_at(self.maps, pairs + idx * 4)?.to_raw()) * 4;
            let to = i32::from(f2dot14_at(self.maps, pairs + idx * 4 + 2)?.to_raw()) * 4;
            Some((from, to))
        };
        let Some((first_from, first_to)) = read_pair(0) else {
            return coord;
        };
        if coord < first_from {
            return coord.wrapping_sub(first_from).wrapping_add(first_to);
        }
        if coord == first_from {
            return first_to;
        }
        let mut prev_from = first_from;
        let mut prev_to = first_to;
        for i in 1..count {
            let Some((cur_from, cur_to)) = read_pair(i) else {
                return coord;
            };
            if coord == cur_from {
                return cur_to;
            }
            if coord < cur_from {
                let denom = cur_from.wrapping_sub(prev_from);
                if denom == 0 {
                    return cur_to;
                }
                return prev_to.wrapping_add(mul_div(
                    cur_to.wrapping_sub(prev_to),
                    coord.wrapping_sub(prev_from),
                    denom,
                ));
            }
            prev_from = cur_from;
            prev_to = cur_to;
        }
        coord.wrapping_sub(prev_from).wrapping_add(prev_to)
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
    let written = try_normalize_coords_into_slice(fvar, avar, settings, out)?;
    if written != count {
        return Err(FontError::InvalidTable(tags::FVAR));
    }
    Ok(())
}

/// Inline axis scratch capacity for `avar` v2 normalization before falling back to the heap
/// (matches `read-fonts-0.41.0/src/tables/fvar.rs:13`).
const MAX_INLINE_AVAR2_AXES: usize = 64;

#[inline]
fn round_f64_to_i32(value: f64) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    if value >= 0.0 {
        (value + 0.5) as i32
    } else {
        (value - 0.5) as i32
    }
}

#[inline]
const fn fixed_to_f2dot14(bits: i32) -> F2Dot14 {
    F2Dot14((bits.wrapping_add(2) >> 2) as i16)
}

#[inline]
fn apply_avar2_delta(coord_fixed: i32, delta_2dot14: f64) -> i32 {
    // Matches `read-fonts-0.41.0/src/tables/fvar.rs:25-33`: retain `avar` v1 precision in 16.16
    // through the `avar` v2 addition (scaling the 2.14 delta by 4) and clamp to `[-1.0, 1.0]`.
    // Saturating add avoids wrap-around on extreme 32-bit `LONG_WORDS` deltas.
    let scaled = round_f64_to_i32(delta_2dot14 * 4.0);
    coord_fixed
        .saturating_add(scaled)
        .clamp(-Fixed::ONE.0, Fixed::ONE.0)
}

fn normalize_axis_v1_fixed(
    fvar: &Fvar<'_>,
    avar: Option<&Avar<'_>>,
    settings: &[(Tag, f32)],
    index: u16,
) -> Option<i32> {
    let axis = fvar.axis(index)?;
    let mut user_bits = axis.default_value.0;
    for &(tag, val) in settings {
        if tag == axis.tag {
            user_bits = if val.is_finite() {
                round_f64_to_i32(f64::from(val) * f64::from(Fixed::ONE.0))
            } else {
                axis.default_value.0
            };
        }
    }
    let mut norm = axis.normalize_fixed(user_bits);
    if let Some(av) = avar {
        norm = av.map_axis_fixed(index, norm);
    }
    Some(norm.clamp(-Fixed::ONE.0, Fixed::ONE.0))
}

fn normalize_v1_into(
    fvar: &Fvar<'_>,
    avar: Option<&Avar<'_>>,
    settings: &[(Tag, f32)],
    out: &mut [F2Dot14],
) -> usize {
    for (i, slot) in out.iter_mut().enumerate() {
        let Some(bits) = normalize_axis_v1_fixed(fvar, avar, settings, i as u16) else {
            return i;
        };
        *slot = fixed_to_f2dot14(bits);
    }
    out.len()
}

fn try_normalize_avar2(
    fvar: &Fvar<'_>,
    avar: &Avar<'_>,
    store: ItemVariationStore<'_>,
    settings: &[(Tag, f32)],
    out: &mut [F2Dot14],
) -> Result<usize, FontError> {
    let limit = out.len();
    let mut stack_fixed = [0i32; MAX_INLINE_AVAR2_AXES];
    let mut heap_fixed = Vec::new();
    let mut stack_2dot14 = [F2Dot14::ZERO; MAX_INLINE_AVAR2_AXES];
    let mut heap_2dot14 = Vec::new();
    let (fixed, snapshot) = if limit > MAX_INLINE_AVAR2_AXES {
        try_resize_fill(&mut heap_fixed, limit, 0)?;
        try_resize_fill(&mut heap_2dot14, limit, F2Dot14::ZERO)?;
        (heap_fixed.as_mut_slice(), heap_2dot14.as_mut_slice())
    } else {
        (&mut stack_fixed[..limit], &mut stack_2dot14[..limit])
    };

    let mut written = 0usize;
    for i in 0..limit {
        let Some(bits) = normalize_axis_v1_fixed(fvar, Some(avar), settings, i as u16) else {
            break;
        };
        fixed[i] = bits;
        snapshot[i] = fixed_to_f2dot14(bits);
        written = i + 1;
    }
    let snap = &snapshot[..written];
    for i in 0..written {
        let (outer, inner) = match avar.axis_index_map {
            Some(map) if !map.is_empty() => map.get(i as u32),
            _ => (0, i as u16),
        };
        let delta = store.compute_delta_f64(outer, inner, snap);
        let updated = apply_avar2_delta(fixed[i], delta);
        out[i] = fixed_to_f2dot14(updated);
    }
    Ok(written)
}

pub(crate) fn try_normalize_coords_into_slice(
    fvar: &Fvar<'_>,
    avar: Option<&Avar<'_>>,
    settings: &[(Tag, f32)],
    out: &mut [F2Dot14],
) -> Result<usize, FontError> {
    out.fill(F2Dot14::ZERO);
    let limit = (fvar.axis_count() as usize).min(out.len());
    let use_avar = avar.filter(|a| a.axis_count() == fvar.axis_count());
    if let Some((av, store)) = use_avar.and_then(|a| a.var_store.map(|s| (a, s))) {
        return try_normalize_avar2(fvar, av, store, settings, &mut out[..limit]);
    }
    Ok(normalize_v1_into(
        fvar,
        use_avar,
        settings,
        &mut out[..limit],
    ))
}

/// Normalizes user-space axis settings into caller-supplied `out` without allocating for `avar` v1
/// or up to 64 axes in `avar` v2 (falling back to a fallible heap scratch buffer above 64 axes; on
/// allocation failure it writes `avar` v1 segment-mapped coordinates).
///
/// Writes `min(fvar.axis_count(), out.len())` coordinates (applying `avar` segment maps, and for
/// `avar` v2 its `ItemVariationStore` / `DeltaSetIndexMap` deltas, when `avar.axis_count()` matches
/// `fvar`), fills trailing slots with [`F2Dot14::ZERO`], and returns the count written. Repeated
/// tags apply last-wins; unknown tags are ignored; omitted axes default to `0.0`.
pub fn normalize_coords_into_slice(
    fvar: &Fvar<'_>,
    avar: Option<&Avar<'_>>,
    settings: &[(Tag, f32)],
    out: &mut [F2Dot14],
) -> usize {
    match try_normalize_coords_into_slice(fvar, avar, settings, out) {
        Ok(written) => written,
        Err(_) => {
            let limit = (fvar.axis_count() as usize).min(out.len());
            let use_avar = avar.filter(|a| a.axis_count() == fvar.axis_count());
            normalize_v1_into(fvar, use_avar, settings, &mut out[..limit])
        }
    }
}

/// Returns `true` when `coords` contains at least one non-zero normalized coordinate.
#[inline]
pub(crate) fn has_non_zero_coords(coords: &[F2Dot14]) -> bool {
    coords.iter().any(|c| c.0 != 0)
}