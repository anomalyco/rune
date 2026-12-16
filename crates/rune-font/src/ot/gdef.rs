use crate::be::{GlyphId, tags, tail_at, u16_at, u32_at};
use crate::error::FontError;
use crate::hvar::ItemVariationStore;
use crate::ot::layout::{class_def, coverage_index};

/// Glyph class defined by the OpenType `GDEF` `GlyphClassDef` table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GlyphClass {
    /// Glyph is not assigned a `GDEF` class (`0`).
    #[default]
    Unclassified = 0,
    /// Single character, spacing glyph (`1`).
    Base = 1,
    /// Multiple-character, spacing ligature glyph (`2`).
    Ligature = 2,
    /// Non-spacing combining glyph (`3`).
    Mark = 3,
    /// Part of a single character (`4`).
    Component = 4,
}

impl GlyphClass {
    #[inline]
    pub const fn from_raw(raw: u16) -> Self {
        match raw {
            1 => Self::Base,
            2 => Self::Ligature,
            3 => Self::Mark,
            4 => Self::Component,
            _ => Self::Unclassified,
        }
    }
}

/// Zero-copy `GDEF` (glyph definition) table reader (versions 1.0, 1.2, and 1.3).
#[derive(Clone, Copy, Debug)]
pub struct Gdef<'a> {
    glyph_class_def: Option<&'a [u8]>,
    mark_attach_class_def: Option<&'a [u8]>,
    mark_glyph_sets: Option<&'a [u8]>,
    item_var_store: Option<ItemVariationStore<'a>>,
}

impl<'a> Gdef<'a> {
    /// Parses a `GDEF` table from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::GDEF);
        if data.len() < 12 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let minor = u16_at(data, 2).ok_or(err)?;
        let glyph_class_def = opt_subtable(data, u16_at(data, 4).ok_or(err)? as usize, err)?;
        let mark_attach_class_def = opt_subtable(data, u16_at(data, 10).ok_or(err)? as usize, err)?;
        let mark_glyph_sets = if minor >= 2 {
            if data.len() < 14 {
                return Err(err);
            }
            opt_subtable(data, u16_at(data, 12).ok_or(err)? as usize, err)?
        } else {
            None
        };
        let item_var_store = if minor >= 3 {
            if data.len() < 18 {
                return Err(err);
            }
            let off = u32_at(data, 14).ok_or(err)? as usize;
            if off != 0 {
                let slice = tail_at(data, off).ok_or(err)?;
                Some(ItemVariationStore::parse_with_tag(slice, tags::GDEF)?)
            } else {
                None
            }
        } else {
            None
        };
        Ok(Self {
            glyph_class_def,
            mark_attach_class_def,
            mark_glyph_sets,
            item_var_store,
        })
    }

    /// Returns the `GDEF` [`GlyphClass`] for `gid`.
    #[inline]
    pub fn glyph_class(&self, gid: GlyphId) -> GlyphClass {
        match self.glyph_class_def {
            Some(cd) => GlyphClass::from_raw(class_def(cd, gid)),
            None => GlyphClass::Unclassified,
        }
    }

    /// Returns `true` when `gid` is classified as a combining mark (`GlyphClass::Mark`).
    #[inline]
    pub fn is_mark(&self, gid: GlyphId) -> bool {
        self.glyph_class(gid) == GlyphClass::Mark
    }

    /// Returns the mark attachment class for `gid` (`0` if unassigned).
    #[inline]
    pub fn mark_attach_class(&self, gid: GlyphId) -> u16 {
        self.mark_attach_class_def
            .map_or(0, |cd| class_def(cd, gid))
    }

    /// Returns `true` if `gid` belongs to `MarkGlyphSetsDef[set_index]`.
    pub fn mark_glyph_set_contains(&self, set_index: u16, gid: GlyphId) -> bool {
        let Some(sets) = self.mark_glyph_sets else {
            return false;
        };
        if u16_at(sets, 0) != Some(1) {
            return false;
        }
        let Some(count) = u16_at(sets, 2) else {
            return false;
        };
        if set_index >= count {
            return false;
        }
        let Some(off) = u32_at(sets, 4 + set_index as usize * 4).map(|o| o as usize) else {
            return false;
        };
        let Some(cov) = tail_at(sets, off) else {
            return false;
        };
        coverage_index(cov, gid).is_some()
    }

    /// Returns the `GDEF` 1.3 [`ItemVariationStore`], if present.
    #[inline]
    pub const fn item_var_store(&self) -> Option<ItemVariationStore<'a>> {
        self.item_var_store
    }
}

#[inline]
fn opt_subtable(
    data: &[u8],
    offset: usize,
    err: FontError,
) -> Result<Option<&[u8]>, FontError> {
    if offset == 0 {
        Ok(None)
    } else {
        tail_at(data, offset).ok_or(err).map(Some)
    }
}