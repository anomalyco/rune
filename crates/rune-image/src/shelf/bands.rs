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
    /// Active trim tick observing the page's current `(used_rows, height)` and quantized `target_h`.
    Trim { used_rows: u32, height: u32, target_h: u32 },
    /// An allocation pushed `used_rows` above `height / 2` (or grew the page's height).
    Dense,
    /// The page was emptied, reset, or shrunk directly (`rest` / `shrink_to_fit_rows` / `shrink_to_tight_rows`).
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

/// Horizontal free span `[x0, x1)` within a shelf band.
///
/// `freed_after == None` marks virgin texels never allocated on the current GPU texture;
/// `Some(serial)` marks the page's monotonic free serial when the slot occupying these texels was
/// freed (`u64::MAX` conservatively marks an unretirable always-hot free). A span is provably
/// GPU-disjoint once `serial <= retired_serial`, where `retired_serial` only advances after a real
/// GPU submission fence completes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FreeSpan {
    x0: u32,
    x1: u32,
    freed_after: Option<u64>,
}

#[inline]
fn is_span_cold(freed_after: Option<u64>, retired_serial: u64) -> bool {
    match freed_after {
        None => true,
        Some(serial) => serial <= retired_serial && serial != u64::MAX,
    }
}

#[inline]
fn max_freed_after(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (None, other) | (other, None) => other,
        (Some(x), Some(y)) => Some(x.max(y)),
    }
}

struct Band {
    y: u32,
    h: u32,
    /// Sorted, non-overlapping free horizontal spans `[x0, x1)` with per-span GPU retirement
    /// serials. Adjacent spans with matching `freed_after` coalesce; virgin (`None`) stays
    /// distinct from unretired freed spans so GPU-backed allocations avoid hot holes.
    free: Vec<FreeSpan>,
    /// Live slots (plus any mid-frame deferred-free rects) currently occupying this band.
    live: u32,
}

impl Band {
    #[inline]
    fn empty_freed_after(&self) -> Option<u64> {
        self.free.iter().fold(None, |acc, s| max_freed_after(acc, s.freed_after))
    }
}

pub(crate) struct Shelves {
    bands: Vec<Band>,
    /// Rows occupied from `0..used_rows` on a shelf page, or `0`/`h` on a standalone page.
    used_rows: u32,
    /// High-water row below which texels are provably virgin on the current GPU texture.
    virgin_from_y: u32,
    /// Highest free serial across any popped trailing bands or reset/freed standalone rows.
    tail_freed_after: Option<u64>,
    /// Next monotonic free serial stamped onto newly freed spans (starts at `1`).
    current_serial: u64,
    /// Highest free serial stamped onto any span on this page (`>= current_serial` means unsealed).
    max_freed_serial: u64,
    /// Highest free serial proven retired by a completed GPU submission fence (`0` initially).
    retired_serial: u64,
}

impl Default for Shelves {
    fn default() -> Self {
        Self {
            bands: Vec::new(),
            used_rows: 0,
            virgin_from_y: 0,
            tail_freed_after: None,
            current_serial: 1,
            max_freed_serial: 0,
            retired_serial: 0,
        }
    }
}

impl Shelves {
    pub(crate) fn used_rows(&self) -> u32 {
        self.used_rows
    }

    /// Sum of heights of active (`live > 0`) bands on this shelf page.
    pub(crate) fn live_rows(&self) -> u32 {
        self.bands.iter().filter(|b| b.live > 0).map(|b| b.h).sum()
    }

    /// Whether this page has freed spans not yet sealed into a GPU completion fence.
    #[inline]
    pub(crate) fn has_unsealed_frees(&self) -> bool {
        self.max_freed_serial >= self.current_serial && self.current_serial < u64::MAX
    }

    /// Seals all frees stamped at `self.current_serial` and advances `current_serial` so future
    /// frees require a newer GPU fence. Returns the sealed serial when any unsealed frees existed.
    pub(crate) fn seal_free_serial(&mut self) -> Option<u64> {
        if !self.has_unsealed_frees() {
            return None;
        }
        let sealed = self.current_serial;
        self.current_serial = self.current_serial.saturating_add(1);
        Some(sealed)
    }

    /// Advances the proven-completed GPU retirement serial monotonically.
    #[inline]
    pub(crate) fn advance_retired_serial(&mut self, completed: u64) {
        if completed != u64::MAX {
            self.retired_serial = self.retired_serial.max(completed);
        }
    }

