//! The glyph atlas: shelf-packed greyscale pages of glyph and icon masks, aged and evicted by
//! use, and the quads that sample them.

#[doc(hidden)] pub mod cache_gauge;
#[doc(hidden)] pub mod external;
#[doc(hidden)] pub mod fill;
#[doc(hidden)]
pub mod fill_bench;
pub mod mask_cache;
#[doc(hidden)] pub mod place;
#[doc(hidden)]
pub mod shelf;
#[doc(hidden)]
pub mod sparse;
#[cfg(test)]
mod evict_gen_tests;
#[cfg(test)]
mod fill_index_fast_tests;
#[cfg(test)]
mod steady_pages_tests;
#[doc(hidden)]
pub mod trim;

use super::*;
use fill::Residency;
use shelf::Shelf;
pub use sparse::AtlasBacking;
use sparse::{SparsePage, clamp_rows, mark_dirty, union_rows};

pub use rune_paint::atlas::ATLAS_SIZE;
/// Monotonic unique identity generator for each [`Atlas`] instance (`0` is reserved as unowned).
static NEXT_ATLAS_OWNER_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Initial CPU backing rows allocated on a glyph atlas page's first mask (2048 × 128 = 256 KiB);
/// grows in power-of-two row steps up to [`ATLAS_SIZE`] (4 MiB) as shelves fill.
#[doc(hidden)] pub const ATLAS_CPU_START_ROWS: u32 = 128;
#[doc(hidden)] pub use trim::ATLAS_GAUGE;
pub use trim::AtlasCpuResidency;

/// Looked up for every glyph of every frame, so hashed with Fx rather than SipHash.
#[doc(hidden)] pub type GlyphMap<V> = HashMap<GlyphKey, V, std::hash::BuildHasherDefault<rune_motion::Fx>>;

/// 32-byte packed glyph atlas key (`4 × u64` FxHash): `font`, `coords`, `size|dilation`,
/// and `meta` (`glyph:24 | index:16 | subpx:6 | subpy:2 | apple:8 | skew:6 | bold:1 | color:1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct GlyphKey {
    #[doc(hidden)] pub font: u64,
    #[doc(hidden)] pub coords: u64,
    #[doc(hidden)] pub size: u32,
    #[doc(hidden)] pub dilation: u32,
    meta: u64,
}
const _: () = assert!(size_of::<GlyphKey>() == 32);
impl std::hash::Hash for GlyphKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Hash rotated `meta` first so `subpx`/`subpy`/`apple`/`skew`/`bold`/`color` mix through
        // 3 subsequent `Fx` rounds into the low bucket bits as well as top SwissTable tag bits.
        state.write_u64(self.meta.rotate_left(32));
        state.write_u64(self.font);
        state.write_u64(self.coords);
        state.write_u64(u64::from(self.size) | (u64::from(self.dilation) << 32));
    }
}

/// Key for a monochrome icon mask in the glyph atlas (static pointer or monotonic dynamic id).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct IconKey {
    #[doc(hidden)] pub icon: IconCacheKey,
    /// Packed canvas side, 64th-px shortfall, and mirrored facing bit.
    #[doc(hidden)] pub size: u32,
    /// Quantized `El::icon_stroke_scale` (`icon::stroke_scale::quantize`).
    #[doc(hidden)] pub stroke_scale: u16,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct AtlasGlyph {
    #[doc(hidden)] pub x: u16,
    #[doc(hidden)] pub y: u16,
    /// Texels wide: three a pixel for a subpixel mask (`lcd`).
    #[doc(hidden)] pub w: u16,
    #[doc(hidden)] pub h: u16,
    #[doc(hidden)] pub left: i16,
    #[doc(hidden)] pub top: i16,
    #[doc(hidden)] pub page: u8,
    /// A subpixel mask: three coverages a pixel, red to blue.
    #[doc(hidden)] pub lcd: bool,
}

// Keeping `lcd: bool` separate preserves its niche so `Option<AtlasGlyph>` (`Atlas::icons`) stays
// 14 B and `Residency` stays 44 B; inline `BrokenParagraph` packs masks into 8 B `Cell<PackedMask>` slots.
const _: () = assert!(size_of::<AtlasGlyph>() == 14);
const _: () = assert!(size_of::<Option<AtlasGlyph>>() == 14);
const _: () = assert!(size_of::<Residency>() == 44);

