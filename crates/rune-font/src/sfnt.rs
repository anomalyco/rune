use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::be::{F2Dot14, Fixed, GlyphId, Tag, i16_at, slice_at, tags, u16_at, u32_at};
use crate::bitmap::{EmbeddedBitmaps, Sbix, Svg};
use crate::cff::{Cff, Cff2};
use crate::cmap::Cmap;
use crate::color::{Colr, Cpal};
use crate::error::FontError;
use crate::glyf::{GlyphScratch, MAX_COMPOSITE_DEPTH};
use crate::gvar::{Gvar, GvarInput, GvarScratch};
use crate::hint::{Gasp, div_16dot16, has_hinting, mul_div};
use crate::hvar::Hvar;
use crate::kern::{GposKern, Kern};
use crate::latin::{AsciiCache, LatinKern};
use crate::metrics::{
    Head, Hhea, Hmtx, Maxp, Os2, Post, ScaledMetrics, Vhea, Vmtx, scaled_metrics,
};
use crate::name::Name;
use crate::ot::{Gdef, Gpos, Gsub, ShapeBuffer, ShapePlan};
use crate::outline::{DynSink, GlyphMetrics, OutlineSink, outline_glyph_dyn, outline_glyph_scaled_dyn};
use crate::var::{
    Avar, Fvar, has_non_zero_coords, normalize_coords, try_normalize_coords_into_slice,
};
use crate::var_meta::{Mvar, Stat, Vvar};

/// TrueType 1.0 SFNT signature (`0x00010000`).
pub const SFNT_TRUETYPE: u32 = 0x0001_0000;
/// OpenType CFF SFNT signature (`OTTO`).
pub const SFNT_OPENTYPE: u32 = u32::from_be_bytes(*b"OTTO");
/// Apple TrueType SFNT signature (`true`).
pub const SFNT_TRUE: u32 = u32::from_be_bytes(*b"true");
/// TrueType Collection signature (`ttcf`).
pub const TTCF_TAG: u32 = u32::from_be_bytes(*b"ttcf");

const TTC_V1: u32 = 0x0001_0000;
const TTC_V2: u32 = 0x0002_0000;
const TTC_V1_HEADER_LEN: usize = 12;
const TTC_V2_TRAILER_LEN: usize = 12;
const SFNT_HEADER_LEN: usize = 12;
const TABLE_RECORD_LEN: usize = 16;
const MAX_TTC_FACES: u32 = 1024;

#[inline]
const fn is_sfnt_version(version: u32) -> bool {
    matches!(version, SFNT_TRUETYPE | SFNT_OPENTYPE | SFNT_TRUE)
}

/// Returns the number of font faces stored in a standalone SFNT file or `ttcf` collection.
pub fn face_count(data: &[u8]) -> Result<u32, FontError> {
    let tag = u32_at(data, 0).ok_or(FontError::UnexpectedEof)?;
    if is_sfnt_version(tag) {
        if data.len() < SFNT_HEADER_LEN {
            return Err(FontError::UnexpectedEof);
        }
        return Ok(1);
    }
    if tag != TTCF_TAG {
        return Err(FontError::InvalidSignature);
    }
    let version = u32_at(data, 4).ok_or(FontError::UnexpectedEof)?;
    let trailer = match version {
        TTC_V1 => 0usize,
        TTC_V2 => TTC_V2_TRAILER_LEN,
        _ => return Err(FontError::UnsupportedFormat),
    };
    let count = u32_at(data, 8).ok_or(FontError::UnexpectedEof)?;
    if count == 0 {
        return Err(FontError::InvalidSignature);
    }
    let table_bytes = (count as usize).checked_mul(4).ok_or(FontError::Overflow)?;
    let required = TTC_V1_HEADER_LEN
        .checked_add(table_bytes)
        .and_then(|n| n.checked_add(trailer))
        .ok_or(FontError::Overflow)?;
    if required > data.len() {
        return Err(FontError::UnexpectedEof);
    }
    Ok(count.min(MAX_TTC_FACES))
}

