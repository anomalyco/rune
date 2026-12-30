//! Bounded localized-patch fast path for [`CpuPainter`]: handles both pure recolours (same
//! geometry) and localized geometry/shape updates (such as live chart bars, progress fills,
//! shimmers, and moving glyphs/rects) without re-binning or re-hashing the entire viewport.

use rune_core::time::Instant;
use rune_paint::{INSTANCE_WORDS, Instance, Kind, word};

use super::super::bin::{self, Layer, TILE_H, TILE_W};
use super::super::{Report, Scene, Target, damage, raster};
use super::super::effect::CpuEffectHook;
use super::{
    CpuPainter, MIN_SCROLL_TILES, Painted, Threads, effect_backdrops_hash, next_generation,
    propagate_backdrop_damage, raster_extra_threads,
};

/// Pure recolour-only instances allowed without a dirty-tile cap so fullscreen background and
/// theme-colour fades still skip full binning.
const RECOLOURED_MAX: usize = 256;
/// Maximum changed instances accepted by the bounded localized-patch fast path.
pub(super) const LOCALIZED_MAX: usize = 1024;
/// Maximum distinct dirty tiles accepted when geometry changes or changes exceed `RECOLOURED_MAX`.
const LOCALIZED_MAX_TILES: usize = 128;
/// Maximum packed `(tile, inst)` CSR membership edits accepted before falling back to full binning.
const LOCALIZED_MAX_EDITS: usize = 4096;
/// Maximum occluded tile visits scanned before bailing out so huge primitives moving behind a
/// full-screen cover never spend unbounded time in tile loops.
const CULLED_SCAN_MAX: usize = 8192;
/// Minimum rigid-shift `Glyph`/`Rect` voters before a `>= MIN_SCROLL_TILES` geometry patch
/// yields to the full path so `scroll::plan` + `move_tiles` / `ScrollBlit` can run (matching
/// `scroll::plan`'s `count < 8` threshold).
const MIN_SCROLL_VOTERS: usize = 8;

/// Bitmask of `scene.glyph_pages` indices whose CPU mask backing is present and non-empty
/// (`len() >= ATLAS_SIZE`), or `None` when more than 64 pages exist (conservative bailout).
#[inline]
pub(super) fn glyph_page_mask(scene: &Scene<'_>) -> Option<u64> {
    if scene.glyph_pages.len() > 64 {
        return None;
    }
    let mut mask = 0u64;
    for (idx, page) in scene.glyph_pages.iter().enumerate() {
        if page.len() >= rune_paint::ATLAS_SIZE as usize {
            mask |= 1u64 << idx;
        }
    }
    Some(mask)
}

#[derive(Clone, Copy)]
struct PatchEntry {
    new_b: [i32; 4],
    /// Precomputed `damage::instance` hash when an unchanged-bytes `Kind::Image` was already hashed
    /// during the scan to test whether mutated page texels changed its sampled crop.
    each: Option<u64>,
}

/// Reusable scratch buffers for [`CpuPainter::localized_patch`], keeping steady-state localized
/// frames free of heap allocations while shrinking on `trim_unused` and freeing on `give_back`.
#[derive(Default)]
pub(super) struct PatchScratch {
    entries: Vec<PatchEntry>,
    edits: Vec<u64>,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_entries: usize,
    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    peak_edits: usize,
}

impl PatchScratch {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.edits.clear();
    }

    #[cfg_attr(
        not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
        allow(dead_code)
    )]
    pub(super) fn trim_unused(&mut self) {
        super::super::shrink_hysteresis(&mut self.entries, self.peak_entries);
        super::super::shrink_hysteresis(&mut self.edits, self.peak_edits);
        self.peak_entries = 0;
        self.peak_edits = 0;
    }

    #[cfg_attr(
        not(any(
            target_os = "windows",
            target_os = "linux",
            target_os = "macos",
            target_arch = "wasm32",
            test
        )),
        allow(dead_code)
    )]
    pub(super) fn release_all(&mut self) {
        self.peak_entries = 0;
        self.peak_edits = 0;
        super::super::clear_and_release(&mut self.entries);
        super::super::clear_and_release(&mut self.edits);
    }

    #[cfg(test)]
    pub(super) fn retained_bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<PatchEntry>()
            + self.edits.capacity() * std::mem::size_of::<u64>()
    }

    #[cfg(test)]
    pub(super) fn capacities(&self) -> (usize, usize) {
        (self.entries.capacity(), self.edits.capacity())
    }
}

