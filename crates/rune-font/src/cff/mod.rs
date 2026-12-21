pub(crate) mod charstring;
mod charset;
mod dict;
mod index;

use alloc::vec::Vec;

use rune_alloc::hash_bytes_with_seed;

use crate::be::{F2Dot14, GlyphId, slice_at, tags, tail_at, u8_at, u16_at, vec_bytes};
use crate::cff::charstring::{CharStringCtx, evaluate_dyn};
use crate::cff::charset::{Charset, CharsetSpan};
use crate::cff::dict::{PrivateDict, TopDict, parse_private_dict, parse_top_dict};
use crate::cff::index::{FdSelect, FdSelectSpan, Index, IndexSpan};
use crate::error::FontError;
use crate::hvar::ItemVariationStore;
use crate::outline::{BboxSink, DynSink, GlyphMetrics, OutlineSink};
use crate::sfnt::{FontRef, TableRecord};
use crate::var::has_non_zero_coords;

pub(crate) use charstring::CffScratch;
pub use charstring::{MAX_CHARSTRING_OPS, MAX_SUBR_DEPTH};

/// Zero-copy `CFF ` (version 1) table reader supporting name-keyed and CID-keyed OTF fonts.
#[derive(Clone, Copy, Debug)]
pub struct Cff<'a> {
    data: &'a [u8],
    top_dict: TopDict,
    global_subrs: Index<'a>,
    charstrings: Index<'a>,
    local_subrs: Index<'a>,
    charset: Charset<'a>,
    fd_array: Option<Index<'a>>,
    fd_select: Option<FdSelect<'a>>,
}

impl<'a> Cff<'a> {
    /// Parses a `CFF ` (version 1.0) table from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::CFF);
        if data.len() < 4 {
            return Err(err);
        }
        let major = u8_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let hdr_size = u8_at(data, 2).ok_or(err)? as usize;
        let off_size = u8_at(data, 3).ok_or(err)?;
        if hdr_size < 4 || hdr_size > data.len() || !(1..=4).contains(&off_size) {
            return Err(err);
        }
        let (_names, pos) = Index::parse_cff1(data, hdr_size, tags::CFF)?;
        let (top_dicts, pos) = Index::parse_cff1(data, pos, tags::CFF)?;
        let (_strings, pos) = Index::parse_cff1(data, pos, tags::CFF)?;
        let (global_subrs, _) = Index::parse_cff1(data, pos, tags::CFF)?;

        let top_bytes = top_dicts.get(0).ok_or(err)?;
        let top_dict = parse_top_dict(top_bytes, false)?;
        let cs_off = top_dict.charstrings_offset.ok_or(err)?;
        let (charstrings, _) = Index::parse_cff1(data, cs_off, tags::CFF)?;

        let mut scratch_scalars = Vec::new();
        let local_subrs = if let Some((sz, off)) = top_dict.private {
            load_local_subrs(data, sz, off, false, None, &[], &mut scratch_scalars)?.0
        } else {
            Index::empty()
        };

        let fd_array = match top_dict.fd_array_offset {
            Some(off) => Some(Index::parse_cff1(data, off, tags::CFF)?.0),
            None => None,
        };
        let fd_select = match top_dict.fd_select_offset {
            Some(off) => {
                let fd_count = fd_array.map_or(0, |a| a.count());
                Some(FdSelect::parse(data, off, charstrings.count(), fd_count, false, tags::CFF)?)
            }
            None => None,
        };
        let charset = if top_dict.is_cid {
            Charset::IsoAdobe
        } else {
            Charset::parse(data, top_dict.charset_offset.unwrap_or(0), charstrings.count())?
        };

