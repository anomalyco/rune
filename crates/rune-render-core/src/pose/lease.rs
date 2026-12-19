//! Immutable, `Send + Sync` single-layer `PoseOnly` encoder snapshot for off-UI-thread Metal
//! presentation leases.
//!
//! Clones only immutable GPU handles and pre-batched metadata from an already-armed [`Renderer`]
//! (only when `layers.plan_is_empty() && effects.is_empty() && !has_backdrop_blur() &&
//! !has_active_surfaces()` and zero scroll chrome quads are armed), plus a dedicated **unpinned**
//! 16-byte projection uniform buffer written via `Queue::write_buffer` strictly **before**
//! `Device::create_command_encoder` so Metal's write-ahead buffer path updates it without opening
//! an `MTLBlitCommandEncoder` or racing the UI thread's `Renderer::pose` state.

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_present::{POSE_PROJECTION_UNIFORM_BYTES, PosePlan};

use super::types::{ArmedGpuLayout, PoseBindMode};
use crate::draw::ground::{GroundFill, PassTarget, cleared_ground_range};
use crate::draw::{
    RunKind, RunPipeline, SpanRunPolicy, can_use_pinned, emit_span_draws, has_draw_pinned,
    pinned_mask,
};
use crate::{BatchBind, Renderer, pass, variant};

/// Immutable GPU snapshot capable of encoding `PoseOnly` frames on a worker thread without
/// borrowing [`Renderer`].
pub struct PoseLeaseEncoder {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    armed: ArmedGpuLayout,
    instances_buf: rune_gpu::Buffer,
    projection_buf: rune_gpu::Buffer,
    base_bind: rune_gpu::BindGroup,
    image_binds: Vec<Option<rune_gpu::BindGroup>>,
    glyph_binds: Vec<rune_gpu::BindGroup>,
    pose_base_bind: rune_gpu::BindGroup,
    pose_image_binds: Vec<Option<rune_gpu::BindGroup>>,
    pose_glyph_binds: Vec<Option<rune_gpu::BindGroup>>,
    main_pipeline: rune_gpu::RenderPipeline,
    frame_pipeline: rune_gpu::RenderPipeline,
    lcd_pipeline: Option<rune_gpu::RenderPipeline>,
    lcd_atlas_pipeline: Option<rune_gpu::RenderPipeline>,
    is_lcd_pass: bool,
    pinned_enabled: bool,
    pinned: Option<Vec<Option<rune_gpu::RenderPipeline>>>,
    kinds: Vec<RunKind>,
    image_batches: Vec<(Range<u32>, BatchBind)>,
    span_run_policy: SpanRunPolicy,
    ground: Option<GroundFill>,
    vertex_entry_is_vs: bool,
    target_size: [u32; 2],
    format: rune_gpu::TextureFormat,
    view_format: Option<rune_gpu::TextureFormat>,
    clear_color: [f32; 4],
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PoseLeaseEncoder>();
};

impl std::fmt::Debug for PoseLeaseEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PoseLeaseEncoder")
            .field("armed", &self.armed)
            .field("target_size", &self.target_size)
            .field("format", &self.format)
            .field("view_format", &self.view_format)
            .finish_non_exhaustive()
    }
}

impl Renderer {
    /// Captures an immutable [`PoseLeaseEncoder`] from this armed renderer when the frame is a
    /// plain single-layer `PoseOnly` scene (`layers.plan_is_empty()`, `effects.is_empty()`,
    /// `!has_backdrop_blur()`, `!has_active_surfaces()`, and zero scroll chrome quads).
    #[inline]
    pub fn build_pose_lease_encoder(
        &self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        surface_format: rune_gpu::TextureFormat,
        clear_color: [f32; 4],
    ) -> Option<PoseLeaseEncoder> {
        if !rune_core::render_used::retained_layer_used() {
            return None;
        }
        self.build_pose_lease_encoder_cold(device, queue, surface_format, clear_color)
    }

