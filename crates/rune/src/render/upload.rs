//! Per-frame uploads: instances, globals, and glyph and image atlas rows.
//!
//! Writes go through the renderer's `Staging`, so a steady frame allocates no buffers. They are
//! recorded into the frame's encoder where the renderer first uses it (`flush_uploads`, at the
//! start of `encode_layers*` and `draw_target_range_with`), or submitted ahead of a draw into a
//! caller's pass (`draw_range*`) and of `Renderer::submit`. Globals are written only when they
//! change, and instances only in the spans that changed.

use std::sync::atomic::{AtomicU64, Ordering};

use rune_staging::Staging;

use super::*;

mod block_hash;
pub(super) mod image_fast;
mod occlude;
use block_hash::{Baseline, DiffOutcome, diff_with_hashes, diff_with_shadow, write_patched_slots};
#[cfg(test)]
use bytemuck::Zeroable;
#[cfg(test)]
use block_hash::{BLOCK, hash_block_batch, hash_block_bytes, same};
#[cfg(all(test, not(target_arch = "wasm32")))]
use block_hash::SHADOW_QUIET_AFTER;
pub(crate) use image_fast::is_unit_aligned_image;
pub(crate) use occlude::occluder_opaque_box_max_area;

/// Upload state: the staging, and what the instance and globals buffers hold.
pub(super) struct Uploads {
    /// Made on the first upload, which brings the queue.
    staging: Option<Staging>,
    /// Device cached on first upload so standalone renderers without an attached host `GpuHandle`
    /// can still recreate an oversized instance buffer on `trim_unused` / `give_back`.
    #[cfg(not(target_arch = "wasm32"))]
    device: Option<wgpu::Device>,
    /// A compositor's `Frame::write_buffer`s, recorded into the frame's encoder as they come and
    /// sealed when it's submitted. Apart from `staging`, whose `submit` would seal them early.
    frame_writes: Option<Staging>,
    /// CPU tracking state for what the GPU instance buffer currently holds.
    baseline: Baseline,
    /// Whether `image_batches`, `effects` and `has_layers` were made from the current instances:
    /// false once the list's length or an instance's batch-relevant fields change.
    batched: bool,
    /// Whether the current instances hold a layer.
    has_layers: bool,
    /// The viewport last written to globals (`width << 32 | height`, `u64::MAX` before any).
    viewport: AtomicU64,
    /// Gamma-space blend, byte-source, and packed scroll-fade stops last written to globals.
    srgb: Option<(bool, bool, [u32; 2])>,
    /// `Staging::lost` as last seen by `prepare` and by `upload_images`.
    lost: (u64, u64),
    /// `Atlas::resets` as last seen by `prepare`, so page resets invalidate layer render reuse
    /// even when zero new glyphs upload on the same frame.
    atlas_resets: u64,
    /// `(paint, patched, (ptr, len))` of the next live UI frame (`Renderer::next_instances`).
    pub(super) next: Option<(u64, Option<Vec<u32>>, (usize, usize))>,
    /// The last `prepare` wrote only a loop-only frame's slots.
    patched: bool,
    /// Rows of a narrow glyph atlas rectangle, gathered from the page's full-width CPU copy and
    /// reused across frames (bounded by [`RECT_GATHER_MAX`]).
    atlas_rect: Vec<u8>,
    /// Concatenated instance scratch for [`Renderer::prepare_lists`].
    pub(super) lists: Vec<Instance>,
    /// Reused span scratch when promoting 1:1 `Kind::Image` instances on GPU upload.
    promoted: Vec<Instance>,
    /// Conservative front-to-back opaque-occluder map for skipping hidden draw subranges.
    pub(super) occlusion: occlude::Occlusion,
    /// Opt-in emitted-draw and upload telemetry for the compact gray-glyph measurement gate.
    pub(super) glyph_pack: draw::GlyphPackRecorder,
    gauge: procwatch::Lease,
    #[cfg(test)]
    pub(super) globals_writes: u64,
    #[cfg(test)]
    pub(super) batch_runs: u64,
}

impl Default for Uploads {
    fn default() -> Uploads {
        static UPLOADS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.uploads");
        Uploads { staging: None, #[cfg(not(target_arch = "wasm32"))] device: None, frame_writes: None, baseline: Baseline::Empty, batched: false, has_layers: false, viewport: AtomicU64::new(u64::MAX), srgb: None, lost: (0, 0), atlas_resets: 0, next: None, patched: false, atlas_rect: Vec::new(), lists: Vec::new(), promoted: Vec::new(), occlusion: occlude::Occlusion::default(), glyph_pack: draw::GlyphPackRecorder::default(), gauge: procwatch::Lease::empty(&UPLOADS_GAUGE),
            #[cfg(test)] globals_writes: 0, #[cfg(test)] batch_runs: 0 }
    }
}

impl Uploads {
    /// Forgets what the instance buffer holds, so the next frame writes and batches it all.
    pub(super) fn forget_instances(&mut self) {
        let had = self.baseline.heap_bytes() > 0;
        self.baseline = Baseline::Empty;
        self.batched = false;
        self.occlusion.invalidate();
        if had { self.sync_gauge(); }
    }
    pub(super) fn invalidate_ui_baseline(&mut self) {
        self.next = None;
        let prev = self.baseline.heap_bytes();
        self.baseline.demote_to_hashes();
        if self.baseline.heap_bytes() != prev { self.sync_gauge(); }
    }

    #[inline]
    pub(super) fn shadow_instances(&self) -> Option<&[Instance]> { self.baseline.shadow_instances() }

    pub(super) fn staging(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Staging {
        #[cfg(not(target_arch = "wasm32"))]
        if self.device.is_none() {
            self.device = Some(device.clone());
        }
        self.staging.get_or_insert_with(|| Staging::new(device, queue)).clone()
    }

    /// Syncs `rune.render.uploads` for `baseline`, `lists`, and `promoted` retained capacities.
    #[inline]
    pub(super) fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let scratch = (self.lists.capacity() + self.promoted.capacity()) * std::mem::size_of::<Instance>();
            self.gauge.set(self.baseline.heap_bytes() + scratch);
        }
    }