impl AtlasGlyph {
    #[inline]
    #[doc(hidden)] pub fn new(page: usize, x: u32, y: u32, w: u32, h: u32, left: i32, top: i32, lcd: bool) -> Self {
        debug_assert!(
            page <= usize::from(u8::MAX) && x <= ATLAS_SIZE && y <= ATLAS_SIZE && w <= ATLAS_SIZE && h <= ATLAS_SIZE
        );
        let clamp = |v: i32| v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        Self {
            x: x as u16,
            y: y as u16,
            w: w as u16,
            h: h as u16,
            left: clamp(left),
            top: clamp(top),
            page: page as u8,
            lcd,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn texels(self) -> u32 {
        u32::from(self.w) * u32::from(self.h)
    }
}

/// Steady-state shelf pages for non-`wasm32` grayscale atlases (page 0 + three secondary pages),
/// keeping hot UI chrome and recent scrolling/code views warm across frames without thrashing.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const MAX_STEADY_PAGES: usize = 4;
/// Steady-state shelf pages for `wasm32` grayscale atlases (page 0 + one secondary page,
/// keeping browser VRAM bounded).
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub const MAX_STEADY_PAGES: usize = 2;
/// Steady-state shelf pages for non-`wasm32` LCD atlases (3× subpixel mask width: keeps active UI
/// chrome and recent views warm on four surviving pages while recycling the coldest fifth page).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const MAX_STEADY_PAGES_LCD: usize = 5;
/// Steady-state shelf pages for `wasm32` LCD atlases (keeps browser VRAM bounded).
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub const MAX_STEADY_PAGES_LCD: usize = MAX_STEADY_PAGES;
/// Hard ceiling on total glyph atlas pages if a single frame or unframed loop overflows.
#[doc(hidden)]
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_OVERFLOW_PAGES: usize = 8;
/// Hard ceiling on total glyph atlas pages on `wasm32` (4 pages = 16 MiB max R8Unorm).
#[doc(hidden)]
#[cfg(target_arch = "wasm32")]
pub const MAX_OVERFLOW_PAGES: usize = 4;
/// Blank entries (spaces) a page eviction keeps: they sit on no page, so an eviction leaves them
/// until there are more than this, then drops them all.
#[doc(hidden)] pub const MAX_BLANKS: usize = 2048;
/// Empty icon entries (a size or drawing that covers nothing) a page eviction keeps: they sit on
/// no page too, so an eviction leaves them until there are more than this, then drops them all.
#[doc(hidden)] pub const MAX_EMPTY_ICONS: usize = 1024;
/// CPU byte budget for cached RGBA colour glyphs (`color_pixels`) before frame-boundary eviction.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const COLOR_GLYPH_BUDGET: usize = 8 * 1024 * 1024;
/// CPU byte budget for cached RGBA colour glyphs (`color_pixels`) on `wasm32` (3 MiB).
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub const COLOR_GLYPH_BUDGET: usize = 3 * 1024 * 1024;
/// Idle byte floor for `TextSystem::rest()` eviction of unshown RGBA colour glyphs.
#[doc(hidden)] pub const COLOR_GLYPH_IDLE_BUDGET: usize = 1024 * 1024;

pub struct AtlasPage {
    pub data: Vec<u8>,
    /// Rows `[y0, y1)` changed since the last upload.
    pub dirty: Option<(u32, u32)>,
    /// Tracked dirty rect `(x0, y0, x1, y1)` for writes made by this atlas (`None` when widened).
    dirty_rect: Option<(u32, u32, u32, u32)>,
    shelf: Shelf,
    #[doc(hidden)]
    pub sparse: SparsePage,
    /// Monotonic eviction generation for this page, so reusable animated slots detect resets.
    #[doc(hidden)] pub epoch: u64,
    /// Monotonic per-page content revision bumped on every mask write/fill reservation.
    #[doc(hidden)] pub content_rev: u64,
    /// Latest `content_rev` whose pending uploads and GPU fills were all drained from this page.
    #[doc(hidden)] pub drained_rev: u64,
}

impl AtlasPage {
    #[doc(hidden)] pub fn new(age: u64, epoch: u64) -> Self {
        AtlasPage {
            data: Vec::new(),
            dirty: None,
            dirty_rect: None,
            shelf: Shelf::new(age),
            sparse: SparsePage::default(),
            epoch,
            content_rev: 0,
            drained_rev: 0,
        }
    }
}

