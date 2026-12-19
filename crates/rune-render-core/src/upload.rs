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
mod spatial;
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
#[doc(hidden)]
pub use compressed::{BlockGpuTexture, BlockImageState};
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
pub(crate) use spatial::SpatialUploadState;
pub(crate) use state::UPLOADS_GAUGE;
pub use state::Uploads;
pub(crate) use write::{ZERO_PROJECTION, globals_fallback_offset};

#[cfg(test)]
mod prefix_tests;
#[cfg(test)]
mod run_bounds_tests;
#[cfg(test)]
mod streaming_tests;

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

/// Keeps `uploads.run_bounds` synchronized with `(kinds, instances)` across both `Baseline::Shadow`
/// and `Baseline::Hashes` so draw-time hoisting reads compact `24 B` precomputed boxes instead of
/// rescanning `128 B` shadow `Instance` slices per draw run. Reuses the unchanged `[0..fc)` prefix
/// when `uploads.run_bounds` was valid and `first_changed` bounds the earliest differing slot.
pub(crate) fn sync_run_bounds(
    uploads: &mut Uploads,
    kinds: &[draw::RunKind],
    instances: &[Instance],
    was_batched: bool,
    uploaded_any: bool,
    first_changed: Option<usize>,
) {
    let n = kinds.len().min(instances.len());
    if !was_batched || uploaded_any || !uploads.run_bounds_valid_for(instances.len()) {
        if was_batched && uploads.run_bounds_trivial && uploads.run_bounds_len == n {
            return;
        }
        if (!was_batched || !uploads.run_bounds_valid)
            && !draw::runs::hoist::has_multiple_hoist_runs(&kinds[..n])
        {
            uploads.run_bounds.clear();
            uploads.run_bounds_len = n;
            uploads.run_bounds_valid = false;
            uploads.run_bounds_trivial = true;
            return;
        }
        if uploads.run_bounds_valid
            && let Some(fc) = first_changed
        {
            draw::runs::hoist::build_run_bounds_from(
                kinds,
                instances,
                fc,
                uploads.run_bounds_len,
                &mut uploads.run_bounds,
            );
        } else {
            draw::runs::build_run_bounds(kinds, instances, &mut uploads.run_bounds);
        }
        uploads.run_bounds_len = instances.len();
        uploads.run_bounds_valid = true;
        uploads.run_bounds_trivial = false;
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
        let mut flushed_fallback = false;
        if let Some(s) = &self.uploads.staging {
            flushed_fallback = self.uploads.take_staged_globals_fallback();
            s.flush(encoder);
        }
        if flushed_fallback {
            let seq = self.layers.encode_tracker.alloc_seq();
            self.uploads.globals_fallback_sync.on_record(seq);
            self.layers.encode_tracker.record_encoder_one(
                encoder,
                std::sync::Arc::clone(&self.uploads.globals_fallback_sync),
                seq,
            );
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

    /// Submits any staged atlas fills (and the staging writes preceding them) on a dedicated
    /// encoder, claiming any staged globals fallback write before calling [`Self::submit_fills_raw`]
    /// so `flush_uploads` still copies the staged bytes into the encoder without recording an
    /// unconfirmed `EncodeTracker` token for the immediately submitted encoder.
    ///
    /// Restores `unsubmitted_flush` to its prior value on return and on unwind (callers such as
    /// [`Self::submit_uploads`] then clear it to `false`), and resets claimed globals fallback
    /// tracking if submission unwinds. Returns `true` when pending fills were present.
    pub(crate) fn submit_pending_fills_synchronized(&self) -> bool {
        struct FillSubmitGuard<'a> {
            uploads: &'a Uploads,
            prev_unsubmitted: bool,
            claimed_fallback: bool,
            committed: bool,
        }
        impl Drop for FillSubmitGuard<'_> {
            fn drop(&mut self) {
                if self.committed {
                    if self.claimed_fallback {
                        self.uploads.confirm_flushed_fills_globals_fallback();
                    }
                } else if self.claimed_fallback {
                    self.uploads.reset_globals_fallback();
                }
                self.uploads
                    .unsubmitted_flush
                    .store(self.prev_unsubmitted, Ordering::Release);
            }
        }
        let Some((device, queue)) = self.pending_fill_handles() else {
            return false;
        };
        let prev_unsubmitted = self.uploads.unsubmitted_flush.load(Ordering::Acquire);
        let claimed_fallback =
            self.uploads.staging.is_some() && self.uploads.take_staged_globals_fallback();
        let mut guard = FillSubmitGuard {
            uploads: &self.uploads,
            prev_unsubmitted,
            claimed_fallback,
            committed: false,
        };
        self.submit_fills_raw(&device, &queue);
        guard.committed = true;
        true
    }

    /// Submits pending uploads (and atlas fills) ahead of commands already recorded.
    pub fn submit_uploads(&self) {
        if self.submit_pending_fills_synchronized() {
            self.uploads
                .unsubmitted_flush
                .store(false, Ordering::Release);
            return;
        }
        if let Some(s) = &self.uploads.staging {
            s.submit();
            self.uploads.confirm_staged_globals_fallback();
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
        self.clear_damage_verified_prefix();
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
            size: (capacity as u64).saturating_mul(std::mem::size_of::<Instance>() as u64),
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
        let need_layers = !layers_core::fx_hooks::layer_shader_effects_active();
        let need_bb = !layers_core::fx_hooks::backdrop_blur_active();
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
            self.apply_direct_prepare_hooks(need_layers, need_bb, has_layer, has_bb);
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
        // Preserve UI baseline when a Compositor::partial_frames() passes the exact expected UI slice.
        let _ = self.prepare_inner(
            device, queue, atlas, instances, viewport, false, false, false, true,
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
            device, queue, atlas, instances, viewport, bytes, true, false, false,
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
        let _ =
            self.prepare_inner(device, queue, atlas, instances, viewport, bytes, true, true, false);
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
        self.prepare_inner(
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
    pub fn prepare_inner_for_pose_arm(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        instances: &[Instance],
        viewport: (u32, u32),
        byte_source: bool,
    ) -> bool {
        // FlatCore rejects pose arming so wide-only pose passes never bypass compact glyph filtering.
        if matches!(self.uber, variant::Uber::FlatCore) {
            self.disarm_pose();
            return false;
        }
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
            false,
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
        register_hooks: bool,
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
            register_hooks,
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
        register_hooks: bool,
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
        let _ = self.submit_pending_fills_synchronized();
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        #[cfg(target_arch = "wasm32")]
        let host_lost = false;
        let staging = self.uploads.staging(device, queue);
        let staging_lost = staging.lost() != self.uploads.lost.0;
        if staging_lost {
            self.uploads.lost.0 = staging.lost();
            self.clear_damage_verified_prefix();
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
            self.clear_damage_verified_prefix();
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
            .is_some_and(|(_, has_patched, expected)| *expected == id && *has_patched)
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
            !arming_pose || matches!(self.uber, variant::Uber::FlatCore),
        );
        #[cfg(not(target_arch = "wasm32"))]
        self.sync_damage_loop_units_after_prepare(self.uploads.patched);
        // Geometry uploads must preserve a presentation timestamp already latched this frame.
        self.write_globals_if_needed(device, &staging, viewport, mode, byte_source);
        self.flush_spatial_if_needed(&staging);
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
            let rb_cap_before = self.uploads.run_bounds.capacity();
            sync_run_bounds(
                &mut self.uploads,
                &self.kinds,
                instances,
                was_batched,
                write_out.uploaded_any,
                write_out.first_changed,
            );
            let occ_before = self.uploads.occlusion.heap_bytes();
            #[cfg(feature = "media")]
            self.uploads
                .occlusion
                .ensure(instances, self.surfaces.as_deref());
            #[cfg(not(feature = "media"))]
            self.uploads.occlusion.ensure(instances);
            if self.uploads.occlusion.heap_bytes() != occ_before
                || self.uploads.run_bounds.capacity() != rb_cap_before
            {
                self.uploads.sync_gauge();
            }
        }
        {
            let _layers = StageGuard::enter(FrameStage::Layers);
            if register_hooks {
                self.register_direct_prepare_hooks_from_frame(write_out.frame_flags);
            }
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
                (layers_core::fx_hooks::renderer_hooks().try_install_warmed_backdrop_blur)(
                    self, device, layer_fmt,
                );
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
