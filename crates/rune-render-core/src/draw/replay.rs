//! `Send + Sync` replay snapshot of the last committed GPU frame for off-thread spatial-node
//! redraw while the app thread is blocked.
//!
//! Captures cloned handles to the already-uploaded `spatial_buf`, vertex buffer(s), bind groups,
//! and general (non-pinned) render pipeline(s) so a helper thread can write an updated
//! `SpatialNode` uniform table and re-encode the frame without moving `Renderer` (which is `!Send`
//! on Apple) or allocating a second renderer.

#![forbid(unsafe_code)]

use std::ops::Range;

use rune_core::Blend;
use rune_paint::{MAX_SPATIAL_NODES, SpatialNode};

use super::runs;
use crate::{BatchBind, Renderer};

/// One painter-order draw call inside a [`SpatialFrameReplay`].
#[derive(Clone)]
enum ReplayOp {
    Wide {
        pipeline: rune_gpu::RenderPipeline,
        bind_group: rune_gpu::BindGroup,
        instances: Range<u32>,
    },
    #[cfg(any(feature = "uber-shaders", test))]
    Compact {
        pipeline: rune_gpu::RenderPipeline,
        bind_group: rune_gpu::BindGroup,
        style_offset: u32,
        instances: Range<u32>,
    },
}

/// Immutable, `Send + Sync` GPU replay plan for a single committed, layer-free frame.
///
/// # Ownership contract
///
/// The caller must guarantee that the owning [`Renderer`] does not mutate, resize, destroy, or
/// draw with its `spatial_buf`, instance/chunk buffers, or atlas/image textures while a worker
/// thread calls [`Self::encode`]. Once the worker finishes (if it encoded at least one frame), the
/// caller must invoke [`Renderer::invalidate_spatial_gpu_shadow`] before the next main-thread draw.
#[doc(hidden)]
pub struct SpatialFrameReplay {
    /// Target texture format expected by the captured pipelines.
    pub format: rune_gpu::TextureFormat,
    /// Target dimensions in device pixels.
    pub size: (u32, u32),
    /// Clear colour passed to `LoadOp::Clear`.
    pub clear: [f32; 4],
    spatial_buf: rune_gpu::Buffer,
    wide_buf: Option<rune_gpu::Buffer>,
    wide_vertices: u32,
    #[cfg(any(feature = "uber-shaders", test))]
    compact_buf: Option<rune_gpu::Buffer>,
    #[cfg(any(feature = "uber-shaders", test))]
    compact_style_bg: Option<rune_gpu::BindGroup>,
    ops: Vec<ReplayOp>,
}

#[cfg(not(target_arch = "wasm32"))]
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SpatialFrameReplay>();
};

impl SpatialFrameReplay {
    /// Number of draw operations recorded in this replay plan.
    #[inline]
    pub fn op_count(&self) -> usize {
        self.ops.len()
    }

    /// Writes `spatial_nodes` (clamped to [`MAX_SPATIAL_NODES`]) into the shared `spatial_buf` and
    /// encodes a single cleared render pass into `view`.
    ///
    /// `queue.write_buffer` runs before `create_command_encoder` so Metal's shared-buffer
    /// write-ahead path swaps in a free slot without opening a blit encoder.
    pub fn encode(
        &self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        view: &rune_gpu::TextureView,
        spatial_nodes: &[SpatialNode],
    ) -> rune_gpu::CommandBuffer {
        let len = spatial_nodes.len().min(MAX_SPATIAL_NODES);
        if len > 1 {
            queue.write_buffer(
                &self.spatial_buf,
                0,
                bytemuck::cast_slice(&spatial_nodes[..len]),
            );
        }
        let mut encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
            label: Some("rune spatial stall replay"),
        });
        let clear = rune_gpu::Color {
            r: f64::from(self.clear[0]),
            g: f64::from(self.clear[1]),
            b: f64::from(self.clear[2]),
            a: f64::from(self.clear[3]),
        };
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("rune spatial stall replay"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(clear),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            #[derive(Clone, Copy, PartialEq, Eq)]
            enum BoundVb {
                None,
                Wide,
                #[cfg(any(feature = "uber-shaders", test))]
                Compact,
            }
            let mut bound_vb = BoundVb::None;
            for op in &self.ops {
                match op {
                    ReplayOp::Wide {
                        pipeline,
                        bind_group,
                        instances,
                    } => {
                        let Some(wb) = &self.wide_buf else { continue };
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, bind_group, &[]);
                        if bound_vb != BoundVb::Wide {
                            pass.set_vertex_buffer(0, wb.slice(..));
                            bound_vb = BoundVb::Wide;
                        }
                        pass.draw(0..self.wide_vertices, instances.clone());
                    }
                    #[cfg(any(feature = "uber-shaders", test))]
                    ReplayOp::Compact {
                        pipeline,
                        bind_group,
                        style_offset,
                        instances,
                    } => {
                        let (Some(cb), Some(sbg)) = (&self.compact_buf, &self.compact_style_bg)
                        else {
                            continue;
                        };
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, bind_group, &[]);
                        pass.set_bind_group(1, sbg, &[*style_offset]);
                        if bound_vb != BoundVb::Compact {
                            pass.set_vertex_buffer(0, cb.slice(..));
                            bound_vb = BoundVb::Compact;
                        }
                        pass.draw(0..4, instances.clone());
                    }
                }
            }
        }
        encoder.finish()
    }
}