#[doc(hidden)] pub enum Rasterized {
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
    pub fn atlas_page(&self) -> usize {
        self.uv[1] as usize / ATLAS_SIZE as usize
    }

    /// Pixel origin within [`Self::atlas_page`], without the packed page index.
    pub fn atlas_uv(&self) -> [f32; 2] {
        [self.uv[0], self.uv[1] - (self.atlas_page() * ATLAS_SIZE as usize) as f32]
    }
}

/// A colour glyph's RGBA image (`GlyphQuad::color`) and its placement around the pen (device px).
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ColorGlyph {
    #[doc(hidden)] pub index: u32,
    #[doc(hidden)] pub used: bool,
    #[doc(hidden)] pub left: i32,
    #[doc(hidden)] pub top: i32,
    #[doc(hidden)] pub w: u32,
    #[doc(hidden)] pub h: u32,
}

impl ColorGlyph {
    /// The quad for a resting pen at `[x, y]`, rounded at rest, then moved by `glide`
    /// (the image draws filtered).
    #[doc(hidden)] pub fn quad(&self, x: f32, y: f32, glide: [f32; 2], ink: u32, byte: u32) -> GlyphQuad {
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
    pub resident_caches: rune_core::HashMap<u64, u64>,
    #[doc(hidden)]
    pub resident_cache_tiles: rune_core::HashMap<u64, (u64, u32, [u32; 2], Vec<u64>)>,
    /// Secondary and overflow shelf pages (`page >= 1` lives at `pages[page - 1]`).
    #[doc(hidden)]
    pub pages: Vec<AtlasPage>,
    /// Unique monotonic identity for this atlas instance so inline [`BrokenParagraph`] masks
    /// never reuse placements or color indices across distinct [`TextSystem`] instances.
    #[doc(hidden)] pub owner_id: u64,
    #[doc(hidden)] pub resets: u64,
    #[doc(hidden)] pub rasterized: u64,
    missed: u64,
    missed_this_frame: bool,
    shelf: Shelf,
    backing: AtlasBacking,
    #[doc(hidden)]
    pub sparse: SparsePage,
    page0_gen: u64,
    page0_rev: u64,
    page0_drained_rev: u64,
    /// Monotonic counter incremented each time the renderer consumes dirty atlas rows
    /// (`rows_uploaded`), so double-buffered animated slots detect missed drawables per slot
    /// without horizontal shelf aliasing.
    #[doc(hidden)] pub upload_gen: u64,
    #[doc(hidden)] pub clock: u64,
    /// Portion of `clock` bumps caused solely by single-page eviction or overflow-page creation;
    /// `clock.wrapping_sub(page_clock)` advances only on global/non-page invalidations.
    #[doc(hidden)] pub page_clock: u64,
    #[doc(hidden)] pub map: GlyphMap<Residency>,
    /// False only when no entry in `map` is GPU-only (`Residency::Pending`, `Filled`, or
    /// `GpuMask`), so a CPU row upload has nothing to refill or evict (`rows_uploaded`). Set by
    /// `reserve`, the one way an entry becomes one; cleared when a scan finds none.
    #[doc(hidden)] pub outline_fills: bool,
    /// CoreGraphics pipeline that rasterized CG-hinted GPU masks in `map`, or `Mixed` if more
    /// than one pipeline contributed before the atlas cleared.
    #[doc(hidden)] pub cg_hint_pipeline: fill::CgHintPipeline,
    /// Per-page count of GPU-only entries (`Residency::Pending`, `Filled`, or `GpuMask`) in
    /// `map`, maintained in O(1) so `rows_uploaded` and `has_gpu_masks_on_page` skip clean pages.
    #[doc(hidden)] pub gpu_only_counts: [u32; MAX_OVERFLOW_PAGES],
    /// Per-page count of settled GPU-only masks (`Residency::GpuMask`) in `map`.
    pub(crate) gpu_mask_counts: [u32; MAX_OVERFLOW_PAGES],
    /// Total count of `Residency::Pending` entries currently in `map`.
    pub(crate) pending_fill_total: u32,
    /// Text draws subpixel masks this frame: the renderer blends by channel
    /// (`FontSmoothing::lcd`).
    #[doc(hidden)]
    pub lcd: bool,
    /// Text asks for subpixel masks (`FontSmoothing::lcd` of the mode asked for), though it may
    /// draw grayscale until the renderer's subpixel pipeline is built: the renderer builds it then.
    #[doc(hidden)]
    pub lcd_wanted: bool,
    /// Per page, the entries whose GPU fill is queued (`atlas_fill.rs`).
    #[doc(hidden)] pub fills: Vec<Vec<GlyphKey>>,
    /// Per page, dense exact keys whose current `Residency` is GPU-only (`Pending`, `Filled`, or
    /// `GpuMask`), with zero stale or duplicate entries.
    pub(crate) gpu_keys: Vec<Vec<GlyphKey>>,
    /// Index of each live GPU-only `GlyphKey` inside `gpu_keys[page]` for O(1) swap-removal.
    pub(crate) gpu_key_index: GlyphMap<u32>,
    #[doc(hidden)] pub icons: FxHashMap<IconKey, Option<AtlasGlyph>>,
    /// Explicit lifecycle machine tracking settled Windfoil outlines for GPU compaction.
    #[doc(hidden)] pub outline_epoch: fill::OutlineEpochState,
    /// Glyph outlines drawn straight on the GPU, uploaded with the pages.
    #[doc(hidden)]
    pub outlines: super::outline::OutlineStore,
    #[doc(hidden)] pub gauge: procwatch::Lease,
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
        let raw_external = if page == 0 {
            !self.data.is_empty()
                && self.dirty.is_some_and(|(y0, y1)| {
                    !self.shelf.non_empty()
                        || (self.dirty_rect.filter(|&(_, ry0, _, ry1)| (ry0, ry1) == (y0, y1)).is_none()
                            && !self.sparse.resent_by_atlas)
                })
        } else {
            self.pages.get(page - 1).is_some_and(|p| {
                !p.data.is_empty()
                    && p.dirty.is_some_and(|(y0, y1)| {
                        !p.shelf.non_empty()
                            || (p.dirty_rect.filter(|&(_, ry0, _, ry1)| (ry0, ry1) == (y0, y1)).is_none()
                                && !p.sparse.resent_by_atlas)
                    })
            })
        };
        if raw_external {
            if page == 0 {
                self.sparse.external_data = true;
            } else if let Some(p) = self.pages.get_mut(page - 1) {
                p.sparse.external_data = true;
            }
            self.bump_page_rev(page);
        }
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
        let (x0, y0, x1, y1) =
            (rect.0.min(ATLAS_SIZE), rect.1.min(ATLAS_SIZE), rect.2.min(ATLAS_SIZE), rect.3.min(ATLAS_SIZE));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (dirty, dirty_rect) = if page == 0 {
            (&mut self.dirty, &mut self.dirty_rect)
        } else {
            let Some(p) = self.pages.get_mut(page - 1) else { return };
            (&mut p.dirty, &mut p.dirty_rect)
        };
        mark_dirty(dirty, dirty_rect, (x0, y0, x1, y1));
        self.bump_page_rev(page);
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
        let external = data_non_empty && (!shelf.non_empty() || (matched.is_none() && !resent));
        if external {
            sparse.external_data = true;
        }
        let (y0, y1) = clamp_rows(Some((raw_y0, raw_y1)))?;
        if external {
            self.bump_page_rev(page);
        }
        self.maybe_mark_page_drained(page);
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