/// Single entry in an SFNT table directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TableRecord {
    /// Four-byte table identifier.
    pub tag: Tag,
    /// Table checksum stored in the directory.
    pub checksum: u32,
    /// Byte offset from the start of the font (or TTC) file.
    pub offset: u32,
    /// Table length in bytes.
    pub length: u32,
}

/// Iterator over all table records in a [`FontRef`].
#[derive(Clone, Debug)]
pub struct TableRecordIter<'a> {
    records: &'a [u8],
    index: usize,
    count: usize,
}

impl Iterator for TableRecordIter<'_> {
    type Item = TableRecord;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.count {
            return None;
        }
        let rec = decode_record(self.records, self.index)?;
        self.index += 1;
        Some(rec)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.count.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for TableRecordIter<'_> {}

#[inline]
fn decode_record(records: &[u8], index: usize) -> Option<TableRecord> {
    let base = index.checked_mul(TABLE_RECORD_LEN)?;
    Some(TableRecord {
        tag: Tag::from_u32(u32_at(records, base)?),
        checksum: u32_at(records, base + 4)?,
        offset: u32_at(records, base + 8)?,
        length: u32_at(records, base + 12)?,
    })
}

/// Zero-copy borrowed reference to a single OpenType/TrueType font face.
#[derive(Clone, Copy, Debug)]
pub struct FontRef<'a> {
    data: &'a [u8],
    records: &'a [u8],
    num_tables: u16,
    sfnt_version: u32,
}

impl<'a> FontRef<'a> {
    /// Parses a standalone SFNT font (or face 0 of a TTC collection).
    #[inline]
    pub fn from_data(data: &'a [u8]) -> Result<Self, FontError> {
        Self::from_index(data, 0)
    }

    /// Parses face `index` from a standalone SFNT font or `ttcf` v1/v2 collection.
    pub fn from_index(data: &'a [u8], index: u32) -> Result<Self, FontError> {
        let count = face_count(data)?;
        if index >= count {
            return Err(FontError::InvalidFaceIndex);
        }
        let sig = u32_at(data, 0).ok_or(FontError::UnexpectedEof)?;
        let face_offset = if sig == TTCF_TAG {
            let entry_off = TTC_V1_HEADER_LEN
                .checked_add((index as usize).checked_mul(4).ok_or(FontError::Overflow)?)
                .ok_or(FontError::Overflow)?;
            u32_at(data, entry_off).ok_or(FontError::UnexpectedEof)? as usize
        } else {
            0
        };
        let sfnt_version = u32_at(data, face_offset).ok_or(FontError::UnexpectedEof)?;
        if !is_sfnt_version(sfnt_version) {
            return Err(FontError::InvalidSignature);
        }
        let num_tables = u16_at(
            data,
            face_offset.checked_add(4).ok_or(FontError::Overflow)?,
        )
        .ok_or(FontError::UnexpectedEof)?;
        let dir_offset = face_offset
            .checked_add(SFNT_HEADER_LEN)
            .ok_or(FontError::Overflow)?;
        let dir_len = (num_tables as usize)
            .checked_mul(TABLE_RECORD_LEN)
            .ok_or(FontError::Overflow)?;
        let records = slice_at(data, dir_offset, dir_len).ok_or(FontError::UnexpectedEof)?;
        Ok(Self {
            data,
            records,
            num_tables,
            sfnt_version,
        })
    }

    /// Returns the raw SFNT version tag (`SFNT_TRUETYPE`, `SFNT_OPENTYPE`, or `SFNT_TRUE`).
    #[inline]
    pub const fn sfnt_version(&self) -> u32 {
        self.sfnt_version
    }

    /// Returns the full underlying font (or TTC) byte slice.
    #[inline]
    pub const fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Returns the number of table records in this face's directory.
    #[inline]
    pub const fn num_tables(&self) -> u16 {
        self.num_tables
    }

