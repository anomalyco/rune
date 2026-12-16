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
        let last_off = read_offset(offsets, count as usize, off_size).ok_or(err)?;
        if last_off == 0 {
            return Err(err);
        }
        let data_len = (last_off - 1) as usize;
        let data = slice_at(table, data_start, data_len).ok_or(err)?;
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
    /// Format 4 (CFF2): sorted `(first: u32, fd: u16)` ranges plus trailing `u32` sentinel.
    Format4 { ranges: &'a [u8], count: usize, sentinel: u32 },
}

impl<'a> FdSelect<'a> {
    /// Parses an `FDSelect` table at `offset` within `table`.
    pub fn parse(table: &'a [u8], offset: usize, num_glyphs: u32, tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let data = tail_at(table, offset).ok_or(err)?;
        let format = u8_at(data, 0).ok_or(err)?;
        match format {
            0 => {
                let fds = slice_at(data, 1, num_glyphs as usize).ok_or(err)?;
                Ok(Self::Format0(fds))
            }
            3 => {
                let count = u16_at(data, 1).ok_or(err)? as usize;
                let ranges_len = count.checked_mul(3).ok_or(FontError::Overflow)?;
                let ranges = slice_at(data, 3, ranges_len).ok_or(err)?;
                let sentinel = u16_at(data, 3 + ranges_len).ok_or(err)?;
                Ok(Self::Format3 { ranges, count, sentinel })
            }
            4 => {
                let count = u32_at(data, 1).ok_or(err)? as usize;
                let ranges_len = count.checked_mul(6).ok_or(FontError::Overflow)?;
                let ranges = slice_at(data, 5, ranges_len).ok_or(err)?;
                let sentinel = u32_at(data, 5 + ranges_len).ok_or(err)?;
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
}