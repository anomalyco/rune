//! The glyph atlas: shelf-packed greyscale pages of glyph and icon masks, aged and evicted by
//! use, and the quads that sample them.

pub(crate) mod fill;
#[doc(hidden)]
pub mod fill_bench;
pub(crate) mod glyph_cache;
pub(crate) mod glyph_emit;
pub mod mask_cache;
mod sparse;
mod trim;
#[cfg(test)]
mod tests;

use super::*;
use fill::Residency;
pub use sparse::AtlasBacking;
use sparse::{SparsePage, clamp_rows, mark_dirty, union_rows};

pub const ATLAS_SIZE: u32 = 2048;
/// Initial CPU backing rows allocated on a glyph atlas page's first mask (2048 × 128 = 256 KiB);
/// grows in power-of-two row steps up to [`ATLAS_SIZE`] (4 MiB) as shelves fill.
pub(crate) const ATLAS_CPU_START_ROWS: u32 = 128;
pub(crate) use trim::ATLAS_GAUGE;
pub use trim::AtlasCpuResidency;

/// Looked up for every glyph of every frame, so hashed with Fx rather than SipHash.
pub(super) type GlyphMap<V> = HashMap<GlyphKey, V, std::hash::BuildHasherDefault<rune_motion::Fx>>;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct GlyphKey {
    pub(super) font: u64,
    pub(super) index: u32,
    pub(super) glyph: u32,
    pub(super) size: u32,
    pub(super) coords: u64,
    /// The x phase in sixtieths of a pixel (`coretext_match::PHASES`).
    pub(super) subpx: u8,
    /// How far down the mask is drawn, in quarters of a pixel (`glyph_emit::GLIDE_PHASES`).
    pub(super) subpy: u8,
    /// The dilation radius in device px, as f32 bits.
    pub(super) dilation: u32,
    /// The CoreGraphics pipeline's stages (`macos::smoothing::Smoothing::key`).
    pub(super) apple: u8,
    /// Synthetic oblique, in degrees (0 for none).
    pub(super) skew: u8,
    /// Synthetic bold (`synthetic_bold`).
    pub(super) bold: bool,
}

/// Key for a monochrome icon mask in the glyph atlas (static pointer or monotonic dynamic id).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct IconKey {
    pub(super) icon: IconCacheKey,
    /// Packed canvas side, 64th-px shortfall, and mirrored facing bit.
    pub(super) size: u32,
    /// Quantized `El::icon_stroke_scale` (`icon::stroke_scale::quantize`).
    pub(super) stroke_scale: u16,
}

#[derive(Clone, Copy)]
pub(super) struct AtlasGlyph {
    pub(super) x: u16,
    pub(super) y: u16,
    /// Texels wide: three a pixel for a subpixel mask (`lcd`).
    pub(super) w: u16,
    pub(super) h: u16,
    pub(super) left: i16,
    pub(super) top: i16,
    pub(super) page: u8,
    /// A subpixel mask: three coverages a pixel, red to blue.
    pub(super) lcd: bool,
}

// Keeping `lcd: bool` separate preserves its niche so `Option<AtlasGlyph>` (`Atlas::icons`) stays
// 14 B and `Residency` stays 44 B; `GlyphCache` packs masks into 12 B inside 32 B `Glyph`s.
const _: () = assert!(size_of::<AtlasGlyph>() == 14);
const _: () = assert!(size_of::<Option<AtlasGlyph>>() == 14);
const _: () = assert!(size_of::<Residency>() == 44);

impl AtlasGlyph {
    #[inline]
    pub(super) fn new(page: usize, x: u32, y: u32, w: u32, h: u32, left: i32, top: i32, lcd: bool) -> Self {
        debug_assert!(page <= usize::from(u8::MAX) && x <= ATLAS_SIZE && y <= ATLAS_SIZE && w <= ATLAS_SIZE && h <= ATLAS_SIZE);
        let clamp = |v: i32| v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        Self { x: x as u16, y: y as u16, w: w as u16, h: h as u16, left: clamp(left), top: clamp(top), page: page as u8, lcd }
    }