        Ok(Self {
            data,
            top_dict,
            global_subrs,
            charstrings,
            local_subrs,
            charset,
            fd_array,
            fd_select,
        })
    }

    /// Returns the number of glyphs in the `CharStrings` INDEX.
    #[inline]
    pub const fn num_glyphs(&self) -> u32 {
        self.charstrings.count()
    }

    /// Returns `true` when the font is CID-keyed (carries a `ROS` operator).
    #[inline]
    pub const fn is_cid(&self) -> bool {
        self.top_dict.is_cid
    }

    /// Returns the explicit `FontMatrix` from the Top DICT, if present.
    #[inline]
    pub const fn font_matrix(&self) -> Option<[f32; 6]> {
        self.top_dict.font_matrix
    }

    /// Emits the cubic outline of `gid` in CFF glyph-space units into `sink`.
    #[inline]
    pub fn outline_glyph<S: OutlineSink + ?Sized>(
        &self,
        gid: GlyphId,
        sink: &mut S,
    ) -> Result<(), FontError> {
        let mut scratch = CffScratch::new();
        self.outline_with_scratch(gid, &mut scratch, &mut DynSink(sink))
    }

    #[inline(never)]
    pub(crate) fn outline_with_scratch(
        &self,
        gid: GlyphId,
        scratch: &mut CffScratch,
        sink: &mut dyn OutlineSink,
    ) -> Result<(), FontError> {
        let program = self
            .charstrings
            .get(gid.0 as u32)
            .ok_or(FontError::InvalidGlyphId)?;
        let local_subrs = self.resolve_subfont(gid, &mut scratch.scalars)?;
        self.outline_program(program, local_subrs, scratch, sink)
    }

    fn outline_with_local_subrs(
        &self,
        gid: GlyphId,
        local_subrs: Index<'a>,
        scratch: &mut CffScratch,
        sink: &mut dyn OutlineSink,
    ) -> Result<(), FontError> {
        let program = self
            .charstrings
            .get(gid.0 as u32)
            .ok_or(FontError::InvalidGlyphId)?;
        self.outline_program(program, local_subrs, scratch, sink)
    }

    #[inline(never)]
    fn outline_program(
        &self,
        program: &'a [u8],
        local_subrs: Index<'a>,
        scratch: &mut CffScratch,
        sink: &mut dyn OutlineSink,
    ) -> Result<(), FontError> {
        let ctx = CharStringCtx {
            is_cff2: false,
            global_subrs: self.global_subrs,
            local_subrs,
            vstore: None,
            coords: &[],
            vsindex: 0,
        };
        let mut ops = 0usize;
        if let Some(seac) = evaluate_dyn(program, &ctx, 0, &mut ops, false, scratch, sink)? {
            if seac.depth >= MAX_SUBR_DEPTH {
                return Err(FontError::SubroutineDepthExceeded);
            }
            if self.is_cid() {
                return Err(FontError::InvalidCharString);
            }
            let base_gid = self
                .charset
                .seac_to_gid(seac.bchar, self.num_glyphs())
                .ok_or(FontError::InvalidCharString)?;
            let accent_gid = self
                .charset
                .seac_to_gid(seac.achar, self.num_glyphs())
                .ok_or(FontError::InvalidCharString)?;
            let base_prog = self
                .charstrings
                .get(base_gid.0 as u32)
                .ok_or(FontError::InvalidCharString)?;
            let accent_prog = self
                .charstrings
                .get(accent_gid.0 as u32)
                .ok_or(FontError::InvalidCharString)?;
            let _ = evaluate_dyn(base_prog, &ctx, seac.depth + 1, &mut ops, true, scratch, sink)?;
            let mut shifted = OffsetSink { inner: sink, dx: seac.adx, dy: seac.ady };
            let _ = evaluate_dyn(accent_prog, &ctx, seac.depth + 1, &mut ops, true, scratch, &mut shifted)?;
        }
        Ok(())
    }

    fn resolve_subfont(
        &self,
        gid: GlyphId,
        scalars: &mut Vec<f32>,
    ) -> Result<Index<'a>, FontError> {
        if let (Some(fda), Some(fds)) = (self.fd_array, self.fd_select) {
            let fd_idx = fds.fd_index(gid.0 as u32).ok_or(FontError::InvalidGlyphId)?;
            return Self::resolve_fd_local_subrs(self.data, fda, fd_idx as u32, scalars);
        }
        Ok(self.local_subrs)
    }

    fn resolve_fd_local_subrs(
        data: &'a [u8],
        fda: Index<'a>,
        fd_idx: u32,
        scalars: &mut Vec<f32>,
    ) -> Result<Index<'a>, FontError> {
        let fd_bytes = fda.get(fd_idx).ok_or(FontError::InvalidTable(tags::CFF))?;
        let fd = parse_top_dict(fd_bytes, false)?;
        if let Some((sz, off)) = fd.private {
            return Ok(load_local_subrs(data, sz, off, false, None, &[], scalars)?.0);
        }
        Ok(Index::empty())
    }
}

