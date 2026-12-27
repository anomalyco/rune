//! Shelf packing: each page's shelves, their use across frames, and how [`Atlas`] places a mask,
//! opens a page, and evicts the oldest idle page when every shelf is full.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

/// Process-wide monotonic non-zero glyph-atlas page generation so distinct `Atlas` instances and
/// evicted or recreated pages never alias in GPU upload epoch checks.
#[doc(hidden)] pub fn next_page_gen() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// A shelf's use, relative to the frame now in progress: `LastFrame` means it drew a frame ago
/// and has not been asked for anything since.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
#[doc(hidden)] pub enum Use {
    /// Untouched in both the last frame and this one.
    #[default]
    Idle,
    /// Touched in the last frame, not yet in this one.
    LastFrame,
    /// Touched in this frame.
    ThisFrame,
}

// A shelf starts every mask on the same y, at least two columns apart (one
// texel plus the gutter). Allocate a 128-byte bit row only for actual shelf
// starts. Replays index it directly without hashing or growing packed glyphs.
const WORDS: usize = ATLAS_SIZE as usize / 2 / u64::BITS as usize;

struct TouchedSlots {
    row_at_y: Vec<u16>,
    rows: Vec<[u64; WORDS]>,
    gauge: procwatch::Lease,
}

impl TouchedSlots {
    fn new() -> Self {
        Self {
            row_at_y: Vec::new(),
            rows: Vec::new(),
            gauge: procwatch::Lease::empty(&ATLAS_GAUGE),
        }
    }

    fn start_row(&mut self, y: u32) {
        self.row_at_y.resize(y as usize + 1, 0);
        self.row_at_y[y as usize] = self.rows.len() as u16;
        self.rows.push([0; WORDS]);
        if procwatch::gauges_enabled() {
            self.gauge.set(
                self.row_at_y.capacity() * size_of::<u16>()
                    + self.rows.capacity() * size_of::<[u64; WORDS]>(),
            );
        }
    }

    fn clear_keeping_capacity(&mut self) {
        self.row_at_y.clear();
        self.rows.clear();
    }

    fn trim_unused(&mut self) {
        if self.rows.is_empty() && (self.row_at_y.capacity() > 0 || self.rows.capacity() > 0) {
            self.row_at_y = Vec::new();
            self.rows = Vec::new();
            self.gauge.set(0);
        }
    }

    #[inline]
    fn bit(&mut self, x: u16, y: u16) -> (&mut u64, u64) {
        let row = usize::from(self.row_at_y[usize::from(y)]);
        let bit = usize::from(x) / 2;
        (&mut self.rows[row][bit / 64], 1 << (bit % 64))
    }
}

#[doc(hidden)] pub struct Shelf {
    touched: TouchedSlots,
    #[doc(hidden)] pub x: u32,
    #[doc(hidden)] pub y: u32,
    #[doc(hidden)] pub h: u32,
    #[doc(hidden)] pub used: Use,
    #[doc(hidden)] pub full: bool,
    #[doc(hidden)] pub evicted: bool,
    #[doc(hidden)] pub age: u64,
    // Unique slots plus bounded estimates for runs without slot identities.
    #[doc(hidden)] pub live_texels: u32,
    /// Previous frame's `live_texels` so mid-frame eviction prefers colder pages over active UI chrome.
    prev_live_texels: u32,
    /// Most recent active frame's non-zero `live_texels`, retained across `Use::Idle` so idle
    /// page-0 density checks distinguish densely populated pages from genuinely sparse tall pages.
    last_active_live_texels: u32,
    #[doc(hidden)] pub packed_texels: u32,
}