    #[inline]
    pub(super) fn texels(self) -> u32 { u32::from(self.w) * u32::from(self.h) }
}

/// Steady-state shelf pages (page 0 + one secondary page for ping-pong eviction).
pub(super) const MAX_STEADY_PAGES: usize = 2;
/// Hard ceiling on total glyph atlas pages if a single frame or unframed loop overflows.
pub(super) const MAX_OVERFLOW_PAGES: usize = 8;
/// Blank entries (spaces) a page eviction keeps: they sit on no page, so an eviction leaves them
/// until there are more than this, then drops them all.
pub(super) const MAX_BLANKS: usize = 2048;
/// Empty icon entries (a size or drawing that covers nothing) a page eviction keeps: they sit on
/// no page too, so an eviction leaves them until there are more than this, then drops them all.
pub(super) const MAX_EMPTY_ICONS: usize = 1024;
/// CPU byte budget for cached RGBA colour glyphs (`color_pixels`) before frame-boundary eviction.
pub(super) const COLOR_GLYPH_BUDGET: usize = 8 * 1024 * 1024;
/// Idle byte floor for `TextSystem::rest()` eviction of unshown RGBA colour glyphs.
pub(super) const COLOR_GLYPH_IDLE_BUDGET: usize = 1024 * 1024;

/// A shelf's use, relative to the frame now in progress: `LastFrame` means it drew a frame ago
/// and has not been asked for anything since.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Use {
    /// Untouched in both the last frame and this one.
    #[default]
    Idle,
    /// Touched in the last frame, not yet in this one.
    LastFrame,
    /// Touched in this frame.
    ThisFrame,
}

struct Shelf {
    x: u32,
    y: u32,
    h: u32,
    used: Use,
    full: bool,
    evicted: bool,
    age: u64,
    pub(super) live_texels: u32,
}

impl Shelf {
    fn new(age: u64) -> Self {
        Shelf { x: 1, y: 1, h: 0, used: Use::Idle, full: false, evicted: false, age, live_texels: 0 }
    }

    fn reset(&mut self, age: u64) {
        *self = Self::new(age);
    }

    fn non_empty(&self) -> bool {
        self.x > 1 || self.y > 1 || self.h > 0
    }

    /// Rows `[0, y1)` holding every glyph placed since the last reset, with the gutter below.
    fn used_rows(&self) -> Option<(u32, u32)> {
        self.non_empty().then(|| (0, (self.y + self.h + 1).min(ATLAS_SIZE)))
    }

    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if self.x + w + 1 > ATLAS_SIZE {
            self.y += self.h + 1;
            self.x = 1;
            self.h = 0;
        }
        if self.y + h + 1 > ATLAS_SIZE {
            self.full = true;
            return None;
        }
        let pos = (self.x, self.y);
        self.x += w + 1;
        self.h = self.h.max(h);
        Some(pos)
    }

    fn touch(&mut self, texels: u32) {
        self.used = Use::ThisFrame;
        self.live_texels = self.live_texels.saturating_add(texels);
    }

    fn end_frame(&mut self) {
        self.used = match self.used {
            Use::ThisFrame => Use::LastFrame,
            Use::Idle | Use::LastFrame => Use::Idle,
        };
        self.live_texels = 0;
    }
}

pub struct AtlasPage {
    pub data: Vec<u8>,
    /// Rows `[y0, y1)` changed since the last upload.
    pub dirty: Option<(u32, u32)>,
    /// Tracked dirty rect `(x0, y0, x1, y1)` for writes made by this atlas (`None` when widened).
    dirty_rect: Option<(u32, u32, u32, u32)>,
    shelf: Shelf,
    sparse: SparsePage,
    /// Monotonic eviction generation for this page, so reusable animated slots detect resets.
    pub(super) epoch: u64,
}

impl AtlasPage {
    pub(super) fn new(age: u64, epoch: u64) -> Self {
        AtlasPage {
            data: Vec::new(),
            dirty: None,
            dirty_rect: None,
            shelf: Shelf::new(age),
            sparse: SparsePage::default(),
            epoch,
        }
    }
}

