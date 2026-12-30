//! `#[inline]` latch-guarded entry points for [`ImageAtlas`] lifecycle, backing, and readback
//! methods.
//!
//! When `rune_core::render_used::image_used()` is `false` (no `ImageCache`, `Image`, `Pixels`,
//! `GpuOnlyImage`, deferred tail, or compiled SVG cache entry was ever created), LTO folds each
//! guard to its empty-atlas fast path and dead-strips the `#[inline(never)]` / `#[cold]` bodies
//! in `lifecycle.rs` and `upload.rs`.

use rune_core::HashSet;

use super::{Backing, ImageAtlas, Placed, RelocatedSlot};
use crate::pixels::Pixels;
use crate::shelf::ImagePage;

impl Drop for ImageAtlas {
    #[inline]
    fn drop(&mut self) {
        if rune_core::render_used::image_used() {
            self.drop_impl();
        }
    }
}

impl ImageAtlas {
    /// Switches how the atlas stages pixel data. `Backing::Gpu` drops all retained
    /// `ImagePage::data` buffers immediately and uploads future dirty rectangles directly from
    /// `Pixels`. `Backing::Cpu` materializes `ImagePage::data` for active pages so the CPU
    /// painter can borrow them directly.
    #[inline]
    pub fn set_backing(&mut self, backing: Backing) {
        if !rune_core::render_used::image_used() {
            self.backing = backing;
            return;
        }
        self.set_backing_impl(backing);
    }

    /// Releases all retained `ImagePage::data` CPU buffers and switches to `Backing::Gpu`.
    #[inline]
    pub fn release_cpu_pages(&mut self) {
        self.set_backing(Backing::Gpu);
    }

    /// Total CPU heap bytes currently retained in `ImagePage::data` buffers across all pages.
    #[inline]
    pub fn cpu_bytes(&self) -> usize {
        if !rune_core::render_used::image_used() {
            return 0;
        }
        self.pages.iter().map(ImagePage::cpu_bytes).sum()
    }

    /// Returns a freshly materialized tightly packed RGBA8 buffer for page `index` from its live
    /// slots and pending writes, for CPU painting after `data` was released on GPU upload. Any
    /// `with_gpu_only(true)` slot whose CPU pixels were already released triggers an async
    /// re-decode so a subsequent CPU read gets real pixels.
    #[inline]
    pub fn read_page_rgba(&self, index: usize) -> Vec<u8> {
        if !rune_core::render_used::image_used() {
            return Vec::new();
        }
        self.read_page_rgba_impl(index)
    }

    /// Materializes tightly packed RGBA8 buffers for the active GPU-backed pages in `requests`
    /// (each `(page_index, half_open_texel_rects)`), for synchronous one-shot CPU subtree capture.
    ///
    /// Only released `gpu_only` entries overlapping the requested rects are reloaded; unrelated
    /// pages and shelf slots stay untouched. On native targets, reloads run in parallel on the
    /// decode worker pool up to `timeout` and capture-only copies are released afterward when
    /// already GPU-resident and not requested elsewhere. Returns `Err` when a referenced
    /// `gpu_only` image is still pending or unavailable instead of returning zeroed pixels.
    #[doc(hidden)]
    #[inline]
    pub fn read_pages_rgba_for_capture(
        &self,
        requests: &[(usize, Vec<[u32; 4]>)],
        timeout: std::time::Duration,
    ) -> Result<Vec<(usize, Vec<u8>)>, String> {
        if !rune_core::render_used::image_used() || requests.is_empty() {
            return Ok(Vec::new());
        }
        self.read_pages_rgba_for_capture_impl(requests, timeout)
    }

    /// Marks every row for upload (a new texture or lost device).
    #[inline]
    pub fn invalidate(&mut self) {
        self.full_sync_epoch = self.full_sync_epoch.wrapping_add(1).max(1);
        self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
        if rune_core::render_used::image_used() {
            self.invalidate_impl();
        }
    }

    /// Forgets dropped images everywhere, unshown live slots within grace (standalone pages and
    /// non-standalone pages before the `IMAGE_ATLAS_MAX_PAGES`-th active non-standalone page,
    /// exempting live reloadable GPU-only shelf slots), untouched overflow pages, and oldest
    /// unshown slots past slot, byte, non-standalone page, or standalone page bounds.
    #[inline]
    pub fn end_frame(&mut self) {
        if !rune_core::render_used::image_used() {
            self.frame = self.frame.saturating_add(1);
            return;
        }
        self.end_frame_impl();
    }