    /// Iterates over all table directory entries in directory order.
    #[inline]
    pub const fn table_records(&self) -> TableRecordIter<'a> {
        TableRecordIter {
            records: self.records,
            index: 0,
            count: self.num_tables as usize,
        }
    }

    /// Looks up a table directory record by binary search on the sorted tag directory.
    pub fn table_record(&self, tag: Tag) -> Option<TableRecord> {
        let needle = tag.to_u32();
        let mut lo = 0usize;
        let mut hi = self.num_tables as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let rec_tag = u32_at(self.records, mid * TABLE_RECORD_LEN)?;
            match rec_tag.cmp(&needle) {
                Ordering::Less => lo = mid + 1,
                Ordering::Greater => hi = mid,
                Ordering::Equal => return decode_record(self.records, mid),
            }
        }
        None
    }

    /// Returns the checked byte slice for `tag`, or `None` if absent or out of bounds.
    pub fn table_data(&self, tag: Tag) -> Option<&'a [u8]> {
        let rec = self.table_record(tag)?;
        slice_at(self.data, rec.offset as usize, rec.length as usize)
    }

    /// Returns the byte slice for `tag`, distinguishing missing tables from invalid offsets.
    pub fn expect_table(&self, tag: Tag) -> Result<&'a [u8], FontError> {
        let rec = self.table_record(tag).ok_or(FontError::MissingTable(tag))?;
        slice_at(self.data, rec.offset as usize, rec.length as usize)
            .ok_or(FontError::InvalidTable(tag))
    }

    /// Parses the `head` table.
    pub fn head(&self) -> Result<Head, FontError> {
        Head::parse(self.expect_table(tags::HEAD)?)
    }

    /// Parses the `hhea` table.
    pub fn hhea(&self) -> Result<Hhea, FontError> {
        Hhea::parse(self.expect_table(tags::HHEA)?)
    }

    /// Parses the optional `vhea` vertical header table, if present.
    pub fn vhea(&self) -> Result<Option<Vhea>, FontError> {
        match self.table_record(tags::VHEA) {
            None => Ok(None),
            Some(_) => Vhea::parse(self.expect_table(tags::VHEA)?).map(Some),
        }
    }

    /// Parses the `maxp` table.
    pub fn maxp(&self) -> Result<Maxp, FontError> {
        Maxp::parse(self.expect_table(tags::MAXP)?)
    }

    /// Parses the `OS/2` table (versions 0 through 5).
    pub fn os2(&self) -> Result<Os2, FontError> {
        Os2::parse(self.expect_table(tags::OS2)?)
    }

    /// Parses the `post` table.
    pub fn post(&self) -> Result<Post<'a>, FontError> {
        Post::parse(self.expect_table(tags::POST)?)
    }

    /// Computes global font metrics scaled for optional `ppem` and normalized variation `coords`.
    #[inline]
    pub fn scaled_metrics(&self, ppem: Option<f32>, coords: &[F2Dot14]) -> ScaledMetrics {
        scaled_metrics(self, ppem, coords)
    }

    /// Returns the advance width of `gid` using FreeType 16.16 scaling and `HVAR` deltas rounded
    /// with ties toward `+inf` (or `gvar` phantom-point deltas when `HVAR` is absent).
    #[inline]
    pub fn advance_width(
        &self,
        gid: GlyphId,
        ppem: Option<f32>,
        coords: &[F2Dot14],
    ) -> Option<f32> {
        scaled_h_metric(self, gid, ppem, coords, true)
    }

    /// Returns the left side bearing of `gid` using FreeType 16.16 scaling and `HVAR` deltas
    /// rounded with ties toward `+inf` (or `gvar` phantom-point deltas when `HVAR` is absent).
    #[inline]
    pub fn lsb(&self, gid: GlyphId, ppem: Option<f32>, coords: &[F2Dot14]) -> Option<f32> {
        scaled_h_metric(self, gid, ppem, coords, false)
    }

    /// Parses the `hmtx` horizontal metrics table using counts from `hhea` and `maxp`.
    pub fn hmtx(&self) -> Result<Hmtx<'a>, FontError> {
        let hhea = self.hhea()?;
        let maxp = self.maxp()?;
        Hmtx::parse(
            self.expect_table(tags::HMTX)?,
            hhea.number_of_h_metrics,
            maxp.num_glyphs,
        )
    }

    /// Parses the optional `vmtx` vertical metrics table using counts from `vhea` and `maxp`.
    pub fn vmtx(&self) -> Result<Option<Vmtx<'a>>, FontError> {
        let Some(vhea) = self.vhea()? else {
            return Ok(None);
        };
        if self.table_record(tags::VMTX).is_none() {
            return Ok(None);
        }
        let maxp = self.maxp()?;
        Vmtx::parse(
            self.expect_table(tags::VMTX)?,
            vhea.number_of_long_ver_metrics,
            maxp.num_glyphs,
        )
        .map(Some)
    }

    /// Returns `true` when this face carries `CFF ` or `CFF2` outlines.
    #[inline]
    pub fn has_cff(&self) -> bool {
        self.table_record(tags::CFF).is_some() || self.table_record(tags::CFF2).is_some()
    }

    /// Returns `true` when this face carries TrueType `glyf` outlines and embedded bytecode.
    #[inline]
    pub fn has_hinting(&self) -> bool {
        has_hinting(self)
    }

    /// Parses the optional `gasp` grid-fitting and scan-conversion behavior table.
    pub fn gasp(&self) -> Result<Option<Gasp<'a>>, FontError> {
        match self.table_record(tags::GASP) {
            None => Ok(None),
            Some(_) => Gasp::parse(self.expect_table(tags::GASP)?).map(Some),
        }
    }

    /// Parses the optional `CFF ` (version 1) outline table.
    pub fn cff(&self) -> Result<Option<Cff<'a>>, FontError> {
        match self.table_record(tags::CFF) {
            None => Ok(None),
            Some(_) => Cff::parse(self.expect_table(tags::CFF)?).map(Some),
        }
    }

    /// Parses the optional `CFF2` (version 2) variable outline table.
    pub fn cff2(&self) -> Result<Option<Cff2<'a>>, FontError> {
        match self.table_record(tags::CFF2) {
            None => Ok(None),
            Some(_) => Cff2::parse(self.expect_table(tags::CFF2)?).map(Some),
        }
    }

    /// Parses the optional `GDEF` glyph definition table.
    pub fn gdef(&self) -> Result<Option<Gdef<'a>>, FontError> {
        match self.table_record(tags::GDEF) {
            None => Ok(None),
            Some(_) => Gdef::parse(self.expect_table(tags::GDEF)?).map(Some),
        }
    }

    /// Parses the optional `GSUB` glyph substitution table.
    pub fn gsub(&self) -> Result<Option<Gsub<'a>>, FontError> {
        match self.table_record(tags::GSUB) {
            None => Ok(None),
            Some(_) => Gsub::parse(self.expect_table(tags::GSUB)?).map(Some),
        }
    }

    /// Parses the optional `GPOS` glyph positioning table.
    pub fn gpos(&self) -> Result<Option<Gpos<'a>>, FontError> {
        match self.table_record(tags::GPOS) {
            None => Ok(None),
            Some(_) => Gpos::parse(self.expect_table(tags::GPOS)?).map(Some),
        }
    }

    /// Parses the optional `CPAL` color palette table.
    pub fn cpal(&self) -> Result<Option<Cpal<'a>>, FontError> {
        match self.table_record(tags::CPAL) {
            None => Ok(None),
            Some(_) => Cpal::parse(self.expect_table(tags::CPAL)?).map(Some),
        }
    }

    /// Parses the optional `COLR` color glyph table (v0/v1).
    pub fn colr(&self) -> Result<Option<Colr<'a>>, FontError> {
        match self.table_record(tags::COLR) {
            None => Ok(None),
            Some(_) => Colr::parse(self.expect_table(tags::COLR)?).map(Some),
        }
    }

    /// Parses the optional `sbix` bitmap strike table using `maxp.num_glyphs`.
    pub fn sbix(&self) -> Result<Option<Sbix<'a>>, FontError> {
        if self.table_record(tags::SBIX).is_none() {
            return Ok(None);
        }
        Sbix::parse(self.expect_table(tags::SBIX)?, self.maxp()?.num_glyphs).map(Some)
    }

    /// Parses the optional `CBLC`/`CBDT` color bitmap table pair (version 3.0).
    pub fn color_bitmaps(&self) -> Result<Option<EmbeddedBitmaps<'a>>, FontError> {
        if self.table_record(tags::CBLC).is_none() || self.table_record(tags::CBDT).is_none() {
            return Ok(None);
        }
        EmbeddedBitmaps::parse_color(self.expect_table(tags::CBLC)?, self.expect_table(tags::CBDT)?)
            .map(Some)
    }

    /// Parses the optional `EBLC`/`EBDT` embedded bitmap table pair (version 2.0).
    pub fn embedded_bitmaps(&self) -> Result<Option<EmbeddedBitmaps<'a>>, FontError> {
        if self.table_record(tags::EBLC).is_none() || self.table_record(tags::EBDT).is_none() {
            return Ok(None);
        }
        EmbeddedBitmaps::parse_embedded(
            self.expect_table(tags::EBLC)?,
            self.expect_table(tags::EBDT)?,
        )
        .map(Some)
    }

    /// Parses the optional `SVG ` glyph document table.
    pub fn svg(&self) -> Result<Option<Svg<'a>>, FontError> {
        match self.table_record(tags::SVG) {
            None => Ok(None),
            Some(_) => Svg::parse(self.expect_table(tags::SVG)?).map(Some),
        }
    }

    /// Shapes `text` in unscaled font units using `plan` into reusable `buf`.
    #[inline]
    pub fn shape(
        &self,
        text: &str,
        plan: &ShapePlan,
        coords: &[F2Dot14],
        buf: &mut ShapeBuffer,
    ) -> Result<(), FontError> {
        plan.shape(self, text, coords, buf)
    }

    /// Parses the `name` table (format 0 or 1).
    pub fn name(&self) -> Result<Name<'a>, FontError> {
        Name::parse(self.expect_table(tags::NAME)?)
    }

    /// Parses the `cmap` character-to-glyph mapping table.
    pub fn cmap(&self) -> Result<Cmap<'a>, FontError> {
        Cmap::parse(self.expect_table(tags::CMAP)?)
    }

    /// Parses the `fvar` font variations table, if present.
    pub fn fvar(&self) -> Result<Option<Fvar<'a>>, FontError> {
        match self.table_record(tags::FVAR) {
            None => Ok(None),
            Some(_) => Fvar::parse(self.expect_table(tags::FVAR)?).map(Some),
        }
    }

    /// Parses the `avar` axis variations table, if present.
    pub fn avar(&self) -> Result<Option<Avar<'a>>, FontError> {
        match self.table_record(tags::AVAR) {
            None => Ok(None),
            Some(_) => Avar::parse(self.expect_table(tags::AVAR)?).map(Some),
        }
    }

    /// Parses the `HVAR` horizontal metrics variations table, if present.
    pub fn hvar(&self) -> Result<Option<Hvar<'a>>, FontError> {
        match self.table_record(tags::HVAR) {
            None => Ok(None),
            Some(_) => Hvar::parse(self.expect_table(tags::HVAR)?).map(Some),
        }
    }

    /// Parses the `VVAR` vertical metrics variations table, if present.
    pub fn vvar(&self) -> Result<Option<Vvar<'a>>, FontError> {
        match self.table_record(tags::VVAR) {
            None => Ok(None),
            Some(_) => Vvar::parse(self.expect_table(tags::VVAR)?).map(Some),
        }
    }

    /// Parses the `MVAR` metrics variations table, if present.
    pub fn mvar(&self) -> Result<Option<Mvar<'a>>, FontError> {
        match self.table_record(tags::MVAR) {
            None => Ok(None),
            Some(_) => Mvar::parse(self.expect_table(tags::MVAR)?).map(Some),
        }
    }

    /// Parses the `STAT` style attributes table (versions 1.0–1.2), if present.
    pub fn stat(&self) -> Result<Option<Stat<'a>>, FontError> {
        match self.table_record(tags::STAT) {
            None => Ok(None),
            Some(_) => Stat::parse(self.expect_table(tags::STAT)?).map(Some),
        }
    }

    /// Parses the `gvar` glyph variations table, if present.
    pub fn gvar(&self) -> Result<Option<Gvar<'a>>, FontError> {
        match self.table_record(tags::GVAR) {
            None => Ok(None),
            Some(_) => Gvar::parse(self.expect_table(tags::GVAR)?).map(Some),
        }
    }

    /// Converts user-space axis settings into normalized `F2Dot14` coordinates (applying `avar`).
    pub fn normalize_coords(
        &self,
        settings: &[(Tag, f32)],
        out: &mut Vec<F2Dot14>,
    ) -> Result<(), FontError> {
        out.clear();
        let Some(fvar) = self.fvar()? else {
            return Ok(());
        };
        let avar = self.avar().ok().flatten();
        normalize_coords(&fvar, avar.as_ref(), settings, out)
    }

    /// Converts user-space axis settings into caller-supplied `out` (applying `avar`) without
    /// allocating for `avar` v1 or up to 64 axes in `avar` v2 (falling back to a fallible heap
    /// scratch buffer above 64 axes and returning [`FontError::OutOfMemory`] on allocation
    /// failure), zero-filling trailing slots and returning the count written.
    pub fn normalize_coords_into_slice(
        &self,
        settings: &[(Tag, f32)],
        out: &mut [F2Dot14],
    ) -> Result<usize, FontError> {
        out.fill(F2Dot14::ZERO);
        let Some(fvar) = self.fvar()? else {
            return Ok(0);
        };
        let avar = self.avar().ok().flatten();
        try_normalize_coords_into_slice(&fvar, avar.as_ref(), settings, out)
    }

    /// Emits a glyph outline in font units (y-up) at the given normalized variation coordinates.
    #[inline]
    pub fn outline_glyph<S: OutlineSink + ?Sized>(
        &self,
        gid: GlyphId,
        coords: &[F2Dot14],
        scratch: &mut GlyphScratch,
        sink: &mut S,
    ) -> Result<GlyphMetrics, FontError> {
        outline_glyph_dyn(self, gid, coords, scratch, &mut DynSink(sink))
    }

    /// Emits a glyph outline multiplied by `scale` at the given normalized variation coordinates.
    #[inline]
    pub fn outline_glyph_scaled<S: OutlineSink + ?Sized>(
        &self,
        gid: GlyphId,
        coords: &[F2Dot14],
        scale: f32,
        scratch: &mut GlyphScratch,
        sink: &mut S,
    ) -> Result<GlyphMetrics, FontError> {
        outline_glyph_scaled_dyn(self, gid, coords, scale, scratch, &mut DynSink(sink))
    }

    /// Parses the legacy `kern` table, if present.
    pub fn kern(&self) -> Result<Option<Kern<'a>>, FontError> {
        match self.table_record(tags::KERN) {
            None => Ok(None),
            Some(_) => Kern::parse(self.expect_table(tags::KERN)?).map(Some),
        }
    }

    /// Parses `GPOS` `kern` PairPos lookups, if present.
    pub fn gpos_kern(&self) -> Result<Option<GposKern<'a>>, FontError> {
        match self.table_record(tags::GPOS) {
            None => Ok(None),
            Some(_) => GposKern::parse(self.expect_table(tags::GPOS)?).map(Some),
        }
    }

    /// Builds a flat ASCII shaping cache at the default font location.
    pub fn build_ascii_cache(&self) -> Result<AsciiCache, FontError> {
        AsciiCache::from_font(self)
    }

    /// Builds a flat ASCII shaping cache with `HVAR` advance deltas at `coords`.
    pub fn build_ascii_cache_at(&self, coords: &[F2Dot14]) -> Result<AsciiCache, FontError> {
        AsciiCache::from_font_at(self, coords)
    }

    /// Builds a sparse kerning lookup table covering Latin-1 (`0x00..=0xFF`) byte pairs.
    pub fn build_latin_kern(&self) -> Result<LatinKern, FontError> {
        LatinKern::from_font(self)
    }
}