pub(super) enum Rasterized {
    Empty,
    Placed(AtlasGlyph),
    Unplaced,
}

/// One glyph to draw: device-pixel rect, atlas origin, brush and source byte (for reveals).
#[derive(Clone, Copy, Debug)]
pub struct GlyphQuad {
    pub rect: [f32; 4],
    /// Atlas origin with the page packed into y (`page * ATLAS_SIZE + y`).
    /// Use [`Self::atlas_page`] and [`Self::atlas_uv`] when sampling an atlas page directly.
    pub uv: [f32; 2],
    pub ink: u32,
    pub byte: u32,
    /// A colour glyph (emoji) drawn from [`TextSystem::color_glyph`] instead of the alpha
    /// atlas: 0 for none, else its index plus one.
    pub color: u32,
    /// A glyph drawn straight from its outline instead of the atlas (`uv` unused).
    pub outline: Option<super::Outline>,
    /// A subpixel mask, three texels a pixel (`FontSmoothing::WindfoilRgb`, `ClearType`).
    pub lcd: bool,
}

impl GlyphQuad {
    /// Alpha atlas page. Placements remain valid until the next frame begins.
    pub fn atlas_page(&self) -> usize { self.uv[1] as usize / ATLAS_SIZE as usize }

    /// Pixel origin within [`Self::atlas_page`], without the packed page index.
    pub fn atlas_uv(&self) -> [f32; 2] {
        [self.uv[0], self.uv[1] - (self.atlas_page() * ATLAS_SIZE as usize) as f32]
    }
}

/// A colour glyph's RGBA image (`GlyphQuad::color`) and its placement around the pen (device px).
#[derive(Clone, Copy)]
pub(super) struct ColorGlyph {
    pub(super) index: u32,
    pub(super) used: bool,
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) w: u32,
    pub(super) h: u32,
}

impl ColorGlyph {
    /// The quad for a resting pen at `[x, y]`, rounded at rest, then moved by `glide`
    /// (the image draws filtered).
    pub(super) fn quad(&self, x: f32, y: f32, glide: [f32; 2], ink: u32, byte: u32) -> GlyphQuad {
        let rect = [
            x.round() + self.left as f32 + glide[0],
            y.round() - self.top as f32 + glide[1],
            self.w as f32,
            self.h as f32,
        ];
        GlyphQuad { rect, uv: [0.0, 0.0], ink, byte, color: self.index, outline: None, lcd: false }
    }
}

pub struct Atlas {
    /// Page 0's flat CPU shadow (empty until a CPU mask in `AtlasBacking::Cpu`; released to
    /// 0 B in `AtlasBacking::Gpu`).
    pub data: Vec<u8>,
    /// Rows `[y0, y1)` changed since the last upload.
    pub dirty: Option<(u32, u32)>,
    /// Tracked dirty rect `(x0, y0, x1, y1)` for writes made by this atlas (`None` when widened).
    dirty_rect: Option<(u32, u32, u32, u32)>,
    /// `(node_id, signature)` of `El::cache` targets currently resident in the GPU renderer.
    #[doc(hidden)]
    pub resident_caches: HashMap<u64, u64>,
    #[doc(hidden)]
    pub resident_cache_tiles: HashMap<u64, (u64, u32, [u32; 2], Vec<u64>)>,
    /// Secondary and overflow shelf pages (`page >= 1` lives at `pages[page - 1]`).
    #[doc(hidden)]
    pub pages: Vec<AtlasPage>,
    pub(crate) resets: u64,
    pub(crate) rasterized: u64,
    missed: u64,
    missed_this_frame: bool,
    shelf: Shelf,
    backing: AtlasBacking,
    sparse: SparsePage,
    page0_gen: u64,
    /// Monotonic atlas-wide page generation counter so popped and recreated overflow pages never
    /// collide with stale reusable slot handles (`SlotEntry`).
    next_page_gen: u64,
    /// Monotonic counter incremented each time the renderer consumes dirty atlas rows
    /// (`rows_uploaded`), so double-buffered animated slots detect missed drawables per slot
    /// without horizontal shelf aliasing.
    pub(super) upload_gen: u64,
    pub(super) clock: u64,
    pub(super) map: GlyphMap<Residency>,
    /// False only when no entry in `map` is GPU-only (`Residency::Pending`, `Filled`, or
    /// `GpuMask`), so a CPU row upload has nothing to refill or evict (`rows_uploaded`). Set by
    /// `reserve`, the one way an entry becomes one; cleared when a scan finds none.
    pub(super) outline_fills: bool,
    /// Text draws subpixel masks this frame: the renderer blends by channel
    /// (`FontSmoothing::lcd`).
    #[doc(hidden)]
    pub lcd: bool,
    /// Text asks for subpixel masks (`FontSmoothing::lcd` of the mode asked for), though it may
    /// draw grayscale until the renderer's subpixel pipeline is built: the renderer builds it then.
    #[doc(hidden)]
    pub lcd_wanted: bool,
    /// Per page, the entries whose GPU fill is queued (`atlas_fill.rs`).
    pub(super) fills: Vec<Vec<GlyphKey>>,
    pub(super) icons: HashMap<IconKey, Option<AtlasGlyph>>,
    /// Explicit lifecycle machine tracking settled Windfoil outlines for GPU compaction.
    pub(super) outline_epoch: fill::OutlineEpochState,
    /// Glyph outlines drawn straight on the GPU, uploaded with the pages.
    #[doc(hidden)]
    pub outlines: super::outline::OutlineStore,
    pub(super) gauge: procwatch::Lease,
}

