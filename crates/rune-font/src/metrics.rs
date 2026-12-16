use crate::be::{Fixed, GlyphId, i16_at, i32_at, tags, u16_at, u32_at};
use crate::error::FontError;

/// Parsed `head` (font header) table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Head {
    pub flags: u16,
    pub units_per_em: u16,
    pub x_min: i16,
    pub y_min: i16,
    pub x_max: i16,
    pub y_max: i16,
    pub mac_style: u16,
    pub lowest_rec_ppem: u16,
    pub index_to_loc_format: i16,
}

impl Head {
    /// Parses a `head` table from its raw bytes.
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 54 {
            return Err(FontError::InvalidTable(tags::HEAD));
        }
        let flags = u16_at(data, 16).ok_or(FontError::InvalidTable(tags::HEAD))?;
        let units_per_em = u16_at(data, 18).ok_or(FontError::InvalidTable(tags::HEAD))?;
        if units_per_em == 0 {
            return Err(FontError::InvalidTable(tags::HEAD));
        }
        let x_min = i16_at(data, 36).ok_or(FontError::InvalidTable(tags::HEAD))?;
        let y_min = i16_at(data, 38).ok_or(FontError::InvalidTable(tags::HEAD))?;
        let x_max = i16_at(data, 40).ok_or(FontError::InvalidTable(tags::HEAD))?;
        let y_max = i16_at(data, 42).ok_or(FontError::InvalidTable(tags::HEAD))?;
        let mac_style = u16_at(data, 44).ok_or(FontError::InvalidTable(tags::HEAD))?;
        let lowest_rec_ppem = u16_at(data, 46).ok_or(FontError::InvalidTable(tags::HEAD))?;
        let index_to_loc_format = i16_at(data, 50).ok_or(FontError::InvalidTable(tags::HEAD))?;
        if index_to_loc_format != 0 && index_to_loc_format != 1 {
            return Err(FontError::InvalidTable(tags::HEAD));
        }
        Ok(Self {
            flags,
            units_per_em,
            x_min,
            y_min,
            x_max,
            y_max,
            mac_style,
            lowest_rec_ppem,
            index_to_loc_format,
        })
    }

    /// Returns the font-wide bounding box `[x_min, y_min, x_max, y_max]`.
    #[inline]
    pub const fn bbox(&self) -> [i16; 4] {
        [self.x_min, self.y_min, self.x_max, self.y_max]
    }

    /// Returns `true` when `loca` stores 32-bit offsets (`index_to_loc_format == 1`).
    #[inline]
    pub const fn is_long_loca(&self) -> bool {
        self.index_to_loc_format == 1
    }
}

/// Parsed `hhea` (horizontal header) table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hhea {
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub advance_width_max: u16,
    pub min_left_side_bearing: i16,
    pub min_right_side_bearing: i16,
    pub x_max_extent: i16,
    pub caret_slope_rise: i16,
    pub caret_slope_run: i16,
    pub caret_offset: i16,
    pub number_of_h_metrics: u16,
}

impl Hhea {
    /// Parses an `hhea` table from its raw bytes.
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        if data.len() < 36 {
            return Err(FontError::InvalidTable(tags::HHEA));
        }
        let err = FontError::InvalidTable(tags::HHEA);
        Ok(Self {
            ascender: i16_at(data, 4).ok_or(err)?,
            descender: i16_at(data, 6).ok_or(err)?,
            line_gap: i16_at(data, 8).ok_or(err)?,
            advance_width_max: u16_at(data, 10).ok_or(err)?,
            min_left_side_bearing: i16_at(data, 12).ok_or(err)?,
            min_right_side_bearing: i16_at(data, 14).ok_or(err)?,
            x_max_extent: i16_at(data, 16).ok_or(err)?,
            caret_slope_rise: i16_at(data, 18).ok_or(err)?,
            caret_slope_run: i16_at(data, 20).ok_or(err)?,
            caret_offset: i16_at(data, 22).ok_or(err)?,
            number_of_h_metrics: u16_at(data, 34).ok_or(err)?,
        })
    }

    /// Returns `(caret_slope_rise, caret_slope_run)`.
    #[inline]
    pub const fn caret_slope(&self) -> (i16, i16) {
        (self.caret_slope_rise, self.caret_slope_run)
    }
}

/// Parsed `maxp` (maximum profile) table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Maxp {
    pub version: u32,
    pub num_glyphs: u16,
    pub max_points: Option<u16>,
    pub max_contours: Option<u16>,
    pub max_composite_points: Option<u16>,
    pub max_composite_contours: Option<u16>,
}

