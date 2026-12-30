//! Concrete zero-vtable command encoder, render/compute pass, and descriptor types for
//! `dx12::exports`.

use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::ops::{Range, RangeBounds};
use core::sync::atomic::Ordering;
use std::sync::Arc;

use rune_alloc::SmallBuf;
use crate::win_com::d3d12::*;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferAddress, BufferAsyncError, BufferTransition, BufferUses, Color, DynamicOffset, Extent3d,
    ImageSubresourceRange, IndexFormat, MapMode, TexelCopyBufferInfo, TexelCopyTextureInfo,
    TextureTransition, TextureUses,
};

use super::super::Dx12Error;
use super::super::command::validate::{
    extract_pass_timestamps, stage_pass_begin, validate_resource_state,
};
use super::super::command::{
    Dx12CommandBuffer, Dx12CommandEncoder, Dx12ComputePassDescriptor, Dx12QuerySet,
    Dx12RenderPassColorAttachment, Dx12RenderPassDepthStencilAttachment, Dx12RenderPassDescriptor,
};
pub use super::descriptors::*;
use super::resources::{
    BindGroup, Buffer, BufferSlice, ComputePipeline, QuerySet, RenderPipeline, Texture,
    report_dx12_error, resolve_bounds,
};
use super::scratch::{ExportsEncoderSlot, ExportsScratchPool};

pub struct CommandBuffer {
    pub(crate) raw: Option<Dx12CommandBuffer>,
}
impl fmt::Debug for CommandBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportCommandBuffer").field("valid", &self.raw.is_some()).finish()
    }
}

const MAX_COLOR_ATTACHMENTS: usize = 8;

pub struct CommandEncoder {
    id: u64,
    slot: Option<Arc<ExportsEncoderSlot>>,
    pool: Option<Arc<ExportsScratchPool>>,
    hub: Arc<ErrorHub>,
}

impl Drop for CommandEncoder {
    fn drop(&mut self) {
        if let (Some(pool), Some(slot)) = (self.pool.take(), self.slot.take()) {
            pool.release(slot);
        }
    }
}

impl fmt::Debug for CommandEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let valid = self.slot().enc.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        f.debug_struct("Dx12ExportCommandEncoder")
            .field("id", &self.id)
            .field("valid", &valid)
            .finish()
    }
}
impl PartialEq for CommandEncoder {
    fn eq(&self, other: &Self) -> bool { self.id == other.id }
}
impl Eq for CommandEncoder {}
impl Hash for CommandEncoder {
    fn hash<H: Hasher>(&self, state: &mut H) { self.id.hash(state); }
}

pub(crate) fn map_buffer_uses(uses: BufferUses) -> Result<D3D12_RESOURCE_STATES, Dx12Error> {
    let mut state = super::super::map_buffer_state(uses);
    if uses.contains(BufferUses::QUERY_RESOLVE) {
        state |= D3D12_RESOURCE_STATE_COPY_DEST;
    }
    validate_resource_state(state)
}

pub(crate) fn map_texture_uses(uses: TextureUses) -> Result<D3D12_RESOURCE_STATES, Dx12Error> {
    validate_resource_state(super::super::map_texture_state(uses))
}

impl CommandEncoder {
    pub(super) fn new(
        id: u64,
        raw: Option<Dx12CommandEncoder>,
        hub: Arc<ErrorHub>,
        pool: Arc<ExportsScratchPool>,
    ) -> Self {
        let slot = pool.acquire(raw);
        Self { id, slot: Some(slot), pool: Some(pool), hub }
    }

    #[inline]
    fn slot(&self) -> &Arc<ExportsEncoderSlot> {
        self.slot.as_ref().expect("CommandEncoder not dropped")
    }

    fn with_enc(&self, f: impl FnOnce(&mut Dx12CommandEncoder)) {
        let slot = self.slot();
        if slot.active_pass.load(Ordering::Acquire) {
            self.hub.report_validation(
                "CommandEncoder: cannot record commands while a render or compute pass is active",
            );
            return;
        }
        let mut guard = slot.enc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(enc) = guard.as_mut() {
            f(enc);
        }
    }

