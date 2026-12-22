//! GPU command encoding for depth-ordered batched blur-atlas capture (including `ChildLayer`,
//! `InlineCutout`, `NestedChild`, and delayed-only cohort clears), always-immutable sharp
//! `page.texture` with strictly 0 (Small) / 1 (Direct-H) / 3 (Reduced) blur passes, and
//! instanced main/parent-pass compositing.

use std::ops::Range;
use std::sync::Arc;
#[cfg(any(test, feature = "test-hooks"))]
use std::sync::atomic::Ordering;

use rune_alloc::SmallBuf;

use super::super::encode::TargetEncodeSync;
use super::super::fx_ext::{
    LayersCutoutFxExt as _, LayersDropShadowEncodeFxExt as _, LayersMaskFxExt as _,
    LayersMotionBlurGpuFxExt as _,
};
use super::super::*;
use super::{ATLAS_PARENT_ID, BlurCompositeSource, CaptureCmd, PageCaptureMode};

impl LayersBlurAtlasEncodeFxExt for crate::Renderer {
    /// Encodes all active blur-atlas pages at nesting `depth` with O(pages) state switches.
    /// Never writes blur passes back into `page.view`, keeping `page.texture` an immutable sharp
    /// capture cache across every configuration.
    fn encode_blur_atlas_depth(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        depth: u16,
        first: &mut bool,
        timestamps: Option<&rune_gpu::RenderPassTimestampWrites<'_>>,
        recorded_targets: &mut SmallBuf<(Arc<TargetEncodeSync>, u64), 8>,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        if !fx.blur_atlas.has_active() {
            return;
        }
        let Some(pipelines) = fx.blur_atlas.pipelines.as_ref() else {
            return;
        };
        let layer_fmt = self.layer_format();
        let Some(blur_pipeline) = pipelines.get_blur(layer_fmt) else {
            return;
        };
        let composite_pipeline = pipelines.get_composite(layer_fmt);
        let capture_pipeline = if layer_fmt == self.format {
            &self.pipeline
        } else {
            self.draw_pipeline(layer_fmt, None)
        };
        let additive_capture = self.layers.additive.as_ref().map(|(p, _)| p);

        for page in fx.blur_atlas.active_pages() {
            if page.depth != depth || (page.tiles.is_empty() && page.cohort_layout.is_empty()) {
                continue;
            }
            let run_capture = page.capture_mode != PageCaptureMode::Skip;
            let run_blur = !page.skip_blur && (page.direct_count > 0 || page.reduced_count > 0);
            if !run_capture && !run_blur {
                continue;
            }
            let page_w = page.active_size[0] as f32;
            let page_h = page.active_size[1] as f32;
            let full_scissor = [0, 0, page.active_size[0], page.active_size[1]];

            // Pass 0: Sharp capture (or initial clear for a delayed-only cohort page) into `page.view`.
            if run_capture {
                self.layer_encode_passes
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.frame_draw_counters.add_pass();
                #[cfg(any(test, feature = "test-hooks"))]
                if !page.tiles.is_empty() {
                    fx.blur_atlas
                        .capture_passes_encoded
                        .fetch_add(1, Ordering::Relaxed);
                }
                let load = match page.capture_mode {
                    PageCaptureMode::Incremental => rune_gpu::LoadOp::Load,
                    PageCaptureMode::Full | PageCaptureMode::Skip => {
                        rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT)
                    }
                };
                let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: Some("blur atlas capture"),
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view: &page.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations { load, store: rune_gpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: if *first {
                        timestamps.map(|t| rune_gpu::RenderPassTimestampWrites {
                            query_set: t.query_set,
                            beginning_of_pass_write_index: t.beginning_of_pass_write_index,
                            end_of_pass_write_index: None,
                        })
                    } else {
                        None
                    },
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                *first = false;
                pass.set_viewport(0.0, 0.0, page_w, page_h, 0.0, 1.0);
                if !page.capture_cmds.is_empty() {
                    let mut active_additive = false;
                    pass.set_pipeline(capture_pipeline);
                    #[cfg(any(test, feature = "test-hooks"))]
                    fx.blur_atlas
                        .encoded_pipeline_switches
                        .fetch_add(1, Ordering::Relaxed);
                    if let Some(vb) = page.vertices.capture_slice(..) {
                        pass.set_vertex_buffer(0, vb);
                    }
                    let mut bound_group: Option<BatchBind> = None;
                    let mut cur_scissor = full_scissor;
                    for cmd in &page.capture_cmds {
                        match *cmd {
                            CaptureCmd::Plain { bind, scissor, range, additive } => {
                                if additive != active_additive {
                                    let pipe = if additive {
                                        additive_capture.unwrap_or(capture_pipeline)
                                    } else {
                                        capture_pipeline
                                    };
                                    pass.set_pipeline(pipe);
                                    #[cfg(any(test, feature = "test-hooks"))]
                                    fx.blur_atlas
                                        .encoded_pipeline_switches
                                        .fetch_add(1, Ordering::Relaxed);
                                    active_additive = additive;
                                }
                                let bg = match bind {
                                    BatchBind::Image(p) => {
                                        page.capture.images.get(p).and_then(Option::as_ref).unwrap_or(&page.capture.base)
                                    }
                                    BatchBind::Glyph(p) => match page.capture.glyphs.get(p).and_then(Option::as_ref) {
                                        Some(bg) => bg,
                                        None => {
                                            debug_assert!(false, "missing blur-atlas glyph bind group for page {}", p + 1);
                                            continue;
                                        }
                                    },
                                };
                                if bound_group != Some(bind) {
                                    pass.set_bind_group(0, bg, &[]);
                                    #[cfg(any(test, feature = "test-hooks"))]
                                    fx.blur_atlas
                                        .encoded_bind_switches
                                        .fetch_add(1, Ordering::Relaxed);
                                    bound_group = Some(bind);
                                }
                                if cur_scissor != scissor {
                                    pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
                                    cur_scissor = scissor;
                                }
                                self.frame_draw_counters.add_draws(1);
                                pass.draw(0..4, range.0..range.1);
                            }
                            CaptureCmd::NestedChild {
                                child_page,
                                nested_quad_idx,
                                source,
                                scissor,
                            } => {
                                if let Some(cp) = composite_pipeline
                                    && let Some(cpage) = fx.blur_atlas.active_pages().get(usize::from(child_page))
                                    && let Some(bg) = cpage.composite_bind_for(
                                        source,
                                        Some((ATLAS_PARENT_ID, page.capture.slab_slot.index())),
                                    )
                                    && let Some(nested_vb) = page.vertices.nested_slice(nested_quad_idx)
                                {
                                    if cur_scissor != scissor {
                                        pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
                                        cur_scissor = scissor;
                                    }
                                    pass.set_pipeline(cp);
                                    pass.set_bind_group(0, bg, &[]);
                                    #[cfg(any(test, feature = "test-hooks"))]
                                    {
                                        fx.blur_atlas.encoded_pipeline_switches.fetch_add(2, Ordering::Relaxed);
                                        fx.blur_atlas.encoded_bind_switches.fetch_add(1, Ordering::Relaxed);
                                    }
                                    pass.set_vertex_buffer(0, nested_vb);
                                    self.frame_draw_counters.add_draws(1);
                                    pass.draw(0..4, 0..1);
                                    let restore = if active_additive {
                                        additive_capture.unwrap_or(capture_pipeline)
                                    } else {
                                        capture_pipeline
                                    };
                                    pass.set_pipeline(restore);
                                    if let Some(vb) = page.vertices.capture_slice(..) {
                                        pass.set_vertex_buffer(0, vb);
                                    }
                                    bound_group = None;
                                }
                            }
                            CaptureCmd::ChildLayer { child_index, tile_blend, scissor } => {
                                if cur_scissor != scissor {
                                    pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
                                    cur_scissor = scissor;
                                }
                                self.draw_child_target_into_atlas(&mut pass, layer_fmt, child_index as usize, tile_blend);
                                let restore = if active_additive {
                                    additive_capture.unwrap_or(capture_pipeline)
                                } else {
                                    capture_pipeline
                                };
                                pass.set_pipeline(restore);
                                if let Some(vb) = page.vertices.capture_slice(..) {
                                    pass.set_vertex_buffer(0, vb);
                                }
                                bound_group = None;
                            }
                            CaptureCmd::InlineCutout { slot, tile_slot, scissor } => {
                                if let Some(ts) = page.tile_slots.get(tile_slot as usize).and_then(Option::as_ref) {
                                    if cur_scissor != scissor {
                                        pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
                                        cur_scissor = scissor;
                                    }
                                    self.draw_inline_cutout_into_atlas(&mut pass, layer_fmt, slot, ts);
                                    let restore = if active_additive {
                                        additive_capture.unwrap_or(capture_pipeline)
                                    } else {
                                        capture_pipeline
                                    };
                                    pass.set_pipeline(restore);
                                    if let Some(vb) = page.vertices.capture_slice(..) {
                                        pass.set_vertex_buffer(0, vb);
                                    }
                                    bound_group = None;
                                }
                            }
                        }
                    }
                }
            }

            if run_blur {
                // Reduced FIRST (always 3 passes): page -> red_out -> primary -> red_out.
                // Never overwrites `page.view`; leaves finished Reduced output in `red_out`.
                if page.reduced_count > 0 {
                    let red_out = if page.pool_exclusive {
                        fx.blur_pool.work_view()
                    } else {
                        page.reduced_scratch.as_ref().map(|(_, v)| v)
                    };
                    let red_h_bind = if page.pool_exclusive {
                        page.work_h_bind.as_ref()
                    } else {
                        page.reduced_scratch_bind.as_ref()
                    };
                    let c = page.reduced_count;
                    if let Some(red_out) = red_out
                        && let Some(red_h_bind) = red_h_bind
                        && let Some(primary_view) = fx.blur_pool.primary_view()
                        && let Some(primary_v_bind) = page.primary_v_bind.as_ref()
                        && let Some(c2) = c.checked_mul(2)
                        && let Some(c3) = c.checked_mul(3)
                        && let Some(pre_vb) = page.vertices.reduced_slice(0..c)
                        && let Some(h_vb) = page.vertices.reduced_slice(c..c2)
                        && let Some(v_vb) = page.vertices.reduced_slice(c2..c3)
                    {
                        let rw = page.reduced_extent[0] as f32;
                        let rh = page.reduced_extent[1] as f32;
                        self.encode_blur_atlas_pass(
                            encoder,
                            "blur atlas reduced prefilter",
                            red_out,
                            rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                            [rw, rh],
                            blur_pipeline,
                            &page.atlas_binds[1],
                            pre_vb,
                            c,
                            first,
                            timestamps,
                        );
                        self.encode_blur_atlas_pass(
                            encoder,
                            "blur atlas reduced H",
                            primary_view,
                            rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                            [rw, rh],
                            blur_pipeline,
                            red_h_bind,
                            h_vb,
                            c,
                            first,
                            timestamps,
                        );
                        self.encode_blur_atlas_pass(
                            encoder,
                            "blur atlas reduced V",
                            red_out,
                            rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                            [rw, rh],
                            blur_pipeline,
                            primary_v_bind,
                            v_vb,
                            c,
                            first,
                            timestamps,
                        );
                    }
                }
                // Direct SECOND (always 1 pass): page -> direct_out (composite evaluates inline 1D-V).
                if page.direct_count > 0 {
                    let direct_out = if page.pool_exclusive {
                        fx.blur_pool.primary_view()
                    } else {
                        page.direct_scratch.as_ref().map(|(_, v)| v)
                    };
                    if let Some(direct_out) = direct_out
                        && let Some(direct_vb) = page.vertices.direct_slice(page.direct_count)
                    {
                        let dw = page.direct_extent[0] as f32;
                        let dh = page.direct_extent[1] as f32;
                        self.encode_blur_atlas_pass(
                            encoder,
                            "blur atlas direct H",
                            direct_out,
                            rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                            [dw, dh],
                            blur_pipeline,
                            &page.atlas_binds[0],
                            direct_vb,
                            page.direct_count,
                            first,
                            timestamps,
                        );
                    }
                }
            }

            let seq = self.layers.encode_tracker.alloc_seq();
            page.encode_sync.on_record(seq);
            recorded_targets.push((Arc::clone(&page.encode_sync), seq));
        }
    }

