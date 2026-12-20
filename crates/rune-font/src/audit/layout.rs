//! Shared OpenType layout audit views (`Coverage`, `ClassDef`, `ScriptList`, `LangSys`,
//! `FeatureList`, `FeatureVariations`, `LookupFlag`, and lookup headers).

use core::ops::{BitAnd, BitOr};

use crate::be::{GlyphId, Tag, slice_at, tags, u16_at, u32_at};
use crate::error::FontError;
use crate::ot::layout::{class_def, coverage_index, lookup_flag};

use super::{AuditSubtable, U16Array, req_subtable, u16_array_at};

/// OpenType `LookupFlag` bitmask wrapper.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LookupFlag(pub u16);

impl LookupFlag {
    pub const RIGHT_TO_LEFT: Self = Self(lookup_flag::RIGHT_TO_LEFT);
    pub const IGNORE_BASE_GLYPHS: Self = Self(lookup_flag::IGNORE_BASE_GLYPHS);
    pub const IGNORE_LIGATURES: Self = Self(lookup_flag::IGNORE_LIGATURES);
    pub const IGNORE_MARKS: Self = Self(lookup_flag::IGNORE_MARKS);
    pub const USE_MARK_FILTERING_SET: Self = Self(lookup_flag::USE_MARK_FILTERING_SET);
    pub const MARK_ATTACHMENT_TYPE_MASK: Self = Self(lookup_flag::MARK_ATTACHMENT_TYPE_MASK);

    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    #[inline]
    pub const fn mark_attachment_type(self) -> u8 {
        ((self.0 & lookup_flag::MARK_ATTACHMENT_TYPE_MASK) >> 8) as u8
    }

    /// Returns `true` when this lookup skips base glyphs or ligatures.
    #[inline]
    pub const fn skips_base_or_ligature(self) -> bool {
        self.contains(Self::IGNORE_BASE_GLYPHS) || self.contains(Self::IGNORE_LIGATURES)
    }
}

impl BitOr for LookupFlag {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitAnd for LookupFlag {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

/// Validated zero-copy OpenType `Coverage` table (formats 1 and 2).
#[derive(Clone, Copy, Debug)]
pub struct Coverage<'a> {
    data: &'a [u8],
    format: u16,
    count: usize,
}

impl<'a> Coverage<'a> {
    /// Parses and validates a `Coverage` table from raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let format = u16_at(data, 0).ok_or(FontError::UnexpectedEof)?;
        let count = usize::from(u16_at(data, 2).ok_or(FontError::UnexpectedEof)?);
        let stride = match format {
            1 => 2usize,
            2 => 6usize,
            _ => return Err(FontError::UnsupportedFormat),
        };
        let len = count.checked_mul(stride).ok_or(FontError::Overflow)?;
        let body = slice_at(data, 4, len).ok_or(FontError::UnexpectedEof)?;
        if format == 2 {
            let mut prev_end: Option<u16> = None;
            for i in 0..count {
                let base = i * 6;
                let start = u16_at(body, base).ok_or(FontError::UnexpectedEof)?;
                let end = u16_at(body, base + 2).ok_or(FontError::UnexpectedEof)?;
                let start_idx = u16_at(body, base + 4).ok_or(FontError::UnexpectedEof)?;
                if start > end || prev_end.is_some_and(|pe| start <= pe) {
                    return Err(FontError::InvalidGlyphId);
                }
                if start_idx.checked_add(end - start).is_none() {
                    return Err(FontError::Overflow);
                }
                prev_end = Some(end);
            }
        }
        Ok(Self {
            data,
            format,
            count,
        })
    }

    #[inline]
    pub const fn format(&self) -> u16 {
        self.format
    }

    /// Returns `true` when the table contains zero glyph entries or ranges.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Number of glyph entries (format 1) or validated ranges (format 2).
    #[doc(hidden)]
    #[inline]
    pub const fn record_count(&self) -> usize {
        self.count
    }