/// Zero-copy `CFF2` (version 2) table reader with variable-font `ItemVariationStore` support.
#[derive(Clone, Copy, Debug)]
pub struct Cff2<'a> {
    data: &'a [u8],
    global_subrs: Index<'a>,
    charstrings: Index<'a>,
    fd_array: Index<'a>,
    fd_select: Option<FdSelect<'a>>,
    vstore: Option<ItemVariationStore<'a>>,
}

impl<'a> Cff2<'a> {
    /// Parses a `CFF2` (version 2.0) table from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::CFF2);
        if data.len() < 5 {
            return Err(err);
        }
        let major = u8_at(data, 0).ok_or(err)?;
        if major != 2 {
            return Err(FontError::UnsupportedFormat);
        }
        let hdr_size = u8_at(data, 2).ok_or(err)? as usize;
        let top_dict_len = u16_at(data, 3).ok_or(err)? as usize;
        if hdr_size < 5 {
            return Err(err);
        }
        let top_bytes = slice_at(data, hdr_size, top_dict_len).ok_or(err)?;
        let top_dict = parse_top_dict(top_bytes, true)?;
        let gsubr_off = hdr_size.checked_add(top_dict_len).ok_or(FontError::Overflow)?;
        let (global_subrs, _) = Index::parse_cff2(data, gsubr_off, tags::CFF2)?;

        let cs_off = top_dict.charstrings_offset.ok_or(err)?;
        let (charstrings, _) = Index::parse_cff2(data, cs_off, tags::CFF2)?;

        let fda_off = top_dict.fd_array_offset.ok_or(err)?;
        let (fd_array, _) = Index::parse_cff2(data, fda_off, tags::CFF2)?;

        let fd_select = match top_dict.fd_select_offset {
            Some(off) => Some(FdSelect::parse(
                data,
                off,
                charstrings.count(),
                fd_array.count(),
                true,
                tags::CFF2,
            )?),
            None => None,
        };

        let vstore = match top_dict.vstore_offset {
            Some(off) => {
                // CFF2 VariationStore is prefixed by a 16-bit byte length; 0xFFFF indicates >= 65535 bytes.
                let vs_len = u16_at(data, off).ok_or(err)? as usize;
                let vs_start = off.checked_add(2).ok_or(FontError::Overflow)?;
                let vs_bytes = if vs_len == 0xFFFF {
                    tail_at(data, vs_start).ok_or(err)?
                } else {
                    slice_at(data, vs_start, vs_len).ok_or(err)?
                };
                Some(ItemVariationStore::parse_with_tag(vs_bytes, tags::CFF2)?)
            }
            None => None,
        };

        Ok(Self {
            data,
            global_subrs,
            charstrings,
            fd_array,
            fd_select,
            vstore,
        })
    }

    /// Returns the number of glyphs in the `CharStrings` INDEX.
    #[inline]
    pub const fn num_glyphs(&self) -> u32 {
        self.charstrings.count()
    }

    /// Emits the varied cubic outline of `gid` at normalized `coords` into `sink`.
    #[inline]
    pub fn outline_glyph<S: OutlineSink + ?Sized>(
        &self,
        gid: GlyphId,
        coords: &[F2Dot14],
        sink: &mut S,
    ) -> Result<(), FontError> {
        let mut scratch = CffScratch::new();
        self.outline_with_scratch(gid, coords, &mut scratch, &mut DynSink(sink))
    }

    #[inline(never)]
    pub(crate) fn outline_with_scratch(
        &self,
        gid: GlyphId,
        coords: &[F2Dot14],
        scratch: &mut CffScratch,
        sink: &mut dyn OutlineSink,
    ) -> Result<(), FontError> {
        let err = FontError::InvalidTable(tags::CFF2);
        let program = self
            .charstrings
            .get(gid.0 as u32)
            .ok_or(FontError::InvalidGlyphId)?;
        let fd_idx = match self.fd_select {
            Some(fds) => fds.fd_index(gid.0 as u32).ok_or(FontError::InvalidGlyphId)?,
            None => 0,
        };
        let fd_bytes = self.fd_array.get(fd_idx as u32).ok_or(err)?;
        let fd = parse_top_dict(fd_bytes, true)?;
        let (local_subrs, priv_dict) = if let Some((sz, off)) = fd.private {
            load_local_subrs(self.data, sz, off, true, self.vstore, coords, &mut scratch.scalars)?
        } else {
            (Index::empty(), PrivateDict::default())
        };
        let ctx = CharStringCtx {
            is_cff2: true,
            global_subrs: self.global_subrs,
            local_subrs,
            vstore: self.vstore,
            coords,
            vsindex: priv_dict.vsindex,
        };
        let mut ops = 0usize;
        let _ = evaluate_dyn(program, &ctx, 0, &mut ops, false, scratch, sink)?;
        Ok(())
    }
}

