//! Fail-closed static audit views for OpenType `GPOS` (lookup types 1 through 9).

use crate::be::{GlyphId, Tag, slice_at, tags, u16_at};
use crate::error::FontError;
use crate::sfnt::FontRef;

use super::variations::{LayoutHeader, parse_lookup_header, resolve_extension_type};
use super::{
    AuditSubtable, ChainedSequenceContext, ClassDef, Coverage, CursivePos, FeatureList,
    FeatureVariations, LookupFlag, MarkBasePos, MarkLigPos, MarkMarkPos, Offset16Array,
    RawSubtables, ScriptList, SequenceContext, Subtables, ValueFormat, ValueRecord, req_subtable,
    u16_array_at,
};

const GPOS_SINGLE: u16 = 1;
const GPOS_PAIR: u16 = 2;
const GPOS_CURSIVE: u16 = 3;
const GPOS_MARK_TO_BASE: u16 = 4;
const GPOS_MARK_TO_LIG: u16 = 5;
const GPOS_MARK_TO_MARK: u16 = 6;
const GPOS_CONTEXT: u16 = 7;
const GPOS_CHAIN_CONTEXT: u16 = 8;
const GPOS_EXTENSION: u16 = 9;

/// Fail-closed audit view of an OpenType `GPOS` table (version 1.0 or 1.1).
#[derive(Clone, Copy, Debug)]
pub struct Gpos<'a>(LayoutHeader<'a>);

/// Validated `GPOS` `LookupList` offset array.
pub type GposLookupList<'a> = Offset16Array<'a, GposLookup<'a>>;

impl<'a> Gpos<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        LayoutHeader::parse(data, tags::GPOS).map(Self)
    }

    pub fn from_font(font: &FontRef<'a>) -> Result<Option<Self>, FontError> {
        match font.table_record(tags::GPOS) {
            None => Ok(None),
            Some(_) => Self::parse(font.expect_table(tags::GPOS)?).map(Some),
        }
    }

    #[inline]
    pub fn script_list(&self) -> Result<ScriptList<'a>, FontError> {
        ScriptList::parse(self.0.script_list, tags::GPOS)
    }

    #[inline]
    pub fn feature_list(&self) -> Result<FeatureList<'a>, FontError> {
        FeatureList::parse(self.0.feature_list, tags::GPOS)
    }

    #[inline]
    pub const fn has_feature_variations(&self) -> bool {
        self.0.feature_variations.is_some()
    }

    pub fn feature_variations(&self) -> Result<Option<FeatureVariations<'a>>, FontError> {
        match self.0.feature_variations {
            None => Ok(None),
            Some(bytes) => FeatureVariations::parse(bytes, tags::GPOS).map(Some),
        }
    }

    pub fn lookup_list(&self) -> Result<GposLookupList<'a>, FontError> {
        let count = u16_at(self.0.lookup_list, 0).ok_or(FontError::InvalidTable(tags::GPOS))?;
        let offsets = u16_array_at(self.0.lookup_list, 2, count, tags::GPOS)?;
        Ok(Offset16Array::new(
            self.0.lookup_list,
            offsets,
            usize::from(count),
            tags::GPOS,
        ))
    }
}

/// Validated `GPOS` `Lookup` table header.
#[derive(Clone, Copy, Debug)]
pub struct GposLookup<'a> {
    data: &'a [u8],
    lookup_type: u16,
    flag: LookupFlag,
    subtable_count: u16,
    mark_filtering_set: Option<u16>,
}

impl<'a> AuditSubtable<'a> for GposLookup<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let h = parse_lookup_header(data, tag)?;
        Ok(Self {
            data,
            lookup_type: h.lookup_type,
            flag: h.flag,
            subtable_count: h.subtable_count,
            mark_filtering_set: h.mark_filtering_set,
        })
    }
}

impl<'a> GposLookup<'a> {
    #[inline]
    pub const fn lookup_type(&self) -> u16 {
        self.lookup_type
    }

    #[inline]
    pub const fn lookup_flag(&self) -> LookupFlag {
        self.flag
    }

    #[inline]
    pub const fn mark_filtering_set(&self) -> Option<u16> {
        self.mark_filtering_set
    }

    #[inline]
    pub const fn subtable_count(&self) -> u16 {
        self.subtable_count
    }

