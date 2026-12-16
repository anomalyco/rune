//! Shared Apple AAT extended state table (`STXHeader`) and `SFNTLookupTable` readers.

use core::cmp::Ordering;

use crate::be::{slice_at, tail_at, u16_at, u32_at};
use crate::ot::aat::DELETED_GLYPH;

/// Fixed AAT start-of-text state (`0`).
pub const STATE_SOT: u16 = 0;
/// Fixed AAT end-of-text glyph class (`0`).
pub const CLASS_EOT: u16 = 0;
/// Fixed AAT out-of-bounds glyph class (`1`).
pub const CLASS_OOB: u16 = 1;
/// Fixed AAT deleted-glyph class (`2`).
pub const CLASS_DEL: u16 = 2;

const MAX_CLASSES: u32 = 65_536;

/// Zero-copy Apple AAT extended state table header (`STXHeader`, 16 bytes).
#[derive(Clone, Copy, Debug)]
pub(crate) struct StxHeader<'a> {
    n_classes: u32,
    class_table: &'a [u8],
    state_array: &'a [u8],
    entry_table: &'a [u8],
    entry_size: usize,
}

impl<'a> StxHeader<'a> {
    /// Byte length of the encoded `STXHeader`.
    pub const LEN: usize = 16;

    /// Parses an `STXHeader` from the start of `data`, using `entry_size` bytes per state entry.
    pub fn parse(data: &'a [u8], entry_size: usize) -> Option<Self> {
        if data.len() < Self::LEN || entry_size < 4 {
            return None;
        }
        let n_classes = u32_at(data, 0)?;
        if n_classes == 0 || n_classes > MAX_CLASSES {
            return None;
        }
        let class_off = u32_at(data, 4)? as usize;
        let state_off = u32_at(data, 8)? as usize;
        let entry_off = u32_at(data, 12)? as usize;
        Some(Self {
            n_classes,
            class_table: tail_at(data, class_off)?,
            state_array: tail_at(data, state_off)?,
            entry_table: tail_at(data, entry_off)?,
            entry_size,
        })
    }

    /// Maps `gid` to its AAT glyph class (`CLASS_DEL` for `0xFFFF`, `CLASS_OOB` if unlisted or
    /// out of range).
    #[inline]
    pub fn class_of(&self, gid: u16) -> u16 {
        if gid == DELETED_GLYPH {
            return CLASS_DEL;
        }
        lookup_u16(self.class_table, gid)
            .filter(|&c| (c as u32) < self.n_classes)
            .unwrap_or(CLASS_OOB)
    }

    /// Returns `(new_state, flags, payload)` for `(state, class)`, or `None` if out of bounds.
    #[inline]
    pub fn entry(&self, state: u16, class: u16) -> Option<(u16, u16, &'a [u8])> {
        if (class as u32) >= self.n_classes {
            return None;
        }
        let cell = (state as usize)
            .checked_mul(self.n_classes as usize)?
            .checked_add(class as usize)?;
        let entry_idx = u16_at(self.state_array, cell.checked_mul(2)?)? as usize;
        let entry_off = entry_idx.checked_mul(self.entry_size)?;
        let raw = slice_at(self.entry_table, entry_off, self.entry_size)?;
        Some((u16_at(raw, 0)?, u16_at(raw, 2)?, &raw[4..]))
    }
}

/// Looks up a big-endian `u16` value for `gid` in an AAT lookup table (formats 0, 2, 4, 6, 8, 10).
#[inline]
pub(crate) fn lookup_u16(data: &[u8], gid: u16) -> Option<u16> {
    lookup_value(data, gid, 2).map(|v| v as u16)
}

/// Looks up a big-endian `u32` value for `gid` in an AAT lookup table (formats 0, 2, 4, 6, 8, 10).
#[inline]
pub(crate) fn lookup_u32(data: &[u8], gid: u16) -> Option<u32> {
    lookup_value(data, gid, 4)
}

#[inline]
fn decode_be_uint(bytes: &[u8]) -> Option<u32> {
    match bytes.len() {
        1 => Some(u32::from(bytes[0])),
        2 => Some(u32::from(u16::from_be_bytes([bytes[0], bytes[1]]))),
        4 => Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        _ => None,
    }
}