/// Rounds to the nearest `i32` with ties toward `+inf`, matching `read-fonts` `(accum + 0x8000) >> 16`.
#[inline]
pub(crate) fn round_half_up_i32(x: f32) -> i32 {
    if !x.is_finite() {
        return 0;
    }
    let y = f64::from(x) + 0.5;
    if y >= f64::from(i32::MAX) {
        return i32::MAX;
    }
    if y <= f64::from(i32::MIN) {
        return i32::MIN;
    }
    let t = y as i32;
    if y < f64::from(t) { t - 1 } else { t }
}

const MAX_FIXED_PPEM: f32 = 33_554_432.0; // (i32::MAX as f32) / 64.0

#[derive(Clone, Copy, Debug)]
enum FixedScaleFactor {
    Unscaled,
    Scaled { factor: Option<i32>, ppem: f32, upem: u16 },
}

impl FixedScaleFactor {
    #[inline]
    fn new(ppem: Option<f32>, upem: u16) -> Option<Self> {
        let p = match ppem {
            None => return Some(Self::Unscaled),
            Some(p) if !p.is_finite() || p < 0.0 => return None,
            Some(p) if p == 0.0 => return Some(Self::Scaled { factor: Some(0), ppem: 0.0, upem: 1 }),
            Some(_) if upem == 0 => return Some(Self::Unscaled),
            Some(p) => p,
        };
        let factor = if p < MAX_FIXED_PPEM {
            let (a, u) = ((p * 64.0) as i32, u64::from(upem));
            ((((a as u64) << 16) + (u >> 1)) / u <= i32::MAX as u64)
                .then(|| div_16dot16(a, i32::from(upem)))
        } else {
            None
        };
        Some(Self::Scaled { factor, ppem: p, upem })
    }

