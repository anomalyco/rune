//! The live CPU renderer: paints each frame into the same window buffer, repainting only the
//! tiles whose inputs changed since the frame before (`damage.rs`), on a pool of threads kept
//! between frames, and says which rectangles of the buffer changed so the window copies only
//! those to the screen.

use std::collections::HashMap;
use std::sync::Mutex;

use super::bin::{Bins, BinsScratch, TILE_H, TILE_W};
use super::cache::LayerCache;
#[cfg(test)]
pub(crate) use super::cache::LayerCacheStats;
use super::image_stamps::ImageStamps;
#[cfg(test)]
use super::image_stamps::ImageStampStats;
use super::pool::Pool;
use super::{NeedsGpu, Report, Scene, Target, backdrop, damage, fill, raster, scroll};

mod patch;

#[cfg(test)]
#[path = "painter_tests.rs"]
mod tests;
/// Dirty tiles per extra thread: a handful of tiles paints faster on the calling thread than it
/// takes to wake another.
const TILES_PER_THREAD: usize = 24;
/// Binned instance draws across dirty tiles per extra thread so dense localized updates (for
/// example, a pointer move over a high-instance canvas) wake workers even with few dirty tiles.
const INSTANCES_PER_THREAD: usize = 512;
/// Tiles a frame must change before it's checked for a scroll.
const MIN_SCROLL_TILES: usize = 16;

/// Paints frames into one retained buffer.
pub struct CpuPainter {
    pool: Pool,
    /// Each tile's inputs last frame, for a buffer of `size`; empty when the buffer's pixels
    /// aren't known (`forget`).
    hashes: Vec<u64>,
    next: Vec<u64>,
    each: Vec<u64>,
    size: (u32, u32),
    /// The buffer's row pitch last frame, in bytes.
    stride: usize,
    dirty: Vec<u32>,
    /// Pre-scroll-merge dirty tile rectangles from the last frame painted, kept inline.
    dirty_rects: damage::RectList,
    /// Spill scratch for `damage::rects_into` when a frame produces more than `MAX_RECTS` runs.
    rect_scratch: damage::RectScratch,
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)), allow(dead_code))]
    peak_flats: usize,
    /// The last frame's instances and bins, for telling a scroll (`scroll.rs`) and for the
    /// bounded localized-patch fast path (`painter/patch.rs`).
    prev: Option<scroll::Prev>,
    /// The atlas's evictions last frame (`Atlas::resets`).
    resets: u64,
    /// Bitmask of valid bitmap glyph atlas pages observed last frame (`None` when `> 64` pages or
    /// invalidated), guarding `localized_patch` against dropped glyph page backing.
    glyph_pages: Option<u64>,
    /// Whether the last frame supplied an outline store (`Scene::outlines.is_some()`).
    has_outlines: bool,
    /// The last frame's clear colour bit pattern (`Scene::clear`).
    clear: [u32; 4],
    /// The last frame's scene-wide switches (`Scene::flags`), from a frame the CPU could draw.
    flags: Option<super::Flags>,
    /// Scratch for `localized_patch`: the instances that changed, and which tiles they mark.
    changed: Vec<u32>,
    marked: Vec<bool>,
    patch_scratch: patch::PatchScratch,
    spare_bins: Bins,
    bins_scratch: BinsScratch,
    flats: Vec<(u32, damage::Flat)>,
    redo: Vec<bool>,
    /// Persistent scratch buffers reused across scroll, backdrop-blur, and mask-fill frames.
    scroll_scratch: scroll::ScrollScratch,
    blur_scratch: backdrop::BlurScratch,
    fill_scratch: Mutex<fill::FillScratch>,
    /// Bounded LRU cache of offscreen `El::cache()` layer bitmaps. Retained across `forget()`
    /// (which only invalidates the destination swap buffer, e.g. on Wayland double-buffering) and
    /// trimmed via `trim_unused` / `give_back`.
    layer_cache: LayerCache,
    /// Per-page content-epoch observation and bounded crop-digest cache, decoupled from GPU
    /// `ImagePage::dirty` upload rects so CPU-only windows avoid re-hashing unchanged images.
    image_stamps: ImageStamps,
    /// Monotonic generation bumped on every paint, recolour, or `forget()`; `upload_plan_for`
    /// trusts a scroll-copy plan only for the matching generation, size, and stride.
    generation: u64,
}

/// Advances the monotonic painter generation while reserving `0` for default/unpainted state.
const fn next_generation(current: u64) -> u64 {
    let next = current.wrapping_add(1);
    if next == 0 { 1 } else { next }
}