    pub fn copy_buffer_to_buffer(
        &mut self,
        source: &Buffer,
        source_offset: BufferAddress,
        destination: &Buffer,
        destination_offset: BufferAddress,
        copy_size: impl Into<Option<BufferAddress>>,
    ) {
        let (Some(src), Some(dst)) = (source.raw_dx12(), destination.raw_dx12()) else { return };
        let size = copy_size
            .into()
            .unwrap_or_else(|| src.size().saturating_sub(source_offset));
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.copy_buffer_to_buffer(src, source_offset, dst, destination_offset, size) {
                report_dx12_error(hub, &err);
            }
        });
    }

    pub fn copy_buffer_to_texture(
        &mut self,
        source: TexelCopyBufferInfo<&Buffer>,
        destination: TexelCopyTextureInfo<&Texture>,
        copy_size: Extent3d,
    ) {
        let (Some(src), Some(dst)) = (source.buffer.raw_dx12(), destination.texture.raw_dx12()) else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.copy_buffer_to_texture_aspect(
                src, source.layout, dst, destination.mip_level, destination.origin, destination.aspect, copy_size,
            ) {
                report_dx12_error(hub, &err);
            }
        });
    }

    pub fn copy_texture_to_buffer(
        &mut self,
        source: TexelCopyTextureInfo<&Texture>,
        destination: TexelCopyBufferInfo<&Buffer>,
        copy_size: Extent3d,
    ) {
        let (Some(src), Some(dst)) = (source.texture.raw_dx12(), destination.buffer.raw_dx12()) else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.copy_texture_to_buffer_aspect(
                src, source.mip_level, source.origin, source.aspect, dst, destination.layout, copy_size,
            ) {
                report_dx12_error(hub, &err);
            }
        });
    }

    pub fn copy_texture_to_texture(
        &mut self,
        source: TexelCopyTextureInfo<&Texture>,
        destination: TexelCopyTextureInfo<&Texture>,
        copy_size: Extent3d,
    ) {
        let (Some(src), Some(dst)) = (source.texture.raw_dx12(), destination.texture.raw_dx12()) else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.copy_texture_to_texture_aspect(
                src, source.mip_level, source.origin, source.aspect,
                dst, destination.mip_level, destination.origin, destination.aspect, copy_size,
            ) {
                report_dx12_error(hub, &err);
            }
        });
    }

    pub fn clear_buffer(&mut self, buffer: &Buffer, offset: BufferAddress, size: Option<BufferAddress>) {
        let Some(buf) = buffer.raw_dx12() else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.clear_buffer(buf, offset, size) {
                report_dx12_error(hub, &err);
            }
        });
    }

    pub fn clear_texture(&mut self, texture: &Texture, range: &ImageSubresourceRange) {
        let Some(tex) = texture.raw_dx12() else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.clear_texture(tex, range) {
                report_dx12_error(hub, &err);
            }
        });
    }

    pub fn write_timestamp(&mut self, query_set: &QuerySet, query_index: u32) {
        let Some(qs) = &query_set.raw else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.write_timestamp(qs, query_index) {
                report_dx12_error(hub, &err);
            }
        });
    }

    pub fn resolve_query_set(
        &mut self,
        query_set: &QuerySet,
        query_range: Range<u32>,
        destination: &Buffer,
        destination_offset: BufferAddress,
    ) {
        let (Some(qs), Some(dst)) = (&query_set.raw, destination.raw_dx12()) else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.resolve_query_set(qs, query_range, dst, destination_offset) {
                report_dx12_error(hub, &err);
            }
        });
    }

    pub(crate) fn stage_map_or_fail<F>(
        &self,
        callback: F,
        stage: impl FnOnce(&mut Dx12CommandEncoder, F),
    ) where
        F: FnOnce(Result<(), BufferAsyncError>),
    {
        let mut callback = Some(callback);
        self.with_enc(|enc| {
            if let Some(cb) = callback.take() {
                stage(enc, cb);
            }
        });
        if let Some(cb) = callback {
            cb(Err(BufferAsyncError));
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        hub: Arc<ErrorHub>,
        active_pass: bool,
    ) -> (Self, Arc<ExportsEncoderSlot>) {
        let slot = Arc::new(ExportsEncoderSlot::default());
        slot.active_pass.store(active_pass, Ordering::Release);
        (Self { id: 0, slot: Some(Arc::clone(&slot)), pool: None, hub }, slot)
    }

    #[cfg(test)]
    pub(super) fn slot_for_test(&self) -> &Arc<ExportsEncoderSlot> {
        self.slot()
    }

    #[cfg(test)]
    pub(crate) fn invalid_buffer_for_test(hub: Arc<ErrorHub>) -> Buffer {
        Buffer::invalid(hub, 64, crate::types::BufferUsages::MAP_READ)
    }

    pub fn map_buffer_on_submit<S: RangeBounds<BufferAddress>>(
        &mut self,
        buffer: &Buffer,
        mode: MapMode,
        bounds: S,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + Send + 'static,
    ) {
        let Some(buf) = buffer.raw_dx12() else {
            callback(Err(BufferAsyncError));
            return;
        };
        let range = resolve_bounds(bounds, buf.size());
        self.stage_map_or_fail(callback, |enc, cb| enc.map_buffer_on_submit(buf, mode, range, cb));
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        let mut guard = self.slot().enc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(enc) = guard.as_mut() {
            enc.on_submitted_work_done(callback);
        }
    }

    /// Queues explicit D3D12 resource state transitions for the given buffers and textures (P1-2).
    pub fn transition_resources<'a>(
        &mut self,
        buffer_transitions: impl Iterator<Item = BufferTransition<&'a Buffer>>,
        texture_transitions: impl Iterator<Item = TextureTransition<&'a Texture>>,
    ) {
        let bufs: SmallBuf<_, 8> = buffer_transitions.collect();
        let texs: SmallBuf<_, 8> = texture_transitions.collect();
        let hub = &self.hub;
        self.with_enc(|enc| {
            let Ok(buf_targets) = bufs.iter()
                .filter_map(|bt| bt.buffer.raw_dx12().map(|r| map_buffer_uses(bt.state).map(|s| (r, s))))
                .collect::<Result<SmallBuf<_, 8>, _>>()
                .inspect_err(|err| report_dx12_error(hub, err))
            else { return };
            let Ok(tex_targets) = texs.iter()
                .filter_map(|tt| tt.texture.raw_dx12().map(|r| map_texture_uses(tt.state).map(|s| (r, &tt.selector, s))))
                .collect::<Result<SmallBuf<_, 8>, _>>()
                .inspect_err(|err| report_dx12_error(hub, err))
            else { return };
            for (raw, target) in buf_targets { enc.queue_buffer_transition(raw, target); }
            for (raw, selector, target) in tex_targets {
                match selector {
                    Some(sel) => {
                        let layers = sel.layers.start.min(raw.array_layer_count)
                            ..sel.layers.end.min(raw.array_layer_count);
                        let mips = sel.mips.start.min(raw.mip_level_count)
                            ..sel.mips.end.min(raw.mip_level_count);
                        let planes = if raw.plane_slice == 0 {
                            0..raw.plane_count()
                        } else {
                            raw.plane_slice..raw.plane_slice.saturating_add(1)
                        };
                        for layer in layers {
                            for mip in mips.clone() {
                                for plane in planes.clone() {
                                    let sub = raw.calc_subresource_plane(mip, layer, plane);
                                    enc.queue_texture_subresource(raw, sub, target);
                                }
                            }
                        }
                    }
                    None => enc.queue_texture_transition(raw, target),
                }
            }
        });
    }

    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}

    pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDescriptor<'_>) -> RenderPass<'a> {
        let hub = Arc::clone(&self.hub);
        let slot = self.slot();
        if slot
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            hub.report_validation(
                "CommandEncoder::begin_render_pass: another pass is already active on this encoder",
            );
            return RenderPass::invalid(hub);
        }
        let mut guard = slot.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else {
            slot.active_pass.store(false, Ordering::Release);
            return RenderPass::invalid(hub);
        };
        let color_len = desc.color_attachments.len();
        if color_len > MAX_COLOR_ATTACHMENTS {
            drop(guard);
            slot.active_pass.store(false, Ordering::Release);
            hub.report_validation(
                "CommandEncoder::begin_render_pass: render pass exceeds 8 color attachments",
            );
            return RenderPass::invalid(hub);
        }
        let mut color_atts: [Option<Dx12RenderPassColorAttachment<'_>>; MAX_COLOR_ATTACHMENTS] =
            [const { None }; MAX_COLOR_ATTACHMENTS];
        for (dst, src) in color_atts.iter_mut().zip(desc.color_attachments) {
            if let Some(att) = src {
                let Some(view) = &att.view.raw else {
                    slot.active_pass.store(false, Ordering::Release);
                    return RenderPass::invalid(hub);
                };
                let resolve_target = match att.resolve_target {
                    Some(r) => match &r.raw {
                        Some(v) => Some(v),
                        None => {
                            slot.active_pass.store(false, Ordering::Release);
                            return RenderPass::invalid(hub);
                        }
                    },
                    None => None,
                };
                *dst = Some(Dx12RenderPassColorAttachment { view, resolve_target, ops: att.ops });
            }
        }
        let ds_att = match &desc.depth_stencil_attachment {
            Some(ds) => match &ds.view.raw {
                Some(view) => Some(Dx12RenderPassDepthStencilAttachment {
                    view,
                    depth_ops: ds.depth_ops,
                    stencil_ops: ds.stencil_ops,
                }),
                None => {
                    slot.active_pass.store(false, Ordering::Release);
                    return RenderPass::invalid(hub);
                }
            },
            None => None,
        };
        let raw_desc = Dx12RenderPassDescriptor {
            label: desc.label,
            color_attachments: &color_atts[..color_len],
            depth_stencil_attachment: ds_att,
        };
        let ts_spec = desc.timestamp_writes.as_ref().and_then(|ts| {
            ts.query_set.raw.as_ref().map(|qs| (qs, ts.beginning_of_pass_write_index, ts.end_of_pass_write_index))
        });
        let (begin_ts, end_ts) = match extract_pass_timestamps(ts_spec) {
            Ok(v) => v,
            Err(err) => {
                slot.active_pass.store(false, Ordering::Release);
                report_dx12_error(&hub, &err);
                return RenderPass::invalid(hub);
            }
        };
        match enc.begin_render_pass_with_timestamp(&raw_desc, begin_ts) {
            Ok(mut pass) => {
                let resolves = core::mem::take(&mut pass.resolves);
                let key = pass.encoder.device_key();
                core::mem::forget(pass);
                let ctx = crate::bundle::PassContext::from_attachments(
                    raw_desc.color_attachments.len(),
                    raw_desc.color_attachments.iter().map(|a| a.as_ref().map(|c| (c.view.format, c.view.texture.sample_count()))),
                    raw_desc.depth_stencil_attachment.as_ref().map(|d| (d.view.format, d.view.texture.sample_count(), d.depth_ops.is_some(), d.stencil_ops.is_some())),
                    desc.multiview_mask,
                );
                RenderPass { slot: Some(Arc::clone(slot)), hub, resolves, end_ts, bundle_target: Some((key, ctx)), _marker: PhantomData }
            }
            Err(err) => {
                slot.active_pass.store(false, Ordering::Release);
                report_dx12_error(&hub, &err);
                RenderPass::invalid(hub)
            }
        }
    }

    #[must_use]
    pub fn begin_compute_pass<'a>(&'a mut self, desc: &ComputePassDescriptor<'_>) -> ComputePass<'a> {
        let hub = Arc::clone(&self.hub);
        let slot = self.slot();
        if slot
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            hub.report_validation(
                "CommandEncoder::begin_compute_pass: another pass is already active on this encoder",
            );
            return ComputePass::invalid(hub);
        }
        let mut guard = slot.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else {
            slot.active_pass.store(false, Ordering::Release);
            return ComputePass::invalid(hub);
        };
        let ts_spec = desc.timestamp_writes.as_ref().and_then(|ts| {
            ts.query_set.raw.as_ref().map(|qs| (qs, ts.beginning_of_pass_write_index, ts.end_of_pass_write_index))
        });
        let (begin_ts, end_ts) = match extract_pass_timestamps(ts_spec) {
            Ok(v) => v,
            Err(err) => {
                slot.active_pass.store(false, Ordering::Release);
                report_dx12_error(&hub, &err);
                return ComputePass::invalid(hub);
            }
        };
        match stage_pass_begin(
            enc,
            |e| e.begin_compute_pass(&Dx12ComputePassDescriptor { label: desc.label }).map(core::mem::forget),
            |e| begin_ts.map_or(Ok(()), |(qs, idx)| e.write_timestamp(qs, idx)),
        ) {
            Ok(()) => ComputePass {
                slot: Some(Arc::clone(slot)),
                hub,
                uav_resources: SmallBuf::new(),
                had_dispatch: false,
                end_ts,
                _marker: PhantomData,
            },
            Err(err) => {
                slot.active_pass.store(false, Ordering::Release);
                report_dx12_error(&hub, &err);
                ComputePass::invalid(hub)
            }
        }
    }

    #[must_use]
    pub fn finish(mut self) -> CommandBuffer {
        if self.slot().active_pass.load(Ordering::Acquire) {
            self.hub.report_validation(
                "CommandEncoder::finish: cannot finish encoder while a render or compute pass is still active",
            );
            return CommandBuffer { raw: None };
        }
        let mut slot = self.slot.take().expect("CommandEncoder not dropped");
        let enc = if let Some(inner) = Arc::get_mut(&mut slot) {
            inner.enc.get_mut().unwrap_or_else(|e| e.into_inner()).take()
        } else {
            slot.enc.lock().unwrap_or_else(|e| e.into_inner()).take()
        };
        if let Some(pool) = self.pool.take() {
            pool.release(slot);
        }
        let Some(enc) = enc else {
            return CommandBuffer { raw: None };
        };
        match enc.finish() {
            Ok(cb) => CommandBuffer { raw: Some(cb) },
            Err(err) => {
                report_dx12_error(&self.hub, &err);
                CommandBuffer { raw: None }
            }
        }
    }
}

