//! Phase 1 16-byte GPU pose-only retained scroll draw path on [`Renderer`].
//!
//! When a window has no armed retained layer, `Renderer::pose` stays `None` (0 GPU buffers,
//! 0 bind groups, 0 extra binds). On an arming commit, `[prefix, raw_retained_instances, suffix]`
//! is uploaded once into `Renderer::instances` (preserving exact un-promoted image filtering for
//! fractional-DPI translation) and one 16-byte `vec4(-dx_px, -dy_px, 0.0, 0.0)` uniform buffer
//! plus per-page pose bind groups (only for atlas/image pages referenced by the retained range)
//! are allocated and charged to [`super::residency::ResourceOwner::InstanceBuffers`].
//!
//! Subsequent `PoseOnly` wheel frames bypass `prepare_ui`, `write_instances`, rebatching, and
//! offscreen layer encoding (`view_rebuilds == 0`, `layer_reencodes == 0`,
//! `child_instance_uploads == 0`), recording only the 16-byte projection uniform write via
//! [`Renderer::write_buffer`] before the render pass and clipping the retained range with a
//! fixed integer device-space hardware scissor.


#![forbid(unsafe_code)]

use std::sync::atomic::Ordering;

mod binds;
mod blur;
#[doc(hidden)]
pub use blur::{
    backdrop_blur_visible_in_pass, slices_have_clipped_backdrop_blur,
    slices_missing_backdrop_filters,
};
mod chrome;
mod encode;
#[cfg(not(target_arch = "wasm32"))]
mod lease;
mod types;

#[cfg(not(target_arch = "wasm32"))]
pub use lease::PoseLeaseEncoder;

use rune_present::{
    LayerContentKey, POSE_MAX_FADE_QUADS, PosePlan, PoseSubmit, RetainedLayerId,
};
use rune_paint::atlas::GlyphAtlas;

pub use types::{ArmedGpuLayout, ArmedPoseDraw, PoseArmInput, PoseGpuState, StagedPoseOp};

use super::residency::OwnerResidency;
use super::upload::image_fast;
use super::{Instance, Kind, LAYER_SCROLL_FADE_BLUR_PARAM, Renderer};

/// Returns `true` if any slice contains a pose-incompatible `Kind::Effect`, a `Kind::BackdropBlur`
/// inside `retained` or nested inside an isolated `Kind::Layer`, unbalanced layer markers, or a
/// scroll-fade-blur `Kind::Layer` marker (checked before clearing side tables or uploading).
///
/// Root-pass `Kind::BackdropBlur` markers in `prefix` / `suffix` are permitted here and checked
/// for expanded-reach disjointness against `plan.scissor_px` and cached-pyramid readiness below.
#[doc(hidden)]
pub fn slices_have_pose_incompatible_markers(
    prefix: &[Instance],
    retained: &[Instance],
    suffix: &[Instance],
) -> bool {
    let chrome_bad = |slice: &[Instance]| {
        let mut depth = 0usize;
        for inst in slice {
            match inst.kind() {
                Some(Kind::Effect) => return true,
                Some(Kind::BackdropBlur) if depth > 0 => return true,
                Some(Kind::Layer) if inst.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM => return true,
                Some(Kind::Layer) => depth += 1,
                Some(Kind::LayerEnd) => match depth.checked_sub(1) {
                    Some(d) => depth = d,
                    None => return true,
                },
                _ => {}
            }
        }
        depth != 0
    };
    chrome_bad(prefix)
        || retained.iter().any(|inst| {
            matches!(
                inst.kind(),
                Some(Kind::Effect | Kind::BackdropBlur | Kind::Layer | Kind::LayerEnd)
            )
        })
        || chrome_bad(suffix)
}

#[inline]
pub(super) fn rects_disjoint_f32(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().all(|v| v.is_finite())
        && b.iter().all(|v| v.is_finite())
        && (a[2] <= b[0] || a[0] >= b[2] || a[3] <= b[1] || a[1] >= b[3])
}

#[inline]
pub(super) fn scissor_to_edges(scissor_px: [u32; 4]) -> [f32; 4] {
    [
        scissor_px[0] as f32,
        scissor_px[1] as f32,
        scissor_px[0].saturating_add(scissor_px[2]) as f32,
        scissor_px[1].saturating_add(scissor_px[3]) as f32,
    ]
}