/// What a frame painted.
#[derive(Clone, Debug, Default)]
pub struct Painted {
    pub report: Report,
    /// Tiles repainted, of all of them.
    pub dirty_tiles: usize,
    pub tiles: usize,
    /// The buffer's changed pixels, `[x0, y0, x1, y1)`, at most eight rectangles.
    pub rects: Vec<[u32; 4]>,
    /// Pixels of the buffer moved by `(dx, dy)` (right/down when positive) before the dirty
    /// tiles painted: a window can shift its own copy by as much and upload only the rest.
    pub scrolled: Option<([u32; 4], (i32, i32))>,
    /// Hashing tiles, on the calling thread, with telling a scroll and moving its rows.
    pub hash_ns: u64,
    /// Of that, telling whether the frame scrolled (`scroll.rs`), and moving the rows.
    pub plan_ns: u64,
    pub move_ns: u64,
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) generation: u64,
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) size: (u32, u32),
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) stride: usize,
}

impl CpuPainter {
    /// A painter running on `threads` threads, the caller among them (the others are made now,
    /// and park between frames).
    pub fn new(threads: usize) -> CpuPainter {
        CpuPainter {
            pool: Pool::new(threads),
            hashes: Vec::new(),
            next: Vec::new(),
            each: Vec::new(),
            size: (0, 0),
            stride: 0,
            dirty: Vec::new(),
            dirty_rects: damage::RectList::default(),
            rect_scratch: damage::RectScratch::default(),
            peak_flats: 0,
            prev: None,
            resets: 0,
            glyph_pages: None,
            has_outlines: false,
            clear: [0; 4],
            flags: None,
            changed: Vec::new(),
            marked: Vec::new(),
            patch_scratch: patch::PatchScratch::default(),
            spare_bins: Bins::default(),
            bins_scratch: BinsScratch::default(),
            flats: Vec::new(),
            redo: Vec::new(),
            scroll_scratch: scroll::ScrollScratch::default(),
            blur_scratch: backdrop::BlurScratch::default(),
            fill_scratch: Mutex::new(fill::FillScratch::default()),
            layer_cache: LayerCache::default(),
            image_stamps: ImageStamps::default(),
            generation: 0,
        }
    }

    /// Paints a prepared isolated [`SubtreeCapture`](crate::render::SubtreeCapture) using this
    /// painter's worker pool without disturbing its retained window buffer or tile cache.
    /// Public runtime entry point: `CpuPainter::capture_subtree`.
    pub(crate) fn capture_prepared_subtree(
        &mut self,
        capture: &crate::render::SubtreeCapture,
        key: &str,
        atlas: &mut crate::text::Atlas,
        images: &crate::pixels::ImageAtlas,
    ) -> Result<crate::Pixels, String> {
        super::subtree::paint_prepared_subtree_pixels(capture, key, atlas, images, Some(&self.pool))
    }

    /// The buffer's pixels are no longer the last frame's (a new buffer): the next frame paints
    /// every tile. A buffer that keeps its row pitch when the window resizes needn't: tiles
    /// whole in both sizes keep what they held, and only those that changed paint.
    pub fn forget(&mut self) {
        self.generation = next_generation(self.generation);
        self.hashes.clear();
        self.dirty.clear();
        self.dirty_rects.clear();
        self.rect_scratch.clear();
        self.prev = None;
        self.flags = None;
        self.glyph_pages = None;
        self.has_outlines = false;
        self.changed.clear();
        self.marked.clear();
        self.patch_scratch.clear();
        self.spare_bins.clear();
        self.bins_scratch.clear();
        self.flats.clear();
        self.redo.clear();
        self.scroll_scratch.clear();
        self.blur_scratch.release_all();
        self.fill_scratch.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        self.image_stamps.clear_observed();
    }

    /// Whether this painter currently holds retained tile state for `size`.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos", test)), allow(dead_code))]
    #[inline]
    pub(crate) fn has_retained_size(&self, size: (u32, u32)) -> bool { !self.hashes.is_empty() && self.size == size }

