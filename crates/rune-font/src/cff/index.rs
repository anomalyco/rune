use alloc::vec::Vec;

use crate::be::{Tag, slice_at, tail_at, u8_at, u16_at, u32_at, vec_bytes};
use crate::cff::CffCacheKey;
use crate::error::FontError;

/// Zero-copy reader for a CFF (`u16` count) or CFF2 (`u32` count) INDEX table.
#[derive(Clone, Copy, Debug, Default)]
pub struct Index<'a> {
    offsets: &'a [u8],
    data: &'a [u8],
    count: u32,
    off_size: u8,
}

impl<'a> Index<'a> {
    /// Returns an empty INDEX.
    #[inline]
    pub const fn empty() -> Self {
        Self {
            offsets: &[],
            data: &[],
            count: 0,
            off_size: 1,
        }
    }

    /// Parses a CFF v1 INDEX (16-bit count) starting at `offset`, returning `(index, next_offset)`.
    pub fn parse_cff1(table: &'a [u8], offset: usize, tag: Tag) -> Result<(Self, usize), FontError> {
        let err = FontError::InvalidTable(tag);
        let count = u16_at(table, offset).ok_or(err)? as u32;
        Self::parse_body(table, offset, 2, count, tag)
    }

    /// Parses a CFF2 INDEX (32-bit count) starting at `offset`, returning `(index, next_offset)`.
    pub fn parse_cff2(table: &'a [u8], offset: usize, tag: Tag) -> Result<(Self, usize), FontError> {
        let err = FontError::InvalidTable(tag);
        let count = u32_at(table, offset).ok_or(err)?;
        Self::parse_body(table, offset, 4, count, tag)
    }

    fn parse_body(
        table: &'a [u8],
        offset: usize,
        count_bytes: usize,
        count: u32,
        tag: Tag,
    ) -> Result<(Self, usize), FontError> {
        let err = FontError::InvalidTable(tag);
        let after_count = offset.checked_add(count_bytes).ok_or(FontError::Overflow)?;
        if count == 0 {
            return Ok((Self::empty(), after_count));
        }
        let off_size = u8_at(table, after_count).ok_or(err)?;
        if !(1..=4).contains(&off_size) {
            return Err(err);
        }
        let offsets_start = after_count.checked_add(1).ok_or(FontError::Overflow)?;
        let num_offsets = (count as usize).checked_add(1).ok_or(FontError::Overflow)?;
        let offsets_len = num_offsets
            .checked_mul(off_size as usize)
            .ok_or(FontError::Overflow)?;
        let offsets = slice_at(table, offsets_start, offsets_len).ok_or(err)?;
        let data_start = offsets_start
            .checked_add(offsets_len)
            .ok_or(FontError::Overflow)?;
        let first_off = read_offset(offsets, 0, off_size).ok_or(err)?;
        if first_off != 1 {
            return Err(err);
        }
        let last_off = read_offset(offsets, count as usize, off_size).ok_or(err)?;
        if last_off < 1 {
            return Err(err);
        }
        let data_len = (last_off - 1) as usize;
        let data = slice_at(table, data_start, data_len).ok_or(err)?;
        // Validate every intermediate offset is monotonic non-decreasing and within `data`.
        let mut prev = first_off;
        for i in 1..=count as usize {
            let cur = read_offset(offsets, i, off_size).ok_or(err)?;
            if cur < prev || cur > last_off {
                return Err(err);
            }
            prev = cur;
        }
        let next = data_start.checked_add(data_len).ok_or(FontError::Overflow)?;
        Ok((
            Self {
                offsets,
                data,
                count,
                off_size,
            },
            next,
        ))
    }

    /// Returns the number of entries in the INDEX.
    #[inline]
    pub const fn count(&self) -> u32 {
        self.count
    }

