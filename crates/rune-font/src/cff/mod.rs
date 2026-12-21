pub(crate) mod charstring;
mod charset;
mod dict;
mod index;

use alloc::vec::Vec;

use rune_alloc::hash_bytes_with_seed;

use crate::be::{F2Dot14, GlyphId, Tag, slice_at, tags, tail_at, u8_at, u16_at, vec_bytes};
use crate::cff::charstring::{CharStringCtx, evaluate_dyn, private_dict_has_blend};
use crate::cff::charset::{Charset, CharsetSpan};
use crate::cff::dict::{PrivateDict, TopDict, parse_private_dict, parse_top_dict};
use crate::cff::index::{
    CachedCff2, CachedCff2Fd, FdSelect, FdSelectSpan, Index, IndexSpan, span_slice, subslice_span,
};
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
        Self::parse_inner(data).map(|(cff2, _)| cff2)
    }

    fn parse_inner(data: &'a [u8]) -> Result<(Self, Option<(u32, u32)>), FontError> {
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

        let (vstore, vstore_span) = match top_dict.vstore_offset {
            Some(off) => {
                // CFF2 VariationStore is prefixed by a 16-bit byte length; 0xFFFF indicates >= 65535 bytes.
                let vs_len = u16_at(data, off).ok_or(err)? as usize;
                let vs_start = off.checked_add(2).ok_or(FontError::Overflow)?;
                let vs_bytes = if vs_len == 0xFFFF {
                    tail_at(data, vs_start).ok_or(err)?
                } else {
                    slice_at(data, vs_start, vs_len).ok_or(err)?
                };
                let store = ItemVariationStore::parse_with_tag(vs_bytes, tags::CFF2)?;
                (Some(store), subslice_span(data, vs_bytes))
            }
            None => (None, None),
        };

        let cff2 = Self { data, global_subrs, charstrings, fd_array, fd_select, vstore };
        Ok((cff2, vstore_span))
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
        self.outline_inner(gid, None, coords, &mut scratch, &mut DynSink(sink))
    }

    #[inline(never)]
    fn outline_inner(
        &self,
        gid: GlyphId,
        cached_fd: Option<CachedCff2Fd>,
        coords: &[F2Dot14],
        scratch: &mut CffScratch,
        sink: &mut dyn OutlineSink,
    ) -> Result<(), FontError> {
        let program = self.charstrings.get(gid.0 as u32).ok_or(FontError::InvalidGlyphId)?;
        let (local_subrs, vsindex) = match cached_fd
            .map(|fd| self.resolve_cached_fd(fd, coords, &mut scratch.scalars))
            .transpose()?
            .flatten()
        {
            Some(pair) => pair,
            None => self.resolve_fd(gid, coords, &mut scratch.scalars)?,
        };
        let ctx = CharStringCtx {
            is_cff2: true,
            global_subrs: self.global_subrs,
            local_subrs,
            vstore: self.vstore,
            coords,
            vsindex,
        };
        let mut ops = 0usize;
        let _ = evaluate_dyn(program, &ctx, 0, &mut ops, false, scratch, sink)?;
        Ok(())
    }

    #[inline]
    fn fd_index(&self, gid: GlyphId) -> Option<u16> {
        match self.fd_select { Some(fds) => fds.fd_index(gid.0 as u32), None => Some(0) }
    }

    fn resolve_fd(
        &self, gid: GlyphId, coords: &[F2Dot14], scalars: &mut Vec<f32>,
    ) -> Result<(Index<'a>, u16), FontError> {
        let fd_idx = self.fd_index(gid).ok_or(FontError::InvalidGlyphId)?;
        let fd_bytes = self.fd_array.get(fd_idx as u32).ok_or(FontError::InvalidTable(tags::CFF2))?;
        let Some((sz, off)) = parse_top_dict(fd_bytes, true)?.private else {
            return Ok((Index::empty(), 0));
        };
        let (s, p) = load_local_subrs(self.data, sz, off, true, self.vstore, coords, scalars)?;
        Ok((s, p.vsindex))
    }

    fn resolve_cached_fd(
        &self, fd: CachedCff2Fd, coords: &[F2Dot14], scalars: &mut Vec<f32>,
    ) -> Result<Option<(Index<'a>, u16)>, FontError> {
        if !fd.has_blend {
            return Ok(fd.local_subrs.rehydrate(self.data).map(|s| (s, fd.vsindex)));
        }
        let Some((start, len)) = fd.private else { return Ok(None) };
        let Some(priv_bytes) = span_slice(self.data, start, len) else { return Ok(None) };
        let priv_dict = parse_private_dict(priv_bytes, true, self.vstore, coords, scalars)?;
        let subrs = if priv_dict.subrs_offset == fd.subrs_rel {
            let Some(s) = fd.local_subrs.rehydrate(self.data) else { return Ok(None) };
            s
        } else if let Some(rel) = priv_dict.subrs_offset {
            parse_local_subrs_at(self.data, start as usize, rel, true)?
        } else {
            Index::empty()
        };
        Ok(Some((subrs, priv_dict.vsindex)))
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
        Some(rel) => parse_local_subrs_at(data, offset, rel, is_cff2)?,
        None => Index::empty(),
    };
    Ok((subrs, priv_dict))
}

