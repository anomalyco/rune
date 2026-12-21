use alloc::vec::Vec;

use crate::be::{
    F2Dot14, Fixed, GlyphId, i16_at, i32_at, slice_at, tags, tail_at, u8_at, u16_at, u32_at,
};
use crate::error::FontError;
use crate::outline::Rect;
use crate::sfnt::{FontRef, round_half_up_i32};
use crate::var::has_non_zero_coords;

const POST_V1: u32 = 0x0001_0000;
const POST_V2: u32 = 0x0002_0000;
const DEFAULT_GLYPH_NAME_COUNT: usize = 258;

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
    unicode_ranges: [u32; 4],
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
            unicode_ranges: [
                u32_at(data, 42).ok_or(err)?,
                u32_at(data, 46).ok_or(err)?,
                u32_at(data, 50).ok_or(err)?,
                u32_at(data, 54).ok_or(err)?,
            ],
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

    /// Returns `[ulUnicodeRange1, ulUnicodeRange2, ulUnicodeRange3, ulUnicodeRange4]`.
    #[inline]
    pub const fn unicode_ranges(&self) -> [u32; 4] {
        self.unicode_ranges
    }
}

/// Parsed `post` (PostScript) table supporting format 1.0 and 2.0 glyph-name lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Post<'a> {
    pub version: u32,
    pub italic_angle: Fixed,
    pub underline_position: i16,
    pub underline_thickness: i16,
    pub is_fixed_pitch: bool,
    data: &'a [u8],
}

impl<'a> Post<'a> {
    /// Parses a `post` table (32 bytes minimum).
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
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
            data,
        })
    }

    /// Returns the lowest glyph ID carrying PostScript `name` in `post` formats 1.0 and 2.0.
    pub fn glyph_id_by_name(&self, name: &str) -> Option<u16> {
        if !name.is_ascii() { return None; }
        let needle = name.as_bytes();
        let std_idx = DEFAULT_GLYPH_BY_NAME
            .binary_search_by(|&i| default_glyph_bytes(usize::from(i)).cmp(needle))
            .ok().map(|k| DEFAULT_GLYPH_BY_NAME[k]);
        match self.version {
            POST_V1 => std_idx,
            POST_V2 => post_v2_glyph_id(self.data, std_idx, needle),
            _ => None,
        }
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

/// Offset and thickness for an underline or strikeout decoration.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Decoration {
    pub offset: f32,
    pub thickness: f32,
}

/// Global font metrics scaled for optional `ppem` and normalized variation coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScaledMetrics {
    pub units_per_em: u16,
    pub glyph_count: u16,
    pub is_monospace: bool,
    pub italic_angle: f32,
    pub ascent: f32,
    pub descent: f32,
    pub leading: f32,
    pub cap_height: Option<f32>,
    pub x_height: Option<f32>,
    pub average_width: Option<f32>,
    pub max_width: Option<f32>,
    pub underline: Option<Decoration>,
    pub strikeout: Option<Decoration>,
    pub bounds: Option<Rect>,
}