impl CpuPainter {
    /// Bounded localized-patch fast path: handles unchanged frames (`memcmp`), pure recolours
    /// (same geometry and occlusion), and localized leaf-primitive geometry/shape updates
    /// (`<= LOCALIZED_MAX` changed instances touching `<= LOCALIZED_MAX_TILES` distinct tiles).
    ///
    /// Preserves exact bit-for-bit parity with the full `Bins::refill_with_cache` + `damage::hashes`
    /// path: updates only changed instances in `prev.instances` / `prev.bins.bounds` / `self.each`,
    /// patches only modified tile bins via `Bins::patch_tiles` in strict ascending painter order,
    /// and rehashes/rasterizes only dirty tiles. Transient scratch buffers (`self.changed`,
    /// `self.marked`, `self.dirty`, `self.patch_scratch`) may be overwritten before a bailout,
    /// while persistent retained state (`prev`, `self.hashes`, `self.each`, `self.layer_cache`,
    /// `self.generation`) stays untouched until every eligibility and soundness check passes.
    pub(super) fn localized_patch(
        &mut self,
        scene: &Scene<'_>,
        target: &mut Target<'_>,
        start: Instant,
        effect_hook: Option<&mut CpuEffectHook<'_>>,
    ) -> Option<Painted> {
        let prev = self.prev.as_mut()?;
        let prev_glyph_pages = self.glyph_pages?;
        let cur_glyph_pages = glyph_page_mask(scene)?;
        let clear_bits = scene.clear.map(f32::to_bits);
        if self.hashes.is_empty()
            || self.size != scene.size
            || self.stride != target.stride
            || prev.instances.len() != scene.instances.len()
            || self.each.len() != scene.instances.len()
            || self.hashes.len() != prev.bins.tile_count()
            || self.resets != scene.atlas_resets
            || (prev_glyph_pages & !cur_glyph_pages) != 0
            || (self.has_outlines && scene.outlines.is_none())
            || self.clear != clear_bits
            || self.effect_backdrops_hash != effect_backdrops_hash(scene)
            || (scene.cpu_effects && !scene.effects_unchanged && prev.bins.has_effects)
        {
            return None;
        }
        let backdrop_filters_unchanged = prev.bins.blurs.iter().all(|&(at, _)| {
            let idx = at as usize;
            let Some(inst) = scene.instances.get(idx) else { return false };
            let b = prev.bins.bounds[idx];
            !(b[2] > b[0]
                && b[3] > b[1]
                && inst.kind() == Some(Kind::BackdropBlur)
                && inst.params[2] == rune_paint::BACKDROP_FILTER_PARAM)
                || damage::instance(scene, &prev.bins, idx, &mut self.image_stamps)
                    == self.each[idx]
        });
        if !backdrop_filters_unchanged {
            return None;
        }
        // The whole list at memcmp's speed first: most idle frames changed nothing.
        let images_unchanged = self.image_stamps.pages_unchanged(scene);
        if images_unchanged
            && bytemuck::cast_slice::<Instance, u8>(scene.instances)
                == bytemuck::cast_slice::<Instance, u8>(&prev.instances)
        {
            self.dirty.clear();
            self.dirty_rects.clear();
            self.generation = next_generation(self.generation);
            let mut report = Report {
                total_ns: super::super::ns(start.elapsed()),
                tiles: prev.bins.tile_count(),
                ..Report::default()
            };
            report.raster_ns = 0;
            return Some(Painted {
                tiles: report.tiles,
                hash_ns: report.total_ns,
                report,
                generation: self.generation,
                size: scene.size,
                stride: target.stride,
                ..Painted::default()
            });
        }

        let (w, h) = scene.size;
        let (cols, rows) = (prev.bins.cols, prev.bins.rows);
        let layers = &prev.bins.layers;

        self.changed.clear();
        self.patch_scratch.entries.clear();
        let mut has_geom_change = false;
        let mut shift_votes = [((0i32, 0i32), 0u16); 4];
        let mut shift_decrements = 0usize;
        let mut layer_cur = 0usize;
        let mut tc_layer_cur = 0usize;

        for (n, (new, old)) in scene.instances.iter().zip(&prev.instances).enumerate() {
            let n_u32 = n as u32;
            if bytemuck::bytes_of(new) == bytemuck::bytes_of(old) {
                if !images_unchanged
                    && new.kind() == Some(Kind::Image)
                    && self.image_stamps.page_changed(scene, new)
                {
                    if in_turned_or_cached_layer(layers, &mut tc_layer_cur, n_u32) {
                        return None;
                    }
                    let b = prev.bins.bounds[n];
                    if b[2] > b[0] && b[3] > b[1] {
                        let hash = damage::instance(scene, &prev.bins, n, &mut self.image_stamps);
                        if hash != self.each[n] {
                            if self.changed.len() == LOCALIZED_MAX {
                                return None;
                            }
                            self.changed.push(n_u32);
                            self.patch_scratch.entries.push(PatchEntry {
                                new_b: b,
                                each: Some(hash),
                            });
                        }
                    }
                }
                continue;
            }

            if self.changed.len() == LOCALIZED_MAX {
                return None;
            }

            // Case A: recolour-only (identical bounds, tile coverage, and opaque-box status).
            if recolour(new, old) {
                // Inside a turned or cached layer it draws through the layer's end, which bins don't say.
                if in_turned_or_cached_layer(layers, &mut tc_layer_cur, n_u32) {
                    return None;
                }
                self.changed.push(n_u32);
                self.patch_scratch.entries.push(PatchEntry {
                    new_b: prev.bins.bounds[n],
                    each: None,
                });
                continue;
            }

            // Case B: localized geometry/shape update on a safe top-level leaf primitive.
            if !is_safe_leaf_kind(old.kind()) || !is_safe_leaf_kind(new.kind()) {
                return None;
            }
            // Spatial instances bin at their shifted/clipped bounds (see `damage::hashes`); this
            // path only computes raw `pixel_bounds`, so defer geometry updates to the full path.
            if old.spatial_id() != 0 || new.spatial_id() != 0 {
                return None;
            }
            // Never bypass `NeedsGpu::OutlineGlyph` when a glyph switches to Slug or an absent page.
            if new.kind() == Some(Kind::Glyph) && scene.glyph_needs_gpu(new) {
                return None;
            }
            // Must sit outside every layer scope so `prev.bins.layers`, `scope`, `within`, and
            // scissor clips stay bit-for-bit identical to a fresh `Bins::refill_with_cache`.
            if in_any_layer(layers, &mut layer_cur, n_u32) {
                return None;
            }
            let old_b = prev.bins.bounds[n];
            let new_b = bin::pixel_bounds(new, w as i32, h as i32);
            // Neither `old` nor `new` may trigger full-tile occlusion culling (`Bins::covered`).
            if bin::may_occlude_full_tile(old, old_b, w, h, cols, rows)
                || bin::may_occlude_full_tile(new, new_b, w, h, cols, rows)
            {
                return None;
            }
            if let Some(delta) = scroll_shift_delta(new, old, scene.size) {
                record_shift_vote(&mut shift_votes, &mut shift_decrements, delta);
            }
            has_geom_change = true;
            self.changed.push(n_u32);
            self.patch_scratch
                .entries
                .push(PatchEntry { new_b, each: None });
        }

        if !prev
            .bins
            .layers
            .iter()
            .all(|l| l.cache_ref.is_none_or(|r| self.layer_cache.contains(r)))
        {
            return None;
        }

        let tile_cap = if has_geom_change || self.changed.len() > RECOLOURED_MAX {
            LOCALIZED_MAX_TILES
        } else {
            usize::MAX
        };

        let bins = &prev.bins;
        let tiles = bins.tile_count();
        if tiles >= bin::MAX_PATCH_TILES as usize {
            return None;
        }
        self.marked.clear();
        self.marked.resize(tiles, false);
        self.dirty.clear();
        self.patch_scratch.edits.clear();

        let mut dirty_count = 0usize;
        let mut culled_scans = 0usize;
        let mut culled_delta: i64 = 0;

        for (&n, entry) in self.changed.iter().zip(&self.patch_scratch.entries) {
            let old_r = tile_range(bins.bounds[n as usize], cols, rows);
            let new_r = tile_range(entry.new_b, cols, rows);

            if old_r == new_r {
                for ty in old_r.2..old_r.3 {
                    let row = (ty * cols) as usize;
                    for tx in old_r.0..old_r.1 {
                        let t = row + tx as usize;
                        if bins.is_culled_in_tile(t, n) {
                            culled_scans += 1;
                            if culled_scans > CULLED_SCAN_MAX {
                                return None;
                            }
                            continue;
                        }
                        if !self.marked[t] {
                            dirty_count += 1;
                            if dirty_count > tile_cap {
                                return None;
                            }
                            self.marked[t] = true;
                            self.dirty.push(t as u32);
                        }
                    }
                }
                continue;
            }

            // Tile footprint changed: record Remove/Add edits for `old_r Δ new_r` and mark `old_r ∪ new_r`.
            for ty in old_r.2..old_r.3 {
                let row = (ty * cols) as usize;
                let in_new_y = ty >= new_r.2 && ty < new_r.3;
                for tx in old_r.0..old_r.1 {
                    let t = row + tx as usize;
                    let in_new = in_new_y && tx >= new_r.0 && tx < new_r.1;
                    if bins.is_culled_in_tile(t, n) {
                        culled_scans += 1;
                        if culled_scans > CULLED_SCAN_MAX {
                            return None;
                        }
                        if !in_new {
                            culled_delta -= 1;
                        }
                        continue;
                    }
                    if !in_new {
                        if self.patch_scratch.edits.len() == LOCALIZED_MAX_EDITS {
                            return None;
                        }
                        self.patch_scratch
                            .edits
                            .push(bin::pack_edit(t as u32, n, false));
                    }
                    if !self.marked[t] {
                        dirty_count += 1;
                        if dirty_count > tile_cap {
                            return None;
                        }
                        self.marked[t] = true;
                        self.dirty.push(t as u32);
                    }
                }
            }
            for ty in new_r.2..new_r.3 {
                let row = (ty * cols) as usize;
                let in_old_y = ty >= old_r.2 && ty < old_r.3;
                for tx in new_r.0..new_r.1 {
                    if in_old_y && tx >= old_r.0 && tx < old_r.1 {
                        continue;
                    }
                    let t = row + tx as usize;
                    if bins.is_culled_in_tile(t, n) {
                        culled_scans += 1;
                        if culled_scans > CULLED_SCAN_MAX {
                            return None;
                        }
                        culled_delta += 1;
                        continue;
                    }
                    if self.patch_scratch.edits.len() == LOCALIZED_MAX_EDITS {
                        return None;
                    }
                    self.patch_scratch
                        .edits
                        .push(bin::pack_edit(t as u32, n, true));
                    if !self.marked[t] {
                        dirty_count += 1;
                        if dirty_count > tile_cap {
                            return None;
                        }
                        self.marked[t] = true;
                        self.dirty.push(t as u32);
                    }
                }
            }
        }

        // A blur or CPU effect slot touching a dirty tile repaints its whole region, propagated
        // to a fixed point across overlapping barriers in both paint orders.
        if (!bins.blurs.is_empty() || !bins.effect_members.is_empty()) && dirty_count > 0 {
            propagate_backdrop_damage(bins, &mut self.marked);
            self.dirty.clear();
            self.dirty
                .extend((0..tiles as u32).filter(|&t| self.marked[t as usize]));
            dirty_count = self.dirty.len();
            if dirty_count > tile_cap {
                return None;
            }
        } else if self.dirty.len() > 1 {
            rune_core::sort::sort_u32(&mut self.dirty);
        }

        // Yield rigid scroll/slide frames conservatively to the full path so `scroll::plan` +
        // `move_tiles` / `ScrollBlit` run (`best_count + shift_decrements` upper-bounds every shift).
        let max_possible_shift_votes = shift_votes
            .iter()
            .map(|&(_, c)| usize::from(c))
            .max()
            .unwrap_or(0)
            + shift_decrements;
        if has_geom_change
            && dirty_count >= MIN_SCROLL_TILES
            && max_possible_shift_votes >= MIN_SCROLL_VOTERS
        {
            return None;
        }

        // === Commit phase: all bailout guards passed; infallible from here ===
        self.patch_scratch.peak_entries = self
            .patch_scratch
            .peak_entries
            .max(self.patch_scratch.entries.len());
        self.patch_scratch.peak_edits = self
            .patch_scratch
            .peak_edits
            .max(self.patch_scratch.edits.len());

        let bins = &mut prev.bins;
        for (&n, entry) in self.changed.iter().zip(&self.patch_scratch.entries) {
            bins.bounds[n as usize] = entry.new_b;
        }
        if culled_delta >= 0 {
            let add = culled_delta as u64;
            debug_assert!(usize::try_from(add).is_ok());
            bins.culled = bins.culled.saturating_add(add as usize);
        } else {
            let sub = culled_delta.unsigned_abs();
            debug_assert!(sub <= bins.culled as u64);
            bins.culled = bins.culled.saturating_sub(sub as usize);
        }

        if !self.patch_scratch.edits.is_empty() {
            rune_core::sort::sort_u64(&mut self.patch_scratch.edits);
            bins.patch_tiles(&mut self.spare_bins, &self.patch_scratch.edits);
        }

        for (&n, entry) in self.changed.iter().zip(&self.patch_scratch.entries) {
            let idx = n as usize;
            let old_is_image = prev.instances[idx].kind() == Some(Kind::Image);
            let new_is_image = scene.instances[idx].kind() == Some(Kind::Image);
            self.each[idx] = match entry.each {
                Some(h) => h,
                None if entry.new_b[2] > entry.new_b[0] && entry.new_b[3] > entry.new_b[1] => {
                    damage::instance(scene, &prev.bins, idx, &mut self.image_stamps)
                }
                None => 0,
            };
            prev.instances[idx] = scene.instances[idx];
            if new_is_image {
                prev.update_image_hash(n, scene, &self.image_stamps);
            } else if old_is_image {
                prev.remove_image_hash(n);
            }
        }

        let bins = &prev.bins;
        for &t in &self.dirty {
            self.hashes[t as usize] =
                damage::rehash(scene, bins, &self.each, &mut self.flats, t as usize);
            self.peak_flats = self.peak_flats.max(self.flats.len());
        }
        let hashed = rune_core::time::now();
        let extra = raster_extra_threads(self.pool.threads(), &self.dirty, bins);
        let ctx = raster::RunScratch {
            cached: Some(&self.layer_cache),
            blur: Some(&mut self.blur_scratch),
            effect_scratch: Some(&mut self.effect_scratch),
            effect_hook,
        };
        let mut report = if self.dirty.is_empty() {
            Report::default()
        } else {
            raster::run_with_cache(
                scene,
                bins,
                target,
                &self.dirty,
                &Threads {
                    pool: &self.pool,
                    extra,
                },
                &Threads {
                    pool: &self.pool,
                    extra: self.pool.threads() - 1,
                },
                ctx,
            )
        };
        let done = rune_core::time::now();
        report.raster_ns = super::super::ns(done - hashed);
        report.total_ns = super::super::ns(done - start);
        report.tiles = tiles;
        damage::rects_into(
            &self.dirty,
            bins.cols,
            scene.size,
            &mut self.rect_scratch,
            &mut self.dirty_rects,
        );
        let rects = self.dirty_rects.to_vec();
        self.layer_cache.touch_active(&prev.bins.layers);
        self.glyph_pages = Some(cur_glyph_pages);
        self.has_outlines = scene.outlines.is_some();
        self.image_stamps.observe_scene(scene);
        self.generation = next_generation(self.generation);
        Some(Painted {
            dirty_tiles: self.dirty.len(),
            tiles,
            rects,
            scrolled: None,
            hash_ns: super::super::ns(hashed - start),
            plan_ns: 0,
            move_ns: 0,
            report,
            generation: self.generation,
            size: scene.size,
            stride: target.stride,
        })
    }
}

