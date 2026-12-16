//! `FeatureVariations`, `FeatureTableSubstitution`, and shared `GSUB`/`GPOS` lookup header helpers.

use crate::be::{Tag, slice_at, u16_at, u32_at};
use crate::error::FontError;

use super::{Feature, LookupFlag, req_subtable, req_subtable_u32};

/// Validated OpenType `FeatureVariations` table (version 1.0).
#[derive(Clone, Copy, Debug)]
pub struct FeatureVariations<'a> {
    data: &'a [u8],
    records: &'a [u8],
    count: usize,
    tag: Tag,
}

impl<'a> FeatureVariations<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if data.len() < 8 {
            return Err(err);
        }
        if u16_at(data, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let raw_count = u32_at(data, 4).ok_or(err)?;
        let count = usize::try_from(raw_count).map_err(|_| FontError::Overflow)?;
        let len = count.checked_mul(8).ok_or(FontError::Overflow)?;
        let records = slice_at(data, 8, len).ok_or(err)?;
        Ok(Self {
            data,
            records,
            count,
            tag,
        })
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn get(&self, index: usize) -> Option<FeatureVariationRecord<'a>> {
        if index >= self.count {
            return None;
        }
        let base = index * 8;
        Some(FeatureVariationRecord {
            parent: self.data,
            condition_set_offset: u32_at(self.records, base)?,
            subst_offset: u32_at(self.records, base + 4)?,
            tag: self.tag,
        })
    }

    #[inline]
    pub const fn iter(&self) -> FeatureVariationRecordIter<'a> {
        FeatureVariationRecordIter {
            table: *self,
            idx: 0,
        }
    }
}

/// Single record inside a [`FeatureVariations`] table.
#[derive(Clone, Copy, Debug)]
pub struct FeatureVariationRecord<'a> {
    parent: &'a [u8],
    condition_set_offset: u32,
    subst_offset: u32,
    tag: Tag,
}

impl<'a> FeatureVariationRecord<'a> {
    #[inline]
    pub const fn condition_set_offset(&self) -> u32 {
        self.condition_set_offset
    }

    pub fn feature_table_substitution(
        &self,
    ) -> Result<Option<FeatureTableSubstitution<'a>>, FontError> {
        if self.subst_offset == 0 {
            return Ok(None);
        }
        let slice = req_subtable_u32(self.parent, self.subst_offset, self.tag)?;
        FeatureTableSubstitution::parse(slice, self.tag).map(Some)
    }
}

/// Iterator over [`FeatureVariations`] records.
#[derive(Clone, Debug)]
pub struct FeatureVariationRecordIter<'a> {
    table: FeatureVariations<'a>,
    idx: usize,
}

impl<'a> Iterator for FeatureVariationRecordIter<'a> {
    type Item = FeatureVariationRecord<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let rec = self.table.get(self.idx)?;
        self.idx += 1;
        Some(rec)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.table.len().saturating_sub(self.idx);
        (rem, Some(rem))
    }
}
impl ExactSizeIterator for FeatureVariationRecordIter<'_> {}

/// Validated `FeatureTableSubstitution` table (version 1.0).
#[derive(Clone, Copy, Debug)]
pub struct FeatureTableSubstitution<'a> {
    data: &'a [u8],
    records: &'a [u8],
    count: usize,
    tag: Tag,
}

impl<'a> FeatureTableSubstitution<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if data.len() < 6 {
            return Err(err);
        }
        if u16_at(data, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let count = usize::from(u16_at(data, 4).ok_or(err)?);
        let len = count.checked_mul(6).ok_or(FontError::Overflow)?;
        let records = slice_at(data, 6, len).ok_or(err)?;
        Ok(Self {
            data,
            records,
            count,
            tag,
        })
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn get(&self, index: usize) -> Option<FeatureTableSubstitutionRecord<'a>> {
        if index >= self.count {
            return None;
        }
        let base = index * 6;
        Some(FeatureTableSubstitutionRecord {
            parent: self.data,
            feature_index: u16_at(self.records, base)?,
            alternate_offset: u32_at(self.records, base + 2)?,
            tag: self.tag,
        })
    }

    #[inline]
    pub const fn iter(&self) -> FeatureTableSubstitutionRecordIter<'a> {
        FeatureTableSubstitutionRecordIter {
            table: *self,
            idx: 0,
        }
    }
}

/// Single alternate-feature mapping inside a [`FeatureTableSubstitution`].
#[derive(Clone, Copy, Debug)]
pub struct FeatureTableSubstitutionRecord<'a> {
    parent: &'a [u8],
    feature_index: u16,
    alternate_offset: u32,
    tag: Tag,
}

