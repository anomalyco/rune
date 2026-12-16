use crate::be::{GlyphId, i16_at, slice_at, tags, tail_at, u8_at, u16_at, u24_at, u32_at};
use crate::error::FontError;

const ENCODING_RECORD_LEN: usize = 8;

/// Encoding record inside a `cmap` table header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CmapRecord {
    pub platform_id: u16,
    pub encoding_id: u16,
    pub offset: u32,
}

/// Result of a `cmap` Format 14 Unicode Variation Sequence lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VariationGlyph {
    /// Use the default glyph mapped for the base character.
    UseDefault,
    /// Use a dedicated glyph identifier for the variation sequence.
    Found(GlyphId),
}

/// Iterator over encoding records in a [`Cmap`] table.
#[derive(Clone, Debug)]
pub struct CmapRecordIter<'a> {
    records: &'a [u8],
    index: usize,
    count: usize,
}

impl Iterator for CmapRecordIter<'_> {
    type Item = CmapRecord;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.count {
            return None;
        }
        let base = self.index * ENCODING_RECORD_LEN;
        let rec = CmapRecord {
            platform_id: u16_at(self.records, base)?,
            encoding_id: u16_at(self.records, base + 2)?,
            offset: u32_at(self.records, base + 4)?,
        };
        self.index += 1;
        Some(rec)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.count.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for CmapRecordIter<'_> {}

/// Zero-copy `cmap` (character-to-glyph mapping) table reader supporting formats 0, 4, 6, 12, and 14.
#[derive(Clone, Copy, Debug)]
pub struct Cmap<'a> {
    data: &'a [u8],
    num_tables: u16,
    primary_offset: Option<usize>,
    uvs_offset: Option<usize>,
}

impl<'a> Cmap<'a> {
    /// Parses a `cmap` table and selects its preferred Unicode subtable and optional UVS subtable.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::CMAP);
        if data.len() < 4 {
            return Err(err);
        }
        let num_tables = u16_at(data, 2).ok_or(err)?;
        let dir_len = (num_tables as usize)
            .checked_mul(ENCODING_RECORD_LEN)
            .ok_or(FontError::Overflow)?;
        let dir_end = 4usize.checked_add(dir_len).ok_or(FontError::Overflow)?;
        if dir_end > data.len() {
            return Err(err);
        }

        let mut best_primary: Option<(u8, usize)> = None;
        let mut uvs_offset: Option<usize> = None;

        for i in 0..num_tables as usize {
            let base = 4 + i * ENCODING_RECORD_LEN;
            let platform = u16_at(data, base).ok_or(err)?;
            let encoding = u16_at(data, base + 2).ok_or(err)?;
            let offset = u32_at(data, base + 4).ok_or(err)? as usize;
            let Some(sub) = tail_at(data, offset) else {
                continue;
            };
            let Some(format) = u16_at(sub, 0) else {
                continue;
            };
            if format == 14 && (uvs_offset.is_none() || (platform == 0 && encoding == 5)) {
                uvs_offset = Some(offset);
                continue;
            }
            if !matches!(format, 0 | 4 | 6 | 12) {
                continue;
            }
            let Some(rank) = subtable_rank(platform, encoding, format) else {
                continue;
            };
            if best_primary.is_none_or(|(best_rank, _)| rank > best_rank) {
                best_primary = Some((rank, offset));
            }
        }