struct OffsetSink<'a, S: OutlineSink + ?Sized> {
    inner: &'a mut S,
    dx: f32,
    dy: f32,
}

impl<S: OutlineSink + ?Sized> OutlineSink for OffsetSink<'_, S> {
    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        self.inner.move_to(x + self.dx, y + self.dy);
    }
    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        self.inner.line_to(x + self.dx, y + self.dy);
    }
    #[inline]
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.inner.quad_to(cx + self.dx, cy + self.dy, x + self.dx, y + self.dy);
    }
    #[inline]
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.inner.curve_to(
            c1x + self.dx,
            c1y + self.dy,
            c2x + self.dx,
            c2y + self.dy,
            x + self.dx,
            y + self.dy,
        );
    }
    #[inline]
    fn close(&mut self) {
        self.inner.close();
    }
}
fn load_local_subrs<'a>(
    data: &'a [u8],
    size: usize,
    offset: usize,
    is_cff2: bool,
    vstore: Option<ItemVariationStore<'a>>,
    coords: &[F2Dot14],
    scalars: &mut Vec<f32>,
) -> Result<(Index<'a>, PrivateDict), FontError> {
    let tag = if is_cff2 { tags::CFF2 } else { tags::CFF };
    let err = FontError::InvalidTable(tag);
    if size == 0 {
        return Ok((Index::empty(), PrivateDict::default()));
    }
    let priv_bytes = slice_at(data, offset, size).ok_or(err)?;
    let priv_dict = parse_private_dict(priv_bytes, is_cff2, vstore, coords, scalars)?;
    let subrs = match priv_dict.subrs_offset {
        Some(rel) => {
            let sub_slice = tail_at(data, offset.checked_add(rel).ok_or(FontError::Overflow)?)
                .ok_or(err)?;
            if is_cff2 {
                Index::parse_cff2(sub_slice, 0, tag)?.0
            } else {
                Index::parse_cff1(sub_slice, 0, tag)?.0
            }
        }
        None => Index::empty(),
    };
    Ok((subrs, priv_dict))
}

fn resolve_h_metrics(
    font: &FontRef<'_>,
    gid: GlyphId,
    coords: &[F2Dot14],
) -> Result<(f32, f32), FontError> {
    let hmtx = font.hmtx()?;
    let (base_adv, base_lsb) = hmtx.h_metrics(gid).ok_or(FontError::InvalidGlyphId)?;
    let varied = has_non_zero_coords(coords);
    let hvar = if varied { font.hvar()? } else { None };
    let advance = hvar.map_or(base_adv as f32, |h| base_adv as f32 + h.advance_delta(gid, coords));
    let lsb = hvar
        .and_then(|h| h.lsb_delta(gid, coords))
        .map_or(base_lsb as f32, |d| base_lsb as f32 + d);
    Ok((advance, lsb))
}

const CFF_CACHE_CAP: usize = 4;
const MAX_CACHED_FDS: usize = 256;
const CFF_SIG_FULL_MAX: usize = 4096;
const CFF_SIG_SEED_LO: u64 = 0x9E37_79B9_7F4A_7C15;
const CFF_SIG_SEED_HI: u64 = 0xBF58_476D_1CE4_E5B9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CffCacheKey {
    /// Caller-scoped immutable font-face identity paired with `O(1)` directory metadata checks.
    Face {
        id: u64,
        index: u32,
        table_offset: u32,
        table_len: u32,
        checksum: u32,
    },
    /// Full-table 128-bit digest for unkeyed `CFF ` tables up to [`CFF_SIG_FULL_MAX`] bytes.
    Digest {
        table_len: u32,
        table_offset: u32,
        checksum: u32,
        sig_lo: u64,
        sig_hi: u64,
    },
}