    /// Returns the `index`-th glyph ID of a format 1 `Coverage` table.
    #[doc(hidden)]
    #[inline]
    pub fn format1_glyph(&self, index: usize) -> Option<u16> {
        (self.format == 1 && index < self.count).then(|| u16_at(self.data, 4 + index * 2)).flatten()
    }

    /// Returns the `index`-th inclusive `(start, end)` range of a format 2 `Coverage` table
    /// (validated strictly ascending by [`Self::parse`]).
    #[doc(hidden)]
    #[inline]
    pub fn format2_range(&self, index: usize) -> Option<(u16, u16)> {
        if self.format != 2 || index >= self.count {
            return None;
        }
        let base = 4 + index * 6;
        Some((u16_at(self.data, base)?, u16_at(self.data, base + 2)?))
    }

    /// Inclusive `(min, max)` glyph IDs when `parse` verified monotonic order (Format 2, or
    /// single-entry Format 1). Returns `None` when empty or unsorted cannot be ruled out.
    #[inline]
    pub fn sorted_bounds(&self) -> Option<(u16, u16)> {
        if self.count == 0 {
            return None;
        }
        match self.format {
            1 if self.count == 1 => {
                let g = u16_at(self.data, 4)?;
                Some((g, g))
            }
            2 => {
                let lo = u16_at(self.data, 4)?;
                let hi = u16_at(self.data, 4 + (self.count - 1) * 6 + 2)?;
                Some((lo, hi))
            }
            _ => None,
        }
    }

    /// Returns the coverage index for `gid`, or `None` if absent.
    #[inline]
    pub fn get(&self, gid: GlyphId) -> Option<u16> {
        coverage_index(self.data, gid).and_then(|i| u16::try_from(i).ok())
    }

    #[inline]
    pub fn contains(&self, gid: GlyphId) -> bool {
        self.get(gid).is_some()
    }

    /// Returns the number of covered glyphs (or record sum for format 2).
    pub fn glyph_count(&self) -> usize {
        if self.format == 1 {
            return self.count;
        }
        let mut total = 0usize;
        for i in 0..self.count {
            let base = 4 + i * 6;
            if let (Some(start), Some(end)) = (u16_at(self.data, base), u16_at(self.data, base + 2))
                && end >= start
            {
                total = total.saturating_add(usize::from(end - start) + 1);
            }
        }
        total
    }
}

impl<'a> AuditSubtable<'a> for Coverage<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        Self::parse(data).map_err(|_| FontError::InvalidTable(tag))
    }
}

/// Validated zero-copy OpenType `ClassDef` table (formats 1 and 2).
#[derive(Clone, Copy, Debug)]
pub struct ClassDef<'a> {
    data: &'a [u8],
    format: u16,
}