    /// Returns the raw byte slice for entry `index`, or `None` if out of range or malformed.
    #[inline]
    pub fn get(&self, index: u32) -> Option<&'a [u8]> {
        if index >= self.count {
            return None;
        }
        let start = read_offset(self.offsets, index as usize, self.off_size)?;
        let end = read_offset(self.offsets, index as usize + 1, self.off_size)?;
        if start == 0 || end < start {
            return None;
        }
        self.data.get((start - 1) as usize..(end - 1) as usize)
    }

    /// Encodes this INDEX's `offsets` and `data` slices as byte spans relative to `table`.
    #[inline]
    pub(crate) fn to_span(&self, table: &[u8]) -> Option<IndexSpan> {
        if self.count == 0 {
            return Some(IndexSpan::empty());
        }
        let (offsets_start, offsets_len) = subslice_span(table, self.offsets)?;
        let (data_start, data_len) = subslice_span(table, self.data)?;
        Some(IndexSpan {
            offsets_start,
            offsets_len,
            data_start,
            data_len,
            count: self.count,
            off_size: self.off_size,
        })
    }

    /// Returns the Type 2 / CFF2 subroutine index bias defined by the CFF specification.
    #[inline]
    pub const fn subr_bias(&self) -> i32 {
        if self.count < 1240 {
            107
        } else if self.count < 33_900 {
            1131
        } else {
            32_768
        }
    }
}

#[inline]
fn read_offset(offsets: &[u8], index: usize, off_size: u8) -> Option<u32> {
    let base = index.checked_mul(off_size as usize)?;
    let bytes = slice_at(offsets, base, off_size as usize)?;
    let mut val = 0u32;
    for &b in bytes {
        val = (val << 8) | b as u32;
    }
    Some(val)
}

