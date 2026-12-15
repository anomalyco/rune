//! Zero-vtable concrete Metal command encoder, render/compute passes, and descriptor types for
//! `metal::exports`.

#![allow(unsafe_code)]

use core::fmt;
use core::hash::{Hash, Hasher};
use core::num::NonZeroU32;
use core::ops::{Range, RangeBounds};
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use objc2::runtime::ProtocolObject;
use objc2_foundation::NSRange;
use objc2_metal::{MTLBlitCommandEncoder, MTLEvent, MTLRenderCommandEncoder, MTLScissorRect, MTLViewport};

use crate::types::{
    BindGroupLayoutEntry, BufferAddress, BufferAsyncError, BufferSize, BufferTransition, Color,
    ColorTargetState, DepthStencilState, DynamicOffset, Extent3d, ImageSubresourceRange,
    IndexFormat, Label, MapMode, MultisampleState, Operations, PipelineCompilationOptions,
    PrimitiveState, TexelCopyBufferInfo, TexelCopyTextureInfo, TextureTransition,
    VertexBufferLayout,
};

use super::super::compute::MetalComputePass;
use super::super::encode::{MetalCommandBuffer, MetalEncoder};
use super::super::pass::MetalPass;
use super::convert::{
    to_wgpu_aspect, to_wgpu_color, to_wgpu_extent, to_wgpu_index_format, to_wgpu_load_op,
    to_wgpu_origin, to_wgpu_store_op, to_wgpu_subresource_range, to_wgpu_texel_layout,
};
use super::resources::{
    BindGroup, BindGroupLayout, Buffer, BufferSlice, ComputePipeline, ExternalTexture,
    PipelineCache, PipelineLayout, QuerySet, RenderPipeline, Sampler, ShaderModule, Texture,
    TextureView, resolve_bounds,
};

#[derive(Clone, Debug)]
pub struct BindGroupLayoutDescriptor<'a> {
    pub label: Label<'a>,
    pub entries: &'a [BindGroupLayoutEntry],
}

#[derive(Clone, Debug)]
pub struct BufferBinding<'a> {
    pub buffer: &'a Buffer,
    pub offset: BufferAddress,
    pub size: Option<BufferSize>,
}

#[derive(Clone, Debug)]
pub enum BindingResource<'a> {
    Buffer(BufferBinding<'a>),
    BufferArray(&'a [BufferBinding<'a>]),
    Sampler(&'a Sampler),
    SamplerArray(&'a [&'a Sampler]),
    TextureView(&'a TextureView),
    TextureViewArray(&'a [&'a TextureView]),
    ExternalTexture(&'a ExternalTexture),
}

#[derive(Clone, Debug)]
pub struct BindGroupEntry<'a> {
    pub binding: u32,
    pub resource: BindingResource<'a>,
}

#[derive(Clone, Debug)]
pub struct BindGroupDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: &'a BindGroupLayout,
    pub entries: &'a [BindGroupEntry<'a>],
}

#[derive(Clone, Debug)]
pub struct PipelineLayoutDescriptor<'a> {
    pub label: Label<'a>,
    pub bind_group_layouts: &'a [Option<&'a BindGroupLayout>],
    pub immediate_size: u32,
}

#[derive(Clone, Debug)]
pub struct VertexState<'a> {
    pub module: &'a ShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub buffers: &'a [Option<VertexBufferLayout<'a>>],
}

#[derive(Clone, Debug)]
pub struct FragmentState<'a> {
    pub module: &'a ShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub targets: &'a [Option<ColorTargetState>],
}

#[derive(Clone, Debug)]
pub struct RenderPipelineDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: Option<&'a PipelineLayout>,
    pub vertex: VertexState<'a>,
    pub primitive: PrimitiveState,
    pub depth_stencil: Option<DepthStencilState>,
    pub multisample: MultisampleState,
    pub fragment: Option<FragmentState<'a>>,
    pub multiview_mask: Option<NonZeroU32>,
    pub cache: Option<&'a PipelineCache>,
}

