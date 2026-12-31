//! Offscreen strip capture (Pass 0), fade-axis blur (Pass 1), and main-pass composite
//! (interior + Pass 2 cross-axis blur & fade + exempt sticky subtrees).

use crate::layers::drop_shadow::encode::LayersDropShadowEncodeLayerFxExt as _;
use crate::layers::fx_ext::LayersCutoutFxExt as _;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_alloc::SmallBuf;

use super::super::encode::TargetEncodeSync;
use super::super::plan::Disposition;
use super::super::{LayersFxSlotExt as _, Target};
use super::gpu::{StripTarget, scissor_for_rect};
use super::{
    ChildCompositeSpec, ScrollFadeExemptRange, clamp_scissor_rect, intersect_scissor_rects,
    scissor_for_rect_bounded, strip_sync_busy, validated_strip_extent,
};
use crate::{ActivePass, BatchBind, BlendMode, EffectBackdropHook, NO_CLIP};

impl LayersScrollFadeBlurEncodeFxExt for crate::Renderer {
    /// Encodes Pass 0 (source capture into `src`) and Pass 1 (fade-axis blur into `tmp`) for every
    /// active non-skipped strip of `layer_index`.
    fn encode_scroll_fade_blur_layer(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        layer_index: usize,
        first: &mut bool,
        timestamps: Option<&rune_gpu::RenderPassTimestampWrites<'_>>,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let Some(active) = fx.scroll_fade_blur.get(layer_index) else { return };
        let Some(pipelines) = fx.scroll_fade_blur.pipelines.as_ref() else { return };
        let layer_fmt = self.layer_format();
        let pass1_pipeline = pipelines.get_pass1(layer_fmt);
        let l = fx.plan[layer_index];
        let mut recorded: SmallBuf<(Arc<TargetEncodeSync>, u64), 4> = SmallBuf::new();
        for (edge, slot) in active.strips.iter().enumerate() {
            let Some(st) = slot else { continue };
            if st.skip_render {
                // Register the read dependency while `encoder` has no active render pass (Metal
                // rejects `on_submitted_work_done` while a pass is open) so later prepares allocate
                // a fresh strip instead of overwriting this strip's textures, uniforms, or quad.
                if st.tmp.width() > 0 && st.tmp.height() > 0 {
                    self.layers
                        .encode_tracker
                        .record_reader(encoder, Arc::clone(&st.src.encode_sync));
                }
                continue;
            }
            let Some(pass1_pipeline) = pass1_pipeline else { continue };
            let src_size = [st.src.texture.width(), st.src.texture.height()];
            let tmp_tex_size = [st.tmp.width(), st.tmp.height()];
            let Some(cap_size) = validated_strip_extent(st.geom.cap_rect, src_size) else { continue };
            let Some(tmp_size) = validated_strip_extent(st.geom.tmp_rect, tmp_tex_size) else { continue };
            let (cap_w, cap_h) = (cap_size[0] as f32, cap_size[1] as f32);
            {
                self.frame_draw_counters.add_pass();
                let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: Some("scroll fade blur capture"),
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &st.src.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations {
                            load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                            store: rune_gpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: if *first {
                        timestamps.filter(|t| t.beginning_of_pass_write_index.is_some()).map(|t| {
                            rune_gpu::RenderPassTimestampWrites {
                                query_set: t.query_set,
                                beginning_of_pass_write_index: t.beginning_of_pass_write_index,
                                end_of_pass_write_index: None,
                            }
                        })
                    } else {
                        None
                    },
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                *first = false;
                pass.set_viewport(0.0, 0.0, cap_w, cap_h, 0.0, 1.0);
                let origin = [st.geom.cap_rect[0], st.geom.cap_rect[1]];
                let size = cap_size;
                let edge_bit = 1u8 << edge;
                self.draw_strip_range(
                    &mut pass,
                    layer_fmt,
                    l.begin + 1..l.end,
                    layer_index,
                    st,
                    &active.exempt_ranges,
                    edge_bit,
                    origin,
                    size,
                    None,
                );
            }
            let (tmp_w, tmp_h) = (tmp_size[0] as f32, tmp_size[1] as f32);
            {
                self.frame_draw_counters.add_pass();
                let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: Some("scroll fade blur pass1"),
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &st.tmp_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations {
                            load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                            store: rune_gpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_viewport(0.0, 0.0, tmp_w, tmp_h, 0.0, 1.0);
                pass.set_pipeline(pass1_pipeline);
                pass.set_bind_group(0, &st.pass1_bind, &[]);
                self.frame_draw_counters.add_draws(1);
                pass.draw(0..3, 0..1);
            }
            let seq = self.layers.encode_tracker.alloc_seq();
            st.src.encode_sync.on_record(seq);
            recorded.push((Arc::clone(&st.src.encode_sync), seq));
        }
        if !recorded.is_empty() {
            self.layers.encode_tracker.record_encoder_buf(encoder, recorded);
        }
    }

    /// Draws a `Disposition::ScrollFadeBlur` scope into `pass`:
    /// 1. Unblurred interior drawn directly with exact integer scissor (skipping exempt sticky ranges).
    /// 2. Each active blurred strip composited with Pass 2 (cross-axis progressive Gaussian + fade alpha).
    /// 3. Any nested exempt sticky ranges painted sharp above the blurred strips.
    fn draw_scroll_fade_blur_layer(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        layer_index: usize,
        target: Option<usize>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let l = fx.plan[layer_index];
        let Some(active) = fx.scroll_fade_blur.get(layer_index) else {
            self.draw_layer_range(pass, format, l.begin + 1..l.end, target, hook);
            return;
        };
        let (origin, raw_size) = self.target_frame(target);
        let size = active_pass_size(pass, raw_size);
        if size[0] == 0 || size[1] == 0 || !origin.iter().all(|v| v.is_finite()) {
            return;
        }
        let raw_outer = pass.scissor();
        let restore_outer = match raw_outer {
            Some(o) => match clamp_scissor_rect(o, size) {
                Some(c) => Some(c),
                None => return,
            },
            None => None,
        };
        let clamped_bound = match pass.bound() {
            Some(b) => match clamp_scissor_rect(b, size) {
                Some(c) => Some(c),
                None => return,
            },
            None => None,
        };
        if let (Some(o), Some(b)) = (restore_outer, clamped_bound)
            && intersect_scissor_rects(o, b).is_none()
        {
            return;
        }
        if restore_outer != raw_outer {
            pass.set_scissor(restore_outer, size);
        }

        // 1. Direct sharp interior (zero offscreen texture for the middle of the viewport).
        if let Some(int_rect) = active.layout.interior
            && let Some(int_scissor) = scissor_for_rect_bounded(int_rect, origin, size, restore_outer, clamped_bound)
        {
            pass.set_scissor(Some(int_scissor), size);
            for_each_non_exempt_span(l.begin + 1..l.end, &active.exempt_ranges, None, |span| {
                self.draw_layer_range(pass, format, span, target, hook);
            });
            pass.set_scissor(restore_outer, size);
        }

        // 2. Blurred strip composites (cross-axis Gaussian + `clip_alpha_stops` after blur).
        let blend_mode = if !l.blend_mode.is_normal() {
            l.blend_mode
        } else {
            BlendMode::from(self.layer_blend(target))
        };
        if let Some(pipelines) = fx.scroll_fade_blur.pipelines.as_ref()
            && let Some(pipeline) = pipelines.get_pass2(format, blend_mode)
        {
            let pass_tracked = pass.has_tracked_encoder();
            let mut any_borrowed = false;
            for st in active.strips.iter().flatten() {
                if st.tmp.width() == 0
                    || st.tmp.height() == 0
                    || scissor_for_rect_bounded(
                        st.geom.vis_rect,
                        origin,
                        size,
                        restore_outer,
                        clamped_bound,
                    )
                    .is_none()
                {
                    continue;
                }
                let Some(quad_slice) = fx.scroll_fade_blur.quad_slice(st.quad_slot) else {
                    continue;
                };
                // Reader tracking for `st.skip_render` runs in `encode_scroll_fade_blur_layer`
                // before the pass opens (`Borrowed` has no encoder, and Metal locks `encoder` while
                // `Owned`'s render pass is active). External `draw_range` passes carry
                // `tracked_encoder = false` (and draws on an encoder that did not encode the strip
                // have an idle `encode_sync`), so latch `borrowed_read` to rotate on next prepare;
                // overlapping tracked encoders are separated via `outstanding_encoders` in prepare.
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &st.composite, &[]);
                pass.set_bind_group(1, &st.pass2_bind, &[]);
                pass.set_vertex_buffer(0, quad_slice);
                self.frame_draw_counters.add_draws(1);
                pass.draw(0..4, 0..1);
                if !pass_tracked || !strip_sync_busy(&st.src.encode_sync) {
                    st.borrowed_read.store(true, Ordering::Release);
                    any_borrowed = true;
                }
            }
            if any_borrowed {
                fx.scroll_fade_blur.borrowed_read_pending.store(true, Ordering::Release);
            }
        } else {
            debug_assert!(false, "prepared scroll fade blur composite pipeline");
        }

        // 3. Nested exempt sticky subtrees painted sharp on top of the blurred strips.
        if !active.exempt_ranges.is_empty() {
            let vp = active.layout.viewport_bounds;
            for ex in &active.exempt_ranges {
                let mut clip = vp;
                if (ex.edge_mask & (1 << 0)) == 0 && let Some(s) = active.layout.strips[0] {
                    clip[0] = clip[0].max(s.vis_rect[2]);
                }
                if (ex.edge_mask & (1 << 1)) == 0 && let Some(s) = active.layout.strips[1] {
                    clip[1] = clip[1].max(s.vis_rect[3]);
                }
                if (ex.edge_mask & (1 << 2)) == 0 && let Some(s) = active.layout.strips[2] {
                    clip[2] = clip[2].min(s.vis_rect[0]);
                }
                if (ex.edge_mask & (1 << 3)) == 0 && let Some(s) = active.layout.strips[3] {
                    clip[3] = clip[3].min(s.vis_rect[1]);
                }
                if let Some(sc) = scissor_for_rect_bounded(clip, origin, size, restore_outer, clamped_bound) {
                    pass.set_scissor(Some(sc), size);
                    self.draw_layer_range(pass, format, ex.start..ex.end, target, hook);
                    pass.set_scissor(restore_outer, size);
                }
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersScrollFadeBlurEncodeFxExt {
    fn encode_scroll_fade_blur_layer(&self, p0: &mut rune_gpu::CommandEncoder, p1: usize, p2: &mut bool, p3: Option<&rune_gpu::RenderPassTimestampWrites<'_>>);
    fn draw_scroll_fade_blur_layer(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: usize, p3: Option<usize>, p4: &mut EffectBackdropHook<'_>);
}

impl LayersScrollFadeBlurEncodePrivFxExt for crate::Renderer {

    #[allow(clippy::too_many_arguments)]
    fn draw_strip_range(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        range: Range<u32>,
        layer_index: usize,
        st: &StripTarget,
        exempt: &[ScrollFadeExemptRange],
        edge_bit: u8,
        origin: [f32; 2],
        size: [u32; 2],
        outer_scissor: Option<[u32; 4]>,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let mut cursor = range.start;
        let plan_start = fx.plan.partition_point(|l| l.begin < range.start);
        for (offset, l) in fx.plan[plan_start..].iter().enumerate() {
            let child_idx = plan_start + offset;
            if l.begin >= range.end {
                break;
            }
            if l.begin < cursor {
                continue;
            }
            for_each_non_exempt_span(cursor..l.begin, exempt, Some(edge_bit), |span| {
                self.draw_strip_instances(pass, format, span, layer_index, &st.src, range.end);
            });
            if !is_range_exempt(l.begin..l.end + 1, exempt, Some(edge_bit)) {
                let disp = fx.planner.dispositions.get(child_idx).copied().unwrap_or(Disposition::Skip);
                match disp {
                    Disposition::Render { .. } | Disposition::Cached { .. } => {
                        let child_bg = fx.targets[child_idx].as_ref().and_then(|t| {
                            let spec = ChildCompositeSpec::for_target(
                                t,
                                l.fade_stops,
                                &self.globals,
                                self.layers.bindings,
                                fx.slabs.generation(),
                                st.src.slab_slot.index(),
                                fx.slabs.projection_binding(st.src.slab_slot.index()),
                                &self.image_sampler,
                                fx.mip_sampler.as_ref(),
                                &self.bind_layout,
                            );
                            st.child_composites
                                .iter()
                                .find(|e| e.child_idx == child_idx && e.key.matches(&spec))
                                .map(|entry| (t, entry.bind_group_for(t)))
                        });
                        if let Some((t, bg)) = child_bg {
                            let blend_mode = if !l.blend_mode.is_normal() {
                                l.blend_mode
                            } else {
                                BlendMode::from(self.layer_blend(Some(layer_index)))
                            };
                            let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index()) else {
                                cursor = l.end + 1;
                                continue;
                            };
                            if l.drop_shadow.is_some() {
                                self.frame_draw_counters.add_draws(1);
                                self.draw_drop_shadow_pass_with_bind(pass, format, blend_mode, t, bg, child_idx);
                            } else if let Some(mb_idx) = l.motion_blur
                                && let Some(cache) = fx.motion_blur.as_ref()
                                && let Some(p) = cache.get(format, blend_mode)
                            {
                                pass.set_pipeline(p);
                                pass.set_bind_group(0, bg, &[]);
                                pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(mb_idx)]);
                                pass.set_vertex_buffer(0, quad);
                                self.frame_draw_counters.add_draws(1);
                                pass.draw(0..4, 0..1);
                            } else if let Some(mask_idx) = l.mask
                                && let Some(cache) = fx.mask.as_ref()
                                && let Some(p) = cache.get(format, blend_mode)
                            {
                                pass.set_pipeline(p);
                                pass.set_bind_group(0, bg, &[]);
                                pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(mask_idx)]);
                                pass.set_vertex_buffer(0, quad);
                                self.frame_draw_counters.add_draws(1);
                                pass.draw(0..4, 0..1);
                            } else if (l.uses_filtered_composite() || matches!(l.turn, Some(crate::LayerTransform::Affine(_) | crate::LayerTransform::Perspective(_))))
                                && let Some(p) = crate::layers::filter::lookup_pipeline(fx, format, blend_mode, l.uses_filtered_composite())
                            {
                                pass.set_pipeline(p);
                                pass.set_bind_group(0, bg, &[]);
                                pass.set_vertex_buffer(0, quad);
                                self.frame_draw_counters.add_draws(1);
                                pass.draw(0..4, 0..1);
                            } else if !l.blend_mode.is_normal()
                                && let Some((_, _, p)) = fx.blend_pipelines.iter().find(|(f, m, _)| *f == format && *m == blend_mode)
                            {
                                pass.set_pipeline(p);
                                pass.set_bind_group(0, bg, &[]);
                                pass.set_vertex_buffer(0, quad);
                                self.frame_draw_counters.add_draws(1);
                                pass.draw(0..4, 0..1);
                            } else {
                                let p = self.layer_composite_pipeline(format);
                                pass.set_pipeline(p);
                                pass.set_bind_group(0, bg, &[]);
                                pass.set_vertex_buffer(0, quad);
                                self.frame_draw_counters.add_draws(1);
                                pass.draw(0..4, 0..1);
                            }
                        }
                    }
                    Disposition::InlineCutout(slot) => {
                        self.draw_inline_cutout_strip(pass, format, slot, &st.src);
                    }
                    Disposition::Inline => {
                        if l.clip != NO_CLIP {
                            if let Some(next) = scissor_for_rect(l.clip, origin, size, outer_scissor) {
                                pass.set_scissor_rect(next[0], next[1], next[2], next[3]);
                                self.draw_strip_range(
                                    pass, format, l.begin + 1..l.end, layer_index, st, exempt,
                                    edge_bit, origin, size, Some(next),
                                );
                                let [rx, ry, rw, rh] = outer_scissor
                                    .and_then(|o| clamp_scissor_rect(o, size))
                                    .unwrap_or([0, 0, size[0], size[1]]);
                                pass.set_scissor_rect(rx, ry, rw, rh);
                            }
                        } else {
                            self.draw_strip_range(
                                pass, format, l.begin + 1..l.end, layer_index, st, exempt,
                                edge_bit, origin, size, outer_scissor,
                            );
                        }
                    }
                    Disposition::Skip | Disposition::InlineErase | Disposition::Tiled { .. } | Disposition::ScrollFadeBlur { .. } | Disposition::BlurAtlas { .. } => {}
                }
            }
            cursor = l.end + 1;
        }
        for_each_non_exempt_span(cursor..range.end, exempt, Some(edge_bit), |span| {
            self.draw_strip_instances(pass, format, span, layer_index, &st.src, range.end);
        });
    }

    fn draw_strip_instances(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        range: Range<u32>,
        layer_index: usize,
        target: &Target,
        cull_end: u32,
    ) {
        if range.is_empty() {
            return;
        }
        let cull_active = !self.uploads.occlusion.is_empty();
        let pipeline = self.draw_pipeline(format, Some(layer_index));
        let mut pipeline_bound = false;
        let mut bound_group: Option<BatchBind> = None;
        let mut vertex_bound = false;
        let mut local_draws: u32 = 0;
        let mut batch_idx = self.image_batches.partition_point(|(batch, _)| batch.end <= range.start);
        while batch_idx < self.image_batches.len() {
            let (batch, bind_kind) = &self.image_batches[batch_idx];
            if batch.start >= range.end {
                break;
            }
            let span = batch.start.max(range.start)..batch.end.min(range.end);
            let bind = match *bind_kind {
                BatchBind::Image(page) => {
                    target.images.get(page).and_then(Option::as_ref).unwrap_or(&target.base)
                }
                BatchBind::Glyph(page) => {
                    let Some(b) = crate::draw::runs::resolve_glyph_bind(
                        target.glyphs.get(page).and_then(Option::as_ref),
                        &target.base,
                        crate::draw::runs::span_has_glyph(&self.kinds, span.clone()),
                        page,
                    ) else {
                        if batch.end <= range.end {
                            batch_idx += 1;
                            continue;
                        }
                        break;
                    };
                    b
                }
            };
            let mut draw_vis = |vis: Range<u32>| {
                if !pipeline_bound {
                    pass.set_pipeline(pipeline);
                    pipeline_bound = true;
                }
                if !vertex_bound {
                    pass.set_vertex_buffer(0, self.instances.slice(..));
                    vertex_bound = true;
                }
                if bound_group != Some(*bind_kind) {
                    pass.set_bind_group(0, bind, &[]);
                    bound_group = Some(*bind_kind);
                }
                local_draws = local_draws.saturating_add(1);
                pass.draw(0..4, vis);
            };
            if cull_active {
                self.uploads.occlusion.for_each_visible(span, cull_end, draw_vis);
            } else {
                draw_vis(span);
            }
            if batch.end <= range.end {
                batch_idx += 1;
            } else {
                break;
            }
        }
        self.frame_draw_counters.add_draws(local_draws);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersScrollFadeBlurEncodePrivFxExt {
    fn draw_strip_range(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: usize, p4: &StripTarget, p5: &[ScrollFadeExemptRange], p6: u8, p7: [f32; 2], p8: [u32; 2], p9: Option<[u32; 4]>);
    fn draw_strip_instances(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: Range<u32>, p3: usize, p4: &Target, p5: u32);
}

#[inline]
fn active_pass_size(pass: &ActivePass<'_, '_>, size: [u32; 2]) -> [u32; 2] {
    match pass {
        ActivePass::Owned(owned) => {
            let t = owned.view.texture();
            [size[0].min(t.width()), size[1].min(t.height())]
        }
        ActivePass::Borrowed { .. } | ActivePass::Parked => size,
    }
}

/// Exact GPU resource-identity key for a cached strip child-composite `BindGroup`.
///
/// Stores ref-counted GPU handles alongside monotonic layer, binding, and slab generations so
/// recycled allocator slots or raw pointers cannot alias a replacement texture, uniform buffer,
/// projection slab, sampler, or bind-group layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildCompositeKey {
    pub target_identity: u64,
    pub bindings: u64,
    pub slab_gen: u64,
    pub src_slab_slot: u32,
    pub proj_offset: Option<u64>,
    pub used_custom_globals: bool,
    pub texture: rune_gpu::Texture,
    pub globals: rune_gpu::Buffer,
    pub proj_buffer: Option<rune_gpu::Buffer>,
    pub sampler: rune_gpu::Sampler,
    pub mip_sampler: Option<rune_gpu::Sampler>,
    pub layout: rune_gpu::BindGroupLayout,
}

impl ChildCompositeKey {
    #[inline]
    pub(super) fn from_spec(spec: &ChildCompositeSpec<'_>) -> Self {
        Self {
            target_identity: spec.target_identity,
            bindings: spec.bindings,
            slab_gen: spec.slab_gen,
            src_slab_slot: spec.src_slab_slot,
            proj_offset: spec.proj_offset,
            used_custom_globals: spec.used_custom_globals,
            texture: spec.texture.clone(),
            globals: spec.globals.clone(),
            proj_buffer: spec.proj_buffer.cloned(),
            sampler: spec.sampler.clone(),
            mip_sampler: spec.mip_sampler.cloned(),
            layout: spec.layout.clone(),
        }
    }

    #[inline]
    pub(super) fn matches(&self, spec: &ChildCompositeSpec<'_>) -> bool {
        self.target_identity == spec.target_identity
            && self.bindings == spec.bindings
            && self.slab_gen == spec.slab_gen
            && self.src_slab_slot == spec.src_slab_slot
            && self.proj_offset == spec.proj_offset
            && self.used_custom_globals == spec.used_custom_globals
            && self.texture == *spec.texture
            && self.globals == *spec.globals
            && self.proj_buffer.as_ref() == spec.proj_buffer
            && self.sampler == *spec.sampler
            && self.mip_sampler.as_ref() == spec.mip_sampler
            && self.layout == *spec.layout
    }
}

/// Cached projection-rebound composite `BindGroup`(s) for one direct isolated child layer
/// overlapping a blurred strip's capture rect.
pub struct ChildComposite {
    pub child_idx: usize,
    pub key: ChildCompositeKey,
    pub bind_group: rune_gpu::BindGroup,
    pub bind_group_mip0: Option<rune_gpu::BindGroup>,
    pub(super) used: bool,
}

impl ChildComposite {
    /// Returns the full-mip bind group when `target` has `mip_level_count > 1` and `mips_valid`,
    /// otherwise the mip-0 bind group (matching `layers::filter::composite_bg`).
    #[inline]
    pub(crate) fn bind_group_for(&self, target: &Target) -> &rune_gpu::BindGroup {
        super::super::filter::select_composite_bg(
            &self.bind_group,
            self.bind_group_mip0.as_ref(),
            target.texture.mip_level_count(),
            &target.mips_valid,
        )
    }
}

#[inline]
pub(super) fn trim_child_composites(entries: &mut Vec<ChildComposite>) {
    if entries.capacity() > 16 && entries.len().saturating_mul(4) <= entries.capacity() {
        entries.shrink_to(entries.len().max(8));
    }
}

/// Calls `f` on every sub-range of `range` not excluded by `exempt` (optionally filtered by
/// `edge_bit`). Assumes `exempt` is sorted by `start` and non-overlapping.
pub fn for_each_non_exempt_span(
    range: Range<u32>,
    exempt: &[ScrollFadeExemptRange],
    edge_bit: Option<u8>,
    mut f: impl FnMut(Range<u32>),
) {
    if range.is_empty() {
        return;
    }
    if exempt.is_empty() {
        f(range);
        return;
    }
    let mut cursor = range.start;
    for ex in exempt {
        if let Some(bit) = edge_bit
            && (ex.edge_mask & bit) == 0
        {
            continue;
        }
        if ex.end <= cursor {
            continue;
        }
        if ex.start >= range.end {
            break;
        }
        if ex.start > cursor {
            f(cursor..ex.start);
        }
        cursor = cursor.max(ex.end);
    }
    if cursor < range.end {
        f(cursor..range.end);
    }
}

pub fn is_range_exempt(range: Range<u32>, exempt: &[ScrollFadeExemptRange], edge_bit: Option<u8>) -> bool {
    exempt.iter().any(|ex| {
        edge_bit.is_none_or(|b| (ex.edge_mask & b) != 0) && ex.start <= range.start && ex.end >= range.end
    })
}