    /// Global invalidation counter that excludes single-page evictions and overflow-page additions
    /// (which are tracked per-page via [`Self::page_epoch`] / [`Self::page_gens`]).
    #[doc(hidden)]
    #[inline]
    pub fn global_clock(&self) -> u64 {
        self.clock.wrapping_sub(self.page_clock)
    }

    /// Advances `clock` (and therefore `global_clock()`) so inline `BrokenParagraph` masks
    /// re-resolve against `self.map` on next paint without dropping atlas pages.
    #[doc(hidden)] pub fn bump_global_clock(&mut self) {
        self.clock = self.clock.wrapping_add(1);
    }

    /// Snapshot of all per-page eviction generations (`0` for absent pages).
    #[doc(hidden)]
    #[inline]
    pub fn page_gens(&self) -> [u64; MAX_OVERFLOW_PAGES] {
        std::array::from_fn(|p| self.page_gen(p as u16))
    }

    /// Steady-state shelf page budget for the current smoothing mode.
    #[doc(hidden)]
    #[inline]
    pub fn steady_pages(&self) -> usize {
        if self.lcd { MAX_STEADY_PAGES_LCD } else { MAX_STEADY_PAGES }
    }

    /// Number of glyphs and icons placed into the atlas since creation.
    pub fn rasterized(&self) -> u64 {
        self.rasterized
    }

    /// Number of capacity-overflow glyph/icon placements (`Unplaced`) since creation.
    #[doc(hidden)]
    #[inline]
    pub fn missed(&self) -> u64 {
        self.missed
    }

    /// Whether any glyph/icon placement overflowed (`Unplaced`) in the current frame.
    #[doc(hidden)]
    #[inline]
    pub fn missed_this_frame(&self) -> bool {
        self.missed_this_frame
    }

    /// Rasterized glyph entries, for tests that bound the atlas.
    #[doc(hidden)]
    pub fn glyph_entries(&self) -> usize {
        self.map.len()
    }

    #[doc(hidden)]
    pub fn new() -> Self {
        Atlas { outlines: Default::default(), ..Self::empty() }
    }

    /// An unallocated placeholder atlas, for [`TextSystem::empty`].
    #[doc(hidden)] pub fn empty() -> Self {
        Atlas {
            // Made with the first mask (`alloc`).
            data: Vec::new(),
            dirty: None,
            dirty_rect: None,
            resident_caches: Default::default(),
            resident_cache_tiles: Default::default(),
            pages: Vec::new(),
            owner_id: NEXT_ATLAS_OWNER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            resets: 0,
            rasterized: 0,
            missed: 0,
            missed_this_frame: false,
            shelf: Shelf::new(1),
            backing: AtlasBacking::Cpu,
            sparse: SparsePage::default(),
            page0_gen: shelf::next_page_gen(),
            page0_rev: 0,
            page0_drained_rev: 0,
            upload_gen: 0,
            clock: 1,
            page_clock: 0,
            map: GlyphMap::default(),
            outline_fills: false,
            cg_hint_pipeline: fill::CgHintPipeline::None,
            gpu_only_counts: [0; MAX_OVERFLOW_PAGES],
            gpu_mask_counts: [0; MAX_OVERFLOW_PAGES],
            pending_fill_total: 0,
            lcd: false,
            lcd_wanted: false,
            fills: Vec::new(),
            gpu_keys: Vec::new(),
            gpu_key_index: GlyphMap::default(),
            icons: FxHashMap::default(),
            outline_epoch: fill::OutlineEpochState::Empty,
            outlines: super::outline::OutlineStore::empty(),
            gauge: procwatch::Lease::empty(&ATLAS_GAUGE),
        }
    }

    #[doc(hidden)] pub fn put(&mut self, w: u32, h: u32, src: &[u8], left: i32, top: i32) -> Option<AtlasGlyph> {
        let need = (w as usize).checked_mul(h as usize)?;
        if src.len() < need {
            return None;
        }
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
        self.bump_page_rev(page);
        self.rasterized += 1;
        Some(AtlasGlyph::new(page, ax, ay, w, h, left, top, false))
    }

    /// Borrow of this atlas restricted to in-place icon slot updates (`loop_step`).
    /// By construction, exposes no allocation or eviction methods and never touches `live_texels`.
    #[doc(hidden)] pub fn in_place(&mut self) -> InPlaceAtlas<'_> {
        InPlaceAtlas(self)
    }

    /// Allocates a `(px + 2) × (px + 2)` icon slot with a 1-texel transparent apron around `cov`
    /// (`px × px`), returning its placement and page eviction generation for later in-place reuse.
    #[doc(hidden)] pub fn put_bordered(&mut self, px: u32, cov: &[u8]) -> Option<(AtlasGlyph, u64)> {
        let side = px.checked_add(2)?;
        let need = (px as usize).checked_mul(px as usize)?;
        if cov.len() < need {
            return None;
        }
        let (page, ax, ay) = self.alloc(side, side)?;
        let epoch = self.page_gen(page as u16);
        let slot = AtlasGlyph::new(page, ax, ay, side, side, 0, 0, false);
        let record_cpu = !(self.backing == AtlasBacking::Gpu
            && !self.sparse(page).is_some_and(|s| s.external_data)
            && self.page_data(page).is_none_or(<[u8]>::is_empty));
        if record_cpu {
            if page == 0 {
                self.sparse.record_cpu_slot(ax, ay, px, px, true);
            } else {
                self.pages[page - 1].sparse.record_cpu_slot(ax, ay, px, px, true);
            }
            self.sync_gauge();
        }
        self.write_bordered_pixels(slot, px, cov);
        self.rasterized += 1;
        Some((slot, epoch))
    }

    /// Rewrites an existing `(px + 2) × (px + 2)` bordered icon slot in place if its page has not
    /// been evicted since allocation. Marks only the slot's row band dirty on the glyph atlas.
    #[doc(hidden)] pub fn write_bordered(&mut self, slot: AtlasGlyph, page_gen: u64, px: u32, cov: &[u8]) -> bool {
        let (Some(side), Some(need)) = (px.checked_add(2), (px as usize).checked_mul(px as usize)) else {
            return false;
        };
        if cov.len() < need
            || u32::from(slot.w) != side
            || u32::from(slot.h) != side
            || self.page_gen(u16::from(slot.page)) != page_gen
        {
            return false;
        }
        self.write_bordered_pixels(slot, px, cov);
        self.touch_mask(slot);
        true
    }

    #[doc(hidden)] pub fn write_bordered_pixels(&mut self, slot: AtlasGlyph, px: u32, cov: &[u8]) {
        self.write_bordered_pixels_inner(slot, px, cov);
    }
}