/// Zero-copy reader for CFF `FDSelect` (formats 0 and 3) and CFF2 `FDSelect` (format 4).
#[derive(Clone, Copy, Debug)]
pub enum FdSelect<'a> {
    /// Format 0: one `u8` FD index per glyph.
    Format0(&'a [u8]),
    /// Format 3: sorted `(first: u16, fd: u8)` ranges plus trailing `u16` sentinel.
    Format3 { ranges: &'a [u8], count: usize, sentinel: u16 },
    /// Format 4 (CFF2-only): sorted `(first: u32, fd: u16)` ranges plus trailing `u32` sentinel.
    Format4 { ranges: &'a [u8], count: usize, sentinel: u32 },
}

impl<'a> FdSelect<'a> {
    /// Parses and validates an `FDSelect` table at `offset` within `table`.
    pub fn parse(
        table: &'a [u8],
        offset: usize,
        num_glyphs: u32,
        fd_count: u32,
        is_cff2: bool,
        tag: Tag,
    ) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let data = tail_at(table, offset).ok_or(err)?;
        let format = u8_at(data, 0).ok_or(err)?;
        match format {
            0 => {
                let fds = slice_at(data, 1, num_glyphs as usize).ok_or(err)?;
                if fds.iter().any(|&fd| fd as u32 >= fd_count) {
                    return Err(err);
                }
                Ok(Self::Format0(fds))
            }
            3 => {
                let count = u16_at(data, 1).ok_or(err)? as usize;
                let ranges_len = count.checked_mul(3).ok_or(FontError::Overflow)?;
                let ranges = slice_at(data, 3, ranges_len).ok_or(err)?;
                let sentinel = u16_at(data, 3 + ranges_len).ok_or(err)?;
                if count == 0 || sentinel as u32 != num_glyphs {
                    return Err(err);
                }
                let mut prev = 0u16;
                for i in 0..count {
                    let first = u16_at(ranges, i * 3).ok_or(err)?;
                    let fd = u8_at(ranges, i * 3 + 2).ok_or(err)?;
                    if (i == 0 && first != 0)
                        || (i > 0 && first <= prev)
                        || first >= sentinel
                        || fd as u32 >= fd_count
                    {
                        return Err(err);
                    }
                    prev = first;
                }
                Ok(Self::Format3 { ranges, count, sentinel })
            }
            4 => {
                if !is_cff2 {
                    return Err(FontError::UnsupportedFormat);
                }
                let count = u32_at(data, 1).ok_or(err)? as usize;
                let ranges_len = count.checked_mul(6).ok_or(FontError::Overflow)?;
                let ranges = slice_at(data, 5, ranges_len).ok_or(err)?;
                let sentinel = u32_at(data, 5 + ranges_len).ok_or(err)?;
                if count == 0 || sentinel != num_glyphs {
                    return Err(err);
                }
                let mut prev = 0u32;
                for i in 0..count {
                    let first = u32_at(ranges, i * 6).ok_or(err)?;
                    let fd = u16_at(ranges, i * 6 + 4).ok_or(err)?;
                    if (i == 0 && first != 0)
                        || (i > 0 && first <= prev)
                        || first >= sentinel
                        || fd as u32 >= fd_count
                    {
                        return Err(err);
                    }
                    prev = first;
                }
                Ok(Self::Format4 { ranges, count, sentinel })
            }
            _ => Err(FontError::UnsupportedFormat),
        }
    }

    /// Returns the Font DICT index assigned to glyph `gid`, or `None` if out of bounds.
    pub fn fd_index(&self, gid: u32) -> Option<u16> {
        match *self {
            Self::Format0(fds) => fds.get(gid as usize).map(|&b| b as u16),
            Self::Format3 { ranges, count, sentinel } => {
                if count == 0 || gid >= sentinel as u32 {
                    return None;
                }
                let mut lo = 0usize;
                let mut hi = count;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let first = u16_at(ranges, mid * 3)? as u32;
                    if first <= gid {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                let idx = lo.checked_sub(1)?;
                u8_at(ranges, idx * 3 + 2).map(|b| b as u16)
            }
            Self::Format4 { ranges, count, sentinel } => {
                if count == 0 || gid >= sentinel {
                    return None;
                }
                let mut lo = 0usize;
                let mut hi = count;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let first = u32_at(ranges, mid * 6)?;
                    if first <= gid {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                let idx = lo.checked_sub(1)?;
                u16_at(ranges, idx * 6 + 4)
            }
        }
    }

    /// Encodes an `FDSelect` (format 0, 3, or CFF2 format 4) as byte spans relative to `table`.
    ///
    /// Returns `None` when the backing slice lies outside `table` or exceeds `u32` bounds.
    #[inline]
    pub(crate) fn to_span(&self, table: &[u8]) -> Option<FdSelectSpan> {
        match *self {
            Self::Format0(fds) => {
                let (start, len) = subslice_span(table, fds)?;
                Some(FdSelectSpan::Format0 { start, len })
            }
            Self::Format3 { ranges, count, sentinel } => {
                let (start, len) = subslice_span(table, ranges)?;
                Some(FdSelectSpan::Format3 {
                    start,
                    len,
                    count: u16::try_from(count).ok()?,
                    sentinel,
                })
            }
            Self::Format4 { ranges, count, sentinel } => {
                let (start, len) = subslice_span(table, ranges)?;
                let count = u32::try_from(count).ok()?;
                Some(FdSelectSpan::Format4 { start, len, count, sentinel })
            }
        }
    }
}

/// Table-relative byte-span descriptor for a validated [`Index`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IndexSpan {
    offsets_start: u32,
    offsets_len: u32,
    data_start: u32,
    data_len: u32,
    count: u32,
    off_size: u8,
}

impl IndexSpan {
    /// Returns a descriptor for an empty INDEX.
    #[inline]
    pub(crate) const fn empty() -> Self {
        Self {
            offsets_start: 0,
            offsets_len: 0,
            data_start: 0,
            data_len: 0,
            count: 0,
            off_size: 1,
        }
    }

    /// Rehydrates the [`Index`] from `table`, checking that both spans remain in bounds.
    ///
    /// [`Index::get`] still bounds-checks every lookup and rejects `start == 0` or `end < start`,
    /// so rehydrated access stays panic-free even if a caller mutates backing bytes between calls.
    #[inline]
    pub(crate) fn rehydrate(self, table: &[u8]) -> Option<Index<'_>> {
        if self.count == 0 {
            return Some(Index::empty());
        }
        let offsets = span_slice(table, self.offsets_start, self.offsets_len)?;
        let data = span_slice(table, self.data_start, self.data_len)?;
        Some(Index {
            offsets,
            data,
            count: self.count,
            off_size: self.off_size,
        })
    }
}

/// Table-relative byte-span descriptor for a validated [`FdSelect`] (format 0, 3, or 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FdSelectSpan {
    Format0 { start: u32, len: u32 },
    Format3 { start: u32, len: u32, count: u16, sentinel: u16 },
    Format4 { start: u32, len: u32, count: u32, sentinel: u32 },
}