impl Maxp {
    /// Parses a `maxp` table (version 0.5 or 1.0).
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::MAXP);
        if data.len() < 6 {
            return Err(err);
        }
        let version = u32_at(data, 0).ok_or(err)?;
        let num_glyphs = u16_at(data, 4).ok_or(err)?;
        if version == 0x0001_0000 && data.len() >= 14 {
            Ok(Self {
                version,
                num_glyphs,
                max_points: u16_at(data, 6),
                max_contours: u16_at(data, 8),
                max_composite_points: u16_at(data, 10),
                max_composite_contours: u16_at(data, 12),
            })
        } else {
            Ok(Self {
                version,
                num_glyphs,
                max_points: None,
                max_contours: None,
                max_composite_points: None,
                max_composite_contours: None,
            })
        }
    }
}

/// Parsed `OS/2` (OS/2 and Windows metrics) table, versions 0 through 5.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Os2 {
    pub version: u16,
    pub x_avg_char_width: i16,
    pub weight_class: u16,
    pub width_class: u16,
    pub fs_type: u16,
    pub strikeout_size: i16,
    pub strikeout_position: i16,
    pub family_class: i16,
    pub fs_selection: u16,
    pub first_char_index: u16,
    pub last_char_index: u16,
    pub s_typo_ascender: i16,
    pub s_typo_descender: i16,
    pub s_typo_line_gap: i16,
    pub us_win_ascent: u16,
    pub us_win_descent: u16,
    pub sx_height: Option<i16>,
    pub s_cap_height: Option<i16>,
    pub default_char: Option<u16>,
    pub break_char: Option<u16>,
    pub max_context: Option<u16>,
    pub lower_optical_point_size: Option<u16>,
    pub upper_optical_point_size: Option<u16>,
}

impl Os2 {
    /// `fsSelection` bit for italic style.
    pub const FS_ITALIC: u16 = 1 << 0;
    /// `fsSelection` bit for bold style.
    pub const FS_BOLD: u16 = 1 << 5;
    /// `fsSelection` bit for regular style.
    pub const FS_REGULAR: u16 = 1 << 6;
    /// `fsSelection` bit indicating typographic metrics are preferred for line spacing.
    pub const FS_USE_TYPO_METRICS: u16 = 1 << 7;
    /// `fsSelection` bit for oblique style.
    pub const FS_OBLIQUE: u16 = 1 << 9;

    /// Parses an `OS/2` table (versions 0 through 5).
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::OS2);
        if data.len() < 78 {
            return Err(err);
        }
        let version = u16_at(data, 0).ok_or(err)?;
        let min_len = match version {
            0 => 78,
            1 => 86,
            2..=4 => 96,
            _ => 100,
        };
        if data.len() < min_len {
            return Err(err);
        }
        let has_v2 = version >= 2;
        let has_v5 = version >= 5;
        Ok(Self {
            version,
            x_avg_char_width: i16_at(data, 2).ok_or(err)?,
            weight_class: u16_at(data, 4).ok_or(err)?,
            width_class: u16_at(data, 6).ok_or(err)?,
            fs_type: u16_at(data, 8).ok_or(err)?,
            strikeout_size: i16_at(data, 26).ok_or(err)?,
            strikeout_position: i16_at(data, 28).ok_or(err)?,
            family_class: i16_at(data, 30).ok_or(err)?,
            fs_selection: u16_at(data, 62).ok_or(err)?,
            first_char_index: u16_at(data, 64).ok_or(err)?,
            last_char_index: u16_at(data, 66).ok_or(err)?,
            s_typo_ascender: i16_at(data, 68).ok_or(err)?,
            s_typo_descender: i16_at(data, 70).ok_or(err)?,
            s_typo_line_gap: i16_at(data, 72).ok_or(err)?,
            us_win_ascent: u16_at(data, 74).ok_or(err)?,
            us_win_descent: u16_at(data, 76).ok_or(err)?,
            sx_height: if has_v2 { i16_at(data, 86) } else { None },
            s_cap_height: if has_v2 { i16_at(data, 88) } else { None },
            default_char: if has_v2 { u16_at(data, 90) } else { None },
            break_char: if has_v2 { u16_at(data, 92) } else { None },
            max_context: if has_v2 { u16_at(data, 94) } else { None },
            lower_optical_point_size: if has_v5 { u16_at(data, 96) } else { None },
            upper_optical_point_size: if has_v5 { u16_at(data, 98) } else { None },
        })
    }

    /// Returns `(strikeout_position, strikeout_size)`.
    #[inline]
    pub const fn strikeout(&self) -> (i16, i16) {
        (self.strikeout_position, self.strikeout_size)
    }

    #[inline]
    pub const fn is_italic(&self) -> bool {
        (self.fs_selection & Self::FS_ITALIC) != 0
    }

    #[inline]
    pub const fn is_bold(&self) -> bool {
        (self.fs_selection & Self::FS_BOLD) != 0
    }

    #[inline]
    pub const fn is_regular(&self) -> bool {
        (self.fs_selection & Self::FS_REGULAR) != 0
    }

    #[inline]
    pub const fn is_oblique(&self) -> bool {
        (self.fs_selection & Self::FS_OBLIQUE) != 0
    }

    #[inline]
    pub const fn use_typo_metrics(&self) -> bool {
        (self.fs_selection & Self::FS_USE_TYPO_METRICS) != 0
    }
}