impl crate::raster::RasterState {
    #[doc(hidden)] pub fn emit_key_global(&self, atlas: &Atlas, smoothing: FontSmoothing, shaped_epoch: u64) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rune_motion::Fx::default();
        (
            atlas.global_clock(),
            self.color_epoch,
            shaped_epoch,
            smoothing,
            self.apple.pipeline(),
            atlas.lcd,
            self.subpixel_order(),
            self.outline_gliding,
            self.tuning.key_bits(),
        )
            .hash(&mut h);
        self.glide.map(f32::to_bits).hash(&mut h);
        self.glyph_effect.map(GlyphEffect::key_bits).hash(&mut h);
        h.finish()
    }

    #[doc(hidden)] pub fn emit_key_alpha_atlas(&self, atlas: &Atlas, smoothing: FontSmoothing, shaped_epoch: u64) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = rune_motion::Fx::default();
        (
            atlas.global_clock(),
            shaped_epoch,
            smoothing,
            self.apple.pipeline(),
            atlas.lcd,
            self.subpixel_order(),
            self.outline_gliding,
            self.tuning.key_bits(),
        )
            .hash(&mut h);
        self.glide.map(f32::to_bits).hash(&mut h);
        self.glyph_effect.map(GlyphEffect::key_bits).hash(&mut h);
        h.finish()
    }
}

/// Restricted borrow of [`Atlas`] for `loop_step` in-place animated icon updates.
/// By construction, it has no `alloc`, `place`, `put_bordered`, `evict_page`, or `touch` methods,
/// so `loop_step` can never allocate in or evict from the glyph atlas or inflate `live_texels`.
#[doc(hidden)] pub struct InPlaceAtlas<'a>(&'a mut Atlas);

impl InPlaceAtlas<'_> {
    #[doc(hidden)] pub fn page_gen(&self, page: u16) -> u64 {
        self.0.page_gen(page)
    }
    #[doc(hidden)] pub fn upload_gen(&self) -> u64 {
        self.0.upload_gen
    }
    #[doc(hidden)] pub fn write_bordered(&mut self, slot: AtlasGlyph, page_gen: u64, px: u32, cov: &[u8]) -> bool {
        let (Some(side), Some(need)) = (px.checked_add(2), (px as usize).checked_mul(px as usize)) else {
            return false;
        };
        if cov.len() < need
            || u32::from(slot.w) != side
            || u32::from(slot.h) != side
            || self.0.page_gen(u16::from(slot.page)) != page_gen
        {
            return false;
        }
        self.0.write_bordered_pixels(slot, px, cov);
        true
    }
}
