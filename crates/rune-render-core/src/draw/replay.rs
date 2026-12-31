//! `Send + Sync` replay snapshot of the last committed GPU frame for off-thread spatial-node and
//! dynamic-quad (isolated layer composite / fading scrim rect) redraw while the app thread is
//! blocked.
//!
//! Captures cloned handles to the already-uploaded `spatial_buf`, vertex buffer(s), bind groups,
//! already-rendered top-level offscreen layer composite bind groups, and general (non-pinned)
//! render pipeline(s) so a helper thread can update `SpatialNode` uniforms and a tiny worker-owned
//! quad buffer without moving `Renderer` (which is `!Send` on Apple) or allocating a second
//! renderer.

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::ops::Range;

use rune_core::Blend;
use rune_paint::{Instance, MAX_SPATIAL_NODES, SpatialNode};

use super::runs;
use crate::{BatchBind, Renderer};

/// One top-level `Kind::Layer` scope captured from the FX compositor for off-thread replay.
#[doc(hidden)]
#[derive(Clone)]
pub enum ReplayLayerEntry {
    /// Hidden or empty scope whose instances `begin..=end` draw nothing.
    Skip { begin: u32, end: u32 },
    /// Already-rendered monolithic offscreen target composited with one 128-byte [`Instance`].
    Composite {
        begin: u32,
        end: u32,
        pipeline: rune_gpu::RenderPipeline,
        bind_group: rune_gpu::BindGroup,
        base_quad: Instance,
        rect: [f32; 4],
        is_affine: bool,
        hw_bilinear: bool,
        /// Bitmask of `SpatialNode` slots (`0..256`) baked into the target's rendered pixels.
        spatial_mask: [u64; 4],
    },
}

/// Metadata for one dynamic [`Instance`] quad slot inside a [`SpatialFrameReplay`].
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct ReplayQuadSlot {
    /// Logical instance index in the committed frame (`Kind::Layer` `begin` or `Kind::Rect` index).
    pub inst_idx: u32,
    pub is_layer: bool,
    pub is_affine: bool,
    pub hw_bilinear: bool,
    pub rect: [f32; 4],
    pub base_quad: Instance,
    pub spatial_mask: [u64; 4],
}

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
    /// Single-instance draw backed by the worker-owned dynamic quad buffer at `slot`.
    Quad {
        pipeline: rune_gpu::RenderPipeline,
        bind_group: rune_gpu::BindGroup,
        slot: u32,
        vertices: u32,
    },
}

/// Immutable, `Send + Sync` GPU replay plan for a single committed frame.
///
/// # Ownership contract
///
/// The caller must guarantee that the owning [`Renderer`] does not mutate, resize, destroy, or
/// draw with its `spatial_buf`, instance/chunk buffers, layer target textures, or atlas/image
/// textures while a worker thread calls [`Self::encode`]. Once the worker finishes (if it encoded
/// at least one frame), the caller must invoke [`Renderer::invalidate_spatial_gpu_shadow`] before
/// the next main-thread draw.
#[doc(hidden)]
pub struct SpatialFrameReplay {
    /// Target texture format expected by the captured pipelines.
    pub format: rune_gpu::TextureFormat,
    /// Target dimensions in device pixels.
    pub size: (u32, u32),
    /// Clear colour passed to `LoadOp::Clear`.
    pub clear: [f32; 4],
    /// Dynamic quad slots referenced by `ReplayOp::Quad`, in slot-index order.
    pub quad_slots: Vec<ReplayQuadSlot>,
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

/// Splits a wide range `logical` (mapped to GPU buffer base `gpu_base` for `logical.start`) around
/// any sorted, unique `rect_overrides`, emitting `ReplayOp::Wide` and `ReplayOp::Quad`.
#[allow(clippy::too_many_arguments)]
fn push_wide_with_overrides(
    ops: &mut Vec<ReplayOp>,
    quad_slots: &mut Vec<ReplayQuadSlot>,
    used_wide: &mut bool,
    pipeline: &rune_gpu::RenderPipeline,
    bind_group: &rune_gpu::BindGroup,
    wide_vertices: u32,
    logical: Range<u32>,
    gpu_base: u32,
    rect_overrides: &[(u32, Instance)],
) {
    if logical.is_empty() {
        return;
    }
    let mut cur = logical.start;
    let first = rect_overrides.partition_point(|(idx, _)| *idx < logical.start);
    for &(idx, base_quad) in &rect_overrides[first..] {
        if idx >= logical.end {
            break;
        }
        if idx > cur {
            *used_wide = true;
            let (s, e) = (gpu_base + (cur - logical.start), gpu_base + (idx - logical.start));
            ops.push(ReplayOp::Wide { pipeline: pipeline.clone(), bind_group: bind_group.clone(), instances: s..e });
        }
        let slot = quad_slots.len() as u32;
        quad_slots.push(ReplayQuadSlot {
            inst_idx: idx, is_layer: false, is_affine: false, hw_bilinear: false,
            rect: base_quad.rect, base_quad, spatial_mask: [0; 4],
        });
        ops.push(ReplayOp::Quad { pipeline: pipeline.clone(), bind_group: bind_group.clone(), slot, vertices: wide_vertices });
        cur = idx + 1;
    }
    if cur < logical.end {
        *used_wide = true;
        let (s, e) = (gpu_base + (cur - logical.start), gpu_base + (logical.end - logical.start));
        ops.push(ReplayOp::Wide { pipeline: pipeline.clone(), bind_group: bind_group.clone(), instances: s..e });
    }
}

#[cfg(any(feature = "uber-shaders", test))]
#[inline]
fn overrides_overlap(rect_overrides: &[(u32, Instance)], range: &Range<u32>) -> bool {
    if rect_overrides.is_empty() || range.is_empty() {
        return false;
    }
    let pos = rect_overrides.partition_point(|(idx, _)| *idx < range.start);
    rect_overrides.get(pos).is_some_and(|(idx, _)| *idx < range.end)
}

impl SpatialFrameReplay {
    /// Number of draw operations recorded in this replay plan.
    #[inline]
    pub fn op_count(&self) -> usize {
        self.ops.len()
    }