    /// Syncs retained `El::cache()` `(node_id, signature)` entries into `out`
    /// (`Atlas::resident_caches`) for pan/zoom elision, matching `Renderer::sync_resident_caches`.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn sync_resident_caches(&self, out: &mut HashMap<u64, u64>) {
        self.layer_cache.sync_resident(out);
    }

    /// Active soft trim: drops cold layers/unused scratch and shrinks oversized buffers (2×).
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn trim_unused(&mut self, resident: &mut HashMap<u64, u64>) {
        self.layer_cache.trim_unused(resident);
        self.image_stamps.trim_unused();
        self.pool.trim_scratch();
        self.scroll_scratch.trim_unused();
        self.blur_scratch.trim_unused();
        self.fill_scratch.get_mut().unwrap_or_else(|e| e.into_inner()).trim_unused();
        let tiles = self.hashes.len();
        self.rect_scratch.trim_unused();
        super::shrink_hysteresis(&mut self.dirty, tiles);
        super::shrink_hysteresis(&mut self.marked, tiles);
        super::shrink_hysteresis(&mut self.redo, tiles);
        super::shrink_hysteresis(&mut self.next, tiles);
        super::shrink_hysteresis(&mut self.changed, patch::LOCALIZED_MAX);
        self.patch_scratch.trim_unused();
        super::shrink_hysteresis(&mut self.flats, self.peak_flats);
        self.peak_flats = 0;
        super::shrink_live(&mut self.hashes);
        super::shrink_live(&mut self.each);
        if let Some(prev) = &mut self.prev {
            super::shrink_live(&mut prev.instances);
            super::shrink_live(&mut prev.image_hashes);
        }
    }

    /// Releases cached bitmaps and transient scratch on rest (keeping tile `hashes` for wake);
    /// with `all = true` (hidden rest), also frees active bitmaps and tile hashes to zero.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn give_back(&mut self, all: bool, resident: &mut HashMap<u64, u64>) -> bool {
        let dropped_active = self.layer_cache.give_back(all, resident);
        self.image_stamps.give_back(all);
        self.pool.give_back_scratch(all);
        self.scroll_scratch.release_all();
        self.blur_scratch.release_all();
        self.fill_scratch.get_mut().unwrap_or_else(|e| e.into_inner()).release_all();
        if dropped_active {
            self.image_stamps.clear_observed();
        }
        self.generation = next_generation(self.generation);
        self.prev = None;
        self.next = Vec::new();
        self.each = Vec::new();
        self.dirty = Vec::new();
        self.dirty_rects.clear();
        self.rect_scratch.release_all();
        self.peak_flats = 0;
        self.changed = Vec::new();
        self.marked = Vec::new();
        self.patch_scratch.release_all();
        self.spare_bins = Bins::default();
        self.bins_scratch = BinsScratch::default();
        self.flats = Vec::new();
        self.redo = Vec::new();
        if all {
            self.hashes = Vec::new();
            self.flags = None;
            self.size = (0, 0);
            self.stride = 0;
            self.glyph_pages = None;
            self.has_outlines = false;
            self.clear = [0; 4];
        } else if self.hashes.capacity() > self.hashes.len().saturating_mul(2).max(256) {
            self.hashes.shrink_to_fit();
        }
        dropped_active
    }

    #[cfg(test)]
    pub(crate) fn set_cache_budget(&mut self, bytes: u64) { self.layer_cache.set_budget(bytes); }
    #[cfg(test)]
    pub(crate) fn layer_cache_stats(&self) -> LayerCacheStats { self.layer_cache.stats() }
    #[cfg(test)]
    pub(crate) fn image_stamp_stats(&self) -> ImageStampStats { self.image_stamps.stats() }
    #[cfg(test)]
    pub(crate) fn reset_image_stamp_stats(&mut self) { self.image_stamps.reset_stats(); }
    #[cfg(test)]
    pub(super) fn scratch_stats(&self) -> raster::ScratchPoolStats { self.pool.scratch_pool().stats() }

    /// Fills the masks the text system queued (`fill_masks`) on this painter's threads.
    pub fn fill_masks(&self, atlas: &mut crate::text::Atlas) -> super::FillReport {
        if !atlas.has_pending_fills() { return super::FillReport { threads: 1, ..super::FillReport::default() }; }
        let mut scratch = self.fill_scratch.lock().unwrap_or_else(|e| e.into_inner());
        fill::fill_with_scratch(atlas, &|threads| Threads { pool: &self.pool, extra: (threads - 1).min(self.pool.threads() - 1) }, &mut scratch)
    }

    /// How a host with a retained surface updates it for `painted` on a `size` surface with row
    /// pitch `stride` bytes: when `painted` matches this painter's current generation, size, and
    /// stride with retained tile state intact and scrolled cleanly, returns the validated in-surface
    /// blit, the dirty-only upload strips (`uploads`), and the conservative full changed footprint
    /// (`present_rects`); otherwise falls back to no blit with `uploads == present_rects == &painted.rects`.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn upload_plan_for<'a>(
        &'a self,
        painted: &'a Painted,
        size: (u32, u32),
        stride: usize,
    ) -> scroll::UploadPlan<'a> {
        let row_bytes = (size.0 as usize).checked_mul(4);
        let trusted = painted.generation != 0
            && self.generation == painted.generation
            && !self.hashes.is_empty()
            && self.size == size
            && painted.size == size
            && self.stride == stride
            && painted.stride == stride
            && row_bytes.is_some_and(|rb| stride >= rb);
        let blit = if trusted { scroll::blit_for(painted.scrolled, size) } else { None };
        match blit {
            Some(blit) if scroll::rects_within_bounds(&self.dirty_rects, size) => scroll::UploadPlan {
                blit: Some(blit),
                uploads: &self.dirty_rects,
                present_rects: &painted.rects,
            },
            _ => scroll::UploadPlan {
                blit: None,
                uploads: &painted.rects,
                present_rects: &painted.rects,
            },
        }
    }

    /// Convenience wrapper around [`Self::upload_plan_for`] using `painted`'s recorded stride.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn upload_plan<'a>(&'a self, painted: &'a Painted, size: (u32, u32)) -> scroll::UploadPlan<'a> {
        self.upload_plan_for(painted, size, painted.stride)
    }

    /// Paints `scene` into `target`, which holds the frame this painter painted last unless
    /// `forget` was called since.
    pub fn paint(&mut self, scene: &Scene<'_>, target: &mut Target<'_>) -> Result<Painted, NeedsGpu> {
        super::check_target(scene, target)?;
        let start = crate::time::now();
        // Try the bounded localized-patch fast path (unchanged, recolour, or local leaf update).
        if self.flags == Some(scene.flags()) && let Some(p) = self.localized_patch(scene, target, start) { return Ok(p); }
        if let Some(why) = scene.blocking_needs_gpu() { return Err(why); }
        self.flags = Some(scene.flags());
        let wide = Threads { pool: &self.pool, extra: self.pool.threads() - 1 };
        self.spare_bins.refill_with_cache(scene, &mut self.bins_scratch, Some((&mut self.layer_cache, &mut self.image_stamps, &wide)));
        let binned = crate::time::now();
        damage::hashes(scene, &self.spare_bins, &mut self.each, &mut self.next, &mut self.flats, &mut self.image_stamps, &wide);
        self.peak_flats = self.peak_flats.max(self.flats.len());
        // Pixels stay where they were only in rows as far apart as before.
        if self.stride != target.stride { self.hashes.clear(); }
        self.dirty.clear();
        let all = self.hashes.is_empty();
        let resized = self.size != scene.size;
        let bins = &self.spare_bins;
        // A tile's hash last frame. After a resize, a tile keeps its place (the buffer's rows
        // don't move), so one whole in both sizes compares with itself; one cut by either
        // edge holds pixels that were never painted.
        let (old, ocols) = (self.size, self.size.0.div_ceil(super::bin::TILE_W));
        let whole = |tx: u32, ty: u32, (w, h): (u32, u32)| (tx + 1) * super::bin::TILE_W <= w && (ty + 1) * super::bin::TILE_H <= h;
        let before = |t: usize| -> Option<u64> {
            if all { return None; }
            if !resized { return Some(self.hashes[t]); }
            let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
            (whole(tx, ty, old) && whole(tx, ty, scene.size)).then(|| self.hashes[(ty * ocols + tx) as usize])
        };
        let hash_changed = |t: usize| before(t) != Some(self.next[t]);
        // A backdrop blur reads every pixel of its region: when any tile there is dirty, the whole
        // region paints again (what's under the blur first, then the blur), propagated to a fixed
        // point across overlapping blurs in both paint orders.
        let mut redo = std::mem::take(&mut self.redo);
        redo.clear();
        redo.extend((0..self.next.len()).map(hash_changed));
        if !all {
            propagate_blur_damage(bins, &mut redo);
        }
        let by_hash = redo.iter().filter(|&&d| d).count();
        // Only a frame that changed many tiles can be a scroll; and a move is kept only when it
        // leaves fewer tiles to paint than the hashes alone do.
        let clear_changed = self.clear != scene.clear.map(f32::to_bits);
        let atlas_reset = self.resets != scene.atlas_resets;
        let planning = crate::time::now();
        let mut shift = if all || resized || clear_changed || atlas_reset || by_hash < MIN_SCROLL_TILES { None } else { self.prev.as_ref().and_then(|p| scroll::plan(p, scene, bins, &self.image_stamps, &Threads { pool: &self.pool, extra: self.pool.threads() - 1 }, &mut self.scroll_scratch)) };
        let touched = |s: &scroll::Shift<'_>, t: usize| {
            let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
            tx * TILE_W < s.rect[2] && (tx + 1) * TILE_W > s.rect[0] && ty * TILE_H < s.rect[3] && (ty + 1) * TILE_H > s.rect[1]
        };
        // Tighten the shift region to the tile bounding box of clean changed tiles inside `s.rect`
        // so stationary chrome outside a sliding pane stays untouched even under `NO_CLIP`; inside
        // that box any non-clean tile (e.g. a floating overlay) is dirtied so a rectangular
        // presenter `ScrollBlit` followed by `dirty_rects` stays pixel-exact.
        let mut shift_box = [u32::MAX, u32::MAX, 0u32, 0u32];
        let mut shift_dirty = std::mem::take(&mut self.marked);
        if let Some(s) = &shift {
            for t in 0..self.next.len() {
                if touched(s, t) && redo[t] && s.clean[t] && !bins.quiet[t] {
                    let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
                    shift_box[0] = shift_box[0].min(tx);
                    shift_box[1] = shift_box[1].min(ty);
                    shift_box[2] = shift_box[2].max(tx + 1);
                    shift_box[3] = shift_box[3].max(ty + 1);
                }
            }
            if shift_box[0] >= shift_box[2] || shift_box[1] >= shift_box[3] {
                shift = None;
            } else {
                let in_box = |t: usize| {
                    let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
                    tx >= shift_box[0] && tx < shift_box[2] && ty >= shift_box[1] && ty < shift_box[3]
                };
                shift_dirty.clear();
                shift_dirty.extend((0..self.next.len()).map(|t| if in_box(t) { bins.quiet[t] || !s.clean[t] } else { redo[t] }));
                propagate_blur_damage(bins, &mut shift_dirty);
                if shift_dirty.iter().filter(|&&d| d).count() >= by_hash {
                    shift = None;
                }
            }
        }
        let moving = crate::time::now();
        if let Some(s) = &shift {
            let movers = (s.clean.iter().filter(|&&c| c).count() / TILES_PER_THREAD).min(self.pool.threads() - 1);
            move_tiles(&Threads { pool: &self.pool, extra: movers }, target, scene.size, bins.cols, s.clean, s.dx, s.dy);
        }
        let moved_at = crate::time::now();
        let dirty_mask = if shift.is_some() { &shift_dirty } else { &redo };
        self.dirty.extend((0..self.next.len() as u32).filter(|&t| dirty_mask[t as usize]));
        self.redo = redo;
        self.marked = shift_dirty;
        std::mem::swap(&mut self.hashes, &mut self.next);
        self.size = scene.size;
        self.stride = target.stride;
        self.resets = scene.atlas_resets;
        self.glyph_pages = patch::glyph_page_mask(scene);
        self.has_outlines = scene.outlines.is_some();
        self.clear = scene.clear.map(f32::to_bits);
        self.image_stamps.observe_scene(scene);
        let hashed = crate::time::now();
        let extra = raster_extra_threads(self.pool.threads(), &self.dirty, bins);
        let ctx = raster::RunScratch { cached: Some(&self.layer_cache), blur: Some(&mut self.blur_scratch) };
        let mut report = raster::run_with_cache(scene, bins, target, &self.dirty, &Threads { pool: &self.pool, extra }, &Threads { pool: &self.pool, extra: self.pool.threads() - 1 }, ctx);
        let done = crate::time::now();
        report.bin_ns = super::ns(binned - start);
        report.raster_ns = super::ns(done - hashed);
        report.total_ns = super::ns(done - start);
        report.tiles = bins.tile_count();
        report.binned = bins.len();
        report.culled = bins.culled;
        let (isolated_layers, inline_cutout_layers) = super::bin::layer_counts(&bins.layers);
        report.isolated_layers = isolated_layers;
        report.inline_cutout_layers = inline_cutout_layers;
        damage::rects_into(&self.dirty, bins.cols, scene.size, &mut self.rect_scratch, &mut self.dirty_rects);
        // Tile-aligned bounding box of the clean tiles moved in `touched(s, _)`: every tile is
        // either completely inside it (moved cleanly or overwritten by `dirty_rects`) or disjoint
        // from it (unchanged or overwritten by `dirty_rects`), and both source and destination
        // stay within `scene.size` because `tile_moved` verified `back` for every clean tile.
        let tile_count = bins.tile_count();
        let moved = shift.as_ref().and_then(|s| {
            let mut r = [u32::MAX, u32::MAX, 0u32, 0u32];
            for t in 0..tile_count {
                let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
                if tx >= shift_box[0] && tx < shift_box[2] && ty >= shift_box[1] && ty < shift_box[3] && !self.marked[t] {
                    r[0] = r[0].min(tx * TILE_W);
                    r[1] = r[1].min(ty * TILE_H);
                    r[2] = r[2].max(((tx + 1) * TILE_W).min(scene.size.0));
                    r[3] = r[3].max(((ty + 1) * TILE_H).min(scene.size.1));
                }
            }
            (r[0] < r[2] && r[1] < r[3]).then_some((r, (s.dx, s.dy)))
        });
        let mut final_rects = self.dirty_rects;
        if let Some((r, _)) = moved { final_rects.add_merged(r); }
        let rects = final_rects.to_vec();
        // Validate the presenter scroll-copy plan against `scene.size`. Overlapping backdrop blurs
        // stay pixel-exact without suppressing the blit: `shift_dirty` marks every current blur
        // region dirty (`bins.quiet` + `propagate_blur_damage`), and `!movable(BackdropBlur)`
        // marks any tile whose shifted source overlapped a previous blur dirty (`!s.clean`), so
        // presenter `uploads` overwrite both after the self-copy.
        let scrolled = moved.filter(|&(r, delta)| scroll::blit_for(Some((r, delta)), scene.size).is_some());
        self.generation = next_generation(self.generation);
        match &mut self.prev {
            Some(prev) => {
                prev.instances.clear();
                prev.instances.extend_from_slice(scene.instances);
                std::mem::swap(&mut prev.bins, &mut self.spare_bins);
                scroll::Prev::collect_image_hashes(scene, &self.image_stamps, &mut prev.image_hashes);
                prev.atlas_resets = scene.atlas_resets;
            }
            None => {
                let mut image_hashes = Vec::new();
                scroll::Prev::collect_image_hashes(scene, &self.image_stamps, &mut image_hashes);
                self.prev = Some(scroll::Prev {
                    instances: scene.instances.to_vec(),
                    bins: std::mem::take(&mut self.spare_bins),
                    image_hashes,
                    atlas_resets: scene.atlas_resets,
                });
            }
        }
        Ok(Painted { dirty_tiles: self.dirty.len(), tiles: report.tiles, rects, scrolled, hash_ns: super::ns(hashed - binned), plan_ns: super::ns(moving - planning), move_ns: super::ns(moved_at - moving), report, generation: self.generation, size: scene.size, stride: target.stride })
    }
}

