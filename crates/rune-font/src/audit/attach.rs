//! `GPOS` attachment subtable audit views (`CursivePos`, `MarkBasePos`, `MarkLigPos`, `MarkMarkPos`).

use crate::be::{Tag, slice_at, u16_at};
use crate::error::FontError;

use super::{AuditSubtable, Coverage, req_subtable};

/// `GPOS` Type 3 `CursivePos` Format 1 subtable.
#[derive(Clone, Copy, Debug)]
pub struct CursivePos<'a> {
    coverage: Coverage<'a>,
    records: &'a [u8],
    count: usize,
}

impl<'a> AuditSubtable<'a> for CursivePos<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if u16_at(data, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let coverage = Coverage::parse(req_subtable(data, u16_at(data, 2).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let count = usize::from(u16_at(data, 4).ok_or(err)?);
        let records =
            slice_at(data, 6, count.checked_mul(4).ok_or(FontError::Overflow)?).ok_or(err)?;
        Ok(Self {
            coverage,
            records,
            count,
        })
    }
}

impl<'a> CursivePos<'a> {
    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn entry_exit_count(&self) -> usize {
        self.count
    }

    pub fn entry_exit(&self, index: usize) -> Option<(u16, u16)> {
        if index >= self.count {
            return None;
        }
        let base = index * 4;
        Some((u16_at(self.records, base)?, u16_at(self.records, base + 2)?))
    }
}

#[derive(Clone, Copy, Debug)]
struct MarkAttachHeader<'a> {
    cov1: Coverage<'a>,
    cov2: Coverage<'a>,
    mark_class_count: u16,
    array1_offset: u16,
    array2_offset: u16,
}

impl<'a> MarkAttachHeader<'a> {
    fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if u16_at(data, 0).ok_or(err)? != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let cov1 = Coverage::parse(req_subtable(data, u16_at(data, 2).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let cov2 = Coverage::parse(req_subtable(data, u16_at(data, 4).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let mark_class_count = u16_at(data, 6).ok_or(err)?;
        let array1_offset = u16_at(data, 8).ok_or(err)?;
        let array2_offset = u16_at(data, 10).ok_or(err)?;
        req_subtable(data, array1_offset, tag)?;
        req_subtable(data, array2_offset, tag)?;
        Ok(Self {
            cov1,
            cov2,
            mark_class_count,
            array1_offset,
            array2_offset,
        })
    }
}

/// `GPOS` Type 4 `MarkBasePos` Format 1 subtable.
#[derive(Clone, Copy, Debug)]
pub struct MarkBasePos<'a>(MarkAttachHeader<'a>);

impl<'a> AuditSubtable<'a> for MarkBasePos<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        MarkAttachHeader::parse(data, tag).map(Self)
    }
}

impl<'a> MarkBasePos<'a> {
    #[inline]
    pub const fn mark_coverage(&self) -> Coverage<'a> {
        self.0.cov1
    }

    #[inline]
    pub const fn base_coverage(&self) -> Coverage<'a> {
        self.0.cov2
    }

    #[inline]
    pub const fn mark_class_count(&self) -> u16 {
        self.0.mark_class_count
    }

    #[inline]
    pub const fn mark_array_offset(&self) -> u16 {
        self.0.array1_offset
    }

    #[inline]
    pub const fn base_array_offset(&self) -> u16 {
        self.0.array2_offset
    }
}

/// `GPOS` Type 5 `MarkLigPos` Format 1 subtable.
#[derive(Clone, Copy, Debug)]
pub struct MarkLigPos<'a>(MarkAttachHeader<'a>);

impl<'a> AuditSubtable<'a> for MarkLigPos<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        MarkAttachHeader::parse(data, tag).map(Self)
    }
}

impl<'a> MarkLigPos<'a> {
    #[inline]
    pub const fn mark_coverage(&self) -> Coverage<'a> {
        self.0.cov1
    }

    #[inline]
    pub const fn ligature_coverage(&self) -> Coverage<'a> {
        self.0.cov2
    }

    #[inline]
    pub const fn mark_class_count(&self) -> u16 {
        self.0.mark_class_count
    }

    #[inline]
    pub const fn mark_array_offset(&self) -> u16 {
        self.0.array1_offset
    }

    #[inline]
    pub const fn ligature_array_offset(&self) -> u16 {
        self.0.array2_offset
    }
}

/// `GPOS` Type 6 `MarkMarkPos` Format 1 subtable.
#[derive(Clone, Copy, Debug)]
pub struct MarkMarkPos<'a>(MarkAttachHeader<'a>);

impl<'a> AuditSubtable<'a> for MarkMarkPos<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        MarkAttachHeader::parse(data, tag).map(Self)
    }
}

impl<'a> MarkMarkPos<'a> {
    #[inline]
    pub const fn mark1_coverage(&self) -> Coverage<'a> {
        self.0.cov1
    }

    #[inline]
    pub const fn mark2_coverage(&self) -> Coverage<'a> {
        self.0.cov2
    }

    #[inline]
    pub const fn mark_class_count(&self) -> u16 {
        self.0.mark_class_count
    }

    #[inline]
    pub const fn mark1_array_offset(&self) -> u16 {
        self.0.array1_offset
    }

    #[inline]
    pub const fn mark2_array_offset(&self) -> u16 {
        self.0.array2_offset
    }
}