impl Atlas {
    /// Marks every used row (and any explicit rows still pending in `dirty`) for upload (a new
    /// texture, e.g. after the window's format changed).
    pub fn invalidate(&mut self) {
        self.resend_rows();
        self.resident_caches.clear();
        self.resident_cache_tiles.clear();
        self.invalidate_outlines();
    }

    /// Marks the rows the shelves have placed glyphs in, and any explicit rows still pending, for
    /// upload at full width, to a texture that's new or lost its writes. Rows below them hold
    /// nothing a glyph samples and a new texture starts zeroed, so the never-touched rest of each
    /// 4 MiB page is neither read (a page fault per 4 KiB) nor copied. Same as
    /// [`Self::widen_dirty_rows`].
    #[doc(hidden)]
    pub fn resend_rows(&mut self) {
        self.widen_dirty_rows();
    }

    /// Marks `page`'s used rows, and its explicit rows still pending, for upload at full width,
    /// to a texture that's new or lost its writes. Only that page's content is superseded, so the
    /// other pages keep what they uploaded.
    #[doc(hidden)]
    pub fn resend_page(&mut self, page: usize) {
        let gpu = self.backing == AtlasBacking::Gpu;
        if page == 0 {
            self.dirty = union_rows(self.dirty, self.shelf.used_rows());
            self.dirty_rect = None;
            self.sparse.resent_by_atlas = true;
            if self.dirty.is_some() && (gpu || self.sparse.has_masks()) {
                self.sparse.full_resend = true;
            }
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            p.dirty = union_rows(p.dirty, p.shelf.used_rows());
            p.dirty_rect = None;
            p.sparse.resent_by_atlas = true;
            if p.dirty.is_some() && (gpu || p.sparse.has_masks()) {
                p.sparse.full_resend = true;
            }
        }
    }

    /// Marks every placed row dirty at full width while preserving pending explicit rows.
    #[doc(hidden)]
    pub fn widen_dirty_rows(&mut self) {
        for page in 0..self.page_count() {
            self.resend_page(page);
        }
    }