    #[inline]
    fn apply(self, value: i32) -> Option<f32> {
        let Self::Scaled { factor, ppem, upem } = self else {
            return Some(Fixed(mul_div(0x0001_0000 * 64, value, 64)).to_f32());
        };
        if let Some(f) = factor
            && (u64::from(f.unsigned_abs()) * u64::from(value.unsigned_abs()) + 32) / 64
                <= i32::MAX as u64
        {
            return Some(Fixed(mul_div(f, value, 64)).to_f32());
        }
        let out = (f64::from(value) * f64::from(ppem) / f64::from(upem)) as f32;
        out.is_finite().then_some(out)
    }
}

fn scaled_h_metric(
    font: &FontRef<'_>,
    gid: GlyphId,
    ppem: Option<f32>,
    coords: &[F2Dot14],
    is_advance: bool,
) -> Option<f32> {
    let hmtx = font.hmtx().ok()?;
    let mut value = if is_advance {
        i32::from(hmtx.advance(gid)?)
    } else {
        i32::from(hmtx.lsb(gid)?)
    };
    if has_non_zero_coords(coords) {
        let delta = if let Ok(Some(hvar)) = font.hvar() {
            if is_advance {
                round_half_up_i32(hvar.advance_delta(gid, coords))
            } else {
                hvar.lsb_delta(gid, coords).map_or(0, round_half_up_i32)
            }
        } else {
            gvar_phantom_h_deltas(font, gid, coords).map_or(0, |d| d[usize::from(is_advance)])
        };
        value = value.wrapping_add(delta);
    }
    let upem = font.head().map_or(0, |h| h.units_per_em);
    FixedScaleFactor::new(ppem, upem)?.apply(value)
}