impl FdSelectSpan {
    /// Rehydrates the [`FdSelect`] from `table`, checking that its slice remains in bounds.
    #[inline]
    pub(crate) fn rehydrate(self, table: &[u8]) -> Option<FdSelect<'_>> {
        match self {
            Self::Format0 { start, len } => Some(FdSelect::Format0(span_slice(table, start, len)?)),
            Self::Format3 { start, len, count, sentinel } => Some(FdSelect::Format3 {
                ranges: span_slice(table, start, len)?,
                count: count as usize,
                sentinel,
            }),
            Self::Format4 { start, len, count, sentinel } => Some(FdSelect::Format4 {
                ranges: span_slice(table, start, len)?,
                count: count as usize,
                sentinel,
            }),
        }
    }
}

/// Expresses `sub` as a checked `(start, len)` byte range inside `table`.
///
/// Empty slices map to `(0, 0)` because Rust allows them to carry a dangling non-null pointer
/// outside `table`'s address range.
#[inline]
pub(super) fn subslice_span(table: &[u8], sub: &[u8]) -> Option<(u32, u32)> {
    if sub.is_empty() {
        return Some((0, 0));
    }
    let base = table.as_ptr() as usize;
    let ptr = sub.as_ptr() as usize;
    let start = ptr.checked_sub(base)?;
    let end = start.checked_add(sub.len())?;
    if end > table.len() {
        return None;
    }
    Some((u32::try_from(start).ok()?, u32::try_from(sub.len()).ok()?))
}

#[inline]
pub(super) fn span_slice(table: &[u8], start: u32, len: u32) -> Option<&[u8]> {
    slice_at(table, start as usize, len as usize)
}

/// Validated, lifetime-free per-Font-DICT descriptor cached inside [`CachedCff2`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CachedCff2Fd {
    /// Table-relative `(start, len)` span of a non-empty `Private` DICT, if present.
    pub(super) private: Option<(u32, u32)>,
    pub(super) has_blend: bool,
    pub(super) vsindex: u16,
    pub(super) subrs_rel: Option<usize>,
    pub(super) local_subrs: IndexSpan,
}

impl CachedCff2Fd {
    pub(super) const EMPTY: Self = Self {
        private: None, has_blend: false, vsindex: 0,
        subrs_rel: None, local_subrs: IndexSpan::empty(),
    };
}

/// Validated, lifetime-free `CFF2` table descriptor cached on [`super::CffScratch`].
#[derive(Clone, Debug)]
pub(crate) struct CachedCff2 {
    pub(super) key: CffCacheKey,
    pub(super) global_subrs: IndexSpan,
    pub(super) charstrings: IndexSpan,
    pub(super) fd_array: IndexSpan,
    pub(super) fd_select: Option<FdSelectSpan>,
    pub(super) vstore_span: Option<(u32, u32)>,
    pub(super) fds: Vec<CachedCff2Fd>,
}

impl CachedCff2 {
    #[inline]
    pub(crate) fn allocated_bytes(&self) -> usize { vec_bytes(&self.fds) }
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;
    use core::mem::size_of;

    use super::{CachedCff2, CachedCff2Fd, FdSelect, FdSelectSpan};
    use crate::be::{F2Dot14, GlyphId, Tag, tags, vec_bytes};
    use crate::cff::charstring::private_dict_has_blend;
    use crate::cff::{CffScratch, outline_cff2_from_font};
    use crate::error::FontError;
    use crate::outline::{OutlineSink, Rect};
    use crate::sfnt::{FontRef, SFNT_OPENTYPE};

    struct NoopSink;

    impl OutlineSink for NoopSink {
        fn move_to(&mut self, _x: f32, _y: f32) {}
        fn line_to(&mut self, _x: f32, _y: f32) {}
        fn quad_to(&mut self, _cx: f32, _cy: f32, _x: f32, _y: f32) {}
        fn curve_to(&mut self, _c1x: f32, _c1y: f32, _c2x: f32, _c2y: f32, _x: f32, _y: f32) {}
        fn close(&mut self) {}
    }