    /// Resolves and returns the typed subtables of this lookup, unwrapping `ExtensionPos` (9).
    pub fn subtables(&self) -> Result<PositionSubtables<'a>, FontError> {
        let is_ext = self.lookup_type == GPOS_EXTENSION;
        let eff_type = if is_ext {
            match resolve_extension_type(
                self.data,
                self.subtable_count,
                GPOS_EXTENSION,
                tags::GPOS,
            )? {
                None => return Ok(PositionSubtables::EmptyExtension),
                Some(t) => t,
            }
        } else {
            self.lookup_type
        };
        let raw = RawSubtables::new(
            self.data,
            usize::from(self.subtable_count),
            is_ext,
            tags::GPOS,
        );
        match eff_type {
            GPOS_SINGLE => Ok(PositionSubtables::Single(Subtables::new(raw))),
            GPOS_PAIR => Ok(PositionSubtables::Pair(Subtables::new(raw))),
            GPOS_CURSIVE => Ok(PositionSubtables::Cursive(Subtables::new(raw))),
            GPOS_MARK_TO_BASE => Ok(PositionSubtables::MarkToBase(Subtables::new(raw))),
            GPOS_MARK_TO_LIG => Ok(PositionSubtables::MarkToLig(Subtables::new(raw))),
            GPOS_MARK_TO_MARK => Ok(PositionSubtables::MarkToMark(Subtables::new(raw))),
            GPOS_CONTEXT => Ok(PositionSubtables::Contextual(Subtables::new(raw))),
            GPOS_CHAIN_CONTEXT => Ok(PositionSubtables::ChainContextual(Subtables::new(raw))),
            _ => Err(FontError::UnsupportedFormat),
        }
    }
}

/// Typed `GPOS` lookup subtable collection returned by [`GposLookup::subtables`].
#[derive(Clone, Copy, Debug)]
pub enum PositionSubtables<'a> {
    EmptyExtension,
    Single(Subtables<'a, SinglePos<'a>>),
    Pair(Subtables<'a, PairPos<'a>>),
    Cursive(Subtables<'a, CursivePos<'a>>),
    MarkToBase(Subtables<'a, MarkBasePos<'a>>),
    MarkToLig(Subtables<'a, MarkLigPos<'a>>),
    MarkToMark(Subtables<'a, MarkMarkPos<'a>>),
    Contextual(Subtables<'a, SequenceContext<'a>>),
    ChainContextual(Subtables<'a, ChainedSequenceContext<'a>>),
}

/// `GPOS` Type 1 `SinglePos` subtable (formats 1 and 2).
#[derive(Clone, Copy, Debug)]
pub enum SinglePos<'a> {
    Format1 {
        data: &'a [u8],
        coverage: Coverage<'a>,
        value_format: ValueFormat,
        value: ValueRecord,
    },
    Format2 {
        data: &'a [u8],
        coverage: Coverage<'a>,
        value_format: ValueFormat,
        value_count: u16,
    },
}

impl<'a> AuditSubtable<'a> for SinglePos<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let fmt = u16_at(data, 0).ok_or(err)?;
        let coverage = Coverage::parse(req_subtable(data, u16_at(data, 2).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let value_format = ValueFormat::from_raw(u16_at(data, 4).ok_or(err)?)?;
        match fmt {
            1 => Ok(Self::Format1 {
                data,
                coverage,
                value_format,
                value: ValueRecord::parse(data, 6, value_format)?,
            }),
            2 => {
                let value_count = u16_at(data, 6).ok_or(err)?;
                let len = usize::from(value_count)
                    .checked_mul(value_format.byte_len()?)
                    .ok_or(FontError::Overflow)?;
                slice_at(data, 8, len).ok_or(err)?;
                Ok(Self::Format2 {
                    data,
                    coverage,
                    value_format,
                    value_count,
                })
            }
            _ => Err(FontError::UnsupportedFormat),
        }
    }
}