fn parse_local_subrs_at(
    data: &[u8], off: usize, rel: usize, cff2: bool,
) -> Result<Index<'_>, FontError> {
    let tag = if cff2 { tags::CFF2 } else { tags::CFF };
    let sub = tail_at(data, off.checked_add(rel).ok_or(FontError::Overflow)?)
        .ok_or(FontError::InvalidTable(tag))?;
    let parsed = if cff2 { Index::parse_cff2(sub, 0, tag) } else { Index::parse_cff1(sub, 0, tag) };
    Ok(parsed?.0)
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
pub(crate) enum CffCacheKey {
    /// Caller-scoped immutable font-face identity paired with `O(1)` directory metadata checks.
    Face {
        id: u64,
        index: u32,
        table_offset: u32,
        table_len: u32,
        checksum: u32,
    },
    /// Full-table 128-bit digest for unkeyed `CFF`/`CFF2` tables up to [`CFF_SIG_FULL_MAX`] bytes.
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
        let fd_array = try_map_opt(cff.fd_array, |a| a.to_span(table))?;
        let fd_select = try_map_opt(cff.fd_select, |s| s.to_span(table))?;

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
            fd_array: try_map_opt(self.fd_array, |s| s.rehydrate(table))?,
            fd_select: try_map_opt(self.fd_select, |s| s.rehydrate(table))?,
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

fn build_cached_cff2(
    key: CffCacheKey, table: &[u8], (cff2, vstore_span): (&Cff2<'_>, Option<(u32, u32)>),
    coords: &[F2Dot14], scalars: &mut Vec<f32>,
) -> Option<CachedCff2> {
    if cff2.vstore.is_some() && vstore_span.is_none() { return None; }
    let global_subrs = cff2.global_subrs.to_span(table)?;
    let charstrings = cff2.charstrings.to_span(table)?;
    let fd_array = cff2.fd_array.to_span(table)?;
    let fd_select = try_map_opt(cff2.fd_select, |s| s.to_span(table))?;
    let raw = cff2.fd_array.count();
    let total = if fd_select.is_some() { raw } else { raw.min(1) };
    let count = usize::try_from(total).ok().filter(|&n| n <= MAX_CACHED_FDS)?;
    let mut fds = Vec::new();
    if count > 0 { fds.try_reserve_exact(count).ok()?; }
    for fd_idx in 0..total {
        let fd = parse_top_dict(cff2.fd_array.get(fd_idx)?, true).ok()?;
        fds.push(match fd.private {
            Some((sz, off)) if sz > 0 => {
                let priv_bytes = slice_at(table, off, sz)?;
                let (subrs, pd) =
                    load_local_subrs(table, sz, off, true, cff2.vstore, coords, scalars).ok()?;
                CachedCff2Fd {
                    private: Some(subslice_span(table, priv_bytes)?),
                    has_blend: private_dict_has_blend(priv_bytes),
                    vsindex: pd.vsindex, subrs_rel: pd.subrs_offset,
                    local_subrs: subrs.to_span(table)?,
                }
            }
            _ => CachedCff2Fd::EMPTY,
        });
    }
    Some(CachedCff2 { key, global_subrs, charstrings, fd_array, fd_select, vstore_span, fds })
}

#[inline]
fn try_map_opt<T, U>(opt: Option<T>, f: impl FnOnce(T) -> Option<U>) -> Option<Option<U>> {
    opt.map_or(Some(None), |v| f(v).map(Some))
}

fn rehydrate_cff2<'a>(entry: &CachedCff2, table: &'a [u8]) -> Option<Cff2<'a>> {
    let vstore = try_map_opt(entry.vstore_span, |(s, n)| {
        span_slice(table, s, n).and_then(|b| ItemVariationStore::parse_with_tag(b, tags::CFF2).ok())
    })?;
    Some(Cff2 {
        data: table, vstore,
        global_subrs: entry.global_subrs.rehydrate(table)?,
        charstrings: entry.charstrings.rehydrate(table)?,
        fd_array: entry.fd_array.rehydrate(table)?,
        fd_select: try_map_opt(entry.fd_select, |s| s.rehydrate(table))?,
    })
}

