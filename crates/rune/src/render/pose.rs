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

use std::ops::Range;
use std::sync::atomic::Ordering;

use rune_present::{LayerContentKey, POSE_PROJECTION_UNIFORM_BYTES, PosePlan, RetainedLayerId};
use rune_text::Atlas;

use super::draw::{RunPipeline, can_use_pinned, emit_span_draws, has_draw_pinned, pinned_mask};
use super::residency::OwnerResidency;
use super::upload::image_fast;
use super::{
    BatchBind, ElementShaderDraw, Instance, LayerMaskDraw, LayerMotionBlurDraw, Renderer, pass,
    variant,
};

/// Immutable GPU layout metadata describing the currently armed `[prefix, retained, suffix]`
/// stream resident inside `Renderer::instances`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ArmedGpuLayout {
    pub(super) layer_id: RetainedLayerId,
    pub(super) content_key: LayerContentKey,
    pub(super) prefix_end: u32,
    pub(super) retained_start: u32,
    pub(super) retained_end: u32,
    pub(super) total_instances: u32,
    pub(super) viewport: (u32, u32),
    pub(super) format: wgpu::TextureFormat,
    pub(super) srgb_blend: bool,
    pub(super) atlas_epoch: u64,
    pub(super) binding_epoch: u64,
    pub(super) base_stream_rev: u64,
}

/// One-shot pose operation staged by `prepare_window_render` and consumed once by `draw_ui` /
/// `Frame::draw_ui`.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum StagedPoseOp {
    /// Bypass `prepare_ui` / rebatching and draw from the already-armed GPU buffer with a 16 B
    /// projection uniform write + hardware scissor.
    PoseOnly(PosePlan),
    /// Upload `[prefix, raw_retained_instances, suffix]` once on this commit frame, arm
    /// [`PoseGpuState`], and draw through the pose projection + hardware scissor.
    ArmAndDraw {
        plan: PosePlan,
        base_stream_rev: u64,
    },
}

/// Borrowed frame inputs for arming and drawing one retained pose layer on [`Renderer`] without
/// copying the instance stream.
pub(crate) struct PoseArmInput<'a> {
    pub(crate) atlas: &'a mut Atlas,
    pub(crate) prefix: &'a [Instance],
    pub(crate) retained: &'a [Instance],
    pub(crate) suffix: &'a [Instance],
    pub(crate) fade_stops: [f32; 2],
    pub(crate) element_shaders: &'a [ElementShaderDraw],
    pub(crate) layer_masks: &'a [LayerMaskDraw],
    pub(crate) layer_motion_blurs: &'a [LayerMotionBlurDraw],
    pub(crate) viewport: (u32, u32),
    pub(crate) plan: PosePlan,
    pub(crate) base_stream_rev: u64,
}

/// GPU atlas and binding epochs of the newly armed pose layout returned after
/// [`Renderer::arm_and_draw_pose`] succeeds so the caller commits the presenter arm strictly after
/// drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ArmedPoseDraw {
    pub(crate) atlas_epoch: u64,
    pub(crate) binding_epoch: u64,
}

/// Lazily allocated GPU resources for one armed retained pose layer on [`Renderer`].
pub(super) struct PoseGpuState {
    pub(super) projection_buf: wgpu::Buffer,
    pub(super) base_bind: wgpu::BindGroup,
    pub(super) image_binds: Vec<Option<wgpu::BindGroup>>,
    pub(super) glyph_binds: Vec<Option<wgpu::BindGroup>>,
    pub(super) armed: Option<ArmedGpuLayout>,
    pub(super) staged: Option<StagedPoseOp>,
    pub(super) pose_16b_writes: u64,
    pub(super) pose_draws: u64,
}

impl PoseGpuState {
    #[inline]
    pub(super) fn buffer_bytes(&self) -> u64 {
        self.projection_buf.size()
    }