    /// Marks every previously freed span retired after swapping in an idle/fresh GPU texture
    /// (`uses == 0`), advancing `current_serial` so any subsequent frees stay hot until fenced.
    pub(crate) fn retire_all_frees(&mut self) {
        if self.max_freed_serial != u64::MAX {
            if self.max_freed_serial >= self.current_serial && self.current_serial < u64::MAX {
                self.current_serial = self.max_freed_serial.saturating_add(1);
            }
            self.retired_serial = self.retired_serial.max(self.max_freed_serial);
        }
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
            b.h >= h && (b.live == 0 || find_span_run(&b.free, w, false, self.retired_serial).is_some())
        })
    }

    /// Resets shelf bands on an existing GPU texture, folding every existing active/empty band's
    /// free spans, every surviving live band (`self.current_serial`), and `self.tail_freed_after`
    /// so no hot span can ever be forgotten across a page reset.
    pub(crate) fn reset_with_current_serial(&mut self) {
        let prev_high = self.virgin_from_y.max(self.used_rows);
        let mut max_serial = self.tail_freed_after;
        for band in &self.bands {
            for span in &band.free {
                max_serial = max_freed_after(max_serial, span.freed_after);
            }
            if band.live > 0 {
                max_serial = max_freed_after(max_serial, Some(self.current_serial));
            }
        }
        self.bands.clear();
        self.used_rows = 0;
        self.virgin_from_y = prev_high;
        self.tail_freed_after = max_serial;
        if let Some(s) = max_serial
            && s != u64::MAX
        {
            self.max_freed_serial = self.max_freed_serial.max(s);
        }
    }

    /// Resets per-span GPU retirement tracking after a page texture is recreated from scratch
    /// (e.g. `shrink_to_fit_rows` with `full_upload = true`).
    pub(crate) fn reset_virgin_after_recreate(&mut self) {
        self.virgin_from_y = self.used_rows;
        self.tail_freed_after = None;
        self.retire_all_frees();
        for band in &mut self.bands {
            for span in &mut band.free {
                span.freed_after = None;
            }
            coalesce_adjacent_matching(&mut band.free);
        }
    }

    pub(crate) fn release(&mut self) {
        self.bands = Vec::new();
        self.used_rows = 0;
        self.virgin_from_y = 0;
        self.tail_freed_after = None;
        self.current_serial = 1;
        self.max_freed_serial = 0;
        self.retired_serial = 0;
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        let bands = self.bands.capacity().saturating_mul(std::mem::size_of::<Band>());
        let free: usize = self
            .bands
            .iter()
            .map(|b| b.free.capacity().saturating_mul(std::mem::size_of::<FreeSpan>()))
            .sum();
        bands.saturating_add(free)
    }

    pub(super) fn alloc_standalone(&mut self, page_w: u32, page_h: u32, w: u32, h: u32) -> Option<(u32, u32)> {
        self.alloc_standalone_checked(page_w, page_h, w, h).map(|(x, y, _)| (x, y))
    }

    /// Exact-size non-shelf allocation respecting GPU fence retirement when reusing a freed page.
    pub(super) fn alloc_standalone_checked(
        &mut self,
        page_w: u32,
        page_h: u32,
        w: u32,
        h: u32,
    ) -> Option<(u32, u32, bool)> {
        if self.used_rows == 0 && w == page_w && h == page_h {
            let disjoint = if self.virgin_from_y == 0 {
                true
            } else {
                is_span_cold(self.tail_freed_after, self.retired_serial)
            };
            self.used_rows = h;
            self.virgin_from_y = self.virgin_from_y.max(h);
            Some((0, 0, disjoint))
        } else {
            None
        }
    }

    pub(crate) fn alloc_shelf(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        self.alloc_shelf_bounded(w, h, IMAGE_ATLAS_SIZE, IMAGE_ATLAS_SIZE)
    }

    /// Allocates `(w, h)` on a standard `IMAGE_ATLAS_SIZE` shelf page, returning `(x, y, disjoint)`.
    /// When `prefer_cold` is true (`Backing::Gpu`), prefers virgin or fence-retired spans before
    /// reusing hot spans.
    pub(crate) fn alloc_shelf_checked(
        &mut self,
        w: u32,
        h: u32,
        prefer_cold: bool,
    ) -> Option<(u32, u32, bool)> {
        self.alloc_shelf_bounded_checked(w, h, IMAGE_ATLAS_SIZE, IMAGE_ATLAS_SIZE, prefer_cold)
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
        self.alloc_shelf_bounded_checked(w, h, page_w, page_h, false)
            .map(|(x, y, _)| (x, y))
    }

    /// Allocates `(w, h)` within `page_w × page_h`, returning `(x, y, disjoint)` where
    /// `disjoint == true` guarantees the returned rectangle overlaps neither any live slot nor any
    /// unretired freed span (`freed_after > retired_serial`).
    pub(crate) fn alloc_shelf_bounded_checked(
        &mut self,
        w: u32,
        h: u32,
        page_w: u32,
        page_h: u32,
        prefer_cold: bool,
    ) -> Option<(u32, u32, bool)> {
        if w == 0 || h == 0 || w > page_w || h > page_h {
            return None;
        }
        let max_tight = h.saturating_mul(2).max(h.saturating_add(32));
        let append_freed = if self.used_rows >= self.virgin_from_y {
            None
        } else {
            self.tail_freed_after
        };
        if prefer_cold {
            // 1. Cold/virgin best-height active band within a tight height envelope.
            if let Some((bi, lo, hi)) = self.find_active_band(w, h, max_tight, true) {
                return Some(self.take_from_band_run(bi, lo, hi, w));
            }
            // 2. Cold/virgin smallest coalesced empty band tall enough.
            if let Some(bi) = self.find_empty_band(h, u32::MAX, true) {
                return Some(self.split_empty_band_bounded(bi, w, h, page_w));
            }
            // 3. Append a new band below `used_rows` when those rows are virgin or retired.
            if self.used_rows.saturating_add(h) <= page_h
                && is_span_cold(append_freed, self.retired_serial)
            {
                return Some(self.append_band(w, h, page_w, append_freed));
            }
            // 4. Cold/virgin fallback active band when no virgin/cold vertical room remains.
            if let Some((bi, lo, hi)) = self.find_active_band(w, h, page_h, true) {
                return Some(self.take_from_band_run(bi, lo, hi, w));
            }
        }
        // Standard / hot fallback order (returns exact `disjoint` based on `retired_serial`).
        if let Some((bi, lo, hi)) = self.find_active_band(w, h, max_tight, false) {
            return Some(self.take_from_band_run(bi, lo, hi, w));
        }
        if let Some(bi) = self.find_empty_band(h, u32::MAX, false) {
            return Some(self.split_empty_band_bounded(bi, w, h, page_w));
        }
        if self.used_rows.saturating_add(h) <= page_h {
            return Some(self.append_band(w, h, page_w, append_freed));
        }
        if let Some((bi, lo, hi)) = self.find_active_band(w, h, page_h, false) {
            return Some(self.take_from_band_run(bi, lo, hi, w));
        }
        None
    }

    fn append_band(
        &mut self,
        w: u32,
        h: u32,
        page_w: u32,
        freed_after: Option<u64>,
    ) -> (u32, u32, bool) {
        let y = self.used_rows;
        let mut free = Vec::new();
        if w < page_w {
            free.push(FreeSpan { x0: w, x1: page_w, freed_after });
        }
        self.bands.push(Band { y, h, free, live: 1 });
        self.used_rows = y + h;
        self.virgin_from_y = self.virgin_from_y.max(self.used_rows);
        (0, y, is_span_cold(freed_after, self.retired_serial))
    }

    pub(super) fn free(&mut self, is_shelf: bool, x: u32, y: u32, w: u32) {
        self.free_bounded(is_shelf, x, y, w, IMAGE_ATLAS_SIZE);
    }

    pub(super) fn free_bounded(&mut self, is_shelf: bool, x: u32, y: u32, w: u32, page_w: u32) {
        let serial = self.current_serial;
        if serial != u64::MAX {
            self.max_freed_serial = self.max_freed_serial.max(serial);
        }
        if !is_shelf {
            self.used_rows = 0;
            self.tail_freed_after = max_freed_after(self.tail_freed_after, Some(serial));
            return;
        }
        let Ok(idx) = self.bands.binary_search_by_key(&y, |b| b.y) else { return; };
        let band = &mut self.bands[idx];
        band.live = band.live.saturating_sub(1);
        if band.live == 0 {
            let band_freed = max_freed_after(band.empty_freed_after(), Some(serial));
            band.free.clear();
            band.free.push(FreeSpan { x0: 0, x1: page_w, freed_after: band_freed });
            if idx + 1 < self.bands.len() && self.bands[idx + 1].live == 0 {
                let merged = max_freed_after(
                    self.bands[idx].empty_freed_after(),
                    self.bands[idx + 1].empty_freed_after(),
                );
                self.bands[idx].h += self.bands[idx + 1].h;
                self.bands[idx].free[0].freed_after = merged;
                self.bands.remove(idx + 1);
            }
            if idx > 0 && self.bands[idx - 1].live == 0 {
                let merged = max_freed_after(
                    self.bands[idx - 1].empty_freed_after(),
                    self.bands[idx].empty_freed_after(),
                );
                self.bands[idx - 1].h += self.bands[idx].h;
                self.bands[idx - 1].free[0].freed_after = merged;
                self.bands.remove(idx);
            }
            while self.bands.last().is_some_and(|b| b.live == 0) {
                if let Some(popped) = self.bands.pop() {
                    self.tail_freed_after =
                        max_freed_after(self.tail_freed_after, popped.empty_freed_after());
                }
            }
            self.used_rows = self.bands.last().map_or(0, |b| b.y + b.h);
            return;
        }
        let (lo, hi) = (x, x + w);
        let freed = Some(serial);
        let pos = band.free.partition_point(|s| s.x0 < lo);
        let merge_prev = pos > 0 && band.free[pos - 1].x1 == lo && band.free[pos - 1].freed_after == freed;
        let merge_next = pos < band.free.len() && band.free[pos].x0 == hi && band.free[pos].freed_after == freed;
        match (merge_prev, merge_next) {
            (true, true) => {
                band.free[pos - 1].x1 = band.free[pos].x1;
                band.free.remove(pos);
            }
            (true, false) => band.free[pos - 1].x1 = hi,
            (false, true) => band.free[pos].x0 = lo,
            (false, false) => band.free.insert(pos, FreeSpan { x0: lo, x1: hi, freed_after: freed }),
        }
        if band.free.len() > 8 {
            coalesce_adjacent_cold(&mut band.free, self.retired_serial);
        }
    }

    fn split_empty_band_bounded(
        &mut self,
        bi: usize,
        w: u32,
        h: u32,
        page_w: u32,
    ) -> (u32, u32, bool) {
        let y = self.bands[bi].y;
        let rem = self.bands[bi].h - h;
        let freed_after = self.bands[bi].empty_freed_after();
        let disjoint = is_span_cold(freed_after, self.retired_serial);
        self.bands[bi].h = h;
        self.bands[bi].live = 1;
        self.bands[bi].free.clear();
        if w < page_w {
            self.bands[bi].free.push(FreeSpan { x0: w, x1: page_w, freed_after });
        }
        if rem > 0 {
            self.bands.insert(bi + 1, Band {
                y: y + h,
                h: rem,
                free: vec![FreeSpan { x0: 0, x1: page_w, freed_after }],
                live: 0,
            });
        }
        (0, y, disjoint)
    }

    /// Allocates `(w, h)` strictly above `max_y` (`y < max_y`) without appending new rows below
    /// `used_rows`, packing relocated high-`y` slots down into lower active or empty bands.
    pub(super) fn alloc_shelf_below_checked(
        &mut self,
        w: u32,
        h: u32,
        max_y: u32,
        prefer_cold: bool,
    ) -> Option<(u32, u32, bool)> {
        if w == 0 || h == 0 || w > IMAGE_ATLAS_SIZE || h > IMAGE_ATLAS_SIZE || max_y == 0 {
            return None;
        }
        let max_tight = h.saturating_mul(2).max(h.saturating_add(32));
        let passes: &[bool] = if prefer_cold { &[true, false] } else { &[false] };
        for &cold_only in passes {
            if let Some((bi, lo, hi)) =
                self.find_active_band_below(w, h, max_tight, max_y, cold_only)
            {
                return Some(self.take_from_band_run(bi, lo, hi, w));
            }
            if let Some(bi) = self.find_empty_band_first_below(h, max_y, cold_only) {
                return Some(self.split_empty_band_bounded(bi, w, h, IMAGE_ATLAS_SIZE));
            }
            if let Some((bi, lo, hi)) =
                self.find_active_band_below(w, h, IMAGE_ATLAS_SIZE, max_y, cold_only)
            {
                return Some(self.take_from_band_run(bi, lo, hi, w));
            }
        }
        None
    }

    fn find_empty_band(&self, h: u32, max_y: u32, cold_only: bool) -> Option<usize> {
        let retired = self.retired_serial;
        self.bands
            .iter()
            .enumerate()
            .take_while(|(_, b)| b.y < max_y)
            .filter(|(_, b)| {
                b.live == 0 && b.h >= h && (!cold_only || is_span_cold(b.empty_freed_after(), retired))
            })
            .min_by_key(|(_, b)| b.h)
            .map(|(i, _)| i)
    }

    fn find_empty_band_first_below(&self, h: u32, max_y: u32, cold_only: bool) -> Option<usize> {
        let retired = self.retired_serial;
        self.bands
            .iter()
            .take_while(|b| b.y < max_y)
            .position(|b| {
                b.live == 0 && b.h >= h && (!cold_only || is_span_cold(b.empty_freed_after(), retired))
            })
    }

    fn find_active_band(
        &self,
        w: u32,
        h: u32,
        max_h: u32,
        cold_only: bool,
    ) -> Option<(usize, usize, usize)> {
        self.find_active_band_below(w, h, max_h, u32::MAX, cold_only)
    }

    fn find_active_band_below(
        &self,
        w: u32,
        h: u32,
        max_h: u32,
        max_y: u32,
        cold_only: bool,
    ) -> Option<(usize, usize, usize)> {
        let retired = self.retired_serial;
        self.bands
            .iter()
            .enumerate()
            .take_while(|(_, b)| b.y < max_y)
            .filter(|(_, b)| b.live > 0 && b.h >= h && b.h <= max_h)
            .filter_map(|(bi, b)| {
                let (lo, hi) = find_span_run(&b.free, w, cold_only, retired)?;
                Some((bi, lo, hi, b.h - h))
            })
            .min_by_key(|&(_, _, _, waste)| waste)
            .map(|(bi, lo, hi, _)| (bi, lo, hi))
    }

    fn take_from_band_run(
        &mut self,
        bi: usize,
        lo: usize,
        hi: usize,
        w: u32,
    ) -> (u32, u32, bool) {
        let retired = self.retired_serial;
        let band = &mut self.bands[bi];
        let x0 = band.free[lo].x0;
        let end = x0 + w;
        let mut max_freed = None;
        for span in &band.free[lo..=hi] {
            max_freed = max_freed_after(max_freed, span.freed_after);
        }
        let disjoint = is_span_cold(max_freed, retired);
        if band.free[hi].x1 == end {
            band.free.drain(lo..=hi);
        } else {
            band.free[hi].x0 = end;
            if hi > lo {
                band.free.drain(lo..hi);
            }
        }
        band.live += 1;
        (x0, band.y, disjoint)
    }
}

