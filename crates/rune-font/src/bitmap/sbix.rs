use crate::be::{GlyphId, Tag, i16_at, slice_at, tags, tail_at, u16_at, u32_at};
use crate::error::FontError;

/// Maximum indirection depth allowed when resolving chained `sbix` `'dupe'` glyph entries.
pub const MAX_SBIX_DUPE_DEPTH: usize = 8;

/// Standard OpenType/Apple `sbix` `graphicType` four-byte tags.
pub mod sbix_type {
    use crate::be::Tag;

    pub const PNG: Tag = Tag::new(*b"png ");
    pub const JPG: Tag = Tag::new(*b"jpg ");
    pub const TIFF: Tag = Tag::new(*b"tiff");
    pub const PDF: Tag = Tag::new(*b"pdf ");
    pub const MASK: Tag = Tag::new(*b"mask");
    pub const DUPE: Tag = Tag::new(*b"dupe");
    pub const FLIP: Tag = Tag::new(*b"flip");
}

/// Zero-copy `sbix` glyph payload returned by [`SbixStrike::glyph`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SbixGlyph<'a> {
    pub origin_offset_x: i16,
    pub origin_offset_y: i16,
    pub graphic_type: Tag,
    pub data: &'a [u8],
}

/// Zero-copy view of a single `sbix` strike (fixed `ppem` and `resolution` PPI).
#[derive(Clone, Copy, Debug)]
pub struct SbixStrike<'a> {
    data: &'a [u8],
    ppem: u16,
    resolution: u16,
    num_glyphs: u16,
}

impl<'a> SbixStrike<'a> {
    /// Returns the strike's size in pixels per em.
    #[inline]
    pub const fn ppem(&self) -> u16 {
        self.ppem
    }

    /// Returns the strike's device resolution in pixels per inch (typically `72`).
    #[inline]
    pub const fn resolution(&self) -> u16 {
        self.resolution
    }

    fn raw_entry(&self, gid: u16) -> Option<(Tag, &'a [u8])> {
        if gid >= self.num_glyphs {
            return None;
        }
        let off_pos = 4 + gid as usize * 4;
        let start = u32_at(self.data, off_pos)? as usize;
        let end = u32_at(self.data, off_pos + 4)? as usize;
        if end <= start {
            return None;
        }
        let entry = slice_at(self.data, start, end - start)?;
        let tag = Tag::from_u32(u32_at(entry, 4)?);
        Some((tag, entry.get(8..).unwrap_or(&[])))
    }

    /// Returns the bitmap payload for `gid`, following `'dupe'` references up to
    /// [`MAX_SBIX_DUPE_DEPTH`] hops. Returns `Ok(None)` when `gid` has no bitmap in this strike.
    pub fn glyph(&self, gid: GlyphId) -> Result<Option<SbixGlyph<'a>>, FontError> {
        let err = FontError::InvalidTable(tags::SBIX);
        let mut current = gid;
        let mut depth = 0usize;
        loop {
            if current.0 >= self.num_glyphs {
                return Ok(None);
            }
            let off_pos = 4 + current.0 as usize * 4;
            let start = u32_at(self.data, off_pos).ok_or(err)? as usize;
            let end = u32_at(self.data, off_pos + 4).ok_or(err)? as usize;
            if start == end {
                return Ok(None);
            }
            if end < start {
                return Err(err);
            }
            let entry = slice_at(self.data, start, end - start).ok_or(err)?;
            if entry.len() < 8 {
                return Err(err);
            }
            let origin_offset_x = i16_at(entry, 0).ok_or(err)?;
            let origin_offset_y = i16_at(entry, 2).ok_or(err)?;
            let graphic_type = Tag::from_u32(u32_at(entry, 4).ok_or(err)?);
            let payload = &entry[8..];
            if graphic_type == sbix_type::DUPE {
                if depth >= MAX_SBIX_DUPE_DEPTH {
                    return Err(FontError::CompositeDepthExceeded);
                }
                let target = u16_at(payload, 0).ok_or(err)?;
                current = GlyphId(target);
                depth += 1;
                continue;
            }
            return Ok(Some(SbixGlyph {
                origin_offset_x,
                origin_offset_y,
                graphic_type,
                data: payload,
            }));
        }
    }
}

