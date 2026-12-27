use alloc::vec::Vec;

use crate::be::{
    Cursor, F2Dot14, GlyphId, f2dot14_at, slice_at, tags, tail_at, try_reserve, try_resize_fill,
    u16_at, u32_at, vec_bytes,
};
use crate::error::FontError;
use crate::var::has_non_zero_coords;

const OFFSET_32_FLAG: u16 = 0x0001;
pub(crate) const SHARED_POINT_NUMBERS: u16 = 0x8000;
pub(crate) const COUNT_MASK: u16 = 0x0FFF;
pub(crate) const EMBEDDED_PEAK_TUPLE: u16 = 0x8000;
pub(crate) const INTERMEDIATE_REGION: u16 = 0x4000;
pub(crate) const PRIVATE_POINT_NUMBERS: u16 = 0x2000;
const TUPLE_INDEX_MASK: u16 = 0x0FFF;

const POINTS_ARE_WORDS: u8 = 0x80;
const POINT_RUN_COUNT_MASK: u8 = 0x7F;
const DELTAS_ARE_ZERO: u8 = 0x80;
const DELTAS_ARE_WORDS: u8 = 0x40;
const DELTA_RUN_COUNT_MASK: u8 = 0x3F;

/// Number of TrueType phantom points appended to every glyph in `gvar`.
pub(crate) const PHANTOM_POINTS: usize = 4;

/// Maximum cumulative axis-scalar and point-delta work per `Gvar::compute_deltas` call.
const MAX_GVAR_WORK: usize = 2_097_152;

/// Outline control point stored in `GlyphScratch`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Point {
    pub x: f32,
    pub y: f32,
    pub on_curve: bool,
}

/// Reusable scratch buffers for `gvar` tuple unpacking and IUP.
#[derive(Clone, Debug, Default)]
pub(crate) struct GvarScratch {
    shared_points: Vec<u16>,
    private_points: Vec<u16>,
    deltas_x: Vec<i32>,
    deltas_y: Vec<i32>,
    tuple_dx: Vec<f32>,
    tuple_dy: Vec<f32>,
    touched: Vec<bool>,
    pub total_dx: Vec<f32>,
    pub total_dy: Vec<f32>,
}

impl GvarScratch {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            shared_points: Vec::new(),
            private_points: Vec::new(),
            deltas_x: Vec::new(),
            deltas_y: Vec::new(),
            tuple_dx: Vec::new(),
            tuple_dy: Vec::new(),
            touched: Vec::new(),
            total_dx: Vec::new(),
            total_dy: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn allocated_bytes(&self) -> usize {
        let Self {
            shared_points,
            private_points,
            deltas_x,
            deltas_y,
            tuple_dx,
            tuple_dy,
            touched,
            total_dx,
            total_dy,
        } = self;
        vec_bytes(shared_points)
            .saturating_add(vec_bytes(private_points))
            .saturating_add(vec_bytes(deltas_x))
            .saturating_add(vec_bytes(deltas_y))
            .saturating_add(vec_bytes(tuple_dx))
            .saturating_add(vec_bytes(tuple_dy))
            .saturating_add(vec_bytes(touched))
            .saturating_add(vec_bytes(total_dx))
            .saturating_add(vec_bytes(total_dy))
    }
}

/// Inputs describing a glyph whose variation deltas are being evaluated.
pub(crate) struct GvarInput<'a> {
    pub gid: GlyphId,
    pub coords: &'a [F2Dot14],
    pub point_count: usize,
    pub orig_points: &'a [Point],
    pub contour_ends: &'a [u16],
}

/// Zero-copy `gvar` (glyph variations) table reader.
#[derive(Clone, Copy, Debug)]
pub struct Gvar<'a> {
    data: &'a [u8],
    axis_count: u16,
    shared_tuple_count: u16,
    shared_tuples: &'a [u8],
    glyph_count: u16,
    offsets_are_long: bool,
    offsets: &'a [u8],
    glyph_data_array: &'a [u8],
}