impl Renderer {
    /// Captures a `Send + Sync` [`SpatialFrameReplay`] for the last committed frame, or `None`
    /// when the frame uses isolated layers, effects, backdrops, native surfaces, LCD dual-source
    /// blending, pending atlas fills, or an unsupported format/pipeline.
    ///
    /// Uses the general (non-pinned) frame pipeline so `SpatialNode` rows may freely transition
    /// between integer and fractional offsets or unit and translucent opacity during replay.
    #[doc(hidden)]
    pub fn capture_spatial_replay(
        &self,
        format: rune_gpu::TextureFormat,
        size: (u32, u32),
        clear: [f32; 4],
    ) -> Option<SpatialFrameReplay> {
        if self.count == 0
            || size.0 == 0
            || size.1 == 0
            || format != self.format
            || self.layers.viewport != size
            || !self.layers.plan.is_empty()
            || !self.effects.is_empty()
            || self.backdrop_used
            || self.lcd_frame
            || self.layer_blend(None) == Blend::PlusLighter
            || !self.uploads.has_active_spatial_nodes()
            || !self.uploads.orphaned_wide_skipped.is_empty()
            || self.avoid_warp_uber_for_spatial()
            || clear.iter().any(|c| !c.is_finite())
        {
            return None;
        }
        #[cfg(feature = "media")]
        if self.surfaces.as_ref().is_some_and(|s| s.len() > 0) {
            return None;
        }
        let has_pending_fills = self.fills.lock().ok()?.is_some();
        if has_pending_fills {
            return None;
        }
        let frame_pipeline = self.draw_pipeline(format, None);
        if self
            .lcd
            .uber()
            .is_some_and(|lcd| std::ptr::eq(frame_pipeline, lcd))
        {
            return None;
        }
        let spatial_buf = self.spatial_buf.clone_handle();

        #[cfg(any(feature = "uber-shaders", test))]
        if self.uploads.is_chunk_mode_active() {
            return self.capture_chunk_replay(format, size, clear, spatial_buf, frame_pipeline);
        }
        #[cfg(not(any(feature = "uber-shaders", test)))]
        if self.uploads.is_chunk_mode_active() {
            return None;
        }

        // Flat instance-buffer mode: fail closed when compact glyph runs skipped wide slots.
        if let Some(cg) = self.compact_glyphs.active()
            && (!cg.plan.is_empty() || !cg.wide_skipped.is_empty())
        {
            return None;
        }
        let mut ops = Vec::with_capacity(self.image_batches.len());
        let full = 0..self.count;
        for (batch, bind_kind) in &self.image_batches {
            let span = batch.start.max(full.start)..batch.end.min(full.end);
            if span.is_empty() {
                continue;
            }
            let bind = self.resolve_replay_bind(*bind_kind, &self.kinds, span.clone())?;
            ops.push(ReplayOp::Wide {
                pipeline: frame_pipeline.clone(),
                bind_group: bind.clone(),
                instances: span,
            });
        }
        if ops.is_empty() {
            return None;
        }
        Some(SpatialFrameReplay {
            format,
            size,
            clear,
            spatial_buf,
            wide_buf: Some(self.instances.buffer().clone()),
            wide_vertices: super::culled::frame_vertex_count(&self.uber),
            #[cfg(any(feature = "uber-shaders", test))]
            compact_buf: None,
            #[cfg(any(feature = "uber-shaders", test))]
            compact_style_bg: None,
            ops,
        })
    }

    fn resolve_replay_bind(
        &self,
        bind_kind: BatchBind,
        kinds: &[super::RunKind],
        span: Range<u32>,
    ) -> Option<&rune_gpu::BindGroup> {
        match bind_kind {
            BatchBind::Image(page) => Some(
                self.images
                    .get(page)
                    .and_then(Option::as_ref)
                    .map_or(&self.bind_group, |(_, b)| b),
            ),
            BatchBind::Glyph(page) => runs::resolve_glyph_bind(
                self.atlas_pages.get(page).map(|(_, b)| b),
                &self.bind_group,
                runs::span_has_glyph(kinds, span),
                page,
            ),
        }
    }