        Ok(Self {
            data,
            num_tables,
            primary_offset: best_primary.map(|(_, off)| off),
            uvs_offset,
        })
    }

    /// Returns the number of encoding records in the table.
    #[inline]
    pub const fn num_tables(&self) -> u16 {
        self.num_tables
    }

    /// Iterates over all encoding records in header order.
    #[inline]
    pub fn records(&self) -> CmapRecordIter<'a> {
        let len = self.num_tables as usize * ENCODING_RECORD_LEN;
        let records = slice_at(self.data, 4, len).unwrap_or(&[]);
        CmapRecordIter {
            records,
            index: 0,
            count: self.num_tables as usize,
        }
    }

    /// Returns the raw subtable slice starting at `record.offset`.
    #[inline]
    pub fn subtable_data(&self, record: &CmapRecord) -> Option<&'a [u8]> {
        tail_at(self.data, record.offset as usize)
    }

    /// Maps a Unicode scalar value using the highest-priority Unicode subtable.
    #[inline]
    pub fn map(&self, ch: char) -> Option<GlyphId> {
        self.map_codepoint(ch as u32)
    }

    /// Maps a raw Unicode code point using the highest-priority Unicode subtable.
    #[inline]
    pub fn map_codepoint(&self, codepoint: u32) -> Option<GlyphId> {
        let offset = self.primary_offset?;
        let sub = tail_at(self.data, offset)?;
        Self::map_subtable(sub, codepoint)
    }

    /// Maps a Unicode Variation Sequence `(ch, variation_selector)` using Format 14, if present.
    pub fn map_variant(&self, ch: char, variation_selector: char) -> Option<VariationGlyph> {
        let offset = self.uvs_offset?;
        let sub = tail_at(self.data, offset)?;
        map_format_14(sub, ch as u32, variation_selector as u32)
    }

    /// Maps a code point within a specific `cmap` subtable slice (formats 0, 4, 6, or 12).
    pub fn map_subtable(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
        match u16_at(sub, 0)? {
            0 => map_format_0(sub, codepoint),
            4 => map_format_4(sub, codepoint),
            6 => map_format_6(sub, codepoint),
            12 => map_format_12(sub, codepoint),
            _ => None,
        }
    }
}

fn subtable_rank(platform: u16, encoding: u16, format: u16) -> Option<u8> {
    let base = match (platform, encoding) {
        (3, 10) => 100,
        (0, 4) => 95,
        (0, 3) => 85,
        (3, 1) => 80,
        (0, 0..=2) => 70,
        (1, 0) => 40,
        (3, 0) => 20,
        _ => return None,
    };
    let fmt_bonus = match format {
        12 => 4,
        4 => 3,
        6 => 2,
        0 => 1,
        _ => return None,
    };
    Some(base + fmt_bonus)
}

fn map_format_0(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
    if codepoint > 0xFF || sub.len() < 262 {
        return None;
    }
    let length = u16_at(sub, 2)? as usize;
    if length < 262 || length > sub.len() {
        return None;
    }
    let gid = u8_at(&sub[..length], 6 + codepoint as usize)?;
    Some(GlyphId(gid as u16))
}