/// Parsed `post` (PostScript) table header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Post {
    pub version: u32,
    pub italic_angle: Fixed,
    pub underline_position: i16,
    pub underline_thickness: i16,
    pub is_fixed_pitch: bool,
}

impl Post {
    /// Parses a `post` table header (32 bytes minimum).
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::POST);
        if data.len() < 32 {
            return Err(err);
        }
        Ok(Self {
            version: u32_at(data, 0).ok_or(err)?,
            italic_angle: Fixed(i32_at(data, 4).ok_or(err)?),
            underline_position: i16_at(data, 8).ok_or(err)?,
            underline_thickness: i16_at(data, 10).ok_or(err)?,
            is_fixed_pitch: u32_at(data, 12).ok_or(err)? != 0,
        })
    }
}

/// Zero-copy `hmtx` (horizontal metrics) table reader.
#[derive(Clone, Copy, Debug)]
pub struct Hmtx<'a> {
    data: &'a [u8],
    number_of_h_metrics: u16,
    num_glyphs: u16,
}

impl<'a> Hmtx<'a> {
    /// Validates and wraps an `hmtx` table using `hhea.number_of_h_metrics` and `maxp.num_glyphs`.
    pub fn parse(
        data: &'a [u8],
        number_of_h_metrics: u16,
        num_glyphs: u16,
    ) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::HMTX);
        if num_glyphs == 0 {
            return Ok(Self {
                data,
                number_of_h_metrics: 0,
                num_glyphs: 0,
            });
        }
        if number_of_h_metrics == 0 || number_of_h_metrics > num_glyphs {
            return Err(err);
        }
        let long_bytes = (number_of_h_metrics as usize)
            .checked_mul(4)
            .ok_or(FontError::Overflow)?;
        let trailing_bytes = ((num_glyphs - number_of_h_metrics) as usize)
            .checked_mul(2)
            .ok_or(FontError::Overflow)?;
        let required = long_bytes
            .checked_add(trailing_bytes)
            .ok_or(FontError::Overflow)?;
        if required > data.len() {
            return Err(err);
        }
        Ok(Self {
            data,
            number_of_h_metrics,
            num_glyphs,
        })
    }

    /// Returns the total glyph count validated against this table.
    #[inline]
    pub const fn num_glyphs(&self) -> u16 {
        self.num_glyphs
    }

    /// Returns the unscaled advance width in font units for `gid`.
    #[inline]
    pub fn advance(&self, gid: GlyphId) -> Option<u16> {
        if gid.0 >= self.num_glyphs {
            return None;
        }
        let idx = if gid.0 < self.number_of_h_metrics {
            gid.0 as usize
        } else {
            (self.number_of_h_metrics - 1) as usize
        };
        u16_at(self.data, idx * 4)
    }

    /// Returns the unscaled left side bearing in font units for `gid`.
    #[inline]
    pub fn lsb(&self, gid: GlyphId) -> Option<i16> {
        if gid.0 >= self.num_glyphs {
            return None;
        }
        if gid.0 < self.number_of_h_metrics {
            i16_at(self.data, gid.0 as usize * 4 + 2)
        } else {
            let base = self.number_of_h_metrics as usize * 4;
            let extra = (gid.0 - self.number_of_h_metrics) as usize * 2;
            i16_at(self.data, base + extra)
        }
    }

    /// Returns `(advance_width, lsb)` in font units for `gid`.
    #[inline]
    pub fn h_metrics(&self, gid: GlyphId) -> Option<(u16, i16)> {
        Some((self.advance(gid)?, self.lsb(gid)?))
    }
}

