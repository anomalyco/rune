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
mod compressed;
mod head_control;
pub mod image_fast;
pub mod images;
pub mod occlude;
pub mod prefix;
mod state;
pub mod surfaces;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod tail_pool;
pub mod worker;
mod write;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub use block_hash::SHADOW_QUIET_AFTER;
#[cfg(any(test, feature = "test-hooks"))]
pub use block_hash::{BLOCK, hash_block_batch, hash_block_bytes};
pub use block_hash::{
    Baseline, DiffOutcome, diff_shadow_with, diff_with_hashes, diff_with_shadow,
    diff_with_shadow_from, same, write_patched_slots,
};
pub use compressed::ImageSlotTexture;
#[cfg(any(target_os = "macos", target_os = "android"))]
pub use head_control::PlainSubmitPinGuard;
pub use image_fast::is_unit_aligned_image;
pub use occlude::occluder_opaque_box_max_area;
pub use prefix::{UploadCleanSpan, UploadPrefixProof, UploadPrefixRejectReasons, UploadPrefixStats};
pub(crate) use state::UPLOADS_GAUGE;
pub use state::Uploads;

#[cfg(test)]
mod prefix_tests;
#[cfg(test)]
mod streaming_tests;

/// Largest rectangle gathered into rows for a glyph atlas upload before the whole dirty row band
/// goes up instead: the scratch stays under a megabyte, and a page-sized update copies no more.
const RECT_GATHER_MAX: usize = 1 << 20;

fn pack((w, h): (u32, u32)) -> u64 {
    u64::from(w) << 32 | u64::from(h)
}