#[derive(Clone, Debug)]
pub struct ComputePipelineDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: Option<&'a PipelineLayout>,
    pub module: &'a ShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub cache: Option<&'a PipelineCache>,
}

#[derive(Clone, Debug)]
pub struct RenderPassColorAttachment<'tex> {
    pub view: &'tex TextureView,
    pub depth_slice: Option<u32>,
    pub resolve_target: Option<&'tex TextureView>,
    pub ops: Operations<Color>,
}

#[derive(Clone, Debug)]
pub struct RenderPassDepthStencilAttachment<'tex> {
    pub view: &'tex TextureView,
    pub depth_ops: Option<Operations<f32>>,
    pub stencil_ops: Option<Operations<u32>>,
}

#[derive(Clone, Debug)]
pub struct RenderPassTimestampWrites<'a> {
    pub query_set: &'a QuerySet,
    pub beginning_of_pass_write_index: Option<u32>,
    pub end_of_pass_write_index: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct RenderPassDescriptor<'a> {
    pub label: Label<'a>,
    pub color_attachments: &'a [Option<RenderPassColorAttachment<'a>>],
    pub depth_stencil_attachment: Option<RenderPassDepthStencilAttachment<'a>>,
    pub timestamp_writes: Option<RenderPassTimestampWrites<'a>>,
    pub occlusion_query_set: Option<&'a QuerySet>,
    pub multiview_mask: Option<NonZeroU32>,
}

#[derive(Clone, Debug)]
pub struct ComputePassTimestampWrites<'a> {
    pub query_set: &'a QuerySet,
    pub beginning_of_pass_write_index: Option<u32>,
    pub end_of_pass_write_index: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct ComputePassDescriptor<'a> {
    pub label: Label<'a>,
    pub timestamp_writes: Option<ComputePassTimestampWrites<'a>>,
}

pub(crate) type DeferredMapFn = Box<dyn FnOnce(Result<(), BufferAsyncError>) + Send + 'static>;
pub(crate) type DeferredWorkFn = Box<dyn FnOnce() + Send + 'static>;

pub struct CommandBuffer {
    pub(crate) raw: MetalCommandBuffer,
    pub(crate) used_buffers: Vec<Buffer>,
    pub(crate) deferred_maps: Vec<(Buffer, MapMode, Range<u64>, DeferredMapFn)>,
    pub(crate) work_done: Vec<DeferredWorkFn>,
}

impl fmt::Debug for CommandBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportCommandBuffer")
    }
}

pub struct CommandEncoder {
    pub(crate) shared: Arc<super::super::device::Shared>,
    pub(crate) raw: MetalEncoder,
    pub(crate) active_pass: Arc<AtomicBool>,
    pub(crate) used_buffers: Arc<Mutex<Vec<Buffer>>>,
    pub(crate) deferred_maps: Vec<(Buffer, MapMode, Range<u64>, DeferredMapFn)>,
    pub(crate) work_done: Mutex<Vec<DeferredWorkFn>>,
}

impl fmt::Debug for CommandEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportCommandEncoder")
            .field("id", &self.raw.id())
            .finish()
    }
}

impl PartialEq for CommandEncoder {
    fn eq(&self, other: &Self) -> bool {
        self.raw.id() == other.raw.id()
    }
}
impl Eq for CommandEncoder {}
impl Hash for CommandEncoder {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.raw.id().hash(state);
    }
}

impl CommandEncoder {
    pub(super) fn new(shared: Arc<super::super::device::Shared>, raw: MetalEncoder) -> Self {
        Self {
            shared,
            raw,
            active_pass: Arc::new(AtomicBool::new(false)),
            used_buffers: Arc::new(Mutex::new(Vec::new())),
            deferred_maps: Vec::new(),
            work_done: Mutex::new(Vec::new()),
        }
    }