    #[cfg(any(feature = "uber-shaders", test))]
    fn capture_chunk_replay(
        &self,
        format: rune_gpu::TextureFormat,
        size: (u32, u32),
        clear: [f32; 4],
        spatial_buf: rune_gpu::Buffer,
        frame_pipeline: &rune_gpu::RenderPipeline,
    ) -> Option<SpatialFrameReplay> {
        use super::chunks::ChunkCull;
        use super::compact_glyph::chunks::{ChunkDrawOp, for_each_chunk_draw_op};

        let arena = self.uploads.chunks.as_deref()?;
        if !arena.is_active() {
            return None;
        }
        let compact_gpu_gen = arena.compact_gpu_generation();
        let compact_gpu = self.compact_glyphs.active().filter(|cg| {
            self.vertex_entry == "vs"
                && cg.buffer_generation() == compact_gpu_gen
                && cg.pipeline_for(format).is_some()
        });
        let spatial_nodes = self.uploads.active_spatial_nodes();
        let mut last_spatial = None;
        let mut ops = Vec::new();
        let mut used_wide = false;
        let mut used_compact = false;
        let mut failed = false;

        // Capture all active chunks unculled (`ChunkCull::DrawAll`) so moving chunks remain
        // visible across the viewport during a stall; the GPU clips via `SpatialNode::clip`.
        for ac in &arena.active_chunks {
            if ac.len == 0 {
                continue;
            }
            let slot = arena.slots.get(&ac.chunk_id)?;
            let slot_compact = slot.compact.as_deref();
            let compact_runs = slot_compact.map_or(&[][..], |c| c.runs.as_slice());
            for (batch, bind_kind) in &slot.batches {
                let span = batch.start..batch.end.min(ac.len);
                if span.is_empty() {
                    continue;
                }
                let Some(bind) = self.resolve_replay_bind(*bind_kind, &slot.kinds, span.clone())
                else {
                    continue;
                };
                for_each_chunk_draw_op(
                    &slot.kinds,
                    span,
                    compact_runs,
                    None,
                    false,
                    false,
                    self.span_run_policy,
                    ChunkCull::DrawAll,
                    &slot.block_bounds,
                    spatial_nodes,
                    &mut last_spatial,
                    |op| {
                        if failed {
                            return;
                        }
                        match op {
                            ChunkDrawOp::Wide { wide_range, .. } => {
                                if arena.buffer.is_none() {
                                    failed = true;
                                    return;
                                }
                                used_wide = true;
                                ops.push(ReplayOp::Wide {
                                    pipeline: frame_pipeline.clone(),
                                    bind_group: bind.clone(),
                                    instances: (ac.offset + wide_range.start)
                                        ..(ac.offset + wide_range.end),
                                });
                            }
                            ChunkDrawOp::Compact {
                                run_idx,
                                compact_range,
                                ..
                            } => {
                                let (Some(cslot), Some(cg)) = (slot_compact, compact_gpu) else {
                                    failed = true;
                                    return;
                                };
                                let run = cslot.runs[run_idx];
                                if run.is_lcd {
                                    failed = true;
                                    return;
                                }
                                // Always select the general (`unfaded = false`) compact pipeline
                                // so opacity/clip transitions during replay remain exact.
                                let Some(pipe) = cg.pipeline_for_run(format, false) else {
                                    failed = true;
                                    return;
                                };
                                used_compact = true;
                                let style_block = cslot.style_offset + run.style_block;
                                ops.push(ReplayOp::Compact {
                                    pipeline: pipe.clone(),
                                    bind_group: bind.clone(),
                                    style_offset: cg.dynamic_offset(style_block),
                                    instances: (cslot.glyph_offset + compact_range.start)
                                        ..(cslot.glyph_offset + compact_range.end),
                                });
                            }
                        }
                    },
                );
                if failed {
                    return None;
                }
            }
        }
        if ops.is_empty() {
            return None;
        }
        let wide_buf = if used_wide {
            Some(arena.buffer.as_ref()?.buffer().clone())
        } else {
            None
        };
        let (compact_buf, compact_style_bg) = if used_compact {
            let cg = compact_gpu?;
            (
                Some(cg.vertex_buffer.buffer().clone()),
                Some(cg.style_bind_group.clone()),
            )
        } else {
            (None, None)
        };
        Some(SpatialFrameReplay {
            format,
            size,
            clear,
            spatial_buf,
            wide_buf,
            wide_vertices: super::culled::frame_vertex_count(&self.uber),
            compact_buf,
            compact_style_bg,
            ops,
        })
    }
}
