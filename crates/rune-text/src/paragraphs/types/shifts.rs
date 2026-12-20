//! Piecewise-constant lazy suffix shifts (`ShiftTable`) and resolved coordinate queries over
//! [`ParagraphLayout`].

use std::ops::Deref;

use super::*;

/// Maximum number of piecewise-constant shift spans retained in a [`ShiftTable`] before
/// materializing shifts into `Vec<Paragraph>` (without reading `p.layout`).
pub(in crate::paragraphs) const MAX_SHIFT_SPANS: usize = 64;

/// Coordinate ceiling (`2^22`) below which `f32` ULP is at most `0.25`, keeping `q.y + q.height`
/// monotonic across paragraphs with `height >= 1.0` so `partition_point` cannot skip a waiting
/// record.
pub(in crate::paragraphs) const SAFE_F32_MONO_LIMIT: f32 = 4_194_304.0;

/// Additive coordinate shift applied to a paragraph's raw byte offsets, `y`, and `line_offset`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::paragraphs) struct ShiftDelta {
    pub(in crate::paragraphs) d_byte: i32,
    pub(in crate::paragraphs) d_y: i32,
    pub(in crate::paragraphs) d_line: i32,
}

impl ShiftDelta {
    pub(in crate::paragraphs) const ZERO: Self = Self { d_byte: 0, d_y: 0, d_line: 0 };

    #[inline]
    pub(in crate::paragraphs) const fn is_zero(self) -> bool {
        self.d_byte == 0 && self.d_y == 0 && self.d_line == 0
    }

    #[inline]
    pub(in crate::paragraphs) const fn checked_add(self, rhs: Self) -> Option<Self> {
        let (Some(d_byte), Some(d_y), Some(d_line)) = (
            self.d_byte.checked_add(rhs.d_byte),
            self.d_y.checked_add(rhs.d_y),
            self.d_line.checked_add(rhs.d_line),
        ) else {
            return None;
        };
        Some(Self { d_byte, d_y, d_line })
    }
}

/// One piecewise-constant cumulative coordinate shift starting at paragraph index `from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::paragraphs) struct ShiftSpan {
    pub(in crate::paragraphs) from: u32,
    pub(in crate::paragraphs) d_byte: i32,
    pub(in crate::paragraphs) d_y: i32,
    pub(in crate::paragraphs) d_line: i32,
}

const _: () = assert!(std::mem::size_of::<ShiftSpan>() == 16);

impl ShiftSpan {
    #[inline]
    pub(in crate::paragraphs) const fn new(from: u32, d: ShiftDelta) -> Self {
        Self { from, d_byte: d.d_byte, d_y: d.d_y, d_line: d.d_line }
    }

    #[inline]
    pub(in crate::paragraphs) const fn delta(self) -> ShiftDelta {
        ShiftDelta { d_byte: self.d_byte, d_y: self.d_y, d_line: self.d_line }
    }
}

/// Compact piecewise-constant coordinate shift table owned by [`Keyed`].
///
/// `Empty` and `One` allocate nothing on the heap; `Many` shares an immutable `Rc<[ShiftSpan]>`
/// slice so CoW `ParagraphLayout` snapshots stay O(1) to clone and strictly immutable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::paragraphs) enum ShiftTable {
    #[default]
    Empty,
    One(ShiftSpan),
    Many(Rc<[ShiftSpan]>),
}

/// Monotonic forward cursor over a [`ShiftTable`]'s sorted spans.
#[derive(Clone, Copy)]
pub(in crate::paragraphs) struct ShiftCursor<'a> {
    spans: &'a [ShiftSpan],
    next_idx: usize,
    cur: ShiftDelta,
}

impl<'a> ShiftCursor<'a> {
    #[inline]
    pub(in crate::paragraphs) const fn empty() -> Self {
        Self { spans: &[], next_idx: 0, cur: ShiftDelta::ZERO }
    }

    #[inline]
    fn from_slice(spans: &'a [ShiftSpan], start_idx: usize) -> Self {
        if spans.is_empty() {
            return Self::empty();
        }
        let next_idx = spans.partition_point(|s| (s.from as usize) <= start_idx);
        let cur = if next_idx == 0 { ShiftDelta::ZERO } else { spans[next_idx - 1].delta() };
        Self { spans, next_idx, cur }
    }

