//! Fail-closed static audit views for OpenType `GSUB` (lookup types 1 through 8).

use crate::be::{Cursor, GlyphId, Tag, i16_at, tags, u16_at};
use crate::error::FontError;
use crate::sfnt::FontRef;

use super::variations::{LayoutHeader, parse_lookup_header, resolve_extension_type};
use super::{
    AuditSubtable, ChainedSequenceContext, Coverage, FeatureList, FeatureVariations, GlyphArray,
    LookupFlag, Offset16Array, RawSubtables, ScriptList, SequenceContext, Subtables,
    read_glyph_array, read_offset16_array, req_subtable, u16_array_at,
};

const GSUB_SINGLE: u16 = 1;
const GSUB_MULTIPLE: u16 = 2;
const GSUB_ALTERNATE: u16 = 3;
const GSUB_LIGATURE: u16 = 4;
const GSUB_CONTEXT: u16 = 5;
const GSUB_CHAIN_CONTEXT: u16 = 6;
const GSUB_EXTENSION: u16 = 7;
const GSUB_REVERSE_CHAIN: u16 = 8;

/// Fail-closed audit view of an OpenType `GSUB` table (version 1.0 or 1.1).
#[derive(Clone, Copy, Debug)]
pub struct Gsub<'a>(LayoutHeader<'a>);

/// Validated `GSUB` `LookupList` offset array.
pub type GsubLookupList<'a> = Offset16Array<'a, GsubLookup<'a>>;

impl<'a> Gsub<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        LayoutHeader::parse(data, tags::GSUB).map(Self)
    }

    pub fn from_font(font: &FontRef<'a>) -> Result<Option<Self>, FontError> {
        match font.table_record(tags::GSUB) {
            None => Ok(None),
            Some(_) => Self::parse(font.expect_table(tags::GSUB)?).map(Some),
        }
    }

    #[inline]
    pub fn script_list(&self) -> Result<ScriptList<'a>, FontError> {
        ScriptList::parse(self.0.script_list, tags::GSUB)
    }

    #[inline]
    pub fn feature_list(&self) -> Result<FeatureList<'a>, FontError> {
        FeatureList::parse(self.0.feature_list, tags::GSUB)
    }

    #[inline]
    pub const fn has_feature_variations(&self) -> bool {
        self.0.feature_variations.is_some()
    }

    pub fn feature_variations(&self) -> Result<Option<FeatureVariations<'a>>, FontError> {
        match self.0.feature_variations {
            None => Ok(None),
            Some(bytes) => FeatureVariations::parse(bytes, tags::GSUB).map(Some),
        }
    }

    pub fn lookup_list(&self) -> Result<GsubLookupList<'a>, FontError> {
        let count = u16_at(self.0.lookup_list, 0).ok_or(FontError::InvalidTable(tags::GSUB))?;
        let offsets = u16_array_at(self.0.lookup_list, 2, count, tags::GSUB)?;
        Ok(Offset16Array::new(
            self.0.lookup_list,
            offsets,
            usize::from(count),
            tags::GSUB,
        ))
    }
}

/// Validated `GSUB` `Lookup` table header.
#[derive(Clone, Copy, Debug)]
pub struct GsubLookup<'a> {
    data: &'a [u8],
    lookup_type: u16,
    flag: LookupFlag,
    subtable_count: u16,
    mark_filtering_set: Option<u16>,
}

impl<'a> AuditSubtable<'a> for GsubLookup<'a> {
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

impl<'a> GsubLookup<'a> {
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

    /// Resolves and returns the typed subtables of this lookup, unwrapping `ExtensionSubst` (7).
    pub fn subtables(&self) -> Result<SubstitutionSubtables<'a>, FontError> {
        let is_ext = self.lookup_type == GSUB_EXTENSION;
        let eff_type = if is_ext {
            match resolve_extension_type(
                self.data,
                self.subtable_count,
                GSUB_EXTENSION,
                tags::GSUB,
            )? {
                None => return Ok(SubstitutionSubtables::EmptyExtension),
                Some(t) => t,
            }
        } else {
            self.lookup_type
        };
        let raw = RawSubtables::new(
            self.data,
            usize::from(self.subtable_count),
            is_ext,
            tags::GSUB,
        );
        match eff_type {
            GSUB_SINGLE => Ok(SubstitutionSubtables::Single(Subtables::new(raw))),
            GSUB_MULTIPLE => Ok(SubstitutionSubtables::Multiple(Subtables::new(raw))),
            GSUB_ALTERNATE => Ok(SubstitutionSubtables::Alternate(Subtables::new(raw))),
            GSUB_LIGATURE => Ok(SubstitutionSubtables::Ligature(Subtables::new(raw))),
            GSUB_CONTEXT => Ok(SubstitutionSubtables::Contextual(Subtables::new(raw))),
            GSUB_CHAIN_CONTEXT => Ok(SubstitutionSubtables::ChainContextual(Subtables::new(raw))),
            GSUB_REVERSE_CHAIN => Ok(SubstitutionSubtables::Reverse(Subtables::new(raw))),
            _ => Err(FontError::UnsupportedFormat),
        }
    }
}