impl<'a> ClassDef<'a> {
    /// Parses and validates a `ClassDef` table from raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let format = u16_at(data, 0).ok_or(FontError::UnexpectedEof)?;
        match format {
            1 => {
                if data.len() < 6 {
                    return Err(FontError::UnexpectedEof);
                }
                let count = usize::from(u16_at(data, 4).ok_or(FontError::UnexpectedEof)?);
                let len = count.checked_mul(2).ok_or(FontError::Overflow)?;
                slice_at(data, 6, len).ok_or(FontError::UnexpectedEof)?;
            }
            2 => {
                let count = usize::from(u16_at(data, 2).ok_or(FontError::UnexpectedEof)?);
                let len = count.checked_mul(6).ok_or(FontError::Overflow)?;
                let body = slice_at(data, 4, len).ok_or(FontError::UnexpectedEof)?;
                let mut prev_end: Option<u16> = None;
                for i in 0..count {
                    let base = i * 6;
                    let start = u16_at(body, base).ok_or(FontError::UnexpectedEof)?;
                    let end = u16_at(body, base + 2).ok_or(FontError::UnexpectedEof)?;
                    if start > end || prev_end.is_some_and(|pe| start <= pe) {
                        return Err(FontError::InvalidGlyphId);
                    }
                    prev_end = Some(end);
                }
            }
            _ => return Err(FontError::UnsupportedFormat),
        }
        Ok(Self { data, format })
    }

    #[inline]
    pub const fn format(&self) -> u16 {
        self.format
    }

    /// Inclusive `(start, end)` glyph range of a non-empty format 1 `ClassDef` table.
    #[doc(hidden)]
    #[inline]
    pub fn format1_bounds(&self) -> Option<(u16, u16)> {
        if self.format != 1 {
            return None;
        }
        let start = u16_at(self.data, 2)?;
        let count = u16_at(self.data, 4)?;
        (count > 0).then(|| (start, start.saturating_add(count - 1)))
    }

    /// Direct class lookup inside a format 1 `ClassDef` table (`offset = gid - start`).
    #[doc(hidden)]
    #[inline]
    pub fn format1_at(&self, offset: usize) -> u16 {
        if self.format != 1 {
            return 0;
        }
        let Some(count) = u16_at(self.data, 4).map(usize::from) else { return 0 };
        if offset >= count {
            return 0;
        }
        u16_at(self.data, 6 + offset * 2).unwrap_or(0)
    }

    /// Number of validated ranges in a format 2 `ClassDef` table.
    #[doc(hidden)]
    #[inline]
    pub fn format2_count(&self) -> Option<usize> {
        (self.format == 2).then(|| u16_at(self.data, 2).map(usize::from)).flatten()
    }

    /// Returns the `index`-th inclusive `(start, end, class)` record of a format 2 `ClassDef` table
    /// (validated strictly ascending by [`Self::parse`]).
    #[doc(hidden)]
    #[inline]
    pub fn format2_range(&self, index: usize) -> Option<(u16, u16, u16)> {
        if index >= self.format2_count()? {
            return None;
        }
        let base = 4 + index * 6;
        Some((u16_at(self.data, base)?, u16_at(self.data, base + 2)?, u16_at(self.data, base + 4)?))
    }

    /// Returns the class assigned to `gid` (`0` when unassigned).
    #[inline]
    pub fn get(&self, gid: GlyphId) -> u16 {
        class_def(self.data, gid)
    }
}

#[derive(Clone, Copy, Debug)]
struct TaggedList<'a> {
    parent: &'a [u8],
    records: &'a [u8],
    count: usize,
    tag: Tag,
}

impl<'a> TaggedList<'a> {
    fn parse(parent: &'a [u8], header_off: usize, tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let count = usize::from(u16_at(parent, header_off).ok_or(err)?);
        let len = count.checked_mul(6).ok_or(FontError::Overflow)?;
        let records = slice_at(parent, header_off + 2, len).ok_or(err)?;
        Ok(Self {
            parent,
            records,
            count,
            tag,
        })
    }

    fn get(&self, index: usize) -> Option<(Tag, u16)> {
        if index >= self.count {
            return None;
        }
        let base = index * 6;
        let tag = Tag::from_u32(u32_at(self.records, base)?);
        let off = u16_at(self.records, base + 4)?;
        Some((tag, off))
    }

    fn index_for_tag(&self, needle: Tag) -> Option<u16> {
        for i in 0..self.count {
            if u32_at(self.records, i * 6) == Some(needle.to_u32()) {
                return u16::try_from(i).ok();
            }
        }
        None
    }
}

/// Script entry chosen by [`ScriptList::select`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SelectedScript {
    pub tag: Tag,
    pub index: u16,
    pub is_fallback: bool,
}

/// Validated OpenType `ScriptList` table.
#[derive(Clone, Copy, Debug)]
pub struct ScriptList<'a>(TaggedList<'a>);

