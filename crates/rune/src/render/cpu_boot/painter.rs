//! The live CPU renderer: paints each frame into the same window buffer, repainting only the
//! tiles whose inputs changed since the frame before (`damage.rs`), on a pool of threads kept
//! between frames, and says which rectangles of the buffer changed so the window copies only
//! those to the screen.

use crate::time::Instant;

use std::collections::HashMap;
use std::sync::Mutex;

use super::bin::{Bins, BinsScratch, TILE_H, TILE_W};
use super::cache::LayerCache;
#[cfg(test)]
pub(crate) use super::cache::LayerCacheStats;
use super::image_stamps::ImageStamps;
#[cfg(test)]
use super::image_stamps::ImageStampStats;
use crate::render::{INSTANCE_WORDS, Instance, Kind, word};
use super::pool::Pool;
use super::{NeedsGpu, Report, Scene, Target, backdrop, damage, fill, raster, scroll};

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
    runs_scratch: Vec<[u32; 4]>,
    /// The last frame's instances and bins, for telling a scroll (`scroll.rs`) and for a frame
    /// that only recolours (`recoloured`).
    prev: Option<scroll::Prev>,
    /// The atlas's evictions last frame (`Atlas::resets`).
    resets: u64,
    /// The last frame's scene-wide switches (`Scene::flags`), from a frame the CPU could draw.
    flags: Option<super::Flags>,
    /// Scratch for `recoloured`: the instances that changed, and which tiles they mark.
    changed: Vec<u32>,
    marked: Vec<bool>,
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