fn map_format_4(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
    if codepoint > 0xFFFF {
        return None;
    }
    let cp = codepoint as u16;
    let length = u16_at(sub, 2)? as usize;
    if length > sub.len() || length < 16 {
        return None;
    }
    let sub = &sub[..length];
    let seg_count_x2 = u16_at(sub, 6)? as usize;
    if seg_count_x2 < 2 || !seg_count_x2.is_multiple_of(2) {
        return None;
    }
    let seg_count = seg_count_x2 / 2;
    let end_codes_off = 14usize;
    let start_codes_off = end_codes_off.checked_add(seg_count_x2)?.checked_add(2)?;
    let id_delta_off = start_codes_off.checked_add(seg_count_x2)?;
    let id_range_off = id_delta_off.checked_add(seg_count_x2)?;
    let header_end = id_range_off.checked_add(seg_count_x2)?;
    if header_end > sub.len() {
        return None;
    }

    // Binary search for the first segment with end_code >= cp.
    let mut lo = 0usize;
    let mut hi = seg_count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let end_code = u16_at(sub, end_codes_off + mid * 2)?;
        if end_code < cp {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo >= seg_count {
        return None;
    }
    let start_code = u16_at(sub, start_codes_off + lo * 2)?;
    if cp < start_code {
        return None;
    }
    let id_delta = i16_at(sub, id_delta_off + lo * 2)? as u16;
    let range_entry_pos = id_range_off + lo * 2;
    let range_offset = u16_at(sub, range_entry_pos)? as usize;
    let gid = if range_offset == 0 {
        cp.wrapping_add(id_delta)
    } else {
        let glyph_pos = range_entry_pos
            .checked_add(range_offset)?
            .checked_add((cp - start_code) as usize * 2)?;
        let raw_gid = u16_at(sub, glyph_pos)?;
        if raw_gid == 0 {
            0
        } else {
            raw_gid.wrapping_add(id_delta)
        }
    };
    Some(GlyphId(gid))
}

fn map_format_6(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
    if codepoint > 0xFFFF {
        return None;
    }
    let length = u16_at(sub, 2)? as usize;
    if length > sub.len() || length < 10 {
        return None;
    }
    let sub = &sub[..length];
    let first_code = u16_at(sub, 6)? as u32;
    let entry_count = u16_at(sub, 8)? as u32;
    let delta = codepoint.checked_sub(first_code)?;
    if delta >= entry_count {
        return None;
    }
    u16_at(sub, 10usize.checked_add((delta as usize).checked_mul(2)?)?).map(GlyphId)
}

fn map_format_12(sub: &[u8], codepoint: u32) -> Option<GlyphId> {
    let length = u32_at(sub, 4)? as usize;
    if length > sub.len() || length < 16 {
        return None;
    }
    let sub = &sub[..length];
    let num_groups = u32_at(sub, 12)? as usize;
    let groups_len = num_groups.checked_mul(12)?;
    if 16usize.checked_add(groups_len)? > sub.len() {
        return None;
    }

    let mut lo = 0usize;
    let mut hi = num_groups;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let end_code = u32_at(sub, 16 + mid * 12 + 4)?;
        if end_code < codepoint {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo >= num_groups {
        return None;
    }
    let base = 16 + lo * 12;
    let start_code = u32_at(sub, base)?;
    if codepoint < start_code {
        return None;
    }
    let start_gid = u32_at(sub, base + 8)?;
    let gid = start_gid.checked_add(codepoint - start_code)?;
    u16::try_from(gid).ok().map(GlyphId)
}

fn map_format_14(sub: &[u8], codepoint: u32, vs: u32) -> Option<VariationGlyph> {
    if codepoint > 0x10_FFFF || vs > 0x10_FFFF {
        return None;
    }
    let length = u32_at(sub, 2)? as usize;
    if length > sub.len() || length < 10 {
        return None;
    }
    let sub = &sub[..length];
    let num_records = u32_at(sub, 6)? as usize;
    let records_len = num_records.checked_mul(11)?;
    if 10usize.checked_add(records_len)? > sub.len() {
        return None;
    }

    let mut lo = 0usize;
    let mut hi = num_records;
    let mut found = None;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let base = 10 + mid * 11;
        let sel = u24_at(sub, base)?;
        if sel < vs {
            lo = mid + 1;
        } else if sel > vs {
            hi = mid;
        } else {
            found = Some(base);
            break;
        }
    }
    let base = found?;
    let default_off = u32_at(sub, base + 3)? as usize;
    let non_default_off = u32_at(sub, base + 7)? as usize;

    if default_off != 0 {
        let table = tail_at(sub, default_off)?;
        let count = u32_at(table, 0)? as usize;
        if 4usize.checked_add(count.checked_mul(4)?)? <= table.len() {
            let mut rlo = 0usize;
            let mut rhi = count;
            while rlo < rhi {
                let mid = rlo + (rhi - rlo) / 2;
                let entry = 4 + mid * 4;
                let start = u24_at(table, entry)?;
                let extra = u8_at(table, entry + 3)? as u32;
                let end = start.saturating_add(extra);
                if end < codepoint {
                    rlo = mid + 1;
                } else {
                    rhi = mid;
                }
            }
            if rlo < count {
                let entry = 4 + rlo * 4;
                let start = u24_at(table, entry)?;
                let extra = u8_at(table, entry + 3)? as u32;
                if codepoint >= start && codepoint <= start.saturating_add(extra) {
                    return Some(VariationGlyph::UseDefault);
                }
            }
        }
    }

    if non_default_off != 0 {
        let table = tail_at(sub, non_default_off)?;
        let count = u32_at(table, 0)? as usize;
        if 4usize.checked_add(count.checked_mul(5)?)? <= table.len() {
            let mut mlo = 0usize;
            let mut mhi = count;
            while mlo < mhi {
                let mid = mlo + (mhi - mlo) / 2;
                let entry = 4 + mid * 5;
                let uv = u24_at(table, entry)?;
                if uv < codepoint {
                    mlo = mid + 1;
                } else if uv > codepoint {
                    mhi = mid;
                } else {
                    return u16_at(table, entry + 3).map(|g| VariationGlyph::Found(GlyphId(g)));
                }
            }
        }
    }

    None
}