    #[inline]
    pub(super) fn is_armed(&self) -> bool {
        self.armed.is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PoseBindMode {
    Normal,
    RetainedPose,
}

impl Renderer {
    /// Returns `(atlas_epoch, binding_epoch)` validated before admitting a `PoseOnly` GPU draw.
    #[inline]
    pub(crate) fn pose_epochs(&self) -> (u64, u64) {
        (
            self.layers.atlas_content_gen,
            self.layers.binding_generation(),
        )
    }

    /// Charges the lazily allocated 16-byte pose projection uniform buffer (when present) to the
    /// R3 residency ledger under `ResourceOwner::InstanceBuffers`.
    #[inline]
    pub(super) fn add_pose_residency(&self, ib: &mut OwnerResidency) {
        if let Some(pose) = &self.pose {
            let bytes = pose.buffer_bytes();
            let used = if pose.is_armed() { bytes } else { 0 };
            ib.add_evictable(bytes, used, 1);
        }
    }

    /// Drops armed GPU pose buffers and bind groups on rest, active trim, park, atlas/image
    /// rebind, format switch, or fallback to standard `prepare_ui`.
    #[inline]
    pub(crate) fn disarm_pose(&mut self) {
        if let Some(pose) = self.pose.take()
            && pose.armed.is_some()
        {
            // Armed GPU buffer held un-outer-clipped retained instances; force the next standard
            // `prepare_ui` to reconcile cleanly against the full-frame instance stream.
            self.uploads.forget_instances();
        }
    }

    /// Clears any unconsumed one-shot staged pose op without dropping an already-armed layout.
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn clear_staged_pose(&mut self) {
        if let Some(pose) = self.pose.as_deref_mut() {
            pose.staged = None;
        }
    }

    /// Stages a one-shot [`StagedPoseOp`] for the immediately following `draw_ui` / `Frame::draw_ui`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn stage_pose_op(&mut self, device: &wgpu::Device, op: StagedPoseOp) {
        let pose = self.ensure_pose_state(device);
        pose.staged = Some(op);
    }

    /// Consumes the staged one-shot [`StagedPoseOp`], if any.
    #[inline]
    pub(crate) fn take_staged_pose_op(&mut self) -> Option<StagedPoseOp> {
        self.pose.as_deref_mut().and_then(|p| p.staged.take())
    }

    /// Returns `true` when this renderer already holds an armed GPU layout for the given
    /// `(layer_id, content_key, base_stream_rev, viewport)` and current atlas/binding epochs.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn is_armed_for(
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
    pub(crate) fn can_execute_pose_plan(&self, plan: &PosePlan) -> bool {
        let Some(pose) = self.pose.as_deref() else {
            return false;
        };
        let Some(armed) = pose.armed else {
            return false;
        };
        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        let [tw, th] = self.target_frame(None).1;
        armed.layer_id == plan.layer_id
            && armed.content_key == plan.content_key
            && armed.prefix_end == plan.prefix_end
            && armed.retained_start == plan.retained_start
            && armed.retained_end == plan.retained_end
            && armed.total_instances == plan.total_instances
            && self.count == plan.total_instances
            && armed.viewport == (tw, th)
            && armed.format == self.format
            && armed.srgb_blend == self.srgb_blend
            && armed.atlas_epoch == atlas_epoch
            && armed.binding_epoch == binding_epoch
            && self.layers.plan_is_empty()
            && self.effects.is_empty()
            && !self.has_backdrop_blur()
            && self.surfaces.as_ref().is_none_or(|s| s.draws_nothing())
    }

    /// Uploads `[prefix, raw_retained_instances, suffix]` once into `self.instances`, batches once,
    /// binds pose projection groups only for pages referenced in the retained range, and arms
    /// [`PoseGpuState`] for subsequent 16-byte `PoseOnly` frames.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn arm_pose_ui(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        atlas: &mut Atlas,
        prefix: &[Instance],
        retained: &[Instance],
        suffix: &[Instance],
        viewport: (u32, u32),
        plan: PosePlan,
    ) -> bool {
        let expected_total = prefix
            .len()
            .saturating_add(retained.len())
            .saturating_add(suffix.len());
        if expected_total != plan.total_instances as usize
            || prefix.len() != plan.prefix_end as usize
            || plan.retained_start != plan.prefix_end
            || plan.retained_end as usize != prefix.len().saturating_add(retained.len())
        {
            self.disarm_pose();
            return false;
        }

        let mut all = std::mem::take(&mut self.uploads.lists);
        all.clear();
        all.reserve(expected_total);
        all.extend_from_slice(prefix);
        all.extend_from_slice(retained);
        all.extend_from_slice(suffix);

        let byte_source = self.srgb_blend
            && matches!(
                self.format,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
            );
        self.uploads.next = None;
        self.uploads.forget_instances();
        let _ = self.prepare_inner_for_pose_arm(device, queue, atlas, &all, viewport, byte_source);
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
        all.clear();
        self.uploads.lists = all;
        self.uploads.occlusion.invalidate();
        self.uploads.invalidate_ui_baseline();
        self.uploads.sync_gauge();

        if !self.layers.plan_is_empty()
            || !self.effects.is_empty()
            || self.has_backdrop_blur()
            || self.surfaces.as_ref().is_some_and(|s| !s.draws_nothing())
        {
            self.disarm_pose();
            return false;
        }

        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        let format = self.format;
        let srgb_blend = self.srgb_blend;
        self.rebuild_pose_binds_for_range(device, plan.retained_start..plan.retained_end);
        let pose = self.ensure_pose_state(device);
        pose.armed = Some(ArmedGpuLayout {
            layer_id: plan.layer_id,
            content_key: plan.content_key,
            prefix_end: plan.prefix_end,
            retained_start: plan.retained_start,
            retained_end: plan.retained_end,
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

    /// Executes one 16-byte GPU pose-only window frame with zero instance uploads, zero rebatching,
    /// and zero offscreen layer passes:
    /// 1. Records the 16-byte `plan.projection` uniform write via [`Renderer::write_buffer`] into
    ///    `encoder` before opening the render pass.
    /// 2. Draws prefix `0..plan.prefix_end` with fallback identity globals.
    /// 3. Sets fixed integer device-space scissor `plan.scissor_px` and draws retained
    ///    `plan.retained_start..plan.retained_end` with the dedicated pose projection bind groups.
    /// 4. Restores scissor and identity globals cleanly and draws suffix
    ///    `plan.retained_end..plan.total_instances`.
    pub(crate) fn draw_pose_only(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: [f32; 4],
        plan: PosePlan,
    ) -> bool {
        if !self.can_execute_pose_plan(&plan) {
            return false;
        }
        let proj_buf = match self.pose.as_deref() {
            Some(pose) => pose.projection_buf.clone(),
            None => return false,
        };
        let proj_bytes: [u8; 16] = bytemuck::cast(plan.projection);
        // Record the 16-byte pose projection uniform write directly into this frame's encoder
        // ahead of the render pass (0 child-instance uploads, keeps submit/flush ownership).
        self.write_buffer(device, queue, encoder, &proj_buf, 0, &proj_bytes);
        self.flush_uploads(encoder);

        let clear_color = wgpu::Color {
            r: clear[0] as f64,
            g: clear[1] as f64,
            b: clear[2] as f64,
            a: clear[3] as f64,
        };
        let target_size = self.target_frame(None).1;
        let load = wgpu::LoadOp::Clear(clear_color);
        let prefix = self.cleared_range(view, &load, self.format, 0..plan.prefix_end);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("frame-pose-only"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass::apply_subrect_viewport(&mut pass, view, target_size);
            let [vw, vh] = target_size;
            if vw > 0 && vh > 0 {
                // 1. Stable prefix [0..prefix_end) with identity globals and full viewport scissor.
                if !prefix.is_empty() {
                    self.draw_pose_span(
                        &mut pass,
                        self.format,
                        prefix,
                        PoseBindMode::Normal,
                    );
                }
                // 2. Retained range [retained_start..retained_end) with 16 B pose projection and
                //    fixed device-space hardware scissor.
                let [sx, sy, sw, sh] = plan.scissor_px;
                let x0 = sx.min(vw);
                let y0 = sy.min(vh);
                let x1 = sx.saturating_add(sw).min(vw);
                let y1 = sy.saturating_add(sh).min(vh);
                if plan.retained_start < plan.retained_end && x1 > x0 && y1 > y0 {
                    pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                    self.draw_pose_span(
                        &mut pass,
                        self.format,
                        plan.retained_start..plan.retained_end,
                        PoseBindMode::RetainedPose,
                    );
                    // Restore scissor cleanly before suffix.
                    pass.set_scissor_rect(0, 0, vw, vh);
                }
                // 3. Stable suffix [retained_end..total_instances) with restored identity globals.
                if plan.retained_end < plan.total_instances {
                    self.draw_pose_span(
                        &mut pass,
                        self.format,
                        plan.retained_end..plan.total_instances,
                        PoseBindMode::Normal,
                    );
                }
            }
        }
        if let Some(pose) = self.pose.as_deref_mut() {
            pose.pose_16b_writes = pose.pose_16b_writes.saturating_add(1);
            pose.pose_draws = pose.pose_draws.saturating_add(1);
        }
        true
    }

    /// Executes a staged [`StagedPoseOp::PoseOnly`] draw, disarming the GPU pose layout if GPU
    /// state drifted between prepare and draw so the caller falls back to the full-frame pass.
    #[inline]
    pub(crate) fn try_draw_staged_pose_only(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: [f32; 4],
        plan: PosePlan,
    ) -> bool {
        if self.draw_pose_only(device, queue, encoder, view, clear, plan) {
            return true;
        }
        // Defensive fallback if GPU state drifted between prepare and draw.
        self.disarm_pose();
        false
    }

    /// Uploads borrowed `[prefix, retained, suffix]` slices once, arms [`PoseGpuState`] at
    /// `input.base_stream_rev`, and draws the initial pose frame into `view`.
    ///
    /// Returns `Some(ArmedPoseDraw)` with the post-upload `(atlas_epoch, binding_epoch)` only when
    /// both arming and drawing succeed; otherwise disarms any partial GPU pose state and returns
    /// `None` for full-frame fallback.
    pub(crate) fn arm_and_draw_pose(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: [f32; 4],
        input: PoseArmInput<'_>,
    ) -> Option<ArmedPoseDraw> {
        self.set_fade_stops(input.fade_stops);
        self.set_element_shaders(input.element_shaders);
        self.set_layer_masks(input.layer_masks);
        self.set_layer_motion_blurs(input.layer_motion_blurs);
        if self.arm_pose_ui(
            device,
            queue,
            input.atlas,
            input.prefix,
            input.retained,
            input.suffix,
            input.viewport,
            input.plan,
        ) {
            if let Some(armed) = self.pose.as_deref_mut().and_then(|p| p.armed.as_mut()) {
                armed.base_stream_rev = input.base_stream_rev;
            }
            if self.draw_pose_only(device, queue, encoder, view, clear, input.plan) {
                let (atlas_epoch, binding_epoch) = self.pose_epochs();
                return Some(ArmedPoseDraw {
                    atlas_epoch,
                    binding_epoch,
                });
            }
        }
        self.disarm_pose();
        None
    }

    fn ensure_pose_state(&mut self, device: &wgpu::Device) -> &mut PoseGpuState {
        let bind_layout = &self.bind_layout;
        let globals = &self.globals;
        let outlines = self.uber.outlines();
        let atlas = &self.atlas;
        let stand_in = &self.stand_in;
        let image_sampler = &self.image_sampler;
        self.pose
            .get_or_insert_with(|| {
                let projection_buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("retained pose projection"),
                    size: POSE_PROJECTION_UNIFORM_BYTES,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let base_bind = Self::bind_group(
                    device,
                    bind_layout,
                    globals,
                    outlines,
                    atlas,
                    stand_in,
                    image_sampler,
                    Some(&projection_buf),
                );
                Box::new(PoseGpuState {
                    projection_buf,
                    base_bind,
                    image_binds: Vec::new(),
                    glyph_binds: Vec::new(),
                    armed: None,
                    staged: None,
                    pose_16b_writes: 0,
                    pose_draws: 0,
                })
            })
            .as_mut()
    }

    /// Lazily builds pose projection bind groups ONLY for the image/glyph atlas pages referenced
    /// by `self.image_batches` overlapping `retained_range`.
    fn rebuild_pose_binds_for_range(&mut self, device: &wgpu::Device, retained_range: Range<u32>) {
        let proj_buf = self.ensure_pose_state(device).projection_buf.clone();
        let outlines = self.uber.outlines();
        let base_bind = Self::bind_group(
            device,
            &self.bind_layout,
            &self.globals,
            outlines,
            &self.atlas,
            &self.stand_in,
            &self.image_sampler,
            Some(&proj_buf),
        );
        let mut image_binds: Vec<Option<wgpu::BindGroup>> = Vec::new();
        let mut glyph_binds: Vec<Option<wgpu::BindGroup>> = Vec::new();
        let start = self
            .image_batches
            .partition_point(|(batch, _)| batch.end <= retained_range.start);
        for (_batch, bind_kind) in self.image_batches[start..]
            .iter()
            .take_while(|(batch, _)| batch.start < retained_range.end)
        {
            match *bind_kind {
                BatchBind::Image(page) => {
                    if let Some(Some((texture, _))) = self.images.get(page) {
                        if image_binds.len() <= page {
                            image_binds.resize_with(page + 1, || None);
                        }
                        if image_binds[page].is_none() {
                            image_binds[page] = Some(Self::bind_group(
                                device,
                                &self.bind_layout,
                                &self.globals,
                                outlines,
                                &self.atlas,
                                texture,
                                &self.image_sampler,
                                Some(&proj_buf),
                            ));
                        }
                    }
                }
                BatchBind::Glyph(page) => {
                    if let Some((texture, _)) = self.atlas_pages.get(page) {
                        if glyph_binds.len() <= page {
                            glyph_binds.resize_with(page + 1, || None);
                        }
                        if glyph_binds[page].is_none() {
                            glyph_binds[page] = Some(Self::bind_group(
                                device,
                                &self.bind_layout,
                                &self.globals,
                                outlines,
                                texture,
                                texture,
                                &self.image_sampler,
                                Some(&proj_buf),
                            ));
                        }
                    }
                }
            }
        }
        if let Some(pose) = self.pose.as_deref_mut() {
            pose.base_bind = base_bind;
            pose.image_binds = image_binds;
            pose.glyph_binds = glyph_binds;
        }
    }

    fn draw_pose_span(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
        range: Range<u32>,
        mode: PoseBindMode,
    ) {
        if range.is_empty() {
            return;
        }
        let frame_pipeline = self.draw_pipeline(format, None);
        let lcd_pipeline = match &self.lcd {
            variant::Lcd::Built(lcd) => Some(lcd),
            _ => None,
        };
        let is_lcd_pass = lcd_pipeline.is_some_and(|lcd| std::ptr::eq(frame_pipeline, lcd));
        let pinned_enabled = can_use_pinned(
            std::ptr::eq(frame_pipeline, &self.pipeline),
            is_lcd_pass,
            true,
            format == self.format,
        );
        let pinned = self.pinned.as_deref().and_then(|p| {
            let ready = pinned_mask(p);
            (pinned_enabled && has_draw_pinned(ready)).then_some((p, ready))
        });
        let pinned_slice = pinned.map(|(p, _)| p);
        let pinned_ready = pinned.map(|(_, ready)| ready);
        let pose_state = self.pose.as_deref();

        let mut bound: Option<&wgpu::RenderPipeline> = None;
        let mut bound_group: Option<BatchBind> = None;
        let mut vertex_bound = false;
        let start = self
            .image_batches
            .partition_point(|(batch, _)| batch.end <= range.start);
        for (batch, bind_kind) in self.image_batches[start..]
            .iter()
            .take_while(|(batch, _)| batch.start < range.end)
        {
            let span = batch.start.max(range.start)..batch.end.min(range.end);
            if span.is_empty() {
                continue;
            }
            if !vertex_bound {
                pass.set_vertex_buffer(0, self.instances.slice(..));
                vertex_bound = true;
            }
            if bound_group != Some(*bind_kind) {
                let bind = match (mode, *bind_kind) {
                    (PoseBindMode::Normal, BatchBind::Image(page)) => self
                        .images
                        .get(page)
                        .and_then(Option::as_ref)
                        .map_or(&self.bind_group, |(_, b)| b),
                    (PoseBindMode::Normal, BatchBind::Glyph(page)) => self
                        .atlas_pages
                        .get(page)
                        .map_or(&self.bind_group, |(_, b)| b),
                    (PoseBindMode::RetainedPose, BatchBind::Image(page)) => {
                        pose_state.map_or(&self.bind_group, |ps| {
                            ps.image_binds
                                .get(page)
                                .and_then(Option::as_ref)
                                .unwrap_or(&ps.base_bind)
                        })
                    }
                    (PoseBindMode::RetainedPose, BatchBind::Glyph(page)) => {
                        pose_state.map_or(&self.bind_group, |ps| {
                            ps.glyph_binds
                                .get(page)
                                .and_then(Option::as_ref)
                                .unwrap_or(&ps.base_bind)
                        })
                    }
                };
                pass.set_bind_group(0, bind, &[]);
                bound_group = Some(*bind_kind);
            }
            let _ = emit_span_draws(
                &self.kinds,
                span,
                pinned_ready,
                is_lcd_pass,
                false,
                |run, slot| {
                    let pipeline = match (pinned_slice, slot) {
                        (None, RunPipeline::General) if is_lcd_pass => &self.pipeline,
                        (None, _) => frame_pipeline,
                        (Some(p), RunPipeline::PinnedRect) => p
                            .get(variant::PINNED_SLOT_RECT)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedShadow) => p
                            .get(variant::PINNED_SLOT_SHADOW)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedGlyph) => p
                            .get(variant::PINNED_SLOT_GLYPH)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedGlyphAtlas) => p
                            .get(variant::PINNED_SLOT_GLYPH_ATLAS)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedImage) => p
                            .get(variant::PINNED_SLOT_IMAGE)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedImageFast) => p
                            .get(variant::PINNED_SLOT_IMAGE_FAST)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedTriangle) => p
                            .get(variant::PINNED_SLOT_TRIANGLE)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.pipeline),
                        (Some(_), RunPipeline::General) => &self.pipeline,
                        (Some(_), RunPipeline::Lcd) => lcd_pipeline.unwrap_or(frame_pipeline),
                    };
                    if !bound.is_some_and(|b| std::ptr::eq(b, pipeline)) {
                        pass.set_pipeline(pipeline);
                        bound = Some(pipeline);
                    }
                    pass.draw(0..4, run);
                },
            );
        }
    }

    /// Cumulative number of offscreen layer render passes encoded by this renderer.
    #[inline]
    pub fn layer_encode_passes(&self) -> u64 {
        self.layer_encode_passes.load(Ordering::Relaxed)
    }

    /// Returns `true` when this renderer currently holds an armed GPU pose layout.
    #[inline]
    pub fn is_pose_armed(&self) -> bool {
        self.pose.as_deref().is_some_and(PoseGpuState::is_armed)
    }

    /// Total 16-byte GPU pose projection uniform writes recorded by this renderer.
    #[inline]
    pub fn pose_16b_writes(&self) -> u64 {
        self.pose.as_deref().map_or(0, |p| p.pose_16b_writes)
    }

    /// Total pose-only frames drawn by this renderer.
    #[inline]
    pub fn pose_draws(&self) -> u64 {
        self.pose.as_deref().map_or(0, |p| p.pose_draws)
    }

    #[cfg(test)]
    pub(crate) fn upload_staging_stats(&self) -> rune_staging::Stats {
        self.uploads.stats()
    }

    #[cfg(test)]
    pub(crate) fn frame_write_staging_stats(&self) -> rune_staging::Stats {
        self.uploads.frame_writes_stats_any()
    }
}
