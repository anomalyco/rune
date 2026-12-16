//! Pose-only draw encoding: the 16-byte projection write, retained-range scissor and spans.

use std::ops::Range;

use rune_present::{PosePlan, PoseSubmit};

use super::types::PoseBindMode;
use super::{ArmedPoseDraw, PoseArmInput};
use crate::draw::{
    RunKind, RunPipeline, can_use_pinned, emit_span_draws, has_draw_pinned, pinned_mask,
};
use crate::{BatchBind, Renderer, pass, variant};

impl Renderer {
    /// Executes one 16-byte GPU pose-only window frame with zero instance uploads, zero rebatching,
    /// and zero offscreen layer passes:
    /// 1. Records the 16-byte `plan.projection` uniform write via [`Renderer::write_buffer`] into
    ///    `encoder` before opening the render pass.
    /// 2. Draws prefix `0..plan.prefix_end` with fallback identity globals.
    /// 3. Sets fixed integer device-space scissor `plan.scissor_px` and draws retained
    ///    `plan.retained_start..plan.retained_end` with the dedicated pose projection bind groups.
    /// 4. Restores scissor and identity globals cleanly and draws suffix
    ///    `plan.retained_end..plan.total_instances`.
    #[inline]
    pub fn draw_pose_only(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        plan: PosePlan,
    ) -> bool {
        self.draw_pose_only_with_stats(device, queue, encoder, view, clear, plan)
            .is_some()
    }

    /// Executes one GPU pose-only window frame and returns separate 16-byte content projection vs
    /// bounded 128-byte chrome write statistics ([`PoseSubmit`]).
    #[inline]
    pub fn draw_pose_only_with_stats(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        plan: PosePlan,
    ) -> Option<PoseSubmit> {
        if !rune_core::render_used::retained_layer_used() {
            return None;
        }
        self.draw_pose_only_with_stats_cold(device, queue, encoder, view, clear, plan)
    }