    #[inline]
    pub(in crate::paragraphs) fn delta_at(&mut self, idx: usize) -> ShiftDelta {
        debug_assert!(self.next_idx == 0 || (self.spans[self.next_idx - 1].from as usize) <= idx);
        while self.next_idx < self.spans.len() && (self.spans[self.next_idx].from as usize) <= idx {
            self.cur = self.spans[self.next_idx].delta();
            self.next_idx += 1;
        }
        self.cur
    }
}

#[inline]
fn delta_at_slice(spans: &[ShiftSpan], idx: usize) -> ShiftDelta {
    if spans.is_empty() {
        return ShiftDelta::ZERO;
    }
    let k = spans.partition_point(|s| (s.from as usize) <= idx);
    if k == 0 { ShiftDelta::ZERO } else { spans[k - 1].delta() }
}

impl ShiftTable {
    #[inline]
    pub(in crate::paragraphs) const fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    #[inline]
    fn as_slice(&self) -> &[ShiftSpan] {
        match self {
            Self::Empty => &[],
            Self::One(s) => std::slice::from_ref(s),
            Self::Many(spans) => spans,
        }
    }

    #[inline]
    pub(in crate::paragraphs) fn delta_at(&self, idx: usize) -> ShiftDelta {
        match self {
            Self::Empty => ShiftDelta::ZERO,
            Self::One(s) => if idx >= s.from as usize { s.delta() } else { ShiftDelta::ZERO },
            Self::Many(spans) => delta_at_slice(spans, idx),
        }
    }

