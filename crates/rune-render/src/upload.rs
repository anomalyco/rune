//! Per-frame uploads: instances, globals, and glyph and image atlas rows.
//!
//! Writes go through the renderer's `Staging`, so a steady frame allocates no buffers. They are
//! recorded into the frame's encoder where the renderer first uses it (`flush_uploads`, at the
//! start of `encode_layers*` and `draw_target_range_with`), or submitted ahead of a draw into a
//! caller's pass (`draw_range*`) and of `Renderer::submit`. Globals are written only when they
//! change, and instances only in the spans that changed.

use std::sync::atomic::Ordering;

use rune_present::timing::stage::{FrameStage, StageGuard};
use rune_staging::Staging;

use super::*;

pub mod block_hash;
mod compressed;
mod head_control;
pub mod hooks;
pub mod image_fast;
pub mod images;
pub mod occlude;
mod page_ring;
mod pages;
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
#[cfg(target_arch = "wasm32")]
pub(crate) use head_control::on_wasm_device_teardown;
#[doc(hidden)]
pub use head_control::{clear_current_thread_head_textures, drain_pending_head_drops};
#[cfg(any(test, feature = "test-hooks"))]
pub use hooks::{block_image_registered, image_upload_registered};
pub use hooks::{register_block_image, register_image_upload};
pub use image_fast::is_unit_aligned_image;
pub use occlude::occluder_opaque_box_max_area;
pub use prefix::{UploadCleanSpan, UploadPrefixProof, UploadPrefixRejectReasons, UploadPrefixStats};
pub(crate) use state::UPLOADS_GAUGE;
pub use state::Uploads;

#[cfg(test)]
mod prefix_tests;
#[cfg(test)]
mod streaming_tests;

fn pack((w, h): (u32, u32)) -> u64 {
    u64::from(w) << 32 | u64::from(h)
}

/// Whether `device_type` is a software GPU adapter (`wgpu::DeviceType::Cpu`, e.g. Windows WARP
/// or Mesa `llvmpipe`/`lavapipe`) whose Windfoil atlas masks must fill on CPU instead of GPU
/// `FillPass`.
#[inline]
pub(crate) const fn is_software_device_type(device_type: rune_gpu::DeviceType) -> bool {
    matches!(device_type, rune_gpu::DeviceType::Cpu)
}

/// Flushes queued Windfoil masks that must be rasterized on CPU before `sync_glyph_atlas_pages`:
/// all pending fills when `cpu_atlas_fills` is `true` (software adapters or legacy Intel DX12),
/// or CPU-only BGR fills on hardware GPUs.
#[inline]
pub(crate) fn flush_pre_upload_fills(atlas: &mut dyn GlyphAtlas, cpu_atlas_fills: bool) -> bool {
    if cpu_atlas_fills {
        let flushed = atlas.flush_all_fills_on_cpu();
        atlas.ensure_cpu_outlines();
        flushed
    } else {
        atlas.flush_cpu_only_fills()
    }
}

/// How dirty `Globals` fields are uploaded to the GPU uniform buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlobalsWritePlan {
    None,
    ViewportOnly,
    ModeOnly,
    /// Single 32-byte write (`viewport` + `pad` + `flags`) cutting one JS/WebIDL
    /// `GPUQueue.writeBuffer` crossing on `wasm32` when both halves change together.
    Combined,
    /// Separate `viewport` (`8 B`) and `pad`/`flags` (`24 B`) writes into a mapped native chunk.
    Separate,
}

#[inline]
pub(crate) const fn plan_globals_write(
    viewport_changed: bool,
    mode_changed: bool,
    coalesce_combined: bool,
) -> GlobalsWritePlan {
    match (viewport_changed, mode_changed) {
        (false, false) => GlobalsWritePlan::None,
        (true, false) => GlobalsWritePlan::ViewportOnly,
        (false, true) => GlobalsWritePlan::ModeOnly,
        (true, true) if coalesce_combined => GlobalsWritePlan::Combined,
        (true, true) => GlobalsWritePlan::Separate,
    }
}