    /// Composites a contiguous run of same-source [`Disposition::BlurAtlas`] tiles `slot_range`
    /// from `page_idx` into `pass` in ONE instanced draw call.
    fn draw_blur_atlas_run(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        page_idx: usize,
        slot_range: Range<u32>,
        source: BlurCompositeSource,
        target: Option<usize>,
    ) {
        if slot_range.is_empty() {
            return;
        }
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        let Some(pipelines) = fx.blur_atlas.pipelines.as_ref() else {
            return;
        };
        let Some(pipeline) = pipelines.get_composite(format) else {
            return;
        };
        let Some(page) = fx.blur_atlas.active_pages().get(page_idx) else {
            return;
        };
        let parent_key = target
            .and_then(|p| fx.targets.get(p))
            .and_then(Option::as_ref)
            .map(|pt| (pt.identity, pt.slab_slot.index()));
        let Some(bg) = page.composite_bind_for(source, parent_key) else {
            return;
        };
        let count = slot_range.end - slot_range.start;
        let Some(comp_vb) = page.vertices.composite_slice(slot_range) else {
            return;
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bg, &[]);
        #[cfg(any(test, feature = "test-hooks"))]
        {
            fx.blur_atlas.encoded_pipeline_switches.fetch_add(1, Ordering::Relaxed);
            fx.blur_atlas.encoded_bind_switches.fetch_add(1, Ordering::Relaxed);
        }
        pass.set_vertex_buffer(0, comp_vb);
        self.frame_draw_counters.add_draws(1);
        pass.draw(0..4, 0..count);
    }