    #[inline]
    pub(in crate::paragraphs) fn cursor_at(&self, start_idx: usize) -> ShiftCursor<'_> {
        ShiftCursor::from_slice(self.as_slice(), start_idx)
    }

    /// Segment-aware `O(log K + log P)` partition point over `paragraphs` for any monotonic
    /// predicate `pred(paragraph, shift_delta)`.
    #[inline]
    pub(in crate::paragraphs) fn partition_point(
        &self,
        paragraphs: &[Paragraph],
        mut pred: impl FnMut(&Paragraph, ShiftDelta) -> bool,
    ) -> usize {
        self.partition_point_dyn(paragraphs, &mut pred)
    }

    #[inline(never)]
    fn partition_point_dyn(
        &self,
        paragraphs: &[Paragraph],
        pred: &mut dyn FnMut(&Paragraph, ShiftDelta) -> bool,
    ) -> usize {
        let n = paragraphs.len();
        if n == 0 {
            return 0;
        }
        match self {
            Self::Empty => paragraphs.partition_point(|p| pred(p, ShiftDelta::ZERO)),
            Self::One(s) => {
                let split = (s.from as usize).min(n);
                if split == 0 {
                    let d = s.delta();
                    paragraphs.partition_point(|p| pred(p, d))
                } else if split == n {
                    paragraphs.partition_point(|p| pred(p, ShiftDelta::ZERO))
                } else if pred(&paragraphs[split - 1], ShiftDelta::ZERO) {
                    let d = s.delta();
                    split + paragraphs[split..].partition_point(|p| pred(p, d))
                } else {
                    paragraphs[..split].partition_point(|p| pred(p, ShiftDelta::ZERO))
                }
            }
            Self::Many(spans) => {
                if spans.is_empty() {
                    return paragraphs.partition_point(|p| pred(p, ShiftDelta::ZERO));
                }
                let first_from = (spans[0].from as usize).min(n);
                if first_from > 0 && !pred(&paragraphs[first_from - 1], ShiftDelta::ZERO) {
                    return paragraphs[..first_from].partition_point(|p| pred(p, ShiftDelta::ZERO));
                }
                let (mut lo, mut hi) = (0usize, spans.len());
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let seg_start = (spans[mid].from as usize).min(n);
                    let seg_end = spans.get(mid + 1).map_or(n, |nx| (nx.from as usize).min(n));
                    if seg_start >= n {
                        hi = mid;
                    } else if seg_start >= seg_end || pred(&paragraphs[seg_end - 1], spans[mid].delta()) {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                if lo >= spans.len() {
                    return n;
                }
                let seg_start = (spans[lo].from as usize).min(n);
                if seg_start >= n {
                    return n;
                }
                let seg_end = spans.get(lo + 1).map_or(n, |nx| (nx.from as usize).min(n));
                let d = spans[lo].delta();
                seg_start + paragraphs[seg_start..seg_end].partition_point(|p| pred(p, d))
            }
        }
    }

    /// Updates this shift table after replacing `head_len..tail_start` of an `old_para_len`-long
    /// table with `dirty_len` newly built (already-resolved) paragraphs and shifting the surviving
    /// suffix `tail_start..old_para_len` by `add`.
    ///
    /// Returns `None` when any shifted index/delta overflows or the coalesced table exceeds
    /// [`MAX_SHIFT_SPANS`], signaling the caller to materialize shifts without reading `p.layout`.
    pub(in crate::paragraphs) fn try_splice(
        &self,
        old_para_len: usize,
        head_len: usize,
        tail_start: usize,
        dirty_len: usize,
        add: ShiftDelta,
    ) -> Option<Self> {
        debug_assert!(head_len <= tail_start && tail_start <= old_para_len);
        let tail_count = old_para_len - tail_start;
        let tail_new_start = head_len.checked_add(dirty_len)?;
        let _new_para_len = tail_new_start.checked_add(tail_count)?;

        // O(1) zero-allocation fast paths for `Empty` and in-place `One` (including `One -> Empty`
        // cancellation on insert + backspace).
        match self {
            Self::Empty => {
                if tail_count == 0 || add.is_zero() {
                    return Some(Self::Empty);
                }
                return Some(Self::One(ShiftSpan::new(u32::try_from(tail_new_start).ok()?, add)));
            }
            Self::One(s) if (s.from as usize) >= head_len && (s.from as usize) <= tail_start => {
                if tail_count == 0 {
                    return Some(Self::Empty);
                }
                let next = s.delta().checked_add(add)?;
                if next.is_zero() {
                    return Some(Self::Empty);
                }
                return Some(Self::One(ShiftSpan::new(u32::try_from(tail_new_start).ok()?, next)));
            }
            _ => {}
        }

        let mut buf = [ShiftSpan::new(0, ShiftDelta::ZERO); MAX_SHIFT_SPANS + 3];
        let mut len = 0usize;
        let mut push = |from: usize, delta: ShiftDelta| -> Option<()> {
            let from_u32 = u32::try_from(from).ok()?;
            if len == 0 {
                if delta.is_zero() {
                    return Some(());
                }
            } else {
                let prev = buf[len - 1];
                if prev.from == from_u32 {
                    if len == 1 && delta.is_zero() {
                        len = 0;
                    } else if len >= 2 && buf[len - 2].delta() == delta {
                        len -= 1;
                    } else {
                        buf[len - 1] = ShiftSpan::new(from_u32, delta);
                    }
                    return Some(());
                }
                if prev.delta() == delta {
                    return Some(());
                }
            }
            if len >= buf.len() {
                return None;
            }
            buf[len] = ShiftSpan::new(from_u32, delta);
            len += 1;
            Some(())
        };

        let spans = self.as_slice();
        for &s in spans {
            if (s.from as usize) < head_len {
                push(s.from as usize, s.delta())?;
            } else {
                break;
            }
        }
        if dirty_len > 0 {
            push(head_len, ShiftDelta::ZERO)?;
        }
        if tail_count > 0 {
            let shifted_base = self.delta_at(tail_start).checked_add(add)?;
            push(tail_new_start, shifted_base)?;
            let first_after = spans.partition_point(|s| (s.from as usize) <= tail_start);
            for &s in &spans[first_after..] {
                let old_from = s.from as usize;
                if old_from >= old_para_len {
                    break;
                }
                let new_from = tail_new_start.checked_add(old_from - tail_start)?;
                push(new_from, s.delta().checked_add(add)?)?;
            }
        }
        if len > MAX_SHIFT_SPANS {
            return None;
        }
        Some(match len {
            0 => Self::Empty,
            1 => Self::One(buf[0]),
            _ => Self::Many(Rc::from(&buf[..len])),
        })
    }

    /// Splices `self` in place when within [`MAX_SHIFT_SPANS`], otherwise materializes all
    /// pending shifts directly into `paragraphs` (without reading `p.layout`) and resets `self` to
    /// [`Self::Empty`].
    pub(in crate::paragraphs) fn splice_or_materialize(
        &mut self,
        paragraphs: &mut [Paragraph],
        old_para_len: usize,
        head_len: usize,
        tail_start: usize,
        dirty_len: usize,
        add: ShiftDelta,
    ) {
        if let Some(next) = self.try_splice(old_para_len, head_len, tail_start, dirty_len, add) {
            *self = next;
            return;
        }
        materialize_prefix(&mut paragraphs[..head_len], self);
        let tail_new_start = head_len + dirty_len;
        let mut tail_cur = self.cursor_at(tail_start);
        for (i, p) in paragraphs[tail_new_start..].iter_mut().enumerate() {
            p.apply_shift_with_add(tail_cur.delta_at(tail_start + i), add);
        }
        *self = Self::Empty;
    }
}

