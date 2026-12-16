//! Zero-copy validated big-endian arrays, offset arrays, and lookup subtable iterators.

use core::fmt;
use core::marker::PhantomData;

use crate::be::{Cursor, GlyphId, Tag, slice_at, tail_at, u16_at, u32_at};
use crate::error::FontError;

use super::{AuditSubtable, SequenceLookupRecord};

/// Validated zero-copy array of big-endian `u16` values.
#[derive(Clone, Copy, Debug)]
pub struct U16Array<'a> {
    data: &'a [u8],
    count: usize,
}

impl<'a> U16Array<'a> {
    pub(super) const fn new(data: &'a [u8], count: usize) -> Self {
        Self { data, count }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<u16> {
        (index < self.count)
            .then(|| u16_at(self.data, index * 2))
            .flatten()
    }

    #[inline]
    pub fn first(&self) -> Option<u16> {
        self.get(0)
    }

    #[inline]
    pub const fn iter(&self) -> U16Iter<'a> {
        U16Iter { arr: *self, idx: 0 }
    }
}

/// Iterator over a [`U16Array`].
#[derive(Clone, Debug)]
pub struct U16Iter<'a> {
    arr: U16Array<'a>,
    idx: usize,
}

impl Iterator for U16Iter<'_> {
    type Item = u16;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let v = self.arr.get(self.idx)?;
        self.idx += 1;
        Some(v)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.arr.count.saturating_sub(self.idx);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for U16Iter<'_> {}

/// Validated zero-copy array of big-endian 16-bit [`GlyphId`] values.
#[derive(Clone, Copy, Debug)]
pub struct GlyphArray<'a> {
    inner: U16Array<'a>,
}

impl<'a> GlyphArray<'a> {
    pub(super) const fn new(data: &'a [u8], count: usize) -> Self {
        Self {
            inner: U16Array::new(data, count),
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.inner.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<GlyphId> {
        self.inner.get(index).map(GlyphId)
    }

    #[inline]
    pub fn first(&self) -> Option<GlyphId> {
        self.get(0)
    }

    #[inline]
    pub const fn iter(&self) -> GlyphIter<'a> {
        GlyphIter { arr: *self, idx: 0 }
    }
}

/// Iterator over a [`GlyphArray`].
#[derive(Clone, Debug)]
pub struct GlyphIter<'a> {
    arr: GlyphArray<'a>,
    idx: usize,
}

impl Iterator for GlyphIter<'_> {
    type Item = GlyphId;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let v = self.arr.get(self.idx)?;
        self.idx += 1;
        Some(v)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.arr.len().saturating_sub(self.idx);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for GlyphIter<'_> {}

/// Validated zero-copy array of [`SequenceLookupRecord`] entries.
#[derive(Clone, Copy, Debug)]
pub struct SeqLookupArray<'a> {
    data: &'a [u8],
    count: usize,
}

impl<'a> SeqLookupArray<'a> {
    pub(super) const fn new(data: &'a [u8], count: usize) -> Self {
        Self { data, count }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<SequenceLookupRecord> {
        if index >= self.count {
            return None;
        }
        let base = index * 4;
        Some(SequenceLookupRecord {
            sequence_index: u16_at(self.data, base)?,
            lookup_list_index: u16_at(self.data, base + 2)?,
        })
    }

    #[inline]
    pub const fn iter(&self) -> SeqLookupIter<'a> {
        SeqLookupIter { arr: *self, idx: 0 }
    }
}

/// Iterator over a [`SeqLookupArray`].
#[derive(Clone, Debug)]
pub struct SeqLookupIter<'a> {
    arr: SeqLookupArray<'a>,
    idx: usize,
}

impl Iterator for SeqLookupIter<'_> {
    type Item = SequenceLookupRecord;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let v = self.arr.get(self.idx)?;
        self.idx += 1;
        Some(v)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.arr.count.saturating_sub(self.idx);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for SeqLookupIter<'_> {}

/// Validated array of non-nullable 16-bit offsets into `parent`, resolving elements lazily as `T`.
pub struct Offset16Array<'a, T> {
    parent: &'a [u8],
    offsets: &'a [u8],
    count: usize,
    tag: Tag,
    marker: PhantomData<fn() -> T>,
}

impl<T> Clone for Offset16Array<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Offset16Array<'_, T> {}

impl<T> fmt::Debug for Offset16Array<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Offset16Array")
            .field("count", &self.count)
            .field("tag", &self.tag)
            .finish()
    }
}

impl<'a, T> Offset16Array<'a, T> {
    pub(super) const fn new(parent: &'a [u8], offsets: &'a [u8], count: usize, tag: Tag) -> Self {
        Self {
            parent,
            offsets,
            count,
            tag,
            marker: PhantomData,
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }
}

impl<'a, T: AuditSubtable<'a>> Offset16Array<'a, T> {
    /// Resolves and parses the `index`-th subtable, failing closed on null or out-of-bounds offset.
    pub fn get(&self, index: usize) -> Result<T, FontError> {
        let err = FontError::InvalidTable(self.tag);
        if index >= self.count {
            return Err(err);
        }
        let off = u16_at(self.offsets, index * 2).ok_or(err)?;
        T::parse_subtable(req_subtable(self.parent, off, self.tag)?, self.tag)
    }