impl<'a> Gvar<'a> {
    /// Parses a `gvar` table (version 1.0).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::GVAR);
        if data.len() < 20 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let axis_count = u16_at(data, 4).ok_or(err)?;
        let shared_tuple_count = u16_at(data, 6).ok_or(err)?;
        let shared_tuples_off = u32_at(data, 8).ok_or(err)? as usize;
        let glyph_count = u16_at(data, 12).ok_or(err)?;
        let flags = u16_at(data, 14).ok_or(err)?;
        let array_off = u32_at(data, 16).ok_or(err)? as usize;
        let offsets_are_long = (flags & OFFSET_32_FLAG) != 0;

        let shared_len = (shared_tuple_count as usize)
            .checked_mul(axis_count as usize)
            .and_then(|n| n.checked_mul(2))
            .ok_or(FontError::Overflow)?;
        let shared_tuples = if shared_len == 0 {
            &[]
        } else {
            slice_at(data, shared_tuples_off, shared_len).ok_or(err)?
        };
        let entry_size = if offsets_are_long { 4usize } else { 2 };
        let offsets_len = (glyph_count as usize)
            .checked_add(1)
            .and_then(|n| n.checked_mul(entry_size))
            .ok_or(FontError::Overflow)?;
        let offsets = slice_at(data, 20, offsets_len).ok_or(err)?;
        let glyph_data_array = tail_at(data, array_off).ok_or(err)?;

