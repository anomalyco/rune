//! Zero-copy, fail-closed iterator and format views for legacy `kern` subtables.

use crate::be::{GlyphId, i16_at, slice_at, tags, tail_at, u16_at, u32_at};
use crate::error::FontError;
use crate::kern::{MAX_LEGACY_KERN_SUBTABLES, search_kern_pairs};

#[inline]
pub(crate) fn new_kern_subtables(data: &[u8], is_aat: bool, n_tables: u32) -> KernSubtables<'_> {
    KernSubtables {
        data,
        offset: if is_aat { 8 } else { 4 },
        is_aat,
        remaining: n_tables,
        yielded: 0,
        done: false,
    }
}

/// Zero-copy, fail-closed iterator returned by [`crate::Kern::subtables`].
#[derive(Clone, Debug)]
pub struct KernSubtables<'a> {
    data: &'a [u8],
    offset: usize,
    is_aat: bool,
    remaining: u32,
    yielded: u32,
    done: bool,
}

impl<'a> KernSubtables<'a> {
    fn read_next(&mut self) -> Result<KernSubtable<'a>, FontError> {
        let err = FontError::InvalidTable(tags::KERN);
        if self.yielded >= MAX_LEGACY_KERN_SUBTABLES {
            return Err(err);
        }
        let header_len = if self.is_aat { 8 } else { 6 };
        let avail = self.data.len().saturating_sub(self.offset);
        if avail < header_len {
            return Err(err);
        }
        let (sub_len, coverage, tuple_index) = if self.is_aat {
            let len = u32_at(self.data, self.offset).ok_or(err)? as usize;
            let cov = u16_at(self.data, self.offset + 4).ok_or(err)?;
            let tuple = u16_at(self.data, self.offset + 6).ok_or(err)?;
            (len, cov, tuple)
        } else {
            let raw = u16_at(self.data, self.offset + 2).ok_or(err)? as usize;
            if raw < header_len {
                return Err(err);
            }
            let len = if self.remaining == 1 && avail > u16::MAX as usize && raw == (avail & 0xFFFF)
            {
                avail
            } else {
                raw
            };
            let cov = u16_at(self.data, self.offset + 4).ok_or(err)?;
            (len, cov, 0)
        };
        if sub_len < header_len {
            return Err(err);
        }
        let sub = slice_at(self.data, self.offset, sub_len).ok_or(err)?;
        self.offset = self
            .offset
            .checked_add(sub_len)
            .ok_or(FontError::Overflow)?;
        self.remaining -= 1;
        self.yielded += 1;
        Ok(KernSubtable {
            data: sub,
            is_aat: self.is_aat,
            coverage,
            tuple_index,
        })
    }
}

impl<'a> Iterator for KernSubtables<'a> {
    type Item = Result<KernSubtable<'a>, FontError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.remaining == 0 {
            return None;
        }
        match self.read_next() {
            Ok(sub) => Some(Ok(sub)),
            Err(err) => {
                self.done = true;
                Some(Err(err))
            }
        }
    }
}

/// Zero-copy view of a single legacy OpenType or Apple AAT `kern` subtable.
#[derive(Clone, Copy, Debug)]
pub struct KernSubtable<'a> {
    data: &'a [u8],
    is_aat: bool,
    coverage: u16,
    tuple_index: u16,
}

impl<'a> KernSubtable<'a> {
    #[inline]
    const fn header_len(&self) -> usize {
        if self.is_aat { 8 } else { 6 }
    }

    /// Returns `true` when this subtable comes from an Apple AAT version 1.0 `kern` table.
    #[inline]
    pub const fn is_aat(&self) -> bool {
        self.is_aat
    }

    /// Returns `true` when the subtable carries vertical kerning values.
    #[inline]
    pub const fn is_vertical(&self) -> bool {
        if self.is_aat {
            (self.coverage & 0x8000) != 0
        } else {
            (self.coverage & 0x0001) == 0
        }
    }

    /// Returns `true` when the subtable carries horizontal kerning values.
    #[inline]
    pub const fn is_horizontal(&self) -> bool {
        !self.is_vertical()
    }

    /// Returns `true` when the subtable carries cross-stream kerning values.
    #[inline]
    pub const fn is_cross_stream(&self) -> bool {
        if self.is_aat {
            (self.coverage & 0x4000) != 0
        } else {
            (self.coverage & 0x0004) != 0
        }
    }

    /// Returns `true` when the subtable carries AAT variation kerning values.
    #[inline]
    pub const fn is_variable(&self) -> bool {
        self.is_aat && (self.coverage & 0x2000) != 0
    }