impl<'a> SinglePos<'a> {
    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        match *self {
            Self::Format1 { coverage, .. } | Self::Format2 { coverage, .. } => coverage,
        }
    }

    #[inline]
    pub const fn value_format(&self) -> ValueFormat {
        match *self {
            Self::Format1 { value_format, .. } | Self::Format2 { value_format, .. } => value_format,
        }
    }

    #[inline]
    pub const fn data(&self) -> &'a [u8] {
        match *self {
            Self::Format1 { data, .. } | Self::Format2 { data, .. } => data,
        }
    }

    pub fn get(&self, gid: GlyphId) -> Result<Option<ValueRecord>, FontError> {
        match *self {
            Self::Format1 {
                coverage, value, ..
            } => Ok(coverage.get(gid).map(|_| value)),
            Self::Format2 {
                data,
                coverage,
                value_format,
                value_count,
            } => match coverage.get(gid) {
                None => Ok(None),
                Some(ci) if ci < value_count => {
                    let off = 8 + usize::from(ci) * value_format.byte_len()?;
                    ValueRecord::parse(data, off, value_format).map(Some)
                }
                Some(_) => Err(FontError::InvalidTable(tags::GPOS)),
            },
        }
    }
}

/// `GPOS` Type 2 `PairPos` subtable (formats 1 and 2).
#[derive(Clone, Copy, Debug)]
pub enum PairPos<'a> {
    Format1(PairPosFormat1<'a>),
    Format2(PairPosFormat2<'a>),
}

impl<'a> AuditSubtable<'a> for PairPos<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        match u16_at(data, 0).ok_or(FontError::InvalidTable(tag))? {
            1 => PairPosFormat1::parse(data, tag).map(Self::Format1),
            2 => PairPosFormat2::parse(data, tag).map(Self::Format2),
            _ => Err(FontError::UnsupportedFormat),
        }
    }
}

impl<'a> PairPos<'a> {
    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        match *self {
            Self::Format1(f) => f.coverage,
            Self::Format2(f) => f.coverage,
        }
    }
}

/// `PairPos` Format 1 (explicit glyph pairs).
#[derive(Clone, Copy, Debug)]
pub struct PairPosFormat1<'a> {
    data: &'a [u8],
    coverage: Coverage<'a>,
    vf1: ValueFormat,
    vf2: ValueFormat,
    offsets: &'a [u8],
    count: usize,
}

impl<'a> PairPosFormat1<'a> {
    fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let coverage = Coverage::parse(req_subtable(data, u16_at(data, 2).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let vf1 = ValueFormat::from_raw(u16_at(data, 4).ok_or(err)?)?;
        let vf2 = ValueFormat::from_raw(u16_at(data, 6).ok_or(err)?)?;
        let count = u16_at(data, 8).ok_or(err)?;
        let offsets = u16_array_at(data, 10, count, tag)?;
        Ok(Self {
            data,
            coverage,
            vf1,
            vf2,
            offsets,
            count: usize::from(count),
        })
    }

    #[inline]
    pub const fn data(&self) -> &'a [u8] {
        self.data
    }

    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn value_format1(&self) -> ValueFormat {
        self.vf1
    }

    #[inline]
    pub const fn value_format2(&self) -> ValueFormat {
        self.vf2
    }

    #[inline]
    pub const fn pair_set_count(&self) -> usize {
        self.count
    }

    pub fn pair_set(&self, index: usize) -> Result<PairSet<'a>, FontError> {
        let err = FontError::InvalidTable(tags::GPOS);
        if index >= self.count {
            return Err(err);
        }
        let off = u16_at(self.offsets, index * 2).ok_or(err)?;
        let ps = req_subtable(self.data, off, tags::GPOS)?;
        let count = usize::from(u16_at(ps, 0).ok_or(err)?);
        let sz1 = self.vf1.byte_len()?;
        let sz2 = self.vf2.byte_len()?;
        let stride = 2usize
            .checked_add(sz1)
            .and_then(|v| v.checked_add(sz2))
            .ok_or(FontError::Overflow)?;
        let records =
            slice_at(ps, 2, count.checked_mul(stride).ok_or(FontError::Overflow)?).ok_or(err)?;
        Ok(PairSet {
            data: ps,
            records,
            count,
            stride,
            vf1: self.vf1,
            vf2: self.vf2,
            sz1,
        })
    }
}

/// Validated `PairSet` record array for a single first glyph.
#[derive(Clone, Copy, Debug)]
pub struct PairSet<'a> {
    data: &'a [u8],
    records: &'a [u8],
    count: usize,
    stride: usize,
    vf1: ValueFormat,
    vf2: ValueFormat,
    sz1: usize,
}

/// Single entry inside a [`PairSet`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PairValueRecord {
    pub second_glyph: GlyphId,
    pub value1: ValueRecord,
    pub value2: ValueRecord,
}

