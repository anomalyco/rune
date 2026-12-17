//! Zero-copy Apple AAT `trak` (tracking) table reader with horizontal track-0 linear interpolation
//! across point sizes (matching `crates/rune-text-fonts/src/fonts/trak.rs` and HarfRust).

use crate::be::{fixed_at, i16_at, round_f32_to_i32, slice_at, u16_at, u32_at};
use crate::error::FontError;
use crate::ot::aat::TAG_TRAK;
use crate::ot::fallback::is_unicode_mark;
use crate::ot::layout::GlyphInfo;
use crate::ot::normalize::is_default_ignorable;

/// Zero-copy AAT `trak` (tracking) table reader.
#[derive(Clone, Copy, Debug)]
pub struct Trak<'a> {
    data: &'a [u8],
    horiz_offset: u16,
}

impl<'a> Trak<'a> {
    /// Parses a `trak` table (version 1.0, format 0) from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(TAG_TRAK);
        if data.len() < 12 {
            return Err(err);
        }
        if u32_at(data, 0) != Some(0x0001_0000) || u16_at(data, 4) != Some(0) {
            return Err(FontError::UnsupportedFormat);
        }
        let horiz_offset = u16_at(data, 6).ok_or(err)?;
        Ok(Self { data, horiz_offset })
    }

    /// Evaluates horizontal track-0 tracking in font units at `point_size`, linearly interpolated
    /// between bracketing tracks and listed point sizes (clamped outside the size table range).
    pub fn horizontal_tracking(&self, point_size: f32) -> f32 {
        if !point_size.is_finite() || self.horiz_offset == 0 {
            return 0.0;
        }
        let h = self.horiz_offset as usize;
        let (Some(n_tracks), Some(n_sizes), Some(size_off)) = (
            u16_at(self.data, h).map(|v| v as usize),
            h.checked_add(2)
                .and_then(|o| u16_at(self.data, o))
                .map(|v| v as usize),
            h.checked_add(4)
                .and_then(|o| u32_at(self.data, o))
                .map(|v| v as usize),
        ) else {
            return 0.0;
        };
        if n_tracks == 0 || n_sizes == 0 {
            return 0.0;
        }
        let Some(entries) = h
            .checked_add(8)
            .and_then(|o| slice_at(self.data, o, n_tracks.checked_mul(8)?))
        else {
            return 0.0;
        };
        let Some(size_table) = n_sizes
            .checked_mul(4)
            .and_then(|len| slice_at(self.data, size_off, len))
        else {
            return 0.0;
        };

        let track_val =
            |idx: usize| -> f32 { fixed_at(entries, idx * 8).map_or(0.0, |v| v.to_f32()) };
        let track_slice = |idx: usize| -> Option<&[u8]> {
            let at = u16_at(entries, idx * 8 + 6)? as usize;
            slice_at(self.data, at, n_sizes.checked_mul(2)?)
        };

        let mut lo = 0usize;
        while lo + 1 < n_tracks && track_val(lo + 1) <= 0.0 {
            lo += 1;
        }
        let mut hi = n_tracks - 1;
        while hi > 0 && track_val(hi - 1) >= 0.0 {
            hi -= 1;
        }
        let t0 = track_val(lo);
        let t1 = track_val(hi);
        let t = if lo == hi || (t1 - t0).abs() < f32::EPSILON {
            0.0
        } else {
            -t0 / (t1 - t0)
        };
        let slice_a = track_slice(lo);
        let slice_b = if lo == hi { None } else { track_slice(hi) };
        let value_at = |s: usize| -> f32 {
            let a = slice_a
                .and_then(|b| i16_at(b, s * 2))
                .map_or(0.0, f32::from);
            match slice_b {
                Some(sb) => {
                    let b = i16_at(sb, s * 2).map_or(0.0, f32::from);
                    a + t * (b - a)
                }
                None if lo != hi => a * (1.0 - t),
                None => a,
            }
        };
        let size_at = |s: usize| -> f32 { fixed_at(size_table, s * 4).map_or(0.0, |v| v.to_f32()) };

        let Some(i) = (0..n_sizes).find(|&s| size_at(s) >= point_size) else {
            return value_at(n_sizes - 1);
        };
        if i == 0 {
            return value_at(0);
        }
        let s0 = size_at(i - 1);
        let s1 = size_at(i);
        let v0 = value_at(i - 1);
        let v1 = value_at(i);
        if (s1 - s0).abs() < f32::EPSILON {
            return 0.5 * (v0 + v1);
        }
        v0 + (point_size - s0) / (s1 - s0) * (v1 - v0)
    }

    /// Evaluates horizontal track-0 tracking rounded to whole design units (`.round() as i32`).
    #[inline]
    pub fn horizontal_tracking_i32(&self, point_size: f32) -> i32 {
        round_f32_to_i32(self.horizontal_tracking(point_size))
    }

    /// Applies rounded horizontal track-0 tracking once per grapheme/cluster whose `enabled_at`
    /// predicate returns `true`, skipping combining marks and default-ignorables.
    pub(crate) fn apply_horizontal(
        &self,
        point_size: f32,
        enabled_at: impl Fn(usize) -> bool,
        glyphs: &mut [GlyphInfo],
    ) {
        let ptem = if point_size > 0.0 && point_size.is_finite() {
            point_size
        } else {
            12.0
        };
        let delta = self.horizontal_tracking_i32(ptem);
        if delta == 0 {
            return;
        }
        let delta_f = delta as f32;
        let mut prev_cluster: Option<u32> = None;
        for g in glyphs {
            if is_unicode_mark(g.codepoint) || is_default_ignorable(g.codepoint) {
                continue;
            }
            if prev_cluster == Some(g.cluster) {
                continue;
            }
            prev_cluster = Some(g.cluster);
            if enabled_at(g.cluster as usize) {
                g.x_advance += delta_f;
            }
        }
    }
}