impl CffCacheKey {
    #[inline]
    fn new(active_font: Option<(u64, u32)>, record: TableRecord, data: &[u8]) -> Option<Self> {
        let table_len = u32::try_from(data.len()).ok()?;
        if let Some((id, index)) = active_font {
            return Some(Self::Face {
                id,
                index,
                table_offset: record.offset,
                table_len,
                checksum: record.checksum,
            });
        }
        if data.len() > CFF_SIG_FULL_MAX {
            return None;
        }
        Some(Self::Digest {
            table_len,
            table_offset: record.offset,
            checksum: record.checksum,
            sig_lo: hash_bytes_with_seed(data, CFF_SIG_SEED_LO),
            sig_hi: hash_bytes_with_seed(data, CFF_SIG_SEED_HI),
        })
    }
}

/// Validated, lifetime-free `CFF ` v1 descriptor cached on [`CffScratch`].
#[derive(Clone, Debug)]
pub(crate) struct CachedCff {
    key: CffCacheKey,
    top_dict: TopDict,
    global_subrs: IndexSpan,
    charstrings: IndexSpan,
    local_subrs: IndexSpan,
    charset: CharsetSpan,
    fd_array: Option<IndexSpan>,
    fd_select: Option<FdSelectSpan>,
    fd_subrs: Vec<IndexSpan>,
}

impl CachedCff {
    fn try_from_parsed(
        key: CffCacheKey,
        table: &[u8],
        cff: &Cff<'_>,
        scalars: &mut Vec<f32>,
    ) -> Option<Self> {
        let global_subrs = cff.global_subrs.to_span(table)?;
        let charstrings = cff.charstrings.to_span(table)?;
        let local_subrs = cff.local_subrs.to_span(table)?;
        let charset = cff.charset.to_span(table)?;
        let fd_array = match cff.fd_array {
            Some(fda) => Some(fda.to_span(table)?),
            None => None,
        };
        let fd_select = match cff.fd_select {
            Some(fds) => Some(fds.to_span(table)?),
            None => None,
        };

        let mut fd_subrs = Vec::new();
        if let (Some(fda), Some(_)) = (cff.fd_array, cff.fd_select) {
            let count = fda.count() as usize;
            if count > MAX_CACHED_FDS {
                return None;
            }
            fd_subrs.try_reserve_exact(count).ok()?;
            for fd in 0..fda.count() {
                let subrs = Cff::resolve_fd_local_subrs(table, fda, fd, scalars).ok()?;
                fd_subrs.push(subrs.to_span(table)?);
            }
        }

        Some(Self {
            key,
            top_dict: cff.top_dict,
            global_subrs,
            charstrings,
            local_subrs,
            charset,
            fd_array,
            fd_select,
            fd_subrs,
        })
    }

    fn rehydrate<'a>(&self, table: &'a [u8]) -> Option<Cff<'a>> {
        Some(Cff {
            data: table,
            top_dict: self.top_dict,
            global_subrs: self.global_subrs.rehydrate(table)?,
            charstrings: self.charstrings.rehydrate(table)?,
            local_subrs: self.local_subrs.rehydrate(table)?,
            charset: self.charset.rehydrate(table)?,
            fd_array: match self.fd_array {
                Some(span) => Some(span.rehydrate(table)?),
                None => None,
            },
            fd_select: match self.fd_select {
                Some(span) => Some(span.rehydrate(table)?),
                None => None,
            },
        })
    }

    fn cached_local_subrs<'a>(
        &self,
        cff: &Cff<'a>,
        table: &'a [u8],
        gid: GlyphId,
    ) -> Option<Index<'a>> {
        if let (Some(_), Some(fds)) = (cff.fd_array, cff.fd_select) {
            // Return `None` on out-of-range `gid` or FD mismatch so `outline_cff_from_font` runs
            // `resolve_h_metrics` first and delegates error ordering to `outline_with_scratch`.
            fds.fd_index(gid.0 as u32)
                .and_then(|fd| self.fd_subrs.get(fd as usize).copied())
                .and_then(|span| span.rehydrate(table))
        } else {
            Some(cff.local_subrs)
        }
    }

    #[inline]
    pub(crate) fn allocated_bytes(&self) -> usize {
        vec_bytes(&self.fd_subrs)
    }
}