/// Instances a frame may recolour and still take `recoloured`.
const RECOLOURED_MAX: usize = 256;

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
    /// Rows of the buffer moved by `dy` (down when positive) before the dirty tiles painted:
    /// a window can scroll its own copy by as much and copy only the rest.
    pub scrolled: Option<([u32; 4], i32)>,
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
            runs_scratch: Vec::new(),
            prev: None,
            resets: 0,
            flags: None,
            changed: Vec::new(),
            marked: Vec::new(),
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
        self.runs_scratch.clear();
        self.prev = None;
        self.flags = None;
        self.spare_bins.clear();
        self.bins_scratch.clear();
        self.flats.clear();
        self.redo.clear();
        self.scroll_scratch.clear();
        self.fill_scratch.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        self.image_stamps.clear_observed();
    }

    /// Syncs currently retained `El::cache()` `(node_id, signature)` entries into `out`
    /// (`Atlas::resident_caches`) so `RuntimeCore` elides cached subtrees during `live_offset`
    /// pan and active `live_scale` zoom gestures, matching GPU `Renderer::sync_resident_caches`.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_arch = "wasm32", test)),
        allow(dead_code)
    )]
    pub(crate) fn sync_resident_caches(&self, out: &mut HashMap<u64, u64>) {
        self.layer_cache.sync_resident(out);
    }

    /// Periodic soft trim during sustained activity: drops unshown cached layers untouched for
    /// several frames, releases unused scroll/blur/fill scratch, and shrinks oversized transient
    /// capacity with 2× hysteresis.
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    pub(crate) fn trim_unused(&mut self, resident: &mut HashMap<u64, u64>) {
        self.layer_cache.trim_unused(resident);
        self.image_stamps.trim_unused();
        self.pool.trim_scratch();
        self.scroll_scratch.trim_unused();
        self.blur_scratch.trim_unused();
        self.fill_scratch.get_mut().unwrap_or_else(|e| e.into_inner()).trim_unused();
        let (tiles, flats_len) = (self.hashes.len(), self.flats.len());
        shrink_cleared(&mut self.dirty, tiles); shrink_cleared(&mut self.marked, tiles);
        shrink_cleared(&mut self.redo, tiles); shrink_cleared(&mut self.next, tiles);
        shrink_cleared(&mut self.changed, RECOLOURED_MAX); shrink_cleared(&mut self.runs_scratch, damage::MAX_RECTS);
        shrink_cleared(&mut self.flats, flats_len);
        shrink_live(&mut self.hashes); shrink_live(&mut self.each);
        if let Some(prev) = &mut self.prev { shrink_live(&mut prev.instances); shrink_live(&mut prev.image_hashes); }
    }

    /// Releases cached layer bitmaps and retained per-frame scratch buffers on window rest: always
    /// drops unused layer cache entries plus previous-frame and auxiliary scratch (`prev`,
    /// `spare_bins`, `bins_scratch`, scroll/blur/fill scratch, and per-frame vectors) while keeping
    /// tile `hashes` intact for incremental wake; with `all = true` (hidden/minimized rest), frees
    /// every retained bitmap and tile hash buffer to zero capacity.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)), allow(dead_code))]
    pub(crate) fn give_back(&mut self, all: bool, resident: &mut HashMap<u64, u64>) -> bool {
        let dropped_active = self.layer_cache.give_back(all, resident);
        self.image_stamps.give_back(all);
        self.pool.give_back_scratch(all);
        self.scroll_scratch.release_all();
        self.blur_scratch.release_all();
        self.fill_scratch.get_mut().unwrap_or_else(|e| e.into_inner()).release_all();
        if dropped_active { self.image_stamps.clear_observed(); }
        self.generation = next_generation(self.generation);
        self.prev = None; self.next = Vec::new(); self.each = Vec::new();
        self.dirty = Vec::new(); self.dirty_rects.clear(); self.runs_scratch = Vec::new();
        self.changed = Vec::new(); self.marked = Vec::new();
        self.spare_bins = Bins::default(); self.bins_scratch = BinsScratch::default();
        self.flats = Vec::new(); self.redo = Vec::new();
        if all {
            self.hashes = Vec::new(); self.flags = None; self.size = (0, 0); self.stride = 0;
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
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test)),
        allow(dead_code)
    )]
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
        // A recoloured frame draws what the last one did, so whatever it needed it still does.
        if self.flags == Some(scene.flags()) && let Some(p) = self.recoloured(scene, target, start) { return Ok(p); }
        if let Some(why) = scene.blocking_needs_gpu() { return Err(why); }
        self.flags = Some(scene.flags());
        let wide = Threads { pool: &self.pool, extra: self.pool.threads() - 1 };
        self.spare_bins.refill_with_cache(scene, &mut self.bins_scratch, Some((&mut self.layer_cache, &mut self.image_stamps, &wide)));
        let binned = crate::time::now();
        damage::hashes(scene, &self.spare_bins, &mut self.each, &mut self.next, &mut self.flats, &mut self.image_stamps, &wide);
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
        let planning = crate::time::now();
        let mut shift = if all || resized || by_hash < MIN_SCROLL_TILES { None } else { self.prev.as_ref().and_then(|p| scroll::plan(p, scene, bins, &self.image_stamps, &Threads { pool: &self.pool, extra: self.pool.threads() - 1 }, &mut self.scroll_scratch)) };
        let touched = |s: &scroll::Shift<'_>, t: usize| {
            let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
            tx * super::bin::TILE_W < s.rect[2] && (tx + 1) * super::bin::TILE_W > s.rect[0] && ty * super::bin::TILE_H < s.rect[3] && (ty + 1) * super::bin::TILE_H > s.rect[1]
        };
        // A tile the move touched holds the right pixels only if it moved whole; any blur tile
        // dirtied by the scroll rectangle also expands across overlapping blur regions.
        let mut shift_dirty = std::mem::take(&mut self.marked);
        if let Some(s) = &shift {
            shift_dirty.clear();
            shift_dirty.extend((0..self.next.len()).map(|t| if touched(s, t) { bins.quiet[t] || !s.clean[t] } else { redo[t] }));
            propagate_blur_damage(bins, &mut shift_dirty);
            if shift_dirty.iter().filter(|&&d| d).count() >= by_hash {
                shift = None;
            }
        }
        let moving = crate::time::now();
        if let Some(s) = &shift {
            let movers = (s.clean.iter().filter(|&&c| c).count() / TILES_PER_THREAD).min(self.pool.threads() - 1);
            move_tiles(&Threads { pool: &self.pool, extra: movers }, target, scene.size, bins.cols, s.clean, s.dy);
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
        damage::rects_into(&self.dirty, bins.cols, scene.size, &mut self.runs_scratch, &mut self.dirty_rects);
        // Tile-aligned bounding box of the clean tiles moved in `touched(s, _)`: every tile is
        // either completely inside it (moved cleanly or overwritten by `dirty_rects`) or disjoint
        // from it (unchanged or overwritten by `dirty_rects`), and both source and destination
        // stay within `scene.size` because `tile_moved` verified `back` for every clean tile.
        let tile_count = bins.tile_count();
        let moved = shift.as_ref().and_then(|s| {
            let mut r = [u32::MAX, u32::MAX, 0u32, 0u32];
            for t in 0..tile_count {
                if touched(s, t) && !self.marked[t] {
                    let (tx, ty) = (t as u32 % bins.cols, t as u32 / bins.cols);
                    r[0] = r[0].min(tx * TILE_W);
                    r[1] = r[1].min(ty * TILE_H);
                    r[2] = r[2].max(((tx + 1) * TILE_W).min(scene.size.0));
                    r[3] = r[3].max(((ty + 1) * TILE_H).min(scene.size.1));
                }
            }
            (r[0] < r[2] && r[1] < r[3]).then_some((r, s.dy))
        });
        let mut final_rects = self.dirty_rects;
        if let Some((r, _)) = moved { final_rects.add_merged(r); }
        let rects = final_rects.to_vec();
        // Suppress the presenter scroll-copy plan if any backdrop blur (previous or current frame)
        // overlaps either the source or destination copy rect; `rects` still covers `moved`.
        let scrolled = moved.filter(|&(r, dy)| {
            scroll::blit_for(Some((r, dy)), scene.size).is_some_and(|blit| {
                let prev_blurs = self.prev.as_ref().map_or(&[][..], |p| p.bins.blurs.as_slice());
                !scroll::blur_overlaps_blit(&bins.blurs, blit) && !scroll::blur_overlaps_blit(prev_blurs, blit)
            })
        });
        self.generation = next_generation(self.generation);
        match &mut self.prev {
            Some(prev) => {
                prev.instances.clear();
                prev.instances.extend_from_slice(scene.instances);
                std::mem::swap(&mut prev.bins, &mut self.spare_bins);
                scroll::Prev::collect_image_hashes(scene, &self.image_stamps, &mut prev.image_hashes);
            }
            None => {
                let mut image_hashes = Vec::new();
                scroll::Prev::collect_image_hashes(scene, &self.image_stamps, &mut image_hashes);
                self.prev = Some(scroll::Prev {
                    instances: scene.instances.to_vec(),
                    bins: std::mem::take(&mut self.spare_bins),
                    image_hashes,
                });
            }
        }
        Ok(Painted { dirty_tiles: self.dirty.len(), tiles: report.tiles, rects, scrolled, hash_ns: super::ns(hashed - binned), plan_ns: super::ns(moving - planning), move_ns: super::ns(moved_at - moving), report, generation: self.generation, size: scene.size, stride: target.stride })
    }
}