        Ok(Self {
            data,
            axis_count,
            shared_tuple_count,
            shared_tuples,
            glyph_count,
            offsets_are_long,
            offsets,
            glyph_data_array,
        })
    }

    #[inline]
    pub const fn axis_count(&self) -> u16 {
        self.axis_count
    }

    #[inline]
    pub const fn glyph_count(&self) -> u16 {
        self.glyph_count
    }

    #[inline]
    pub const fn raw_data(&self) -> &'a [u8] {
        self.data
    }

    fn glyph_data(&self, gid: GlyphId) -> Result<Option<&'a [u8]>, FontError> {
        let err = FontError::InvalidTable(tags::GVAR);
        if gid.0 >= self.glyph_count {
            return Ok(None);
        }
        let idx = gid.0 as usize;
        let (start, end) = if self.offsets_are_long {
            (
                u32_at(self.offsets, idx * 4).ok_or(err)? as usize,
                u32_at(self.offsets, (idx + 1) * 4).ok_or(err)? as usize,
            )
        } else {
            (
                u16_at(self.offsets, idx * 2).ok_or(err)? as usize * 2,
                u16_at(self.offsets, (idx + 1) * 2).ok_or(err)? as usize * 2,
            )
        };
        if end < start || end > self.glyph_data_array.len() {
            return Err(err);
        }
        if start == end {
            return Ok(None);
        }
        self.glyph_data_array
            .get(start..end)
            .map(Some)
            .ok_or(err)
    }

    /// Evaluates accumulated `(total_dx, total_dy)` deltas for `input` (including 4 phantom points).
    ///
    /// Returns `Ok(false)` when `coords` are at default or the glyph has no variation tuples.
    pub(crate) fn compute_deltas(
        &self,
        input: &GvarInput<'_>,
        scratch: &mut GvarScratch,
    ) -> Result<bool, FontError> {
        let err = FontError::InvalidTable(tags::GVAR);
        if !has_non_zero_coords(input.coords) || self.axis_count == 0 {
            return Ok(false);
        }
        let Some(gdata) = self.glyph_data(input.gid)? else {
            return Ok(false);
        };
        if gdata.len() < 4 {
            return Err(err);
        }
        let tuple_var_count = u16_at(gdata, 0).ok_or(err)?;
        let data_offset = u16_at(gdata, 2).ok_or(err)? as usize;
        if data_offset > gdata.len() || data_offset < 4 {
            return Err(err);
        }
        let has_shared_points = (tuple_var_count & SHARED_POINT_NUMBERS) != 0;
        let tuple_count = (tuple_var_count & COUNT_MASK) as usize;
        if tuple_count == 0 {
            return Ok(false);
        }

        let total_points = input
            .point_count
            .checked_add(PHANTOM_POINTS)
            .ok_or(FontError::Overflow)?;
        try_resize_fill(&mut scratch.total_dx, total_points, 0.0)?;
        try_resize_fill(&mut scratch.total_dy, total_points, 0.0)?;

        let mut header = Cursor::at(gdata, 4)?;
        let mut serial = Cursor::at(gdata, data_offset)?;
        let shared_is_all = if has_shared_points {
            read_packed_points(&mut serial, total_points, &mut scratch.shared_points)?
        } else {
            scratch.shared_points.clear();
            true
        };

        let axis_count = self.axis_count as usize;
        let tuple_bytes = axis_count.checked_mul(2).ok_or(FontError::Overflow)?;
        let mut work = 0usize;

        for _ in 0..tuple_count {
            let var_data_size = header.read_u16().map_err(|_| err)? as usize;
            let tuple_index = header.read_u16().map_err(|_| err)?;
            let peak = if (tuple_index & EMBEDDED_PEAK_TUPLE) != 0 {
                header.read_bytes(tuple_bytes).map_err(|_| err)?
            } else {
                let idx = (tuple_index & TUPLE_INDEX_MASK) as usize;
                if idx >= self.shared_tuple_count as usize {
                    return Err(err);
                }
                let off = idx.checked_mul(tuple_bytes).ok_or(FontError::Overflow)?;
                slice_at(self.shared_tuples, off, tuple_bytes).ok_or(err)?
            };
            let intermediate = if (tuple_index & INTERMEDIATE_REGION) != 0 {
                let start = header.read_bytes(tuple_bytes).map_err(|_| err)?;
                let end = header.read_bytes(tuple_bytes).map_err(|_| err)?;
                Some((start, end))
            } else {
                None
            };
            if header.offset() > data_offset {
                return Err(err);
            }

            let tuple_slice = serial.read_bytes(var_data_size).map_err(|_| err)?;
            work = work.saturating_add(axis_count);
            if work > MAX_GVAR_WORK {
                return Err(err);
            }
            let scalar = tuple_scalar(axis_count, peak, intermediate, input.coords);
            if scalar == 0.0 {
                continue;
            }
            work = work.saturating_add(total_points);
            if work > MAX_GVAR_WORK {
                return Err(err);
            }

            let mut tcur = Cursor::new(tuple_slice);
            let use_private = (tuple_index & PRIVATE_POINT_NUMBERS) != 0;
            let (is_all, use_private_buf) = if use_private {
                (
                    read_packed_points(&mut tcur, total_points, &mut scratch.private_points)?,
                    true,
                )
            } else if has_shared_points {
                (shared_is_all, false)
            } else {
                (true, false)
            };

            let delta_count = if is_all {
                total_points
            } else if use_private_buf {
                scratch.private_points.len()
            } else {
                scratch.shared_points.len()
            };
            read_packed_deltas(&mut tcur, delta_count, &mut scratch.deltas_x)?;
            read_packed_deltas(&mut tcur, delta_count, &mut scratch.deltas_y)?;

            if is_all {
                for i in 0..total_points {
                    scratch.total_dx[i] += scratch.deltas_x[i] as f32 * scalar;
                    scratch.total_dy[i] += scratch.deltas_y[i] as f32 * scalar;
                }
            } else {
                try_resize_fill(&mut scratch.tuple_dx, total_points, 0.0)?;
                try_resize_fill(&mut scratch.tuple_dy, total_points, 0.0)?;
                try_resize_fill(&mut scratch.touched, total_points, false)?;
                let pts = if use_private_buf {
                    &scratch.private_points
                } else {
                    &scratch.shared_points
                };
                for (k, &pt) in pts.iter().enumerate() {
                    let idx = pt as usize;
                    if idx < total_points {
                        scratch.tuple_dx[idx] = scratch.deltas_x[k] as f32;
                        scratch.tuple_dy[idx] = scratch.deltas_y[k] as f32;
                        scratch.touched[idx] = true;
                    }
                }
                if !input.contour_ends.is_empty() && input.orig_points.len() >= input.point_count {
                    let n = input.point_count;
                    let orig = &input.orig_points[..n];
                    let touched = &scratch.touched[..n];
                    iup_axis(orig, input.contour_ends, touched, &mut scratch.tuple_dx[..n], false);
                    iup_axis(orig, input.contour_ends, touched, &mut scratch.tuple_dy[..n], true);
                }
                for i in 0..total_points {
                    scratch.total_dx[i] += scratch.tuple_dx[i] * scalar;
                    scratch.total_dy[i] += scratch.tuple_dy[i] * scalar;
                }
            }
        }
        Ok(true)
    }
}