impl Shelf {
    #[doc(hidden)] pub fn new(age: u64) -> Self {
        Shelf {
            touched: TouchedSlots::new(),
            x: 1,
            y: 1,
            h: 0,
            used: Use::Idle,
            full: false,
            evicted: false,
            age,
            live_texels: 0,
            prev_live_texels: 0,
            last_active_live_texels: 0,
            packed_texels: 0,
        }
    }

    #[doc(hidden)] pub fn reset(&mut self, age: u64) {
        *self = Self::new(age);
    }

    #[doc(hidden)] pub fn reset_keeping_capacity(&mut self, age: u64) {
        self.touched.clear_keeping_capacity();
        self.x = 1;
        self.y = 1;
        self.h = 0;
        self.used = Use::Idle;
        self.full = false;
        self.evicted = false;
        self.age = age;
        self.live_texels = 0;
        self.prev_live_texels = 0;
        self.last_active_live_texels = 0;
        self.packed_texels = 0;
    }

    #[doc(hidden)] pub fn trim_unused(&mut self) {
        if !self.non_empty() {
            self.touched.trim_unused();
        }
    }

    #[doc(hidden)] pub fn non_empty(&self) -> bool {
        self.x > 1 || self.y > 1 || self.h > 0
    }

    #[inline]
    #[doc(hidden)] pub fn last_active_live_texels(&self) -> u32 {
        self.last_active_live_texels
    }

    /// Rows `[0, y1)` holding every glyph placed since the last reset, with the gutter below.
    #[doc(hidden)] pub fn used_rows(&self) -> Option<(u32, u32)> {
        self.non_empty()
            .then(|| (0, self.y.saturating_add(self.h).saturating_add(1).min(ATLAS_SIZE)))
    }

    #[doc(hidden)] pub fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 || w > ATLAS_SIZE - 2 || h > ATLAS_SIZE - 2 {
            return None;
        }
        let step_w = w.checked_add(1)?;
        let step_h = h.checked_add(1)?;
        if self.x.checked_add(step_w).is_none_or(|end| end > ATLAS_SIZE) {
            self.y = self.y.saturating_add(self.h).saturating_add(1);
            self.x = 1;
            self.h = 0;
        }
        if self.y.checked_add(step_h).is_none_or(|end| end > ATLAS_SIZE) {
            self.full = true;
            return None;
        }
        let texels = w.checked_mul(h)?;
        let pos = (self.x, self.y);
        if self.x == 1 {
            self.touched.start_row(self.y);
        }
        self.packed_texels = self.packed_texels.saturating_add(texels);
        self.touch(self.x as u16, self.y as u16, texels);
        self.x += step_w;
        self.h = self.h.max(h);
        Some(pos)
    }

    #[inline]
    fn touch(&mut self, x: u16, y: u16, texels: u32) {
        self.used = Use::ThisFrame;
        let (word, bit) = self.touched.bit(x, y);
        if *word & bit == 0 {
            *word |= bit;
            self.count_texels(texels);
        }
    }

    fn count_texels(&mut self, texels: u32) {
        self.live_texels = self
            .live_texels
            .saturating_add(texels)
            .min(self.packed_texels);
    }

    /// An overwritten GPU mask may be cold; don't subtract another slot's area.
    #[doc(hidden)] pub fn forget(&mut self, glyph: AtlasGlyph) {
        self.packed_texels -= glyph.texels();
        let (word, bit) = self.touched.bit(glyph.x, glyph.y);
        if *word & bit != 0 {
            *word &= !bit;
            self.live_texels -= glyph.texels();
        } else {
            self.live_texels = self.live_texels.min(self.packed_texels);
        }
        self.last_active_live_texels = self.last_active_live_texels.min(self.packed_texels);
    }

    #[doc(hidden)] pub fn end_frame(&mut self) {
        if self.live_texels != 0 {
            self.last_active_live_texels = self.live_texels;
        }
        self.prev_live_texels = self.live_texels;
        self.used = match self.used {
            Use::ThisFrame => Use::LastFrame,
            Use::Idle | Use::LastFrame => Use::Idle,
        };
        if self.live_texels != 0 {
            self.live_texels = 0;
            self.touched.rows.fill([0; WORDS]);
        }
    }
}