impl<'a> PairSet<'a> {
    /// Returns the raw `PairSet` slice used as the base for `ValueRecord` device/variation-index
    /// offsets inside this set (per OpenType `PairPos` Format 1).
    #[inline]
    pub const fn data(&self) -> &'a [u8] {
        self.data
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn get(&self, index: usize) -> Option<PairValueRecord> {
        if index >= self.count {
            return None;
        }
        let base = index * self.stride;
        Some(PairValueRecord {
            second_glyph: GlyphId(u16_at(self.records, base)?),
            value1: ValueRecord::parse(self.records, base + 2, self.vf1).ok()?,
            value2: ValueRecord::parse(self.records, base + 2 + self.sz1, self.vf2).ok()?,
        })
    }

    #[inline]
    pub const fn iter(&self) -> PairSetIter<'a> {
        PairSetIter { set: *self, idx: 0 }
    }
}

/// Iterator over [`PairSet`] entries.
#[derive(Clone, Debug)]
pub struct PairSetIter<'a> {
    set: PairSet<'a>,
    idx: usize,
}

impl Iterator for PairSetIter<'_> {
    type Item = PairValueRecord;

    fn next(&mut self) -> Option<Self::Item> {
        let rec = self.set.get(self.idx)?;
        self.idx += 1;
        Some(rec)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.set.count.saturating_sub(self.idx);
        (rem, Some(rem))
    }
}
impl ExactSizeIterator for PairSetIter<'_> {}

/// `PairPos` Format 2 (class-based pair adjustment matrix).
#[derive(Clone, Copy, Debug)]
pub struct PairPosFormat2<'a> {
    data: &'a [u8],
    coverage: Coverage<'a>,
    vf1: ValueFormat,
    vf2: ValueFormat,
    cd1: ClassDef<'a>,
    cd2: ClassDef<'a>,
    c1_count: u16,
    c2_count: u16,
    sz1: usize,
    cell_size: usize,
}

impl<'a> PairPosFormat2<'a> {
    fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let coverage = Coverage::parse(req_subtable(data, u16_at(data, 2).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let vf1 = ValueFormat::from_raw(u16_at(data, 4).ok_or(err)?)?;
        let vf2 = ValueFormat::from_raw(u16_at(data, 6).ok_or(err)?)?;
        let cd1 = ClassDef::parse(req_subtable(data, u16_at(data, 8).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let cd2 = ClassDef::parse(req_subtable(data, u16_at(data, 10).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let c1_count = u16_at(data, 12).ok_or(err)?;
        let c2_count = u16_at(data, 14).ok_or(err)?;
        let sz1 = vf1.byte_len()?;
        let cell_size = sz1
            .checked_add(vf2.byte_len()?)
            .ok_or(FontError::Overflow)?;
        let total = usize::from(c1_count)
            .checked_mul(usize::from(c2_count))
            .and_then(|cells| cells.checked_mul(cell_size))
            .ok_or(FontError::Overflow)?;
        slice_at(data, 16, total).ok_or(err)?;
        Ok(Self {
            data,
            coverage,
            vf1,
            vf2,
            cd1,
            cd2,
            c1_count,
            c2_count,
            sz1,
            cell_size,
        })
    }

    #[inline]
    pub const fn data(&self) -> &'a [u8] {
        self.data
    }

    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn value_format1(&self) -> ValueFormat {
        self.vf1
    }

    #[inline]
    pub const fn value_format2(&self) -> ValueFormat {
        self.vf2
    }

    #[inline]
    pub const fn class_def1(&self) -> ClassDef<'a> {
        self.cd1
    }

    #[inline]
    pub const fn class_def2(&self) -> ClassDef<'a> {
        self.cd2
    }

    #[inline]
    pub const fn class1_count(&self) -> u16 {
        self.c1_count
    }

    #[inline]
    pub const fn class2_count(&self) -> u16 {
        self.c2_count
    }

    pub fn values(&self, class1: u16, class2: u16) -> Result<[ValueRecord; 2], FontError> {
        if class1 >= self.c1_count || class2 >= self.c2_count {
            return Err(FontError::InvalidTable(tags::GPOS));
        }
        let idx = usize::from(class1) * usize::from(self.c2_count) + usize::from(class2);
        let off = 16 + idx * self.cell_size;
        Ok([
            ValueRecord::parse(self.data, off, self.vf1)?,
            ValueRecord::parse(self.data, off + self.sz1, self.vf2)?,
        ])
    }
}