pub(crate) fn tuple_scalar(
    axis_count: usize,
    peak_bytes: &[u8],
    intermediate: Option<(&[u8], &[u8])>,
    coords: &[F2Dot14],
) -> f32 {
    let mut scalar = 1.0f32;
    for axis in 0..axis_count {
        let Some(peak) = f2dot14_at(peak_bytes, axis * 2).map(F2Dot14::to_f32) else {
            return 0.0;
        };
        if peak == 0.0 {
            continue;
        }
        let coord = coords.get(axis).copied().unwrap_or(F2Dot14::ZERO).to_f32();
        if coord == peak {
            continue;
        }
        match intermediate {
            None => {
                if coord == 0.0 {
                    return 0.0;
                }
                if (peak < 0.0 && (coord > 0.0 || coord < peak))
                    || (peak > 0.0 && (coord < 0.0 || coord > peak))
                {
                    return 0.0;
                }
                scalar *= coord / peak;
            }
            Some((start_bytes, end_bytes)) => {
                let (Some(start), Some(end)) = (
                    f2dot14_at(start_bytes, axis * 2).map(F2Dot14::to_f32),
                    f2dot14_at(end_bytes, axis * 2).map(F2Dot14::to_f32),
                ) else {
                    return 0.0;
                };
                if start > peak || peak > end || (start < 0.0 && end > 0.0) {
                    continue;
                }
                if coord <= start || coord >= end {
                    return 0.0;
                }
                if coord < peak {
                    scalar *= (coord - start) / (peak - start);
                } else {
                    scalar *= (end - coord) / (end - peak);
                }
            }
        }
    }
    scalar
}

/// Reads packed point numbers from `cur` into `out`. Returns `Ok(true)` when "all points" (`0`).
pub(crate) fn read_packed_points(
    cur: &mut Cursor<'_>,
    max_points: usize,
    out: &mut Vec<u16>,
) -> Result<bool, FontError> {
    let err = FontError::InvalidTable(tags::GVAR);
    out.clear();
    let first = cur.read_u8().map_err(|_| err)? as usize;
    if first == 0 {
        return Ok(true);
    }
    let total = if (first & 0x80) != 0 {
        let second = cur.read_u8().map_err(|_| err)? as usize;
        ((first & 0x7F) << 8) | second
    } else {
        first
    };
    if total == 0 {
        return Ok(false);
    }
    // Each encoded point consumes at least 1 byte plus run control overhead.
    if total > cur.remaining() {
        return Err(err);
    }
    try_reserve(out, total)?;

    let mut prev = 0u16;
    while out.len() < total {
        let ctrl = cur.read_u8().map_err(|_| err)?;
        let are_words = (ctrl & POINTS_ARE_WORDS) != 0;
        let run_count = (ctrl & POINT_RUN_COUNT_MASK) as usize + 1;
        if out.len() + run_count > total {
            return Err(err);
        }
        for _ in 0..run_count {
            let delta = if are_words {
                cur.read_u16().map_err(|_| err)?
            } else {
                cur.read_u8().map_err(|_| err)? as u16
            };
            prev = prev.checked_add(delta).ok_or(err)?;
            if prev as usize >= max_points {
                return Err(err);
            }
            out.push(prev);
        }
    }
    Ok(false)
}

