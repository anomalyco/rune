//! Per-frame uploads: instances, globals, and glyph and image atlas rows.
//!
//! Writes go through the renderer's `Staging`, so a steady frame allocates no buffers. They are
//! recorded into the frame's encoder where the renderer first uses it (`flush_uploads`, at the
//! start of `encode_layers*` and `draw_target_range_with`), or submitted ahead of a draw into a
//! caller's pass (`draw_range*`) and of `Renderer::submit`. Globals are written only when they
//! change, and instances only in the spans that changed.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rune_staging::Staging;

use super::*;

pub mod block_hash;
pub mod image_fast;
pub mod images;
pub mod occlude;
pub mod prefix;
pub mod surfaces;
pub use block_hash::{
    Baseline, DiffOutcome, diff_shadow_with, diff_with_hashes, diff_with_shadow,
    diff_with_shadow_from, same, write_patched_slots,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use block_hash::{BLOCK, hash_block_batch, hash_block_bytes};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub use block_hash::SHADOW_QUIET_AFTER;
pub use image_fast::is_unit_aligned_image;
pub use occlude::occluder_opaque_box_max_area;
pub use prefix::{UploadPrefixProof, UploadPrefixRejectReasons, UploadPrefixStats};

#[cfg(test)]
mod prefix_tests;

/// Upload state: the staging, and what the instance and globals buffers hold.
pub struct Uploads {
    /// Made on the first upload, which brings the queue.
    pub staging: Option<Staging>,
    /// Device cached on first upload so standalone renderers without an attached host `GpuHandle`
    /// can still recreate an oversized instance buffer on `trim_unused` / `give_back`.
    #[cfg(not(target_arch = "wasm32"))]
    pub device: Option<wgpu::Device>,
    /// A compositor's `Frame::write_buffer`s, recorded into the frame's encoder as they come and
    /// sealed when it's submitted. Apart from `staging`, whose `submit` would seal them early.
    pub frame_writes: Option<Staging>,
    /// CPU tracking state for what the GPU instance buffer currently holds.
    pub baseline: Baseline,
    /// Monotonic generation bumped whenever the GPU instance buffer or UI baseline is forgotten.
    pub buffer_gen: u64,
    /// Set when `flush_uploads` records copies into an encoder; cleared when `submit_uploads` runs.
    pub unsubmitted_flush: AtomicBool,
    /// Whether `image_batches`, `effects` and `has_layers` were made from the current instances:
    /// false once the list's length or an instance's batch-relevant fields change.
    pub batched: bool,
    /// Whether the current instances hold a layer.
    pub has_layers: bool,
    /// The viewport last written to globals (`width << 32 | height`, `u64::MAX` before any).
    pub viewport: AtomicU64,
    /// Gamma-space blend, byte-source, and packed scroll-fade stops last written to globals.
    pub srgb: Option<(bool, bool, [u32; 2])>,
    /// `Staging::lost` as last seen by `prepare` and by `upload_images`.
    pub lost: (u64, u64),
    /// `Atlas::resets` as last seen by `prepare`, so page resets invalidate layer render reuse
    /// even when zero new glyphs upload on the same frame.
    pub atlas_resets: u64,
    /// `(paint, patched, (ptr, len))` of the next live UI frame (`Renderer::next_instances`).
    pub next: Option<(u64, Option<Vec<u32>>, (usize, usize))>,
    /// Certified unchanged same-offset prefix proof paired with `(ptr, len)` for the next UI frame.
    pub next_prefix: Option<(prefix::UploadPrefixProof, (usize, usize))>,
    /// Renderer-side epoch stamp recorded when the active UI `Baseline::Shadow` was installed.
    pub shadow_stamp: Option<prefix::ShadowPrefixStamp>,
    /// Cumulative prefix-skip, scanned-instance, comparison, upload-byte, and fallback telemetry.
    pub prefix_stats: prefix::UploadPrefixStats,
    /// Force bit-for-bit `[0..prefix_len)` shadow assertions even outside `debug_assertions`.
    pub strict_prefix_check: bool,
    /// The last `prepare` wrote only a loop-only frame's slots.
    pub patched: bool,
    /// Highest row uploaded via direct external `Atlas::dirty` writes past `shelf.used_rows()`
    /// per page, so subsequent unchanged `prepare` / `trim_unused` calls never wipe externally
    /// populated glyph pages; cleared when `Atlas::resets()` advances.
    pub atlas_external_rows: Vec<u32>,
    /// Last-seen live row counts (`atlas.page_rows(p)`) per glyph atlas page for rest/trim shrink.
    #[cfg(not(target_arch = "wasm32"))]
    pub atlas_used_rows: Vec<u32>,
    /// Last-seen `OutlineStore::rows()` count for idle GPU outline texture shrink.
    #[cfg(not(target_arch = "wasm32"))]
    pub outline_used_rows: u32,
    /// Rows of a narrow glyph atlas rectangle, gathered from the page's full-width CPU copy and
    /// reused across frames (bounded by [`RECT_GATHER_MAX`]).
    pub atlas_rect: Vec<u8>,
    /// Concatenated instance scratch for [`Renderer::prepare_lists`].
    pub lists: Vec<Instance>,
    /// Reused span scratch when promoting 1:1 `Kind::Image` instances on GPU upload.
    pub promoted: Vec<Instance>,
    /// Conservative front-to-back opaque-occluder map for skipping hidden draw subranges.
    pub occlusion: occlude::Occlusion,
    /// Opt-in emitted-draw and upload telemetry for the compact gray-glyph measurement gate.
    pub glyph_pack: draw::GlyphPackRecorder,
    pub gauge: procwatch::Lease,
    #[cfg(any(test, feature = "test-hooks"))]
    pub globals_writes: u64,
    #[cfg(any(test, feature = "test-hooks"))]
    pub batch_runs: u64,
}

impl Default for Uploads {
    fn default() -> Uploads {
        static UPLOADS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.uploads");
        Uploads { staging: None, #[cfg(not(target_arch = "wasm32"))] device: None, frame_writes: None, baseline: Baseline::Empty, buffer_gen: 1, unsubmitted_flush: AtomicBool::new(false), batched: false, has_layers: false, viewport: AtomicU64::new(u64::MAX), srgb: None, lost: (0, 0), atlas_resets: 0, next: None, next_prefix: None, shadow_stamp: None, prefix_stats: prefix::UploadPrefixStats::new(), strict_prefix_check: false, patched: false, atlas_external_rows: Vec::new(), #[cfg(not(target_arch = "wasm32"))] atlas_used_rows: Vec::new(), #[cfg(not(target_arch = "wasm32"))] outline_used_rows: 0, atlas_rect: Vec::new(), lists: Vec::new(), promoted: Vec::new(), occlusion: occlude::Occlusion::default(), glyph_pack: draw::GlyphPackRecorder::default(), gauge: procwatch::Lease::empty(&UPLOADS_GAUGE),
            #[cfg(any(test, feature = "test-hooks"))] globals_writes: 0, #[cfg(any(test, feature = "test-hooks"))] batch_runs: 0 }
    }
}

impl Uploads {
    /// Forgets what the instance buffer holds, so the next frame writes and batches it all.
    pub fn forget_instances(&mut self) {
        let had = self.baseline.heap_bytes() > 0;
        self.baseline = Baseline::Empty;
        self.buffer_gen = self.buffer_gen.wrapping_add(1).max(1);
        self.shadow_stamp = None;
        self.batched = false;
        self.occlusion.invalidate();
        if had { self.sync_gauge(); }
    }
    pub fn invalidate_ui_baseline(&mut self) {
        self.next = None;
        self.next_prefix = None;
        self.shadow_stamp = None;
        self.buffer_gen = self.buffer_gen.wrapping_add(1).max(1);
        let prev = self.baseline.heap_bytes();
        self.baseline.demote_to_hashes();
        if self.baseline.heap_bytes() != prev { self.sync_gauge(); }
    }

    #[inline]
    pub fn shadow_instances(&self) -> Option<&[Instance]> { self.baseline.shadow_instances() }

    #[inline]
    pub(crate) fn note_external_atlas_rows(&mut self, page: usize, rows: u32) {
        if self.atlas_external_rows.len() <= page { self.atlas_external_rows.resize(page + 1, 0); }
        self.atlas_external_rows[page] = self.atlas_external_rows[page].max(rows);
    }

    #[inline]
    pub(crate) fn external_atlas_rows(&self, page: usize) -> u32 {
        self.atlas_external_rows.get(page).copied().unwrap_or(0)
    }

    pub fn staging(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Staging {
        #[cfg(not(target_arch = "wasm32"))]
        if self.device.is_none() {
            self.device = Some(device.clone());
        }
        self.staging.get_or_insert_with(|| Staging::new(device, queue)).clone()
    }

    /// Syncs `rune.render.uploads` for `baseline`, `lists`, and `promoted` retained capacities.
    #[inline]
    pub fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            let scratch = (self.lists.capacity() + self.promoted.capacity()) * std::mem::size_of::<Instance>();
            self.gauge.set(self.baseline.heap_bytes() + scratch);
        }
    }

    /// Frees the gathered glyph atlas rectangle and `prepare_lists` scratch (`Renderer::give_back(true)`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn give_back_rect(&mut self) {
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
        self.promoted = Vec::new();
        self.sync_gauge();
    }
    /// Lazily hashes and drops the `Vec<Instance>` UI shadow at visible idle rest (`give_back(false)`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn shrink_idle(&mut self) {
        self.shadow_stamp = None;
        self.baseline.demote_to_hashes();
        self.shrink_hashes_and_scratch();
    }
    /// Active soft-trim shadow maintenance (`Renderer::trim_unused`): demotes `Shadow` -> `Hashes`
    /// after `SHADOW_QUIET_AFTER` without a UI upload, shrinks oversized active shadow capacity
    /// (2x hysteresis), releases transient promotion/rect scratch unconditionally, and syncs
    /// `rune.render.uploads`. Returns `true` when the shadow was demoted.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn trim_unused_shadow(&mut self, now: rune_core::time::Instant) -> bool {
        let demoted = self.baseline.demote_if_quiet(now);
        if demoted {
            self.shadow_stamp = None;
        } else {
            self.baseline.shrink_if_oversized();
        }
        self.shrink_hashes_and_scratch();
        demoted
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn give_back_instances(&mut self) {
        self.forget_instances();
        self.sync_gauge();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn shadow_capacity(&self) -> usize {
        match &self.baseline { Baseline::Shadow { instances, .. } => instances.capacity(), _ => 0 }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn shadow_len(&self) -> usize {
        match &self.baseline { Baseline::Shadow { instances, .. } => instances.len(), _ => 0 }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn hash_block_count(&self) -> usize {
        match &self.baseline { Baseline::Hashes { digests, .. } => digests.len(), _ => 0 }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn hash_block_capacity(&self) -> usize {
        match &self.baseline { Baseline::Hashes { digests, .. } => digests.capacity(), _ => 0 }
    }
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn promoted_capacity(&self) -> usize {
        self.promoted.capacity()
    }

    /// Frees the staging chunks kept for reuse (`Renderer::give_back`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn trim(&self) {
        if let Some(staging) = &self.staging { staging.trim(); }
        if let Some(frame_writes) = &self.frame_writes { frame_writes.trim(); }
    }

    /// Frees retained oversized staging chunks and trims idle normal chunks to the warm floor.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn trim_oversized(&self) {
        if let Some(staging) = &self.staging { staging.trim_oversized(); }
        if let Some(frame_writes) = &self.frame_writes { frame_writes.trim_oversized(); }
    }

    /// Whether any recyclable oversized staging chunks are in flight on the GPU.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn has_oversized_in_flight(&self) -> bool {
        self.staging.as_ref().is_some_and(Staging::has_oversized_in_flight)
            || self.frame_writes.as_ref().is_some_and(Staging::has_oversized_in_flight)
    }

    /// Combined logical residency across both staging rings (`staging` + `frame_writes`).
    pub fn staging_residency(&self) -> rune_staging::StagingResidency {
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

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn stats(&self) -> rune_staging::Stats {
        self.staging.as_ref().map(Staging::stats).unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn frame_writes_stats_any(&self) -> rune_staging::Stats {
        self.frame_writes.as_ref().map(Staging::stats).unwrap_or_default()
    }

    #[cfg(all(any(test, feature = "test-hooks"), feature = "test-gpu-counters"))]
    pub fn frame_write_stats(&self) -> rune_staging::Stats {
        self.frame_writes.as_ref().map(Staging::stats).unwrap_or_default()
    }
}

/// Largest rectangle gathered into rows for a glyph atlas upload before the whole dirty row band
/// goes up instead: the scratch stays under a megabyte, and a page-sized update copies no more.
const RECT_GATHER_MAX: usize = 1 << 20;

fn pack((w, h): (u32, u32)) -> u64 { u64::from(w) << 32 | u64::from(h) }

impl Renderer {
    /// Records pending uploads into `encoder`, ahead of the renderer's commands in it, and the
    /// atlas fills staged after them.
    pub fn flush_uploads(&self, encoder: &mut wgpu::CommandEncoder) {
        self.uploads.unsubmitted_flush.store(true, Ordering::Release);
        if let Some(s) = &self.uploads.staging { s.flush(encoder); }
        self.layers.descriptor_commit.attach_to_encoder(encoder);
        self.encode_fills(encoder);
        if let Some(s) = &self.surfaces { s.encode_waits(encoder); }
        if let Some(i) = &self.surface_importer { i.encode_waits(encoder); }
    }

    /// Submits pending uploads (and atlas fills) ahead of commands already recorded.
    pub fn submit_uploads(&self) {
        if self.fills.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            self.submit_fills();
            self.uploads.unsubmitted_flush.store(false, Ordering::Release);
            return;
        }
        if let Some(s) = &self.uploads.staging { s.submit(); }
        self.uploads.unsubmitted_flush.store(false, Ordering::Release);
    }

    /// Readies the frame's `encoder` for submission: submits pending uploads ahead of it, and
    /// seals the compositor's writes recorded into it.
    pub fn before_submit(&self, encoder: &mut wgpu::CommandEncoder) {
        self.submit_uploads();
        self.layers.descriptor_commit.attach_to_encoder(encoder);
        if let Some(s) = &self.uploads.frame_writes { s.flush(encoder); }
    }

    /// `Queue::write_buffer` through staging chunks, recorded into `encoder` here: ahead of the
    /// commands recorded after it (`Frame::write_buffer`). A frame's writes share a chunk, which
    /// `before_submit` hands back to the GPU.
    pub fn write_buffer(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder,
        buffer: &wgpu::Buffer, offset: u64, data: &[u8]) {
        let staging = self.uploads.frame_writes.get_or_insert_with(|| Staging::new(device, queue));
        staging.write_buffer(buffer, offset, data);
        staging.record(encoder);
    }

    /// Writes rows `y0..y1` of `texture` from its tightly packed CPU copy `data`.
    pub fn write_rows(staging: &Staging, texture: &wgpu::Texture, data: &[u8], (y0, y1): (u32, u32)) {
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
        self.uploads.next_prefix = None;
        self.prepare(device, queue, atlas, &all, viewport);
        self.uploads.invalidate_ui_baseline();
        all.clear();
        self.uploads.lists = all;
        self.uploads.sync_gauge();
        ranges
    }

    pub fn instance_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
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
    pub fn prepare_ui(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
        instances: &[Instance], viewport: (u32, u32)) {
        let bytes = self.srgb_blend && matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm);
        let _ = self.prepare_inner(device, queue, atlas, instances, viewport, bytes, true, false);
    }

    /// Like [`Self::prepare_ui`], keeping CPU glyph-page and outline shadows while a CPU painter
    /// still shares the atlas during Windows CPU-to-GPU handover before commit.
    #[cfg(target_os = "windows")]
    pub fn prepare_ui_retaining_cpu(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
        instances: &[Instance], viewport: (u32, u32)) {
        let bytes = self.srgb_blend && matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm);
        let _ = self.prepare_inner(device, queue, atlas, instances, viewport, bytes, true, true);
    }

    pub fn prepare_with_precision(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
        instances: &[Instance], viewport: (u32, u32), byte_source: bool) -> bool {
        self.prepare_inner(device, queue, atlas, instances, viewport, byte_source, false, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_inner_for_pose_arm(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &mut Atlas,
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
        #[cfg(not(target_arch = "wasm32"))]
        self.maybe_drop_startup_shader_modules(device);
        #[cfg(feature = "frame-profile")]
        super::report_pinned();
        let unsubmitted_flush = self.uploads.unsubmitted_flush.swap(false, Ordering::AcqRel);
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        #[cfg(target_arch = "wasm32")]
        let host_lost = false;
        let staging = self.uploads.staging(device, queue);
        let staging_lost = staging.lost() != self.uploads.lost.0;
        if staging_lost {
            self.uploads.lost.0 = staging.lost();
            self.resend_uploads(atlas);
        }
        let atlas_work = rune_present::timing::stage::active()
            && ((0..atlas.page_count()).any(|p| atlas.page_needs_upload(p))
                || atlas.has_pending_fills()
                || atlas.page_rows(0) > self.atlas.height()
                || self.atlas_pages.len() != atlas.pages.len()
                || self.atlas_pages.iter().enumerate().any(|(i, (t, _))| atlas.page_rows(i + 1) > t.height())
                || atlas.outlines.has_records());
        let mut glyph_atlas_stage = if atlas_work {
            rune_present::timing::stage::StageGuard::enter(rune_present::timing::stage::FrameStage::GlyphAtlas)
        } else {
            rune_present::timing::stage::StageGuard::default()
        };
        let atlas_gen_before = self.layers.atlas_content_gen;
        let bindings_before = self.layers.binding_generation();
        let atlas_reset = self.uploads.atlas_resets != atlas.resets();
        if atlas_reset {
            self.uploads.atlas_resets = atlas.resets();
            self.uploads.atlas_external_rows.clear();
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
        let filled = self.uber.outlines().is_some();
        if rows > self.atlas.height() {
            self.submit_fills();
            let height = rows.next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            self.atlas = Self::atlas_texture(device, filled, height);
            self.rebind_all(device);
            atlas.resend_page(0);
            atlas_mutated = true;
        } else if rows == 0 && self.uploads.external_atlas_rows(0) == 0 && self.atlas.height() > ATLAS_START_ROWS {
            // Emptied shelf-managed page 0: shrink straight back to `ATLAS_START_ROWS` on all backends (zero `COPY_SRC`).
            self.submit_fills();
            self.atlas = Self::atlas_texture(device, filled, ATLAS_START_ROWS);
            self.rebind_all(device);
            atlas_mutated = true;
        }
        atlas.outlines.set_support(self.uber.support());
        self.lcd_frame = self.lcd_ready(device, atlas.lcd_wanted) && atlas.lcd;
        let wrote0 = Self::upload_atlas_page(&staging, &self.atlas, atlas, 0, false, &mut self.uploads.atlas_rect);
        if wrote0 && atlas.page_rows(0) < rows { self.uploads.note_external_atlas_rows(0, rows); }
        atlas_mutated |= wrote0;
        let mut glyph_dropped_or_replaced = self.atlas_pages.len() > atlas.pages.len();
        let mut atlas_changed = glyph_dropped_or_replaced;
        self.atlas_pages.truncate(atlas.pages.len());
        self.uploads.atlas_external_rows.truncate(1 + atlas.pages.len());
        self.layers.truncate_glyph_versions(atlas.pages.len());
        for index in 0..atlas.pages.len() {
            let page_rows = atlas.page_rows(index + 1);
            let needed = page_rows.next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            let mut created = false;
            if index >= self.atlas_pages.len() {
                let texture = Self::atlas_texture(device, filled, needed);
                let bind = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &texture, &texture, &self.image_sampler, None);
                self.atlas_pages.push((texture, bind));
                self.layers.push_glyph_version();
                atlas_changed = true;
                created = true;
            } else if needed > self.atlas_pages[index].0.height() {
                self.submit_fills();
                let texture = Self::atlas_texture(device, filled, needed);
                let bind = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &texture, &texture, &self.image_sampler, None);
                self.atlas_pages[index] = (texture, bind);
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                glyph_dropped_or_replaced = true;
                atlas.resend_page(index + 1);
            } else if page_rows == 0 && self.uploads.external_atlas_rows(index + 1) == 0 && self.atlas_pages[index].0.height() > ATLAS_START_ROWS {
                self.submit_fills();
                let texture = Self::atlas_texture(device, filled, ATLAS_START_ROWS);
                let bind = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &texture, &texture, &self.image_sampler, None);
                self.atlas_pages[index] = (texture, bind);
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                glyph_dropped_or_replaced = true;
            }
            let wrote = Self::upload_atlas_page(&staging, &self.atlas_pages[index].0, atlas, index + 1, created, &mut self.uploads.atlas_rect);
            if wrote && atlas.page_rows(index + 1) < page_rows { self.uploads.note_external_atlas_rows(index + 1, page_rows); }
            atlas_mutated |= wrote;
        }
        #[cfg(not(target_arch = "wasm32"))]
        self.sync_atlas_used_rows(atlas);
        if !retain_cpu { atlas.release_cpu_pages(); }
        if glyph_dropped_or_replaced { self.layers.prune_stale_glyph_bindings(); }
        let outlines_mutated = self.upload_outlines(device, &staging, atlas);
        let fills_mutated = self.fill_atlas(device, queue, &staging, atlas);
        if atlas_mutated || atlas_changed || atlas_reset || outlines_mutated || fills_mutated {
            self.layers.bump_atlas_content_gen();
        }
        Self::release_cpu_outlines(atlas, retain_cpu);
        glyph_atlas_stage.end();
        let buffer_reallocated = self.instances.ensure(device, instances.len());
        if buffer_reallocated {
            self.uploads.forget_instances();
        }
        let mode = (self.srgb_blend, byte_source, [self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()]);
        let atlas_rebound = atlas_reset || atlas_changed || glyph_dropped_or_replaced || self.layers.binding_generation() != bindings_before;
        let prefix_env = self.build_prefix_env(viewport, mode, buffer_reallocated, staging_lost, unsubmitted_flush, host_lost, atlas_rebound, atlas_gen_before);
        let (matched_ui, layers_touched, same_layer_structure, installed_proof) = self.write_instances(&staging, instances, is_ui, &prefix_env);
        // Geometry uploads must preserve a presentation timestamp already latched this frame.
        if self.uploads.viewport.swap(pack(viewport), Ordering::Relaxed) != pack(viewport) {
            staging.write_buffer(&self.globals, std::mem::offset_of!(Globals, viewport) as u64, bytemuck::cast_slice(&[viewport.0 as f32, viewport.1 as f32]));
            #[cfg(any(test, feature = "test-hooks"))] { self.uploads.globals_writes += 1; }
        }
        if self.uploads.srgb.replace(mode) != Some(mode) {
            let flags: [f32; 4] = [self.srgb_blend as u8 as f32, byte_source as u8 as f32, self.fade_stops[0], self.fade_stops[1]];
            staging.write_buffer(&self.globals, std::mem::offset_of!(Globals, flags) as u64, bytemuck::cast_slice(&flags));
            #[cfg(any(test, feature = "test-hooks"))] { self.uploads.globals_writes += 1; }
        }
        self.count = instances.len() as u32;
        self.ground = draw::ground::ground_of(instances.first(), viewport, self.srgb_blend);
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
            || (has_layers && !layers_touched && self.can_keep_unchanged_layers(instances.len(), viewport, &staging));
        if !layers_kept {
            let scoped = has_layers && same_layer_structure;
            self.prepare_layers_inner(device, queue, if has_layers { instances } else { &[] }, viewport, scoped);
        } else {
            self.layers.tick_retained_age();
            if atlas_changed || self.layers.binding_generation() != bindings_before {
                self.refresh_layer_bindings(device);
            }
            if self.surfaces.is_some() { self.position_layer_surfaces(queue); }
            self.sync_kept_layer_reuse(&staging);
        }
        self.sync_resident_caches(&mut atlas.resident_caches);
        self.sync_resident_cache_tiles(&mut atlas.resident_cache_tiles);
        self.prepare_backdrops(device, viewport);
        // Requires `prepare_surfaces` to have run before `prepare` so native-surface draw boundaries are current.
        self.prepare_backdrop_blur(device, queue, instances, viewport);
        self.finalize_shadow_prefix_stamp(installed_proof, viewport, mode);
        if self.first_frame_submitted.load(Ordering::Acquire) {
            self.warm_effects(device);
        }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
        matched_ui
    }

    /// Writes the spans of instances that differ from what the buffer holds, comparing a block
    /// at a time. Spans less than a block apart merge, so a scroll writes one span and a frame
    /// where a few instances move writes only those. A span whose `params` changed asks `prepare`
    /// to batch again.
    fn write_instances(&mut self, staging: &Staging, instances: &[Instance], is_ui: bool, prefix_env: &prefix::PrefixEnv) -> (bool, bool, bool, Option<prefix::UploadPrefixProof>) {
        let id = (instances.as_ptr() as usize, instances.len());
        let next = self.uploads.next.take().filter(|(_, _, expected)| *expected == id);
        let next_prefix = self.uploads.next_prefix.take().filter(|(_, expected)| *expected == id).map(|(p, _)| p);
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
            { *last_used = rune_core::time::now(); }
            self.uploads.patched = true;
            self.uploads.shadow_stamp = None;
            let prev_promoted_cap = self.uploads.promoted.capacity();
            let diff = write_patched_slots(
                self.instances.buffer(), held, &mut self.uploads.promoted, staging, instances, patched, occ_valid, layer_scopes,
            );
            self.uploads.record_patched_upload_stats(diff.uploaded_spans, diff.uploaded_instances, patched.len() as u64);
            self.uploads.batched &= !diff.rebatch;
            if diff.invalidate_occlusion { self.uploads.occlusion.invalidate(); }
            if self.uploads.promoted.capacity() != prev_promoted_cap { self.uploads.sync_gauge(); }
            if let Some(before) = before_staging {
                self.uploads.glyph_pack.record_upload(before, staging.stats(), instances, diff.uploaded_spans, diff.uploaded_instances, self.uploads.baseline.heap_bytes() as u64, self.instances.buffer().size());
            }
            return (true, diff.layers_touched, was_batched && !diff.layer_structure_changed && layer_scopes.is_some(), None);
        }
        let shadow_view = match &self.uploads.baseline {
            Baseline::Shadow { instances: held, held_paint, .. } => Some((held.as_slice(), *held_paint)),
            _ => None,
        };
        let decision = prefix::validate_prefix_proof(
            next_prefix.as_ref(),
            is_ui,
            shadow_view,
            self.uploads.shadow_stamp.as_ref(),
            prefix_env,
            instances,
            self.uploads.strict_prefix_check,
        );
        let skip_prefix = match decision {
            prefix::PrefixDecision::Admitted { prefix_len, .. } => prefix_len,
            _ => 0,
        };
        let proof_compared = next_prefix.as_ref().map_or(0, |p| p.proof_compared_instances);
        let next_paint = next.map(|n| n.0);
        let prev_bytes = (self.uploads.baseline.heap_bytes(), self.uploads.promoted.capacity());
        let mut same_shadow_len = false;
        let (diff, diff_compared) = match (&mut self.uploads.baseline, keep_ui_shadow) {
            (Baseline::Shadow { instances: held, held_paint, #[cfg(not(target_arch = "wasm32"))] last_used }, true) => {
                *held_paint = next_paint;
                #[cfg(not(target_arch = "wasm32"))]
                { *last_used = rune_core::time::now(); }
                same_shadow_len = instances.len() == held.len();
                diff_with_shadow_from(self.instances.buffer(), held, &mut self.uploads.promoted, staging, instances, occ_valid, layer_scopes, skip_prefix)
            }
            (Baseline::Empty, true) => {
                let mut held = Vec::with_capacity(instances.len());
                held.extend_from_slice(instances);
                let non_empty = !instances.is_empty();
                if non_empty {
                    image_fast::write_promoted(self.instances.buffer(), staging, &mut self.uploads.promoted, 0, instances);
                }
                self.uploads.baseline = Baseline::shadow(held, next_paint);
                (DiffOutcome::full(non_empty, true, u64::from(non_empty), instances.len() as u64), 0)
            }
            (Baseline::Hashes { digests, gpu_len }, true) => {
                let res = diff_with_hashes(self.instances.buffer(), digests, &mut self.uploads.promoted, staging, instances, *gpu_len);
                self.uploads.baseline = Baseline::shadow(instances.to_vec(), next_paint);
                (res, 0)
            }
            (baseline, false) => (baseline.diff_non_ui(
                self.instances.buffer(), &mut self.uploads.promoted, staging, instances, self.uploads.batched,
            ), 0),
        };
        self.uploads.record_prefix_upload_stats(decision, instances.len(), diff_compared, proof_compared, diff.uploaded_spans, diff.uploaded_instances);
        self.uploads.batched &= !diff.rebatch;
        if diff.invalidate_occlusion { self.uploads.occlusion.invalidate(); }
        let now_bytes = (self.uploads.baseline.heap_bytes(), self.uploads.promoted.capacity());
        if now_bytes != prev_bytes { self.uploads.sync_gauge(); }
        if let Some(before) = before_staging {
            self.uploads.glyph_pack.record_upload(before, staging.stats(), instances, diff.uploaded_spans, diff.uploaded_instances, self.uploads.baseline.heap_bytes() as u64, self.instances.buffer().size());
        }
        let installed = if is_ui { next_prefix } else { None };
        (matched_ui, diff.layers_touched, same_shadow_len && was_batched && !diff.layer_structure_changed && layer_scopes.is_some(), installed)
    }

    /// The last `prepare_ui` frame's instances, shared with `Damage` to avoid a duplicate copy.
    pub fn last_instances(&self) -> Option<&[Instance]> { self.uploads.shadow_instances() }
    #[cfg(not(target_arch = "wasm32"))]
    pub fn held_instances(&self, paint: u64, len: usize) -> Option<&[Instance]> {
        match &self.uploads.baseline {
            Baseline::Shadow { instances, held_paint, .. } if *held_paint == Some(paint) && instances.len() == len => Some(&instances[..]),
            _ => None,
        }
    }
    /// Tags the next `prepare` matching `instances`'s `(ptr, len)` as live UI `paint` (with optional `patched` slots).
    pub fn next_instances(&mut self, paint: u64, patched: Option<Vec<u32>>, instances: &[Instance]) {
        self.next_instances_with_prefix(paint, patched, None, instances);
    }

    /// The staging lost writes (an encoder holding them was dropped unsubmitted): forget what
    /// the buffers are thought to hold, so this frame writes it all again.
    pub fn resend_uploads(&mut self, atlas: &mut Atlas) {
        self.uploads.forget_instances();
        self.uploads.viewport.store(u64::MAX, Ordering::Relaxed);
        self.uploads.srgb = None;
        atlas.resend_rows();
        atlas.invalidate_outlines();
        self.layers.on_upload_loss();
    }
}