pub(crate) fn scaled_metrics(
    font: &FontRef<'_>,
    ppem: Option<f32>,
    coords: &[F2Dot14],
) -> ScaledMetrics {
    let head = font.head().ok();
    let units_per_em = head.map_or(0, |h| h.units_per_em);
    let mut metrics = ScaledMetrics {
        units_per_em,
        ..Default::default()
    };
    if let Ok(maxp) = font.maxp() {
        metrics.glyph_count = maxp.num_glyphs;
    }
    let post = font.post().ok();
    if let Some(p) = post {
        metrics.is_monospace = p.is_fixed_pitch;
        metrics.italic_angle = (p.italic_angle.to_raw() as f64 / 65536.0) as f32;
    }
    let scale = match ppem {
        Some(p) if !p.is_finite() || p < 0.0 => return metrics,
        Some(p) if p == 0.0 => 0.0,
        Some(p) if units_per_em != 0 => f64::from(p) / f64::from(units_per_em),
        _ => 1.0,
    };
    let scale_f = |v: f64| -> f32 {
        let r = v * scale;
        if !r.is_finite() || r == 0.0 {
            0.0
        } else {
            r.clamp(f64::from(-f32::MAX), f64::from(f32::MAX)) as f32
        }
    };
    let mvar = has_non_zero_coords(coords).then(|| font.mvar().ok().flatten()).flatten();
    let delta = |tag| {
        mvar.as_ref()
            .and_then(|m| m.delta(tag, coords))
            .map_or(0.0, |d| f64::from(round_half_up_i32(d)))
    };
    if let Some(h) = head {
        metrics.bounds = Some(Rect {
            x_min: scale_f(f64::from(h.x_min)),
            y_min: scale_f(f64::from(h.y_min)),
            x_max: scale_f(f64::from(h.x_max)),
            y_max: scale_f(f64::from(h.y_max)),
        });
    }
    if let Some(p) = post {
        metrics.underline = Some(Decoration {
            offset: scale_f(f64::from(p.underline_position) + delta(tags::UNDO)),
            thickness: scale_f(f64::from(p.underline_thickness) + delta(tags::UNDS)),
        });
    }
    let hhea = font.hhea().ok();
    if let Some(h) = hhea {
        metrics.max_width = Some(scale_f(f64::from(h.advance_width_max)));
    }
    let os2 = font.os2().ok();
    let (mut asc, mut desc, mut lead, mut used_typo) = (0.0, 0.0, 0.0, false);
    if let Some(o) = os2 {
        if o.use_typo_metrics() {
            (asc, desc, lead) = (
                f64::from(o.s_typo_ascender),
                f64::from(o.s_typo_descender),
                f64::from(o.s_typo_line_gap),
            );
            used_typo = true;
        }
        metrics.average_width = Some(scale_f(f64::from(o.x_avg_char_width)));
        metrics.cap_height = o.s_cap_height.map(|v| scale_f(f64::from(v) + delta(tags::CPHT)));
        metrics.x_height = o.sx_height.map(|v| scale_f(f64::from(v) + delta(tags::XHGT)));
        metrics.strikeout = Some(Decoration {
            offset: scale_f(f64::from(o.strikeout_position) + delta(tags::STRO)),
            thickness: scale_f(f64::from(o.strikeout_size) + delta(tags::STRS)),
        });
    }
    if !used_typo {
        if let Some(h) = hhea {
            (asc, desc, lead) = (f64::from(h.ascender), f64::from(h.descender), f64::from(h.line_gap));
        }
        if asc == 0.0
            && desc == 0.0
            && let Some(o) = os2
        {
            if o.s_typo_ascender != 0 || o.s_typo_descender != 0 {
                (asc, desc, lead) = (
                    f64::from(o.s_typo_ascender),
                    f64::from(o.s_typo_descender),
                    f64::from(o.s_typo_line_gap),
                );
            } else {
                (asc, desc) = (f64::from(o.us_win_ascent), -f64::from(o.us_win_descent));
            }
        }
    }
    metrics.ascent = scale_f(asc + delta(tags::HASC));
    metrics.descent = scale_f(desc + delta(tags::HDSC));
    metrics.leading = scale_f(lead + delta(tags::HLGP));
    metrics
}