    #[inline]
    pub const fn iter(&self) -> Offset16Iter<'a, T> {
        Offset16Iter { arr: *self, idx: 0 }
    }
}

/// Iterator over an [`Offset16Array`].
pub struct Offset16Iter<'a, T> {
    arr: Offset16Array<'a, T>,
    idx: usize,
}

impl<T> Clone for Offset16Iter<'_, T> {
    fn clone(&self) -> Self {
        Self {
            arr: self.arr,
            idx: self.idx,
        }
    }
}

impl<'a, T: AuditSubtable<'a>> Iterator for Offset16Iter<'a, T> {
    type Item = Result<T, FontError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.idx >= self.arr.count {
            return None;
        }
        let item = self.arr.get(self.idx);
        self.idx += 1;
        Some(item)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.arr.count.saturating_sub(self.idx);
        (rem, Some(rem))
    }
}

impl<'a, T: AuditSubtable<'a>> ExactSizeIterator for Offset16Iter<'a, T> {}

/// Validated array of nullable 16-bit offsets into `parent` (`0` resolves to `Ok(None)`).
pub struct OptOffset16Array<'a, T> {
    inner: Offset16Array<'a, T>,
}

impl<T> Clone for OptOffset16Array<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for OptOffset16Array<'_, T> {}

impl<T> fmt::Debug for OptOffset16Array<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OptOffset16Array")
            .field("count", &self.inner.count)
            .field("tag", &self.inner.tag)
            .finish()
    }
}

impl<'a, T> OptOffset16Array<'a, T> {
    pub(super) const fn new(parent: &'a [u8], offsets: &'a [u8], count: usize, tag: Tag) -> Self {
        Self {
            inner: Offset16Array::new(parent, offsets, count, tag),
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.inner.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.inner.count == 0
    }
}

impl<'a, T: AuditSubtable<'a>> OptOffset16Array<'a, T> {
    /// Returns `Ok(None)` when `index` is out of range or its offset is `0`, `Ok(Some(v))` when
    /// present and valid, or `Err` when the non-zero offset or target subtable is malformed.
    pub fn get(&self, index: usize) -> Result<Option<T>, FontError> {
        if index >= self.inner.count {
            return Ok(None);
        }
        let err = FontError::InvalidTable(self.inner.tag);
        let off = u16_at(self.inner.offsets, index * 2).ok_or(err)?;
        if off == 0 {
            return Ok(None);
        }
        let slice = req_subtable(self.inner.parent, off, self.inner.tag)?;
        T::parse_subtable(slice, self.inner.tag).map(Some)
    }

    #[inline]
    pub const fn iter(&self) -> OptOffset16Iter<'a, T> {
        OptOffset16Iter { arr: *self, idx: 0 }
    }
}

/// Iterator over an [`OptOffset16Array`].
pub struct OptOffset16Iter<'a, T> {
    arr: OptOffset16Array<'a, T>,
    idx: usize,
}

impl<T> Clone for OptOffset16Iter<'_, T> {
    fn clone(&self) -> Self {
        Self {
            arr: self.arr,
            idx: self.idx,
        }
    }
}

impl<'a, T: AuditSubtable<'a>> Iterator for OptOffset16Iter<'a, T> {
    type Item = Result<Option<T>, FontError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.idx >= self.arr.inner.count {
            return None;
        }
        let item = self.arr.get(self.idx);
        self.idx += 1;
        Some(item)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.arr.inner.count.saturating_sub(self.idx);
        (rem, Some(rem))
    }
}

impl<'a, T: AuditSubtable<'a>> ExactSizeIterator for OptOffset16Iter<'a, T> {}

#[derive(Clone, Copy, Debug)]
pub(super) struct RawSubtables<'a> {
    lookup: &'a [u8],
    count: usize,
    is_extension: bool,
    tag: Tag,
}

impl<'a> RawSubtables<'a> {
    pub(super) const fn new(lookup: &'a [u8], count: usize, is_extension: bool, tag: Tag) -> Self {
        Self {
            lookup,
            count,
            is_extension,
            tag,
        }
    }

    fn get(&self, index: usize) -> Result<&'a [u8], FontError> {
        let err = FontError::InvalidTable(self.tag);
        if index >= self.count {
            return Err(err);
        }
        let off = u16_at(self.lookup, 6 + index * 2).ok_or(err)?;
        let raw = req_subtable(self.lookup, off, self.tag)?;
        if self.is_extension {
            let inner_off = u32_at(raw, 4).ok_or(err)?;
            req_subtable_u32(raw, inner_off, self.tag)
        } else {
            Ok(raw)
        }
    }
}