/// Typed `GSUB` lookup subtable collection returned by [`GsubLookup::subtables`].
#[derive(Clone, Copy, Debug)]
pub enum SubstitutionSubtables<'a> {
    EmptyExtension,
    Single(Subtables<'a, SingleSubst<'a>>),
    Multiple(Subtables<'a, MultipleSubst<'a>>),
    Alternate(Subtables<'a, AlternateSubst<'a>>),
    Ligature(Subtables<'a, LigatureSubst<'a>>),
    Contextual(Subtables<'a, SequenceContext<'a>>),
    ChainContextual(Subtables<'a, ChainedSequenceContext<'a>>),
    Reverse(Subtables<'a, ReverseChainSingleSubst<'a>>),
}

/// `GSUB` Type 1 `SingleSubst` subtable (formats 1 and 2).
#[derive(Clone, Copy, Debug)]
pub enum SingleSubst<'a> {
    Format1 {
        coverage: Coverage<'a>,
        delta_glyph_id: i16,
    },
    Format2 {
        coverage: Coverage<'a>,
        substitutes: GlyphArray<'a>,
    },
}

impl<'a> AuditSubtable<'a> for SingleSubst<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let fmt = u16_at(data, 0).ok_or(err)?;
        let cov_off = u16_at(data, 2).ok_or(err)?;
        let coverage = Coverage::parse(req_subtable(data, cov_off, tag)?).map_err(|_| err)?;
        match fmt {
            1 => Ok(Self::Format1 {
                coverage,
                delta_glyph_id: i16_at(data, 4).ok_or(err)?,
            }),
            2 => {
                let count = u16_at(data, 4).ok_or(err)?;
                let bytes = u16_array_at(data, 6, count, tag)?;
                Ok(Self::Format2 {
                    coverage,
                    substitutes: GlyphArray::new(bytes, usize::from(count)),
                })
            }
            _ => Err(FontError::UnsupportedFormat),
        }
    }
}

impl<'a> SingleSubst<'a> {
    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        match *self {
            Self::Format1 { coverage, .. } | Self::Format2 { coverage, .. } => coverage,
        }
    }

    /// Maps `gid` through this subtable, returning `Err` if a covered Format 2 index is missing.
    pub fn apply(&self, gid: GlyphId) -> Result<Option<GlyphId>, FontError> {
        match *self {
            Self::Format1 {
                coverage,
                delta_glyph_id,
            } => Ok(coverage
                .get(gid)
                .map(|_| GlyphId(gid.0.wrapping_add_signed(delta_glyph_id)))),
            Self::Format2 {
                coverage,
                substitutes,
            } => match coverage.get(gid) {
                None => Ok(None),
                Some(ci) => substitutes
                    .get(usize::from(ci))
                    .ok_or(FontError::InvalidTable(tags::GSUB))
                    .map(Some),
            },
        }
    }
}

/// `GSUB` Type 2 `MultipleSubst` Format 1 subtable.
#[derive(Clone, Copy, Debug)]
pub struct MultipleSubst<'a> {
    data: &'a [u8],
    coverage: Coverage<'a>,
    offsets: &'a [u8],
    count: usize,
}

impl<'a> AuditSubtable<'a> for MultipleSubst<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if u16_at(data, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let coverage = Coverage::parse(req_subtable(data, u16_at(data, 2).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let count = u16_at(data, 4).ok_or(err)?;
        let offsets = u16_array_at(data, 6, count, tag)?;
        Ok(Self {
            data,
            coverage,
            offsets,
            count: usize::from(count),
        })
    }
}

impl<'a> MultipleSubst<'a> {
    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn sequence_count(&self) -> usize {
        self.count
    }

    pub fn sequence(&self, index: usize) -> Result<GlyphArray<'a>, FontError> {
        parse_glyph_list_at(self.data, self.offsets, self.count, index)
    }
}

/// `GSUB` Type 3 `AlternateSubst` Format 1 subtable.
#[derive(Clone, Copy, Debug)]
pub struct AlternateSubst<'a> {
    data: &'a [u8],
    coverage: Coverage<'a>,
    offsets: &'a [u8],
    count: usize,
}

impl<'a> AuditSubtable<'a> for AlternateSubst<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if u16_at(data, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let coverage = Coverage::parse(req_subtable(data, u16_at(data, 2).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let count = u16_at(data, 4).ok_or(err)?;
        let offsets = u16_array_at(data, 6, count, tag)?;
        Ok(Self {
            data,
            coverage,
            offsets,
            count: usize::from(count),
        })
    }
}

impl<'a> AlternateSubst<'a> {
    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn alternate_set_count(&self) -> usize {
        self.count
    }

    pub fn alternate_set(&self, index: usize) -> Result<GlyphArray<'a>, FontError> {
        parse_glyph_list_at(self.data, self.offsets, self.count, index)
    }
}

