//! Zero-copy, fail-closed static audit views for OpenType `GDEF`, `GSUB`, `GPOS`,
//! `FeatureVariations`, and legacy `kern` tables.
//!
//! Every parser and offset dereference in this module rejects truncated headers, truncated arrays,
//! out-of-bounds or null non-nullable offsets, overflow, and unsupported formats with
//! [`FontError`] instead of silently substituting defaults.

mod arrays;
mod attach;
mod context;
mod gpos;
mod gsub;
mod kern;
mod layout;
mod value;
mod variations;

use crate::be::{GlyphId, Tag, slice_at, tags, u16_at, u32_at};
use crate::error::FontError;
use crate::hvar::ItemVariationStore;
use crate::sfnt::FontRef;

pub(in crate::audit) use arrays::{
    RawSubtables, read_glyph_array, read_offset16_array, read_seq_lookup_array, read_u16_array,
    req_subtable, req_subtable_u32, u16_array_at,
};
pub(crate) use kern::new_kern_subtables;

pub use crate::ot::GlyphClass;
pub use arrays::{
    GlyphArray, GlyphIter, Offset16Array, Offset16Iter, OptOffset16Array, OptOffset16Iter,
    SeqLookupArray, SeqLookupIter, SubtableIter, Subtables, U16Array, U16Iter,
};
pub use attach::{CursivePos, MarkBasePos, MarkLigPos, MarkMarkPos};
pub use context::{
    ChainedClassSequenceRule, ChainedClassSequenceRuleSet, ChainedSequenceContext,
    ChainedSequenceContextFormat1, ChainedSequenceContextFormat2, ChainedSequenceContextFormat3,
    ChainedSequenceRule, ChainedSequenceRuleSet, ClassSequenceRule, ClassSequenceRuleSet,
    SequenceContext, SequenceContextFormat1, SequenceContextFormat2, SequenceContextFormat3,
    SequenceLookupRecord, SequenceRule, SequenceRuleSet,
};
pub use gpos::{
    Gpos, GposLookup, GposLookupList, PairPos, PairPosFormat1, PairPosFormat2, PairSet,
    PairSetIter, PairValueRecord, PositionSubtables, SinglePos,
};
pub use gsub::{
    AlternateSubst, Gsub, GsubLookup, GsubLookupList, Ligature, LigatureSet, LigatureSubst,
    MultipleSubst, ReverseChainSingleSubst, SingleSubst, SubstitutionSubtables,
};
pub use kern::{
    KernClassTable, KernFormat0, KernFormat0Iter, KernFormat2, KernPair, KernSubtable,
    KernSubtableKind, KernSubtables,
};
pub use layout::{
    ClassDef, Coverage, Feature, FeatureList, FeatureRecord, FeatureRecordIter, LangSys,
    LangSysRecord, LangSysRecordIter, LookupFlag, Script, ScriptList, ScriptRecord,
    ScriptRecordIter, SelectedScript,
};
pub use value::{DeviceOrVariationIndex, ValueFormat, ValueRecord, parse_device_table};
pub use variations::{
    FeatureTableSubstitution, FeatureTableSubstitutionRecord, FeatureTableSubstitutionRecordIter,
    FeatureVariationRecord, FeatureVariationRecordIter, FeatureVariations,
};

/// Trait implemented by zero-copy audit subtable views parsed from a validated byte slice.
pub trait AuditSubtable<'a>: Sized {
    /// Parses a subtable rooted at `data`, tagging structural errors with `tag`.
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError>;
}

/// Fail-closed audit view of an OpenType `GDEF` table (versions 1.0, 1.2, and 1.3).
#[derive(Clone, Copy, Debug)]
pub struct Gdef<'a> {
    glyph_class_def: Option<ClassDef<'a>>,
    mark_attach_class_def: Option<ClassDef<'a>>,
    item_var_store: Option<ItemVariationStore<'a>>,
}