/// Applies `shifts` directly to `prefix` (`0..prefix.len()`) without touching `p.layout`.
pub(in crate::paragraphs) fn materialize_prefix(prefix: &mut [Paragraph], shifts: &ShiftTable) {
    if shifts.is_empty() || prefix.is_empty() {
        return;
    }
    let first_from = shifts.as_slice().first().map_or(prefix.len(), |s| s.from as usize);
    if first_from >= prefix.len() {
        return;
    }
    let mut cur = shifts.cursor_at(first_from);
    for (off, p) in prefix[first_from..].iter_mut().enumerate() {
        p.apply_shift(cur.delta_at(first_from + off));
    }
}

impl Paragraph {
    #[inline]
    pub(in crate::paragraphs::types) fn start_u32_shifted(&self, sh: ShiftDelta) -> u32 {
        if sh.d_byte == 0 {
            self.raw_start
        } else {
            let v = i64::from(self.raw_start) + i64::from(sh.d_byte);
            debug_assert!(v >= 0 && v <= i64::from(u32::MAX));
            v.clamp(0, i64::from(u32::MAX)) as u32
        }
    }

    #[inline]
    pub(in crate::paragraphs::types) fn end_u32_shifted(&self, sh: ShiftDelta) -> u32 {
        if sh.d_byte == 0 {
            self.raw_end
        } else {
            let v = i64::from(self.raw_end) + i64::from(sh.d_byte);
            debug_assert!(v >= 0 && v <= i64::from(u32::MAX));
            v.clamp(0, i64::from(u32::MAX)) as u32
        }
    }

    #[inline] pub(in crate::paragraphs) fn start_shifted(&self, sh: ShiftDelta) -> usize { self.start_u32_shifted(sh) as usize }
    #[inline] pub(in crate::paragraphs) fn end_shifted(&self, sh: ShiftDelta) -> usize { self.end_u32_shifted(sh) as usize }
    #[inline] pub(in crate::paragraphs) fn byte_range_shifted(&self, sh: ShiftDelta) -> (usize, usize) { (self.start_shifted(sh), self.end_shifted(sh)) }

    /// Resolves `raw_y` under `sh`, returning `self.raw_y` verbatim when `sh.d_y == 0` so `-0.0`
    /// and fractional `f32` bit patterns stay 0-ULP identical.
    #[inline]
    pub(in crate::paragraphs) fn y_shifted(&self, sh: ShiftDelta) -> f32 {
        if sh.d_y == 0 { self.raw_y } else { (f64::from(self.raw_y) + f64::from(sh.d_y)) as f32 }
    }

    #[inline]
    fn line_offset_shifted(&self, sh: ShiftDelta) -> u32 {
        if sh.d_line == 0 {
            self.raw_line_offset
        } else {
            let v = i64::from(self.raw_line_offset) + i64::from(sh.d_line);
            debug_assert!(v >= 0 && v <= i64::from(u32::MAX));
            v.clamp(0, i64::from(u32::MAX)) as u32
        }
    }

    #[inline]
    pub(in crate::paragraphs) fn resolved_coords(&self, sh: ShiftDelta) -> (usize, usize, f32, u32) {
        (self.start_shifted(sh), self.end_shifted(sh), self.y_shifted(sh), self.line_offset_shifted(sh))
    }

    #[inline]
    fn apply_shift(&mut self, sh: ShiftDelta) {
        if sh.is_zero() {
            return;
        }
        if sh.d_byte != 0 {
            self.raw_start = self.start_u32_shifted(sh);
            self.raw_end = self.end_u32_shifted(sh);
        }
        if sh.d_y != 0 {
            self.raw_y = self.y_shifted(sh);
        }
        if sh.d_line != 0 {
            self.raw_line_offset = self.line_offset_shifted(sh);
        }
    }