    fn ensure_unlocked(&self, op: &str) -> bool {
        if self.active_pass.load(Ordering::Acquire) {
            self.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("CommandEncoder::{op}: cannot encode while a render or compute pass is still active"),
            );
            false
        } else {
            true
        }
    }

    fn check_gpu_buffer(&self, op: &str, buffer: &Buffer) -> bool {
        if buffer.is_mapped_or_pending() {
            self.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("CommandEncoder::{op}: cannot access a mapped or pending-map buffer on the GPU"),
            );
            return false;
        }
        self.used_buffers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(buffer.clone());
        true
    }

    /// Encodes an `MTLSharedEvent` acquire wait before subsequent passes on this encoder.
    pub fn wait_for_metal_event(&mut self, event: &ProtocolObject<dyn MTLEvent>, value: u64) {
        if !self.ensure_unlocked("wait_for_metal_event") { return; }
        self.raw.wait_for_event(event, value);
    }

    /// Encodes an `MTLSharedEvent` release signal when this encoder's command buffer finishes.
    pub fn signal_metal_event_on_finish(&mut self, event: &ProtocolObject<dyn MTLEvent>, value: u64) {
        if !self.ensure_unlocked("signal_metal_event_on_finish") { return; }
        self.raw.signal_on_finish(event, value);
    }

    pub fn copy_buffer_to_buffer(
        &mut self,
        source: &Buffer,
        source_offset: BufferAddress,
        destination: &Buffer,
        destination_offset: BufferAddress,
        copy_size: impl Into<Option<BufferAddress>>,
    ) {
        if !self.ensure_unlocked("copy_buffer_to_buffer")
            || !self.check_gpu_buffer("copy_buffer_to_buffer", source)
            || !self.check_gpu_buffer("copy_buffer_to_buffer", destination)
        {
            return;
        }
        let size = copy_size
            .into()
            .unwrap_or_else(|| source.size().saturating_sub(source_offset));
        if size == 0 {
            return;
        }
        self.raw.with_rec(|rec| {
            if rec.cb().is_none() {
                return;
            }
            let (Some(src), Some(dst)) = (source.raw.raw(), destination.raw.store.gpu_write()) else {
                return;
            };
            let Some(blit) = rec.blit("copy_buffer_to_buffer") else {
                return;
            };
            // SAFETY: caller bounds validated against Metal buffer sizes.
            unsafe {
                blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                    &src.raw,
                    source_offset as usize,
                    &dst.raw,
                    destination_offset as usize,
                    size as usize,
                );
            }
            rec.keep([src as _, dst as _]);
        });
    }

    pub fn copy_buffer_to_texture(
        &mut self,
        source: TexelCopyBufferInfo<&Buffer>,
        destination: TexelCopyTextureInfo<&Texture>,
        copy_size: Extent3d,
    ) {
        if !self.ensure_unlocked("copy_buffer_to_texture")
            || !self.check_gpu_buffer("copy_buffer_to_texture", source.buffer)
        {
            return;
        }
        self.raw.copy_buffer_to_texture_direct(
            &source.buffer.raw,
            to_wgpu_texel_layout(source.layout),
            &destination.texture.raw,
            destination.mip_level,
            to_wgpu_origin(destination.origin),
            to_wgpu_aspect(destination.aspect),
            to_wgpu_extent(copy_size),
        );
    }

    pub fn copy_texture_to_buffer(
        &mut self,
        source: TexelCopyTextureInfo<&Texture>,
        destination: TexelCopyBufferInfo<&Buffer>,
        copy_size: Extent3d,
    ) {
        if !self.ensure_unlocked("copy_texture_to_buffer")
            || !self.check_gpu_buffer("copy_texture_to_buffer", destination.buffer)
        {
            return;
        }
        self.raw.copy_texture_to_buffer_direct(
            &source.texture.raw,
            source.mip_level,
            to_wgpu_origin(source.origin),
            to_wgpu_aspect(source.aspect),
            &destination.buffer.raw,
            to_wgpu_texel_layout(destination.layout),
            to_wgpu_extent(copy_size),
        );
    }

    pub fn copy_texture_to_texture(
        &mut self,
        source: TexelCopyTextureInfo<&Texture>,
        destination: TexelCopyTextureInfo<&Texture>,
        copy_size: Extent3d,
    ) {
        if !self.ensure_unlocked("copy_texture_to_texture") { return; }
        self.raw.copy_texture_to_texture_direct(
            &source.texture.raw,
            source.mip_level,
            to_wgpu_origin(source.origin),
            to_wgpu_aspect(source.aspect),
            &destination.texture.raw,
            destination.mip_level,
            to_wgpu_origin(destination.origin),
            to_wgpu_aspect(destination.aspect),
            to_wgpu_extent(copy_size),
        );
    }

    pub fn clear_buffer(&mut self, buffer: &Buffer, offset: BufferAddress, size: Option<BufferAddress>) {
        if !self.ensure_unlocked("clear_buffer")
            || !self.check_gpu_buffer("clear_buffer", buffer)
        {
            return;
        }
        let len = size.unwrap_or_else(|| buffer.size().saturating_sub(offset));
        if len == 0 {
            return;
        }
        let Some(raw) = buffer.raw.store.gpu_write() else {
            return;
        };
        self.raw.with_rec(|rec| {
            let Some(blit) = rec.blit("clear_buffer") else {
                return;
            };
            blit.fillBuffer_range_value(&raw.raw, NSRange::new(offset as usize, len as usize), 0);
            rec.keep([raw as _]);
        });
    }

    pub fn clear_texture(&mut self, texture: &Texture, range: &ImageSubresourceRange) {
        if !self.ensure_unlocked("clear_texture") { return; }
        super::super::clear::encode_clear_texture_direct(
            &self.raw,
            &texture.raw,
            &to_wgpu_subresource_range(range),
        );
    }

    pub fn write_timestamp(&mut self, query_set: &QuerySet, query_index: u32) {
        if !self.ensure_unlocked("write_timestamp") { return; }
        super::super::query::encode_write_timestamp_direct(&self.raw, &query_set.raw, query_index);
    }

    pub fn resolve_query_set(
        &mut self,
        query_set: &QuerySet,
        query_range: Range<u32>,
        destination: &Buffer,
        destination_offset: BufferAddress,
    ) {
        if !self.ensure_unlocked("resolve_query_set")
            || !self.check_gpu_buffer("resolve_query_set", destination)
        {
            return;
        }
        let count = query_range.end.saturating_sub(query_range.start);
        if count == 0 || !query_set.raw.raw.is_valid() || !destination.raw.store.is_valid() {
            return;
        }
        let set = query_set.raw.raw.clone();
        let Some(dst) = destination.raw.store.gpu_write() else {
            return;
        };
        self.raw.with_rec(|rec| {
            let Some(blit) = rec.blit("resolve_query_set") else {
                return;
            };
            super::super::query::resolve_on_blit(blit, &set, query_range.start, count, &dst.raw, destination_offset);
            rec.keep([set as _, dst as _]);
        });
    }

    pub fn map_buffer_on_submit<S: RangeBounds<BufferAddress>>(
        &mut self,
        buffer: &Buffer,
        mode: MapMode,
        bounds: S,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + Send + 'static,
    ) {
        if !self.ensure_unlocked("map_buffer_on_submit") { return; }
        let range = resolve_bounds(bounds, buffer.size());
        self.deferred_maps.push((buffer.clone(), mode, range, Box::new(callback)));
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        if !self.ensure_unlocked("on_submitted_work_done") { return; }
        self.work_done.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(callback));
    }

    pub fn transition_resources<'a>(
        &mut self,
        _buffer_transitions: impl Iterator<Item = BufferTransition<&'a Buffer>>,
        _texture_transitions: impl Iterator<Item = TextureTransition<&'a Texture>>,
    ) {
        let _ = self.ensure_unlocked("transition_resources");
    }

    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}

    pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDescriptor<'_>) -> RenderPass<'a> {
        if self
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.shared.report(
                wgpu::ErrorFilter::Validation,
                "CommandEncoder::begin_render_pass: another pass is already active on this encoder".into(),
            );
            return RenderPass {
                raw: None,
                shared: Arc::clone(&self.shared),
                active_pass: None,
                used_buffers: Arc::clone(&self.used_buffers),
                _marker: core::marker::PhantomData,
            };
        }
        use super::super::pass::begin::{
            DirectColorAttachment, DirectDepthStencilAttachment, DirectRenderPassDesc,
        };
        let color_atts: Vec<Option<DirectColorAttachment<'_>>> = desc
            .color_attachments
            .iter()
            .map(|slot| {
                slot.as_ref().map(|att| DirectColorAttachment {
                    view: &att.view.raw,
                    depth_slice: att.depth_slice,
                    resolve_target: att.resolve_target.map(|r| &*r.raw),
                    ops: wgpu::Operations {
                        load: to_wgpu_load_op(att.ops.load, to_wgpu_color),
                        store: to_wgpu_store_op(att.ops.store),
                    },
                })
            })
            .collect();
        let ds_att = desc
            .depth_stencil_attachment
            .as_ref()
            .map(|ds| DirectDepthStencilAttachment {
                view: &ds.view.raw,
                depth_ops: ds.depth_ops.map(|o| wgpu::Operations {
                    load: to_wgpu_load_op(o.load, |v| v),
                    store: to_wgpu_store_op(o.store),
                }),
                stencil_ops: ds.stencil_ops.map(|o| wgpu::Operations {
                    load: to_wgpu_load_op(o.load, |v| v),
                    store: to_wgpu_store_op(o.store),
                }),
            });
        let ts_writes = desc.timestamp_writes.as_ref().map(|t| {
            (&*t.query_set.raw, t.beginning_of_pass_write_index, t.end_of_pass_write_index)
        });
        let raw_desc = DirectRenderPassDesc {
            label: desc.label,
            color_attachments: &color_atts,
            depth_stencil_attachment: ds_att,
            timestamp_writes: ts_writes,
            occlusion_query_set: desc.occlusion_query_set.map(|q| &*q.raw),
            multiview_mask: desc.multiview_mask,
        };
        RenderPass {
            raw: Some(MetalPass::begin_direct(self.raw.rec().clone(), &raw_desc)),
            shared: Arc::clone(&self.shared),
            active_pass: Some(Arc::clone(&self.active_pass)),
            used_buffers: Arc::clone(&self.used_buffers),
            _marker: core::marker::PhantomData,
        }
    }

    #[must_use]
    pub fn begin_compute_pass<'a>(&'a mut self, desc: &ComputePassDescriptor<'_>) -> ComputePass<'a> {
        if self
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.shared.report(
                wgpu::ErrorFilter::Validation,
                "CommandEncoder::begin_compute_pass: another pass is already active on this encoder".into(),
            );
            return ComputePass {
                raw: None,
                shared: Arc::clone(&self.shared),
                active_pass: None,
                used_buffers: Arc::clone(&self.used_buffers),
                _marker: core::marker::PhantomData,
            };
        }
        let ts_writes = desc.timestamp_writes.as_ref().map(|t| {
            (&*t.query_set.raw, t.beginning_of_pass_write_index, t.end_of_pass_write_index)
        });
        ComputePass {
            raw: Some(MetalComputePass::begin_direct(
                self.raw.rec().clone(),
                desc.label,
                ts_writes,
            )),
            shared: Arc::clone(&self.shared),
            active_pass: Some(Arc::clone(&self.active_pass)),
            used_buffers: Arc::clone(&self.used_buffers),
            _marker: core::marker::PhantomData,
        }
    }

    #[must_use]
    pub fn finish(mut self) -> CommandBuffer {
        if !self.ensure_unlocked("finish") {
            let empty = MetalEncoder::new(Arc::clone(&self.shared), None).finish_direct();
            return CommandBuffer {
                raw: empty,
                used_buffers: Vec::new(),
                deferred_maps: Vec::new(),
                work_done: Vec::new(),
            };
        }
        let raw = self.raw.finish_direct();
        let used_buffers = core::mem::take(&mut *self.used_buffers.lock().unwrap_or_else(|e| e.into_inner()));
        CommandBuffer {
            raw,
            used_buffers,
            deferred_maps: self.deferred_maps,
            work_done: self.work_done.into_inner().unwrap_or_else(|e| e.into_inner()),
        }
    }
}