fn gvar_phantom_h_deltas(font: &FontRef<'_>, gid: GlyphId, coords: &[F2Dot14]) -> Option<[i32; 2]> {
    let gvar = font.gvar().ok()??;
    let head = font.head().ok()?;
    let loca = font.table_data(tags::LOCA)?;
    let glyf = font.table_data(tags::GLYF)?;
    let (target_gid, point_count) =
        find_phantom_glyph_and_points(glyf, loca, head.is_long_loca(), gid, 0)?;
    let input = GvarInput {
        gid: target_gid,
        coords,
        point_count,
        orig_points: &[],
        contour_ends: &[],
    };
    let mut scratch = GvarScratch::new();
    if !gvar.compute_deltas(&input, &mut scratch).ok()? {
        return None;
    }
    let pp0 = *scratch.total_dx.get(point_count)?;
    let pp1 = *scratch.total_dx.get(point_count + 1)?;
    Some([round_half_up_i32(pp0), round_half_up_i32(pp1 - pp0)])
}

fn find_phantom_glyph_and_points(
    glyf: &[u8],
    loca: &[u8],
    long_loca: bool,
    gid: GlyphId,
    depth: usize,
) -> Option<(GlyphId, usize)> {
    if depth > MAX_COMPOSITE_DEPTH {
        return None;
    }
    let idx = gid.0 as usize;
    let next = idx.checked_add(1)?;
    let (start, end) = if long_loca {
        (
            u32_at(loca, idx.checked_mul(4)?)? as usize,
            u32_at(loca, next.checked_mul(4)?)? as usize,
        )
    } else {
        (
            u16_at(loca, idx.checked_mul(2)?)? as usize * 2,
            u16_at(loca, next.checked_mul(2)?)? as usize * 2,
        )
    };
    if end < start || end > glyf.len() {
        return None;
    }
    if start == end {
        return Some((gid, 0));
    }
    let slice = glyf.get(start..end)?;
    let num_contours = i16_at(slice, 0)?;
    if num_contours == 0 {
        return Some((gid, 0));
    }
    if num_contours > 0 {
        let last_off = 10usize.checked_add((num_contours as usize - 1).checked_mul(2)?)?;
        return Some((gid, u16_at(slice, last_off)? as usize + 1));
    }
    let (mut off, mut count, mut inherit) = (10usize, 0usize, None);
    loop {
        let flags = u16_at(slice, off)?;
        let comp_gid = GlyphId(u16_at(slice, off.checked_add(2)?)?);
        let arg_bytes = if (flags & 0x0001) != 0 { 4 } else { 2 };
        let xform_bytes = if (flags & 0x0008) != 0 {
            2
        } else if (flags & 0x0040) != 0 {
            4
        } else if (flags & 0x0080) != 0 {
            8
        } else {
            0
        };
        off = off
            .checked_add(4)?
            .checked_add(arg_bytes)?
            .checked_add(xform_bytes)?;
        if off > slice.len() {
            return None;
        }
        count += 1;
        if (flags & 0x0200) != 0 {
            inherit = Some(comp_gid);
        }
        if (flags & 0x0020) == 0 {
            break;
        }
    }
    match inherit {
        Some(comp) => find_phantom_glyph_and_points(glyf, loca, long_loca, comp, depth + 1),
        None => Some((gid, count)),
    }
}
