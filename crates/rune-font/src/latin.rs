use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::be::{F2Dot14, GlyphId, round_f32_to_i32, tags, try_reserve};
use crate::error::FontError;
use crate::glyf::apply_gvar_ascii_advances;
use crate::kern::KernSource;
use crate::sfnt::FontRef;
use crate::var::has_non_zero_coords;

const ASCII_LEN: usize = 128;
const ASCII_PAIRS: usize = ASCII_LEN * ASCII_LEN;
const LATIN_LEN: usize = 256;

/// Positioned glyph emitted by the Tier-0 fast-path shaper.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShapedGlyph {
    pub gid: GlyphId,
    pub cluster: u32,
    pub x_advance: f32,
    pub y_advance: f32,
    pub x_offset: f32,
    pub y_offset: f32,
}

/// Compact flat lookup cache for Tier-0 zero-allocation ASCII shaping.
///
/// The 32 KiB flat kerning matrix is allocated only when the font has at least one non-zero
/// ASCII kerning pair, so monospace and unkerned faces keep a single 8-byte `None` pointer.
#[derive(Clone, Debug)]
pub struct AsciiCache {
    /// Glyph ID for each ASCII byte `0x00..=0x7F` (`0` for unmapped entries).
    pub gid: [u16; ASCII_LEN],
    /// Unscaled advance width in font units for each ASCII byte `0x00..=0x7F`.
    pub advance: [i16; ASCII_LEN],
    /// Font `units_per_em` copied from `head` for computing `scale = px_size / units_per_em as f32`.
    pub units_per_em: u16,
    kern: Option<Box<[i16; ASCII_PAIRS]>>,
}

impl AsciiCache {
    /// Builds an [`AsciiCache`] from `font` at its default variation location.
    #[inline]
    pub fn from_font(font: &FontRef<'_>) -> Result<Self, FontError> {
        Self::from_font_at(font, &[])
    }

    /// Builds an [`AsciiCache`] from `font`, applying `HVAR` (or `gvar` phantom-point) advance
    /// deltas at `coords` when non-default coordinates are supplied.
    pub fn from_font_at(font: &FontRef<'_>, coords: &[F2Dot14]) -> Result<Self, FontError> {
        let head = font.head()?;
        let cmap = font.cmap()?;
        let hmtx = font.hmtx()?;
        let varied = has_non_zero_coords(coords);
        let hvar = if varied { font.hvar()? } else { None };

        let mut gid = [0u16; ASCII_LEN];
        let mut advance = [0i16; ASCII_LEN];
        for b in 0..ASCII_LEN {
            let g = cmap.map_codepoint(b as u32).unwrap_or(GlyphId::NOTDEF);
            gid[b] = g.0;
            let base = hmtx.advance(g).unwrap_or(0) as i64;
            let delta = hvar.map_or(0i64, |h| round_f32_to_i32(h.advance_delta(g, coords)) as i64);
            advance[b] = (base + delta).clamp(0, i16::MAX as i64) as i16;
        }
        if varied
            && hvar.is_none()
            && font.table_record(tags::GVAR).is_some()
            && font.table_record(tags::GLYF).is_some()
            && font.table_record(tags::LOCA).is_some()
        {
            apply_gvar_ascii_advances(font, &gid, coords, &mut advance)?;
        }

        let source = KernSource::for_font(font);
        let mut kern: Option<Box<[i16; ASCII_PAIRS]>> = None;
        if !source.is_none() {
            let first_occ: [u8; ASCII_LEN] = core::array::from_fn(|i| {
                gid[..i].iter().position(|&g| g == gid[i]).unwrap_or(i) as u8
            });
            for l in 0..ASCII_LEN {
                let lg = GlyphId(gid[l]);
                if lg.0 == 0 {
                    continue;
                }
                let row = l << 7;
                let prev_l = first_occ[l] as usize;
                if prev_l != l {
                    if let Some(ref mut table) = kern {
                        let prev_row = prev_l << 7;
                        table.copy_within(prev_row..prev_row + ASCII_LEN, row);
                    }
                    continue;
                }
                if !source.may_have_left(lg) {
                    continue;
                }
                for r in 0..ASCII_LEN {
                    let rg = GlyphId(gid[r]);
                    if rg.0 == 0 {
                        continue;
                    }
                    let prev_r = first_occ[r] as usize;
                    let val = if prev_r != r {
                        kern.as_deref().map_or(0, |t| t[row | prev_r])
                    } else {
                        source.pair_value(lg, rg)
                    };
                    if val != 0 {
                        let table = match kern {
                            Some(ref mut t) => t,
                            None => kern.insert(alloc_zeroed_kern()?),
                        };
                        table[row | r] = val;
                    }
                }
            }
        }

        Ok(Self {
            gid,
            advance,
            units_per_em: head.units_per_em,
            kern,
        })
    }