pub struct RenderPass<'a> {
    raw: Option<MetalPass>,
    shared: Arc<super::super::device::Shared>,
    active_pass: Option<Arc<AtomicBool>>,
    used_buffers: Arc<Mutex<Vec<Buffer>>>,
    _marker: core::marker::PhantomData<&'a mut CommandEncoder>,
}

impl Drop for RenderPass<'_> {
    fn drop(&mut self) {
        // End the native Metal render encoder BEFORE releasing `active_pass`.
        drop(self.raw.take());
        if let Some(flag) = self.active_pass.take() {
            flag.store(false, Ordering::Release);
        }
    }
}

impl RenderPass<'_> {
    /// Erases the borrow on [`CommandEncoder`], matching `wgpu::RenderPass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> RenderPass<'static> {
        RenderPass {
            raw: self.raw.take(),
            shared: Arc::clone(&self.shared),
            active_pass: self.active_pass.take(),
            used_buffers: Arc::clone(&self.used_buffers),
            _marker: core::marker::PhantomData,
        }
    }

    fn check_buf(&self, op: &str, buffer: &Buffer) -> bool {
        if buffer.is_mapped_or_pending() {
            self.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("RenderPass::{op}: cannot bind a mapped or pending-map buffer"),
            );
            return false;
        }
        self.used_buffers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(buffer.clone());
        true
    }

    pub fn set_pipeline(&mut self, pipeline: &RenderPipeline) {
        if let (Some(p), Some(pl)) = (&mut self.raw, pipeline.raw()) {
            p.set_pipeline_raw(&pl.raw);
        }
    }
    pub fn set_bind_group<'b>(&mut self, index: u32, bind_group: impl Into<Option<&'b BindGroup>>, offsets: &[DynamicOffset]) {
        let bg = bind_group.into();
        if let Some(b) = bg {
            for buf in &b.buffers {
                if !self.check_buf("set_bind_group", buf) {
                    return;
                }
            }
        }
        if let Some(p) = &mut self.raw {
            let group = bg.and_then(|b| b.raw.as_ref()).map(|g| &g.raw);
            p.set_bind_group_raw(index, group, offsets);
        }
    }
    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: BufferSlice<'_>) {
        if !self.check_buf("set_vertex_buffer", buffer_slice.buffer) { return; }
        if let Some(p) = &mut self.raw {
            p.set_vertex_buffer_raw(slot, Some(&buffer_slice.buffer.raw.store), buffer_slice.offset);
        }
    }
    pub fn set_index_buffer(&mut self, buffer_slice: BufferSlice<'_>, index_format: IndexFormat) {
        if !self.check_buf("set_index_buffer", buffer_slice.buffer) { return; }
        if let Some(p) = &mut self.raw {
            p.set_index_buffer_raw(&buffer_slice.buffer.raw.store, to_wgpu_index_format(index_format), buffer_slice.offset);
        }
    }
    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if let Some(p) = &mut self.raw { p.set_immediates_raw(offset, data); }
    }
    pub fn set_blend_constant(&mut self, c: Color) {
        if let Some(p) = &mut self.raw {
            if let Some(enc) = &p.raw {
                enc.setBlendColorRed_green_blue_alpha(c.r as f32, c.g as f32, c.b as f32, c.a as f32);
            }
        }
    }
    pub fn set_scissor_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        if let Some(p) = &mut self.raw {
            if let Some(enc) = &p.raw {
                enc.setScissorRect(MTLScissorRect { x: x as usize, y: y as usize, width: width as usize, height: height as usize });
            }
        }
    }
    pub fn set_viewport(&mut self, x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32) {
        if let Some(p) = &mut self.raw {
            if let Some(enc) = &p.raw {
                enc.setViewport(MTLViewport {
                    originX: x.into(), originY: y.into(), width: width.into(), height: height.into(),
                    znear: min_depth.into(), zfar: max_depth.into(),
                });
            }
        }
    }
    pub fn set_stencil_reference(&mut self, reference: u32) {
        if let Some(p) = &mut self.raw {
            if let Some(enc) = &p.raw { enc.setStencilReferenceValue(reference); }
        }
    }
    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if let Some(p) = &mut self.raw { p.draw_raw(vertices, instances); }
    }
    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        if let Some(p) = &mut self.raw { p.draw_indexed_raw(indices, base_vertex, instances); }
    }
    pub fn begin_occlusion_query(&mut self, query_index: u32) {
        if let Some(p) = &mut self.raw { p.begin_occlusion_query_raw(query_index); }
    }
    pub fn end_occlusion_query(&mut self) {
        if let Some(p) = &mut self.raw { p.end_occlusion_query_raw(); }
    }
    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
}