/// Reads `count` packed coordinate deltas from `cur` into `out`.
pub(crate) fn read_packed_deltas(
    cur: &mut Cursor<'_>,
    count: usize,
    out: &mut Vec<i32>,
) -> Result<(), FontError> {
    let err = FontError::InvalidTable(tags::GVAR);
    out.clear();
    if count == 0 {
        return Ok(());
    }
    try_reserve(out, count)?;
    while out.len() < count {
        let ctrl = cur.read_u8().map_err(|_| err)?;
        let run_count = (ctrl & DELTA_RUN_COUNT_MASK) as usize + 1;
        if out.len() + run_count > count {
            return Err(err);
        }
        if (ctrl & DELTAS_ARE_ZERO) != 0 {
            out.resize(out.len() + run_count, 0);
        } else if (ctrl & DELTAS_ARE_WORDS) != 0 {
            for _ in 0..run_count {
                out.push(cur.read_i16().map_err(|_| err)? as i32);
            }
        } else {
            for _ in 0..run_count {
                out.push(cur.read_i8().map_err(|_| err)? as i32);
            }
        }
    }
    Ok(())
}

/// Interpolation of Untouched Points (IUP) along one axis across every contour.
fn iup_axis(
    orig: &[Point],
    contour_ends: &[u16],
    touched: &[bool],
    deltas: &mut [f32],
    y_axis: bool,
) {
    let mut start = 0usize;
    for &end_u16 in contour_ends {
        let end = end_u16 as usize;
        if end < start || end >= orig.len() {
            return;
        }
        iup_contour(orig, start, end, touched, deltas, y_axis);
        start = end + 1;
    }
}

fn iup_contour(
    orig: &[Point],
    start: usize,
    end: usize,
    touched: &[bool],
    deltas: &mut [f32],
    y_axis: bool,
) {
    let mut first = None;
    for (idx, &is_touched) in touched[start..=end].iter().enumerate() {
        if is_touched {
            first = Some(start + idx);
            break;
        }
    }
    let Some(first_touched) = first else {
        return;
    };
    let mut prev = first_touched;
    for i in (first_touched + 1)..=end {
        if touched[i] {
            iup_segment(orig, deltas, start, end, prev, i, y_axis);
            prev = i;
        }
    }
    if prev == first_touched {
        let shift = deltas[first_touched];
        deltas[start..=end].fill(shift);
    } else {
        iup_segment(orig, deltas, start, end, prev, first_touched, y_axis);
    }
}

#[inline]
fn iup_coord(p: Point, y_axis: bool) -> f32 {
    if y_axis { p.y } else { p.x }
}

fn iup_segment(
    orig: &[Point],
    deltas: &mut [f32],
    start: usize,
    end: usize,
    p1: usize,
    p2: usize,
    y_axis: bool,
) {
    let c1 = iup_coord(orig[p1], y_axis);
    let c2 = iup_coord(orig[p2], y_axis);
    let d1 = deltas[p1];
    let d2 = deltas[p2];
    let (lo, d_lo, hi, d_hi) = if c1 <= c2 {
        (c1, d1, c2, d2)
    } else {
        (c2, d2, c1, d1)
    };
    let mut cur = if p1 == end { start } else { p1 + 1 };
    while cur != p2 {
        let ci = iup_coord(orig[cur], y_axis);
        deltas[cur] = if lo == hi {
            if d1 == d2 { d1 } else { 0.0 }
        } else if ci <= lo {
            d_lo
        } else if ci >= hi {
            d_hi
        } else {
            let t = (ci - lo) / (hi - lo);
            d_lo + (d_hi - d_lo) * t
        };
        cur = if cur == end { start } else { cur + 1 };
    }
}