/// Expands `dirty` to a fixed point across overlapping `BackdropBlur` regions.
///
/// Whenever any tile sampled by a blur is dirty (including transitively through another blur
/// earlier or later in paint order), every tile in that blur's sampled region must repaint from
/// below so `backdrop::blur` never samples previous-frame post-blur pixels.
fn propagate_blur_damage(bins: &Bins, dirty: &mut [bool]) {
    let max_passes = bins.blurs.len().min(dirty.len());
    for _ in 0..max_passes {
        let mut expanded = false;
        for (_, rec) in &bins.blurs {
            if super::bin::region_tiles(rec.region, bins.cols, bins.rows).any(|t| dirty[t]) {
                for t in super::bin::region_tiles(rec.region, bins.cols, bins.rows) {
                    if !dirty[t] {
                        dirty[t] = true;
                        expanded = true;
                    }
                }
            }
        }
        if !expanded {
            break;
        }
    }
}

/// Minimum vertical shift (in rows) before `move_tiles` splits work into parallel row waves.
/// Smaller shifts copy sequentially with merged row spans so rows stay hot in cache without
/// paying per-wave thread-pool barriers.
const MIN_WAVE_ROWS: u32 = TILE_H * 2;

struct MoveGrid<'a> {
    size: (u32, u32),
    stride: usize,
    cols: u32,
    clean: &'a [bool],
}