impl Renderer {
    /// Test-only: forces `Globals.pad.x = 0.0` so shaders stay on the non-plain-view fallback path
    /// (matching `wgpu::Backend::Gl` / WebGL2 where `DownlevelFlags::VIEW_FORMATS` is absent).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_plain_image_view_disabled(&mut self, disabled: bool) {
        if self.uploads.disable_plain_image_view != disabled {
            self.uploads.disable_plain_image_view = disabled;
            self.uploads.srgb = None;
        }
    }

    /// Records pending uploads into `encoder`, ahead of the renderer's commands in it, and the
    /// atlas fills staged after them.
    pub fn flush_uploads(&self, encoder: &mut wgpu::CommandEncoder) {
        rune_staging::track_encoder(encoder);
        self.uploads
            .unsubmitted_flush
            .store(true, Ordering::Release);
        if let Some(s) = &self.uploads.staging {
            s.flush(encoder);
        }
        self.layers.descriptor_commit.attach_to_encoder(encoder);
        self.encode_fills(encoder);
        #[cfg(feature = "media")]
        {
            if let Some(s) = &self.surfaces {
                s.encode_waits(encoder);
            }
            if let Some(i) = &self.surface_importer {
                i.encode_waits(encoder);
            }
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
            if force_full {
                atlas.resend_page(page);
            }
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

    /// Monotonic sequence incremented on every `prepare*`, `forget_instances`, and
    /// `invalidate_ui_baseline` call so callers can verify no intervening upload ran.
    #[inline]
    pub fn prepare_seq(&self) -> u64 {
        self.uploads.prepare_seq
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
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_inner_impl(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
        is_ui: bool,
        retain_cpu: bool,
        arming_pose: bool,
        allow_lcd_frame: bool,
    ) -> bool {
        self.uploads.bump_prepare_seq();
        let retain_cpu = retain_cpu || self.uploads.retain_cpu_for_handover;
        if !arming_pose {
            self.disarm_pose();
        }
        // The pinned pipelines (`variant::start_pinned`): asked for at the first prepare, taken once their thread has them.
        if self.pinned.is_none() && !self.pinned_building.is_building() {
            self.start_pinned(device);
        }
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
            crate::damaged::lock(&self.damage)
                .scratch
                .clear_pending_verified_prefix();
            self.resend_uploads(atlas);
        }
        let atlas_work = rune_present::timing::stage::active()
            && ((0..atlas.page_count()).any(|p| atlas.page_needs_upload(p))
                || atlas.has_pending_fills()
                || atlas.page_rows(0) > self.atlas.height()
                || self.atlas_pages.len() != atlas.pages.len()
                || self
                    .atlas_pages
                    .iter()
                    .enumerate()
                    .any(|(i, (t, _))| atlas.page_rows(i + 1) > t.height())
                || self.outlines_need_upload(&atlas.outlines, staging_lost));
        let mut glyph_atlas_stage = if atlas_work {
            rune_present::timing::stage::StageGuard::enter(
                rune_present::timing::stage::FrameStage::GlyphAtlas,
            )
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
        // Flush pending CPU-only masks (`COVERAGE_LCD_BGR`) into their atlas pages strictly before
        // glyph atlas page uploads so touched pages are dirty and reach the GPU on this frame.
        atlas.flush_cpu_only_fills();
        let (mut atlas_mutated, mut glyph_dropped_or_replaced, mut atlas_changed) =
            self.adopt_windfoil_for_atlas(device, atlas);
        // The first page's texture grows with what its shelves hold and its pending explicit rows.
        // Already-uploaded GPU-backed pages with `COPY_SRC` (ClearType/DirectWrite sparse masks,
        // Windfoil fills, and promoted `GpuMask`s) copy existing rows GPU-to-GPU instead of
        // resending every mask through staging; other growths resend placed rows. Pages 1..N keep theirs.
        let mut pre_pages = Self::snapshot_atlas_page_states(atlas);
        let rows = atlas.page_rows(0);
        let filled = self.uber.outlines().is_some();
        if rows > self.atlas.height() {
            self.submit_fills();
            let height = rows.next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            let grown = rune_staging::OwnedTexture::from(Self::atlas_texture(device, filled, height));
            let old = std::mem::replace(&mut self.atlas, grown);
            if self.can_copy_grown_atlas_page(atlas, 0, &old, staging_lost) {
                staging.copy_texture_rows(&old, &self.atlas, old.height());
            } else {
                atlas.resend_page(0);
                pre_pages[0].2 = true;
            }
            self.rebind_all(device);
            atlas_mutated = true;
        } else if rows == 0
            && self.uploads.external_atlas_rows(0) == 0
            && self.atlas.height() > ATLAS_START_ROWS
        {
            // Emptied shelf-managed page 0: shrink straight back to `ATLAS_START_ROWS` on all backends (zero `COPY_SRC`).
            self.submit_fills();
            self.atlas = Self::atlas_texture(device, filled, ATLAS_START_ROWS).into();
            self.uploads.set_atlas_page_state(0, (0, 0));
            self.rebind_all(device);
            atlas_mutated = true;
        }
        atlas.outlines.set_support(self.effective_outline_support(retain_cpu));
        let lcd_ready = self.lcd_ready(device, atlas.lcd_wanted);
        self.lcd_frame = allow_lcd_frame && lcd_ready && atlas.lcd;
        let wrote0 = Self::upload_atlas_page(
            &staging,
            &self.atlas,
            atlas,
            0,
            false,
            &mut self.uploads.atlas_rect,
        );
        if wrote0 && atlas.page_rows(0) < rows {
            self.uploads.note_external_atlas_rows(0, rows);
        }
        atlas_mutated |= wrote0;
        if self.atlas_pages.len() > atlas.pages.len() {
            self.atlas_pages.truncate(atlas.pages.len());
            self.uploads
                .atlas_external_rows
                .truncate(1 + atlas.pages.len());
            self.uploads
                .atlas_page_epochs
                .truncate(1 + atlas.pages.len());
            self.layers.truncate_glyph_versions(atlas.pages.len());
            glyph_dropped_or_replaced = true;
            atlas_changed = true;
        }
        for index in 0..atlas.pages.len() {
            let page_rows = atlas.page_rows(index + 1);
            let needed = page_rows
                .next_power_of_two()
                .clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            let mut created = false;
            if index >= self.atlas_pages.len() {
                let texture = rune_staging::OwnedTexture::from(Self::atlas_texture(device, filled, needed));
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                self.atlas_pages.push((texture, bind));
                self.uploads.set_atlas_page_state(index + 1, (0, 0));
                if let Some(slot) = pre_pages.get_mut(index + 1) {
                    slot.2 = true;
                }
                self.layers.push_glyph_version();
                atlas_changed = true;
                created = true;
            } else if needed > self.atlas_pages[index].0.height() {
                self.submit_fills();
                let texture = rune_staging::OwnedTexture::from(Self::atlas_texture(device, filled, needed));
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                let (old, _) = std::mem::replace(&mut self.atlas_pages[index], (texture, bind));
                if self.can_copy_grown_atlas_page(atlas, index + 1, &old, staging_lost) {
                    staging.copy_texture_rows(&old, &self.atlas_pages[index].0, old.height());
                } else {
                    atlas.resend_page(index + 1);
                    if let Some(slot) = pre_pages.get_mut(index + 1) {
                        slot.2 = true;
                    }
                }
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                glyph_dropped_or_replaced = true;
            } else if page_rows == 0
                && self.uploads.external_atlas_rows(index + 1) == 0
                && self.atlas_pages[index].0.height() > ATLAS_START_ROWS
            {
                self.submit_fills();
                let texture = rune_staging::OwnedTexture::from(Self::atlas_texture(device, filled, ATLAS_START_ROWS));
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                self.atlas_pages[index] = (texture, bind);
                self.uploads.set_atlas_page_state(index + 1, (0, 0));
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                glyph_dropped_or_replaced = true;
            }
            let wrote = Self::upload_atlas_page(
                &staging,
                &self.atlas_pages[index].0,
                atlas,
                index + 1,
                created,
                &mut self.uploads.atlas_rect,
            );
            if wrote && atlas.page_rows(index + 1) < page_rows {
                self.uploads.note_external_atlas_rows(index + 1, page_rows);
            }
            atlas_mutated |= wrote;
        }
        self.sync_atlas_used_rows(atlas);
        if !retain_cpu {
            atlas.release_cpu_pages();
        }
        if glyph_dropped_or_replaced {
            self.layers.prune_stale_glyph_bindings();
        }
        let outlines_mutated = self.upload_outlines(device, &staging, atlas);
        let fills_mutated =
            atlas.has_pending_fills() && self.fill_atlas(device, queue, &staging, atlas);
        self.sync_atlas_page_epochs(atlas, &pre_pages);
        if atlas_mutated || atlas_changed || atlas_reset || outlines_mutated || fills_mutated {
            self.layers.bump_atlas_content_gen();
        }
        Self::release_cpu_outlines(atlas, retain_cpu);
        glyph_atlas_stage.end();
        let buffer_reallocated = self.instances.ensure(device, instances.len());
        if buffer_reallocated {
            self.forget_instances();
            crate::damaged::lock(&self.damage)
                .scratch
                .clear_pending_verified_prefix();
        }
        let mode = (
            self.srgb_blend,
            byte_source,
            [self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()],
        );
        let atlas_rebound = atlas_reset
            || atlas_changed
            || glyph_dropped_or_replaced
            || self.layers.binding_generation() != bindings_before;
        let id = (instances.as_ptr().addr(), instances.len());
        let has_prefix_candidate = !self
            .uploads
            .next
            .as_ref()
            .is_some_and(|(_, patched, expected)| *expected == id && patched.is_some())
            && self
                .uploads
                .next_prefix
                .as_ref()
                .is_some_and(|(p, expected)| *expected == id && p.has_clean_ranges());
        let prefix_env = has_prefix_candidate.then(|| {
            self.build_prefix_env(
                viewport,
                mode,
                buffer_reallocated,
                staging_lost,
                unsubmitted_flush,
                host_lost,
                atlas_rebound,
                atlas_gen_before,
            )
        });
        let write_out = self.write_instances(
            device,
            &staging,
            instances,
            is_ui,
            prefix_env.as_ref(),
            !arming_pose,
        );
        #[cfg(not(target_arch = "wasm32"))]
        self.sync_damage_loop_units_after_prepare(self.uploads.patched);
        // Geometry uploads must preserve a presentation timestamp already latched this frame.
        if self
            .uploads
            .viewport
            .swap(pack(viewport), Ordering::Relaxed)
            != pack(viewport)
        {
            staging.write_buffer(
                &self.globals,
                std::mem::offset_of!(Globals, viewport) as u64,
                bytemuck::cast_slice(&[viewport.0 as f32, viewport.1 as f32]),
            );
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.uploads.globals_writes += 1;
            }
        }
        if self.uploads.srgb.replace(mode) != Some(mode) {
            #[cfg(any(test, feature = "test-hooks"))]
            let plain_enabled = !self.uploads.disable_plain_image_view
                && crate::pipelines::descriptors::supports_plain_image_view(device);
            #[cfg(not(any(test, feature = "test-hooks")))]
            let plain_enabled = crate::pipelines::descriptors::supports_plain_image_view(device);
            const _: () = {
                assert!(
                    std::mem::offset_of!(Globals, pad) + 8
                        == std::mem::offset_of!(Globals, flags)
                );
            };
            let tail: [f32; 6] = [
                plain_enabled as u8 as f32,
                0.0,
                self.srgb_blend as u8 as f32,
                byte_source as u8 as f32,
                self.fade_stops[0],
                self.fade_stops[1],
            ];
            staging.write_buffer(
                &self.globals,
                std::mem::offset_of!(Globals, pad) as u64,
                bytemuck::cast_slice(&tail),
            );
            #[cfg(any(test, feature = "test-hooks"))]
            {
                self.uploads.globals_writes += 1;
            }
        }
        self.count = instances.len() as u32;
        self.ground = draw::ground::ground_of(instances.first(), viewport, self.srgb_blend);
        if !self.uploads.batched {
            if let Some((fc, prev_len)) = write_out.batch_resume {
                self.batch_from(fc, prev_len, instances);
            } else {
                self.batch(instances);
            }
        } else {
            // Same batches: only the effects' copies of their instances can be out of date.
            for (at, effect) in &mut self.effects {
                *effect = instances[*at as usize];
            }
        }
        let occ_before = self.uploads.occlusion.heap_bytes();
        #[cfg(feature = "media")]
        self.uploads
            .occlusion
            .ensure(instances, self.surfaces.as_ref());
        #[cfg(not(feature = "media"))]
        self.uploads.occlusion.ensure(instances);
        if self.uploads.occlusion.heap_bytes() != occ_before {
            self.uploads.sync_gauge();
        }
        let has_layers = self.uploads.has_layers;
        // A loop-only frame that draws no layer, or a same-length diff that leaves every layer
        // scope untouched under matching renderer state, keeps the last frame's layer plan.
        let layers_kept = (self.uploads.patched && self.cycle_leaves_layers())
            || (has_layers
                && !write_out.layers_touched
                && self.can_keep_unchanged_layers(instances.len(), viewport, &staging));
        if !layers_kept {
            let scoped = has_layers && write_out.same_layer_structure;
            self.prepare_layers_inner(
                device,
                queue,
                if has_layers { instances } else { &[] },
                viewport,
                scoped,
            );
        } else {
            self.tick_retained_age_and_expire_spares(device);
            if atlas_changed || self.layers.binding_generation() != bindings_before {
                self.refresh_layer_bindings(device);
            }
            #[cfg(feature = "media")]
            if self.surfaces.is_some() {
                self.position_layer_surfaces(queue);
            }
            self.sync_kept_layer_reuse(&staging);
        }
        self.sync_resident_caches(&mut atlas.resident_caches);
        self.sync_resident_cache_tiles(&mut atlas.resident_cache_tiles);
        self.prepare_backdrops(device, viewport);
        // Requires `prepare_surfaces` to have run before `prepare` so native-surface draw boundaries are current.
        self.prepare_backdrop_blur(device, queue, instances, viewport);
        self.finalize_shadow_prefix_stamp(write_out.installed_proof, viewport, mode);
        if self.first_frame_submitted.load(Ordering::Acquire) {
            self.warm_effects(device);
        }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
        write_out.matched_ui
    }
}