    #[cold]
    #[inline(never)]
    fn draw_pose_only_with_stats_cold(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        plan: PosePlan,
    ) -> Option<PoseSubmit> {
        if let Some(pose) = self.pose.as_deref_mut() {
            pose.last_submit = None;
        }
        if !self.can_execute_pose_plan(&plan)
            || !self.pose.as_deref().is_some_and(|p| p.targets_encoded)
            || view.texture().mip_level_count() != 1
        {
            return None;
        }
        rune_staging::track_encoder(encoder);
        let proj_buf = self.pose.as_deref()?.projection_buf.clone_handle();
        let proj_bytes: [u8; 16] = bytemuck::cast(plan.projection);
        // Record the 16-byte pose projection uniform write plus any changed bounded chrome slots
        // directly into this frame's encoder ahead of the render pass (0 child-instance uploads).
        self.write_buffer(device, queue, encoder, &proj_buf, 0, &proj_bytes);
        let chrome_quads_written = self.apply_pose_chrome_writes(device, queue, encoder, &plan);
        self.flush_uploads(encoder);

        let clear_color = rune_gpu::Color {
            r: clear[0] as f64,
            g: clear[1] as f64,
            b: clear[2] as f64,
            a: clear[3] as f64,
        };
        let target_size = self.target_frame(None).1;
        let load = rune_gpu::LoadOp::Clear(clear_color);
        let prefix = self.cleared_range(view, &load, self.format, 0..plan.prefix_end);
        let mut read_tiled = false;
        {
            let ts = self.claim_active_gpu_timestamp_writes();
            if ts.is_some() {
                self.frame_draw_counters.mark_timestamps_written();
            }
            self.frame_draw_counters.add_pass();
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("frame-pose-only"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load,
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: ts,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let unscaled_viewport = pass::apply_subrect_viewport(&mut pass, view, target_size);
            let [vw, vh] = target_size;
            if vw > 0 && vh > 0 {
                let has_layers = !self.layers.plan_is_empty();
                let tex = view.texture();
                let (cw, ch) = (vw.min(tex.width()), vh.min(tex.height()));
                // 1. Stable prefix [0..prefix_end) with identity globals and full viewport scissor.
                //    When stationary chrome layers live in prefix/suffix, composite their already-
                //    resident textures via `draw_layer_range` with 0 offscreen passes.
                if !prefix.is_empty() {
                    if has_layers {
                        let mut active = pass::ActivePass::borrowed_within(&mut pass, [0, 0, cw, ch])
                            .with_unscaled_viewport(unscaled_viewport)
                            .with_tracked_encoder(true);
                        self.draw_layer_range(
                            &mut active,
                            self.format,
                            prefix,
                            None,
                            &mut |_, _| {},
                        );
                        read_tiled |= active.read_tiled();
                    } else {
                        self.draw_pose_span(
                            &mut pass,
                            self.format,
                            prefix,
                            PoseBindMode::Normal,
                            unscaled_viewport,
                        );
                    }
                }
                // 2. Retained range [retained_start..retained_end) with 16 B pose projection and
                //    fixed device-space hardware scissor. Fractional scroll offsets, non-zero
                //    `projection.z`, or a shrunk hardware viewport disable write-only
                //    `PinnedRectOpaque` so edges stay antialiased through blended `PinnedRectFast`.
                let opaque_safe_pose = unscaled_viewport
                    && plan.projection[0].is_finite()
                    && plan.projection[1].is_finite()
                    && plan.projection[0].fract() == 0.0
                    && plan.projection[1].fract() == 0.0
                    && plan.projection[2] == 0.0;
                let [sx, sy, sw, sh] = plan.scissor_px;
                let x0 = sx.min(cw);
                let y0 = sy.min(ch);
                let x1 = sx.saturating_add(sw).min(cw);
                let y1 = sy.saturating_add(sh).min(ch);
                if plan.retained_start < plan.retained_end && x1 > x0 && y1 > y0 {
                    pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                    self.draw_pose_span(
                        &mut pass,
                        self.format,
                        plan.retained_start..plan.retained_end,
                        PoseBindMode::RetainedPose,
                        opaque_safe_pose,
                    );
                    // Restore scissor strictly within the attachment bounds before suffix.
                    pass.set_scissor_rect(0, 0, cw, ch);
                } else if has_layers && cw > 0 && ch > 0 {
                    pass.set_scissor_rect(0, 0, cw, ch);
                }
                // 3. Stable suffix [retained_end..total_instances) with restored identity globals.
                if plan.retained_end < plan.total_instances {
                    let suffix = plan.retained_end..plan.total_instances;
                    if has_layers {
                        let mut active = pass::ActivePass::borrowed_within(&mut pass, [0, 0, cw, ch])
                            .with_unscaled_viewport(unscaled_viewport)
                            .with_tracked_encoder(true);
                        self.draw_layer_range(
                            &mut active,
                            self.format,
                            suffix,
                            None,
                            &mut |_, _| {},
                        );
                        read_tiled |= active.read_tiled();
                    } else {
                        self.draw_pose_span(
                            &mut pass,
                            self.format,
                            suffix,
                            PoseBindMode::Normal,
                            unscaled_viewport,
                        );
                    }
                }
            }
        }
        if read_tiled {
            self.record_tiled_layer_reads(encoder);
        }
        let submit = PoseSubmit::with_chrome_quads(true, chrome_quads_written);
        if let Some(pose) = self.pose.as_deref_mut() {
            pose.pose_16b_writes = pose.pose_16b_writes.saturating_add(1);
            pose.pose_chrome_quad_writes = pose
                .pose_chrome_quad_writes
                .saturating_add(chrome_quads_written as u64);
            pose.pose_chrome_bytes = pose
                .pose_chrome_bytes
                .saturating_add(submit.chrome_bytes_written);
            pose.pose_draws = pose.pose_draws.saturating_add(1);
            pose.last_submit = Some(submit);
        }
        Some(submit)
    }

    /// Executes a staged [`StagedPoseOp::PoseOnly`](super::StagedPoseOp::PoseOnly) draw, disarming the GPU pose layout if GPU
    /// state drifted between prepare and draw so the caller falls back to the full-frame pass.
    #[inline]
    pub fn try_draw_staged_pose_only(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        plan: PosePlan,
    ) -> bool {
        self.try_draw_staged_pose_only_with_stats(device, queue, encoder, view, clear, plan)
            .is_some()
    }

    /// Like [`Self::try_draw_staged_pose_only`], returning the frame's [`PoseSubmit`] stats.
    #[inline]
    pub fn try_draw_staged_pose_only_with_stats(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        plan: PosePlan,
    ) -> Option<PoseSubmit> {
        if let Some(submit) =
            self.draw_pose_only_with_stats(device, queue, encoder, view, clear, plan)
        {
            self.tick_retained_age_and_expire_spares(device);
            return Some(submit);
        }
        // Defensive fallback if GPU state drifted between prepare and draw.
        self.disarm_pose();
        None
    }

    /// Uploads borrowed `[prefix, retained, suffix]` slices once, arms [`PoseGpuState`](super::PoseGpuState) at
    /// `input.base_stream_rev`, and draws the initial pose frame into `view`.
    ///
    /// Returns `Some(ArmedPoseDraw)` with the post-upload `(atlas_epoch, binding_epoch)` only when
    /// both arming and drawing succeed; otherwise disarms any partial GPU pose state and returns
    /// `None` for full-frame fallback.
    ///
    /// Standalone producer entrypoint: latches `RETAINED_LAYER` so direct `rune-render` callers
    /// can arm and draw a pose layer without going through `El::retained_layer`. Internal
    /// frame-loop callers in `rune` use [`Self::arm_and_draw_pose_if_latched`] so unused pose code
    /// stays dead-strippable.
    #[inline]
    pub fn arm_and_draw_pose(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        input: PoseArmInput<'_>,
    ) -> Option<ArmedPoseDraw> {
        // FlatCore has no wide uber shader; reject pose arming so glyphs never draw as solid rects.
        if matches!(self.uber, crate::variant::Uber::FlatCore) {
            self.disarm_pose();
            return None;
        }
        rune_core::render_used::mark_retained_layer();
        self.arm_and_draw_pose_cold(device, queue, encoder, view, clear, input)
    }

    /// Non-latching counterpart to [`Self::arm_and_draw_pose`] for internal `rune` frame-loop
    /// callers already running under an active `RETAINED_LAYER` latch.
    #[doc(hidden)]
    #[inline]
    pub fn arm_and_draw_pose_if_latched(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        input: PoseArmInput<'_>,
    ) -> Option<ArmedPoseDraw> {
        if !rune_core::render_used::retained_layer_used() {
            debug_assert!(
                false,
                "Renderer::arm_and_draw_pose_if_latched called without mark_retained_layer()"
            );
            return None;
        }
        self.arm_and_draw_pose_cold(device, queue, encoder, view, clear, input)
    }

    #[cold]
    #[inline(never)]
    fn arm_and_draw_pose_cold(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        view: &rune_gpu::TextureView,
        clear: [f32; 4],
        input: PoseArmInput<'_>,
    ) -> Option<ArmedPoseDraw> {
        // Reject pose-incompatible scroll-fade/effect/backdrop markers BEFORE clearing side tables
        // so scroll-fade-blur layers can never lose their side-table entry and silently degrade.
        if matches!(self.uber, crate::variant::Uber::FlatCore)
            || super::slices_have_pose_incompatible_markers(input.prefix, input.retained, input.suffix)
        {
            self.disarm_pose();
            return None;
        }
        self.set_fade_stops(input.fade_stops);
        self.set_element_shaders(input.element_shaders);
        self.set_layer_masks(input.layer_masks);
        self.set_layer_motion_blurs(input.layer_motion_blurs);
        self.set_layer_drop_shadows(input.layer_drop_shadows);
        self.set_layer_scroll_fade_blurs(&[]);
        self.set_backdrop_filters(&[]);
        self.set_effect_backdrops(&[]);
        if self.arm_pose_ui_inner(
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
            if !self.layers.plan_is_empty() {
                let _ = self.encode_layers_timed_inner(encoder, None, &mut |_, _| {});
                if let Some(pose) = self.pose.as_deref_mut() {
                    pose.targets_encoded = true;
                }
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

    fn draw_pose_span(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        range: Range<u32>,
        mode: PoseBindMode,
        opaque_safe: bool,
    ) {
        if range.is_empty() {
            return;
        }
        let frame_pipeline = self.draw_pipeline(format, None);
        let lcd_pipeline = self.lcd.uber();
        let lcd_atlas_pipeline = self.lcd.atlas();
        #[cfg(feature = "frame-profile")]
        let lcd_atlas_pipeline =
            lcd_atlas_pipeline.filter(|_| crate::pinned_forced() != Some(false));
        let is_lcd_pass = lcd_pipeline.is_some_and(|lcd| std::ptr::eq(frame_pipeline, lcd));
        let pinned_enabled = can_use_pinned(
            std::ptr::eq(frame_pipeline, &self.pipeline),
            is_lcd_pass,
            true,
            format == self.format,
        );
        let pinned = self.pinned.as_deref().and_then(|p| {
            let mut ready = pinned_mask(p);
            if !opaque_safe {
                ready[variant::PINNED_SLOT_RECT_OPAQUE] = false;
            }
            (pinned_enabled && has_draw_pinned(ready)).then_some((p, ready))
        });
        // Frame-profile builds: `RUNE_PINNED=off` draws every span with the general shader,
        // `all` splits every span whatever its runs (strictly after applying `opaque_safe`).
        #[cfg(feature = "frame-profile")]
        let pinned = pinned.filter(|_| crate::pinned_forced() != Some(false));
        let pinned_slice = pinned.map(|(p, _)| p);
        let pinned_ready = pinned.map(|(_, ready)| ready);
        #[cfg(not(feature = "frame-profile"))]
        let force_split = false;
        #[cfg(feature = "frame-profile")]
        let force_split = crate::pinned_forced() == Some(true);
        let pose_state = self.pose.as_deref();

        let mut bound: Option<&rune_gpu::RenderPipeline> = None;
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
            let bind_opt = match (mode, *bind_kind) {
                (PoseBindMode::Normal, BatchBind::Image(page)) => Some(
                    self.images
                        .get(page)
                        .and_then(Option::as_ref)
                        .map_or(&self.bind_group, |(_, b)| b),
                ),
                (PoseBindMode::Normal, BatchBind::Glyph(page)) => {
                    crate::draw::runs::resolve_glyph_bind(
                        self.atlas_pages.get(page).map(|(_, b)| b),
                        &self.bind_group,
                        crate::draw::runs::span_has_glyph(&self.kinds, span.clone()),
                        page,
                    )
                }
                (PoseBindMode::RetainedPose, BatchBind::Image(page)) => Some(
                    pose_state.map_or(&self.bind_group, |ps| {
                        ps.image_binds
                            .get(page)
                            .and_then(Option::as_ref)
                            .unwrap_or(&ps.base_bind)
                    }),
                ),
                (PoseBindMode::RetainedPose, BatchBind::Glyph(page)) => {
                    let (bound, base) = match pose_state {
                        Some(ps) => (ps.glyph_binds.get(page).and_then(Option::as_ref), &ps.base_bind),
                        None => (None, &self.bind_group),
                    };
                    crate::draw::runs::resolve_glyph_bind(
                        bound,
                        base,
                        crate::draw::runs::span_has_glyph(&self.kinds, span.clone()),
                        page,
                    )
                }
            };
            let Some(bind) = bind_opt else {
                continue;
            };
            if bound_group != Some(*bind_kind) {
                pass.set_bind_group(0, bind, &[]);
                bound_group = Some(*bind_kind);
            }
            let _ = emit_span_draws(
                &self.kinds,
                span,
                pinned_ready,
                is_lcd_pass,
                force_split,
                self.span_run_policy,
                |run, slot| {
                    let resolve_lcd = |r: &Range<u32>| {
                        if let Some(atlas_pipe) = lcd_atlas_pipeline
                            && self
                                .kinds
                                .get(r.start as usize..r.end as usize)
                                .is_some_and(|ks| {
                                    !ks.is_empty() && ks.iter().all(|&k| k == RunKind::LcdGlyph)
                                })
                        {
                            atlas_pipe
                        } else {
                            lcd_pipeline.unwrap_or(frame_pipeline)
                        }
                    };
                    let pipeline = match (pinned_slice, slot) {
                        (None, RunPipeline::General) if is_lcd_pass => &self.pipeline,
                        (None, RunPipeline::Lcd) => resolve_lcd(&run),
                        (None, _) => frame_pipeline,
                        (Some(p), RunPipeline::PinnedRect) => p
                            .get(variant::PINNED_SLOT_RECT)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedRectFast) => p
                            .get(variant::PINNED_SLOT_RECT_FAST)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.pipeline),
                        (Some(p), RunPipeline::PinnedRectOpaque) => p
                            .get(variant::PINNED_SLOT_RECT_OPAQUE)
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
                        (Some(_), RunPipeline::Lcd) => resolve_lcd(&run),
                    };
                    if !bound.is_some_and(|b| std::ptr::eq(b, pipeline)) {
                        pass.set_pipeline(pipeline);
                        bound = Some(pipeline);
                    }
                    self.frame_draw_counters.add_draws(1);
                    pass.draw(0..4, run);
                },
            );
        }
    }
}
