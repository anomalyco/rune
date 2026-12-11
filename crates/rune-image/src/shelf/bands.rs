//! Vertical-band shelf allocator and active-trim shrink state machine for `ImagePage`.

use rune_core::machine::Effects;

use crate::pixels::{IMAGE_ATLAS_SIZE, IMAGE_PAGE_START_ROWS};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ShelfShrinkState {
    #[default]
    Active,
    /// Observed one sparse `>= 2×` oversized active trim; a second consecutive sparse trim shrinks.
    SparseOnce,
}

/// Input event for [`ShelfShrinkState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShelfShrinkEvent {
    /// Active trim tick observing the page's current `(used_rows, height)` and rounded `target_h`.
    Trim { used_rows: u32, height: u32, target_h: u32 },
    /// An allocation pushed `used_rows` above `height / 2` (or grew the page's height).
    Dense,
    /// The page was emptied, reset, or shrunk directly (`rest` / `shrink_to_fit_rows`).
    Reset,
}

/// Effect emitted by [`ShelfShrinkState::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShelfShrinkEffect {
    ShrinkToFit,
}

impl ShelfShrinkState {
    pub(crate) fn step(&mut self, event: ShelfShrinkEvent) -> Effects<ShelfShrinkEffect> {
        match (*self, event) {
            (_, ShelfShrinkEvent::Dense | ShelfShrinkEvent::Reset) => {
                *self = Self::Active;
                Effects::none()
            }
            (_, ShelfShrinkEvent::Trim { used_rows, height, target_h })
                if used_rows == 0 || height <= IMAGE_PAGE_START_ROWS || target_h >= height =>
            {
                *self = Self::Active;
                Effects::none()
            }
            (_, ShelfShrinkEvent::Trim { height, target_h, .. })
                if height >= target_h.saturating_mul(4) =>
            {
                *self = Self::Active;
                Effects::one(ShelfShrinkEffect::ShrinkToFit)
            }
            (Self::Active, ShelfShrinkEvent::Trim { used_rows, height, .. })
                if used_rows <= height / 2 =>
            {
                *self = Self::SparseOnce;
                Effects::none()
            }
            (Self::SparseOnce, ShelfShrinkEvent::Trim { used_rows, height, .. })
                if used_rows <= height / 2 =>
            {
                *self = Self::Active;
                Effects::one(ShelfShrinkEffect::ShrinkToFit)
            }
            (_, ShelfShrinkEvent::Trim { .. }) => {
                *self = Self::Active;
                Effects::none()
            }
        }
    }
}

struct Band {
    y: u32,
    h: u32,
    /// Sorted, non-overlapping, coalesced free horizontal spans `[x0, x1)`.
    free: Vec<(u32, u32)>,
    /// Live slots (plus any mid-frame deferred-free rects) currently occupying this band.
    live: u32,
}

#[derive(Default)]
pub(crate) struct Shelves {
    bands: Vec<Band>,
    /// Rows occupied from `0..used_rows` on a shelf page, or `0`/`h` on a standalone page.
    used_rows: u32,
}

impl Shelves {
    pub(crate) fn used_rows(&self) -> u32 {
        self.used_rows
    }

    /// Sum of heights of active (`live > 0`) bands on this shelf page.
    pub(crate) fn live_rows(&self) -> u32 {
        self.bands.iter().filter(|b| b.live > 0).map(|b| b.h).sum()
    }

    /// Removes empty bands (`live == 0`) and slides active bands up contiguously from `y = 0`,
    /// returning `(old_y, new_y, h)` in ascending `old_y` order for every moved band.
    pub(crate) fn compact_bands(&mut self) -> Vec<(u32, u32, u32)> {
        let mut shifts = Vec::new();
        let mut next_y = 0u32;
        self.bands.retain_mut(|band| {
            if band.live == 0 {
                return false;
            }
            let old_y = band.y;
            if old_y != next_y {
                shifts.push((old_y, next_y, band.h));
                band.y = next_y;
            }
            next_y += band.h;
            true
        });
        self.used_rows = next_y;
        shifts
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.used_rows == 0
    }

    /// Whether this shelf page has any unallocated vertical rows or free horizontal spans.
    pub(crate) fn has_free_space(&self) -> bool {
        self.used_rows < IMAGE_ATLAS_SIZE || self.bands.iter().any(|b| b.live == 0 || !b.free.is_empty())
    }