    fn cff2_index(items: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(items.len() as u32).to_be_bytes());
        if items.is_empty() {
            return out;
        }
        out.push(4);
        let mut off = 1u32;
        out.extend_from_slice(&off.to_be_bytes());
        for item in items {
            off += item.len() as u32;
            out.extend_from_slice(&off.to_be_bytes());
        }
        for item in items {
            out.extend_from_slice(item);
        }
        out
    }

    fn dict_i32(out: &mut Vec<u8>, v: i32) {
        out.push(29);
        out.extend_from_slice(&v.to_be_bytes());
    }

    /// 1-axis IVS: regions `[0, 1, 1]` and `[0.5, 1, 1]`; data 0 -> `[r0]`, data 1 -> `[r0, r1]`.
    fn sample_ivs() -> Vec<u8> {
        let mut rl = Vec::new();
        for v in [1u16, 2] {
            rl.extend_from_slice(&v.to_be_bytes());
        }
        for v in [0i16, 16384, 16384, 8192, 16384, 16384] {
            rl.extend_from_slice(&v.to_be_bytes());
        }
        let mut sub0 = Vec::new();
        for v in [0u16, 1, 1, 0] {
            sub0.extend_from_slice(&v.to_be_bytes());
        }
        let mut sub1 = Vec::new();
        for v in [0u16, 2, 2, 0, 1] {
            sub1.extend_from_slice(&v.to_be_bytes());
        }
        let mut out = Vec::new();
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&16u32.to_be_bytes());
        out.extend_from_slice(&2u16.to_be_bytes());
        let s0 = 16 + rl.len();
        out.extend_from_slice(&(s0 as u32).to_be_bytes());
        out.extend_from_slice(&((s0 + sub0.len()) as u32).to_be_bytes());
        out.extend_from_slice(&rl);
        out.extend_from_slice(&sub0);
        out.extend_from_slice(&sub1);
        out
    }

    fn build_cff2(
        fds: &[(&[u8], &[&[u8]])],
        charstrings: &[&[u8]],
        fd_select: Option<&[u8]>,
        ivs: Option<&[u8]>,
        pad_to: usize,
    ) -> Vec<u8> {
        let gs = cff2_index(&[]);
        let cs = cff2_index(charstrings);
        let fd_count = fds.len();
        let top_len = 13 + usize::from(fd_select.is_some()) * 7 + usize::from(ivs.is_some()) * 6;
        let fda_stub = vec![[0u8; 11]; fd_count];
        let fda_refs: Vec<&[u8]> = fda_stub.iter().map(|b| b.as_slice()).collect();
        let fda_len = cff2_index(&fda_refs).len();

        let cs_off = 5 + top_len + gs.len();
        let fda_off = cs_off + cs.len();
        let mut cursor = fda_off + fda_len;
        let mut fd_dicts = Vec::with_capacity(fd_count);
        let mut priv_blobs = Vec::with_capacity(fd_count);
        for (priv_prefix, subrs) in fds {
            let mut priv_d = priv_prefix.to_vec();
            let ls = cff2_index(subrs);
            if !subrs.is_empty() {
                let rel = (priv_d.len() + 6) as i32;
                dict_i32(&mut priv_d, rel);
                priv_d.push(19);
            }
            let mut fd = Vec::with_capacity(11);
            dict_i32(&mut fd, priv_d.len() as i32);
            dict_i32(&mut fd, cursor as i32);
            fd.push(18);
            cursor += priv_d.len() + ls.len();
            fd_dicts.push(fd);
            priv_blobs.push((priv_d, ls));
        }
        let fds_off = cursor;
        if let Some(sel) = fd_select {
            cursor += sel.len();
        }
        let vs_off = cursor;

        let mut top = Vec::with_capacity(top_len);
        dict_i32(&mut top, cs_off as i32);
        top.push(17);
        dict_i32(&mut top, fda_off as i32);
        top.extend_from_slice(&[12, 36]);
        if fd_select.is_some() {
            dict_i32(&mut top, fds_off as i32);
            top.extend_from_slice(&[12, 37]);
        }
        if ivs.is_some() {
            dict_i32(&mut top, vs_off as i32);
            top.push(24);
        }
        assert_eq!(top.len(), top_len);
        let fd_dict_refs: Vec<&[u8]> = fd_dicts.iter().map(Vec::as_slice).collect();
        let fda = cff2_index(&fd_dict_refs);

        let mut out = vec![2, 0, 5];
        out.extend_from_slice(&(top.len() as u16).to_be_bytes());
        out.extend_from_slice(&top);
        out.extend_from_slice(&gs);
        out.extend_from_slice(&cs);
        out.extend_from_slice(&fda);
        for (priv_d, ls) in &priv_blobs {
            out.extend_from_slice(priv_d);
            out.extend_from_slice(ls);
        }
        if let Some(sel) = fd_select {
            out.extend_from_slice(sel);
        }
        if let Some(vs) = ivs {
            out.extend_from_slice(&(vs.len() as u16).to_be_bytes());
            out.extend_from_slice(vs);
        }
        if out.len() < pad_to {
            out.resize(pad_to, 0);
        }
        out
    }

    fn wrap_cff2_sfnt(cff2: Vec<u8>, num_glyphs: u16) -> Vec<u8> {
        let mut hhea = vec![0u8; 36];
        hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
        let mut maxp = Vec::with_capacity(6);
        maxp.extend_from_slice(&0x0000_5000u32.to_be_bytes());
        maxp.extend_from_slice(&num_glyphs.to_be_bytes());
        let mut hmtx = Vec::with_capacity(num_glyphs as usize * 4);
        for _ in 0..num_glyphs {
            hmtx.extend_from_slice(&500u16.to_be_bytes());
            hmtx.extend_from_slice(&0i16.to_be_bytes());
        }
        let mut tables: Vec<(Tag, Vec<u8>)> = vec![
            (tags::CFF2, cff2),
            (tags::HHEA, hhea),
            (tags::HMTX, hmtx),
            (tags::MAXP, maxp),
        ];
        tables.sort_unstable_by_key(|(t, _)| t.to_u32());
        let mut out = Vec::new();
        out.extend_from_slice(&SFNT_OPENTYPE.to_be_bytes());
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        let mut off = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            out.extend_from_slice(&tag.to_bytes());
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(off as u32).to_be_bytes());
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            off += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    fn fd_select_format4(ranges: &[(u32, u16)], sentinel: u32) -> Vec<u8> {
        let mut out = vec![4u8];
        out.extend_from_slice(&(ranges.len() as u32).to_be_bytes());
        for &(first, fd) in ranges {
            out.extend_from_slice(&first.to_be_bytes());
            out.extend_from_slice(&fd.to_be_bytes());
        }
        out.extend_from_slice(&sentinel.to_be_bytes());
        out
    }

    #[test]
    fn fd_select_span_format4_round_trip_and_bounds() {
        let mut table = vec![0xAA; 4];
        table.extend_from_slice(&fd_select_format4(&[(0, 2), (100, 0), (70_000, 512)], 70_005));
        assert_eq!(
            FdSelect::parse(&table, 4, 70_005, 600, false, tags::CFF).unwrap_err(),
            FontError::UnsupportedFormat
        );
        let parsed = FdSelect::parse(&table, 4, 70_005, 600, true, tags::CFF2).unwrap();
        let span = parsed.to_span(&table).unwrap();
        assert_eq!(span, FdSelectSpan::Format4 { start: 9, len: 18, count: 3, sentinel: 70_005 });
        let rehydrated = span.rehydrate(&table).unwrap();
        for (gid, want) in [
            (0, Some(2)), (99, Some(2)), (100, Some(0)), (69_999, Some(0)),
            (70_000, Some(512)), (70_004, Some(512)), (70_005, None), (u32::MAX, None),
        ] {
            assert_eq!(parsed.fd_index(gid), want);
            assert_eq!(rehydrated.fd_index(gid), want);
        }
        assert_eq!(parsed.to_span(&table[..26]), None);
        assert!(span.rehydrate(&table[..26]).is_none());
        assert!(span.rehydrate(&[]).is_none());
        let separate = table.clone();
        assert_eq!(parsed.to_span(&separate), None);
    }

    #[test]
    fn private_dict_has_blend_distinguishes_op23_from_payload_bytes() {
        assert!(!private_dict_has_blend(&[]));
        assert!(!private_dict_has_blend(&[139, 22, 145, 19]));
        assert!(!private_dict_has_blend(&[12, 23]));
        assert!(!private_dict_has_blend(&[28, 0, 23, 29, 0, 0, 0, 23, 247, 23, 254, 23]));
        assert!(!private_dict_has_blend(&[30, 0x17, 0x23, 0x1F]));
        assert!(private_dict_has_blend(&[139, 22, 139, 140, 140, 23, 20]));
        assert!(private_dict_has_blend(&[30, 0xF7, 23]));
        for bad in [&[31u8][..], &[255], &[12], &[28, 0], &[30, 0x17]] {
            assert!(private_dict_has_blend(bad));
        }
    }

    #[test]
    fn cff2_cache_allocated_bytes_clone_blend_and_lru_eviction() {
        let call_subr0 = [139u8, 22, 32, 10];
        let s15 = [154u8, 6]; // hlineto(15)
        let s45 = [184u8, 6]; // hlineto(45)
        let g_blend = [139u8, 149, 159, 140, 16, 22]; // 0 + 10*s0 + 20*s1 hmoveto
        let fdsel = fd_select_format4(&[(0, 0), (1, 1)], 3);
        let ivs = sample_ivs();
        let sfnt = wrap_cff2_sfnt(
            build_cff2(
                &[(&[139, 22], &[&s15]), (&[140, 22], &[&s45])],
                &[&call_subr0, &call_subr0, &g_blend],
                Some(&fdsel),
                Some(&ivs),
                0,
            ),
            3,
        );
        let font = FontRef::from_data(&sfnt).unwrap();
        let mut scratch = CffScratch::new();
        assert_eq!(scratch.allocated_bytes(), 0);
        let mut sink = NoopSink;

        let m0 = outline_cff2_from_font(&font, GlyphId(0), &[], &mut scratch, &mut sink).unwrap();
        let m1 = outline_cff2_from_font(&font, GlyphId(1), &[], &mut scratch, &mut sink).unwrap();
        let m2 = outline_cff2_from_font(
            &font, GlyphId(2), &[F2Dot14::ONE], &mut scratch, &mut sink,
        )
        .unwrap();
        assert_eq!(m0.bbox, Some(Rect { x_min: 0.0, y_min: 0.0, x_max: 15.0, y_max: 0.0 }));
        assert_eq!(m1.bbox, Some(Rect { x_min: 0.0, y_min: 0.0, x_max: 45.0, y_max: 0.0 }));
        assert_eq!(m2.bbox, Some(Rect { x_min: 30.0, y_min: 0.0, x_max: 30.0, y_max: 0.0 }));
        assert_eq!(scratch.cff2_cache.len(), 1);
        assert!(scratch.cache.is_empty());
        assert!(!scratch.cff2_cache[0].fds[0].has_blend);
        assert_eq!(scratch.cff2_cache[0].fds[1].vsindex, 1);

        let expected_bytes = vec_bytes(&scratch.stack)
            + vec_bytes(&scratch.scalars)
            + vec_bytes(&scratch.cff2_cache)
            + scratch.cff2_cache.iter().map(|e| vec_bytes(&e.fds)).sum::<usize>();
        assert_eq!(scratch.allocated_bytes(), expected_bytes);
        let min_cache = size_of::<CachedCff2>() + 2 * size_of::<CachedCff2Fd>();
        assert!(expected_bytes >= min_cache);

        // Clone preserves cached entries but clears active_font.
        scratch.active_font = Some((7, 2));
        let cloned = scratch.clone();
        assert_eq!(cloned.active_font, None);
        assert_eq!(cloned.cff2_cache.len(), 1);
        assert!(cloned.allocated_bytes() >= min_cache);
        scratch.active_font = None;

        // 4-slot LRU eviction: promote face 0 before inserting face 4 so face 1 is evicted.
        let mut lru = CffScratch::new();
        let faces: Vec<Vec<u8>> = (0..5u8)
            .map(|i| {
                let sub = [149 + i, 6];
                wrap_cff2_sfnt(build_cff2(&[(&[], &[&sub])], &[&call_subr0], None, None, 0), 1)
            })
            .collect();
        let mut keys = Vec::new();
        for (i, data) in faces.iter().enumerate().take(4) {
            let f = FontRef::from_data(data).unwrap();
            let m = outline_cff2_from_font(&f, GlyphId(0), &[], &mut lru, &mut sink).unwrap();
            let want = Some(Rect { x_min: 0.0, y_min: 0.0, x_max: 10.0 + i as f32, y_max: 0.0 });
            assert_eq!(m.bbox, want);
            keys.push(lru.cff2_cache[0].key);
        }
        assert_eq!(lru.cff2_cache.len(), 4);
        let f0 = FontRef::from_data(&faces[0]).unwrap();
        let m0_hit = outline_cff2_from_font(&f0, GlyphId(0), &[], &mut lru, &mut sink).unwrap();
        assert_eq!(m0_hit.bbox, Some(Rect { x_min: 0.0, y_min: 0.0, x_max: 10.0, y_max: 0.0 }));
        let f4 = FontRef::from_data(&faces[4]).unwrap();
        let m4 = outline_cff2_from_font(&f4, GlyphId(0), &[], &mut lru, &mut sink).unwrap();
        assert_eq!(m4.bbox, Some(Rect { x_min: 0.0, y_min: 0.0, x_max: 14.0, y_max: 0.0 }));
        let got_keys: Vec<_> = lru.cff2_cache.iter().map(|e| e.key).collect();
        assert_eq!(got_keys.len(), 4);
        assert_ne!(got_keys[0], keys[1]);
        assert_eq!(got_keys, [got_keys[0], keys[0], keys[3], keys[2]]);

        // Private DICT blend (op 23) re-parses at current coords so BCD overflow is rejected.
        let s27 = [166u8, 6];
        let blend_priv = [30u8, 0x1B, 0x30, 0x8F, 30, 0x1B, 0x30, 0x8F, 140, 23, 20];
        let blend_sfnt = wrap_cff2_sfnt(
            build_cff2(&[(&blend_priv, &[&s27])], &[&call_subr0], None, Some(&ivs), 0),
            1,
        );
        let bf = FontRef::from_data(&blend_sfnt).unwrap();
        let mut bs = CffScratch::new();
        let ok0 = outline_cff2_from_font(&bf, GlyphId(0), &[], &mut bs, &mut sink).unwrap();
        let r27 = Some(Rect { x_min: 0.0, y_min: 0.0, x_max: 27.0, y_max: 0.0 });
        assert_eq!(ok0.bbox, r27);
        assert_eq!(bs.cff2_cache.len(), 1);
        assert!(bs.cff2_cache[0].fds[0].has_blend);
        let ok_half = outline_cff2_from_font(
            &bf, GlyphId(0), &[F2Dot14::from_f32(0.5)], &mut bs, &mut sink,
        )
        .unwrap();
        assert_eq!(ok_half.bbox, r27);
        assert_eq!(
            outline_cff2_from_font(&bf, GlyphId(0), &[F2Dot14::ONE], &mut bs, &mut sink)
                .unwrap_err(),
            FontError::InvalidTable(tags::CFF2)
        );

        // Invalid CFF2 parse never inserts into cff2_cache; oversized unkeyed tables bypass cache.
        let bad_sfnt = wrap_cff2_sfnt(vec![2, 0, 5, 0, 1], 1);
        let mut bad_s = CffScratch::new();
        assert_eq!(
            outline_cff2_from_font(
                &FontRef::from_data(&bad_sfnt).unwrap(), GlyphId(0), &[], &mut bad_s, &mut sink,
            )
            .unwrap_err(),
            FontError::InvalidTable(tags::CFF2)
        );
        assert!(bad_s.cff2_cache.is_empty());

        let big_sfnt = wrap_cff2_sfnt(
            build_cff2(&[(&[], &[&s15])], &[&call_subr0], None, None, 4097),
            1,
        );
        let big = FontRef::from_data(&big_sfnt).unwrap();
        let mut big_s = CffScratch::new();
        let r15 = Some(Rect { x_min: 0.0, y_min: 0.0, x_max: 15.0, y_max: 0.0 });
        let m_big = outline_cff2_from_font(&big, GlyphId(0), &[], &mut big_s, &mut sink).unwrap();
        assert_eq!(m_big.bbox, r15);
        assert!(big_s.cff2_cache.is_empty());
        big_s.active_font = Some((9, 0));
        let m_key = outline_cff2_from_font(&big, GlyphId(0), &[], &mut big_s, &mut sink).unwrap();
        assert_eq!(m_key.bbox, r15);
        assert_eq!(big_s.cff2_cache.len(), 1);
    }
}