pub struct RenderPass<'a> {
    slot: Option<Arc<ExportsEncoderSlot>>,
    hub: Arc<ErrorHub>,
    resolves: SmallBuf<super::super::command::pass::ResolveEntry, 2>,
    end_ts: Option<(Dx12QuerySet, u32)>,
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    bundle_target: Option<(crate::types::DeviceKey, crate::bundle::PassContext)>,
    _marker: PhantomData<&'a mut CommandEncoder>,
}

impl RenderPass<'_> {
    fn invalid(hub: Arc<ErrorHub>) -> Self {
        Self { slot: None, hub, resolves: SmallBuf::new(), end_ts: None, bundle_target: None, _marker: PhantomData }
    }

    /// Erases the borrow on [`CommandEncoder`], matching `wgpu::RenderPass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> RenderPass<'static> {
        RenderPass {
            slot: self.slot.take(),
            hub: Arc::clone(&self.hub),
            resolves: core::mem::take(&mut self.resolves),
            end_ts: self.end_ts.take(),
            bundle_target: self.bundle_target,
            _marker: PhantomData,
        }
    }

    fn with_raw_pass(&mut self, f: impl FnOnce(&mut super::super::command::Dx12RenderPass<'_>, &ErrorHub)) {
        let Some(slot) = &self.slot else {
            return;
        };
        let mut guard = slot.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else { return };
        let mut temp = super::super::command::Dx12RenderPass { encoder: enc, resolves: SmallBuf::new() };
        f(&mut temp, &self.hub);
        // Do not run `Dx12RenderPass::drop`; pass state persists on `enc` until `RenderPass::drop`.
        core::mem::forget(temp);
    }

    pub fn set_pipeline(&mut self, pipeline: &RenderPipeline) {
        match pipeline.raw() {
            Some(pl) => self.with_raw_pass(|p, _| p.set_pipeline(pl)),
            None => self.with_raw_pass(|p, _| p.clear_pipeline()),
        }
    }

    pub fn set_bind_group<'b>(
        &mut self,
        index: u32,
        bind_group: impl Into<Option<&'b BindGroup>>,
        offsets: &[DynamicOffset],
    ) {
        match bind_group.into() {
            None => self.with_raw_pass(|p, hub| {
                if let Err(err) = p.clear_bind_group(index, offsets) { report_dx12_error(hub, &err); }
            }),
            Some(bg) => match &bg.raw {
                Some(raw) => self.with_raw_pass(|p, hub| {
                    if let Err(err) = p.set_bind_group(index, raw, offsets) { report_dx12_error(hub, &err); }
                }),
                None => self.with_raw_pass(|p, hub| {
                    if let Err(err) = p.poison_bind_group(index) { report_dx12_error(hub, &err); }
                }),
            },
        }
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: BufferSlice<'_>) {
        let Some(buf) = buffer_slice.buffer.raw_dx12() else { self.with_raw_pass(|p, _| p.encoder.graphics_state.clear_vertex_buffer(slot)); return; };
        let (offset, size) = (buffer_slice.offset, buffer_slice.size);
        self.with_raw_pass(|p, _| p.set_vertex_buffer(slot, buf, offset, size));
    }

    pub fn set_index_buffer(&mut self, buffer_slice: BufferSlice<'_>, index_format: IndexFormat) {
        let Some(buf) = buffer_slice.buffer.raw_dx12() else { self.with_raw_pass(|p, _| p.encoder.graphics_state.clear_index_buffer()); return; };
        let (offset, size) = (buffer_slice.offset, buffer_slice.size);
        self.with_raw_pass(|p, _| p.set_index_buffer(buf, index_format, offset, size));
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        self.with_raw_pass(|p, _| p.set_immediates(offset, data));
    }
    pub fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, min_depth: f32, max_depth: f32) {
        self.with_raw_pass(|p, _| p.set_viewport(x, y, w, h, min_depth, max_depth));
    }
    pub fn set_scissor_rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        self.with_raw_pass(|p, _| p.set_scissor_rect(x, y, w, h));
    }
    pub fn set_blend_constant(&mut self, color: Color) {
        self.with_raw_pass(|p, _| p.set_blend_constant(color));
    }
    pub fn set_stencil_reference(&mut self, reference: u32) {
        self.with_raw_pass(|p, _| p.set_stencil_reference(reference));
    }
    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        self.with_raw_pass(|p, _| p.draw(vertices, instances));
    }
    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        self.with_raw_pass(|p, _| p.draw_indexed(indices, base_vertex, instances));
    }
    pub fn draw_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        let Some(buf) = indirect_buffer.raw_dx12() else { return };
        self.with_raw_pass(|p, hub| {
            if let Err(err) = p.draw_indirect(buf, indirect_offset) {
                report_dx12_error(hub, &err);
            }
        });
    }
    pub fn draw_indexed_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        let Some(buf) = indirect_buffer.raw_dx12() else { return };
        self.with_raw_pass(|p, hub| { if let Err(err) = p.draw_indexed_indirect(buf, indirect_offset) { report_dx12_error(hub, &err); } });
    }
    pub fn multi_draw_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress, count: u32) {
        let Some(buf) = indirect_buffer.raw_dx12() else { return };
        self.with_raw_pass(|p, hub| { if let Err(err) = p.multi_draw_indirect(buf, indirect_offset, count) { report_dx12_error(hub, &err); } });
    }
    pub fn multi_draw_indexed_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress, count: u32) {
        let Some(buf) = indirect_buffer.raw_dx12() else { return };
        self.with_raw_pass(|p, hub| { if let Err(err) = p.multi_draw_indexed_indirect(buf, indirect_offset, count) { report_dx12_error(hub, &err); } });
    }
    pub fn multi_draw_indirect_count(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress, count_buffer: &Buffer, count_buffer_offset: BufferAddress, max_count: u32) {
        let (Some(buf), Some(cb)) = (indirect_buffer.raw_dx12(), count_buffer.raw_dx12()) else { return };
        self.with_raw_pass(|p, hub| { if let Err(err) = p.multi_draw_indirect_count(buf, indirect_offset, cb, count_buffer_offset, max_count) { report_dx12_error(hub, &err); } });
    }
    pub fn multi_draw_indexed_indirect_count(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress, count_buffer: &Buffer, count_buffer_offset: BufferAddress, max_count: u32) {
        let (Some(buf), Some(cb)) = (indirect_buffer.raw_dx12(), count_buffer.raw_dx12()) else { return };
        self.with_raw_pass(|p, hub| { if let Err(err) = p.multi_draw_indexed_indirect_count(buf, indirect_offset, cb, count_buffer_offset, max_count) { report_dx12_error(hub, &err); } });
    }
    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn bundle_target(&self) -> Option<(crate::types::DeviceKey, crate::bundle::PassContext)> { self.bundle_target }
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn reset_bundle_state(&mut self) { self.with_raw_pass(|p, _| p.reset_bundle_state()); }
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn report_bundle_error(&self, msg: String) { self.hub.report_validation(msg); }
}