    /// Marks rectangle `(x0, y0, x1, y1)` on `page` dirty for upload (`cpu_boot::fill_masks`
    /// filling masks in the page's CPU copy). Updates both `dirty` (rows) and the tracked
    /// rectangle so the next upload sends only the changed columns unless `dirty` was already
    /// widened outside the atlas.
    #[doc(hidden)]
    pub fn mark_dirty_rect(&mut self, page: usize, rect: (u32, u32, u32, u32)) {
        let (x0, y0, x1, y1) = (
            rect.0.min(ATLAS_SIZE),
            rect.1.min(ATLAS_SIZE),
            rect.2.min(ATLAS_SIZE),
            rect.3.min(ATLAS_SIZE),
        );
        if x1 <= x0 || y1 <= y0 { return; }
        let (dirty, dirty_rect) = if page == 0 {
            (&mut self.dirty, &mut self.dirty_rect)
        } else {
            let Some(p) = self.pages.get_mut(page - 1) else { return };
            (&mut p.dirty, &mut p.dirty_rect)
        };
        mark_dirty(dirty, dirty_rect, (x0, y0, x1, y1));
    }

    /// Page `page`'s changed rectangle since the last upload, `(x0, y0, x1, y1)`, consuming it.
    /// The rectangle is as wide as this atlas's own writes; when `dirty` was set from outside
    /// (a caller replacing the CPU copy) its rows go up at full width, since only the rows are
    /// known.
    #[doc(hidden)]
    pub fn take_dirty_rect(&mut self, page: usize) -> Option<(u32, u32, u32, u32)> {
        if self.page_data(page).is_some_and(|d| !d.is_empty()) {
            self.merge_sparse_into_cpu_page(page);
        }
        let (data_non_empty, dirty, dirty_rect, shelf, sparse) = if page == 0 {
            (!self.data.is_empty(), &mut self.dirty, &mut self.dirty_rect, &mut self.shelf, &mut self.sparse)
        } else {
            let p = self.pages.get_mut(page - 1)?;
            (!p.data.is_empty(), &mut p.dirty, &mut p.dirty_rect, &mut p.shelf, &mut p.sparse)
        };
        let (raw_y0, raw_y1) = dirty.take()?;
        let tracked = dirty_rect.take();
        let resent = std::mem::take(&mut sparse.resent_by_atlas);
        sparse.full_resend = false;
        if tracked.is_none() && !shelf.non_empty() {
            shelf.evicted = false;
        }
        let matched = tracked.filter(|&(_, ry0, _, ry1)| (ry0, ry1) == (raw_y0, raw_y1));
        if data_non_empty && (!shelf.non_empty() || (matched.is_none() && !resent)) {
            sparse.external_data = true;
        }
        let (y0, y1) = clamp_rows(Some((raw_y0, raw_y1)))?;
        Some(match matched {
            Some((x0, _, x1, _)) if x0 < x1 => (x0, y0, x1, y1),
            _ => (0, y0, ATLAS_SIZE, y1),
        })
    }

    /// Rows of `page` its shelves have placed masks in, with the gutter below, and its explicit
    /// rows still pending (clamped to [`ATLAS_SIZE`]): what a texture of that page must hold.
    #[doc(hidden)]
    pub fn page_rows(&self, page: usize) -> u32 {
        let (used, dirty) = if page == 0 {
            (self.shelf.used_rows(), self.dirty)
        } else if let Some(p) = self.pages.get(page - 1) {
            (p.shelf.used_rows(), p.dirty)
        } else {
            return 0;
        };
        union_rows(dirty, used).map_or(0, |(_, y1)| y1)
    }

    /// Number of allocated 2048×2048 shelf pages (at least 1).
    pub fn page_count(&self) -> usize {
        1 + self.pages.len()
    }

    /// Alpha texels for a page returned by [`GlyphQuad::atlas_page`].
    pub fn page_data(&self, page: usize) -> Option<&[u8]> {
        if page == 0 { Some(&self.data) } else { self.pages.get(page - 1).map(|p| p.data.as_slice()) }
    }

    /// Number of shelf page resets since the atlas was created.
    pub fn resets(&self) -> u64 {
        self.resets
    }

    /// Number of glyphs and icons placed into the atlas since creation.
    pub fn rasterized(&self) -> u64 {
        self.rasterized
    }

    /// Number of capacity-overflow glyph/icon placements (`Unplaced`) since creation.
    #[doc(hidden)]
    #[inline]
    pub fn missed(&self) -> u64 { self.missed }