fn parse_glyph_list_at<'a>(
    parent: &'a [u8],
    offsets: &'a [u8],
    count: usize,
    index: usize,
) -> Result<GlyphArray<'a>, FontError> {
    let err = FontError::InvalidTable(tags::GSUB);
    if index >= count {
        return Err(err);
    }
    let off = u16_at(offsets, index * 2).ok_or(err)?;
    let slice = req_subtable(parent, off, tags::GSUB)?;
    let n = u16_at(slice, 0).ok_or(err)?;
    let bytes = u16_array_at(slice, 2, n, tags::GSUB)?;
    Ok(GlyphArray::new(bytes, usize::from(n)))
}

/// `GSUB` Type 4 `LigatureSubst` Format 1 subtable.
#[derive(Clone, Copy, Debug)]
pub struct LigatureSubst<'a> {
    coverage: Coverage<'a>,
    sets: Offset16Array<'a, LigatureSet<'a>>,
}

impl<'a> AuditSubtable<'a> for LigatureSubst<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if u16_at(data, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let coverage = Coverage::parse(req_subtable(data, u16_at(data, 2).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let count = u16_at(data, 4).ok_or(err)?;
        let offsets = u16_array_at(data, 6, count, tag)?;
        Ok(Self {
            coverage,
            sets: Offset16Array::new(data, offsets, usize::from(count), tag),
        })
    }
}

impl<'a> LigatureSubst<'a> {
    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn ligature_sets(&self) -> Offset16Array<'a, LigatureSet<'a>> {
        self.sets
    }
}

/// Set of [`Ligature`] entries beginning with one covered glyph.
#[derive(Clone, Copy, Debug)]
pub struct LigatureSet<'a>(Offset16Array<'a, Ligature<'a>>);

impl<'a> AuditSubtable<'a> for LigatureSet<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let count = u16_at(data, 0).ok_or(FontError::InvalidTable(tag))?;
        let offsets = u16_array_at(data, 2, count, tag)?;
        Ok(Self(Offset16Array::new(
            data,
            offsets,
            usize::from(count),
            tag,
        )))
    }
}

impl<'a> LigatureSet<'a> {
    #[inline]
    pub const fn ligatures(&self) -> Offset16Array<'a, Ligature<'a>> {
        self.0
    }
}

/// Single ligature record (`componentCount - 1` trailing component glyph IDs).
#[derive(Clone, Copy, Debug)]
pub struct Ligature<'a> {
    ligature_glyph: GlyphId,
    components: GlyphArray<'a>,
}

impl<'a> AuditSubtable<'a> for Ligature<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let ligature_glyph = GlyphId(u16_at(data, 0).ok_or(err)?);
        let comp_count = u16_at(data, 2).ok_or(err)?.checked_sub(1).ok_or(err)?;
        let bytes = u16_array_at(data, 4, comp_count, tag)?;
        Ok(Self {
            ligature_glyph,
            components: GlyphArray::new(bytes, usize::from(comp_count)),
        })
    }
}

impl<'a> Ligature<'a> {
    #[inline]
    pub const fn ligature_glyph(&self) -> GlyphId {
        self.ligature_glyph
    }

    #[inline]
    pub const fn component_glyph_ids(&self) -> GlyphArray<'a> {
        self.components
    }
}

/// `GSUB` Type 8 `ReverseChainSingleSubst` Format 1 subtable.
#[derive(Clone, Copy, Debug)]
pub struct ReverseChainSingleSubst<'a> {
    coverage: Coverage<'a>,
    backtrack: Offset16Array<'a, Coverage<'a>>,
    lookahead: Offset16Array<'a, Coverage<'a>>,
    substitutes: GlyphArray<'a>,
}

impl<'a> AuditSubtable<'a> for ReverseChainSingleSubst<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let mut cur = Cursor::new(data);
        if cur.read_u16().map_err(|_| err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let cov_off = cur.read_u16().map_err(|_| err)?;
        let coverage = Coverage::parse(req_subtable(data, cov_off, tag)?).map_err(|_| err)?;
        let bc = cur.read_u16().map_err(|_| err)?;
        let backtrack = read_offset16_array(data, &mut cur, bc, tag)?;
        let lc = cur.read_u16().map_err(|_| err)?;
        let lookahead = read_offset16_array(data, &mut cur, lc, tag)?;
        let sc = cur.read_u16().map_err(|_| err)?;
        let substitutes = read_glyph_array(&mut cur, sc, tag)?;
        Ok(Self {
            coverage,
            backtrack,
            lookahead,
            substitutes,
        })
    }
}

impl<'a> ReverseChainSingleSubst<'a> {
    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn backtrack_coverages(&self) -> Offset16Array<'a, Coverage<'a>> {
        self.backtrack
    }

    #[inline]
    pub const fn lookahead_coverages(&self) -> Offset16Array<'a, Coverage<'a>> {
        self.lookahead
    }

    #[inline]
    pub const fn substitute_glyph_ids(&self) -> GlyphArray<'a> {
        self.substitutes
    }
}