impl CpuPainter {
    /// A frame that draws the last frame's instances, some of them in other colours (a spinner's
    /// dots, a caret's blink, a hover's fill) or with new texels (an animated image): the bins
    /// still hold, so it skips binning and hashing every tile, repaints only the tiles the
    /// changed instances reach, and rehashes only those. With nothing changed it touches
    /// nothing: no tile, no rect, nothing to present. None when the frame needs the full path.
    fn recoloured(&mut self, scene: &Scene<'_>, target: &mut Target<'_>, start: Instant) -> Option<Painted> {
        let prev = self.prev.as_mut()?;
        if self.hashes.is_empty() || self.size != scene.size || self.stride != target.stride || prev.instances.len() != scene.instances.len() || self.resets != scene.atlas_resets {
            return None;
        }
        // The whole list at memcmp's speed first: most frames that get here changed nothing.
        let images_unchanged = self.image_stamps.pages_unchanged(scene);
        if images_unchanged && bytemuck::cast_slice::<Instance, u8>(scene.instances) == bytemuck::cast_slice::<Instance, u8>(&prev.instances) {
            self.dirty.clear();
            self.dirty_rects.clear();
            self.generation = next_generation(self.generation);
            let mut report = Report { total_ns: super::ns(start.elapsed()), tiles: prev.bins.tile_count(), ..Report::default() };
            report.raster_ns = 0;
            return Some(Painted { tiles: report.tiles, hash_ns: report.total_ns, report, generation: self.generation, size: scene.size, stride: target.stride, ..Painted::default() });
        }
        self.changed.clear();
        for (n, (new, old)) in scene.instances.iter().zip(&prev.instances).enumerate() {
            let same = if bytemuck::bytes_of(new) == bytemuck::bytes_of(old) {
                if !images_unchanged
                    && new.kind() == Some(Kind::Image)
                    && self.image_stamps.page_changed(scene, new)
                {
                    if prev.bins.layers.iter().any(|l| {
                        (l.turn.is_some() || l.cache_ref.is_some())
                            && l.begin < n as u32
                            && (n as u32) < l.end
                    }) {
                        return None;
                    }
                    let b = prev.bins.bounds[n];
                    b[2] <= b[0]
                        || b[3] <= b[1]
                        || damage::instance(scene, &prev.bins, n, &mut self.image_stamps) == self.each[n]
                } else {
                    true
                }
            } else {
                false
            };
            if same { continue; }
            if self.changed.len() == RECOLOURED_MAX || !recolour(new, old) { return None; }
            // Inside a turned or cached layer it draws through the layer's end, which bins don't say.
            if prev.bins.layers.iter().any(|l| (l.turn.is_some() || l.cache_ref.is_some()) && l.begin < n as u32 && (n as u32) < l.end) { return None; }
            self.changed.push(n as u32);
        }
        if !prev.bins.layers.iter().all(|l| l.cache_ref.is_none_or(|r| self.layer_cache.contains(r))) {
            return None;
        }
        for &n in &self.changed {
            if scene.instances[n as usize].kind() == Some(Kind::Image) {
                prev.update_image_hash(n, scene, &self.image_stamps);
            }
        }
        let bins = &prev.bins;
        let tiles = bins.tile_count();
        self.marked.clear();
        self.marked.resize(tiles, false);
        for &n in &self.changed {
            let b = bins.bounds[n as usize];
            if b[2] <= b[0] || b[3] <= b[1] { continue; }
            let (tx0, tx1) = (b[0] as u32 / TILE_W, (b[2] as u32).div_ceil(TILE_W).min(bins.cols));
            for ty in b[1] as u32 / TILE_H..(b[3] as u32).div_ceil(TILE_H).min(bins.rows) {
                for tx in tx0..tx1 { self.marked[(ty * bins.cols + tx) as usize] = true; }
            }
        }
        // A blur touching a dirty tile repaints its whole region, propagated to a fixed point
        // across overlapping blurs in both paint orders.
        propagate_blur_damage(bins, &mut self.marked);
        self.dirty.clear();
        self.dirty.extend((0..tiles as u32).filter(|&t| self.marked[t as usize]));
        for &n in &self.changed {
            self.each[n as usize] = damage::instance(scene, bins, n as usize, &mut self.image_stamps);
            prev.instances[n as usize] = scene.instances[n as usize];
        }
        for &t in &self.dirty {
            self.hashes[t as usize] = damage::rehash(scene, bins, &self.each, &mut self.flats, t as usize);
        }
        let hashed = crate::time::now();
        let extra = raster_extra_threads(self.pool.threads(), &self.dirty, bins);
        let ctx = raster::RunScratch { cached: Some(&self.layer_cache), blur: Some(&mut self.blur_scratch) };
        let mut report = if self.dirty.is_empty() { Report::default() } else { raster::run_with_cache(scene, bins, target, &self.dirty, &Threads { pool: &self.pool, extra }, &Threads { pool: &self.pool, extra: self.pool.threads() - 1 }, ctx) };
        let done = crate::time::now();
        report.raster_ns = super::ns(done - hashed);
        report.total_ns = super::ns(done - start);
        report.tiles = tiles;
        damage::rects_into(&self.dirty, bins.cols, scene.size, &mut self.runs_scratch, &mut self.dirty_rects);
        let rects = self.dirty_rects.to_vec();
        self.image_stamps.observe_scene(scene);
        self.generation = next_generation(self.generation);
        Some(Painted { dirty_tiles: self.dirty.len(), tiles, rects, scrolled: None, hash_ns: super::ns(hashed - start), plan_ns: 0, move_ns: 0, report, generation: self.generation, size: scene.size, stride: target.stride })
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

/// Whether `new` is `old` in other colours: every word the same but its fill, a box's border and
/// `params.w` (an opacity, a text gamma), which no bin, bound or layer plan reads outside layers,
/// and opaque exactly where it was (the occluders and the tiles it covers whole stay). Layer scopes and blurs (whose opacity plans a layer) don't count.
fn recolour(new: &Instance, old: &Instance) -> bool {
    let (a, b): (&[u32; INSTANCE_WORDS], &[u32; INSTANCE_WORDS]) = (bytemuck::cast_ref(new), bytemuck::cast_ref(old));
    // The border is a colour only for boxes and gradients (a glyph's names its outline).
    let (border, shading_w) = match new.kind() {
        Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect) | None => return false,
        Some(Kind::Rect) => (true, true),
        Some(Kind::Glyph) => (false, true),
        Some(Kind::Gradient | Kind::Dashed | Kind::Radial) => (true, false),
        Some(Kind::Shadow | Kind::Inset | Kind::Segment | Kind::Triangle | Kind::Image) => (false, false),
    };
    (0..INSTANCE_WORDS).all(|k| {
        word::FILL.contains(&k)
            || (word::BORDER.contains(&k) && border)
            || (k == word::PARAMS_W && shading_w)
            || a[k] == b[k]
    }) && super::bin::opaque_box(new) == super::bin::opaque_box(old)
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

    /// Copies every contiguous run of clean tiles in tile-row `ty` from `src_row` to `dst_row`.
    fn copy_spans(&self, dst_row: &mut [u8], src_row: &[u8], ty: u32) {
        let row_clean = self.row_clean(ty);
        let mut tx = 0u32;
        while tx < self.cols {
            if !row_clean[tx as usize] {
                tx += 1;
                continue;
            }
            let start = tx;
            while tx < self.cols && row_clean[tx as usize] {
                tx += 1;
            }
            let x0 = (start * TILE_W) as usize * 4;
            let x1 = (tx * TILE_W).min(self.size.0) as usize * 4;
            dst_row[x0..x1].copy_from_slice(&src_row[x0..x1]);
        }
    }

    /// Copies one disjoint wave of destination rows starting at `dst_start` from `src_buf` (whose
    /// first byte is row `src_origin`) across `exec`'s threads.
    fn copy_wave(
        &self,
        exec: &dyn raster::Exec,
        dst_buf: &mut [u8],
        src_buf: &[u8],
        dst_start: u32,
        src_origin: u32,
        dy: i32,
    ) {
        use std::sync::Mutex;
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
                self.copy_spans(dst_row, src_row, ty);
            }
        });
    }

    /// Copies clean tile runs row by row in-place via `copy_within`, merging adjacent clean tiles
    /// into contiguous horizontal spans.
    fn move_sequential(&self, pixels: &mut [u8], dy: i32) {
        let tile_rows = self.size.1.div_ceil(TILE_H);
        let shift = dy.unsigned_abs();
        let copy_row = |pixels: &mut [u8], ty: u32, y: u32, src_y: u32| {
            let row_clean = self.row_clean(ty);
            let dst_row = y as usize * self.stride;
            let src_row = src_y as usize * self.stride;
            let mut tx = 0u32;
            while tx < self.cols {
                if !row_clean[tx as usize] {
                    tx += 1;
                    continue;
                }
                let start = tx;
                while tx < self.cols && row_clean[tx as usize] {
                    tx += 1;
                }
                let x0 = (start * TILE_W) as usize * 4;
                let x1 = (tx * TILE_W).min(self.size.0) as usize * 4;
                pixels.copy_within(src_row + x0..src_row + x1, dst_row + x0);
            }
        };
        if dy > 0 {
            for ty in (0..tile_rows).rev() {
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in (a..b).rev() {
                    copy_row(pixels, ty, y, y - shift);
                }
            }
        } else {
            for ty in 0..tile_rows {
                if !self.row_clean(ty).iter().any(|&c| c) { continue; }
                let (a, b) = (ty * TILE_H, ((ty + 1) * TILE_H).min(self.size.1));
                for y in a..b {
                    copy_row(pixels, ty, y, y + shift);
                }
            }
        }
    }
}