/// Whether `new` is `old` in other colours: every word the same but its fill, a box's border and
/// `params.w` (an opacity, a text gamma), which no bin, bound or layer plan reads outside layers,
/// and opaque exactly where it was (the occluders and the tiles it covers whole stay). Layer
/// scopes, effects, and blurs don't count.
fn recolour(new: &Instance, old: &Instance) -> bool {
    let (a, b): (&[u32; INSTANCE_WORDS], &[u32; INSTANCE_WORDS]) =
        (bytemuck::cast_ref(new), bytemuck::cast_ref(old));
    // The border is a colour only for boxes and gradients (a glyph's names its outline).
    let (border, shading_w) = match new.kind() {
        Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect) | None => {
            return false;
        }
        Some(Kind::Rect) => (true, true),
        Some(Kind::Glyph) => (false, true),
        Some(Kind::Gradient | Kind::Dashed | Kind::Radial) => (true, false),
        Some(Kind::Shadow | Kind::Inset | Kind::Segment | Kind::Triangle | Kind::Image) => {
            (false, false)
        }
    };
    (0..INSTANCE_WORDS).all(|k| {
        word::FILL.contains(&k)
            || (word::BORDER.contains(&k) && border)
            || (k == word::PARAMS_W && shading_w)
            || a[k] == b[k]
    }) && bin::opaque_box(new) == bin::opaque_box(old)
}