    /// Composites a non-atlas offscreen child `Target` (`Render` or `Cached`) into an enclosing
    /// `BlurAtlas` Pass 0 capture using the hosting tile's `TileCaptureSlot` projection.
    fn draw_child_target_into_atlas(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        child_index: usize,
        tile_blend: Blend,
    ) {
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        let Some(l) = fx.plan.get(child_index).copied() else { return };
        let Some(t) = fx.targets.get(child_index).and_then(Option::as_ref) else { return };
        let blend_mode = if !l.blend_mode.is_normal() {
            l.blend_mode
        } else {
            BlendMode::from(tile_blend)
        };
        if l.drop_shadow.is_some() {
            self.draw_drop_shadow_pass(pass, format, blend_mode, t, child_index);
            self.frame_draw_counters.add_draws(1);
        } else if let Some(mb_idx) = l.motion_blur {
            self.draw_motion_blur_pass(pass, format, blend_mode, t, mb_idx);
            self.frame_draw_counters.add_draws(1);
        } else if let Some(mask_idx) = l.mask {
            self.draw_masked_pass(pass, format, blend_mode, t, mask_idx);
            self.frame_draw_counters.add_draws(1);
        } else if l.uses_filtered_composite() || matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))) {
            if let Some(pipeline) = crate::layers::filter::lookup_pipeline(fx, format, blend_mode, l.uses_filtered_composite())
                && let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index())
            {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, crate::layers::filter::composite_bg(t), &[]);
                pass.set_vertex_buffer(0, quad);
                self.frame_draw_counters.add_draws(1);
                pass.draw(0..4, 0..1);
            }
        } else if !l.blend_mode.is_normal() {
            if let Some((_, _, pipeline)) = fx.blend_pipelines.iter().find(|(f, m, _)| *f == format && *m == blend_mode)
                && let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index())
            {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &t.composite, &[]);
                pass.set_vertex_buffer(0, quad);
                self.frame_draw_counters.add_draws(1);
                pass.draw(0..4, 0..1);
            }
        } else {
            let pipeline = if tile_blend == Blend::PlusLighter {
                &self.layers.additive.as_ref().expect("prepared dissolve").1
            } else {
                self.layer_composite_pipeline(format)
            };
            if let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index()) {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &t.composite, &[]);
                pass.set_vertex_buffer(0, quad);
                self.frame_draw_counters.add_draws(1);
                pass.draw(0..4, 0..1);
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersBlurAtlasEncodeFxExt {
    fn encode_blur_atlas_depth(&self, p0: &mut rune_gpu::CommandEncoder, p1: u16, p2: &mut bool, p3: Option<&rune_gpu::RenderPassTimestampWrites<'_>>, p4: &mut SmallBuf<(Arc<TargetEncodeSync>, u64), 8>);
    fn draw_blur_atlas_run(&self, p0: &mut ActivePass<'_, '_>, p1: rune_gpu::TextureFormat, p2: usize, p3: Range<u32>, p4: BlurCompositeSource, p5: Option<usize>);
    fn draw_child_target_into_atlas(&self, p0: &mut rune_gpu::RenderPass<'_>, p1: rune_gpu::TextureFormat, p2: usize, p3: Blend);
}

impl LayersBlurAtlasEncodePrivFxExt for crate::Renderer {

    #[allow(clippy::too_many_arguments)]
    fn encode_blur_atlas_pass(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        label: &'static str,
        view: &rune_gpu::TextureView,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        viewport: [f32; 2],
        pipeline: &rune_gpu::RenderPipeline,
        bind: &rune_gpu::BindGroup,
        quads: rune_gpu::BufferSlice<'_>,
        count: u32,
        first: &mut bool,
        timestamps: Option<&rune_gpu::RenderPassTimestampWrites<'_>>,
    ) {
        self.frame_draw_counters.add_pass();
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: if *first {
                timestamps.map(|t| rune_gpu::RenderPassTimestampWrites {
                    query_set: t.query_set,
                    beginning_of_pass_write_index: t.beginning_of_pass_write_index,
                    end_of_pass_write_index: None,
                })
            } else {
                None
            },
            occlusion_query_set: None,
            multiview_mask: None,
        });
        *first = false;
        pass.set_viewport(0.0, 0.0, viewport[0], viewport[1], 0.0, 1.0);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        #[cfg(any(test, feature = "test-hooks"))]
        if let Some(fx) = self.layers.fx.layers_ref() {
            fx.blur_atlas.encoded_pipeline_switches.fetch_add(1, Ordering::Relaxed);
            fx.blur_atlas.encoded_bind_switches.fetch_add(1, Ordering::Relaxed);
        }
        pass.set_vertex_buffer(0, quads);
        self.frame_draw_counters.add_draws(1);
        pass.draw(0..4, 0..count);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersBlurAtlasEncodePrivFxExt {
    fn encode_blur_atlas_pass(&self, p0: &mut rune_gpu::CommandEncoder, p1: &'static str, p2: &rune_gpu::TextureView, p3: rune_gpu::LoadOp<rune_gpu::Color>, p4: [f32; 2], p5: &rune_gpu::RenderPipeline, p6: &rune_gpu::BindGroup, p7: rune_gpu::BufferSlice<'_>, p8: u32, p9: &mut bool, p10: Option<&rune_gpu::RenderPassTimestampWrites<'_>>);
}