/// Zero-copy `sbix` (standard bitmap graphics) table reader (version 1).
#[derive(Clone, Copy, Debug)]
pub struct Sbix<'a> {
    data: &'a [u8],
    flags: u16,
    num_strikes: u32,
    num_glyphs: u16,
}

impl<'a> Sbix<'a> {
    /// Parses an `sbix` table (version 1) using `num_glyphs` from `maxp`.
    pub fn parse(data: &'a [u8], num_glyphs: u16) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::SBIX);
        if data.len() < 8 {
            return Err(err);
        }
        let version = u16_at(data, 0).ok_or(err)?;
        if version != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let flags = u16_at(data, 2).ok_or(err)?;
        let num_strikes = u32_at(data, 4).ok_or(err)?;
        let offsets_end = 8usize
            .checked_add((num_strikes as usize).checked_mul(4).ok_or(FontError::Overflow)?)
            .ok_or(FontError::Overflow)?;
        if offsets_end > data.len() {
            return Err(err);
        }
        Ok(Self {
            data,
            flags,
            num_strikes,
            num_glyphs,
        })
    }

    #[inline]
    pub const fn flags(&self) -> u16 {
        self.flags
    }

    #[inline]
    pub const fn strike_count(&self) -> u32 {
        self.num_strikes
    }

    /// Returns the strike at `index`, validating its glyph-offset array length.
    pub fn strike(&self, index: u32) -> Result<Option<SbixStrike<'a>>, FontError> {
        if index >= self.num_strikes {
            return Ok(None);
        }
        let err = FontError::InvalidTable(tags::SBIX);
        let strike_off = u32_at(self.data, 8 + index as usize * 4).ok_or(err)? as usize;
        let strike_data = tail_at(self.data, strike_off).ok_or(err)?;
        let ppem = u16_at(strike_data, 0).ok_or(err)?;
        let resolution = u16_at(strike_data, 2).ok_or(err)?;
        let offset_count = (self.num_glyphs as usize)
            .checked_add(1)
            .ok_or(FontError::Overflow)?;
        let header_end = 4usize
            .checked_add(offset_count.checked_mul(4).ok_or(FontError::Overflow)?)
            .ok_or(FontError::Overflow)?;
        if header_end > strike_data.len() {
            return Err(err);
        }
        Ok(Some(SbixStrike {
            data: strike_data,
            ppem,
            resolution,
            num_glyphs: self.num_glyphs,
        }))
    }

    /// Returns `true` when any strike holds a non-PNG image for `gid`, following a single `'dupe'`
    /// hop within the same strike (a second `'dupe'` counts as non-PNG).
    pub fn has_non_png_glyph(&self, gid: u16) -> bool {
        for i in 0..self.num_strikes {
            let Ok(Some(strike)) = self.strike(i) else {
                continue;
            };
            let Some((tag, payload)) = strike.raw_entry(gid) else {
                continue;
            };
            let tag = if tag == sbix_type::DUPE {
                let Some(other) = u16_at(payload, 0) else {
                    continue;
                };
                let Some((target_tag, _)) = strike.raw_entry(other) else {
                    continue;
                };
                target_tag
            } else {
                tag
            };
            if tag != sbix_type::PNG {
                return true;
            }
        }
        false
    }

    /// Selects the smallest valid strike with `ppem >= target_ppem`, or the largest available.
    pub fn best_strike(&self, target_ppem: u16) -> Option<SbixStrike<'a>> {
        let mut best_ge: Option<SbixStrike<'a>> = None;
        let mut best_lt: Option<SbixStrike<'a>> = None;
        for i in 0..self.num_strikes {
            let Ok(Some(s)) = self.strike(i) else {
                continue;
            };
            if s.ppem >= target_ppem {
                if best_ge.is_none_or(|b| s.ppem < b.ppem) {
                    best_ge = Some(s);
                }
            } else if best_lt.is_none_or(|b| s.ppem > b.ppem) {
                best_lt = Some(s);
            }
        }
        best_ge.or(best_lt)
    }
}
