use crate::be::{Tag, slice_at, tail_at, u8_at, u16_at, u32_at};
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

    /// Encodes a CFF v1 `FDSelect` (format 0 or 3) as byte spans relative to `table`.
    ///
    /// Returns `None` for CFF2-only format 4 or when the backing slice lies outside `table`.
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
            Self::Format4 { .. } => None,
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

/// Table-relative byte-span descriptor for a validated CFF v1 [`FdSelect`] (format 0 or 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FdSelectSpan {
    Format0 { start: u32, len: u32 },
    Format3 { start: u32, len: u32, count: u16, sentinel: u16 },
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