fn post_v2_glyph_id(data: &[u8], std_idx: Option<u16>, needle: &[u8]) -> Option<u16> {
    let indices = slice_at(data, 34, (u16_at(data, 32)? as usize).checked_mul(2)?)?;
    let strings = tail_at(data, 34 + indices.len())?;
    let (mut first_extra, mut dup_extras, mut pos, mut extra) = (None, Vec::new(), 0, 0);
    while let Some(len) = u8_at(strings, pos).map(usize::from)
        && let Some(raw) = slice_at(strings, pos + 1, len)
        && let Ok(name_idx) = u16::try_from(DEFAULT_GLYPH_NAME_COUNT + extra)
    {
        if raw == needle && *first_extra.get_or_insert(name_idx) != name_idx {
            dup_extras.push(name_idx);
        }
        pos += 1 + len;
        extra += 1;
    }
    if std_idx.is_none() && first_extra.is_none() {
        return None;
    }
    for (gid, pair) in indices.chunks_exact(2).enumerate() {
        let idx = u16::from_be_bytes([pair[0], pair[1]]);
        let dup = !dup_extras.is_empty() && dup_extras.binary_search(&idx).is_ok();
        if std_idx == Some(idx) || first_extra == Some(idx) || dup {
            return Some(gid as u16);
        }
    }
    None
}

#[inline] fn default_glyph_bytes(idx: usize) -> &'static [u8] {
    let (s, e) = (DEFAULT_GLYPH_NAME_OFFSETS[idx], DEFAULT_GLYPH_NAME_OFFSETS[idx + 1]);
    &DEFAULT_GLYPH_NAMES_POOL.as_bytes()[usize::from(s)..usize::from(e)]
}

const DEFAULT_GLYPH_NAMES_POOL: &str = concat!(
    ".notdef.nullnonmarkingreturnspaceexclamquotedblnumbersigndollarpercentampersandquotesinglepa",
    "renleftparenrightasteriskpluscommahyphenperiodslashzeroonetwothreefourfivesixseveneightninec",
    "olonsemicolonlessequalgreaterquestionatABCDEFGHIJKLMNOPQRSTUVWXYZbracketleftbackslashbracket",
    "rightasciicircumunderscoregraveabcdefghijklmnopqrstuvwxyzbraceleftbarbracerightasciitildeAdi",
    "eresisAringCcedillaEacuteNtildeOdieresisUdieresisaacuteagraveacircumflexadieresisatildearing",
    "ccedillaeacuteegraveecircumflexedieresisiacuteigraveicircumflexidieresisntildeoacuteograveoc",
    "ircumflexodieresisotildeuacuteugraveucircumflexudieresisdaggerdegreecentsterlingsectionbulle",
    "tparagraphgermandblsregisteredcopyrighttrademarkacutedieresisnotequalAEOslashinfinityplusmin",
    "uslessequalgreaterequalyenmupartialdiffsummationproductpiintegralordfeminineordmasculineOmeg",
    "aaeoslashquestiondownexclamdownlogicalnotradicalflorinapproxequalDeltaguillemotleftguillemot",
    "rightellipsisnonbreakingspaceAgraveAtildeOtildeOEoeendashemdashquotedblleftquotedblrightquot",
    "eleftquoterightdividelozengeydieresisYdieresisfractioncurrencyguilsinglleftguilsinglrightfif",
    "ldaggerdblperiodcenteredquotesinglbasequotedblbaseperthousandAcircumflexEcircumflexAacuteEdi",
    "eresisEgraveIacuteIcircumflexIdieresisIgraveOacuteOcircumflexappleOgraveUacuteUcircumflexUgr",
    "avedotlessicircumflextildemacronbrevedotaccentringcedillahungarumlautogonekcaronLslashlslash",
    "ScaronscaronZcaronzcaronbrokenbarEthethYacuteyacuteThornthornminusmultiplyonesuperiortwosupe",
    "riorthreesuperioronehalfonequarterthreequartersfrancGbrevegbreveIdotaccentScedillascedillaCa",
    "cutecacuteCcaronccarondcroat",
);