fn lru_lookup<T, R>(
    cache: &mut Vec<T>, key: CffCacheKey,
    key_of: impl Fn(&T) -> CffCacheKey, get: impl FnOnce(&T) -> Option<R>,
) -> Option<R> {
    let idx = cache.iter().position(|e| key_of(e) == key)?;
    cache[..=idx].rotate_right(1);
    match get(&cache[0]) { Some(hit) => Some(hit), None => { cache.remove(0); None } }
}

fn lru_push<T>(cache: &mut Vec<T>, entry: T) {
    if cache.len() < CFF_CACHE_CAP {
        if cache.try_reserve(1).is_err() { return; }
    } else { cache.pop(); }
    cache.insert(0, entry);
}

fn read_table<'a>(font: &FontRef<'a>, tag: Tag) -> Result<(TableRecord, &'a [u8]), FontError> {
    let rec = font.table_record(tag).ok_or(FontError::MissingTable(tag))?;
    let data = slice_at(font.data(), rec.offset as usize, rec.length as usize)
        .ok_or(FontError::InvalidTable(tag))?;
    Ok((rec, data))
}

#[inline(never)]
pub(crate) fn outline_cff_from_font(
    font: &FontRef<'_>,
    gid: GlyphId,
    coords: &[F2Dot14],
    scratch: &mut CffScratch,
    sink: &mut dyn OutlineSink,
) -> Result<GlyphMetrics, FontError> {
    let (record, cff_data) = read_table(font, tags::CFF)?;
    let (cff, cached_local_subrs) = match CffCacheKey::new(scratch.active_font, record, cff_data) {
        Some(key) => {
            if let Some(hit) = lru_lookup(&mut scratch.cache, key, |e| e.key, |e| {
                let cff = e.rehydrate(cff_data)?;
                Some((cff, e.cached_local_subrs(&cff, cff_data, gid)))
            }) {
                hit
            } else {
                let cff = Cff::parse(cff_data)?;
                let subrs = CachedCff::try_from_parsed(key, cff_data, &cff, &mut scratch.scalars)
                    .and_then(|entry| {
                        let s = entry.cached_local_subrs(&cff, cff_data, gid);
                        lru_push(&mut scratch.cache, entry);
                        s
                    });
                (cff, subrs)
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
    Ok(GlyphMetrics { advance_width, lsb, bbox: bbox_sink.bbox })
}

#[inline(never)]
pub(crate) fn outline_cff2_from_font(
    font: &FontRef<'_>,
    gid: GlyphId,
    coords: &[F2Dot14],
    scratch: &mut CffScratch,
    sink: &mut dyn OutlineSink,
) -> Result<GlyphMetrics, FontError> {
    let (record, cff2_data) = read_table(font, tags::CFF2)?;
    let (cff2, cached_fd) = match CffCacheKey::new(scratch.active_font, record, cff2_data) {
        Some(key) => {
            match lru_lookup(&mut scratch.cff2_cache, key, |e| e.key, |e| {
                let c = rehydrate_cff2(e, cff2_data)?;
                Some((c, c.fd_index(gid).and_then(|i| e.fds.get(i as usize).copied())))
            }) {
                Some(hit) => hit,
                None => {
                    let (c, vs) = Cff2::parse_inner(cff2_data)?;
                    let fd = build_cached_cff2(
                        key, cff2_data, (&c, vs), coords, &mut scratch.scalars,
                    )
                    .and_then(|e| {
                            let fd = c.fd_index(gid).and_then(|i| e.fds.get(i as usize).copied());
                            lru_push(&mut scratch.cff2_cache, e);
                            fd
                        });
                    (c, fd)
                }
            }
        }
        None => (Cff2::parse(cff2_data)?, None),
    };
    let (advance_width, lsb) = resolve_h_metrics(font, gid, coords)?;
    let mut bbox_sink = BboxSink::new(sink);
    cff2.outline_inner(gid, cached_fd, coords, scratch, &mut bbox_sink)?;
    Ok(GlyphMetrics { advance_width, lsb, bbox: bbox_sink.bbox })
}