    /// Returns `true` when the font has at least one non-zero ASCII kerning pair.
    #[inline]
    pub const fn has_kerning(&self) -> bool {
        self.kern.is_some()
    }

    /// Returns the unscaled kerning adjustment in font units for an ASCII byte pair.
    #[inline]
    pub fn kern(&self, left: u8, right: u8) -> i16 {
        if left >= 0x80 || right >= 0x80 {
            return 0;
        }
        match self.kern.as_deref() {
            Some(table) => table[((left as usize) << 7) | right as usize],
            None => 0,
        }
    }

    /// Shapes an ASCII byte slice into `out` with zero heap allocations once `out` is warmed up.
    ///
    /// Returns `false` without modifying `out` if any byte is non-ASCII (`>= 0x80`) or if
    /// reserving capacity for `bytes.len()` fails.
    pub fn shape_ascii_fast(&self, bytes: &[u8], scale: f32, out: &mut Vec<ShapedGlyph>) -> bool {
        if !bytes.is_ascii() {
            return false;
        }
        let len = bytes.len();
        if len > out.capacity() && try_reserve(out, len - out.len()).is_err() {
            return false;
        }
        out.clear();
        if len == 0 {
            return true;
        }
        match self.kern.as_deref() {
            Some(table) => {
                for i in 0..len {
                    let cur = (bytes[i] & 0x7F) as usize;
                    let k = if i + 1 < len {
                        table[(cur << 7) | (bytes[i + 1] & 0x7F) as usize]
                    } else {
                        0
                    };
                    out.push(ShapedGlyph {
                        gid: GlyphId(self.gid[cur]),
                        cluster: i as u32,
                        x_advance: (self.advance[cur] as i32 + k as i32) as f32 * scale,
                        y_advance: 0.0,
                        x_offset: 0.0,
                        y_offset: 0.0,
                    });
                }
            }
            None => {
                for (i, &raw) in bytes.iter().enumerate() {
                    let cur = (raw & 0x7F) as usize;
                    out.push(ShapedGlyph {
                        gid: GlyphId(self.gid[cur]),
                        cluster: i as u32,
                        x_advance: self.advance[cur] as f32 * scale,
                        y_advance: 0.0,
                        x_offset: 0.0,
                        y_offset: 0.0,
                    });
                }
            }
        }
        true
    }

    /// Shapes an ASCII byte slice directly into a caller-supplied slice, returning the written count.
    ///
    /// Returns `None` if `bytes` contains non-ASCII bytes or `out.len() < bytes.len()`.
    pub fn shape_ascii_into(
        &self,
        bytes: &[u8],
        scale: f32,
        out: &mut [ShapedGlyph],
    ) -> Option<usize> {
        let len = bytes.len();
        if out.len() < len || !bytes.is_ascii() {
            return None;
        }
        match self.kern.as_deref() {
            Some(table) => {
                for i in 0..len {
                    let cur = (bytes[i] & 0x7F) as usize;
                    let k = if i + 1 < len {
                        table[(cur << 7) | (bytes[i + 1] & 0x7F) as usize]
                    } else {
                        0
                    };
                    out[i] = ShapedGlyph {
                        gid: GlyphId(self.gid[cur]),
                        cluster: i as u32,
                        x_advance: (self.advance[cur] as i32 + k as i32) as f32 * scale,
                        y_advance: 0.0,
                        x_offset: 0.0,
                        y_offset: 0.0,
                    };
                }
            }
            None => {
                for i in 0..len {
                    let cur = (bytes[i] & 0x7F) as usize;
                    out[i] = ShapedGlyph {
                        gid: GlyphId(self.gid[cur]),
                        cluster: i as u32,
                        x_advance: self.advance[cur] as f32 * scale,
                        y_advance: 0.0,
                        x_offset: 0.0,
                        y_offset: 0.0,
                    };
                }
            }
        }
        Some(len)
    }