impl<'a> ScriptList<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        TaggedList::parse(data, 0, tag).map(Self)
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.0.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.0.count == 0
    }

    pub fn get(&self, index: usize) -> Option<ScriptRecord<'a>> {
        let (record_tag, offset) = self.0.get(index)?;
        Some(ScriptRecord {
            parent: self.0.parent,
            tag: record_tag,
            offset,
            table_tag: self.0.tag,
        })
    }

    #[inline]
    pub const fn iter(&self) -> ScriptRecordIter<'a> {
        ScriptRecordIter {
            list: *self,
            idx: 0,
        }
    }

    #[inline]
    pub fn index_for_tag(&self, tag: Tag) -> Option<u16> {
        self.0.index_for_tag(tag)
    }

    /// Selects the first matching script tag from `preferred`, falling back to `DFLT`, `dflt`,
    /// and `latn` (matching HarfBuzz and `read-fonts`).
    pub fn select(&self, preferred: &[Tag]) -> Option<SelectedScript> {
        for &tag in preferred {
            if let Some(index) = self.index_for_tag(tag) {
                return Some(SelectedScript {
                    tag,
                    index,
                    is_fallback: false,
                });
            }
        }
        for tag in [tags::DFLT, Tag::new(*b"dflt"), tags::LATN] {
            if let Some(index) = self.index_for_tag(tag) {
                return Some(SelectedScript {
                    tag,
                    index,
                    is_fallback: true,
                });
            }
        }
        None
    }
}

/// Single `(tag, offset)` entry inside a [`ScriptList`].
#[derive(Clone, Copy, Debug)]
pub struct ScriptRecord<'a> {
    parent: &'a [u8],
    pub tag: Tag,
    offset: u16,
    table_tag: Tag,
}

impl<'a> ScriptRecord<'a> {
    pub fn script(&self) -> Result<Script<'a>, FontError> {
        Script::parse(
            req_subtable(self.parent, self.offset, self.table_tag)?,
            self.table_tag,
        )
    }
}

/// Iterator over [`ScriptList`] records.
#[derive(Clone, Debug)]
pub struct ScriptRecordIter<'a> {
    list: ScriptList<'a>,
    idx: usize,
}

impl<'a> Iterator for ScriptRecordIter<'a> {
    type Item = ScriptRecord<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let rec = self.list.get(self.idx)?;
        self.idx += 1;
        Some(rec)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.list.len().saturating_sub(self.idx);
        (rem, Some(rem))
    }
}
impl ExactSizeIterator for ScriptRecordIter<'_> {}

/// Validated OpenType `Script` table.
#[derive(Clone, Copy, Debug)]
pub struct Script<'a> {
    default_offset: u16,
    langs: TaggedList<'a>,
}

impl<'a> Script<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let default_offset = u16_at(data, 0).ok_or(FontError::InvalidTable(tag))?;
        let langs = TaggedList::parse(data, 2, tag)?;
        Ok(Self {
            default_offset,
            langs,
        })
    }

    pub fn default_lang_sys(&self) -> Result<Option<LangSys<'a>>, FontError> {
        if self.default_offset == 0 {
            return Ok(None);
        }
        let slice = req_subtable(self.langs.parent, self.default_offset, self.langs.tag)?;
        LangSys::parse(slice, self.langs.tag).map(Some)
    }

    #[inline]
    pub const fn lang_sys_count(&self) -> usize {
        self.langs.count
    }

    pub fn lang_sys_record(&self, index: usize) -> Option<LangSysRecord<'a>> {
        let (record_tag, offset) = self.langs.get(index)?;
        Some(LangSysRecord {
            parent: self.langs.parent,
            tag: record_tag,
            offset,
            table_tag: self.langs.tag,
        })
    }

    #[inline]
    pub const fn lang_sys_records(&self) -> LangSysRecordIter<'a> {
        LangSysRecordIter {
            script: *self,
            idx: 0,
        }
    }

    #[inline]
    pub fn lang_sys_index_for_tag(&self, tag: Tag) -> Option<u16> {
        self.langs.index_for_tag(tag)
    }
}

/// Single `(tag, offset)` entry inside a [`Script`] table.
#[derive(Clone, Copy, Debug)]
pub struct LangSysRecord<'a> {
    parent: &'a [u8],
    pub tag: Tag,
    offset: u16,
    table_tag: Tag,
}

impl<'a> LangSysRecord<'a> {
    pub fn lang_sys(&self) -> Result<LangSys<'a>, FontError> {
        LangSys::parse(
            req_subtable(self.parent, self.offset, self.table_tag)?,
            self.table_tag,
        )
    }
}