/// Returns `true` if any `Kind::BackdropBlur` in `prefix` or `suffix` has non-finite geometry or
/// an expanded blur reach intersecting `scissor_px`.
pub(super) fn slices_have_overlapping_backdrop_blur(
    prefix: &[Instance],
    suffix: &[Instance],
    scissor_px: [u32; 4],
) -> bool {
    let scissor = scissor_to_edges(scissor_px);
    prefix.iter().chain(suffix).any(|inst| {
        inst.kind() == Some(Kind::BackdropBlur)
            && rune_paint::backdrop_math::blur_source_reach(inst)
                .is_none_or(|reach| !rects_disjoint_f32(reach, scissor))
    })
}


impl Renderer {
    /// Returns `(atlas_epoch, binding_epoch)` validated before admitting a `PoseOnly` GPU draw.
    #[inline]
    pub fn pose_epochs(&self) -> (u64, u64) {
        (
            self.layers.atlas_content_gen,
            self.layers.binding_generation(),
        )
    }

    /// Hash of `image_structural_gen` plus per-page `image_bind_version(page)` for every image
    /// page referenced by the currently armed `PoseGpuState::image_binds`. Advances whenever any
    /// armed page texture is recreated, replaced, unbound, or rotated in `page_rings`, while
    /// staying unchanged across in-place disjoint shelf writes and unrelated offscreen page appends.
    #[inline]
    pub fn armed_pose_image_binding_hash(&self) -> u64 {
        if !rune_core::render_used::retained_layer_used() {
            return 0;
        }
        self.armed_pose_image_binding_hash_cold()
    }

    #[cold]
    #[inline(never)]
    fn armed_pose_image_binding_hash_cold(&self) -> u64 {
        let Some(pose) = self.pose.as_deref() else {
            return 0;
        };
        let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ self.layers.image_structural_gen;
        for (page, bind) in pose.image_binds.iter().enumerate() {
            if bind.is_some() {
                let ver = self.layers.page_bindings.image_bind_version(page);
                h = ((h ^ (page as u64)).wrapping_mul(0x0000_0100_0000_01b3) ^ ver)
                    .wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        h
    }

    /// Charges the lazily allocated 16-byte pose projection uniform buffer (when present) to the
    /// R3 residency ledger under `ResourceOwner::InstanceBuffers`.
    #[inline]
    pub fn add_pose_residency(&self, ib: &mut OwnerResidency) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        if let Some(pose) = &self.pose {
            let bytes = pose.buffer_bytes();
            let used = if pose.is_armed() { bytes } else { 0 };
            ib.add_evictable(bytes, used, 1);
        }
    }

    /// Drops armed GPU pose buffers and bind groups on rest, active trim, park, atlas/image
    /// rebind, format switch, or fallback to standard `prepare_ui`.
    #[inline]
    pub fn disarm_pose(&mut self) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        self.disarm_pose_cold();
    }

    #[cold]
    #[inline(never)]
    fn disarm_pose_cold(&mut self) {
        if let Some(pose) = self.pose.take()
            && pose.armed.is_some()
        {
            // Armed GPU buffer held un-outer-clipped retained instances; force the next standard
            // `prepare_ui` to reconcile cleanly against the full-frame instance stream.
            self.forget_instances();
        }
    }