/// Moves the tiles the scroll left clean `dy` rows (down when positive): each takes what was
/// `dy` rows back. Adjacent clean tiles on a row copy together as one contiguous span. Larger
/// shifts (`|dy| >= MIN_WAVE_ROWS`) split into disjoint `|dy|`-row waves whose source and
/// destination slices don't overlap, running each wave across `threads`'s workers in row order
/// that reads every row before it is written (bottom up for a move down); smaller shifts copy
/// sequentially in place. The rest repaint, so they aren't moved.
pub(super) fn move_tiles(threads: &dyn raster::Exec, target: &mut Target<'_>, size: (u32, u32), cols: u32, clean: &[bool], dy: i32) {
    let shift = dy.unsigned_abs();
    if shift == 0 || shift >= size.1 || size.0 == 0 { return; }
    let grid = MoveGrid { size, stride: target.stride, cols, clean };
    if threads.threads() <= 1 || shift < MIN_WAVE_ROWS {
        grid.move_sequential(target.pixels, dy);
        return;
    }
    if dy > 0 {
        let mut dst_end = size.1;
        while dst_end > shift {
            let dst_start = dst_end.saturating_sub(shift).max(shift);
            if grid.any_clean_in_rows(dst_start, dst_end) {
                let split = dst_start as usize * grid.stride;
                let (src_buf, dst_rest) = target.pixels.split_at_mut(split);
                let wave_bytes = ((dst_end - dst_start) as usize * grid.stride).min(dst_rest.len());
                grid.copy_wave(threads, &mut dst_rest[..wave_bytes], src_buf, dst_start, 0, dy);
            }
            dst_end = dst_start;
        }
    } else {
        let limit = size.1 - shift;
        let mut dst_start = 0u32;
        while dst_start < limit {
            let dst_end = (dst_start + shift).min(limit);
            if grid.any_clean_in_rows(dst_start, dst_end) {
                let split = dst_end as usize * grid.stride;
                let (dst_all, src_buf) = target.pixels.split_at_mut(split);
                let dst_buf = &mut dst_all[dst_start as usize * grid.stride..];
                grid.copy_wave(threads, dst_buf, src_buf, dst_start, dst_end, dy);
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

#[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)), allow(dead_code))]
#[inline]
fn shrink_cleared<T>(v: &mut Vec<T>, target: usize) { v.clear(); if v.capacity() > target.saturating_mul(2) { v.shrink_to(target); } }
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)), allow(dead_code))]
#[inline]
fn shrink_live<T>(v: &mut Vec<T>) { if v.capacity() > v.len().saturating_mul(2) { v.shrink_to(v.len()); } }