    /// Frees the gathered glyph atlas rectangle and `prepare_lists` scratch (`Renderer::give_back(true)`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn give_back_rect(&mut self) {
        self.atlas_rect = Vec::new();
        self.lists = Vec::new();
        self.promoted = Vec::new();
        self.occlusion.give_back();
        self.sync_gauge();
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn shrink_hashes_and_scratch(&mut self) {
        self.baseline.shrink_digests();
        self.atlas_rect = Vec::new();
        if self.lists.is_empty() { self.lists = Vec::new(); }
        self.promoted.clear();
        self.promoted = Vec::new();
        self.sync_gauge();
    }
    /// Lazily hashes and drops the `Vec<Instance>` UI shadow at visible idle rest (`give_back(false)`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn shrink_idle(&mut self) {
        self.baseline.demote_to_hashes();
        self.shrink_hashes_and_scratch();
    }
    /// Active soft-trim shadow maintenance (`Renderer::trim_unused`): demotes `Shadow` -> `Hashes`
    /// after `SHADOW_QUIET_AFTER` without a UI upload, shrinks oversized active shadow capacity
    /// (2x hysteresis), releases transient promotion/rect scratch unconditionally, and syncs
    /// `rune.render.uploads`. Returns `true` when the shadow was demoted.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn trim_unused_shadow(&mut self, now: crate::time::Instant) -> bool {
        let demoted = self.baseline.demote_if_quiet(now);
        if !demoted {
            self.baseline.shrink_if_oversized();
        }
        self.shrink_hashes_and_scratch();
        demoted
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn give_back_instances(&mut self) {
        self.forget_instances();
        self.sync_gauge();
    }

    #[cfg(test)]
    pub(super) fn shadow_capacity(&self) -> usize {
        match &self.baseline { Baseline::Shadow { instances, .. } => instances.capacity(), _ => 0 }
    }
    #[cfg(test)]
    pub(super) fn shadow_len(&self) -> usize {
        match &self.baseline { Baseline::Shadow { instances, .. } => instances.len(), _ => 0 }
    }
    #[cfg(test)]
    pub(super) fn hash_block_count(&self) -> usize {
        match &self.baseline { Baseline::Hashes { digests, .. } => digests.len(), _ => 0 }
    }
    #[cfg(test)]
    pub(super) fn hash_block_capacity(&self) -> usize {
        match &self.baseline { Baseline::Hashes { digests, .. } => digests.capacity(), _ => 0 }
    }
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn promoted_capacity(&self) -> usize {
        self.promoted.capacity()
    }

    /// Frees the staging chunks kept for reuse (`Renderer::give_back`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn trim(&self) {
        if let Some(staging) = &self.staging { staging.trim(); }
        if let Some(frame_writes) = &self.frame_writes { frame_writes.trim(); }
    }

    /// Frees retained oversized staging chunks and trims idle normal chunks to the warm floor.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn trim_oversized(&self) {
        if let Some(staging) = &self.staging { staging.trim_oversized(); }
        if let Some(frame_writes) = &self.frame_writes { frame_writes.trim_oversized(); }
    }

    /// Whether any recyclable oversized staging chunks are in flight on the GPU.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn has_oversized_in_flight(&self) -> bool {
        self.staging.as_ref().is_some_and(Staging::has_oversized_in_flight)
            || self.frame_writes.as_ref().is_some_and(Staging::has_oversized_in_flight)
    }

    /// Combined logical residency across both staging rings (`staging` + `frame_writes`).
    pub(super) fn staging_residency(&self) -> rune_staging::StagingResidency {
        let mut out = self.staging.as_ref().map(Staging::residency).unwrap_or_default();
        if let Some(fw) = &self.frame_writes {
            let b = fw.residency();
            out.allocated_bytes = out.allocated_bytes.saturating_add(b.allocated_bytes);
            out.used_bytes = out.used_bytes.saturating_add(b.used_bytes);
            out.pinned_bytes = out.pinned_bytes.saturating_add(b.pinned_bytes);
            out.evictable_bytes = out.evictable_bytes.saturating_add(b.evictable_bytes);
            out.in_flight_bytes = out.in_flight_bytes.saturating_add(b.in_flight_bytes);
            out.allocations = out.allocations.saturating_add(b.allocations);
        }
        out
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> rune_staging::Stats {
        self.staging.as_ref().map(Staging::stats).unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn frame_writes_stats_any(&self) -> rune_staging::Stats {
        self.frame_writes.as_ref().map(Staging::stats).unwrap_or_default()
    }

    #[cfg(all(test, feature = "test-gpu-counters"))]
    pub(super) fn frame_write_stats(&self) -> rune_staging::Stats {
        self.frame_writes.as_ref().map(Staging::stats).unwrap_or_default()
    }
}

/// Largest rectangle gathered into rows for a glyph atlas upload before the whole dirty row band
/// goes up instead: the scratch stays under a megabyte, and a page-sized update copies no more.
const RECT_GATHER_MAX: usize = 1 << 20;
/// Minimum byte floor when shrinking `Renderer::instances` (256 instances = 32 KiB, matching initial
/// capacity).
#[cfg(not(target_arch = "wasm32"))]
const INSTANCE_BUFFER_MIN_BYTES: u64 = 256 * std::mem::size_of::<Instance>() as u64;

fn pack((w, h): (u32, u32)) -> u64 { u64::from(w) << 32 | u64::from(h) }

impl Renderer {
    /// Records pending uploads into `encoder`, ahead of the renderer's commands in it, and the
    /// atlas fills staged after them.
    pub(super) fn flush_uploads(&self, encoder: &mut wgpu::CommandEncoder) {
        if let Some(s) = &self.uploads.staging { s.flush(encoder); }
        self.encode_fills(encoder);
        if let Some(s) = &self.surfaces { s.encode_waits(encoder); }
        if let Some(i) = &self.surface_importer { i.encode_waits(encoder); }
    }

    /// Submits pending uploads (and atlas fills) ahead of commands already recorded.
    pub(super) fn submit_uploads(&self) {
        if self.fills.lock().unwrap_or_else(|e| e.into_inner()).is_some() { return self.submit_fills(); }
        if let Some(s) = &self.uploads.staging { s.submit(); }
    }

    /// Readies the frame's `encoder` for submission: submits pending uploads ahead of it, and
    /// seals the compositor's writes recorded into it.
    pub(crate) fn before_submit(&self, encoder: &mut wgpu::CommandEncoder) {
        self.submit_uploads();
        if let Some(s) = &self.uploads.frame_writes { s.flush(encoder); }
    }

    /// `Queue::write_buffer` through staging chunks, recorded into `encoder` here: ahead of the
    /// commands recorded after it (`Frame::write_buffer`). A frame's writes share a chunk, which
    /// `before_submit` hands back to the GPU.
    pub(crate) fn write_buffer(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder,
        buffer: &wgpu::Buffer, offset: u64, data: &[u8]) {
        let staging = self.uploads.frame_writes.get_or_insert_with(|| Staging::new(device, queue));
        staging.write_buffer(buffer, offset, data);
        staging.record(encoder);
    }

    /// Writes rows `y0..y1` of `texture` from its tightly packed CPU copy `data`.
    fn write_rows(staging: &Staging, texture: &wgpu::Texture, data: &[u8], (y0, y1): (u32, u32)) {
        if y1 <= y0 { return; }
        let row = texture.width() * texture.format().block_copy_size(None).unwrap_or(1);
        let max_y = (data.len() / row as usize) as u32;
        let y1 = y1.min(max_y);
        if y1 <= y0 { return; }
        staging.write_texture_rows(texture, y0, &data[(y0 * row) as usize..(y1 * row) as usize]);
    }

    /// Writes rectangle `(x0, y0, x1, y1)` of `texture` from its full-width CPU copy `data`. A
    /// narrow rectangle's rows are gathered into `scratch` so only the changed texels go up;
    /// full-width rows or a rectangle past [`RECT_GATHER_MAX`] copy the rows as they are.
    fn write_rect(staging: &Staging, texture: &wgpu::Texture, data: &[u8], (x0, y0, x1, y1): (u32, u32, u32, u32), scratch: &mut Vec<u8>) {
        let width = texture.width();
        let block = texture.format().block_copy_size(None).unwrap_or(1) as usize;
        let stride = width as usize * block;
        let (y0, y1) = (y0, y1.min((data.len() / stride) as u32));
        let (x0, x1) = (x0.min(width), x1.min(width));
        if y1 <= y0 || x1 <= x0 { return; }
        let row = (x1 - x0) as usize * block;
        let bytes = row * (y1 - y0) as usize;
        if (x0 == 0 && x1 == width) || bytes > RECT_GATHER_MAX {
            return Self::write_rows(staging, texture, data, (y0, y1));
        }
        scratch.clear();
        scratch.reserve(bytes);
        for y in y0..y1 {
            let at = y as usize * stride + x0 as usize * block;
            scratch.extend_from_slice(&data[at..at + row]);
        }
        staging.write_texture_rect(texture, x0, y0, x1 - x0, y1 - y0, scratch);
    }

    /// Uploads pending writes for glyph atlas `page` into `texture`, draining flat `page.data`
    /// when present (CPU-backed / external callers) or compact sparse entries in GPU-backed mode.
    /// Returns `true` when any texels were uploaded.
    fn upload_atlas_page(
        staging: &Staging,
        texture: &wgpu::Texture,
        atlas: &mut Atlas,
        page: usize,
        force_full: bool,
        scratch: &mut Vec<u8>,
    ) -> bool {
        let mut wrote = false;
        if atlas.page_data(page).is_some_and(|d| !d.is_empty()) {
            atlas.merge_sparse_into_cpu_page(page);
            if let Some(rect) = atlas.take_dirty_rect(page) {
                atlas.rows_uploaded(page, (rect.1, rect.3));
                let data = atlas.page_data(page).unwrap_or(&[]);
                Self::write_rect(staging, texture, data, rect, scratch);
                wrote = true;
            }
        } else {
            atlas.drain_sparse_uploads(page, force_full, scratch, |x, y, w, h, bytes| {
                wrote = true;
                staging.write_texture_rect(texture, x, y, w, h, bytes);
            });
        }
        if scratch.capacity() > RECT_GATHER_MAX {
            *scratch = Vec::new();
        }
        wrote
    }

    /// Uploads changed rectangles of the runtime's image atlas (`El::pixels`), creating its
    /// texture on first use, then releases any retained CPU `ImagePage::data` shadow buffers so
    /// steady GPU frames hold zero full-page CPU copies. Note: `ImageCache` decodes on CPU only;
    /// `upload_images`, `FillPass`, and `build_surfaces` run strictly inside frame preparation,
    /// which is unreachable once `GpuLossPolicy::Terminal` latches.
    pub fn upload_images(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, images: &mut ImageAtlas) {
        self.upload_images_inner(device, queue, images, false);
    }

    /// Like [`Self::upload_images`], but keeps CPU `ImagePage::data` buffers while a CPU painter
    /// still shares the atlas (e.g. during Windows CPU-to-GPU handover before commit).
    #[cfg(target_os = "windows")]
    pub(crate) fn upload_images_retaining_cpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, images: &mut ImageAtlas) {
        self.upload_images_inner(device, queue, images, true);
    }

    fn upload_images_inner(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, images: &mut ImageAtlas, retain_cpu: bool) {
        if images.pages.is_empty() && self.images.is_empty() {
            if !retain_cpu { images.release_cpu_pages(); }
            return self.refresh_layer_bindings(device);
        }
        let staging = self.uploads.staging(device, queue);
        if staging.lost() != self.uploads.lost.1 {
            self.uploads.lost.1 = staging.lost();
            images.invalidate();
        }
        let mut dropped_or_replaced = false;
        let mut image_mutated = false;
        for index in images.pages.len()..self.images.len() {
            if self.images[index].is_some() {
                self.layers.invalidate_caches_for_image_page(index);
                dropped_or_replaced = true;
            }
        }
        self.images.resize_with(images.pages.len(), || None);
        self.layers.resize_image_versions(images.pages.len());
        for index in 0..images.pages.len() {
            let (active, width, height) = {
                let page = &images.pages[index];
                (page.is_active(), page.width, page.height)
            };
            // A page past the device's largest texture (placed before this renderer said its limit)
            // draws nothing rather than failing validation.
            if !active || width.max(height) > self.max_texture_dim {
                if self.images[index].take().is_some() {
                    self.layers.clear_image_version(index);
                    self.layers.invalidate_caches_for_image_page(index);
                    dropped_or_replaced = true;
                }
                images.clear_page_uploads(index);
                continue;
            }
            let recreated = self.images[index].as_ref().is_none_or(|(t, _)| t.width() != width || t.height() != height);
            let mut force_full = recreated;
            if recreated {
                let prev = self.images[index].take();
                dropped_or_replaced |= prev.is_some();
                let texture = Self::image_texture(device, width, height);
                if super::pipelines::GPU_IMAGE_COPY_ON_GROW
                    && let Some((old, _)) = &prev
                    && old.width() == width
                    && height > old.height()
                    && images.can_copy_rows_on_grow(index)
                {
                    staging.copy_texture_rows(old, &texture, old.height());
                    force_full = false;
                }
                let bind = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &texture, &self.image_sampler, None);
                self.images[index] = Some((texture, bind));
                self.layers.bump_image_version(index);
            }
            let texture = &self.images[index].as_ref().unwrap().0;
            let mut uploaded = false;
            images.drain_page_uploads(index, force_full, |x, y, w, h, bytes| {
                uploaded = true;
                staging.write_texture_rect(texture, x, y, w, h, bytes);
            });
            if recreated || uploaded {
                self.layers.invalidate_caches_for_image_page(index);
                image_mutated = true;
            }
        }
        if !retain_cpu { images.release_cpu_pages(); }
        if dropped_or_replaced { self.layers.prune_stale_image_bindings(); }
        if dropped_or_replaced || image_mutated { self.layers.bump_image_content_gen(); }
        self.refresh_layer_bindings(device);
    }

    /// Recreates `self.instances` at a smaller power-of-two byte size when its capacity is at
    /// least 4x `used_bytes.max(INSTANCE_BUFFER_MIN_BYTES)`, forgetting the upload baseline and
    /// cached loop units so the next `prepare` repopulates the fresh buffer cleanly.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn shrink_instance_buffer_if_oversized(&mut self, used_bytes: u64) -> bool {
        let shrunk = if let Some(handle) = self.gpu_handle() {
            handle
                .with(|device, _| self.instances.shrink_if_oversized(device, used_bytes, INSTANCE_BUFFER_MIN_BYTES))
                .unwrap_or(false)
        } else if let Some(device) = self.uploads.device.clone() {
            self.instances.shrink_if_oversized(&device, used_bytes, INSTANCE_BUFFER_MIN_BYTES)
        } else {
            false
        };
        if shrunk {
            self.uploads.forget_instances();
            self.clear_damage_loop_units();
            #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
            self.report_pools();
        }
        shrunk
    }

    /// Drops every uploaded image page's GPU texture and any layer bind groups referencing them,
    /// and shrinks an oversized GPU instance buffer back to its floor. Returns whether any texture
    /// was held. The next `upload_images` recreates textures for pages still present in
    /// `ImageAtlas`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn clear_images(&mut self) -> bool {
        let had = self.images.iter().any(Option::is_some);
        self.shrink_instance_buffer_if_oversized(0);
        if self.images.is_empty() && !had { return false; }
        self.images.clear();
        self.layers.clear_images();
        if had { self.layers.bump_image_content_gen(); }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
        had
    }

    /// Drops GPU textures for image pages `ImageAtlas::rest` or `ImageAtlas::trim_unused`
    /// truncated, emptied, or resized, keeping live pages resident, and shrinks an oversized GPU
    /// instance buffer (4x hysteresis). Releases layer image bind groups only for dropped slots so
    /// unaffected targets stay bound and no freed texture is held. Returns whether any GPU image
    /// texture was dropped.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn prune_images(&mut self, images: &ImageAtlas) -> bool {
        let used_bytes = u64::from(self.count).saturating_mul(std::mem::size_of::<Instance>() as u64);
        self.shrink_instance_buffer_if_oversized(used_bytes);
        let mut dropped = false;
        let mut changed = self.images.len() > images.pages.len();
        if changed {
            dropped = self.images[images.pages.len()..].iter().any(Option::is_some);
            self.images.truncate(images.pages.len());
            self.layers.resize_image_versions(images.pages.len());
        }
        for (index, (slot, page)) in self.images.iter_mut().zip(&images.pages).enumerate() {
            if (!page.is_active()
                || slot.as_ref().is_some_and(|(t, _)| t.width() != page.width || t.height() != page.height))
                && slot.take().is_some()
            {
                self.layers.clear_image_version(index);
                dropped = true;
                changed = true;
            }
        }
        if changed {
            self.layers.prune_stale_image_bindings();
            self.layers.bump_image_content_gen();
            #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
            self.report_pools();
        }
        dropped
    }

    #[cfg(test)]
    pub(crate) fn has_images(&self) -> bool {
        self.images.iter().any(Option::is_some)
    }

    #[cfg(test)]
    pub(crate) fn image_texture_count(&self) -> usize {
        self.images.iter().flatten().count()
    }

    #[cfg(test)]
    pub(crate) fn image_texture_bytes(&self) -> u64 {
        self.images.iter().flatten().map(|(t, _)| {
            u64::from(t.width()) * u64::from(t.height())
                * u64::from(t.format().block_copy_size(None).unwrap_or(4))
        }).sum()
    }

    /// Uploads several instance lists back to back (one buffer, one glyph upload) and returns
    /// each list's instance range for `draw_range`. A compositor's version of `prepare`.
    pub fn prepare_lists(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        lists: &[&[Instance]],
        viewport: (u32, u32),
    ) -> Vec<std::ops::Range<u32>> {
        let mut all = std::mem::take(&mut self.uploads.lists);
        all.clear();
        all.reserve(lists.iter().map(|l| l.len()).sum());
        let mut ranges = Vec::with_capacity(lists.len());
        for l in lists {
            let a = all.len() as u32;
            all.extend_from_slice(l);
            ranges.push(a..all.len() as u32);
        }
        self.uploads.next = None;
        self.prepare(device, queue, atlas, &all, viewport);
        self.uploads.invalidate_ui_baseline();
        all.clear();
        self.uploads.lists = all;
        self.uploads.sync_gauge();
        ranges
    }

    pub(super) fn instance_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: (capacity * std::mem::size_of::<Instance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Uploads instances, globals and any new glyphs. They land ahead of the renderer's next draw:
    /// recorded into the encoder it draws into, which must then be submitted, or submitted ahead
    /// of a `draw_range` and of `submit`.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
    ) {
        // Preserve UI baseline when a Compositor::partial_frames() passes the exact expected UI slice.
        let _ = self.prepare_inner(device, queue, atlas, instances, viewport, false, false, false);
    }

    /// The default UI pass draws the root into one known target. Its float intermediate layers
    /// have their own projection and keep their source precision in the shader.
    pub(crate) fn prepare_ui(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
        instances: &[Instance], viewport: (u32, u32)) {
        let bytes = self.srgb_blend && matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm);
        let _ = self.prepare_inner(device, queue, atlas, instances, viewport, bytes, true, false);
    }

    /// Like [`Self::prepare_ui`], keeping CPU glyph-page and outline shadows while a CPU painter
    /// still shares the atlas during Windows CPU-to-GPU handover before commit.
    #[cfg(target_os = "windows")]
    pub(crate) fn prepare_ui_retaining_cpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
        instances: &[Instance], viewport: (u32, u32)) {
        let bytes = self.srgb_blend && matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm);
        let _ = self.prepare_inner(device, queue, atlas, instances, viewport, bytes, true, true);
    }

    pub(super) fn prepare_with_precision(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
        instances: &[Instance], viewport: (u32, u32), byte_source: bool) -> bool {
        self.prepare_inner(device, queue, atlas, instances, viewport, byte_source, false, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_inner_for_pose_arm(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
        instances: &[Instance], viewport: (u32, u32), byte_source: bool) -> bool {
        self.prepare_inner_impl(device, queue, atlas, instances, viewport, byte_source, false, false, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_inner(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
        instances: &[Instance], viewport: (u32, u32), byte_source: bool, is_ui: bool, retain_cpu: bool) -> bool {
        self.prepare_inner_impl(device, queue, atlas, instances, viewport, byte_source, is_ui, retain_cpu, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_inner_impl(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
        instances: &[Instance], viewport: (u32, u32), byte_source: bool, is_ui: bool, retain_cpu: bool, arming_pose: bool) -> bool {
        if !arming_pose {
            self.disarm_pose();
        }
        // The pinned pipelines (`variant::start_pinned`): asked for at the first prepare, taken once their thread has them.
        if self.pinned.is_none() && !self.pinned_building.is_building() { self.start_pinned(device); }
        self.take_pinned();
        self.poll_effect_warm();
        #[cfg(feature = "frame-profile")]
        super::report_pinned();
        let staging = self.uploads.staging(device, queue);
        if staging.lost() != self.uploads.lost.0 {
            self.uploads.lost.0 = staging.lost();
            self.resend_uploads(atlas);
        }
        let atlas_work = crate::frame::stage::active()
            && ((0..atlas.page_count()).any(|p| atlas.page_needs_upload(p))
                || atlas.has_pending_fills()
                || atlas.page_rows(0) > self.atlas.height()
                || self.atlas_pages.len() != atlas.pages.len()
                || self.atlas_pages.iter().enumerate().any(|(i, (t, _))| atlas.page_rows(i + 1) > t.height())
                || atlas.outlines.has_records());
        let mut glyph_atlas_stage = if atlas_work {
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::GlyphAtlas)
        } else {
            crate::frame::stage::StageGuard::default()
        };
        let bindings_before = self.layers.binding_generation();
        let atlas_reset = self.uploads.atlas_resets != atlas.resets();
        if atlas_reset {
            self.uploads.atlas_resets = atlas.resets();
        }
        let mut atlas_mutated = false;
        // The Windfoil shader, built the first time text draws from outlines (render/variant.rs),
        // fills atlas pages on the GPU, so the pages are made again as ones it can draw into.
        if atlas.outlines.has_records() && self.select(device, variant::Event::OutlinesWanted) {
            let h0 = atlas.page_rows(0).next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            self.atlas = Self::atlas_texture(device, true, self.atlas.height().max(h0));
            for (i, page) in self.atlas_pages.iter_mut().enumerate() {
                let hi = atlas.page_rows(i + 1).next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
                page.0 = Self::atlas_texture(device, true, page.0.height().max(hi));
            }
            self.layers.bump_all_glyph_versions(self.atlas_pages.len());
            self.rebind_all(device);
            atlas.invalidate();
            atlas_mutated = true;
        }
        // The first page's texture grows with what its shelves hold and its pending explicit rows;
        // a new one starts empty, so every placed row goes up again with those rows and every
        // GPU-filled mask is filled again (rows_uploaded). Only this page's texture changed: pages
        // 1..N keep theirs and everything they uploaded.
        let rows = atlas.page_rows(0);
        if rows > self.atlas.height() {
            let height = rows.next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            self.atlas = Self::atlas_texture(device, self.uber.outlines().is_some(), height);
            self.rebind_all(device);
            atlas.resend_page(0);
            atlas_mutated = true;
        }
        atlas.outlines.set_support(self.uber.support());
        self.lcd_frame = self.lcd_ready(device, atlas.lcd_wanted) && atlas.lcd;
        atlas_mutated |= Self::upload_atlas_page(&staging, &self.atlas, atlas, 0, false, &mut self.uploads.atlas_rect);
        let mut glyph_dropped_or_replaced = self.atlas_pages.len() > atlas.pages.len();
        let mut atlas_changed = glyph_dropped_or_replaced;
        self.atlas_pages.truncate(atlas.pages.len());
        self.layers.truncate_glyph_versions(atlas.pages.len());
        let filled = self.uber.outlines().is_some();
        for index in 0..atlas.pages.len() {
            let needed = atlas.page_rows(index + 1).next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            let mut created = false;
            if index >= self.atlas_pages.len() {
                let texture = Self::atlas_texture(device, filled, needed);
                let bind = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &texture, &texture, &self.image_sampler, None);
                self.atlas_pages.push((texture, bind));
                self.layers.push_glyph_version();
                atlas_changed = true;
                created = true;
            } else if needed > self.atlas_pages[index].0.height() {
                let texture = Self::atlas_texture(device, filled, needed);
                let bind = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &texture, &texture, &self.image_sampler, None);
                self.atlas_pages[index] = (texture, bind);
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                glyph_dropped_or_replaced = true;
                atlas.resend_page(index + 1);
            }
            atlas_mutated |= Self::upload_atlas_page(&staging, &self.atlas_pages[index].0, atlas, index + 1, created, &mut self.uploads.atlas_rect);
        }
        if !retain_cpu { atlas.release_cpu_pages(); }
        if glyph_dropped_or_replaced { self.layers.prune_stale_glyph_bindings(); }
        let outlines_mutated = self.upload_outlines(device, &staging, atlas);
        let fills_mutated = self.fill_atlas(device, queue, &staging, atlas);
        if atlas_mutated || atlas_changed || atlas_reset || outlines_mutated || fills_mutated {
            self.layers.bump_atlas_content_gen();
        }
        Self::release_cpu_outlines(atlas, retain_cpu);
        glyph_atlas_stage.end();
        if self.instances.ensure(device, instances.len()) {
            self.uploads.forget_instances();
        }
        let (matched_ui, layers_touched, same_layer_structure) = self.write_instances(&staging, instances, is_ui);
        // Geometry uploads must preserve a presentation timestamp already latched this frame.
        if self.uploads.viewport.swap(pack(viewport), Ordering::Relaxed) != pack(viewport) {
            staging.write_buffer(&self.globals, std::mem::offset_of!(Globals, viewport) as u64, bytemuck::cast_slice(&[viewport.0 as f32, viewport.1 as f32]));
            #[cfg(test)] { self.uploads.globals_writes += 1; }
        }
        let mode = (self.srgb_blend, byte_source, [self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()]);
        if self.uploads.srgb.replace(mode) != Some(mode) {
            let flags: [f32; 4] = [self.srgb_blend as u8 as f32, byte_source as u8 as f32, self.fade_stops[0], self.fade_stops[1]];
            staging.write_buffer(&self.globals, std::mem::offset_of!(Globals, flags) as u64, bytemuck::cast_slice(&flags));
            #[cfg(test)] { self.uploads.globals_writes += 1; }
        }
        self.count = instances.len() as u32;
        if !self.uploads.batched {
            self.batch(instances);
        } else {
            // Same batches: only the effects' copies of their instances can be out of date.
            for (at, effect) in &mut self.effects { *effect = instances[*at as usize]; }
        }
        self.uploads.occlusion.ensure(instances, self.surfaces.as_ref());
        let has_layers = self.uploads.has_layers;
        // A loop-only frame that draws no layer, or a same-length diff that leaves every layer
        // scope untouched under matching renderer state, keeps the last frame's layer plan.
        let layers_kept = (self.uploads.patched && self.cycle_leaves_layers())
            || (has_layers && !layers_touched && self.can_keep_unchanged_layers(instances.len(), viewport));
        if !layers_kept {
            let scoped = has_layers && same_layer_structure;
            self.prepare_layers_inner(device, queue, if has_layers { instances } else { &[] }, viewport, scoped);
        } else {
            self.layers.tick_retained_age();
            if atlas_changed || self.layers.binding_generation() != bindings_before {
                self.refresh_layer_bindings(device);
            }
            if self.surfaces.is_some() { self.position_layer_surfaces(queue); }
            self.sync_kept_layer_reuse();
        }
        self.sync_resident_caches(&mut atlas.resident_caches);
        self.sync_resident_cache_tiles(&mut atlas.resident_cache_tiles);
        self.prepare_backdrops(device, viewport);
        // Requires `prepare_surfaces` to have run before `prepare` so native-surface draw boundaries are current.
        self.prepare_backdrop_blur(device, queue, instances, viewport);
        if self.first_frame_submitted.load(Ordering::Acquire) {
            self.warm_effects(device);
        }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
        matched_ui
    }

    /// A window's or overlay's first native surface: its renderer's pipeline compiles on a thread
    /// of its own, and `done` runs once it's ready (the window's live wake, so the next frame
    /// draws it). Until then `prepare_surfaces` draws no surface: a clip that's opening has no
    /// picture yet anyway. Without this call, `prepare_surfaces` compiles in place.
    pub(crate) fn build_surfaces(&mut self, device: &wgpu::Device, draws: &[crate::native_surface::SurfaceDraw], done: impl FnOnce() + Send + 'static) {
        if draws.is_empty() || self.surfaces.is_some() || self.surfaces_building.is_some() { return; }
        self.surfaces_building = Some(crate::native_surface::SurfaceRenderer::build(device, self.format, Box::new(done)));
    }

    /// Whether the native-surface pipeline is still compiling (`build_surfaces`), so the frame
    /// skipped drawing surfaces and must not be recorded as a presented resting frame.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn surfaces_pending(&self) -> bool {
        self.surfaces.is_none() && self.surfaces_building.is_some()
    }

    /// Whether any custom `El::shader` pipeline for a visible element is still compiling off the
    /// UI thread, so the frame drew unshaded and must not settle `Presented` until the wake fires.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios"), allow(dead_code))]
    pub(crate) fn element_shaders_pending(&self) -> bool {
        self.layers.element_shaders.as_ref().is_some_and(super::element_shader::Cache::checking)
    }

    /// Whether any background pipeline compilation (native surfaces or custom `El::shader`) caused
    /// this frame to draw a fallback and must keep `Presented` invalidated until redraw.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios"), allow(dead_code))]
    pub(crate) fn async_pipelines_pending(&self) -> bool {
        self.surfaces_pending() || self.element_shaders_pending()
    }

    /// Punches these native surfaces' places out of the window's pixels from the next
    /// `prepare_surfaces` on, for clips shown on their own layer underneath (Windows).
    #[cfg(target_os = "windows")]
    pub(crate) fn set_punched_surfaces(&mut self, keys: Vec<usize>) {
        if let Some(s) = &mut self.surfaces { s.set_punched(keys); }
    }

    /// The punch pipeline has compiled (`set_punched_surfaces`).
    #[cfg(target_os = "windows")]
    pub(crate) fn surface_punch_ready(&mut self) -> bool {
        self.surfaces.as_mut().is_some_and(crate::native_surface::SurfaceRenderer::punch_ready)
    }

    /// Whether the last frame drew surface `key` inside an isolated layer; None when it didn't
    /// draw it.
    #[cfg(target_os = "windows")]
    pub(crate) fn surface_drew_isolated(&self, key: usize) -> Option<bool> {
        self.surfaces.as_ref().and_then(|s| s.drew_isolated(key))
    }

    pub fn prepare_surfaces(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, draws: &[crate::native_surface::SurfaceDraw], viewport: (u32,u32)) {
        let built = match &self.surfaces_building {
            Some(building) => crate::native_surface::SurfaceRenderer::finish(device, building),
            None => None,
        };
        if built.is_some() { self.surfaces_building = None; }
        if self.surfaces.is_none() && self.surfaces_building.is_some() { return; }
        if (!draws.is_empty() || built.is_some()) && self.surfaces.is_none() {
            let mut surfaces = built.unwrap_or_else(|| crate::native_surface::SurfaceRenderer::new(device, self.format));
            if let Some(importer) = self.surface_importer.take() {
                surfaces.adopt_importer(importer);
            }
            surfaces.set_srgb_blend(self.srgb_blend);
            surfaces.set_staging(self.uploads.staging(device, queue));
            for (format, _) in &self.extra { surfaces.add_format(device, *format); }
            self.surfaces = Some(surfaces);
        }
        let layer_fmt = self.layer_format();
        if let Some(s) = &mut self.surfaces {
            s.set_srgb_blend(self.srgb_blend);
            if self.layers.additive.is_some() { s.add_plus_lighter(device, layer_fmt); }
            s.prepare(device,queue,draws,viewport);
        } else if let Some(importer) = &mut self.surface_importer {
            importer.prune_stale();
        }
        if !draws.is_empty() { self.layers.invalidate_all_render_reuse(); }
        self.uploads.occlusion.sync_surfaces(self.surfaces.as_ref());
        if self.layers.targets.iter().any(Option::is_some) { self.position_layer_surfaces(queue); }
    }

    /// Imports `surface`'s current frame onto `device` as `wgpu::Texture` plane(s), reusing this
    /// renderer's per-device importer and texture cache across frames (and sharing it with
    /// `El::native_surface` draws when present).
    ///
    /// Returns `Ok(None)` when `surface` holds no frame, `Ok(Some(_))` with the imported plane
    /// texture(s) and colour/orientation metadata, or `Err` if importing failed (also stored on
    /// [`NativeSurface::last_error`](crate::NativeSurface::last_error)).
    ///
    /// Samples the surface's already-pushed frame mailbox; it does not drive a
    /// [`Player`](crate::Player)-backed surface unless that surface is also drawn in the view tree.
    pub fn surface_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: &crate::NativeSurface,
    ) -> Result<Option<crate::native_surface::ImportedSurface>, String> {
        if let Some(s) = &mut self.surfaces {
            s.surface_texture(queue, surface)
        } else {
            self.surface_importer
                .get_or_insert_with(|| crate::native_surface::SurfaceImporter::new(device))
                .import(queue, surface)
        }
    }

    /// Splits the instances into runs that bind the same atlas pages, and notes their effects
    /// and whether they hold a layer.
    fn batch(&mut self, instances: &[Instance]) {
        self.image_batches.clear();
        self.kinds.clear();
        self.kinds.extend(instances.iter().map(RunKind::of));
        let (mut start, mut bind) = (0, BatchBind::Image(0));
        let mut has_layers = false;
        self.effects.clear();
        for (i, instance) in instances.iter().enumerate() {
            let Some(kind) = instance.kind() else { continue };
            let next_bind = match kind {
                Kind::Rect | Kind::Shadow | Kind::Inset | Kind::Gradient | Kind::Segment
                | Kind::Triangle | Kind::LayerEnd | Kind::Dashed | Kind::Radial => continue,
                Kind::Layer => { has_layers = true; continue; }
                Kind::Effect | Kind::BackdropBlur => { self.effects.push((i as u32, *instance)); continue; }
                Kind::Image => Some(BatchBind::Image(instance.params[0] as usize)),
                Kind::Glyph => {
                    let g = instance.params[2] as usize;
                    if g == 0 {
                        match bind {
                            BatchBind::Image(_) => None,
                            BatchBind::Glyph(_) => Some(BatchBind::Image(0)),
                        }
                    } else {
                        Some(BatchBind::Glyph(g - 1))
                    }
                }
            };
            if let Some(next) = next_bind && next != bind {
                if start < i as u32 { self.image_batches.push((start..i as u32, bind)); }
                start = i as u32;
                bind = next;
            }
        }
        if start < instances.len() as u32 { self.image_batches.push((start..instances.len() as u32, bind)); }
        self.uploads.has_layers = has_layers;
        self.uploads.batched = true;
        #[cfg(test)] { self.uploads.batch_runs += 1; }
    }

    /// Writes the spans of instances that differ from what the buffer holds, comparing a block
    /// at a time. Spans less than a block apart merge, so a scroll writes one span and a frame
    /// where a few instances move writes only those. A span whose `params` changed asks `prepare`
    /// to batch again.
    fn write_instances(&mut self, staging: &Staging, instances: &[Instance], is_ui: bool) -> (bool, bool, bool) {
        let id = (instances.as_ptr() as usize, instances.len());
        let next = self.uploads.next.take().filter(|(_, _, expected)| *expected == id);
        let matched_ui = next.is_some();
        let keep_ui_shadow = is_ui || matched_ui;
        let before_staging = self.uploads.glyph_pack.is_enabled().then(|| staging.stats());
        self.uploads.patched = false;
        let (occ_valid, was_batched) = (self.uploads.occlusion.is_valid(), self.uploads.batched);
        let layer_scopes = self.layers.top_scopes_for(instances.len());
        if let Some((paint, Some(patched), _)) = &next
            && let Baseline::Shadow {
                instances: held,
                held_paint,
                #[cfg(not(target_arch = "wasm32"))]
                last_used,
            } = &mut self.uploads.baseline
            && *held_paint == Some(*paint)
            && instances.len() == held.len()
        {
            #[cfg(not(target_arch = "wasm32"))]
            { *last_used = crate::time::now(); }
            self.uploads.patched = true;
            let prev_promoted_cap = self.uploads.promoted.capacity();
            let diff = write_patched_slots(
                self.instances.buffer(), held, &mut self.uploads.promoted, staging, instances, patched, occ_valid, layer_scopes,
            );
            self.uploads.batched &= !diff.rebatch;
            if diff.invalidate_occlusion { self.uploads.occlusion.invalidate(); }
            if self.uploads.promoted.capacity() != prev_promoted_cap { self.uploads.sync_gauge(); }
            if let Some(before) = before_staging {
                self.uploads.glyph_pack.record_upload(before, staging.stats(), instances, diff.uploaded_spans, diff.uploaded_instances, self.uploads.baseline.heap_bytes() as u64, self.instances.buffer().size());
            }
            return (true, diff.layers_touched, was_batched && !diff.layer_structure_changed && layer_scopes.is_some());
        }
        let next_paint = next.map(|n| n.0);
        let prev_bytes = (self.uploads.baseline.heap_bytes(), self.uploads.promoted.capacity());
        let mut same_shadow_len = false;
        let diff = match (&mut self.uploads.baseline, keep_ui_shadow) {
            (Baseline::Shadow { instances: held, held_paint, #[cfg(not(target_arch = "wasm32"))] last_used }, true) => {
                *held_paint = next_paint;
                #[cfg(not(target_arch = "wasm32"))]
                { *last_used = crate::time::now(); }
                same_shadow_len = instances.len() == held.len();
                diff_with_shadow(self.instances.buffer(), held, &mut self.uploads.promoted, staging, instances, occ_valid, layer_scopes)
            }
            (Baseline::Empty, true) => {
                let mut held = Vec::with_capacity(instances.len());
                held.extend_from_slice(instances);
                let non_empty = !instances.is_empty();
                if non_empty {
                    image_fast::write_promoted(self.instances.buffer(), staging, &mut self.uploads.promoted, 0, instances);
                }
                self.uploads.baseline = Baseline::shadow(held, next_paint);
                DiffOutcome::full(non_empty, true, u64::from(non_empty), instances.len() as u64)
            }
            (Baseline::Hashes { digests, gpu_len }, true) => {
                let res = diff_with_hashes(self.instances.buffer(), digests, &mut self.uploads.promoted, staging, instances, *gpu_len);
                self.uploads.baseline = Baseline::shadow(instances.to_vec(), next_paint);
                res
            }
            (baseline, false) => baseline.diff_non_ui(
                self.instances.buffer(), &mut self.uploads.promoted, staging, instances, self.uploads.batched,
            ),
        };
        self.uploads.batched &= !diff.rebatch;
        if diff.invalidate_occlusion { self.uploads.occlusion.invalidate(); }
        let now_bytes = (self.uploads.baseline.heap_bytes(), self.uploads.promoted.capacity());
        if now_bytes != prev_bytes { self.uploads.sync_gauge(); }
        if let Some(before) = before_staging {
            self.uploads.glyph_pack.record_upload(before, staging.stats(), instances, diff.uploaded_spans, diff.uploaded_instances, self.uploads.baseline.heap_bytes() as u64, self.instances.buffer().size());
        }
        (matched_ui, diff.layers_touched, same_shadow_len && was_batched && !diff.layer_structure_changed && layer_scopes.is_some())
    }

    /// The last `prepare_ui` frame's instances, shared with `Damage` to avoid a duplicate copy.
    pub(crate) fn last_instances(&self) -> Option<&[Instance]> { self.uploads.shadow_instances() }
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn held_instances(&self, paint: u64, len: usize) -> Option<&[Instance]> {
        match &self.uploads.baseline {
            Baseline::Shadow { instances, held_paint, .. } if *held_paint == Some(paint) && instances.len() == len => Some(&instances[..]),
            _ => None,
        }
    }
    /// Tags the next `prepare` matching `instances`'s `(ptr, len)` as live UI `paint` (with optional `patched` slots).
    pub(crate) fn next_instances(&mut self, paint: u64, patched: Option<Vec<u32>>, instances: &[Instance]) {
        self.uploads.next = Some((paint, patched, (instances.as_ptr() as usize, instances.len())));
    }

    /// The staging lost writes (an encoder holding them was dropped unsubmitted): forget what
    /// the buffers are thought to hold, so this frame writes it all again.
    fn resend_uploads(&mut self, atlas: &mut Atlas) {
        self.uploads.forget_instances();
        self.uploads.viewport.store(u64::MAX, Ordering::Relaxed);
        self.uploads.srgb = None;
        atlas.resend_rows();
        atlas.invalidate_outlines();
        self.layers.bump_atlas_content_gen();
        self.layers.bump_image_content_gen();
        self.layers.invalidate_all_render_reuse();
        self.layers.forget_blur_uniforms();
    }
}

#[cfg(test)]
mod atlas_tests;
#[cfg(test)]
mod block_hash_tests;
#[cfg(test)]
mod image_fast_tests;
#[cfg(test)]
mod occlude_skip_tests;
#[cfg(test)]
mod occlude_tests;
#[cfg(test)]
mod pixels_tests;
#[cfg(test)]
mod tests;
