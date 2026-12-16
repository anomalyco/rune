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

fn validate_anchor_matrix(data: &[u8], mark_class_count: u16, tag: Tag) -> Result<(), FontError> {
    let err = FontError::InvalidTable(tag);
    let rows = usize::from(u16_at(data, 0).ok_or(err)?);
    let bytes = rows
        .checked_mul(usize::from(mark_class_count))
        .and_then(|n| n.checked_mul(2))
        .ok_or(FontError::Overflow)?;
    slice_at(data, 2, bytes).ok_or(err)?;
    Ok(())
}

impl<'a> MarkAttachHeader<'a> {
    fn parse(data: &'a [u8], is_lig: bool, tag: Tag) -> Result<Self, FontError> {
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
        let arr1 = req_subtable(data, array1_offset, tag)?;
        let mark_count = usize::from(u16_at(arr1, 0).ok_or(err)?);
        let mark_bytes = mark_count.checked_mul(4).ok_or(FontError::Overflow)?;
        slice_at(arr1, 2, mark_bytes).ok_or(err)?;
        let arr2 = req_subtable(data, array2_offset, tag)?;
        if is_lig {
            let lig_count = usize::from(u16_at(arr2, 0).ok_or(err)?);
            let lig_bytes = lig_count.checked_mul(2).ok_or(FontError::Overflow)?;
            let offs = slice_at(arr2, 2, lig_bytes).ok_or(err)?;
            for i in 0..lig_count {
                let attach = req_subtable(arr2, u16_at(offs, i * 2).ok_or(err)?, tag)?;
                validate_anchor_matrix(attach, mark_class_count, tag)?;
            }
        } else {
            validate_anchor_matrix(arr2, mark_class_count, tag)?;
        }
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
        MarkAttachHeader::parse(data, false, tag).map(Self)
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
        MarkAttachHeader::parse(data, true, tag).map(Self)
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
        MarkAttachHeader::parse(data, false, tag).map(Self)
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