/// Zero-copy typed view over the subtables of a single `GSUB` or `GPOS` lookup (with any
/// `Extension` wrapper already unwrapped).
pub struct Subtables<'a, T> {
    raw: RawSubtables<'a>,
    marker: PhantomData<fn() -> T>,
}

impl<T> Clone for Subtables<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Subtables<'_, T> {}

impl<T> fmt::Debug for Subtables<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subtables")
            .field("count", &self.raw.count)
            .field("tag", &self.raw.tag)
            .finish()
    }
}

impl<'a, T> Subtables<'a, T> {
    pub(super) const fn new(raw: RawSubtables<'a>) -> Self {
        Self {
            raw,
            marker: PhantomData,
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.raw.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.raw.count == 0
    }
}

impl<'a, T: AuditSubtable<'a>> Subtables<'a, T> {
    pub fn get(&self, index: usize) -> Result<T, FontError> {
        T::parse_subtable(self.raw.get(index)?, self.raw.tag)
    }

    #[inline]
    pub const fn iter(&self) -> SubtableIter<'a, T> {
        SubtableIter {
            subs: *self,
            idx: 0,
        }
    }
}

/// Iterator over [`Subtables`].
pub struct SubtableIter<'a, T> {
    subs: Subtables<'a, T>,
    idx: usize,
}

impl<T> Clone for SubtableIter<'_, T> {
    fn clone(&self) -> Self {
        Self {
            subs: self.subs,
            idx: self.idx,
        }
    }
}

impl<'a, T: AuditSubtable<'a>> Iterator for SubtableIter<'a, T> {
    type Item = Result<T, FontError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.idx >= self.subs.raw.count {
            return None;
        }
        let item = self.subs.get(self.idx);
        self.idx += 1;
        Some(item)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.subs.raw.count.saturating_sub(self.idx);
        (rem, Some(rem))
    }
}

impl<'a, T: AuditSubtable<'a>> ExactSizeIterator for SubtableIter<'a, T> {}

#[inline]
pub(super) fn req_subtable(parent: &[u8], offset: u16, tag: Tag) -> Result<&[u8], FontError> {
    let err = FontError::InvalidTable(tag);
    let off = usize::from(offset);
    if off == 0 || off >= parent.len() {
        return Err(err);
    }
    tail_at(parent, off).ok_or(err)
}

#[inline]
pub(super) fn req_subtable_u32(parent: &[u8], offset: u32, tag: Tag) -> Result<&[u8], FontError> {
    let err = FontError::InvalidTable(tag);
    if offset == 0 {
        return Err(err);
    }
    let off = usize::try_from(offset).map_err(|_| FontError::Overflow)?;
    if off >= parent.len() {
        return Err(err);
    }
    tail_at(parent, off).ok_or(err)
}

#[inline]
pub(super) fn u16_array_at(
    data: &[u8],
    offset: usize,
    count: u16,
    tag: Tag,
) -> Result<&[u8], FontError> {
    let n = usize::from(count);
    let len = n.checked_mul(2).ok_or(FontError::Overflow)?;
    slice_at(data, offset, len).ok_or(FontError::InvalidTable(tag))
}

#[inline]
pub(super) fn read_u16_array<'a>(
    cur: &mut Cursor<'a>,
    count: u16,
    tag: Tag,
) -> Result<U16Array<'a>, FontError> {
    let n = usize::from(count);
    let len = n.checked_mul(2).ok_or(FontError::Overflow)?;
    let bytes = cur
        .read_bytes(len)
        .map_err(|_| FontError::InvalidTable(tag))?;
    Ok(U16Array::new(bytes, n))
}

#[inline]
pub(super) fn read_glyph_array<'a>(
    cur: &mut Cursor<'a>,
    count: u16,
    tag: Tag,
) -> Result<GlyphArray<'a>, FontError> {
    let u = read_u16_array(cur, count, tag)?;
    Ok(GlyphArray::new(u.data, u.count))
}

#[inline]
pub(super) fn read_seq_lookup_array<'a>(
    cur: &mut Cursor<'a>,
    count: u16,
    tag: Tag,
) -> Result<SeqLookupArray<'a>, FontError> {
    let n = usize::from(count);
    let len = n.checked_mul(4).ok_or(FontError::Overflow)?;
    let bytes = cur
        .read_bytes(len)
        .map_err(|_| FontError::InvalidTable(tag))?;
    Ok(SeqLookupArray::new(bytes, n))
}

#[inline]
pub(super) fn read_offset16_array<'a, T>(
    parent: &'a [u8],
    cur: &mut Cursor<'a>,
    count: u16,
    tag: Tag,
) -> Result<Offset16Array<'a, T>, FontError> {
    let n = usize::from(count);
    let len = n.checked_mul(2).ok_or(FontError::Overflow)?;
    let bytes = cur
        .read_bytes(len)
        .map_err(|_| FontError::InvalidTable(tag))?;
    Ok(Offset16Array::new(parent, bytes, n, tag))
}