/// Leaf primitive kinds whose pixel bounds depend solely on their own 128-byte record when drawn
/// outside every layer scope (`within == TOP`).
#[inline]
fn is_safe_leaf_kind(kind: Option<Kind>) -> bool {
    match kind {
        Some(
            Kind::Rect
            | Kind::Shadow
            | Kind::Glyph
            | Kind::Inset
            | Kind::Gradient
            | Kind::Segment
            | Kind::Triangle
            | Kind::Image
            | Kind::Dashed
            | Kind::Radial,
        ) => true,
        Some(Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur) | None => false,
    }
}

/// Monotonic cursor check for whether `n` lies strictly inside any turned or cached layer scope.
///
/// Requires `n` to be queried in non-decreasing order; relies on `Bins::layers` being ordered by
/// strictly ascending `begin` with properly nested `[begin, end]` spans (`plan_layers_inner`).
#[inline]
fn in_turned_or_cached_layer(layers: &[Layer], cursor: &mut usize, n: u32) -> bool {
    while *cursor < layers.len()
        && ((layers[*cursor].turn.is_none()
            && layers[*cursor].cache_ref.is_none()
            && !layers[*cursor].cpu_effect
            && !matches!(layers[*cursor].show, super::super::bin::Show::InlineCutout(_)))
            || layers[*cursor].end <= n)
    {
        *cursor += 1;
    }
    layers.get(*cursor).is_some_and(|l| l.begin < n)
}