    #[inline]
    pub(in crate::paragraphs) fn apply_shift_with_add(&mut self, old_sh: ShiftDelta, add: ShiftDelta) {
        let d_byte = i64::from(old_sh.d_byte) + i64::from(add.d_byte);
        let d_y = i64::from(old_sh.d_y) + i64::from(add.d_y);
        let d_line = i64::from(old_sh.d_line) + i64::from(add.d_line);
        if d_byte != 0 {
            self.raw_start = (i64::from(self.raw_start) + d_byte).clamp(0, i64::from(u32::MAX)) as u32;
            self.raw_end = (i64::from(self.raw_end) + d_byte).clamp(0, i64::from(u32::MAX)) as u32;
        }
        if d_y != 0 {
            self.raw_y = (f64::from(self.raw_y) + d_y as f64) as f32;
        }
        if d_line != 0 {
            self.raw_line_offset = (i64::from(self.raw_line_offset) + d_line).clamp(0, i64::from(u32::MAX)) as u32;
        }
    }

    #[inline]
    pub(in crate::paragraphs) fn apply_byte_shift_and_get(&mut self, d_byte: i32) -> (usize, usize) {
        if d_byte != 0 {
            let sh = ShiftDelta { d_byte, d_y: 0, d_line: 0 };
            self.raw_start = self.start_u32_shifted(sh);
            self.raw_end = self.end_u32_shifted(sh);
        }
        (self.raw_start as usize, self.raw_end as usize)
    }
}

/// Borrowed view of a [`Paragraph`] with its [`ParagraphLayout`] lazy suffix shifts resolved.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct ResolvedParagraph<'a> {
    pub raw: &'a Paragraph,
    pub index: usize,
    pub start: u32,
    pub end: u32,
    pub y: f32,
    pub line_offset: u32,
}

impl<'a> ResolvedParagraph<'a> {
    #[inline]
    pub(in crate::paragraphs::types) fn from_raw(index: usize, raw: &'a Paragraph, sh: ShiftDelta) -> Self {
        Self {
            raw,
            index,
            start: raw.start_u32_shifted(sh),
            end: raw.end_u32_shifted(sh),
            y: raw.y_shifted(sh),
            line_offset: raw.line_offset_shifted(sh),
        }
    }

    #[inline] pub const fn start_byte(&self) -> usize { self.start as usize }
    #[inline] pub const fn end_byte(&self) -> usize { self.end as usize }
}

impl Deref for ResolvedParagraph<'_> {
    type Target = Paragraph;
    #[inline] fn deref(&self) -> &Paragraph { self.raw }
}

/// Monotonic iterator yielding [`ResolvedParagraph`] values across a range of a [`ParagraphLayout`].
#[doc(hidden)]
pub struct ResolvedParagraphs<'a> {
    base: usize,
    iter: std::iter::Enumerate<std::slice::Iter<'a, Paragraph>>,
    cursor: ShiftCursor<'a>,
}

impl<'a> Iterator for ResolvedParagraphs<'a> {
    type Item = ResolvedParagraph<'a>;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let (off, p) = self.iter.next()?;
        let idx = self.base + off;
        Some(ResolvedParagraph::from_raw(idx, p, self.cursor.delta_at(idx)))
    }
    #[inline] fn size_hint(&self) -> (usize, Option<usize>) { self.iter.size_hint() }
}

impl ExactSizeIterator for ResolvedParagraphs<'_> {
    #[inline] fn len(&self) -> usize { self.iter.len() }
}

impl ParagraphLayout {
    #[inline] fn shifts_slice(&self) -> &[ShiftSpan] { self.keyed.as_ref().map_or(&[], |k| k.shifts.as_slice()) }
    #[inline] pub(in crate::paragraphs) fn shift_at(&self, index: usize) -> ShiftDelta { self.keyed.as_ref().map_or(ShiftDelta::ZERO, |k| k.shifts.delta_at(index)) }
    #[inline] pub(in crate::paragraphs) fn shift_cursor_at(&self, start_idx: usize) -> ShiftCursor<'_> { ShiftCursor::from_slice(self.shifts_slice(), start_idx) }
    #[cfg(test)] #[inline] pub(in crate::paragraphs) fn shift_span_count(&self) -> usize { self.shifts_slice().len() }

