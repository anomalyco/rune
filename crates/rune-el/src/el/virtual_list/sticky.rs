//! Sticky section headers (`El::virtual_sticky_headers` / `El::virtual_sticky_header_levels`)
//! of a [`VirtualList`].

use std::rc::Rc;
use std::slice;

use super::{GridFullRow, VirtualList};

/// Compact inline sequence holding 0–2 entries with zero heap allocation, spilling to `Box<[T]>`
/// for 3 or more entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PinnedSlot<T>(PinnedSlotInner<T>);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum PinnedSlotInner<T> {
    #[default]
    Empty,
    One(T),
    Two([T; 2]),
    Many(Box<[T]>),
}

/// Compact ascending list of out-of-window pinned sticky header row indices (`0–2` entries inline
/// with zero heap allocation, spilling to `Box<[usize]>` for `3+` nested levels).
pub type PinnedHeaders = PinnedSlot<usize>;

/// Precomputed `O(1)` parent and section-end indices for one entry in `VirtualList::sticky_headers`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct StickyHeaderMeta {
    /// Index in `sticky_headers` of the nearest preceding header with strictly smaller depth
    /// (`u32::MAX` when none exists or when an intervening non-sticky full-width grid break
    /// separates this header from all shallower ancestors).
    #[doc(hidden)] pub parent: u32,
    /// Flat item index where this header's section ends: the minimum of the next sticky header
    /// with `depth <= self.depth` and any intervening non-sticky full-width grid section break
    /// (`usize::MAX` when the section runs to the end of the list).
    #[doc(hidden)] pub end_item: usize,
}

/// Precomputed sticky-header navigation index rebuilt in `O(H + F)` only when `sticky_headers`,
/// `grid_full_rows`, or grid mode change, making scroll-time section-end lookup `O(log H)` and
/// ancestor chain lookup `O(log H + log B + depth)`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct StickyIndex {
    pub meta: Box<[StickyHeaderMeta]>,
    #[doc(hidden)] pub non_sticky_breaks: Box<[usize]>,
}

impl StickyIndex {
    /// Builds a [`StickyIndex`] in a single `O(H + F)` two-pointer + monotonic-stack pass over
    /// sorted `(row, depth)` sticky headers and optional sorted full-width grid rows.
    #[doc(hidden)] pub fn build(
        hs: &[(usize, u8)],
        full_rows: Option<&[GridFullRow]>,
        is_grid: bool,
    ) -> Option<Rc<Self>> {
        if hs.is_empty() {
            return None;
        }
        let non_sticky_breaks: Box<[usize]> = if is_grid
            && let Some(fr) = full_rows
            && !fr.is_empty()
        {
            let mut breaks = Vec::new();
            let mut hi = 0usize;
            for f in fr {
                while hi < hs.len() && hs[hi].0 < f.item {
                    hi += 1;
                }
                if hs.get(hi).is_none_or(|&(h, _)| h != f.item) {
                    breaks.push(f.item);
                }
            }
            breaks.into_boxed_slice()
        } else {
            Box::default()
        };

        let mut meta = vec![StickyHeaderMeta { parent: u32::MAX, end_item: usize::MAX }; hs.len()];
        let mut stack: Vec<(u32, u8)> = Vec::new();
        let mut bi = 0usize;
        for (i, &(h, d)) in hs.iter().enumerate() {
            if let Some(&first_break) = non_sticky_breaks.get(bi)
                && first_break < h
            {
                for (open_idx, _) in stack.drain(..) {
                    meta[open_idx as usize].end_item = first_break;
                }
                while non_sticky_breaks.get(bi).is_some_and(|&b| b < h) {
                    bi += 1;
                }
            }
            while let Some(&(top_idx, top_d)) = stack.last() {
                if top_d >= d {
                    meta[top_idx as usize].end_item = h;
                    stack.pop();
                } else {
                    break;
                }
            }
            if let Some(&(par_idx, _)) = stack.last() {
                meta[i].parent = par_idx;
            }
            stack.push((i as u32, d));
        }
        if let Some(&tail_break) = non_sticky_breaks.get(bi) {
            for (open_idx, _) in stack.drain(..) {
                meta[open_idx as usize].end_item = tail_break;
            }
        }
        Some(Rc::new(Self { meta: meta.into_boxed_slice(), non_sticky_breaks }))
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.meta
            .len()
            .saturating_mul(std::mem::size_of::<StickyHeaderMeta>())
            .saturating_add(
                self.non_sticky_breaks
                    .len()
                    .saturating_mul(std::mem::size_of::<usize>()),
            )
    }
}