impl Atlas {
    #[doc(hidden)] pub fn shelf(&self, page: usize) -> &Shelf {
        if page == 0 {
            &self.shelf
        } else {
            &self.pages[page - 1].shelf
        }
    }

    #[doc(hidden)] pub fn shelf_mut(&mut self, page: usize) -> &mut Shelf {
        if page == 0 {
            &mut self.shelf
        } else {
            &mut self.pages[page - 1].shelf
        }
    }

    #[inline]
    #[doc(hidden)] pub fn touch_mask(&mut self, glyph: AtlasGlyph) {
        self.shelf_mut(usize::from(glyph.page))
            .touch(glyph.x, glyph.y, glyph.texels());
    }

    // Cached quad runs have only page totals, not slot identities. Their sum
    // bounds the additional live area, but can never exceed all packed masks.
    #[doc(hidden)] pub fn touch(&mut self, page: u16, texels: u32) {
        let page = usize::from(page);
        if page < self.page_count() {
            let shelf = self.shelf_mut(page);
            shelf.used = Use::ThisFrame;
            shelf.count_texels(texels);
        }
    }

    /// `begin_frame_with_pins` marks explicitly pinned pages `ThisFrame`.
    /// Keep recent pages and unknown snapshots conservatively pinned too.
    #[doc(hidden)]
    pub fn gpu_page_evictable(&self, page: usize) -> bool {
        page != 0 && (page >= self.page_count() || self.shelf(page).used == Use::Idle)
    }

    #[doc(hidden)] pub fn alloc_page_gen(&mut self) -> u64 {
        next_page_gen()
    }

    /// Advances `resets` once and assigns fresh per-page eviction generations to every page set in
    /// `page_mask` without advancing `page_clock`, so callers tracking either `page_gen`/`page_gens`
    /// (`PaintKeep`, `TextQuads`) or `resets` / `global_clock` observe slot-level GPU mask eviction.
    #[doc(hidden)] pub fn note_evicted_slots_on_pages(&mut self, page_mask: u32) {
        if page_mask == 0 {
            return;
        }
        self.resets += 1;
        let limit = self.page_count().min(MAX_OVERFLOW_PAGES);
        for p in 0..limit {
            if (page_mask & (1u32 << p)) == 0 {
                continue;
            }
            let next_gen = self.alloc_page_gen();
            if p == 0 {
                self.page0_gen = next_gen;
            } else if let Some(page) = self.pages.get_mut(p - 1) {
                page.epoch = next_gen;
            }
        }
    }

    #[doc(hidden)] pub fn evict_page(&mut self, page: usize) {
        let (mut blanks, mut outline_fills, mut evicted_pending) = (0, false, 0u32);
        self.map.retain(|_, v| {
            let keep = v.mask().is_none_or(|g| usize::from(g.page) != page);
            if keep {
                blanks += matches!(v, Residency::Blank) as usize;
                outline_fills |= v.outline_filled();
            } else if matches!(v, Residency::Pending(..)) {
                evicted_pending = evicted_pending.saturating_add(1);
            }
            keep
        });
        if blanks > MAX_BLANKS {
            self.map.retain(|_, v| !matches!(v, Residency::Blank));
        }
        if evicted_pending > 0 {
            self.pending_fill_total = self.pending_fill_total.saturating_sub(evicted_pending);
        }
        if !outline_fills {
            self.gpu_only_counts = [0; MAX_OVERFLOW_PAGES];
            self.gpu_mask_counts = [0; MAX_OVERFLOW_PAGES];
            self.pending_fill_total = 0;
            self.set_outline_fills(false);
            self.gpu_keys.clear();
            self.gpu_key_index.clear();
        } else {
            self.clear_page_gpu_only(page);
            if let Some(keys) = self.gpu_keys.get_mut(page) {
                *keys = Vec::new();
            }
        }
        if let Some(queue) = self.fills.get_mut(page) {
            queue.clear();
        }
        let mut empty_icons = 0;
        self.icons.retain(|_, v| {
            let keep = v.is_none_or(|g| usize::from(g.page) != page);
            if keep && v.is_none() {
                empty_icons += 1;
            }
            keep
        });
        if empty_icons > MAX_EMPTY_ICONS {
            self.icons.retain(|_, v| v.is_some());
        }
        self.clock += 1;
        self.page_clock += 1;
        self.resets += 1;
        let age = self.clock;
        let next_gen = self.alloc_page_gen();
        if page == 0 {
            self.dirty = None;
            self.dirty_rect = None;
            self.shelf.reset_keeping_capacity(age);
            self.shelf.evicted = true;
            self.sparse.clear_keeping_capacity();
            self.page0_gen = next_gen;
            self.page0_rev = 0;
            self.page0_drained_rev = 0;
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            p.dirty = None;
            p.dirty_rect = None;
            p.shelf.reset_keeping_capacity(age);
            p.shelf.evicted = true;
            p.sparse.clear_keeping_capacity();
            p.epoch = next_gen;
            p.content_rev = 0;
            p.drained_rev = 0;
        }
        self.sync_gauge();
    }

    #[doc(hidden)] pub fn page_gen(&self, page: u16) -> u64 {
        if page == 0 {
            self.page0_gen
        } else {
            self.pages.get(page as usize - 1).map_or(0, |p| p.epoch)
        }
    }

    #[doc(hidden)] pub fn begin_frame_with_pins(&mut self, pinned_mask: u32, pin_outlines: bool) {
        self.missed_this_frame = false;
        self.begin_outline_frame(pin_outlines);
        let total = self.page_count();
        let total_live: u64 = (0..total)
            .map(|p| u64::from(self.shelf(p).live_texels))
            .sum();
        let steady = self.steady_pages();
        let half_page = (ATLAS_SIZE * ATLAS_SIZE / 2) as u64;
        let needed = ((total_live / half_page) as usize + steady)
            .clamp(steady, MAX_OVERFLOW_PAGES);
        let full_count = (0..total).filter(|&p| self.shelf(p).full).count();
        if full_count >= needed || total > needed {
            let keep = needed.min(total);
            if let Some(victim) = (0..keep)
                .filter(|&p| self.shelf(p).full && (pinned_mask & (1u32 << p.min(31))) == 0)
                .min_by_key(|&p| (self.shelf(p).live_texels, self.shelf(p).age))
            {
                self.evict_page(victim);
            }
            for p in keep..total {
                if (pinned_mask & (1u32 << p.min(31))) == 0 && self.shelf(p).non_empty() {
                    self.evict_page(p);
                }
            }
            while self.page_count() > needed {
                let last = self.page_count() - 1;
                if (pinned_mask & (1u32 << last.min(31))) != 0 || self.shelf(last).non_empty() {
                    break;
                }
                self.pages.pop();
                let page_count = self.page_count();
                if self.gpu_keys.len() > page_count {
                    self.gpu_keys.truncate(page_count);
                }
            }
            self.sync_gauge();
        }
        for p in 0..self.page_count() {
            self.shelf_mut(p).end_frame();
            if (pinned_mask & (1u32 << p.min(31))) != 0 {
                self.touch(p as u16, 0);
            }
        }
    }

    /// Room for a `w`x`h` mask: its page and place. Each page's CPU copy starts at
    /// `ATLAS_CPU_START_ROWS` (256 KiB) on its first mask and doubles in row steps up to
    /// `ATLAS_SIZE` (4 MiB) as shelves fill, so a small overlay or a measure-only text system
    /// never allocates 4 MiB eagerly.
    #[doc(hidden)] pub fn alloc(&mut self, w: u32, h: u32) -> Option<(usize, u32, u32)> {
        let (page, ax, ay) = self.place(w, h)?;
        let sparse = self.backing == AtlasBacking::Gpu
            && !self.sparse(page).is_some_and(|s| s.external_data)
            && self.page_data(page).is_none_or(<[u8]>::is_empty);
        if !sparse {
            let need_rows = ay.saturating_add(h).saturating_add(1).min(ATLAS_SIZE);
            let data = if page == 0 {
                &mut self.data
            } else {
                &mut self.pages[page - 1].data
            };
            trim::ensure_rows(data, need_rows);
            self.sync_gauge();
        }
        Some((page, ax, ay))
    }

    #[doc(hidden)] pub fn place(&mut self, w: u32, h: u32) -> Option<(usize, u32, u32)> {
        if w == 0 || h == 0 || w > ATLAS_SIZE - 2 || h > ATLAS_SIZE - 2 {
            return None;
        }
        let total = self.page_count();
        for p in 0..total {
            if !self.shelf(p).full
                && let Some((x, y)) = self.shelf_mut(p).alloc(w, h)
            {
                return Some((p, x, y));
            }
        }
        // Try shelf tails on full pages for small glyphs before opening or resetting a page.
        for p in 0..total {
            if let Some((x, y)) = self.shelf_mut(p).alloc(w, h) {
                return Some((p, x, y));
            }
        }
        // Recycle an idle page (untouched in both the last frame and this frame so far).
        if let Some(p) = (0..total)
            .filter(|&p| {
                let s = self.shelf(p);
                s.used == Use::Idle && s.non_empty()
            })
            .min_by_key(|&p| self.shelf(p).age)
        {
            self.evict_page(p);
            let (x, y) = self.shelf_mut(p).alloc(w, h).unwrap();
            return Some((p, x, y));
        }
        // Once we have the steady-state page set, recycle the coldest page not touched this frame.
        if total >= self.steady_pages()
            && let Some(p) = (0..total)
                .filter(|&p| {
                    let s = self.shelf(p);
                    s.used != Use::ThisFrame && s.non_empty()
                })
                .min_by_key(|&p| (self.shelf(p).prev_live_texels, self.shelf(p).age))
        {
            self.evict_page(p);
            let (x, y) = self.shelf_mut(p).alloc(w, h).unwrap();
            return Some((p, x, y));
        }
        if total < MAX_OVERFLOW_PAGES {
            self.clock += 1;
            self.page_clock += 1;
            let epoch = self.alloc_page_gen();
            let mut page = AtlasPage::new(self.clock, epoch);
            let (x, y) = page.shelf.alloc(w, h).unwrap();
            self.pages.push(page);
            return Some((self.pages.len(), x, y));
        }
        // Every page is referenced by this frame (or pinned by a text flight). Never
        // overwrite emitted quads to satisfy a later request. Failure is not cached,
        // so the request can succeed after a subsequent frame frees capacity.
        self.missed = self.missed.wrapping_add(1);
        self.missed_this_frame = true;
        None
    }
}