    /// Returns `true` when the subtable encodes OpenType minimum values rather than kerning.
    #[inline]
    pub const fn is_minimum(&self) -> bool {
        !self.is_aat && (self.coverage & 0x0002) != 0
    }

    /// Returns `true` when the subtable replaces accumulated OpenType kerning values.
    #[inline]
    pub const fn is_override(&self) -> bool {
        !self.is_aat && (self.coverage & 0x0008) != 0
    }

    /// Returns the subtable format identifier (`0`, `1`, `2`, or `3`).
    #[inline]
    pub const fn format(&self) -> u8 {
        if self.is_aat {
            (self.coverage & 0x00FF) as u8
        } else {
            (self.coverage >> 8) as u8
        }
    }

    /// Returns `true` when the subtable is a format 1 contextual state machine.
    #[inline]
    pub const fn is_state_machine(&self) -> bool {
        self.format() == 1
    }

    /// Returns the AAT `tupleIndex` field (`0` for OpenType version 0 subtables).
    #[inline]
    pub const fn tuple_index(&self) -> u16 {
        self.tuple_index
    }

    /// Returns the raw subtable payload following its 6-byte (OpenType) or 8-byte (AAT) header.
    #[inline]
    pub fn data(&self) -> &'a [u8] {
        &self.data[self.header_len()..]
    }

    /// Parses and returns the typed payload for this subtable's format.
    pub fn kind(&self) -> Result<KernSubtableKind<'a>, FontError> {
        match self.format() {
            0 => KernFormat0::parse(self.data()).map(KernSubtableKind::Format0),
            1 => Ok(KernSubtableKind::Format1(self.data())),
            2 => KernFormat2::parse(self.data, self.header_len()).map(KernSubtableKind::Format2),
            3 => Ok(KernSubtableKind::Format3(self.data())),
            _ => Err(FontError::UnsupportedFormat),
        }
    }
}

/// Typed `kern` subtable body returned by [`KernSubtable::kind`].
#[derive(Clone, Copy, Debug)]
pub enum KernSubtableKind<'a> {
    /// Format 0: sorted array of `(left, right, value)` kerning pairs.
    Format0(KernFormat0<'a>),
    /// Format 1: Apple AAT contextual state-machine kerning table (raw payload).
    Format1(&'a [u8]),
    /// Format 2: simple N×M class-based kerning array.
    Format2(KernFormat2<'a>),
    /// Format 3: Apple AAT compact N×M class-based kerning array (raw payload).
    Format3(&'a [u8]),
}

/// Single kerning pair stored inside a [`KernFormat0`] subtable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KernPair {
    pub left: GlyphId,
    pub right: GlyphId,
    pub value: i16,
}

/// Zero-copy view of a validated `kern` Format 0 sorted pair array.
#[derive(Clone, Copy, Debug)]
pub struct KernFormat0<'a> {
    pairs: &'a [u8],
    count: usize,
}

impl<'a> KernFormat0<'a> {
    fn parse(body: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::KERN);
        let count = u16_at(body, 0).ok_or(err)? as usize;
        let byte_len = count.checked_mul(6).ok_or(FontError::Overflow)?;
        let pairs = slice_at(body, 8, byte_len).ok_or(err)?;
        Ok(Self { pairs, count })
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Returns the `index`-th kerning pair, or `None` if out of bounds.
    pub fn get(&self, index: usize) -> Option<KernPair> {
        if index >= self.count {
            return None;
        }
        let base = index * 6;
        Some(KernPair {
            left: GlyphId(u16_at(self.pairs, base)?),
            right: GlyphId(u16_at(self.pairs, base + 2)?),
            value: i16_at(self.pairs, base + 4)?,
        })
    }

    /// Returns an iterator over all kerning pairs in table order.
    #[inline]
    pub const fn pairs(&self) -> KernFormat0Iter<'a> {
        KernFormat0Iter {
            table: *self,
            index: 0,
        }
    }

    /// Looks up the kerning adjustment in font units for `(left, right)`.
    #[inline]
    pub fn kerning(&self, left: GlyphId, right: GlyphId) -> Option<i16> {
        let needle = ((left.0 as u32) << 16) | u32::from(right.0);
        search_kern_pairs(self.pairs, self.count, needle)
    }
}

/// Iterator returned by [`KernFormat0::pairs`].
#[derive(Clone, Debug)]
pub struct KernFormat0Iter<'a> {
    table: KernFormat0<'a>,
    index: usize,
}