    /// Whether any glyph/icon placement overflowed (`Unplaced`) in the current frame.
    #[doc(hidden)]
    #[inline]
    pub fn missed_this_frame(&self) -> bool { self.missed_this_frame }

    /// Rasterized glyph entries, for tests that bound the atlas.
    #[doc(hidden)]
    pub fn glyph_entries(&self) -> usize { self.map.len() }

    #[doc(hidden)]
    pub fn new() -> Self {
        Atlas { outlines: Default::default(), ..Self::empty() }
    }

    /// An unallocated placeholder atlas, for [`TextSystem::empty`].
    pub(crate) fn empty() -> Self {
        Atlas {
            // Made with the first mask (`alloc`).
            data: Vec::new(),
            dirty: None,
            dirty_rect: None,
            resident_caches: HashMap::new(),
            resident_cache_tiles: HashMap::new(),
            pages: Vec::new(),
            resets: 0,
            rasterized: 0,
            missed: 0,
            missed_this_frame: false,
            shelf: Shelf::new(1),
            backing: AtlasBacking::Cpu,
            sparse: SparsePage::default(),
            page0_gen: 1,
            next_page_gen: 2,
            upload_gen: 0,
            clock: 1,
            map: GlyphMap::default(),
            outline_fills: false,
            lcd: false,
            lcd_wanted: false,
            fills: Vec::new(),
            icons: HashMap::new(),
            outline_epoch: fill::OutlineEpochState::Empty,
            outlines: super::outline::OutlineStore::empty(),
            gauge: procwatch::Lease::empty(&ATLAS_GAUGE),
        }
    }

    fn shelf(&self, page: usize) -> &Shelf {
        if page == 0 { &self.shelf } else { &self.pages[page - 1].shelf }
    }

    pub(super) fn shelf_mut(&mut self, page: usize) -> &mut Shelf {
        if page == 0 { &mut self.shelf } else { &mut self.pages[page - 1].shelf }
    }

    pub(super) fn touch(&mut self, page: u16, texels: u32) {
        if page == 0 {
            self.shelf.touch(texels);
        } else if let Some(p) = self.pages.get_mut(page as usize - 1) {
            p.shelf.touch(texels);
        }
    }

    fn alloc_page_gen(&mut self) -> u64 {
        let id = self.next_page_gen;
        self.next_page_gen = self.next_page_gen.wrapping_add(1).max(1);
        id
    }

    pub(super) fn evict_page(&mut self, page: usize) {
        let (mut blanks, mut outline_fills) = (0, false);
        self.map.retain(|_, v| {
            let keep = v.mask().is_none_or(|g| usize::from(g.page) != page);
            if keep {
                blanks += matches!(v, Residency::Blank) as usize;
                outline_fills |= v.outline_filled();
            }
            keep
        });
        if blanks > MAX_BLANKS {
            self.map.retain(|_, v| !matches!(v, Residency::Blank));
        }
        self.outline_fills = outline_fills;
        if let Some(queue) = self.fills.get_mut(page) { queue.clear(); }
        let mut empty_icons = 0;
        self.icons.retain(|_, v| {
            let keep = v.is_none_or(|g| usize::from(g.page) != page);
            if keep && v.is_none() { empty_icons += 1; }
            keep
        });
        if empty_icons > MAX_EMPTY_ICONS {
            self.icons.retain(|_, v| v.is_some());
        }
        self.clock += 1;
        self.resets += 1;
        let age = self.clock;
        let next_gen = self.alloc_page_gen();
        if page == 0 {
            self.dirty = None;
            self.dirty_rect = None;
            self.shelf.reset(age);
            self.shelf.evicted = true;
            self.sparse.clear_and_free();
            self.page0_gen = next_gen;
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            p.dirty = None;
            p.dirty_rect = None;
            p.shelf.reset(age);
            p.shelf.evicted = true;
            p.sparse.clear_and_free();
            p.epoch = next_gen;
        }
        self.sync_gauge();
    }

    pub(super) fn page_gen(&self, page: u16) -> u64 {
        if page == 0 {
            self.page0_gen
        } else {
            self.pages.get(page as usize - 1).map_or(0, |p| p.epoch)
        }
    }