    /// Whether `(w, h)` can fit in an existing active or empty band strictly above `max_y`
    /// (`b.y < max_y`) without appending new rows below `used_rows`.
    pub(crate) fn can_fit_below(&self, w: u32, h: u32, max_y: u32) -> bool {
        if w == 0 || h == 0 || w > IMAGE_ATLAS_SIZE || h > IMAGE_ATLAS_SIZE || max_y == 0 {
            return false;
        }
        self.bands.iter().take_while(|b| b.y < max_y).any(|b| {
            b.h >= h && (b.live == 0 || b.free.iter().any(|&(a, c)| c - a >= w))
        })
    }

    pub(crate) fn reset(&mut self) {
        self.bands.clear();
        self.used_rows = 0;
    }

    pub(crate) fn release(&mut self) {
        self.bands = Vec::new();
        self.used_rows = 0;
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let bands = self.bands.capacity().saturating_mul(std::mem::size_of::<Band>());
        let free: usize = self
            .bands
            .iter()
            .map(|b| b.free.capacity().saturating_mul(std::mem::size_of::<(u32, u32)>()))
            .sum();
        bands.saturating_add(free)
    }

    pub(super) fn alloc_standalone(&mut self, page_w: u32, page_h: u32, w: u32, h: u32) -> Option<(u32, u32)> {
        if self.used_rows == 0 && w == page_w && h == page_h {
            self.used_rows = h;
            Some((0, 0))
        } else {
            None
        }
    }

    pub(crate) fn alloc_shelf(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        self.alloc_shelf_bounded(w, h, IMAGE_ATLAS_SIZE, IMAGE_ATLAS_SIZE)
    }

    /// Allocates `(w, h)` within a fixed `page_w × page_h` shelf surface (used for both standard
    /// `IMAGE_ATLAS_SIZE` shelf pages and fixed-size budgeted tail pages).
    pub(crate) fn alloc_shelf_bounded(
        &mut self,
        w: u32,
        h: u32,
        page_w: u32,
        page_h: u32,
    ) -> Option<(u32, u32)> {
        if w == 0 || h == 0 || w > page_w || h > page_h {
            return None;
        }
        // 1. Best-height active band within a tight height envelope so small icons don't fragment tall shelves.
        let max_tight = h.saturating_mul(2).max(h.saturating_add(32));
        if let Some((bi, fi)) = self.find_active_band(w, h, max_tight) {
            return Some(self.take_from_band(bi, fi, w));
        }
        // 2. Smallest coalesced empty band tall enough: split off top `h` rows.
        if let Some(bi) = self.bands.iter().enumerate()
            .filter(|(_, b)| b.live == 0 && b.h >= h)
            .min_by_key(|(_, b)| b.h)
            .map(|(i, _)| i)
        {
            return Some(self.split_empty_band_bounded(bi, w, h, page_w));
        }
        // 3. Append a new band below `used_rows` if it fits inside `page_h`.
        if self.used_rows.saturating_add(h) <= page_h {
            let y = self.used_rows;
            let mut free = Vec::new();
            if w < page_w {
                free.push((w, page_w));
            }
            self.bands.push(Band { y, h, free, live: 1 });
            self.used_rows = y + h;
            return Some((0, y));
        }
        // 4. Fallback: any active band tall enough when the page has no vertical room left.
        if let Some((bi, fi)) = self.find_active_band(w, h, page_h) {
            return Some(self.take_from_band(bi, fi, w));
        }
        None
    }

    pub(super) fn free(&mut self, is_shelf: bool, x: u32, y: u32, w: u32) {
        self.free_bounded(is_shelf, x, y, w, IMAGE_ATLAS_SIZE);
    }