impl MoveGrid<'_> {
    fn row_clean(&self, ty: u32) -> &[bool] {
        let a = (ty * self.cols) as usize;
        &self.clean[a..a + self.cols as usize]
    }

    fn any_clean_in_rows(&self, y0: u32, y1: u32) -> bool {
        let a = ((y0 / TILE_H) * self.cols) as usize;
        let b = (y1.div_ceil(TILE_H) * self.cols) as usize;
        self.clean[a..b].iter().any(|&c| c)
    }

    /// Copies every contiguous run of clean tiles in tile-row `ty` from `src_row` to `dst_row`,
    /// reading `dx` pixels back horizontally (safe for any `dx` because `src_row` and `dst_row`
    /// are disjoint scanlines).
    fn copy_spans(&self, dst_row: &mut [u8], src_row: &[u8], ty: u32, dx: i32) {
        let row_clean = self.row_clean(ty);
        let mut tx = 0u32;
        while tx < self.cols {
            if !row_clean[tx as usize] { tx += 1; continue; }
            let start = tx;
            while tx < self.cols && row_clean[tx as usize] { tx += 1; }
            let (dst_x0, dst_x1) = (start * TILE_W, (tx * TILE_W).min(self.size.0));
            let (src_b0, src_b1) = ((dst_x0 as i32 - dx) as usize * 4, (dst_x1 as i32 - dx) as usize * 4);
            let (dst_b0, dst_b1) = (dst_x0 as usize * 4, dst_x1 as usize * 4);
            dst_row[dst_b0..dst_b1].copy_from_slice(&src_row[src_b0..src_b1]);
        }
    }

    /// Shifts every clean tile span in scanline `row` horizontally by `dx` in place via
    /// `copy_within`: right-to-left when `dx > 0` and left-to-right when `dx < 0` so no span
    /// overwrites source pixels still needed by a later span on the same row.
    fn copy_row_horiz(&self, row: &mut [u8], ty: u32, dx: i32) {
        let row_clean = self.row_clean(ty);
        let shift_span = |row: &mut [u8], start: u32, end: u32| {
            let (dst_x0, dst_x1) = (start * TILE_W, (end * TILE_W).min(self.size.0));
            let (src_b0, src_b1) = ((dst_x0 as i32 - dx) as usize * 4, (dst_x1 as i32 - dx) as usize * 4);
            row.copy_within(src_b0..src_b1, dst_x0 as usize * 4);
        };
        if dx > 0 {
            let mut tx = self.cols;
            while tx > 0 {
                if !row_clean[(tx - 1) as usize] { tx -= 1; continue; }
                let end = tx;
                while tx > 0 && row_clean[(tx - 1) as usize] { tx -= 1; }
                shift_span(row, tx, end);
            }
        } else {
            let mut tx = 0u32;
            while tx < self.cols {
                if !row_clean[tx as usize] { tx += 1; continue; }
                let start = tx;
                while tx < self.cols && row_clean[tx as usize] { tx += 1; }
                shift_span(row, start, tx);
            }
        }
    }

    /// Shifts clean tiles horizontally (`dy == 0`) across independent scanlines, parallelizing row
    /// bands across `exec` when multiple threads are available.
    fn move_horizontal(&self, exec: &dyn raster::Exec, pixels: &mut [u8], dx: i32) {
        let row_bytes = self.size.0 as usize * 4;
        let used_bytes = (self.size.1 as usize - 1) * self.stride + row_bytes;
        let active = &mut pixels[..used_bytes];
        if exec.threads() <= 1 {
            let tile_rows = self.size.1.div_ceil(TILE_H);
            for ty in 0..tile_rows {
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in a..b {
                    let at = y as usize * self.stride;
                    self.copy_row_horiz(&mut active[at..at + row_bytes], ty, dx);
                }
            }
            return;
        }
        let stride = self.stride;
        let total = self.size.1 as usize;
        let workers = exec.threads().max(1);
        let band = (total / (workers * 2)).max(8).min(total.max(1));
        let work = Mutex::new((0u32, active.chunks_mut(band * stride)));
        exec.run(&|| loop {
            let next = {
                let mut guard = work.lock().unwrap_or_else(|e| e.into_inner());
                guard.1.next().map(|chunk| {
                    let y = guard.0;
                    guard.0 += chunk.len().div_ceil(stride) as u32;
                    (y, chunk)
                })
            };
            let Some((y_start, chunk)) = next else { break };
            for (i, dst_row) in chunk.chunks_mut(stride).enumerate() {
                let ty = (y_start + i as u32) / TILE_H;
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                self.copy_row_horiz(dst_row, ty, dx);
            }
        });
    }

    /// Copies one disjoint wave of destination rows starting at `dst_start` from `src_buf` (whose
    /// first byte is row `src_origin`) across `exec`'s threads.
    #[allow(clippy::too_many_arguments)]
    fn copy_wave(
        &self,
        exec: &dyn raster::Exec,
        dst_buf: &mut [u8],
        src_buf: &[u8],
        dst_start: u32,
        src_origin: u32,
        dx: i32,
        dy: i32,
    ) {
        let stride = self.stride;
        let row_bytes = self.size.0 as usize * 4;
        let shift = dy.unsigned_abs();
        let total = dst_buf.len().div_ceil(stride);
        let workers = exec.threads().max(1);
        let band = (total / (workers * 2)).max(8).min(total.max(1));
        let work = Mutex::new((dst_start, dst_buf.chunks_mut(band * stride)));
        exec.run(&|| loop {
            let next = {
                let mut guard = work.lock().unwrap_or_else(|e| e.into_inner());
                guard.1.next().map(|chunk| {
                    let y = guard.0;
                    guard.0 += chunk.len().div_ceil(stride) as u32;
                    (y, chunk)
                })
            };
            let Some((y_start, chunk)) = next else { break };
            for (i, dst_row) in chunk.chunks_mut(stride).enumerate() {
                let y = y_start + i as u32;
                let ty = y / TILE_H;
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let src_y = if dy > 0 { y - shift } else { y + shift };
                let src_at = (src_y - src_origin) as usize * stride;
                let src_row = &src_buf[src_at..src_at + row_bytes];
                self.copy_spans(dst_row, src_row, ty, dx);
            }
        });
    }

    /// Copies clean tile runs row by row in-place via `copy_within` (`dy != 0`), merging adjacent
    /// clean tiles into contiguous horizontal spans.
    fn move_sequential(&self, pixels: &mut [u8], dx: i32, dy: i32) {
        let tile_rows = self.size.1.div_ceil(TILE_H);
        let shift = dy.unsigned_abs();
        let copy_row = |pixels: &mut [u8], ty: u32, y: u32, src_y: u32| {
            let row_clean = self.row_clean(ty);
            let (dst_row, src_row) = (y as usize * self.stride, src_y as usize * self.stride);
            let mut tx = 0u32;
            while tx < self.cols {
                if !row_clean[tx as usize] { tx += 1; continue; }
                let start = tx;
                while tx < self.cols && row_clean[tx as usize] { tx += 1; }
                let (dst_x0, dst_x1) = (start * TILE_W, (tx * TILE_W).min(self.size.0));
                let (src_b0, src_b1) = ((dst_x0 as i32 - dx) as usize * 4, (dst_x1 as i32 - dx) as usize * 4);
                pixels.copy_within(src_row + src_b0..src_row + src_b1, dst_row + dst_x0 as usize * 4);
            }
        };
        if dy > 0 {
            for ty in (0..tile_rows).rev() {
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in (a..b).rev() { copy_row(pixels, ty, y, y - shift); }
            }
        } else {
            for ty in 0..tile_rows {
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in a..b { copy_row(pixels, ty, y, y + shift); }
            }
        }
    }
}