/// Maximum single skipped compact-glyph hole (in instances) bridged between adjacent dirty wide
/// sub-spans on `wasm32` (`64 * 128 B = 8 KiB`) to cut `GPUQueue.writeBuffer` WebIDL crossings.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) const WASM_WIDE_HOLE_COALESCE_MAX: usize = 64;

/// Maximum single skipped compact-glyph hole (in instances) bridged between adjacent dirty wide
/// sub-spans on native backends (`32 * 128 B = 4 KiB`) to cut fragmented staging copies.
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) const NATIVE_WIDE_HOLE_COALESCE_MAX: usize = 32;

/// Active per-target maximum compact-glyph hole bridged between adjacent dirty wide sub-spans.
#[cfg(target_arch = "wasm32")]
pub(crate) const WIDE_HOLE_COALESCE_MAX: usize = WASM_WIDE_HOLE_COALESCE_MAX;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const WIDE_HOLE_COALESCE_MAX: usize = NATIVE_WIDE_HOLE_COALESCE_MAX;

/// Maximum cumulative skipped compact-glyph slots bridged across one dirty wide span
/// (`256 * 128 B = 32 KiB`), further capped to 25% of `span.len()`.
pub(crate) const WIDE_COALESCE_MAX_SKIPPED: usize = 256;

#[cfg(test)]
pub(crate) const WASM_WIDE_COALESCE_MAX_SKIPPED: usize = WIDE_COALESCE_MAX_SKIPPED;