    pub(super) fn free_bounded(&mut self, is_shelf: bool, x: u32, y: u32, w: u32, page_w: u32) {
        if !is_shelf {
            self.used_rows = 0;
            return;
        }
        let Ok(idx) = self.bands.binary_search_by_key(&y, |b| b.y) else { return; };
        let band = &mut self.bands[idx];
        band.live = band.live.saturating_sub(1);
        if band.live == 0 {
            band.free.clear();
            band.free.push((0, page_w));
            if idx + 1 < self.bands.len() && self.bands[idx + 1].live == 0 {
                self.bands[idx].h += self.bands[idx + 1].h;
                self.bands.remove(idx + 1);
            }
            if idx > 0 && self.bands[idx - 1].live == 0 {
                self.bands[idx - 1].h += self.bands[idx].h;
                self.bands.remove(idx);
            }
            while self.bands.last().is_some_and(|b| b.live == 0) {
                self.bands.pop();
            }
            self.used_rows = self.bands.last().map_or(0, |b| b.y + b.h);
            return;
        }
        let (lo, hi) = (x, x + w);
        let pos = band.free.partition_point(|&(a, _)| a < lo);
        let merge_prev = pos > 0 && band.free[pos - 1].1 == lo;
        let merge_next = pos < band.free.len() && band.free[pos].0 == hi;
        match (merge_prev, merge_next) {
            (true, true) => {
                band.free[pos - 1].1 = band.free[pos].1;
                band.free.remove(pos);
            }
            (true, false) => band.free[pos - 1].1 = hi,
            (false, true) => band.free[pos].0 = lo,
            (false, false) => band.free.insert(pos, (lo, hi)),
        }
    }

    fn split_empty_band(&mut self, bi: usize, w: u32, h: u32) -> (u32, u32) {
        self.split_empty_band_bounded(bi, w, h, IMAGE_ATLAS_SIZE)
    }

    fn split_empty_band_bounded(&mut self, bi: usize, w: u32, h: u32, page_w: u32) -> (u32, u32) {
        let y = self.bands[bi].y;
        let rem = self.bands[bi].h - h;
        self.bands[bi].h = h;
        self.bands[bi].live = 1;
        self.bands[bi].free.clear();
        if w < page_w {
            self.bands[bi].free.push((w, page_w));
        }
        if rem > 0 {
            self.bands.insert(bi + 1, Band {
                y: y + h,
                h: rem,
                free: vec![(0, page_w)],
                live: 0,
            });
        }
        (0, y)
    }

    /// Allocates `(w, h)` strictly above `max_y` (`y < max_y`) without appending new rows below
    /// `used_rows`, packing relocated high-`y` slots down into lower active or empty bands.
    pub(super) fn alloc_shelf_below(&mut self, w: u32, h: u32, max_y: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 || w > IMAGE_ATLAS_SIZE || h > IMAGE_ATLAS_SIZE || max_y == 0 {
            return None;
        }
        let max_tight = h.saturating_mul(2).max(h.saturating_add(32));
        if let Some((bi, fi)) = self.find_active_band_below(w, h, max_tight, max_y) {
            return Some(self.take_from_band(bi, fi, w));
        }
        if let Some(bi) = self.bands.iter().take_while(|b| b.y < max_y).position(|b| b.live == 0 && b.h >= h) {
            return Some(self.split_empty_band(bi, w, h));
        }
        if let Some((bi, fi)) = self.find_active_band_below(w, h, IMAGE_ATLAS_SIZE, max_y) {
            return Some(self.take_from_band(bi, fi, w));
        }
        None
    }

    fn find_active_band(&self, w: u32, h: u32, max_h: u32) -> Option<(usize, usize)> {
        self.find_active_band_below(w, h, max_h, u32::MAX)
    }

    fn find_active_band_below(&self, w: u32, h: u32, max_h: u32, max_y: u32) -> Option<(usize, usize)> {
        self.bands.iter().enumerate()
            .take_while(|(_, b)| b.y < max_y)
            .filter(|(_, b)| b.live > 0 && b.h >= h && b.h <= max_h)
            .filter_map(|(bi, b)| {
                let fi = b.free.iter().position(|&(a, c)| c - a >= w)?;
                Some((bi, fi, b.h - h))
            })
            .min_by_key(|&(_, _, waste)| waste)
            .map(|(bi, fi, _)| (bi, fi))
    }

    fn take_from_band(&mut self, bi: usize, fi: usize, w: u32) -> (u32, u32) {
        let band = &mut self.bands[bi];
        let (x0, x1) = band.free[fi];
        if x0 + w == x1 {
            band.free.remove(fi);
        } else {
            band.free[fi].0 = x0 + w;
        }
        band.live += 1;
        (x0, band.y)
    }
}