/// Monotonic cursor check for whether `n` lies inside any planned layer scope (including unclosed
/// hidden layers whose `end` is the inclusive last instance index).
///
/// Requires `n` to be queried in non-decreasing order; relies on `Bins::layers` being ordered by
/// strictly ascending `begin` with properly nested `[begin, end]` spans (`plan_layers_inner`).
#[inline]
fn in_any_layer(layers: &[Layer], cursor: &mut usize, n: u32) -> bool {
    while *cursor < layers.len() && layers[*cursor].end < n {
        *cursor += 1;
    }
    layers.get(*cursor).is_some_and(|l| l.begin <= n)
}

/// Half-open tile range `(tx0, tx1, ty0, ty1)` matching `Bins::refill_with_cache`'s tile loop.
#[inline]
fn tile_range(b: [i32; 4], cols: u32, rows: u32) -> (u32, u32, u32, u32) {
    if b[2] <= b[0] || b[3] <= b[1] {
        return (0, 0, 0, 0);
    }
    (
        b[0] as u32 / TILE_W,
        (b[2] as u32).div_ceil(TILE_W).min(cols),
        b[1] as u32 / TILE_H,
        (b[3] as u32).div_ceil(TILE_H).min(rows),
    )
}

/// Whole-pixel 2D shift `(dx, dy)` when `(old, new)` is a rigid move of a `Glyph` or `Rect`
/// matching `scroll::plan`'s voting criteria.
#[inline]
fn scroll_shift_delta(new: &Instance, old: &Instance, size: (u32, u32)) -> Option<(i32, i32)> {
    if !matches!(new.kind(), Some(Kind::Glyph | Kind::Rect)) || old.kind() != new.kind() {
        return None;
    }
    if new.rect[2] != old.rect[2] || new.rect[3] != old.rect[3] {
        return None;
    }
    let (dx, dy) = (new.rect[0] - old.rect[0], new.rect[1] - old.rect[1]);
    ((dx != 0.0 || dy != 0.0)
        && dx.fract() == 0.0
        && dy.fract() == 0.0
        && dx.abs() < size.0 as f32
        && dy.abs() < size.1 as f32)
        .then_some((dx as i32, dy as i32))
}

/// 4-slot Misra-Gries stack counter tracking per-`(dx, dy)` votes plus `decrements` so
/// `max(count) + decrements` is a sound upper bound on every shift's true vote count.
#[inline]
fn record_shift_vote(
    votes: &mut [((i32, i32), u16); 4],
    decrements: &mut usize,
    delta: (i32, i32),
) {
    for slot in votes.iter_mut() {
        if slot.1 > 0 && slot.0 == delta {
            slot.1 = slot.1.saturating_add(1);
            return;
        }
    }
    for slot in votes.iter_mut() {
        if slot.1 == 0 {
            *slot = (delta, 1);
            return;
        }
    }
    for slot in votes.iter_mut() {
        slot.1 -= 1;
    }
    *decrements += 1;
}