impl Drop for RenderPass<'_> {
    fn drop(&mut self) {
        let Some(slot) = self.slot.take() else {
            return;
        };
        let mut ts_err = None;
        let mut guard = slot.enc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(enc) = guard.as_mut() {
            // Run MSAA resolves via `Dx12RenderPass::drop`, then emit pass-end timestamp (P1-9).
            let resolves = core::mem::take(&mut self.resolves);
            if !resolves.is_empty() {
                let temp = super::super::command::Dx12RenderPass { encoder: enc, resolves };
                drop(temp);
            } else {
                enc.graphics_state.reset();
            }
            if let Some((qs, idx)) = self.end_ts.take() {
                ts_err = enc.write_timestamp(&qs, idx).err();
            }
        }
        drop(guard);
        slot.active_pass.store(false, Ordering::Release);
        if let Some(err) = ts_err { report_dx12_error(&self.hub, &err); }
    }
}

pub struct ComputePass<'a> {
    slot: Option<Arc<ExportsEncoderSlot>>,
    hub: Arc<ErrorHub>,
    uav_resources: SmallBuf<ID3D12Resource, 4>,
    had_dispatch: bool,
    end_ts: Option<(Dx12QuerySet, u32)>,
    _marker: PhantomData<&'a mut CommandEncoder>,
}