impl<T> PinnedSlot<T> {
    pub const EMPTY: Self = Self(PinnedSlotInner::Empty);

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    pub const fn one(v: T) -> Self {
        Self(PinnedSlotInner::One(v))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    pub const fn two(a: T, b: T) -> Self {
        Self(PinnedSlotInner::Two([a, b]))
    }

    #[inline]
    pub fn as_slice(&self) -> &[T] {
        match &self.0 {
            PinnedSlotInner::Empty => &[],
            PinnedSlotInner::One(a) => slice::from_ref(a),
            PinnedSlotInner::Two(pair) => pair.as_slice(),
            PinnedSlotInner::Many(boxed) => boxed.as_ref(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        matches!(self.0, PinnedSlotInner::Empty)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.0 = PinnedSlotInner::Empty;
    }

    #[inline]
    pub fn push(&mut self, value: T) {
        let prev = std::mem::replace(&mut self.0, PinnedSlotInner::Empty);
        self.0 = match prev {
            PinnedSlotInner::Empty => PinnedSlotInner::One(value),
            PinnedSlotInner::One(a) => PinnedSlotInner::Two([a, value]),
            PinnedSlotInner::Two([a, b]) => PinnedSlotInner::Many(Box::from([a, b, value])),
            PinnedSlotInner::Many(boxed) => {
                let mut vec = boxed.into_vec();
                vec.push(value);
                PinnedSlotInner::Many(vec.into_boxed_slice())
            }
        };
    }

    #[inline]
    pub fn reverse(&mut self) {
        match &mut self.0 {
            PinnedSlotInner::Empty | PinnedSlotInner::One(_) => {}
            PinnedSlotInner::Two(pair) => pair.swap(0, 1),
            PinnedSlotInner::Many(boxed) => boxed.reverse(),
        }
    }

    #[inline]
    pub fn map<U>(&self, mut f: impl FnMut(&T) -> U) -> PinnedSlot<U> {
        match &self.0 {
            PinnedSlotInner::Empty => PinnedSlot::EMPTY,
            PinnedSlotInner::One(a) => PinnedSlot(PinnedSlotInner::One(f(a))),
            PinnedSlotInner::Two([a, b]) => PinnedSlot(PinnedSlotInner::Two([f(a), f(b)])),
            PinnedSlotInner::Many(boxed) => {
                PinnedSlot(PinnedSlotInner::Many(boxed.iter().map(f).collect()))
            }
        }
    }

    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match &self.0 {
            PinnedSlotInner::Many(boxed) => boxed.len().saturating_mul(std::mem::size_of::<T>()),
            _ => 0,
        }
    }
}

impl PinnedHeaders {
    /// Two sends in one transaction needn't name their destinations in row order.
    #[doc(hidden)] pub fn insert_row(&mut self, value: usize) {
        self.push(value);
        match &mut self.0 {
            PinnedSlotInner::Two(rows) => rune_core::sort::sort_usize(rows),
            PinnedSlotInner::Many(rows) => rune_core::sort::sort_usize(rows),
            _ => {}
        }
    }

    /// Iterate out-of-flow headers, the visible window, then any launch
    /// destinations below it. A row crossing the edge occurs exactly once.
    #[doc(hidden)] pub fn with_window(&self, range: std::ops::Range<usize>) -> impl Iterator<Item = usize> + Clone + use<> {
        let first = range.start;
        let end = range.end;
        self.into_iter_owned().take_while(move |&i| i < first)
            .chain(range)
            .chain(self.into_iter_owned().skip_while(move |&i| i < end))
    }

    #[inline]
    pub fn contains(&self, index: usize) -> bool {
        self.as_slice().contains(&index)
    }

    #[inline]
    pub fn position(&self, index: usize) -> Option<usize> {
        self.as_slice().iter().position(|&h| h == index)
    }

    #[inline]
    pub fn iter(&self) -> std::iter::Copied<slice::Iter<'_, usize>> {
        self.as_slice().iter().copied()
    }

    #[inline]
    pub fn into_iter_owned(&self) -> PinnedHeadersIter {
        PinnedHeadersIter { inner: self.clone(), pos: 0 }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline]
    pub fn retain_map(&self, mut f: impl FnMut(usize) -> Option<usize>) -> Self {
        let mut out = Self::EMPTY;
        for &h in self.as_slice() {
            if let Some(mapped) = f(h) {
                out.push(mapped);
            }
        }
        out
    }
}

/// Owned, `Clone` iterator over [`PinnedHeaders`] (zero heap allocation for `0–2` entries).
#[derive(Clone, Debug)]
pub struct PinnedHeadersIter {
    inner: PinnedHeaders,
    pos: usize,
}

impl Iterator for PinnedHeadersIter {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        let item = self.inner.as_slice().get(self.pos).copied()?;
        self.pos += 1;
        Some(item)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.inner.len().saturating_sub(self.pos);
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for PinnedHeadersIter {}

impl VirtualList {
    #[inline]
    #[doc(hidden)] pub fn rebuild_sticky_index(&mut self) {
        self.sticky_index = self.sticky_headers.as_deref().and_then(|hs| {
            StickyIndex::build(hs, self.grid_full_rows.as_deref(), self.grid_cols > 0)
        });
    }