    /// Returns the exact unscaled total horizontal advance width in font units, or `None` if non-ASCII.
    pub fn measure_ascii_units(&self, bytes: &[u8]) -> Option<i64> {
        if !bytes.is_ascii() {
            return None;
        }
        let len = bytes.len();
        let mut total = 0i64;
        match self.kern.as_deref() {
            Some(table) => {
                for i in 0..len {
                    let cur = (bytes[i] & 0x7F) as usize;
                    total += self.advance[cur] as i64;
                    if i + 1 < len {
                        total += table[(cur << 7) | (bytes[i + 1] & 0x7F) as usize] as i64;
                    }
                }
            }
            None => {
                for &raw in bytes {
                    total += self.advance[(raw & 0x7F) as usize] as i64;
                }
            }
        }
        Some(total)
    }

    /// Returns the total horizontal advance width of an ASCII byte slice, or `None` if non-ASCII.
    #[inline]
    pub fn measure_ascii(&self, bytes: &[u8], scale: f32) -> Option<f32> {
        self.measure_ascii_units(bytes)
            .map(|total| (total as f64 * scale as f64) as f32)
    }
}

fn alloc_zeroed_kern() -> Result<Box<[i16; ASCII_PAIRS]>, FontError> {
    let mut v = Vec::new();
    try_reserve(&mut v, ASCII_PAIRS)?;
    v.resize(ASCII_PAIRS, 0);
    v.into_boxed_slice()
        .try_into()
        .map_err(|_| FontError::OutOfMemory)
}

/// Compact sorted kerning table covering all non-zero Latin-1 (`0x00..=0xFF`) character pairs.
#[derive(Clone, Debug, Default)]
pub struct LatinKern {
    pairs: Box<[(u16, i16)]>,
}

impl LatinKern {
    /// Builds a [`LatinKern`] table from `font` (preferring `GPOS` `kern`, falling back to `kern`).
    pub fn from_font(font: &FontRef<'_>) -> Result<Self, FontError> {
        let cmap = font.cmap()?;
        let source = KernSource::for_font(font);
        if source.is_none() {
            return Ok(Self {
                pairs: vec![].into_boxed_slice(),
            });
        }
        let mut gids = [0u16; LATIN_LEN];
        for (cp, slot) in gids.iter_mut().enumerate() {
            *slot = cmap.map_codepoint(cp as u32).map_or(0, GlyphId::to_u16);
        }
        let first_occ: [u8; LATIN_LEN] = core::array::from_fn(|i| {
            gids[..i].iter().position(|&g| g == gids[i]).unwrap_or(i) as u8
        });
        let mut pairs = Vec::new();
        let mut row_ranges = [(0u32, 0u32); LATIN_LEN];
        let mut row_vals = [0i16; LATIN_LEN];
        for l in 0..LATIN_LEN {
            let lg = GlyphId(gids[l]);
            if lg.0 == 0 {
                continue;
            }
            let hi = (l as u16) << 8;
            let prev_l = first_occ[l] as usize;
            if prev_l != l {
                let (start, end) = row_ranges[prev_l];
                let start = start as usize;
                let end = end as usize;
                let count = end - start;
                if count > 0 {
                    let new_start = pairs.len();
                    try_reserve(&mut pairs, count)?;
                    for i in start..end {
                        let (entry_key, val) = pairs[i];
                        pairs.push((hi | (entry_key & 0x00FF), val));
                    }
                    row_ranges[l] = (new_start as u32, pairs.len() as u32);
                }
                continue;
            }
            if !source.may_have_left(lg) {
                continue;
            }
            let row_start = pairs.len();
            for r in 0..LATIN_LEN {
                let rg = GlyphId(gids[r]);
                if rg.0 == 0 {
                    continue;
                }
                let prev_r = first_occ[r] as usize;
                let val = if prev_r != r {
                    row_vals[prev_r]
                } else {
                    source.pair_value(lg, rg)
                };
                row_vals[r] = val;
                if val != 0 {
                    try_reserve(&mut pairs, 1)?;
                    pairs.push((hi | r as u16, val));
                }
            }
            row_ranges[l] = (row_start as u32, pairs.len() as u32);
        }
        Ok(Self {
            pairs: pairs.into_boxed_slice(),
        })
    }

    /// Returns the number of stored non-zero kerning pairs.
    #[inline]
    pub const fn pair_count(&self) -> usize {
        self.pairs.len()
    }

    /// Returns `true` when no non-zero Latin-1 kerning pairs were recorded.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// Looks up the unscaled kerning adjustment in font units for two Latin-1 code points (`0..=255`).
    pub fn kern(&self, left: u8, right: u8) -> i16 {
        let needle = ((left as u16) << 8) | right as u16;
        let mut lo = 0usize;
        let mut hi = self.pairs.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.pairs[mid].0.cmp(&needle) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return self.pairs[mid].1,
            }
        }
        0
    }
}