/// Looks up and widens a value for `gid` in an AAT `SFNTLookupTable`.
///
/// Format 8 always encodes 16-bit values; format 10 always decodes its declared `unitSize`
/// (`1`, `2`, or `4` bytes) before widening to `u32`.
fn lookup_value(data: &[u8], gid: u16, val_size: usize) -> Option<u32> {
    if gid == DELETED_GLYPH || val_size == 0 {
        return None;
    }
    match u16_at(data, 0)? {
        // Format 0: simple flat array indexed by glyph ID.
        0 => {
            let off = 2usize.checked_add((gid as usize).checked_mul(val_size)?)?;
            decode_be_uint(slice_at(data, off, val_size)?)
        }
        // Format 2: binary-searched segment single (lastGlyph, firstGlyph, value).
        2 => {
            let min_unit = 4usize.checked_add(val_size)?;
            let (recs, unit, count) = bin_search_records(data, min_unit)?;
            let idx = find_segment(recs, unit, count, gid)?;
            decode_be_uint(slice_at(
                recs,
                idx.checked_mul(unit)?.checked_add(4)?,
                val_size,
            )?)
        }
        // Format 4: binary-searched segment array (lastGlyph, firstGlyph, offset from table start).
        4 => {
            let (recs, unit, count) = bin_search_records(data, 6)?;
            let idx = find_segment(recs, unit, count, gid)?;
            let base = idx.checked_mul(unit)?;
            let first = u16_at(recs, base + 2)?;
            let arr_off = u16_at(recs, base + 4)? as usize;
            let elem_off = (gid.checked_sub(first)? as usize).checked_mul(val_size)?;
            decode_be_uint(slice_at(data, arr_off.checked_add(elem_off)?, val_size)?)
        }
        // Format 6: binary-searched single glyph table (glyph, value).
        6 => {
            let min_unit = 2usize.checked_add(val_size)?;
            let (recs, unit, count) = bin_search_records(data, min_unit)?;
            let mut lo = 0usize;
            let mut hi = count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let key = u16_at(recs, mid.checked_mul(unit)?)?;
                match key.cmp(&gid) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => {
                        return decode_be_uint(slice_at(
                            recs,
                            mid.checked_mul(unit)?.checked_add(2)?,
                            val_size,
                        )?);
                    }
                }
            }
            None
        }
        // Format 8: trimmed array of 16-bit values (firstGlyph, glyphCount, u16[glyphCount]).
        8 => {
            let first = u16_at(data, 2)?;
            let count = u16_at(data, 4)?;
            let delta = gid.checked_sub(first)?;
            if delta >= count {
                return None;
            }
            let off = 6usize.checked_add((delta as usize).checked_mul(2)?)?;
            u16_at(data, off).map(u32::from)
        }
        // Format 10: trimmed array with explicit unitSize (1, 2, or 4 bytes).
        10 => {
            let unit = u16_at(data, 2)? as usize;
            if !matches!(unit, 1 | 2 | 4) {
                return None;
            }
            let first = u16_at(data, 4)?;
            let count = u16_at(data, 6)?;
            let delta = gid.checked_sub(first)?;
            if delta >= count {
                return None;
            }
            let off = 8usize.checked_add((delta as usize).checked_mul(unit)?)?;
            decode_be_uint(slice_at(data, off, unit)?)
        }
        _ => None,
    }
}

#[inline]
fn bin_search_records(data: &[u8], min_unit: usize) -> Option<(&[u8], usize, usize)> {
    let unit = u16_at(data, 2)? as usize;
    let n_units = u16_at(data, 4)? as usize;
    if unit < min_unit || data.len() < 12 {
        return None;
    }
    let avail = (data.len() - 12) / unit;
    let count = n_units.min(avail);
    let recs = slice_at(data, 12, count.checked_mul(unit)?)?;
    Some((recs, unit, count))
}

#[inline]
fn find_segment(recs: &[u8], unit: usize, count: usize, gid: u16) -> Option<usize> {
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let last = u16_at(recs, mid.checked_mul(unit)?)?;
        if last < gid {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo >= count {
        return None;
    }
    let base = lo.checked_mul(unit)?;
    let last = u16_at(recs, base)?;
    let first = u16_at(recs, base + 2)?;
    (first <= gid && gid <= last).then_some(lo)
}

const MAX_EOT_DONT_ADVANCE: u8 = 8;

/// Advances an AAT state-machine cursor, capping `DONT_ADVANCE` transitions at end-of-text.
#[inline]
pub(crate) fn advance_state(
    state: &mut u16,
    idx: &mut usize,
    eot_steps: &mut u8,
    new_state: u16,
    dont_advance: bool,
    is_eot: bool,
) -> bool {
    if is_eot {
        if !dont_advance || new_state == *state || *eot_steps >= MAX_EOT_DONT_ADVANCE {
            return false;
        }
        *eot_steps += 1;
    } else if !dont_advance {
        *idx += 1;
    }
    *state = new_state;
    true
}

/// Returns `(is_eot, class)` for `idx`, yielding `None` at slice end when `emit_eot` is `false`.
#[inline]
pub(crate) fn next_class(
    stx: &StxHeader<'_>,
    glyphs: &[crate::ot::layout::GlyphInfo],
    idx: usize,
    emit_eot: bool,
) -> Option<(bool, u16)> {
    if idx >= glyphs.len() {
        emit_eot.then_some((true, CLASS_EOT))
    } else {
        Some((false, stx.class_of(glyphs[idx].gid.0)))
    }
}