/// Moves the tiles the shift left clean by `(dx, dy)` (right/down when positive): each takes what
/// was `(dx, dy)` pixels back. Pure horizontal shifts (`dy == 0`) parallelize directly across
/// independent scanlines with direction-safe `copy_within` spans; vertical and 2D shifts (`dy != 0`)
/// split large vertical moves (`|dy| >= MIN_WAVE_ROWS`) into disjoint `|dy|`-row waves across
/// `threads`'s workers in non-clobbering row order, or copy sequentially for small shifts.
pub(super) fn move_tiles(threads: &dyn raster::Exec, target: &mut Target<'_>, size: (u32, u32), cols: u32, clean: &[bool], dx: i32, dy: i32) {
    let (sx, sy) = (dx.unsigned_abs(), dy.unsigned_abs());
    if (sx == 0 && sy == 0) || sx >= size.0 || sy >= size.1 || size.0 == 0 || size.1 == 0 { return; }
    let grid = MoveGrid { size, stride: target.stride, cols, clean };
    if sy == 0 {
        grid.move_horizontal(threads, target.pixels, dx);
        return;
    }
    if threads.threads() <= 1 || sy < MIN_WAVE_ROWS {
        grid.move_sequential(target.pixels, dx, dy);
        return;
    }
    if dy > 0 {
        let mut dst_end = size.1;
        while dst_end > sy {
            let dst_start = dst_end.saturating_sub(sy).max(sy);
            if grid.any_clean_in_rows(dst_start, dst_end) {
                let split = dst_start as usize * grid.stride;
                let (src_buf, dst_rest) = target.pixels.split_at_mut(split);
                let wave_bytes = ((dst_end - dst_start) as usize * grid.stride).min(dst_rest.len());
                grid.copy_wave(threads, &mut dst_rest[..wave_bytes], src_buf, dst_start, 0, dx, dy);
            }
            dst_end = dst_start;
        }
    } else {
        let limit = size.1 - sy;
        let mut dst_start = 0u32;
        while dst_start < limit {
            let dst_end = (dst_start + sy).min(limit);
            if grid.any_clean_in_rows(dst_start, dst_end) {
                let split = dst_end as usize * grid.stride;
                let (dst_all, src_buf) = target.pixels.split_at_mut(split);
                let dst_buf = &mut dst_all[dst_start as usize * grid.stride..];
                grid.copy_wave(threads, dst_buf, src_buf, dst_start, dst_end, dx, dy);
            }
            dst_start = dst_end;
        }
    }
}
/// Extra worker threads for painting `dirty` tiles, scaling by both tile count and binned
/// instance work while never waking more workers than `dirty.len() - 1`.
fn raster_extra_threads(pool_threads: usize, dirty: &[u32], bins: &Bins) -> usize {
    let max_workers = pool_threads.saturating_sub(1).min(dirty.len().saturating_sub(1));
    if max_workers == 0 {
        return 0;
    }
    let by_tiles = dirty.len() / TILES_PER_THREAD;
    if by_tiles >= max_workers {
        return max_workers;
    }
    let dirty_instances: usize = dirty.iter().map(|&t| bins.tile(t as usize).len()).sum();
    by_tiles.max(dirty_instances / INSTANCES_PER_THREAD).min(max_workers)
}

/// The pool, with as many of its workers as the frame's damage pays for.
struct Threads<'p> {
    pool: &'p Pool,
    extra: usize,
}

impl raster::Exec for Threads<'_> {
    fn threads(&self) -> usize { self.extra + 1 }

    fn run(&self, job: &(dyn Fn() + Sync)) { self.pool.run(self.extra, job); }

    fn run_indexed(&self, job: &(dyn Fn(usize) + Sync)) { self.pool.run_indexed(self.extra, job); }

    fn scratch_pool(&self) -> Option<&raster::ScratchPool> { Some(self.pool.scratch_pool()) }
}