    #[cold]
    #[inline(never)]
    fn build_pose_lease_encoder_cold(
        &self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        surface_format: rune_gpu::TextureFormat,
        clear_color: [f32; 4],
    ) -> Option<PoseLeaseEncoder> {
        let pose = self.pose.as_deref()?;
        let armed = pose.armed?;
        let (atlas_epoch, binding_epoch) = self.pose_epochs();
        let [tw, th] = self.target_frame(None).1;
        if !pose.targets_encoded
            || tw == 0
            || th == 0
            || armed.viewport != (tw, th)
            || armed.total_instances != self.count
            || armed.format != self.format
            || armed.srgb_blend != self.srgb_blend
            || armed.atlas_epoch != atlas_epoch
            || armed.binding_epoch != binding_epoch
            || !self.layers.plan_is_empty()
            || !self.effects.is_empty()
            || self.has_backdrop_blur()
            || self.has_active_surfaces()
            || pose.chrome_resident.iter().any(Option::is_some)
            || armed.fade_count != 0
            || pose.fade_resident.iter().any(Option::is_some)
        {
            return None;
        }

        // Dedicated unpinned uniform buffer: never touched by `copy_buffer_to_buffer` / staging,
        // so `queue.write_buffer` before `create_command_encoder` stays on Metal's write-ahead path.
        let projection_buf = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("retained pose lease projection"),
            size: POSE_PROJECTION_UNIFORM_BYTES,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let (layout, globals, spatial, sampler) = (&self.bind_layout, &self.globals, &self.spatial_buf, &self.image_sampler);
        let outlines = self.uber.outlines();
        let make_pose_bind =
            |atlas: &rune_gpu::Texture, image: &rune_gpu::Texture, is_image: bool, mip: u32| {
                let target = Some(&projection_buf);
                if is_image {
                    Self::image_bind_group_mip(
                        device, layout, globals, spatial, outlines, atlas, image, sampler, target, mip,
                    )
                } else {
                    Self::bind_group(
                        device, layout, globals, spatial, outlines, atlas, image, sampler, target,
                    )
                }
            };
        let pose_base_bind = make_pose_bind(&self.atlas, &self.stand_in, false, 0);
        let mut pose_image_binds: Vec<Option<rune_gpu::BindGroup>> = Vec::new();
        let mut pose_glyph_binds: Vec<Option<rune_gpu::BindGroup>> = Vec::new();
        let retained_range = armed.retained_start..armed.retained_end;
        let start = self
            .image_batches
            .partition_point(|(b, _)| b.end <= retained_range.start);
        for (_, kind) in self.image_batches[start..]
            .iter()
            .take_while(|(b, _)| b.start < retained_range.end)
        {
            let (binds, page, atlas, image, is_image, mip) = match *kind {
                BatchBind::Image(page) => match self.images.get(page) {
                    Some(Some((texture, _))) => {
                        let mip = self
                            .uploads
                            .block_images
                            .mip_levels
                            .get(page)
                            .copied()
                            .unwrap_or(0);
                        (&mut pose_image_binds, page, &*self.atlas, &**texture, true, mip)
                    }
                    _ => continue,
                },
                BatchBind::Glyph(page) => match self.atlas_pages.get(page) {
                    Some((texture, _)) => {
                        (&mut pose_glyph_binds, page, &**texture, &**texture, false, 0)
                    }
                    None => continue,
                },
            };
            if binds.len() <= page {
                binds.resize_with(page + 1, || None);
            }
            if binds[page].is_none() {
                binds[page] = Some(make_pose_bind(atlas, image, is_image, mip));
            }
        }

        let frame_pipeline = self.draw_pipeline(self.format, None);
        let lcd_pipeline = self.lcd.uber();
        let lcd_atlas_pipeline = self.lcd.atlas();
        let is_lcd_pass = lcd_pipeline.is_some_and(|lcd| std::ptr::eq(frame_pipeline, lcd));
        let pinned_enabled = can_use_pinned(
            std::ptr::eq(frame_pipeline, &self.pipeline),
            is_lcd_pass,
            true,
            true,
        );
        let image_binds = self
            .images
            .iter()
            .map(|slot| slot.as_ref().map(|(_, b)| b.clone()))
            .collect();
        let glyph_binds = self.atlas_pages.iter().map(|(_, b)| b.clone()).collect();

        Some(PoseLeaseEncoder {
            device: device.clone(),
            queue: queue.clone(),
            armed,
            instances_buf: self.instances.buffer().clone(),
            projection_buf,
            base_bind: self.bind_group.clone(),
            image_binds,
            glyph_binds,
            pose_base_bind,
            pose_image_binds,
            pose_glyph_binds,
            main_pipeline: self.pipeline.clone(),
            frame_pipeline: frame_pipeline.clone(),
            lcd_pipeline: lcd_pipeline.cloned(),
            lcd_atlas_pipeline: lcd_atlas_pipeline.cloned(),
            is_lcd_pass,
            pinned_enabled,
            pinned: self.pinned.clone(),
            kinds: self.kinds.clone(),
            image_batches: self.image_batches.clone(),
            span_run_policy: self.span_run_policy,
            ground: self.ground,
            vertex_entry_is_vs: self.vertex_entry == "vs",
            target_size: [tw, th],
            format: self.format,
            view_format: (self.format != surface_format).then_some(self.format),
            clear_color,
        })
    }
}

impl PoseLeaseEncoder {
    /// Returns the armed layout metadata pinned by this encoder snapshot.
    #[inline]
    pub fn armed_layout(&self) -> ArmedGpuLayout {
        self.armed
    }