impl ComputePass<'_> {
    fn invalid(hub: Arc<ErrorHub>) -> Self {
        Self {
            slot: None,
            hub,
            uav_resources: SmallBuf::new(),
            had_dispatch: false,
            end_ts: None,
            _marker: PhantomData,
        }
    }

    /// Erases the borrow on [`CommandEncoder`], matching `wgpu::ComputePass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> ComputePass<'static> {
        ComputePass {
            slot: self.slot.take(),
            hub: Arc::clone(&self.hub),
            uav_resources: core::mem::take(&mut self.uav_resources),
            had_dispatch: self.had_dispatch,
            end_ts: self.end_ts.take(),
            _marker: PhantomData,
        }
    }

    fn with_raw_pass(&mut self, f: impl FnOnce(&mut super::super::command::Dx12ComputePass<'_>, &ErrorHub)) {
        let Some(slot) = &self.slot else {
            return;
        };
        let mut guard = slot.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else { return };
        let mut temp = super::super::command::Dx12ComputePass {
            encoder: enc,
            uav_resources: core::mem::take(&mut self.uav_resources),
            had_dispatch: self.had_dispatch,
        };
        f(&mut temp, &self.hub);
        self.uav_resources = core::mem::take(&mut temp.uav_resources);
        self.had_dispatch = temp.had_dispatch;
        // Do not run `Dx12ComputePass::drop`; pass state persists on `enc` until `ComputePass::drop`.
        core::mem::forget(temp);
    }

    pub fn set_pipeline(&mut self, pipeline: &ComputePipeline) {
        match pipeline.raw() {
            Some(pl) => self.with_raw_pass(|p, _| p.set_pipeline(pl)),
            None => self.with_raw_pass(|p, _| p.clear_pipeline()),
        }
    }

    pub fn set_bind_group<'b>(
        &mut self,
        index: u32,
        bind_group: impl Into<Option<&'b BindGroup>>,
        offsets: &[DynamicOffset],
    ) {
        match bind_group.into() {
            None => self.with_raw_pass(|p, hub| {
                if let Err(err) = p.clear_bind_group(index, offsets) { report_dx12_error(hub, &err); }
            }),
            Some(bg) => match &bg.raw {
                Some(raw) => self.with_raw_pass(|p, hub| {
                    if let Err(err) = p.set_bind_group(index, raw, offsets) { report_dx12_error(hub, &err); }
                }),
                None => self.with_raw_pass(|p, hub| {
                    if let Err(err) = p.poison_bind_group(index) { report_dx12_error(hub, &err); }
                }),
            },
        }
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        self.with_raw_pass(|p, _| p.set_immediates(offset, data));
    }
    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        self.with_raw_pass(|p, _| p.dispatch_workgroups(x, y, z));
    }
    pub fn dispatch_workgroups_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        let Some(buf) = indirect_buffer.raw_dx12() else { return };
        self.with_raw_pass(|p, hub| {
            if let Err(err) = p.dispatch_workgroups_indirect(buf, indirect_offset) {
                report_dx12_error(hub, &err);
            }
        });
    }
    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
}

impl Drop for ComputePass<'_> {
    fn drop(&mut self) {
        let Some(slot) = self.slot.take() else {
            return;
        };
        let mut ts_err = None;
        let mut guard = slot.enc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(enc) = guard.as_mut() {
            enc.compute_state.reset();
            if let Some((qs, idx)) = self.end_ts.take() {
                ts_err = enc.write_timestamp(&qs, idx).err();
            }
        }
        drop(guard);
        slot.active_pass.store(false, Ordering::Release);
        if let Some(err) = ts_err { report_dx12_error(&self.hub, &err); }
    }
}

#[cfg(test)]
#[path = "command_hub_tests.rs"]
mod command_hub_tests;