impl<'a> Gdef<'a> {
    /// Parses and validates a `GDEF` table from raw bytes, eagerly validating `GlyphClassDef` and
    /// `MarkAttachClassDef` when present.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::GDEF);
        if data.len() < 12 {
            return Err(err);
        }
        if u16_at(data, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let minor = u16_at(data, 2).ok_or(err)?;
        let gcd_off = u16_at(data, 4).ok_or(err)?;
        let glyph_class_def = if gcd_off == 0 {
            None
        } else {
            Some(ClassDef::parse(req_subtable(data, gcd_off, tags::GDEF)?)?)
        };
        let mac_off = u16_at(data, 10).ok_or(err)?;
        let mark_attach_class_def = if mac_off == 0 {
            None
        } else {
            Some(ClassDef::parse(req_subtable(data, mac_off, tags::GDEF)?)?)
        };
        if minor >= 2 {
            let mgs_off = u16_at(data, 12).ok_or(err)?;
            if mgs_off != 0 {
                let mgs = req_subtable(data, mgs_off, tags::GDEF)?;
                if u16_at(mgs, 0).ok_or(err)? != 1 {
                    return Err(FontError::UnsupportedFormat);
                }
                let count = usize::from(u16_at(mgs, 2).ok_or(err)?);
                let len = count.checked_mul(4).ok_or(FontError::Overflow)?;
                let offs = slice_at(mgs, 4, len).ok_or(err)?;
                for i in 0..count {
                    let cov_off = u32_at(offs, i * 4).ok_or(err)?;
                    Coverage::parse(req_subtable_u32(mgs, cov_off, tags::GDEF)?)
                        .map_err(|_| err)?;
                }
            }
        }
        let mut item_var_store = None;
        if minor >= 3 {
            let ivs_off = u32_at(data, 14).ok_or(err)?;
            if ivs_off != 0 {
                let ivs = req_subtable_u32(data, ivs_off, tags::GDEF)?;
                item_var_store = Some(ItemVariationStore::parse_with_tag(ivs, tags::GDEF)?);
            }
        }
        Ok(Self {
            glyph_class_def,
            mark_attach_class_def,
            item_var_store,
        })
    }

    /// Parses the optional `GDEF` table from `font`, returning `Ok(None)` when absent.
    pub fn from_font(font: &FontRef<'a>) -> Result<Option<Self>, FontError> {
        match font.table_record(tags::GDEF) {
            None => Ok(None),
            Some(_) => Self::parse(font.expect_table(tags::GDEF)?).map(Some),
        }
    }

    #[inline]
    pub const fn glyph_class_def(&self) -> Option<ClassDef<'a>> {
        self.glyph_class_def
    }

    #[inline]
    pub const fn mark_attach_class_def(&self) -> Option<ClassDef<'a>> {
        self.mark_attach_class_def
    }

    #[inline]
    pub fn glyph_class(&self, gid: GlyphId) -> GlyphClass {
        self.glyph_class_def.map_or(GlyphClass::Unclassified, |cd| {
            GlyphClass::from_raw(cd.get(gid))
        })
    }

    #[inline]
    pub fn is_mark(&self, gid: GlyphId) -> bool {
        self.glyph_class(gid) == GlyphClass::Mark
    }

    /// Returns the `MarkAttachClassDef` value for `gid` (`0` when unassigned).
    #[inline]
    pub fn mark_class(&self, gid: GlyphId) -> u16 {
        self.mark_attach_class_def.map_or(0, |cd| cd.get(gid))
    }

    #[inline]
    pub const fn has_item_var_store(&self) -> bool {
        self.item_var_store.is_some()
    }

    /// Returns the validated `GDEF` 1.3 [`ItemVariationStore`], if present.
    #[inline]
    pub const fn item_var_store(&self) -> Option<ItemVariationStore<'a>> {
        self.item_var_store
    }
}