    #[inline]
    fn partition_point_shifted(&self, pred: impl FnMut(&Paragraph, ShiftDelta) -> bool) -> usize {
        match self.keyed.as_ref() {
            Some(k) => k.shifts.partition_point(&self.paragraphs, pred),
            None => ShiftTable::Empty.partition_point(&self.paragraphs, pred),
        }
    }

    /// Materializes any pending [`ShiftTable`] deltas directly into `self.paragraphs` and resets
    /// `keyed.shifts` to [`ShiftTable::Empty`].
    pub(in crate::paragraphs) fn materialize_shifts(&mut self) {
        let Some(k) = self.keyed.as_mut() else { return };
        if k.shifts.is_empty() { return; }
        let shifts = std::mem::take(&mut k.shifts);
        materialize_prefix(Rc::make_mut(&mut self.paragraphs).as_mut_slice(), &shifts);
    }

    /// Resolved view of paragraph `index`, applying any pending lazy suffix shift.
    #[doc(hidden)]
    #[inline]
    pub fn paragraph(&self, index: usize) -> Option<ResolvedParagraph<'_>> {
        let raw = self.paragraphs.get(index)?;
        Some(ResolvedParagraph::from_raw(index, raw, self.shift_at(index)))
    }

    /// Resolved start byte of paragraph `index`, or `None` if `index >= self.paragraphs.len()`.
    #[doc(hidden)]
    #[inline]
    pub fn paragraph_start_byte(&self, index: usize) -> Option<usize> {
        Some(self.paragraphs.get(index)?.start_shifted(self.shift_at(index)))
    }

    /// Resolved [`Piece`] for paragraph `index`.
    #[doc(hidden)]
    #[inline]
    pub fn piece_of(&self, index: usize) -> Piece<'_> {
        Piece::of_paragraph_shifted(index, &self.paragraphs[index], self.shift_at(index), self.disjoint_spans, self.nowrap_rtl_width())
    }

    /// Monotonic iterator over every paragraph with resolved coordinates.
    #[doc(hidden)]
    #[inline]
    pub fn resolved_paragraphs(&self) -> ResolvedParagraphs<'_> {
        self.resolved_paragraphs_range(0..self.paragraphs.len())
    }

    /// Monotonic iterator over `range` of paragraphs with resolved coordinates.
    #[doc(hidden)]
    #[inline]
    pub fn resolved_paragraphs_range(&self, range: std::ops::Range<usize>) -> ResolvedParagraphs<'_> {
        let end = range.end.min(self.paragraphs.len());
        let start = range.start.min(end);
        ResolvedParagraphs { base: start, iter: self.paragraphs[start..end].iter().enumerate(), cursor: self.shift_cursor_at(start) }
    }

    /// Total visual line count across all paragraphs in this layout.
    #[inline]
    pub(in crate::paragraphs) fn total_visual_lines(&self) -> usize {
        let Some(last_idx) = self.paragraphs.len().checked_sub(1) else { return 0 };
        let last = self.paragraph(last_idx).expect("last_idx < len");
        (last.line_offset as usize).saturating_add(flow::para_visual_lines(last.raw))
    }

    /// Exact `u64` visual line count for overflow-free 32-bit shift guards.
    #[inline]
    pub(in crate::paragraphs) fn total_visual_lines_u64(&self) -> u64 {
        let Some(last_idx) = self.paragraphs.len().checked_sub(1) else { return 0 };
        let last = self.paragraph(last_idx).expect("last_idx < len");
        u64::from(last.line_offset).saturating_add(flow::para_visual_lines(last.raw) as u64)
    }

    /// 0-based visual line index where paragraph `index` begins within this document.
    #[doc(hidden)]
    #[inline]
    pub fn paragraph_line_offset(&self, index: usize) -> usize {
        match self.paragraph(index) {
            Some(q) => q.line_offset as usize,
            None => self.total_visual_lines(),
        }
    }

    #[doc(hidden)] #[inline] pub fn partition_point_bottom_lt(&self, y: f32) -> usize { self.partition_point_shifted(|q, sh| q.y_shifted(sh) + q.height < y) }
    #[inline] pub(in crate::paragraphs) fn partition_point_bottom_le(&self, y: f32) -> usize { self.partition_point_shifted(|q, sh| q.y_shifted(sh) + q.height <= y) }
    #[doc(hidden)] #[inline] pub fn partition_point_y_le(&self, y: f32) -> usize { self.partition_point_shifted(|q, sh| q.y_shifted(sh) <= y) }
    #[doc(hidden)] #[inline] pub fn partition_point_line_offset_le(&self, line_idx: usize) -> usize { self.partition_point_shifted(|q, sh| (q.line_offset_shifted(sh) as usize) <= line_idx) }
    #[inline] pub(in crate::paragraphs) fn partition_point_start_byte_le(&self, byte: usize) -> usize { self.partition_point_shifted(|q, sh| q.start_shifted(sh) <= byte) }
    #[inline] pub(in crate::paragraphs) fn partition_point_start_byte_lt(&self, byte: usize) -> usize { self.partition_point_shifted(|q, sh| q.start_shifted(sh) < byte) }
    #[inline] pub(in crate::paragraphs) fn partition_point_end_byte_lt(&self, byte: usize) -> usize { self.partition_point_shifted(|q, sh| q.end_shifted(sh) < byte) }
    #[inline] pub(in crate::paragraphs) fn partition_point_line_span_lo(&self, start: usize) -> usize { self.partition_point_shifted(|q, sh| { let end = q.end_shifted(sh); end < start || (end == start && !q.is_blank()) }) }

    /// Paragraph owning content byte `at` (clamped to the last paragraph when past the end).
    pub(crate) fn piece_at(&self, at: usize) -> Piece<'_> {
        let k = self.partition_point_end_byte_lt(at).min(self.paragraphs.len() - 1);
        self.piece_of(k)
    }

    /// Paragraphs whose byte range or trailing newline intersects `a..b`.
    pub(crate) fn paragraph_window(&self, a: usize, b: usize) -> impl Iterator<Item = Piece<'_>> {
        let from = self.partition_point_end_byte_lt(a);
        let mut cursor = self.shift_cursor_at(from);
        let (disjoint, nowrap_w) = (self.disjoint_spans, self.nowrap_rtl_width());
        self.paragraphs[from..]
            .iter()
            .enumerate()
            .map(move |(i, q)| (from + i, q, cursor.delta_at(from + i)))
            .take_while(move |(_, q, sh)| q.start_shifted(*sh) < b)
            .map(move |(k, q, sh)| Piece::of_paragraph_shifted(k, q, sh, disjoint, nowrap_w))
    }

    /// Whether `self` has any unshaped paragraph overlapping the inclusive vertical band
    /// `[top, bottom]`, preserving the `SAFE_F32_MONO_LIMIT` non-monotonicity guard.
    #[doc(hidden)]
    #[inline]
    pub fn has_waiting_in_rows(&self, top: f32, bottom: f32) -> bool {
        if !self.waiting() || top.is_nan() || bottom.is_nan() {
            return false;
        }
        let Some(first) = self.paragraph(0) else {
            return false;
        };
        let last_y_abs = self.paragraphs.len().checked_sub(1).and_then(|i| self.paragraph(i)).map_or(0.0, |l| l.y.abs());
        let from = if first.y + first.height >= top
            || self.height >= SAFE_F32_MONO_LIMIT
            || top.abs() >= SAFE_F32_MONO_LIMIT
            || last_y_abs >= SAFE_F32_MONO_LIMIT
        {
            0
        } else {
            let mut from = self.partition_point_bottom_lt(top);
            while from > 0 {
                let prev = self.paragraph(from - 1).expect("from - 1 < len");
                if prev.height < 1.0 || prev.y + prev.height >= top { from -= 1; } else { break; }
            }
            from
        };
        let mut cursor = self.shift_cursor_at(from);
        for (off, q) in self.paragraphs[from..].iter().enumerate() {
            let qy = q.y_shifted(cursor.delta_at(from + off));
            if qy > bottom {
                break;
            }
            if !q.is_shaped() && qy + q.height >= top {
                return true;
            }
        }
        false
    }
}