pub(crate) fn for_each_excluding_coalesced(
    span: std::ops::Range<usize>,
    excluded: &[std::ops::Range<u32>],
    max_hole: usize,
    mut emit: impl FnMut(std::ops::Range<usize>),
) {
    let max_total_skipped = WIDE_COALESCE_MAX_SKIPPED.min(span.len() / 4);
    let mut total_skipped = 0usize;
    let mut open: Option<std::ops::Range<usize>> = None;
    draw::compact_glyph::for_each_excluding(span, excluded, |sub| match &mut open {
        Some(prev) => {
            let hole = sub.start.saturating_sub(prev.end);
            if hole <= max_hole && total_skipped.saturating_add(hole) <= max_total_skipped {
                total_skipped += hole;
                prev.end = sub.end;
            } else {
                let finished = std::mem::replace(prev, sub);
                emit(finished);
            }
        }
        None => open = Some(sub),
    });
    if let Some(prev) = open {
        emit(prev);
    }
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
    pub fn flush_uploads(&self, encoder: &mut rune_gpu::CommandEncoder) {
        rune_staging::track_encoder(encoder);
        self.uploads
            .unsubmitted_flush
            .store(true, Ordering::Release);
        if let Some(s) = &self.uploads.staging {
            s.flush(encoder);
        }
        self.layers.descriptor_commit.track_outstanding_encoder(encoder, &self.uploads.outstanding_encoders);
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
    pub fn before_submit(&self, encoder: &mut rune_gpu::CommandEncoder) {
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
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        buffer: &rune_gpu::Buffer,
        offset: u64,
        data: &[u8],
    ) {
        let staging = self
            .uploads
            .frame_writes
            .get_or_insert_with(|| Staging::new(device, queue));
        staging.write_buffer(buffer, offset, data);
        #[cfg(not(target_arch = "wasm32"))]
        staging.record(encoder);
        #[cfg(target_arch = "wasm32")]
        let _ = encoder;
    }

    /// Uploads several instance lists back to back (one buffer, one glyph upload) and returns
    /// each list's instance range for `draw_range`. A compositor's version of `prepare`.
    pub fn prepare_lists(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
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

    pub fn instance_buffer(device: &rune_gpu::Device, capacity: usize) -> rune_gpu::Buffer {
        device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("instances"),
            size: (capacity * std::mem::size_of::<Instance>()) as u64,
            usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Uploads instances, globals and any new glyphs. They land ahead of the renderer's next draw:
    /// recorded into the encoder it draws into, which must then be submitted, or submitted ahead
    /// of a `draw_range` and of `submit`.
    /// Registers lazy render hooks on demand for direct `rune-render` callers (`prepare`,
    /// `prepare_lists`, `prepare_with_precision`, `prepare_scaled`, `draw_scaled_target_range_with`)
    /// when `instances` or pending shader slices contain those effects. Never called on `prepare_ui`.
    pub(crate) fn register_direct_prepare_hooks(&self, instances: &[Instance]) {
        let need_layers = layers::hooks::shader_effects().is_none();
        let need_bb = backdrop_blur::hooks::get().is_none();
        if need_layers || need_bb {
            let mut has_layer = false;
            let mut has_bb = false;
            for inst in instances {
                match inst.kind() {
                    Some(Kind::Layer) => has_layer = true,
                    Some(Kind::BackdropBlur) => has_bb = true,
                    _ => {}
                }
                if (!need_layers || has_layer) && (!need_bb || has_bb) {
                    break;
                }
            }
            if need_layers && (has_layer || !self.layers.blur_atlas.cohort.is_empty()) {
                layers::register_layer_effects();
            }
            if need_bb && has_bb {
                backdrop_blur::register_backdrop_blur();
            }
        }
        if !self.layers.pending_shaders.is_empty() && element_shader::hooks::get().is_none() {
            element_shader::register_element_shader_render();
        }
    }

    pub fn prepare(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        instances: &[Instance],
        viewport: (u32, u32),
    ) {
        self.register_direct_prepare_hooks(instances);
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
    /// have their own projection and keep their source precision in the shader; direct callers
    /// passing shader-backed layers must call `layers::register_layer_effects` first (or `prepare`).
    pub fn prepare_ui(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        instances: &[Instance],
        viewport: (u32, u32),
    ) {
        let bytes = self.srgb_blend
            && matches!(
                self.format,
                rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm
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
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        instances: &[Instance],
        viewport: (u32, u32),
    ) {
        let bytes = self.srgb_blend
            && matches!(
                self.format,
                rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm
            );
        let _ = self.prepare_inner(device, queue, atlas, instances, viewport, bytes, true, true);
    }

    pub fn prepare_with_precision(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
    ) -> bool {
        self.register_direct_prepare_hooks(instances);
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
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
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
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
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
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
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
        let unsubmitted_flush = self.uploads.unsubmitted_flush.swap(false, Ordering::AcqRel)
            || self.uploads.outstanding_encoders.load(Ordering::Acquire) > 0;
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
                || self.atlas_pages.len() != atlas.overflow_page_count()
                || self
                    .atlas_pages
                    .iter()
                    .enumerate()
                    .any(|(i, (t, _))| atlas.page_rows(i + 1) > t.height())
                || self.outlines_need_upload(atlas.outlines(), staging_lost));
        let mut glyph_atlas_stage = if atlas_work {
            StageGuard::enter(FrameStage::GlyphAtlas)
        } else {
            StageGuard::default()
        };
        let atlas_structural_gen_before = self.layers.atlas_structural_gen;
        let bindings_before = self.layers.binding_generation();
        let prev_atlas_clock = self.uploads.atlas_clock;
        let atlas_reset = self.uploads.atlas_resets != atlas.resets();
        if atlas_reset {
            self.uploads.atlas_resets = atlas.resets();
            self.uploads.atlas_external_rows.clear();
        }
        // Flush CPU-only masks (`COVERAGE_LCD_BGR`), or all Windfoil masks when `cpu_atlas_fills`
        // is `true`, before page uploads; retain CPU outlines whenever T2T growth copy is off.
        flush_pre_upload_fills(atlas, self.cpu_atlas_fills);
        if !self.allow_atlas_t2t_copy { atlas.ensure_cpu_outlines(); }
        let (atlas_mutated, glyph_dropped_or_replaced, atlas_changed) =
            self.adopt_windfoil_for_atlas(device, atlas);
        let pages::GlyphPageSync {
            atlas_mutated,
            atlas_overwrote,
            glyph_dropped_or_replaced,
            atlas_changed,
            existing_atlas_changed,
            pre_pages,
        } = self.sync_glyph_atlas_pages(
            device,
            &staging,
            atlas,
            staging_lost,
            retain_cpu,
            allow_lcd_frame,
            atlas_mutated,
            glyph_dropped_or_replaced,
            atlas_changed,
        );
        self.sync_atlas_used_rows(atlas);
        if !retain_cpu {
            atlas.release_cpu_pages();
        }
        if glyph_dropped_or_replaced {
            self.layers.prune_stale_glyph_bindings();
        }
        let outlines_mutated = self.upload_outlines(device, &staging, atlas);
        let fills_mutated = !self.cpu_atlas_fills
            && atlas.has_pending_fills()
            && crate::outlines::fill_atlas_hooked(self, device, queue, &staging, atlas);
        self.sync_atlas_page_epochs(atlas, &pre_pages);
        // Sample `atlas.global_clock()` strictly AFTER uploads/fills complete so real evictions
        // trip `atlas_evicted` while pure overflow-page appends keep existing glyph pages intact.
        let atlas_clock_after = atlas.global_clock();
        let atlas_evicted = atlas_clock_after != prev_atlas_clock;
        if atlas_evicted {
            self.uploads.atlas_clock = atlas_clock_after;
        }
        let atlas_rebound = atlas_reset
            || atlas_evicted
            || existing_atlas_changed
            || glyph_dropped_or_replaced
            || atlas_overwrote
            || self.layers.binding_generation() != bindings_before;
        if atlas_rebound {
            self.layers.bump_atlas_structural_gen();
        } else if atlas_mutated || atlas_changed || outlines_mutated || fills_mutated {
            self.layers.bump_atlas_content_gen();
        }
        Self::release_cpu_outlines(atlas, retain_cpu || self.retains_cpu_outlines());
        glyph_atlas_stage.end();
        let buffer_reallocated = self.instances.ensure_or_recreate(device, instances.len(), unsubmitted_flush);
        if buffer_reallocated {
            if unsubmitted_flush { self.rotate_compact_glyphs(); }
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
                atlas_structural_gen_before,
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
        let viewport_changed = self
            .uploads
            .viewport
            .swap(pack(viewport), Ordering::Relaxed)
            != pack(viewport);
        let mode_changed = self.uploads.srgb.replace(mode) != Some(mode);
        let globals_plan =
            plan_globals_write(viewport_changed, mode_changed, cfg!(target_arch = "wasm32"));
        if globals_plan != GlobalsWritePlan::None {
            const _: () = {
                assert!(std::mem::size_of::<Globals>() == 32);
                assert!(std::mem::offset_of!(Globals, viewport) == 0);
                assert!(std::mem::offset_of!(Globals, pad) == 8);
                assert!(std::mem::offset_of!(Globals, flags) == 16);
            };
            let vp = [viewport.0 as f32, viewport.1 as f32];
            let build_tail = || -> [f32; 6] {
                #[cfg(any(test, feature = "test-hooks"))]
                let plain_enabled = !self.uploads.disable_plain_image_view
                    && crate::pipelines::descriptors::supports_plain_image_view(device);
                #[cfg(not(any(test, feature = "test-hooks")))]
                let plain_enabled =
                    crate::pipelines::descriptors::supports_plain_image_view(device);
                [
                    plain_enabled as u8 as f32,
                    0.0,
                    self.srgb_blend as u8 as f32,
                    byte_source as u8 as f32,
                    self.fade_stops[0],
                    self.fade_stops[1],
                ]
            };
            match globals_plan {
                GlobalsWritePlan::None => {}
                GlobalsWritePlan::ViewportOnly => {
                    staging.write_buffer(
                        &self.globals,
                        std::mem::offset_of!(Globals, viewport) as u64,
                        bytemuck::cast_slice(&vp),
                    );
                    #[cfg(any(test, feature = "test-hooks"))]
                    {
                        self.uploads.globals_writes += 1;
                    }
                }
                GlobalsWritePlan::ModeOnly => {
                    let tail = build_tail();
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
                GlobalsWritePlan::Combined => {
                    let tail = build_tail();
                    let all: [f32; 8] =
                        [vp[0], vp[1], tail[0], tail[1], tail[2], tail[3], tail[4], tail[5]];
                    staging.write_buffer(&self.globals, 0, bytemuck::cast_slice(&all));
                    #[cfg(any(test, feature = "test-hooks"))]
                    {
                        self.uploads.globals_writes += 1;
                    }
                }
                GlobalsWritePlan::Separate => {
                    let tail = build_tail();
                    staging.write_buffer(
                        &self.globals,
                        std::mem::offset_of!(Globals, viewport) as u64,
                        bytemuck::cast_slice(&vp),
                    );
                    staging.write_buffer(
                        &self.globals,
                        std::mem::offset_of!(Globals, pad) as u64,
                        bytemuck::cast_slice(&tail),
                    );
                    #[cfg(any(test, feature = "test-hooks"))]
                    {
                        self.uploads.globals_writes += 2;
                    }
                }
            }
        }
        self.count = instances.len() as u32;
        self.ground = draw::ground::ground_of(instances.first(), viewport, self.srgb_blend);
        {
            let _occlude = StageGuard::enter(FrameStage::Occlude);
            let was_batched = self.uploads.batched;
            if !was_batched {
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
            if self.uploads.shadow_instances().is_some() {
                if self.uploads.run_bounds_valid || !self.uploads.run_bounds.is_empty() {
                    self.uploads.invalidate_run_bounds();
                }
            } else if !was_batched
                || write_out.uploaded_any
                || !self.uploads.run_bounds_valid_for(instances.len())
            {
                draw::runs::build_run_bounds(&self.kinds, instances, &mut self.uploads.run_bounds);
                self.uploads.run_bounds_len = instances.len();
                self.uploads.run_bounds_valid = true;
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
        }
        {
            let _layers = StageGuard::enter(FrameStage::Layers);
            self.prepare_frame_layers(
                device,
                queue,
                instances,
                viewport,
                &staging,
                atlas,
                write_out.layers_touched,
                write_out.same_layer_structure,
                write_out.first_changed,
                atlas_changed,
                bindings_before,
            );
            let cull_root_blurs = is_ui && !self.layer_has_shader(None) && self.layer_blend(None) != Blend::PlusLighter;
            // Harvest any in-flight `BACKDROP_BLUR` worker (including its `BackdropBlit` publish)
            // before `prepare_backdrops` constructs `BackdropBlit` synchronously.
            if self.backdrop_blur.is_none() && self.has_active_backdrop_blur(viewport, cull_root_blurs) {
                let layer_fmt = self.layer_format();
                if let Some(warmed) = self.harvest_warmed_backdrop_blur()
                    && warmed.format == layer_fmt
                {
                    self.backdrop_blur = backdrop_blur::hooks::from_warmed(device, warmed);
                }
            }
            self.prepare_backdrops(device, viewport, cull_root_blurs);
            // Requires `prepare_surfaces` to have run before `prepare` so native-surface draw boundaries are current.
            self.prepare_backdrop_blur(device, queue, instances, viewport, byte_source, unsubmitted_flush, cull_root_blurs);
            self.prepare_effect_backdrops(instances, viewport);
        }
        self.finalize_shadow_prefix_stamp(write_out.installed_proof, viewport, mode);
        if self.first_frame_submitted.load(Ordering::Acquire) {
            self.warm_effects(device);
        }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
        write_out.matched_ui
    }
}