    #[doc(hidden)] pub fn set_sticky_headers(&mut self, headers: Option<Rc<[(usize, u8)]>>) -> bool {
        let changed = self.sticky_headers != headers;
        if changed {
            self.sticky_headers = headers;
            self.rebuild_sticky_index();
            self.layout_gen = self.layout_gen.wrapping_add(1);
        }
        changed
    }

    #[inline]
    #[doc(hidden)] pub fn sticky_header_depth(&self, index: usize) -> Option<u8> {
        let hs = self.sticky_headers.as_deref()?;
        let pos = hs.binary_search_by_key(&index, |&(h, _)| h).ok()?;
        Some(hs[pos].1)
    }

    #[inline]
    #[doc(hidden)] pub fn is_sticky_header(&self, index: usize) -> bool {
        self.sticky_header_depth(index).is_some()
    }

    /// `(depth, section_end)` for sticky header `header_index` in `O(log H)`: logical bottom
    /// (in list content coordinates, without `pad_top`) of the section started by `header_index`
    /// — ending at the next sticky header with `depth <= d`, an intervening non-sticky full-width
    /// grid section break, or the bottom of the list. `None` when `header_index` is not a sticky
    /// header.
    #[doc(hidden)] pub fn sticky_section(&self, header_index: usize) -> Option<(u8, f64)> {
        let (Some(hs), Some(index)) =
            (self.sticky_headers.as_deref(), self.sticky_index.as_deref())
        else {
            return None;
        };
        if header_index >= self.keys.len() {
            return None;
        }
        let pos = hs.binary_search_by_key(&header_index, |&(h, _)| h).ok()?;
        let depth = hs[pos].1;
        let end_item = index.meta[pos].end_item.min(self.keys.len());
        let header_row = self.row_of_item(header_index);
        let end_row = if end_item >= self.keys.len() {
            self.row_count()
        } else {
            self.row_of_item(end_item).max(header_row + 1)
        };
        Some((depth, self.row_end(end_row)))
    }

    /// Logical bottom (in list content coordinates, without `pad_top`) of the section started by
    /// sticky header `header_index`. `None` when `header_index` is not a registered sticky header.
    #[cfg_attr(not(test), allow(dead_code))]
    #[doc(hidden)] pub fn section_end(&self, header_index: usize) -> Option<f64> {
        self.sticky_section(header_index).map(|(_, end)| end)
    }

    /// Active sticky ancestor chain `[h_d0, h_d1, ...]` strictly above `header_index` whose
    /// sections enclose `header_index` (strictly increasing depths `< depth(header_index)`).
    #[doc(hidden)] pub fn sticky_ancestors(&self, header_index: usize) -> PinnedHeaders {
        if header_index >= self.keys.len() || !self.is_sticky_header(header_index) {
            return PinnedHeaders::EMPTY;
        }
        self.compute_pinned_headers_for(header_index, true)
    }

    /// Active sticky ancestor chain `[h_d0, h_d1, ...]` strictly above `self.range.start` (not
    /// already mounted at `self.range.start`) whose sections still cover `self.range.start`, in
    /// ascending row order.
    #[doc(hidden)] pub fn compute_pinned_headers(&self) -> PinnedHeaders {
        self.compute_pinned_headers_for(self.range.start, !self.range.is_empty())
    }

    #[doc(hidden)] pub fn compute_pinned_headers_for(&self, start: usize, non_empty: bool) -> PinnedHeaders {
        let (Some(hs), Some(index)) =
            (self.sticky_headers.as_deref(), self.sticky_index.as_deref())
        else {
            return PinnedHeaders::EMPTY;
        };
        if hs.is_empty() || !non_empty || start == 0 {
            return PinnedHeaders::EMPTY;
        }
        let idx = hs.partition_point(|&(h, _)| h < start);
        if idx == 0 {
            return PinnedHeaders::EMPTY;
        }
        let mut cur = if let Some(&(h, _)) = hs.get(idx)
            && h == start
        {
            index.meta[idx].parent
        } else {
            let breaks = &index.non_sticky_breaks;
            if !breaks.is_empty() {
                let bpos = breaks.partition_point(|&b| b <= hs[idx - 1].0);
                if breaks.get(bpos).is_some_and(|&b| b <= start) {
                    return PinnedHeaders::EMPTY;
                }
            }
            (idx - 1) as u32
        };

        let mut rev_chain = PinnedHeaders::EMPTY;
        while cur != u32::MAX {
            let p = cur as usize;
            let h = hs[p].0;
            if h < self.keys.len() {
                rev_chain.push(h);
            }
            cur = index.meta[p].parent;
        }
        rev_chain.reverse();
        rev_chain
    }
}