    /// Writes `spatial_nodes` (clamped to [`MAX_SPATIAL_NODES`]) into the shared `spatial_buf`,
    /// uploads `quads` into the lazily-allocated worker-owned `quad_buf` when non-empty, and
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
        quads: &[Instance],
        quad_buf: &mut Option<(rune_gpu::Buffer, usize)>,
    ) -> rune_gpu::CommandBuffer {
        let len = spatial_nodes.len().min(MAX_SPATIAL_NODES);
        if len > 1 {
            queue.write_buffer(
                &self.spatial_buf,
                0,
                bytemuck::cast_slice(&spatial_nodes[..len]),
            );
        }
        let inst_bytes = size_of::<Instance>() as u64;
        if !self.quad_slots.is_empty() && quads.len() == self.quad_slots.len() {
            let need = quads.len();
            if quad_buf.as_ref().is_none_or(|&(_, cap)| cap < need) {
                let cap = need.next_power_of_two().max(4);
                let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
                    label: Some("rune stall replay quads"),
                    size: (cap as u64) * inst_bytes,
                    usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                *quad_buf = Some((buf, cap));
            }
            if let Some((buf, _)) = quad_buf.as_ref() {
                queue.write_buffer(buf, 0, bytemuck::cast_slice(quads));
            }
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
                    ReplayOp::Quad {
                        pipeline,
                        bind_group,
                        slot,
                        vertices,
                    } => {
                        let Some((qb, _)) = quad_buf.as_ref() else { continue };
                        if (*slot as usize) >= quads.len() {
                            continue;
                        }
                        let off = u64::from(*slot) * inst_bytes;
                        pass.set_pipeline(pipeline);
                        pass.set_bind_group(0, bind_group, &[]);
                        pass.set_vertex_buffer(0, qb.slice(off..off + inst_bytes));
                        bound_vb = BoundVb::None;
                        pass.draw(0..*vertices, 0..1);
                    }
                }
            }
        }
        encoder.finish()
    }
}