    pub(crate) fn begin_frame_with_pins(&mut self, pinned_mask: u32, pin_outlines: bool) {
        self.missed_this_frame = false;
        self.begin_outline_frame(pin_outlines);
        let total = self.page_count();
        let total_live: u64 = (0..total).map(|p| self.shelf(p).live_texels as u64).sum();
        let half_page = (ATLAS_SIZE * ATLAS_SIZE / 2) as u64;
        let needed = ((total_live / half_page) as usize + MAX_STEADY_PAGES)
            .clamp(MAX_STEADY_PAGES, MAX_OVERFLOW_PAGES);
        let full_count = (0..total).filter(|&p| self.shelf(p).full).count();
        if full_count >= needed || total > needed {
            let keep = needed.min(total);
            if let Some(oldest) = (0..keep)
                .filter(|&p| self.shelf(p).full && (pinned_mask & (1u32 << p.min(31))) == 0)
                .min_by_key(|&p| self.shelf(p).age)
            {
                self.evict_page(oldest);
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
    pub(super) fn alloc(&mut self, w: u32, h: u32) -> Option<(usize, u32, u32)> {
        let (page, ax, ay) = self.place(w, h)?;
        let sparse = self.backing == AtlasBacking::Gpu
            && !self.sparse(page).is_some_and(|s| s.external_data)
            && self.page_data(page).is_none_or(<[u8]>::is_empty);
        if !sparse {
            let need_rows = (ay + h + 1).min(ATLAS_SIZE);
            let data = if page == 0 { &mut self.data } else { &mut self.pages[page - 1].data };
            trim::ensure_rows(data, need_rows);
            self.sync_gauge();
        }
        Some((page, ax, ay))
    }

    pub(super) fn place(&mut self, w: u32, h: u32) -> Option<(usize, u32, u32)> {
        if w == 0 || h == 0 || w + 2 > ATLAS_SIZE || h + 2 > ATLAS_SIZE {
            return None;
        }
        let total = self.page_count();
        for p in 0..total {
            if !self.shelf(p).full && let Some((x, y)) = self.shelf_mut(p).alloc(w, h) {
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
        // Once we have the steady-state page pair, recycle the oldest page not touched this frame.
        if total >= MAX_STEADY_PAGES
            && let Some(p) = (0..total)
                .filter(|&p| {
                    let s = self.shelf(p);
                    s.used != Use::ThisFrame && s.non_empty()
                })
                .min_by_key(|&p| self.shelf(p).age)
        {
            self.evict_page(p);
            let (x, y) = self.shelf_mut(p).alloc(w, h).unwrap();
            return Some((p, x, y));
        }
        if total < MAX_OVERFLOW_PAGES {
            self.clock += 1;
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

    pub(super) fn put(&mut self, w: u32, h: u32, src: &[u8], left: i32, top: i32) -> Option<AtlasGlyph> {
        let (page, ax, ay) = self.alloc(w, h)?;
        let gpu = self.backing == AtlasBacking::Gpu;
        let (data, dirty, dirty_rect, sparse) = if page == 0 {
            (&mut self.data, &mut self.dirty, &mut self.dirty_rect, &mut self.sparse)
        } else {
            let p = &mut self.pages[page - 1];
            (&mut p.data, &mut p.dirty, &mut p.dirty_rect, &mut p.sparse)
        };
        let (y0, y1) = (ay - 1, ay + h + 1);
        if gpu && !sparse.external_data && data.is_empty() {
            sparse.push(ax, ay, w, h, false, src);
            *dirty = union_rows(*dirty, Some((y0, y1)));
            self.sync_gauge();
        } else {
            // Zero the 1px border around `[ax..ax+w, ay..ay+h]` without zeroing the full page.
            let x0 = (ax - 1) as usize;
            let x1 = (ax + w + 1) as usize;
            let top_row = (ay - 1) as usize * ATLAS_SIZE as usize;
            data[top_row + x0..top_row + x1].fill(0);
            for row in 0..h {
                let s = &src[(row * w) as usize..((row + 1) * w) as usize];
                let line = (ay + row) as usize * ATLAS_SIZE as usize;
                data[line + x0] = 0;
                data[line + ax as usize..line + (ax + w) as usize].copy_from_slice(s);
                data[line + (ax + w) as usize] = 0;
            }
            let bot_row = (ay + h) as usize * ATLAS_SIZE as usize;
            data[bot_row + x0..bot_row + x1].fill(0);
            sparse.record_cpu_slot(ax, ay, w, h, false);
            mark_dirty(dirty, dirty_rect, (x0 as u32, y0, x1 as u32, y1));
            self.sync_gauge();
        }
        self.rasterized += 1;
        self.touch(page as u16, w * h);
        Some(AtlasGlyph::new(page, ax, ay, w, h, left, top, false))
    }

    /// Borrow of this atlas restricted to in-place icon slot updates (`loop_step`).
    /// By construction, exposes no allocation or eviction methods and never touches `live_texels`.
    pub(super) fn in_place(&mut self) -> InPlaceAtlas<'_> {
        InPlaceAtlas(self)
    }

    /// Allocates a `(px + 2) × (px + 2)` icon slot with a 1-texel transparent apron around `cov`
    /// (`px × px`), returning its placement and page eviction generation for later in-place reuse.
    pub(super) fn put_bordered(&mut self, px: u32, cov: &[u8]) -> Option<(AtlasGlyph, u64)> {
        let side = px + 2;
        let (page, ax, ay) = self.alloc(side, side)?;
        let epoch = self.page_gen(page as u16);
        let slot = AtlasGlyph::new(page, ax, ay, side, side, 0, 0, false);
        let record_cpu = !(self.backing == AtlasBacking::Gpu
            && !self.sparse(page).is_some_and(|s| s.external_data)
            && self.page_data(page).is_none_or(<[u8]>::is_empty));
        if record_cpu {
            if page == 0 { self.sparse.record_cpu_slot(ax, ay, px, px, true); }
            else { self.pages[page - 1].sparse.record_cpu_slot(ax, ay, px, px, true); }
            self.sync_gauge();
        }
        self.write_bordered_pixels(slot, px, cov);
        self.touch(u16::from(slot.page), side * side);
        self.rasterized += 1;
        Some((slot, epoch))
    }

    /// Rewrites an existing `(px + 2) × (px + 2)` bordered icon slot in place if its page has not
    /// been evicted since allocation. Marks only the slot's row band dirty on the glyph atlas.
    pub(super) fn write_bordered(&mut self, slot: AtlasGlyph, page_gen: u64, px: u32, cov: &[u8]) -> bool {
        if u32::from(slot.w) != px + 2 || u32::from(slot.h) != px + 2 || self.page_gen(u16::from(slot.page)) != page_gen {
            return false;
        }
        self.write_bordered_pixels(slot, px, cov);
        self.touch(u16::from(slot.page), slot.texels());
        true
    }

    pub(super) fn write_bordered_pixels(&mut self, slot: AtlasGlyph, px: u32, cov: &[u8]) {
        self.write_bordered_pixels_inner(slot, px, cov);
    }
}

/// Restricted borrow of [`Atlas`] for `loop_step` in-place animated icon updates.
/// By construction, it has no `alloc`, `place`, `put_bordered`, `evict_page`, or `touch` methods,
/// so `loop_step` can never allocate in or evict from the glyph atlas or inflate `live_texels`.
pub(super) struct InPlaceAtlas<'a>(&'a mut Atlas);

impl InPlaceAtlas<'_> {
    pub(super) fn page_gen(&self, page: u16) -> u64 { self.0.page_gen(page) }
    pub(super) fn upload_gen(&self) -> u64 { self.0.upload_gen }
    pub(super) fn write_bordered(&mut self, slot: AtlasGlyph, page_gen: u64, px: u32, cov: &[u8]) -> bool {
        if u32::from(slot.w) != px + 2 || u32::from(slot.h) != px + 2 || self.0.page_gen(u16::from(slot.page)) != page_gen {
            return false;
        }
        self.0.write_bordered_pixels(slot, px, cov);
        true
    }
}
