mod cbdt;
mod sbix;
#[allow(dead_code)] // Re-exported from `lib.rs` in the follow-up integration PR.
mod strike_select;
#[cfg(test)]
mod strike_select_tests;

use crate::be::{GlyphId, slice_at, tags, tail_at, u16_at, u32_at};
use crate::error::FontError;

pub use cbdt::{BitmapDataFormat, BitmapGlyph, BitmapStrike, EmbeddedBitmaps};
pub use sbix::{MAX_SBIX_DUPE_DEPTH, Sbix, SbixGlyph, SbixStrike, sbix_type};
pub use strike_select::{
    BitmapData, BitmapFormat, BitmapOrigin, MaskData, SelectedBitmap, select_bitmap_glyph,
};

/// Glyph placement metrics shared by `CBLC`/`CBDT` and `EBLC`/`EBDT` embedded bitmap strikes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BitmapMetrics {
    pub height: u8,
    pub width: u8,
    pub bearing_x: i8,
    pub bearing_y: i8,
    pub advance: u8,
}

/// Zero-copy slice of a single OpenType `SVG ` table document entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvgDocument<'a> {
    pub start_glyph_id: GlyphId,
    pub end_glyph_id: GlyphId,
    pub data: &'a [u8],
    /// `true` when `data` starts with the RFC 1952 gzip magic header (`0x1F 0x8B`).
    pub is_gzip: bool,
}

/// Zero-copy OpenType `SVG ` table reader (version 0).
#[derive(Clone, Copy, Debug)]
pub struct Svg<'a> {
    doc_list: &'a [u8],
    num_entries: u16,
}

impl<'a> Svg<'a> {
    /// Parses an OpenType `SVG ` table header and validates its document index bounds.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::SVG);
        if data.len() < 10 {
            return Err(err);
        }
        let version = u16_at(data, 0).ok_or(err)?;
        if version != 0 {
            return Err(FontError::UnsupportedFormat);
        }
        let list_off = u32_at(data, 2).ok_or(err)? as usize;
        if list_off == 0 {
            return Err(err);
        }
        let doc_list = tail_at(data, list_off).ok_or(err)?;
        let num_entries = u16_at(doc_list, 0).ok_or(err)?;
        let index_len = 2usize
            .checked_add((num_entries as usize).checked_mul(12).ok_or(FontError::Overflow)?)
            .ok_or(FontError::Overflow)?;
        if index_len > doc_list.len() {
            return Err(err);
        }
        Ok(Self {
            doc_list,
            num_entries,
        })
    }

    /// Returns the number of `SVGDocumentRecord` entries in `svgDocumentList`.
    #[inline]
    pub const fn document_count(&self) -> u16 {
        self.num_entries
    }

    /// Returns the document record at `index`, if in range and well-bounded.
    pub fn document(&self, index: u16) -> Option<SvgDocument<'a>> {
        if index >= self.num_entries {
            return None;
        }
        let base = 2 + index as usize * 12;
        let start = u16_at(self.doc_list, base)?;
        let end = u16_at(self.doc_list, base + 2)?;
        if end < start {
            return None;
        }
        let off = u32_at(self.doc_list, base + 4)? as usize;
        let len = u32_at(self.doc_list, base + 8)? as usize;
        if off == 0 || len == 0 {
            return None;
        }
        let data = slice_at(self.doc_list, off, len)?;
        let is_gzip = data.len() >= 2 && data[0] == 0x1F && data[1] == 0x8B;
        Some(SvgDocument {
            start_glyph_id: GlyphId(start),
            end_glyph_id: GlyphId(end),
            data,
            is_gzip,
        })
    }

    /// Looks up the SVG document covering `gid` via binary search over `svgDocumentList`.
    pub fn glyph(&self, gid: GlyphId) -> Option<SvgDocument<'a>> {
        let mut lo = 0usize;
        let mut hi = self.num_entries as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let base = 2 + mid * 12;
            let start = u16_at(self.doc_list, base)?;
            let end = u16_at(self.doc_list, base + 2)?;
            if gid.0 < start {
                hi = mid;
            } else if gid.0 > end {
                lo = mid + 1;
            } else {
                return self.document(mid as u16);
            }
        }
        None
    }
}