    /// Target drawable size in device pixels pinned by this snapshot.
    #[inline]
    pub fn target_size(&self) -> [u32; 2] {
        self.target_size
    }

    /// Creates the matching view on `texture` and encodes + submits `plan`.
    #[inline]
    pub fn encode_to_texture(&self, texture: &rune_gpu::Texture, plan: &PosePlan) -> bool {
        if !rune_core::render_used::retained_layer_used() {
            return false;
        }
        let view = texture.create_view(&rune_gpu::TextureViewDescriptor {
            format: self.view_format,
            ..Default::default()
        });
        self.encode_to_view_cold(&view, plan)
    }

    /// Encodes and submits one `PoseOnly` frame matching `plan` into `view`.
    ///
    /// Returns `false` without submitting if `plan` disagrees with the armed layout, carries
    /// non-zero scroll chrome (`chrome_count != 0`), or targets a non-mip-0 view.
    #[inline]
    pub fn encode_to_view(&self, view: &rune_gpu::TextureView, plan: &PosePlan) -> bool {
        if !rune_core::render_used::retained_layer_used() {
            return false;
        }
        self.encode_to_view_cold(view, plan)
    }

    #[cold]
    #[inline(never)]
    fn encode_to_view_cold(&self, view: &rune_gpu::TextureView, plan: &PosePlan) -> bool {
        if plan.chrome_count != 0 || plan.fade_count != 0 || self.armed.fade_count != 0
            || plan.layer_id != self.armed.layer_id
            || plan.content_key != self.armed.content_key
            || plan.prefix_end != self.armed.prefix_end
            || plan.retained_start != self.armed.retained_start
            || plan.retained_end != self.armed.retained_end
            || plan.total_instances != self.armed.total_instances
            || !plan.projection.iter().all(|v| v.is_finite())
            || plan.projection[2] != 0.0
            || !plan.has_valid_stationary_spans()
        {
            return false;
        }
        let tex = view.texture();
        if tex.mip_level_count() != 1 {
            return false;
        }

        // Write projection uniform strictly BEFORE `create_command_encoder` so Metal's `recording`
        // counter stays 0 and `write_ahead` swaps/reuses idle spares without a blit encoder.
        let proj_bytes: [u8; 16] = bytemuck::cast(plan.projection);
        self.queue.write_buffer(&self.projection_buf, 0, &proj_bytes);

        let mut encoder = self
            .device
            .create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
                label: Some("frame-pose-lease"),
            });
        let clear = rune_gpu::Color {
            r: f64::from(self.clear_color[0]),
            g: f64::from(self.clear_color[1]),
            b: f64::from(self.clear_color[2]),
            a: f64::from(self.clear_color[3]),
        };
        let load = rune_gpu::LoadOp::Clear(clear);
        let [vw, vh] = self.target_size;
        let pass_target = PassTarget {
            renderer_format: self.format,
            pass_format: self.format,
            tex_format: tex.format(),
            viewport: (vw, vh),
            tex_size: (tex.width(), tex.height()),
            plain_tex: tex.dimension() == rune_gpu::TextureDimension::D2
                && tex.sample_count() == 1
                && tex.mip_level_count() == 1,
        };
        let prefix = cleared_ground_range(
            self.ground,
            self.armed.srgb_blend,
            pass_target,
            false,
            self.vertex_entry_is_vs,
            &load,
            0..plan.prefix_end,
        );
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("frame-pose-lease"),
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
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let unscaled_viewport = pass::apply_subrect_viewport(&mut pass, view, self.target_size);
            if vw > 0 && vh > 0 {
                let (cw, ch) = (vw.min(tex.width()), vh.min(tex.height()));
                if !prefix.is_empty() {
                    self.draw_span(&mut pass, prefix, PoseBindMode::Normal, unscaled_viewport);
                }
                let opaque_safe_pose = unscaled_viewport
                    && plan.projection[0].fract() == 0.0
                    && plan.projection[1].fract() == 0.0;
                let [sx, sy, sw, sh] = plan.scissor_px;
                let x0 = sx.min(cw);
                let y0 = sy.min(ch);
                let x1 = sx.saturating_add(sw).min(cw);
                let y1 = sy.saturating_add(sh).min(ch);
                if plan.retained_start < plan.retained_end && x1 > x0 && y1 > y0 {
                    pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                    super::encode::for_each_retained_subspan(
                        plan,
                        opaque_safe_pose,
                        unscaled_viewport,
                        |range, mode, opaque_safe| {
                            self.draw_span(&mut pass, range, mode, opaque_safe);
                        },
                    );
                    pass.set_scissor_rect(0, 0, cw, ch);
                }
                if plan.retained_end < plan.total_instances {
                    self.draw_span(
                        &mut pass,
                        plan.retained_end..plan.total_instances,
                        PoseBindMode::Normal,
                        unscaled_viewport,
                    );
                }
            }
        }
        let _ = self.queue.submit([encoder.finish()]);
        true
    }

    fn draw_span(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        range: Range<u32>,
        mode: PoseBindMode,
        opaque_safe: bool,
    ) {
        if range.is_empty() {
            return;
        }
        let lcd_atlas_pipeline = self.lcd_atlas_pipeline.as_ref();
        #[cfg(feature = "frame-profile")]
        let lcd_atlas_pipeline =
            lcd_atlas_pipeline.filter(|_| crate::pinned_forced() != Some(false));
        let pinned = self.pinned.as_deref().and_then(|p| {
            let mut ready = pinned_mask(p);
            if !opaque_safe {
                ready[variant::PINNED_SLOT_RECT_OPAQUE] = false;
            }
            (self.pinned_enabled && has_draw_pinned(ready)).then_some((p, ready))
        });
        #[cfg(feature = "frame-profile")]
        let pinned = pinned.filter(|_| crate::pinned_forced() != Some(false));
        let pinned_slice = pinned.map(|(p, _)| p);
        let pinned_ready = pinned.map(|(_, ready)| ready);
        #[cfg(not(feature = "frame-profile"))]
        let force_split = false;
        #[cfg(feature = "frame-profile")]
        let force_split = crate::pinned_forced() == Some(true);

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
                pass.set_vertex_buffer(0, self.instances_buf.slice(..));
                vertex_bound = true;
            }
            let bind_opt = match (mode, *bind_kind) {
                (PoseBindMode::Normal, BatchBind::Image(page)) => Some(
                    self.image_binds
                        .get(page)
                        .and_then(Option::as_ref)
                        .unwrap_or(&self.base_bind),
                ),
                (PoseBindMode::Normal, BatchBind::Glyph(page)) => {
                    crate::draw::runs::resolve_glyph_bind(
                        self.glyph_binds.get(page),
                        &self.base_bind,
                        crate::draw::runs::span_has_glyph(&self.kinds, span.clone()),
                        page,
                    )
                }
                (PoseBindMode::RetainedPose, BatchBind::Image(page)) => Some(
                    self.pose_image_binds
                        .get(page)
                        .and_then(Option::as_ref)
                        .unwrap_or(&self.pose_base_bind),
                ),
                (PoseBindMode::RetainedPose, BatchBind::Glyph(page)) => {
                    crate::draw::runs::resolve_glyph_bind(
                        self.pose_glyph_binds.get(page).and_then(Option::as_ref),
                        &self.pose_base_bind,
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
                self.is_lcd_pass,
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
                            self.lcd_pipeline.as_ref().unwrap_or(&self.frame_pipeline)
                        }
                    };
                    let pipeline = match (pinned_slice, slot) {
                        (None, RunPipeline::General) if self.is_lcd_pass => &self.main_pipeline,
                        (None, RunPipeline::Lcd) => resolve_lcd(&run),
                        (None, _) => &self.frame_pipeline,
                        (Some(p), RunPipeline::PinnedRect) => p
                            .get(variant::PINNED_SLOT_RECT)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.main_pipeline),
                        (Some(p), RunPipeline::PinnedRectFast) => p
                            .get(variant::PINNED_SLOT_RECT_FAST)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.main_pipeline),
                        (Some(p), RunPipeline::PinnedRectOpaque) => p
                            .get(variant::PINNED_SLOT_RECT_OPAQUE)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.main_pipeline),
                        (Some(p), RunPipeline::PinnedShadow) => p
                            .get(variant::PINNED_SLOT_SHADOW)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.main_pipeline),
                        (Some(p), RunPipeline::PinnedGlyph) => p
                            .get(variant::PINNED_SLOT_GLYPH)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.main_pipeline),
                        (Some(p), RunPipeline::PinnedGlyphAtlas) => p
                            .get(variant::PINNED_SLOT_GLYPH_ATLAS)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.main_pipeline),
                        (Some(p), RunPipeline::PinnedImage) => p
                            .get(variant::PINNED_SLOT_IMAGE)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.main_pipeline),
                        (Some(p), RunPipeline::PinnedImageFast) => p
                            .get(variant::PINNED_SLOT_IMAGE_FAST)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.main_pipeline),
                        (Some(p), RunPipeline::PinnedTriangle) => p
                            .get(variant::PINNED_SLOT_TRIANGLE)
                            .and_then(Option::as_ref)
                            .unwrap_or(&self.main_pipeline),
                        (Some(_), RunPipeline::General) => &self.main_pipeline,
                        (Some(_), RunPipeline::Lcd) => resolve_lcd(&run),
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
}