/// Inclusive vertical band `[top, bottom]` matching `has_waiting_in_reach` /
/// [`ParagraphLayout::has_waiting_in_rows`] so deferred fill never disagrees on `f32` rounding.
#[inline]
pub(in crate::paragraphs) fn fill_band(rows: (f32, f32), reach: f32) -> Option<(f32, f32)> {
    if reach.is_infinite() {
        return reach.is_sign_positive().then_some((f32::NEG_INFINITY, f32::INFINITY));
    }
    let (top, bottom) = (rows.0 - reach, rows.1 + reach);
    (!top.is_nan() && !bottom.is_nan()).then_some((top, bottom))
}

/// Starting index for outward deferred fill around `target`, preserving
/// [`ParagraphLayout::has_waiting_in_rows`]'s `SAFE_F32_MONO_LIMIT` and `height < 1.0` guards
/// while keeping `top = -inf` anchored at `target`.
pub(in crate::paragraphs) fn fill_anchor(
    paragraphs: &[Paragraph],
    shifts: &ShiftTable,
    target: f32,
    top: f32,
    height: f32,
) -> usize {
    let Some(first) = paragraphs.first() else { return 0 };
    let first_y = first.y_shifted(shifts.delta_at(0));
    let last_y_abs = paragraphs
        .last()
        .map_or(0.0, |l| l.y_shifted(shifts.delta_at(paragraphs.len() - 1)).abs());
    if first_y + first.height >= target
        || target.is_nan()
        || height >= SAFE_F32_MONO_LIMIT
        || (target.is_finite() && target.abs() >= SAFE_F32_MONO_LIMIT)
        || (top.is_finite() && top.abs() >= SAFE_F32_MONO_LIMIT)
        || last_y_abs >= SAFE_F32_MONO_LIMIT
    {
        return 0;
    }
    let mut mid = shifts.partition_point(paragraphs, |p, sh| p.y_shifted(sh) + p.height < target);
    while mid > 0 {
        let prev = &paragraphs[mid - 1];
        let py = prev.y_shifted(shifts.delta_at(mid - 1));
        if prev.height < 1.0 || py + prev.height >= target { mid -= 1; } else { break; }
    }
    mid
}