impl<'a> FeatureTableSubstitutionRecord<'a> {
    #[inline]
    pub const fn feature_index(&self) -> u16 {
        self.feature_index
    }

    pub fn alternate_feature(&self) -> Result<Feature<'a>, FontError> {
        let slice = req_subtable_u32(self.parent, self.alternate_offset, self.tag)?;
        Feature::parse(slice, self.tag)
    }
}

/// Iterator over [`FeatureTableSubstitution`] records.
#[derive(Clone, Debug)]
pub struct FeatureTableSubstitutionRecordIter<'a> {
    table: FeatureTableSubstitution<'a>,
    idx: usize,
}

impl<'a> Iterator for FeatureTableSubstitutionRecordIter<'a> {
    type Item = FeatureTableSubstitutionRecord<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let rec = self.table.get(self.idx)?;
        self.idx += 1;
        Some(rec)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.table.len().saturating_sub(self.idx);
        (rem, Some(rem))
    }
}
impl ExactSizeIterator for FeatureTableSubstitutionRecordIter<'_> {}

#[derive(Clone, Copy, Debug)]
pub(super) struct LayoutHeader<'a> {
    pub tag: Tag,
    pub script_list: &'a [u8],
    pub feature_list: &'a [u8],
    pub lookup_list: &'a [u8],
    pub feature_variations: Option<&'a [u8]>,
}

impl<'a> LayoutHeader<'a> {
    pub(super) fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if data.len() < 10 {
            return Err(err);
        }
        if u16_at(data, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let minor = u16_at(data, 2).ok_or(err)?;
        let script_list = req_subtable(data, u16_at(data, 4).ok_or(err)?, tag)?;
        let feature_list = req_subtable(data, u16_at(data, 6).ok_or(err)?, tag)?;
        let lookup_list = req_subtable(data, u16_at(data, 8).ok_or(err)?, tag)?;
        let feature_variations = if minor >= 1 {
            let fv_off = u32_at(data, 10).ok_or(err)?;
            if fv_off == 0 {
                None
            } else {
                Some(req_subtable_u32(data, fv_off, tag)?)
            }
        } else {
            None
        };
        Ok(Self {
            tag,
            script_list,
            feature_list,
            lookup_list,
            feature_variations,
        })
    }
}

pub(super) struct ParsedLookup {
    pub lookup_type: u16,
    pub flag: LookupFlag,
    pub subtable_count: u16,
    pub mark_filtering_set: Option<u16>,
}

pub(super) fn parse_lookup_header(data: &[u8], tag: Tag) -> Result<ParsedLookup, FontError> {
    let err = FontError::InvalidTable(tag);
    let lookup_type = u16_at(data, 0).ok_or(err)?;
    let flag = LookupFlag(u16_at(data, 2).ok_or(err)?);
    let subtable_count = u16_at(data, 4).ok_or(err)?;
    let offsets_len = usize::from(subtable_count)
        .checked_mul(2)
        .ok_or(FontError::Overflow)?;
    let mfs_off = 6usize.checked_add(offsets_len).ok_or(FontError::Overflow)?;
    if mfs_off > data.len() {
        return Err(err);
    }
    let mark_filtering_set = if flag.contains(LookupFlag::USE_MARK_FILTERING_SET) {
        Some(u16_at(data, mfs_off).ok_or(err)?)
    } else {
        None
    };
    Ok(ParsedLookup {
        lookup_type,
        flag,
        subtable_count,
        mark_filtering_set,
    })
}

pub(super) fn resolve_extension_type(
    lookup: &[u8],
    count: u16,
    ext_type: u16,
    tag: Tag,
) -> Result<Option<u16>, FontError> {
    let err = FontError::InvalidTable(tag);
    if count == 0 {
        return Ok(None);
    }
    let mut resolved = None;
    for i in 0..usize::from(count) {
        let off = u16_at(lookup, 6 + i * 2).ok_or(err)?;
        let ext = req_subtable(lookup, off, tag)?;
        if u16_at(ext, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let inner_type = u16_at(ext, 2).ok_or(err)?;
        if inner_type == 0 || inner_type == ext_type {
            return Err(err);
        }
        let inner_off = u32_at(ext, 4).ok_or(err)?;
        req_subtable_u32(ext, inner_off, tag)?;
        match resolved {
            None => resolved = Some(inner_type),
            Some(prev) if prev != inner_type => return Err(err),
            Some(_) => {}
        }
    }
    Ok(resolved)
}