#[rustfmt::skip]
const DEFAULT_GLYPH_NAME_OFFSETS_DATA: [u16; DEFAULT_GLYPH_NAME_COUNT + 1] = [
    0, 7, 12, 28, 33, 39, 47, 57, 63, 70, 79, 90, 99, 109, 117, 121, 126, 132, 138, 143, 147, 150,
    153, 158, 162, 166, 169, 174, 179, 183, 188, 197, 201, 206, 213, 221, 223, 224, 225, 226, 227,
    228, 229, 230, 231, 232, 233, 234, 235, 236, 237, 238, 239, 240, 241, 242, 243, 244, 245, 246,
    247, 248, 249, 260, 269, 281, 292, 302, 307, 308, 309, 310, 311, 312, 313, 314, 315, 316, 317,
    318, 319, 320, 321, 322, 323, 324, 325, 326, 327, 328, 329, 330, 331, 332, 333, 342, 345, 355,
    365, 374, 379, 387, 393, 399, 408, 417, 423, 429, 440, 449, 455, 460, 468, 474, 480, 491, 500,
    506, 512, 523, 532, 538, 544, 550, 561, 570, 576, 582, 588, 599, 608, 614, 620, 624, 632, 639,
    645, 654, 664, 674, 683, 692, 697, 705, 713, 715, 721, 729, 738, 747, 759, 762, 764, 775, 784,
    791, 793, 801, 812, 824, 829, 831, 837, 849, 859, 869, 876, 882, 893, 898, 911, 925, 933, 949,
    955, 961, 967, 969, 971, 977, 983, 995, 1008, 1017, 1027, 1033, 1040, 1049, 1058, 1066, 1074,
    1087, 1101, 1103, 1105, 1114, 1128, 1142, 1154, 1165, 1176, 1187, 1193, 1202, 1208, 1214, 1225,
    1234, 1240, 1246, 1257, 1262, 1268, 1274, 1285, 1291, 1299, 1309, 1314, 1320, 1325, 1334, 1338,
    1345, 1357, 1363, 1368, 1374, 1380, 1386, 1392, 1398, 1404, 1413, 1416, 1419, 1425, 1431, 1436,
    1441, 1446, 1454, 1465, 1476, 1489, 1496, 1506, 1519, 1524, 1530, 1536, 1546, 1554, 1562, 1568,
    1574, 1580, 1586, 1592,
];

static DEFAULT_GLYPH_NAME_OFFSETS: [u16; 259] = DEFAULT_GLYPH_NAME_OFFSETS_DATA;
static DEFAULT_GLYPH_BY_NAME: [u16; DEFAULT_GLYPH_NAME_COUNT] = sort_default_glyph_names();