impl Iterator for KernFormat0Iter<'_> {
    type Item = KernPair;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let pair = self.table.get(self.index)?;
        self.index += 1;
        Some(pair)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.table.count.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for KernFormat0Iter<'_> {}

/// Zero-copy class offset table inside a [`KernFormat2`] subtable.
#[derive(Clone, Copy, Debug)]
pub struct KernClassTable<'a> {
    first_glyph: u16,
    offsets: &'a [u8],
    count: usize,
}

impl<'a> KernClassTable<'a> {
    fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::KERN);
        let first_glyph = u16_at(data, 0).ok_or(err)?;
        let count = u16_at(data, 2).ok_or(err)? as usize;
        let byte_len = count.checked_mul(2).ok_or(FontError::Overflow)?;
        let offsets = slice_at(data, 4, byte_len).ok_or(err)?;
        Ok(Self {
            first_glyph,
            offsets,
            count,
        })
    }

    #[inline]
    pub const fn first_glyph(&self) -> GlyphId {
        GlyphId(self.first_glyph)
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Returns the raw byte-offset class entry for `gid`, or `None` if outside the table range.
    #[inline]
    pub fn value(&self, gid: GlyphId) -> Option<u16> {
        let idx = usize::from(gid.0.checked_sub(self.first_glyph)?);
        if idx >= self.count {
            return None;
        }
        u16_at(self.offsets, idx * 2)
    }
}

/// Zero-copy view of a validated `kern` Format 2 two-dimensional class kerning array.
#[derive(Clone, Copy, Debug)]
pub struct KernFormat2<'a> {
    subtable: &'a [u8],
    row_width: u16,
    left_class_table: KernClassTable<'a>,
    right_class_table: KernClassTable<'a>,
    array_offset: usize,
}

impl<'a> KernFormat2<'a> {
    fn parse(subtable: &'a [u8], header_len: usize) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::KERN);
        let body = slice_at(subtable, header_len, 8).ok_or(err)?;
        let row_width = u16_at(body, 0).ok_or(err)?;
        let rw = usize::from(row_width);
        let body_end = header_len + 8;
        let left_off = u16_at(body, 2).ok_or(err)? as usize;
        let right_off = u16_at(body, 4).ok_or(err)? as usize;
        let array_offset = u16_at(body, 6).ok_or(err)? as usize;
        if rw == 0
            || (rw & 1) != 0
            || left_off < body_end
            || right_off < body_end
            || array_offset < body_end
            || array_offset >= subtable.len()
            || array_offset
                .checked_add(rw)
                .is_none_or(|end| end > subtable.len())
        {
            return Err(err);
        }
        let left_class_table = KernClassTable::parse(tail_at(subtable, left_off).ok_or(err)?)?;
        let right_class_table = KernClassTable::parse(tail_at(subtable, right_off).ok_or(err)?)?;
        for i in 0..left_class_table.count {
            let row = usize::from(u16_at(left_class_table.offsets, i * 2).ok_or(err)?);
            if row != 0
                && (row < array_offset
                    || row.checked_add(rw).is_none_or(|end| end > subtable.len()))
            {
                return Err(err);
            }
        }
        for i in 0..right_class_table.count {
            let col = usize::from(u16_at(right_class_table.offsets, i * 2).ok_or(err)?);
            if (col & 1) != 0 || col.checked_add(2).is_none_or(|end| end > rw) {
                return Err(err);
            }
        }
        Ok(Self {
            subtable,
            row_width,
            left_class_table,
            right_class_table,
            array_offset,
        })
    }

    #[inline]
    pub const fn row_width(&self) -> u16 {
        self.row_width
    }

    #[inline]
    pub const fn left_class_table(&self) -> KernClassTable<'a> {
        self.left_class_table
    }

    #[inline]
    pub const fn right_class_table(&self) -> KernClassTable<'a> {
        self.right_class_table
    }

    #[inline]
    pub const fn array_offset(&self) -> usize {
        self.array_offset
    }

    /// Returns the kerning adjustment in font units for `(left, right)`, if present and in bounds.
    pub fn kerning(&self, left: GlyphId, right: GlyphId) -> Option<i16> {
        let rw = usize::from(self.row_width);
        let left_off = usize::from(self.left_class_table.value(left)?);
        if left_off < self.array_offset
            || left_off
                .checked_add(rw)
                .is_none_or(|end| end > self.subtable.len())
        {
            return None;
        }
        let right_off = usize::from(self.right_class_table.value(right).unwrap_or(0));
        if right_off.checked_add(2).is_none_or(|end| end > rw) {
            return None;
        }
        i16_at(self.subtable, left_off.checked_add(right_off)?)
    }
}