/// Finds the first contiguous run `lo..=hi` of adjacent spans in `free` whose combined width is
/// `>= w`, requiring every span in the run to be virgin or retired when `cold_only` is true.
fn find_span_run(
    free: &[FreeSpan],
    w: u32,
    cold_only: bool,
    retired_serial: u64,
) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < free.len() {
        if cold_only && !is_span_cold(free[i].freed_after, retired_serial) {
            i += 1;
            continue;
        }
        let start_x = free[i].x0;
        let mut j = i;
        loop {
            if free[j].x1 - start_x >= w {
                return Some((i, j));
            }
            if j + 1 < free.len()
                && free[j].x1 == free[j + 1].x0
                && (!cold_only || is_span_cold(free[j + 1].freed_after, retired_serial))
            {
                j += 1;
            } else {
                break;
            }
        }
        i = j + 1;
    }
    None
}

fn coalesce_adjacent_matching(free: &mut Vec<FreeSpan>) {
    let mut i = 0;
    while i + 1 < free.len() {
        if free[i].x1 == free[i + 1].x0 && free[i].freed_after == free[i + 1].freed_after {
            free[i].x1 = free[i + 1].x1;
            free.remove(i + 1);
        } else {
            i += 1;
        }
    }
}

fn coalesce_adjacent_cold(free: &mut Vec<FreeSpan>, retired_serial: u64) {
    let mut i = 0;
    while i + 1 < free.len() {
        if free[i].x1 == free[i + 1].x0
            && let (Some(a), Some(b)) = (free[i].freed_after, free[i + 1].freed_after)
            && is_span_cold(Some(a), retired_serial)
            && is_span_cold(Some(b), retired_serial)
        {
            free[i].x1 = free[i + 1].x1;
            free[i].freed_after = Some(a.max(b));
            free.remove(i + 1);
        } else {
            i += 1;
        }
    }
}