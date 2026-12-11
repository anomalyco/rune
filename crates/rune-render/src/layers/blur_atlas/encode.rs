//! GPU command encoding for O(pages) batched blur-atlas capture, Direct (2-pass),
//! Reduced (4-pass), nested child compositing, and main/parent-pass compositing (0-pass Small-σ).

use std::mem::size_of;
use std::ops::Range;
use std::sync::Arc;
#[cfg(any(test, feature = "test-hooks"))]
use std::sync::atomic::Ordering;

use super::super::encode::TargetEncodeSync;
use super::super::*;
use super::{ATLAS_PARENT_ID, BlurAtlasQuad, CaptureCmd};

impl Renderer {
    /// Encodes all active non-skipped blur-atlas pages in inner-depth-first order with O(pages)
    /// pipeline and bind-group switches (constant in N).
    pub fn encode_blur_atlas(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        first: &mut bool,
        timestamps: Option<&wgpu::RenderPassTimestampWrites<'_>>,
        recorded_targets: &mut Vec<(Arc<TargetEncodeSync>, u64)>,
    ) {
        #[cfg(any(test, feature = "test-hooks"))]
        self.layers.blur_atlas.reset_encode_counters();
        if !self.layers.blur_atlas.has_active() {
            return;
        }
        let Some(pipelines) = self.layers.blur_atlas.pipelines.as_ref() else {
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
        let qsize = size_of::<BlurAtlasQuad>() as u64;
        let inst_stride = size_of::<Instance>() as u64;

        for page in self.layers.blur_atlas.active_pages() {
            if page.skip_render || page.tiles.is_empty() {
                continue;
            }
            let page_w = page.active_size[0] as f32;
            let page_h = page.active_size[1] as f32;
            let full_scissor = [0, 0, page.active_size[0], page.active_size[1]];

            // Pass 0: Capture all tiles of this page into `page.view` using ONE shared page
            // projection (`[0, 0, page_w, page_h]`) and coalesced translated instance runs.
            {
                self.layer_encode_passes
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.frame_draw_counters.add_pass();
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("blur atlas capture"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &page.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: if *first {
                        timestamps.map(|t| wgpu::RenderPassTimestampWrites {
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
                pass.set_pipeline(capture_pipeline);
                #[cfg(any(test, feature = "test-hooks"))]
                self.layers
                    .blur_atlas
                    .encoded_pipeline_switches
                    .fetch_add(1, Ordering::Relaxed);
                pass.set_vertex_buffer(0, page.capture_instances.slice(..));
                let mut bound_group: Option<BatchBind> = None;
                let mut cur_scissor = full_scissor;
                for cmd in &page.capture_cmds {
                    match *cmd {
                        CaptureCmd::Plain { bind, scissor, range } => {
                            if bound_group != Some(bind) {
                                let bg = match bind {
                                    BatchBind::Image(p) => page.capture.images.get(p).and_then(Option::as_ref),
                                    BatchBind::Glyph(p) => page.capture.glyphs.get(p).and_then(Option::as_ref),
                                };
                                pass.set_bind_group(0, bg.unwrap_or(&page.capture.base), &[]);
                                #[cfg(any(test, feature = "test-hooks"))]
                                self.layers
                                    .blur_atlas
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
                            scissor,
                        } => {
                            if let Some(cp) = composite_pipeline
                                && let Some(cpage) = self.layers.blur_atlas.active_pages().get(usize::from(child_page))
                                && let Some(bg) = cpage.composite_bind_for(Some((
                                    ATLAS_PARENT_ID,
                                    page.capture.slab_slot.index(),
                                )))
                            {
                                if cur_scissor != scissor {
                                    pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
                                    cur_scissor = scissor;
                                }
                                let byte_start = u64::from(nested_quad_idx) * inst_stride;
                                pass.set_pipeline(cp);
                                pass.set_bind_group(0, bg, &[]);
                                #[cfg(any(test, feature = "test-hooks"))]
                                {
                                    self.layers.blur_atlas.encoded_pipeline_switches.fetch_add(2, Ordering::Relaxed);
                                    self.layers.blur_atlas.encoded_bind_switches.fetch_add(1, Ordering::Relaxed);
                                }
                                pass.set_vertex_buffer(0, page.nested_quads.slice(byte_start..byte_start + inst_stride));
                                self.frame_draw_counters.add_draws(1);
                                pass.draw(0..4, 0..1);
                                pass.set_pipeline(capture_pipeline);
                                pass.set_vertex_buffer(0, page.capture_instances.slice(..));
                                bound_group = None;
                            }
                        }
                    }
                }
            }

            // Direct tier (2 passes): H into ScratchPool::primary, V back into page.view.
            if page.direct_count > 0
                && let Some(primary_view) = self.layers.blur_pool.primary_view()
                && let Some(primary_binds) = page.primary_binds.as_ref()
            {
                let d_bytes = u64::from(page.direct_count) * qsize;
                let dw = page.direct_extent[0] as f32;
                let dh = page.direct_extent[1] as f32;
                self.encode_blur_atlas_pass(
                    encoder,
                    "blur atlas direct H",
                    primary_view,
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    [dw, dh],
                    blur_pipeline,
                    &page.atlas_binds[0],
                    page.direct_quads.slice(0..d_bytes),
                    page.direct_count,
                );
                let v_load = if page.direct_count as usize == page.tiles.len() {
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                } else {
                    wgpu::LoadOp::Load
                };
                self.encode_blur_atlas_pass(
                    encoder,
                    "blur atlas direct V",
                    &page.view,
                    v_load,
                    [page_w, page_h],
                    blur_pipeline,
                    &primary_binds[0],
                    page.direct_quads.slice(0..d_bytes),
                    page.direct_count,
                );
            }

            // Reduced tier (4 passes): Prefilter -> H -> V -> Reconstruct back into page.view.
            if page.reduced_count > 0
                && let Some(primary_view) = self.layers.blur_pool.primary_view()
                && let Some(work_view) = self.layers.blur_pool.work_view()
                && let Some(primary_binds) = page.primary_binds.as_ref()
                && let Some(work_bind) = page.work_bind.as_ref()
            {
                let r = u64::from(page.reduced_count);
                let r_bytes = r * qsize;
                let rw = page.reduced_extent[0] as f32;
                let rh = page.reduced_extent[1] as f32;
                self.encode_blur_atlas_pass(
                    encoder,
                    "blur atlas reduced prefilter",
                    primary_view,
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    [rw, rh],
                    blur_pipeline,
                    &page.atlas_binds[1],
                    page.reduced_quads.slice(0..r_bytes),
                    page.reduced_count,
                );
                self.encode_blur_atlas_pass(
                    encoder,
                    "blur atlas reduced H",
                    work_view,
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    [rw, rh],
                    blur_pipeline,
                    &primary_binds[1],
                    page.reduced_quads.slice(r_bytes..2 * r_bytes),
                    page.reduced_count,
                );
                self.encode_blur_atlas_pass(
                    encoder,
                    "blur atlas reduced V",
                    primary_view,
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    [rw, rh],
                    blur_pipeline,
                    work_bind,
                    page.reduced_quads.slice(2 * r_bytes..3 * r_bytes),
                    page.reduced_count,
                );
                let rec_load = if page.reduced_count as usize == page.tiles.len() {
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                } else {
                    wgpu::LoadOp::Load
                };
                self.encode_blur_atlas_pass(
                    encoder,
                    "blur atlas reduced reconstruct",
                    &page.view,
                    rec_load,
                    [page_w, page_h],
                    blur_pipeline,
                    &primary_binds[2],
                    page.reduced_quads.slice(3 * r_bytes..4 * r_bytes),
                    page.reduced_count,
                );
            }

            let seq = self.layers.encode_tracker.alloc_seq();
            page.encode_sync.on_record(seq);
            recorded_targets.push((Arc::clone(&page.encode_sync), seq));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_blur_atlas_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        label: &'static str,
        view: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
        viewport: [f32; 2],
        pipeline: &wgpu::RenderPipeline,
        bind: &wgpu::BindGroup,
        quads: wgpu::BufferSlice<'_>,
        count: u32,
    ) {
        self.frame_draw_counters.add_pass();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_viewport(0.0, 0.0, viewport[0], viewport[1], 0.0, 1.0);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[]);
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.layers.blur_atlas.encoded_pipeline_switches.fetch_add(1, Ordering::Relaxed);
            self.layers.blur_atlas.encoded_bind_switches.fetch_add(1, Ordering::Relaxed);
        }
        pass.set_vertex_buffer(0, quads);
        self.frame_draw_counters.add_draws(1);
        pass.draw(0..4, 0..count);
    }

    /// Composites a contiguous run of [`Disposition::BlurAtlas`] tiles `slot_range` from `page_idx`
    /// into `pass` (main frame or isolated parent target) in ONE instanced draw call.
    pub fn draw_blur_atlas_run(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: wgpu::TextureFormat,
        page_idx: usize,
        slot_range: Range<u32>,
        target: Option<usize>,
    ) {
        if slot_range.is_empty() {
            return;
        }
        let Some(pipelines) = self.layers.blur_atlas.pipelines.as_ref() else {
            return;
        };
        let Some(pipeline) = pipelines.get_composite(format) else {
            return;
        };
        let Some(page) = self.layers.blur_atlas.active_pages().get(page_idx) else {
            return;
        };
        let parent_key = target
            .and_then(|p| self.layers.targets.get(p))
            .and_then(Option::as_ref)
            .map(|pt| (pt.identity, pt.slab_slot.index()));
        let Some(bg) = page.composite_bind_for(parent_key) else {
            return;
        };
        let stride = size_of::<Instance>() as u64;
        let byte_start = u64::from(slot_range.start) * stride;
        let byte_end = u64::from(slot_range.end) * stride;
        let count = slot_range.end - slot_range.start;
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bg, &[]);
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.layers.blur_atlas.encoded_pipeline_switches.fetch_add(1, Ordering::Relaxed);
            self.layers.blur_atlas.encoded_bind_switches.fetch_add(1, Ordering::Relaxed);
        }
        pass.set_vertex_buffer(0, page.composite_quads.slice(byte_start..byte_end));
        self.frame_draw_counters.add_draws(1);
        pass.draw(0..4, 0..count);
    }
}