pub struct ComputePass<'a> {
    raw: Option<MetalComputePass>,
    shared: Arc<super::super::device::Shared>,
    active_pass: Option<Arc<AtomicBool>>,
    used_buffers: Arc<Mutex<Vec<Buffer>>>,
    _marker: core::marker::PhantomData<&'a mut CommandEncoder>,
}

impl Drop for ComputePass<'_> {
    fn drop(&mut self) {
        drop(self.raw.take());
        if let Some(flag) = self.active_pass.take() {
            flag.store(false, Ordering::Release);
        }
    }
}

impl ComputePass<'_> {
    /// Erases the borrow on [`CommandEncoder`], matching `wgpu::ComputePass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> ComputePass<'static> {
        ComputePass {
            raw: self.raw.take(),
            shared: Arc::clone(&self.shared),
            active_pass: self.active_pass.take(),
            used_buffers: Arc::clone(&self.used_buffers),
            _marker: core::marker::PhantomData,
        }
    }

    fn check_buf(&self, op: &str, buffer: &Buffer) -> bool {
        if buffer.is_mapped_or_pending() {
            self.shared.report(
                wgpu::ErrorFilter::Validation,
                format!("ComputePass::{op}: cannot bind a mapped or pending-map buffer"),
            );
            return false;
        }
        self.used_buffers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(buffer.clone());
        true
    }

    pub fn set_pipeline(&mut self, pipeline: &ComputePipeline) {
        if let (Some(p), Some(pl)) = (&mut self.raw, &pipeline.raw) {
            p.set_pipeline_direct(pl);
        }
    }
    pub fn set_bind_group<'b>(&mut self, index: u32, bind_group: impl Into<Option<&'b BindGroup>>, offsets: &[DynamicOffset]) {
        let bg = bind_group.into();
        if let Some(b) = bg {
            for buf in &b.buffers {
                if !self.check_buf("set_bind_group", buf) {
                    return;
                }
            }
        }
        if let Some(p) = &mut self.raw {
            let group = bg.and_then(|b| b.raw.as_ref()).map(|g| &g.raw);
            p.set_bind_group_direct(index, group, offsets);
        }
    }
    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if let Some(p) = &mut self.raw { p.set_immediates_direct(offset, data); }
    }
    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        if let Some(p) = &mut self.raw { p.dispatch_workgroups_direct(x, y, z); }
    }
    pub fn dispatch_workgroups_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        if !self.check_buf("dispatch_workgroups_indirect", indirect_buffer) { return; }
        if let Some(p) = &mut self.raw {
            p.dispatch_workgroups_indirect_direct(&indirect_buffer.raw, indirect_offset);
        }
    }
    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
}