    /// Settles slots, pages, GPU pins, and budgeted residency heads touched during a skipped-build
    /// or overlay-only frame into the existing `shown` set without advancing `frame` or clearing
    /// previously shown entries.
    #[doc(hidden)]
    #[inline]
    pub fn end_overlay_frame(&mut self) {
        if !rune_core::render_used::image_used()
            || (self.touched_slots.is_empty()
                && self.touched_pages.is_empty()
                && self.touched_cached.is_empty()
                && !self.gpu_pins.has_drawn()
                && self.deferred_this_frame.is_empty()
                && !self.gpu_budget_active())
        {
            return;
        }
        self.end_overlay_frame_impl();
    }

    /// Returns the pointer addresses of every [`crate::GpuResidentSlot`] currently bound to an
    /// active standalone or block page in this atlas, so `ImageUploadWorker` can retain shown
    /// textures while evicting unshown off-thread textures at rest.
    #[doc(hidden)]
    #[inline]
    pub fn active_gpu_slot_ptrs(&self) -> HashSet<usize> {
        if !rune_core::render_used::image_used() {
            return Default::default();
        }
        self.active_gpu_slot_ptrs_impl()
    }

    /// Places `pixels` for off-screen overscan (`SlotExposure::OffscreenTouched` unless already
    /// drawn on-screen in this frame), staying warm across active frames while allowing idle rest
    /// to evict reloadable `RgbaGpuOnly` off-screen slots.
    #[doc(hidden)]
    #[inline]
    pub fn place_offscreen(&mut self, pixels: &Pixels, drawn: [f32; 2]) -> Option<Placed> {
        if !rune_core::render_used::image_used() {
            return None;
        }
        self.place_offscreen_impl(pixels, drawn)
    }

    /// Returns `true` if `(page, [u0, v0, uw, vh])` overlaps a dirty, resized, pending-adopt, or
    /// full-upload region on `page`, failing closed when `page` is missing or `uv` is non-finite.
    #[doc(hidden)]
    #[inline]
    pub fn rect_is_dirty(&self, page: usize, uv: [f32; 4]) -> bool {
        if !rune_core::render_used::image_used() {
            return true;
        }
        self.rect_is_dirty_impl(page, uv)
    }

    /// Refines `Settled { on_screen }` on every settled slot using `on_screen(page, rect)` before
    /// idle rest eviction runs, so clipped off-screen overscan slots become `Settled { on_screen: false }`.
    #[doc(hidden)]
    #[inline]
    pub fn mark_settled_visibility(&mut self, mut on_screen: impl FnMut(usize, [u32; 4]) -> bool) {
        if rune_core::render_used::image_used() {
            self.mark_settled_visibility_impl(&mut on_screen);
        }
    }

    /// A window at rest (`window::rest`): forgets the images no element showed in the last
    /// frame (or whose handles were dropped), evicts off-screen overscan reloadable `RgbaGpuOnly`
    /// slots, compacts sparse shelf pages within and across pages, shrinks shelf pages to their
    /// remaining rows, and frees the CPU copy of every page left empty.
    #[inline]
    pub fn rest(&mut self) {
        self.rest_with_moves();
    }

    /// Like [`Self::rest`], also returning every live slot relocated by at-rest shelf compaction so
    /// callers can remap already-built image instances in place before the next `build()`.
    #[doc(hidden)]
    #[inline]
    pub fn rest_with_moves(&mut self) -> Vec<RelocatedSlot> {
        self.rest_with_moves_pinned(|_, _| false)
    }

    /// Like [`Self::rest_with_moves_pinned`], suppressing synchronous `gpu_only` reload wake
    /// notifications on the current thread so idle-rest shelf compaction prepares pixel bytes for
    /// the next real frame without waking the resting window (or disturbing concurrent live wakes).
    #[doc(hidden)]
    #[inline]
    pub fn rest_with_moves_pinned_quiet(
        &mut self,
        pinned: impl Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        if !rune_core::render_used::image_used() {
            return Vec::new();
        }
        crate::pixels::with_suppressed_gpu_only_notify(|| self.rest_with_moves_pinned_impl(&pinned))
    }

    /// Like [`Self::rest_with_moves`], keeping any slot where `pinned(page, rect)` returns `true`
    /// (such as slots bound to active element shaders) untouched in place.
    #[doc(hidden)]
    #[inline]
    pub fn rest_with_moves_pinned(
        &mut self,
        pinned: impl Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        if !rune_core::render_used::image_used() {
            return Vec::new();
        }
        self.rest_with_moves_pinned_impl(&pinned)
    }

    /// Periodic soft trim during sustained active drawing: drops unshown non-reloadable slots and
    /// shrinks sparse shelf pages with hysteresis while keeping currently `shown` slots intact.
    #[inline]
    pub fn trim_unused(&mut self) {
        if rune_core::render_used::image_used() {
            self.trim_unused_impl();
        }
    }
}