/// Picks the closest unshaped paragraph overlapping `[top, bottom]` using the exact inclusive
/// bounds of [`ParagraphLayout::has_waiting_in_rows`]. Sets `*skipped_waiting = true` whenever
/// `fwd` or `bwd` skips past an out-of-band unshaped paragraph so `left` stays exact.
pub(in crate::paragraphs) fn pick_in_fill_band(
    paragraphs: &[Paragraph],
    shifts: &ShiftTable,
    fwd: &mut Option<usize>,
    bwd: &mut Option<usize>,
    skipped_waiting: &mut bool,
    rows: (f32, f32),
    (top, bottom): (f32, f32),
) -> Option<usize> {
    let mut fwd_in = None;
    if let Some(u0) = *fwd {
        let mut cur = u0;
        while let Some(off) = paragraphs[cur..].iter().position(|p| !p.is_shaped()) {
            let idx = cur + off;
            let p = &paragraphs[idx];
            let py = p.y_shifted(shifts.delta_at(idx));
            if py > bottom { break; }
            if py + p.height >= top {
                if idx != u0 {
                    *skipped_waiting = true;
                    *fwd = Some(idx);
                }
                fwd_in = Some(idx);
                break;
            }
            cur = idx + 1;
        }
    }
    let mut bwd_in = None;
    if let Some(d0) = *bwd {
        let mut cur = d0 + 1;
        while let Some(idx) = paragraphs[..cur].iter().rposition(|p| !p.is_shaped()) {
            let p = &paragraphs[idx];
            let py = p.y_shifted(shifts.delta_at(idx));
            if py + p.height < top { break; }
            if py <= bottom {
                if idx != d0 {
                    *skipped_waiting = true;
                    *bwd = Some(idx);
                }
                bwd_in = Some(idx);
                break;
            }
            cur = idx;
        }
    }
    let dist = |idx: usize| {
        let p = &paragraphs[idx];
        let py = p.y_shifted(shifts.delta_at(idx));
        if py + p.height >= rows.0 && py <= rows.1 { 0.0 } else { (rows.0 - py - p.height).max(py - rows.1) }
    };
    match (fwd_in, bwd_in) {
        (Some(u), Some(d)) => Some(if dist(u) <= dist(d) { u } else { d }),
        (Some(u), None) => Some(u),
        (None, Some(d)) => Some(d),
        (None, None) => None,
    }
}

#[cfg(test)]
#[path = "shifts_tests.rs"]
mod tests;