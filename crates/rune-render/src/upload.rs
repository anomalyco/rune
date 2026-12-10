//! Per-frame uploads: instances, globals, and glyph and image atlas rows.
//!
//! Writes go through the renderer's `Staging`, so a steady frame allocates no buffers. They are
//! recorded into the frame's encoder where the renderer first uses it (`flush_uploads`, at the
//! start of `encode_layers*` and `draw_target_range_with`), or submitted ahead of a draw into a
//! caller's pass (`draw_range*`) and of `Renderer::submit`. Globals are written only when they
//! change, and instances only in the spans that changed.

use std::sync::atomic::Ordering;

use rune_staging::Staging;

use super::*;

pub mod block_hash;
pub mod image_fast;
pub mod images;
pub mod occlude;
pub mod prefix;
mod prepare;
mod state;
pub mod surfaces;
mod write;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub use block_hash::SHADOW_QUIET_AFTER;
#[cfg(any(test, feature = "test-hooks"))]
pub use block_hash::{BLOCK, hash_block_batch, hash_block_bytes};
pub use block_hash::{
    Baseline, DiffOutcome, diff_shadow_with, diff_with_hashes, diff_with_shadow,
    diff_with_shadow_from, same, write_patched_slots,
};
pub use image_fast::is_unit_aligned_image;
pub use occlude::occluder_opaque_box_max_area;
pub use prefix::{UploadPrefixProof, UploadPrefixRejectReasons, UploadPrefixStats};
pub(crate) use state::UPLOADS_GAUGE;
pub use state::Uploads;

#[cfg(test)]
mod prefix_tests;
#[cfg(test)]
mod streaming_tests;

/// Largest rectangle gathered into rows for a glyph atlas upload before the whole dirty row band
/// goes up instead: the scratch stays under a megabyte, and a page-sized update copies no more.
const RECT_GATHER_MAX: usize = 1 << 20;

impl Renderer {
    /// Records pending uploads into `encoder`, ahead of the renderer's commands in it, and the
    /// atlas fills staged after them.
    pub fn flush_uploads(&self, encoder: &mut wgpu::CommandEncoder) {
        self.uploads
            .unsubmitted_flush
            .store(true, Ordering::Release);
        if let Some(s) = &self.uploads.staging {
            s.flush(encoder);
        }
        self.layers.descriptor_commit.attach_to_encoder(encoder);
        self.encode_fills(encoder);
        if let Some(s) = &self.surfaces {
            s.encode_waits(encoder);
        }
        if let Some(i) = &self.surface_importer {
            i.encode_waits(encoder);
        }
    }

    /// Submits pending uploads (and atlas fills) ahead of commands already recorded.
    pub fn submit_uploads(&self) {
        if self
            .fills
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            self.submit_fills();
            self.uploads
                .unsubmitted_flush
                .store(false, Ordering::Release);
            return;
        }
        if let Some(s) = &self.uploads.staging {
            s.submit();
        }
        self.uploads
            .unsubmitted_flush
            .store(false, Ordering::Release);
    }

    /// Readies the frame's `encoder` for submission: submits pending uploads ahead of it, and
    /// seals the compositor's writes recorded into it.
    ///
    /// Callers must invoke `before_submit` immediately prior to `queue.submit` in exact GPU
    /// submission order (do not reorder finished command buffers across `before_submit` calls),
    /// so layer target reuse confirmation matches the actual GPU write order.
    pub fn before_submit(&self, encoder: &mut wgpu::CommandEncoder) {
        self.submit_uploads();
        self.layers.encode_tracker.confirm_submit(encoder);
        self.layers.descriptor_commit.attach_to_encoder(encoder);
        if let Some(s) = &self.uploads.frame_writes {
            s.flush(encoder);
        }
    }

    /// `Queue::write_buffer` through staging chunks, recorded into `encoder` here: ahead of the
    /// commands recorded after it (`Frame::write_buffer`). A frame's writes share a chunk, which
    /// `before_submit` hands back to the GPU.
    pub fn write_buffer(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        buffer: &wgpu::Buffer,
        offset: u64,
        data: &[u8],
    ) {
        let staging = self
            .uploads
            .frame_writes
            .get_or_insert_with(|| Staging::new(device, queue));
        staging.write_buffer(buffer, offset, data);
        staging.record(encoder);
    }

    /// Writes rows `y0..y1` of `texture` from its tightly packed CPU copy `data`.
    pub fn write_rows(
        staging: &Staging,
        texture: &wgpu::Texture,
        data: &[u8],
        (y0, y1): (u32, u32),
    ) {
        if y1 <= y0 {
            return;
        }
        let row = texture.width() * texture.format().block_copy_size(None).unwrap_or(1);
        let max_y = (data.len() / row as usize) as u32;
        let y1 = y1.min(max_y);
        if y1 <= y0 {
            return;
        }
        staging.write_texture_rows(texture, y0, &data[(y0 * row) as usize..(y1 * row) as usize]);
    }

    /// Writes rectangle `(x0, y0, x1, y1)` of `texture` from its full-width CPU copy `data`. A
    /// narrow rectangle's rows are gathered into `scratch` so only the changed texels go up;
    /// full-width rows or a rectangle past [`RECT_GATHER_MAX`] copy the rows as they are.
    fn write_rect(
        staging: &Staging,
        texture: &wgpu::Texture,
        data: &[u8],
        (x0, y0, x1, y1): (u32, u32, u32, u32),
        scratch: &mut Vec<u8>,
    ) {
        let width = texture.width();
        let block = texture.format().block_copy_size(None).unwrap_or(1) as usize;
        let stride = width as usize * block;
        let (y0, y1) = (y0, y1.min((data.len() / stride) as u32));
        let (x0, x1) = (x0.min(width), x1.min(width));
        if y1 <= y0 || x1 <= x0 {
            return;
        }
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
        crate::damaged::lock(&self.damage)
            .scratch
            .clear_pending_verified_prefix();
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
        let _ = self.prepare_inner(
            device, queue, atlas, instances, viewport, false, false, false,
        );
    }

    /// The default UI pass draws the root into one known target. Its float intermediate layers
    /// have their own projection and keep their source precision in the shader.
    pub fn prepare_ui(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
    ) {
        let bytes = self.srgb_blend
            && matches!(
                self.format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
            );
        let _ = self.prepare_inner(
            device, queue, atlas, instances, viewport, bytes, true, false,
        );
    }

    /// Like [`Self::prepare_ui`], keeping CPU glyph-page and outline shadows while a CPU painter
    /// still shares the atlas during Windows CPU-to-GPU handover before commit.
    #[cfg(target_os = "windows")]
    pub fn prepare_ui_retaining_cpu(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
    ) {
        let bytes = self.srgb_blend
            && matches!(
                self.format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
            );
        let _ = self.prepare_inner(device, queue, atlas, instances, viewport, bytes, true, true);
    }

    pub fn prepare_with_precision(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
    ) -> bool {
        self.prepare_inner(
            device,
            queue,
            atlas,
            instances,
            viewport,
            byte_source,
            false,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_inner_for_pose_arm(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
    ) -> bool {
        self.prepare_inner_impl(
            device,
            queue,
            atlas,
            instances,
            viewport,
            byte_source,
            false,
            false,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_inner(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
        is_ui: bool,
        retain_cpu: bool,
    ) -> bool {
        self.prepare_inner_impl(
            device,
            queue,
            atlas,
            instances,
            viewport,
            byte_source,
            is_ui,
            retain_cpu,
            false,
        )
    }
}