/// Iterator over [`Script`] language-system records.
#[derive(Clone, Debug)]
pub struct LangSysRecordIter<'a> {
    script: Script<'a>,
    idx: usize,
}

impl<'a> Iterator for LangSysRecordIter<'a> {
    type Item = LangSysRecord<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let rec = self.script.lang_sys_record(self.idx)?;
        self.idx += 1;
        Some(rec)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.script.lang_sys_count().saturating_sub(self.idx);
        (rem, Some(rem))
    }
}
impl ExactSizeIterator for LangSysRecordIter<'_> {}

/// Validated OpenType `LangSys` table.
#[derive(Clone, Copy, Debug)]
pub struct LangSys<'a> {
    required_feature: u16,
    feature_indices: U16Array<'a>,
}

impl<'a> LangSys<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let required_feature = u16_at(data, 2).ok_or(err)?;
        let count = u16_at(data, 4).ok_or(err)?;
        let bytes = u16_array_at(data, 6, count, tag)?;
        Ok(Self {
            required_feature,
            feature_indices: U16Array::new(bytes, usize::from(count)),
        })
    }

    /// Returns the required feature index, or `None` when encoded as `0xFFFF`.
    #[inline]
    pub const fn required_feature_index(&self) -> Option<u16> {
        if self.required_feature == 0xFFFF {
            None
        } else {
            Some(self.required_feature)
        }
    }

    #[inline]
    pub const fn feature_indices(&self) -> U16Array<'a> {
        self.feature_indices
    }
}

/// Validated OpenType `FeatureList` table.
#[derive(Clone, Copy, Debug)]
pub struct FeatureList<'a>(TaggedList<'a>);

impl<'a> FeatureList<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        TaggedList::parse(data, 0, tag).map(Self)
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.0.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.0.count == 0
    }

    pub fn get(&self, index: usize) -> Option<FeatureRecord<'a>> {
        let (record_tag, offset) = self.0.get(index)?;
        Some(FeatureRecord {
            parent: self.0.parent,
            tag: record_tag,
            offset,
            table_tag: self.0.tag,
        })
    }

    #[inline]
    pub const fn iter(&self) -> FeatureRecordIter<'a> {
        FeatureRecordIter {
            list: *self,
            idx: 0,
        }
    }
}

/// Single `(tag, offset)` entry inside a [`FeatureList`].
#[derive(Clone, Copy, Debug)]
pub struct FeatureRecord<'a> {
    parent: &'a [u8],
    pub tag: Tag,
    offset: u16,
    table_tag: Tag,
}

impl<'a> FeatureRecord<'a> {
    pub fn feature(&self) -> Result<Feature<'a>, FontError> {
        Feature::parse(
            req_subtable(self.parent, self.offset, self.table_tag)?,
            self.table_tag,
        )
    }
}

/// Iterator over [`FeatureList`] records.
#[derive(Clone, Debug)]
pub struct FeatureRecordIter<'a> {
    list: FeatureList<'a>,
    idx: usize,
}

impl<'a> Iterator for FeatureRecordIter<'a> {
    type Item = FeatureRecord<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let rec = self.list.get(self.idx)?;
        self.idx += 1;
        Some(rec)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.list.len().saturating_sub(self.idx);
        (rem, Some(rem))
    }
}
impl ExactSizeIterator for FeatureRecordIter<'_> {}

/// Validated OpenType `Feature` table (also used for `FeatureVariations` alternates).
#[derive(Clone, Copy, Debug)]
pub struct Feature<'a> {
    params_offset: u16,
    lookup_indices: U16Array<'a>,
}

impl<'a> Feature<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let params_offset = u16_at(data, 0).ok_or(err)?;
        let count = u16_at(data, 2).ok_or(err)?;
        let bytes = u16_array_at(data, 4, count, tag)?;
        Ok(Self {
            params_offset,
            lookup_indices: U16Array::new(bytes, usize::from(count)),
        })
    }

    #[inline]
    pub const fn params_offset(&self) -> u16 {
        self.params_offset
    }

    #[inline]
    pub const fn lookup_list_indices(&self) -> U16Array<'a> {
        self.lookup_indices
    }
}