fn lookup_cached_cff<'a>(
    scratch: &mut CffScratch,
    key: CffCacheKey,
    cff_data: &'a [u8],
    gid: GlyphId,
) -> Option<(Cff<'a>, Option<Index<'a>>)> {
    let idx = scratch.cache.iter().position(|e| e.key == key)?;
    scratch.cache[..=idx].rotate_right(1);
    let Some(cff) = scratch.cache[0].rehydrate(cff_data) else {
        scratch.cache.remove(0);
        return None;
    };
    let local_subrs = scratch.cache[0].cached_local_subrs(&cff, cff_data, gid);
    Some((cff, local_subrs))
}

fn insert_cached_cff<'a>(
    scratch: &mut CffScratch,
    key: CffCacheKey,
    cff_data: &'a [u8],
    cff: &Cff<'a>,
    gid: GlyphId,
) -> Option<Index<'a>> {
    let entry = CachedCff::try_from_parsed(key, cff_data, cff, &mut scratch.scalars)?;
    let local_subrs = entry.cached_local_subrs(cff, cff_data, gid);
    if scratch.cache.len() < CFF_CACHE_CAP {
        if scratch.cache.try_reserve(1).is_err() {
            return local_subrs;
        }
    } else {
        scratch.cache.pop();
    }
    scratch.cache.insert(0, entry);
    local_subrs
}

#[inline(never)]
pub(crate) fn outline_cff_from_font(
    font: &FontRef<'_>,
    gid: GlyphId,
    coords: &[F2Dot14],
    scratch: &mut CffScratch,
    sink: &mut dyn OutlineSink,
) -> Result<GlyphMetrics, FontError> {
    let record = font
        .table_record(tags::CFF)
        .ok_or(FontError::MissingTable(tags::CFF))?;
    let cff_data = slice_at(font.data(), record.offset as usize, record.length as usize)
        .ok_or(FontError::InvalidTable(tags::CFF))?;
    let (cff, cached_local_subrs) = match CffCacheKey::new(scratch.active_font, record, cff_data) {
        Some(key) => {
            if let Some(hit) = lookup_cached_cff(scratch, key, cff_data, gid) {
                hit
            } else {
                let cff = Cff::parse(cff_data)?;
                let cached_subrs = insert_cached_cff(scratch, key, cff_data, &cff, gid);
                (cff, cached_subrs)
            }
        }
        None => (Cff::parse(cff_data)?, None),
    };

    let (advance_width, lsb) = resolve_h_metrics(font, gid, coords)?;
    let mut bbox_sink = BboxSink::new(sink);
    match cached_local_subrs {
        Some(local_subrs) => {
            cff.outline_with_local_subrs(gid, local_subrs, scratch, &mut bbox_sink)?;
        }
        None => cff.outline_with_scratch(gid, scratch, &mut bbox_sink)?,
    }
    Ok(GlyphMetrics {
        advance_width,
        lsb,
        bbox: bbox_sink.bbox,
    })
}

#[inline(never)]
pub(crate) fn outline_cff2_from_font(
    font: &FontRef<'_>,
    gid: GlyphId,
    coords: &[F2Dot14],
    scratch: &mut CffScratch,
    sink: &mut dyn OutlineSink,
) -> Result<GlyphMetrics, FontError> {
    let cff2 = Cff2::parse(font.expect_table(tags::CFF2)?)?;
    let (advance_width, lsb) = resolve_h_metrics(font, gid, coords)?;
    let mut bbox_sink = BboxSink::new(sink);
    cff2.outline_with_scratch(gid, coords, scratch, &mut bbox_sink)?;
    Ok(GlyphMetrics {
        advance_width,
        lsb,
        bbox: bbox_sink.bbox,
    })
}