    /// Clears any unconsumed one-shot staged pose op without dropping an already-armed layout.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn clear_staged_pose(&mut self) {
        if !rune_core::render_used::retained_layer_used() {
            return;
        }
        if let Some(pose) = self.pose.as_deref_mut() {
            pose.staged = None;
            pose.last_submit = None;
        }
    }

    /// Stages a one-shot [`StagedPoseOp`] for the immediately following `draw_ui` / `Frame::draw_ui`.
    ///
    /// Standalone producer entrypoint: latches `RETAINED_LAYER` so direct `rune-render` callers
    /// can stage pose ops without going through `El::retained_layer`. Internal frame-loop callers
    /// in `rune` use [`Self::stage_pose_op_if_latched`] so unused pose code stays dead-strippable.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn stage_pose_op(&mut self, device: &rune_gpu::Device, op: StagedPoseOp) {
        rune_core::render_used::mark_retained_layer();
        self.stage_pose_op_cold(device, op);
    }

    /// Non-latching counterpart to [`Self::stage_pose_op`] for internal `rune` frame-loop callers
    /// already running under an active `RETAINED_LAYER` latch.
    #[doc(hidden)]
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn stage_pose_op_if_latched(&mut self, device: &rune_gpu::Device, op: StagedPoseOp) {
        if !rune_core::render_used::retained_layer_used() {
            debug_assert!(
                false,
                "Renderer::stage_pose_op_if_latched called without mark_retained_layer()"
            );
            return;
        }
        self.stage_pose_op_cold(device, op);
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn stage_pose_op_cold(&mut self, device: &rune_gpu::Device, op: StagedPoseOp) {
        let pose = self.ensure_pose_state(device);
        pose.last_submit = None;
        pose.staged = Some(op);
    }

    /// Consumes the staged one-shot [`StagedPoseOp`], if any.
    #[inline]
    pub fn take_staged_pose_op(&mut self) -> Option<StagedPoseOp> {
        if !rune_core::render_used::retained_layer_used() {
            return None;
        }
        self.pose.as_deref_mut().and_then(|p| p.staged.take())
    }

    /// Returns `true` when this renderer already holds an armed GPU layout for the given
    /// `(layer_id, content_key, base_stream_rev, viewport)` and current atlas/binding epochs.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn is_armed_for(
        &self,
        layer_id: RetainedLayerId,
        content_key: LayerContentKey,
        base_stream_rev: u64,
        viewport: (u32, u32),
    ) -> bool {
        if !rune_core::render_used::retained_layer_used() {
            return false;
        }
        self.is_armed_for_cold(layer_id, content_key, base_stream_rev, viewport)
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn is_armed_for_cold(
        &self,
        layer_id: RetainedLayerId,
        content_key: LayerContentKey,
        base_stream_rev: u64,
        viewport: (u32, u32),
    ) -> bool {
        let Some(armed) = self.pose.as_deref().and_then(|p| p.armed) else {
            return false;
        };
        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        armed.layer_id == layer_id
            && armed.content_key == content_key
            && armed.base_stream_rev == base_stream_rev
            && armed.viewport == viewport
            && armed.format == self.format
            && armed.srgb_blend == self.srgb_blend
            && armed.atlas_epoch == atlas_epoch
            && armed.binding_epoch == binding_epoch
    }

    /// Returns `true` when this renderer holds an armed GPU layout matching `plan` and has no
    /// active isolated layers, effects, backdrop blurs, or native surfaces requiring full draw.
    #[inline]
    pub fn can_execute_pose_plan(&self, plan: &PosePlan) -> bool {
        if !rune_core::render_used::retained_layer_used() {
            return false;
        }
        self.can_execute_pose_plan_cold(plan)
    }

    pub(super) fn pose_effects_ready(
        &self,
        retained_start: u32,
        retained_end: u32,
        scissor_px: Option<[u32; 4]>,
        chrome_quads: Option<&[rune_present::PoseChromeQuad]>,
        require_cached: bool,
    ) -> bool {
        let scissor = scissor_px.map(scissor_to_edges);
        let mut any_blur = false;
        for &(at, ref inst) in &self.effects {
            if inst.kind() != Some(Kind::BackdropBlur)
                || (at >= retained_start && at < retained_end)
                || !self.effect_target(at).is_some_and(|(target, _)| target.is_none())
            {
                return false;
            }
            if scissor.is_some() || chrome_quads.is_some() {
                let Some(reach) = rune_paint::backdrop_math::blur_source_reach(inst) else {
                    return false;
                };
                if let Some(sc) = scissor
                    && !rects_disjoint_f32(reach, sc)
                {
                    return false;
                }
                if let Some(quads) = chrome_quads {
                    for cq in quads {
                        if cq.slot >= at {
                            continue;
                        }
                        let r = cq.instance.rect;
                        if !rects_disjoint_f32(reach, [r[0], r[1], r[0] + r[2], r[1] + r[3]]) {
                            return false;
                        }
                    }
                }
            }
            let vp = [self.layers.viewport.0, self.layers.viewport.1];
            if rune_paint::backdrop_math::plan_region(inst, self.layers.viewport).is_none()
                || !self.has_backdrop_blur_at(at)
                || !backdrop_blur_visible_in_pass(inst, [0.0, 0.0], vp)
            {
                return false;
            }
            any_blur = true;
        }
        if !any_blur {
            return !self.has_backdrop_blur();
        }
        if !self.has_backdrop_blur() || !self.is_backdrop_blur_single_batch() {
            return false;
        }
        if require_cached {
            let Some(epoch) = self.backdrop_blur_pyramid_epoch() else {
                return false;
            };
            for &(at, _) in &self.effects {
                if self.has_backdrop_blur_at(at)
                    && !self.has_cached_backdrop_blur(at, self.format, epoch)
                {
                    return false;
                }
            }
        }
        true
    }

    #[cold]
    #[inline(never)]
    fn can_execute_pose_plan_cold(&self, plan: &PosePlan) -> bool {
        self.can_execute_pose_plan_inner(plan, false)
    }

    pub(super) fn can_execute_pose_plan_inner(&self, plan: &PosePlan, allow_encode_blur: bool) -> bool {
        let Some(pose) = self.pose.as_deref() else {
            return false;
        };
        let Some(armed) = pose.armed else {
            return false;
        };
        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        let [tw, th] = self.target_frame(None).1;
        let targets_ready = pose.targets_encoded || (allow_encode_blur && self.has_backdrop_blur());
        let fade_end = plan.fade_end();
        targets_ready
            && armed.layer_id == plan.layer_id
            && armed.content_key == plan.content_key
            && armed.prefix_end == plan.prefix_end
            && armed.retained_start == plan.retained_start
            && armed.retained_end == plan.retained_end
            && armed.fade_count == plan.fade_count
            && armed.total_instances == plan.total_instances
            && self.count == plan.total_instances
            && armed.viewport == (tw, th)
            && armed.format == self.format
            && armed.srgb_blend == self.srgb_blend
            && armed.atlas_epoch == atlas_epoch
            && armed.binding_epoch == binding_epoch
            && plan.has_valid_fade_quads()
            && self
                .layers
                .plan_disjoint_from_pose_range(plan.retained_start as usize, fade_end as usize)
            && self
                .layers
                .has_ready_pose_targets(self.format, self.count, true)
            && !self.layers.has_pending_cache_renders()
            && self.layers.chrome_quads_outside_isolated_layers(plan)
            && self.pose_effects_ready(
                plan.retained_start,
                fade_end,
                Some(plan.scissor_px),
                Some(plan.chrome_quads()),
                !allow_encode_blur,
            )
            && !self.has_active_surfaces()
            && plan.has_valid_stationary_spans()
            && chrome::validate_live_fade_quads(plan, &self.kinds)
            && chrome::validate_live_chrome_quads(plan, &self.kinds)
    }

    /// Preflights whether this renderer has a live armed GPU layout for `(layer_id, content_key, viewport)`
    /// with pose-disjoint stationary layers (when present) and zero active effects, backdrop blurs,
    /// or native surfaces before stepping runtime pose.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn can_preflight_pose(
        &self,
        layer_id: RetainedLayerId,
        content_key: LayerContentKey,
        viewport: (u32, u32),
    ) -> bool {
        if !rune_core::render_used::retained_layer_used() {
            return false;
        }
        self.can_preflight_pose_cold(layer_id, content_key, viewport)
    }

    #[cold]
    #[inline(never)]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn can_preflight_pose_cold(
        &self,
        layer_id: RetainedLayerId,
        content_key: LayerContentKey,
        viewport: (u32, u32),
    ) -> bool {
        let Some(pose) = self.pose.as_deref() else {
            return false;
        };
        let Some(armed) = pose.armed else {
            return false;
        };
        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        let [tw, th] = self.target_frame(None).1;
        let pose_end = armed.retained_end.saturating_add(u32::from(armed.fade_count));
        pose.targets_encoded
            && armed.layer_id == layer_id
            && armed.content_key == content_key
            && armed.total_instances == self.count
            && armed.viewport == viewport
            && armed.viewport == (tw, th)
            && armed.format == self.format
            && armed.srgb_blend == self.srgb_blend
            && armed.atlas_epoch == atlas_epoch
            && armed.binding_epoch == binding_epoch
            && self
                .layers
                .plan_disjoint_from_pose_range(armed.retained_start as usize, pose_end as usize)
            && self
                .layers
                .has_ready_pose_targets(self.format, self.count, true)
            && !self.layers.has_pending_cache_renders()
            && self.pose_effects_ready(armed.retained_start, pose_end, None, None, true)
            && !self.has_active_surfaces()
    }

    /// Uploads `[prefix, raw_retained_instances, suffix]` once into `self.instances`, batches once,
    /// binds pose projection groups only for pages referenced in the retained range, and arms
    /// [`PoseGpuState`] for subsequent 16-byte `PoseOnly` frames.
    #[allow(clippy::too_many_arguments)]
    pub fn arm_pose_ui(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        prefix: &[Instance],
        retained: &[Instance],
        suffix: &[Instance],
        viewport: (u32, u32),
        plan: PosePlan,
    ) -> bool {
        // FlatCore has no wide uber shader; reject pose arming so glyphs never draw as solid rects.
        if matches!(self.uber, crate::variant::Uber::FlatCore) {
            self.disarm_pose();
            return false;
        }
        // Direct caller entrypoint (unreachable in standard `rune` builds unless invoked
        // explicitly); internal `arm_and_draw_pose_cold` calls `arm_pose_ui_inner` behind the latch.
        rune_core::render_used::mark_retained_layer();
        self.register_direct_prepare_hooks(prefix);
        self.register_direct_prepare_hooks(retained);
        self.register_direct_prepare_hooks(suffix);
        self.arm_pose_ui_inner(device, queue, atlas, prefix, retained, suffix, viewport, plan)
    }

    #[allow(clippy::too_many_arguments)]
    #[cold]
    #[inline(never)]
    fn arm_pose_ui_inner(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        prefix: &[Instance],
        retained: &[Instance],
        suffix: &[Instance],
        viewport: (u32, u32),
        plan: PosePlan,
    ) -> bool {
        let fade_quads = plan.fade_quads();
        let expected_total = prefix
            .len()
            .saturating_add(retained.len())
            .saturating_add(usize::from(plan.fade_count))
            .saturating_add(suffix.len());
        if expected_total != plan.total_instances as usize
            || prefix.len() != plan.prefix_end as usize
            || plan.retained_start != plan.prefix_end
            || plan.retained_end as usize != prefix.len().saturating_add(retained.len())
            || !plan.has_valid_fade_quads()
            || !chrome::validate_fade_quad_instances(fade_quads)
            || matches!(self.uber, crate::variant::Uber::FlatCore)
            || self.has_active_surfaces()
            || slices_have_pose_incompatible_markers(prefix, retained, suffix)
            || slices_have_overlapping_backdrop_blur(prefix, suffix, plan.scissor_px)
            || slices_missing_backdrop_filters(
                prefix,
                retained,
                suffix,
                &self.layers.pending_backdrop_filters,
            )
            || slices_have_clipped_backdrop_blur(prefix, suffix, [viewport.0, viewport.1])
            || !plan.has_valid_stationary_spans()
        {
            self.disarm_pose();
            return false;
        }

        let mut all = std::mem::take(&mut self.uploads.lists);
        all.clear();
        all.reserve(expected_total);
        all.extend_from_slice(prefix);
        all.extend_from_slice(retained);
        all.extend_from_slice(fade_quads);
        all.extend_from_slice(suffix);

        let Some(chrome_resident) = chrome::validate_arm_chrome_quads(&plan, &all) else {
            all.clear();
            self.uploads.lists = all;
            self.disarm_pose();
            return false;
        };

        let byte_source = self.srgb_blend
            && matches!(
                self.format,
                rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm
            );
        self.uploads.next = None;
        self.forget_instances();
        let _ = self.prepare_inner_for_pose_arm(device, queue, atlas, &all, viewport, byte_source);
        all.clear();
        self.uploads.lists = all;
        self.uploads.occlusion.invalidate();
        self.uploads.invalidate_run_bounds();

        let fade_end = plan.fade_end();
        if !self
            .layers
            .plan_disjoint_from_pose_range(plan.retained_start as usize, fade_end as usize)
            || !self
                .layers
                .has_ready_pose_targets(self.format, self.count, false)
            || !self.layers.chrome_quads_outside_isolated_layers(&plan)
            || !self.pose_effects_ready(
                plan.retained_start,
                fade_end,
                Some(plan.scissor_px),
                Some(plan.chrome_quads()),
                false,
            )
            || self.has_active_surfaces()
        {
            self.disarm_pose();
            self.forget_instances();
            self.uploads.next_prefix = None;
            return false;
        }

        // Preserve exact bilinear filtering on retained `Kind::Image` records under fractional-DPI
        // pose translation by restoring un-promoted raw retained instances when any image inside
        // the retained slice was promoted to `IMAGE_FLAG_NEAREST`.
        if retained.iter().any(image_fast::is_promotable_unit_image) {
            let staging = self.uploads.staging(device, queue);
            let byte_offset =
                (plan.retained_start as usize * std::mem::size_of::<Instance>()) as u64;
            staging.write_buffer(
                self.instances.buffer(),
                byte_offset,
                bytemuck::cast_slice(retained),
            );
        }
        self.uploads.invalidate_ui_baseline();
        self.uploads.sync_gauge();

        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        let format = self.format;
        let srgb_blend = self.srgb_blend;
        let blurs_ready = !self.has_backdrop_blur()
            || self.pose_effects_ready(
                plan.retained_start,
                fade_end,
                Some(plan.scissor_px),
                Some(plan.chrome_quads()),
                true,
            );
        let targets_encoded = self.layers.plan_is_empty() && blurs_ready;
        self.rebuild_pose_binds_for_range(device, plan.retained_start..plan.retained_end);
        let mut fade_resident = [None; POSE_MAX_FADE_QUADS];
        for (dst, &inst) in fade_resident.iter_mut().zip(plan.fade_quads()) {
            *dst = Some(inst);
        }
        let pose = self.ensure_pose_state(device);
        pose.chrome_resident = chrome_resident;
        pose.fade_resident = fade_resident;
        pose.targets_encoded = targets_encoded;
        pose.armed = Some(ArmedGpuLayout {
            layer_id: plan.layer_id,
            content_key: plan.content_key,
            prefix_end: plan.prefix_end,
            retained_start: plan.retained_start,
            retained_end: plan.retained_end,
            fade_count: plan.fade_count,
            total_instances: plan.total_instances,
            viewport,
            format,
            srgb_blend,
            atlas_epoch,
            binding_epoch,
            base_stream_rev: 0,
        });
        true
    }

    /// Cumulative number of offscreen layer render passes encoded by this renderer.
    #[inline]
    pub fn layer_encode_passes(&self) -> u64 {
        self.layer_encode_passes.load(Ordering::Relaxed)
    }

    /// Returns `true` when this renderer currently holds an armed GPU pose layout.
    #[inline]
    pub fn is_pose_armed(&self) -> bool {
        rune_core::render_used::retained_layer_used()
            && self.pose.as_deref().is_some_and(PoseGpuState::is_armed)
    }

    /// Total 16-byte GPU pose projection uniform writes recorded by this renderer.
    #[inline]
    pub fn pose_16b_writes(&self) -> u64 {
        if !rune_core::render_used::retained_layer_used() {
            return 0;
        }
        self.pose.as_deref().map_or(0, |p| p.pose_16b_writes)
    }

    /// Total changed 128-byte scroll-chrome quad writes recorded by this renderer during pose draws.
    #[inline]
    pub fn pose_chrome_quad_writes(&self) -> u64 {
        if !rune_core::render_used::retained_layer_used() {
            return 0;
        }
        self.pose
            .as_deref()
            .map_or(0, |p| p.pose_chrome_quad_writes)
    }

    /// Total scroll-chrome payload bytes written by this renderer during pose draws.
    #[inline]
    pub fn pose_chrome_bytes(&self) -> u64 {
        if !rune_core::render_used::retained_layer_used() {
            return 0;
        }
        self.pose.as_deref().map_or(0, |p| p.pose_chrome_bytes)
    }

    /// Payload summary of the most recently completed pose draw on this renderer.
    #[inline]
    pub fn last_pose_submit(&self) -> Option<PoseSubmit> {
        if !rune_core::render_used::retained_layer_used() {
            return None;
        }
        self.pose.as_deref().and_then(|p| p.last_submit)
    }

    /// Consumes and clears the most recent pose draw summary so subsequent frames never read stale stats.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn take_last_pose_submit(&mut self) -> Option<PoseSubmit> {
        if !rune_core::render_used::retained_layer_used() {
            return None;
        }
        self.pose.as_deref_mut().and_then(|p| p.last_submit.take())
    }

    /// Total pose-only frames drawn by this renderer.
    #[inline]
    pub fn pose_draws(&self) -> u64 {
        if !rune_core::render_used::retained_layer_used() {
            return 0;
        }
        self.pose.as_deref().map_or(0, |p| p.pose_draws)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn upload_staging_stats(&self) -> rune_staging::Stats {
        self.uploads.stats()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn frame_write_staging_stats(&self) -> rune_staging::Stats {
        self.uploads.frame_writes_stats_any()
    }
}


#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "pose/lease_tests.rs"]
mod lease_tests;