const fn sort_default_glyph_names() -> [u16; DEFAULT_GLYPH_NAME_COUNT] {
    const fn lt(a: u16, b: u16) -> bool {
        let (p, o) = (DEFAULT_GLYPH_NAMES_POOL.as_bytes(), &DEFAULT_GLYPH_NAME_OFFSETS_DATA);
        let (mut i, ea) = (o[a as usize] as usize, o[a as usize + 1] as usize);
        let (mut j, eb) = (o[b as usize] as usize, o[b as usize + 1] as usize);
        while i < ea && j < eb && p[i] == p[j] { i += 1; j += 1; }
        if i < ea && j < eb { p[i] < p[j] } else { ea - i < eb - j }
    }
    let (p, o) = (DEFAULT_GLYPH_NAMES_POOL, &DEFAULT_GLYPH_NAME_OFFSETS_DATA);
    assert!(p.is_ascii() && o[DEFAULT_GLYPH_NAME_COUNT] as usize == p.len());
    let (mut out, mut i) = ([0u16; DEFAULT_GLYPH_NAME_COUNT], 0);
    while i < DEFAULT_GLYPH_NAME_COUNT {
        assert!(o[i] <= o[i + 1]); let mut j = i;
        while j > 0 && lt(i as u16, out[j - 1]) { out[j] = out[j - 1]; j -= 1; }
        assert!(j == 0 || lt(out[j - 1], i as u16));
        out[j] = i as u16; i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::{
        DEFAULT_GLYPH_NAME_COUNT, POST_V1, POST_V2, Post, default_glyph_bytes, post_v2_glyph_id,
    };

    fn default_glyph_name(idx: usize) -> Option<&'static str> {
        (idx < DEFAULT_GLYPH_NAME_COUNT)
            .then(|| core::str::from_utf8(default_glyph_bytes(idx)).unwrap())
    }

    fn make_post_v2(indices: &[u16], extra_names: &[&str], tail: &[u8]) -> Vec<u8> {
        let mut data = vec![0u8; 32];
        data[..4].copy_from_slice(&POST_V2.to_be_bytes());
        data.extend_from_slice(&(indices.len() as u16).to_be_bytes());
        for &idx in indices {
            data.extend_from_slice(&idx.to_be_bytes());
        }
        for &name in extra_names {
            data.push(name.len() as u8);
            data.extend_from_slice(name.as_bytes());
        }
        data.extend_from_slice(tail);
        data
    }

    #[test]
    fn default_glyph_name_bounds_and_spots() {
        assert_eq!(default_glyph_name(0), Some(".notdef"));
        assert_eq!(default_glyph_name(2), Some("nonmarkingreturn"));
        assert_eq!(default_glyph_name(36), Some("A"));
        assert_eq!(default_glyph_name(257), Some("dcroat"));
        assert_eq!(default_glyph_name(DEFAULT_GLYPH_NAME_COUNT), None);
        assert_eq!(default_glyph_name(usize::MAX), None);
        let mut v1 = [0u8; 32];
        v1[..4].copy_from_slice(&POST_V1.to_be_bytes());
        let post = Post::parse(&v1).unwrap();
        for i in 0..DEFAULT_GLYPH_NAME_COUNT {
            assert_eq!(post.glyph_id_by_name(default_glyph_name(i).unwrap()), Some(i as u16));
        }
        for miss in ["", ".notde", ".notdef0", "uni20AC", "zzzz"] {
            assert_eq!(post.glyph_id_by_name(miss), None);
        }
    }

    #[test]
    fn post_v2_duplicate_extras_and_lowest_gid() {
        let single = make_post_v2(&[0, 258], &["solo"], &[]);
        assert_eq!(post_v2_glyph_id(&single, None, b"solo"), Some(1));
        assert_eq!(post_v2_glyph_id(&single, None, b"nope"), None);

        let extras = [
            "x", "dup", "y", "dup", "z", "dup", "dup", "dup", "dup", "dup", "dup", "dup", "dup",
        ];
        let data = make_post_v2(&[0, 270, 261, 259], &extras, &[]);
        assert_eq!(post_v2_glyph_id(&data, None, b"dup"), Some(1));
        assert_eq!(post_v2_glyph_id(&data, None, b"x"), None);

        // Lowest gid wins across std_idx, first_extra, and later duplicate extras.
        let dup_std = make_post_v2(&[260, 36, 258, 259], &["A", "other", "A"], &[]);
        assert_eq!(Post::parse(&dup_std).unwrap().glyph_id_by_name("A"), Some(0));
        let std_first = make_post_v2(&[36, 260, 258], &["A", "other", "A"], &[]);
        assert_eq!(Post::parse(&std_first).unwrap().glyph_id_by_name("A"), Some(0));
        let first_wins = make_post_v2(&[1, 258, 36, 260], &["A", "other", "A"], &[]);
        assert_eq!(Post::parse(&first_wins).unwrap().glyph_id_by_name("A"), Some(1));

        // Out-of-range and truncated trailing Pascal strings are ignored.
        let trunc = make_post_v2(&[999, 260, 259, 258], &["dup", "dup"], &[8, b'd', b'u', b'p']);
        assert_eq!(post_v2_glyph_id(&trunc, None, b"dup"), Some(2));
        let only_bad = make_post_v2(&[999, 260], &["dup", "dup"], &[8, b'd', b'u', b'p']);
        assert_eq!(post_v2_glyph_id(&only_bad, None, b"dup"), None);
    }
}