impl Renderer {
    /// Captures a `Send + Sync` [`SpatialFrameReplay`] for the last committed frame, or `None`
    /// when the frame uses unsupported isolated layers, effects, backdrops, native surfaces, LCD
    /// dual-source blending, pending atlas fills, or an unsupported format/pipeline.
    ///
    /// `rect_overrides` must be sorted in strictly ascending order of logical instance index and
    /// names plain `Kind::Rect` instances to draw from the worker's dynamic quad buffer.
    ///
    /// Uses the general (non-pinned) frame pipeline so `SpatialNode` rows may freely transition
    /// between integer and fractional offsets or unit and translucent opacity during replay.
    #[doc(hidden)]
    pub fn capture_spatial_replay(
        &self,
        format: rune_gpu::TextureFormat,
        size: (u32, u32),
        clear: [f32; 4],
        rect_overrides: &[(u32, Instance)],
    ) -> Option<SpatialFrameReplay> {
        let has_layers = !self.layers.plan_is_empty() || !self.layers.plan.is_empty();
        if self.count == 0
            || size.0 == 0
            || size.1 == 0
            || format != self.format
            || self.layers.viewport != size
            || !self.effects.is_empty()
            || self.backdrop_used
            || self.has_backdrop_blur()
            || self.lcd_frame
            || self.layer_blend(None) == Blend::PlusLighter
            || (!self.uploads.has_active_spatial_nodes() && !has_layers && rect_overrides.is_empty())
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

        if self.uploads.is_chunk_mode_active() {
            if has_layers {
                return None;
            }
            #[cfg(any(feature = "uber-shaders", test))]
            return self.capture_chunk_replay(
                format,
                size,
                clear,
                spatial_buf,
                frame_pipeline,
                rect_overrides,
            );
            #[cfg(not(any(feature = "uber-shaders", test)))]
            return None;
        }

        let layer_entries = if has_layers {
            self.capture_replay_layers(format)?
        } else {
            Vec::new()
        };
        self.capture_flat_replay(
            format,
            size,
            clear,
            spatial_buf,
            frame_pipeline,
            &layer_entries,
            rect_overrides,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn capture_flat_replay(
        &self,
        format: rune_gpu::TextureFormat,
        size: (u32, u32),
        clear: [f32; 4],
        spatial_buf: rune_gpu::Buffer,
        frame_pipeline: &rune_gpu::RenderPipeline,
        layer_entries: &[ReplayLayerEntry],
        rect_overrides: &[(u32, Instance)],
    ) -> Option<SpatialFrameReplay> {
        let wide_vertices = super::culled::frame_vertex_count(&self.uber);
        let compact_gpu = self.compact_glyphs.active();
        #[cfg(any(feature = "uber-shaders", test))]
        let compact_active = compact_gpu.filter(|cg| {
            self.vertex_entry == "vs"
                && !cg.plan.is_empty()
                && cg.sync.is_synced()
                && !cg.plan.has_lcd_runs()
                && cg.pipeline_for(format).is_some()
        });
        #[cfg(any(feature = "uber-shaders", test))]
        if compact_active.is_none()
            && let Some(cg) = compact_gpu
            && (!cg.plan.is_empty() || !cg.wide_skipped.is_empty())
        {
            return None;
        }
        #[cfg(not(any(feature = "uber-shaders", test)))]
        if let Some(cg) = compact_gpu
            && (!cg.plan.is_empty() || !cg.wide_skipped.is_empty())
        {
            return None;
        }
        #[cfg(any(feature = "uber-shaders", test))]
        let compact_runs = compact_active.map_or(&[][..], |cg| &cg.plan.runs[..]);

        let mut ops = Vec::with_capacity(self.image_batches.len() + layer_entries.len());
        let mut quad_slots = Vec::new();
        let mut used_wide = false;
        #[cfg(any(feature = "uber-shaders", test))]
        let mut used_compact = false;

        let mut emit_range = |range: Range<u32>,
                              ops: &mut Vec<ReplayOp>,
                              quad_slots: &mut Vec<ReplayQuadSlot>|
         -> bool {
            if range.is_empty() {
                return true;
            }
            for (batch, bind_kind) in &self.image_batches {
                let span = batch.start.max(range.start)..batch.end.min(range.end);
                if span.is_empty() {
                    continue;
                }
                let Some(bind) = self.resolve_replay_bind(*bind_kind, &self.kinds, span.clone())
                else {
                    return false;
                };
                #[cfg(any(feature = "uber-shaders", test))]
                {
                    let mut failed = false;
                    super::compact_glyph::for_each_draw_segment(span, compact_runs, |seg| {
                        if failed {
                            return;
                        }
                        match seg {
                            super::compact_glyph::DrawSegment::Wide(sub) => {
                                let base = sub.start;
                                push_wide_with_overrides(
                                    ops,
                                    quad_slots,
                                    &mut used_wide,
                                    frame_pipeline,
                                    bind,
                                    wide_vertices,
                                    sub,
                                    base,
                                    rect_overrides,
                                );
                            }
                            super::compact_glyph::DrawSegment::Compact {
                                wide,
                                compact,
                                style_block,
                                is_lcd,
                                ..
                            } => {
                                let Some(cg) = compact_active else {
                                    failed = true;
                                    return;
                                };
                                if is_lcd || overrides_overlap(rect_overrides, &wide) {
                                    failed = true;
                                    return;
                                }
                                let Some(pipe) = cg.pipeline_for_run(format, false) else {
                                    failed = true;
                                    return;
                                };
                                used_compact = true;
                                ops.push(ReplayOp::Compact {
                                    pipeline: pipe.clone(),
                                    bind_group: bind.clone(),
                                    style_offset: cg.dynamic_offset(style_block),
                                    instances: compact,
                                });
                            }
                        }
                    });
                    if failed {
                        return false;
                    }
                }
                #[cfg(not(any(feature = "uber-shaders", test)))]
                {
                    let base = span.start;
                    push_wide_with_overrides(
                        ops,
                        quad_slots,
                        &mut used_wide,
                        frame_pipeline,
                        bind,
                        wide_vertices,
                        span,
                        base,
                        rect_overrides,
                    );
                }
            }
            true
        };

        let mut cursor = 0u32;
        for entry in layer_entries {
            let (begin, end) = match entry {
                ReplayLayerEntry::Skip { begin, end }
                | ReplayLayerEntry::Composite { begin, end, .. } => (*begin, *end),
            };
            if begin < cursor || end < begin || end >= self.count {
                return None;
            }
            if !emit_range(cursor..begin, &mut ops, &mut quad_slots) {
                return None;
            }
            if let ReplayLayerEntry::Composite {
                pipeline,
                bind_group,
                base_quad,
                rect,
                is_affine,
                hw_bilinear,
                spatial_mask,
                ..
            } = entry
            {
                let slot = quad_slots.len() as u32;
                quad_slots.push(ReplayQuadSlot {
                    inst_idx: begin, is_layer: true, is_affine: *is_affine, hw_bilinear: *hw_bilinear,
                    rect: *rect, base_quad: *base_quad, spatial_mask: *spatial_mask,
                });
                ops.push(ReplayOp::Quad { pipeline: pipeline.clone(), bind_group: bind_group.clone(), slot, vertices: 4 });
            }
            cursor = end + 1;
        }
        if !emit_range(cursor..self.count, &mut ops, &mut quad_slots) {
            return None;
        }
        if ops.is_empty() {
            return None;
        }
        let wide_buf = used_wide.then(|| self.instances.buffer().clone());
        #[cfg(any(feature = "uber-shaders", test))]
        let (compact_buf, compact_style_bg) = if used_compact {
            let cg = compact_active?;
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
            quad_slots,
            spatial_buf,
            wide_buf,
            wide_vertices,
            #[cfg(any(feature = "uber-shaders", test))]
            compact_buf,
            #[cfg(any(feature = "uber-shaders", test))]
            compact_style_bg,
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
        rect_overrides: &[(u32, Instance)],
    ) -> Option<SpatialFrameReplay> {
        use super::chunks::ChunkCull;
        use super::compact_glyph::chunks::{ChunkDrawOp, for_each_chunk_draw_op};

        let arena = self.uploads.chunks.as_deref()?;
        if !arena.is_active() {
            return None;
        }
        let wide_vertices = super::culled::frame_vertex_count(&self.uber);
        let compact_gpu_gen = arena.compact_gpu_generation();
        let compact_gpu = self.compact_glyphs.active().filter(|cg| {
            self.vertex_entry == "vs"
                && cg.buffer_generation() == compact_gpu_gen
                && cg.pipeline_for(format).is_some()
        });
        let spatial_nodes = self.uploads.active_spatial_nodes();
        let mut last_spatial = None;
        let mut ops = Vec::new();
        let mut quad_slots = Vec::new();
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
                                let logical = (ac.logical_start + wide_range.start)
                                    ..(ac.logical_start + wide_range.end);
                                let gpu_base = ac.offset + wide_range.start;
                                push_wide_with_overrides(
                                    &mut ops,
                                    &mut quad_slots,
                                    &mut used_wide,
                                    frame_pipeline,
                                    bind,
                                    wide_vertices,
                                    logical,
                                    gpu_base,
                                    rect_overrides,
                                );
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
            quad_slots,
            spatial_buf,
            wide_buf,
            wide_vertices,
            compact_buf,
            compact_style_bg,
            ops,
        })
    }
}
