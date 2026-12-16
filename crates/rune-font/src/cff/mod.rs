pub(crate) mod charstring;
mod charset;
mod dict;
mod index;

use alloc::vec::Vec;

use crate::be::{F2Dot14, GlyphId, slice_at, tags, tail_at, u8_at, u16_at};
use crate::cff::charstring::{CharStringCtx, evaluate};
use crate::cff::charset::Charset;
use crate::cff::dict::{PrivateDict, TopDict, parse_private_dict, parse_top_dict};
use crate::cff::index::{FdSelect, Index};
use crate::error::FontError;
use crate::hvar::ItemVariationStore;
use crate::outline::{BboxSink, GlyphMetrics, OutlineSink};
use crate::sfnt::FontRef;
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
    pub fn outline_glyph<S: OutlineSink + ?Sized>(
        &self,
        gid: GlyphId,
        sink: &mut S,
    ) -> Result<(), FontError> {
        let mut scratch = CffScratch::new();
        self.outline_with_scratch(gid, &mut scratch, sink)
    }

    pub(crate) fn outline_with_scratch<S: OutlineSink + ?Sized>(
        &self,
        gid: GlyphId,
        scratch: &mut CffScratch,
        sink: &mut S,
    ) -> Result<(), FontError> {
        let program = self
            .charstrings
            .get(gid.0 as u32)
            .ok_or(FontError::InvalidGlyphId)?;
        let (local_subrs, _priv_dict) = self.resolve_subfont(gid, &mut scratch.scalars)?;
        let ctx = CharStringCtx {
            is_cff2: false,
            global_subrs: self.global_subrs,
            local_subrs,
            vstore: None,
            coords: &[],
            vsindex: 0,
        };
        let mut ops = 0usize;
        if let Some(seac) = evaluate(program, &ctx, 0, &mut ops, false, scratch, sink)? {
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
            let _ = evaluate(base_prog, &ctx, seac.depth + 1, &mut ops, true, scratch, sink)?;
            let mut shifted = OffsetSink { inner: sink, dx: seac.adx, dy: seac.ady };
            let _ = evaluate(accent_prog, &ctx, seac.depth + 1, &mut ops, true, scratch, &mut shifted)?;
        }
        Ok(())
    }

    fn resolve_subfont(
        &self,
        gid: GlyphId,
        scalars: &mut Vec<f32>,
    ) -> Result<(Index<'a>, PrivateDict), FontError> {
        if let (Some(fda), Some(fds)) = (self.fd_array, self.fd_select) {
            let err = FontError::InvalidTable(tags::CFF);
            let fd_idx = fds.fd_index(gid.0 as u32).ok_or(FontError::InvalidGlyphId)?;
            let fd_bytes = fda.get(fd_idx as u32).ok_or(err)?;
            let fd = parse_top_dict(fd_bytes, false)?;
            if let Some((sz, off)) = fd.private {
                return load_local_subrs(self.data, sz, off, false, None, &[], scalars);
            }
            return Ok((Index::empty(), PrivateDict::default()));
        }
        Ok((self.local_subrs, PrivateDict::default()))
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
    pub fn outline_glyph<S: OutlineSink + ?Sized>(
        &self,
        gid: GlyphId,
        coords: &[F2Dot14],
        sink: &mut S,
    ) -> Result<(), FontError> {
        let mut scratch = CffScratch::new();
        self.outline_with_scratch(gid, coords, &mut scratch, sink)
    }

    pub(crate) fn outline_with_scratch<S: OutlineSink + ?Sized>(
        &self,
        gid: GlyphId,
        coords: &[F2Dot14],
        scratch: &mut CffScratch,
        sink: &mut S,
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
        let _ = evaluate(program, &ctx, 0, &mut ops, false, scratch, sink)?;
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

pub(crate) fn outline_cff_from_font<S: OutlineSink + ?Sized>(
    font: &FontRef<'_>,
    gid: GlyphId,
    coords: &[F2Dot14],
    scratch: &mut CffScratch,
    sink: &mut S,
) -> Result<GlyphMetrics, FontError> {
    let cff = Cff::parse(font.expect_table(tags::CFF)?)?;
    let (advance_width, lsb) = resolve_h_metrics(font, gid, coords)?;
    let mut bbox_sink = BboxSink::new(sink);
    cff.outline_with_scratch(gid, scratch, &mut bbox_sink)?;
    Ok(GlyphMetrics {
        advance_width,
        lsb,
        bbox: bbox_sink.bbox,
    })
}

pub(crate) fn outline_cff2_from_font<S: OutlineSink + ?Sized>(
    font: &FontRef<'_>,
    gid: GlyphId,
    coords: &[F2Dot14],
    scratch: &mut CffScratch,
    sink: &mut S,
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