/// Parsed `vhea` (vertical header) table (versions 1.0 and 1.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vhea {
    pub version: u32,
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub advance_height_max: i16,
    pub min_top_side_bearing: i16,
    pub min_bottom_side_bearing: i16,
    pub y_max_extent: i16,
    pub caret_slope_rise: i16,
    pub caret_slope_run: i16,
    pub caret_offset: i16,
    pub number_of_long_ver_metrics: u16,
}

impl Vhea {
    /// Parses a `vhea` table from its raw bytes.
    pub fn parse(data: &[u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::VHEA);
        if data.len() < 36 {
            return Err(err);
        }
        Ok(Self {
            version: u32_at(data, 0).ok_or(err)?,
            ascender: i16_at(data, 4).ok_or(err)?,
            descender: i16_at(data, 6).ok_or(err)?,
            line_gap: i16_at(data, 8).ok_or(err)?,
            advance_height_max: i16_at(data, 10).ok_or(err)?,
            min_top_side_bearing: i16_at(data, 12).ok_or(err)?,
            min_bottom_side_bearing: i16_at(data, 14).ok_or(err)?,
            y_max_extent: i16_at(data, 16).ok_or(err)?,
            caret_slope_rise: i16_at(data, 18).ok_or(err)?,
            caret_slope_run: i16_at(data, 20).ok_or(err)?,
            caret_offset: i16_at(data, 22).ok_or(err)?,
            number_of_long_ver_metrics: u16_at(data, 34).ok_or(err)?,
        })
    }

    /// Returns `(caret_slope_rise, caret_slope_run)`.
    #[inline]
    pub const fn caret_slope(&self) -> (i16, i16) {
        (self.caret_slope_rise, self.caret_slope_run)
    }
}

/// Zero-copy `vmtx` (vertical metrics) table reader.
#[derive(Clone, Copy, Debug)]
pub struct Vmtx<'a> {
    data: &'a [u8],
    number_of_long_ver_metrics: u16,
    num_glyphs: u16,
}

impl<'a> Vmtx<'a> {
    /// Validates and wraps a `vmtx` table using `vhea.number_of_long_ver_metrics` and `maxp.num_glyphs`.
    pub fn parse(
        data: &'a [u8],
        number_of_long_ver_metrics: u16,
        num_glyphs: u16,
    ) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::VMTX);
        if num_glyphs == 0 {
            return Ok(Self {
                data,
                number_of_long_ver_metrics: 0,
                num_glyphs: 0,
            });
        }
        if number_of_long_ver_metrics == 0 || number_of_long_ver_metrics > num_glyphs {
            return Err(err);
        }
        let long_bytes = (number_of_long_ver_metrics as usize)
            .checked_mul(4)
            .ok_or(FontError::Overflow)?;
        let trailing_bytes = ((num_glyphs - number_of_long_ver_metrics) as usize)
            .checked_mul(2)
            .ok_or(FontError::Overflow)?;
        let required = long_bytes
            .checked_add(trailing_bytes)
            .ok_or(FontError::Overflow)?;
        if required > data.len() {
            return Err(err);
        }
        Ok(Self {
            data,
            number_of_long_ver_metrics,
            num_glyphs,
        })
    }

    /// Returns the total glyph count validated against this table.
    #[inline]
    pub const fn num_glyphs(&self) -> u16 {
        self.num_glyphs
    }

    /// Returns the unscaled advance height in font units for `gid`.
    #[inline]
    pub fn advance(&self, gid: GlyphId) -> Option<u16> {
        if gid.0 >= self.num_glyphs {
            return None;
        }
        let idx = if gid.0 < self.number_of_long_ver_metrics {
            gid.0 as usize
        } else {
            (self.number_of_long_ver_metrics - 1) as usize
        };
        u16_at(self.data, idx * 4)
    }

    /// Returns the unscaled top side bearing in font units for `gid`.
    #[inline]
    pub fn tsb(&self, gid: GlyphId) -> Option<i16> {
        if gid.0 >= self.num_glyphs {
            return None;
        }
        if gid.0 < self.number_of_long_ver_metrics {
            i16_at(self.data, gid.0 as usize * 4 + 2)
        } else {
            let base = self.number_of_long_ver_metrics as usize * 4;
            let extra = (gid.0 - self.number_of_long_ver_metrics) as usize * 2;
            i16_at(self.data, base + extra)
        }
    }

    /// Returns `(advance_height, tsb)` in font units for `gid`.
    #[inline]
    pub fn v_metrics(&self, gid: GlyphId) -> Option<(u16, i16)> {
        Some((self.advance(gid)?, self.tsb(gid)?))
    }
}