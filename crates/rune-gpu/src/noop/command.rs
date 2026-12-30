//! Pure-Rust command encoder, render/compute passes, and descriptor types for the headless `noop`
//! GPU backend.

use core::fmt;
use core::hash::{Hash, Hasher};
use core::num::NonZeroU32;
use core::ops::{Range, RangeBounds};
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::types::{
    BindGroupLayoutEntry, BufferAddress, BufferAsyncError, BufferSize, BufferTransition, Color,
    ColorTargetState, DepthStencilState, DynamicOffset, Extent3d, ImageSubresourceRange,
    IndexFormat, Label, MapMode, MultisampleState, Operations, PipelineCompilationOptions,
    PrimitiveState, TexelCopyBufferInfo, TexelCopyTextureInfo, TextureTransition,
    VertexBufferLayout,
};

use super::NoopDeviceInner;
use super::resources::{
    NoopBindGroup, NoopBindGroupLayout, NoopBuffer, NoopBufferSlice, NoopComputePipeline,
    NoopExternalTexture, NoopPipelineCache, NoopPipelineLayout, NoopQuerySet, NoopRenderPipeline,
    NoopSampler, NoopShaderModule, NoopTexture, NoopTextureView, resolve_bounds,
};

#[derive(Clone, Debug)]
pub struct BindGroupLayoutDescriptor<'a> {
    pub label: Label<'a>,
    pub entries: &'a [BindGroupLayoutEntry],
}

#[derive(Clone, Debug)]
pub struct BufferBinding<'a> {
    pub buffer: &'a NoopBuffer,
    pub offset: BufferAddress,
    pub size: Option<BufferSize>,
}

#[derive(Clone, Debug)]
pub enum BindingResource<'a> {
    Buffer(BufferBinding<'a>),
    BufferArray(&'a [BufferBinding<'a>]),
    Sampler(&'a NoopSampler),
    SamplerArray(&'a [&'a NoopSampler]),
    TextureView(&'a NoopTextureView),
    TextureViewArray(&'a [&'a NoopTextureView]),
    ExternalTexture(&'a NoopExternalTexture),
}

#[derive(Clone, Debug)]
pub struct BindGroupEntry<'a> {
    pub binding: u32,
    pub resource: BindingResource<'a>,
}

#[derive(Clone, Debug)]
pub struct BindGroupDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: &'a NoopBindGroupLayout,
    pub entries: &'a [BindGroupEntry<'a>],
}

#[derive(Clone, Debug)]
pub struct PipelineLayoutDescriptor<'a> {
    pub label: Label<'a>,
    pub bind_group_layouts: &'a [Option<&'a NoopBindGroupLayout>],
    pub immediate_size: u32,
}

#[derive(Clone, Debug)]
pub struct VertexState<'a> {
    pub module: &'a NoopShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub buffers: &'a [Option<VertexBufferLayout<'a>>],
}

#[derive(Clone, Debug)]
pub struct FragmentState<'a> {
    pub module: &'a NoopShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub targets: &'a [Option<ColorTargetState>],
}

#[derive(Clone, Debug)]
pub struct RenderPipelineDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: Option<&'a NoopPipelineLayout>,
    pub vertex: VertexState<'a>,
    pub primitive: PrimitiveState,
    pub depth_stencil: Option<DepthStencilState>,
    pub multisample: MultisampleState,
    pub fragment: Option<FragmentState<'a>>,
    pub multiview_mask: Option<NonZeroU32>,
    pub cache: Option<&'a NoopPipelineCache>,
}

#[derive(Clone, Debug)]
pub struct ComputePipelineDescriptor<'a> {
    pub label: Label<'a>,
    pub layout: Option<&'a NoopPipelineLayout>,
    pub module: &'a NoopShaderModule,
    pub entry_point: Option<&'a str>,
    pub compilation_options: PipelineCompilationOptions<'a>,
    pub cache: Option<&'a NoopPipelineCache>,
}

#[derive(Clone, Debug)]
pub struct RenderPassColorAttachment<'tex> {
    pub view: &'tex NoopTextureView,
    pub depth_slice: Option<u32>,
    pub resolve_target: Option<&'tex NoopTextureView>,
    pub ops: Operations<Color>,
}

#[derive(Clone, Debug)]
pub struct RenderPassDepthStencilAttachment<'tex> {
    pub view: &'tex NoopTextureView,
    pub depth_ops: Option<Operations<f32>>,
    pub stencil_ops: Option<Operations<u32>>,
}

#[derive(Clone, Debug)]
pub struct RenderPassTimestampWrites<'a> {
    pub query_set: &'a NoopQuerySet,
    pub beginning_of_pass_write_index: Option<u32>,
    pub end_of_pass_write_index: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct RenderPassDescriptor<'a> {
    pub label: Label<'a>,
    pub color_attachments: &'a [Option<RenderPassColorAttachment<'a>>],
    pub depth_stencil_attachment: Option<RenderPassDepthStencilAttachment<'a>>,
    pub timestamp_writes: Option<RenderPassTimestampWrites<'a>>,
    pub occlusion_query_set: Option<&'a NoopQuerySet>,
    pub multiview_mask: Option<NonZeroU32>,
}

#[derive(Clone, Debug)]
pub struct ComputePassTimestampWrites<'a> {
    pub query_set: &'a NoopQuerySet,
    pub beginning_of_pass_write_index: Option<u32>,
    pub end_of_pass_write_index: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct ComputePassDescriptor<'a> {
    pub label: Label<'a>,
    pub timestamp_writes: Option<ComputePassTimestampWrites<'a>>,
}

pub(crate) enum RecordedOp {
    CopyBuffer {
        src: NoopBuffer,
        src_offset: u64,
        dst: NoopBuffer,
        dst_offset: u64,
        size: u64,
    },
    CopyBufferToTexture {
        src: NoopBuffer,
        layout: crate::types::TexelCopyBufferLayout,
        dst: NoopTexture,
        mip_level: u32,
        origin: crate::types::Origin3d,
        size: Extent3d,
    },
    CopyTextureToBuffer {
        src: NoopTexture,
        mip_level: u32,
        origin: crate::types::Origin3d,
        dst: NoopBuffer,
        layout: crate::types::TexelCopyBufferLayout,
        size: Extent3d,
    },
    CopyTextureToTexture {
        src: NoopTexture,
        src_mip: u32,
        src_origin: crate::types::Origin3d,
        dst: NoopTexture,
        dst_mip: u32,
        dst_origin: crate::types::Origin3d,
        size: Extent3d,
    },
    ClearBuffer {
        buffer: NoopBuffer,
        offset: u64,
        size: u64,
    },
    ClearTexture {
        texture: NoopTexture,
        range: ImageSubresourceRange,
    },
    MapOnSubmit {
        buffer: NoopBuffer,
        mode: MapMode,
        range: Range<u64>,
        callback: super::NoopMapCb,
    },
}

/// Recorded headless command buffer executed in submission order by [`super::NoopQueue::submit`].
pub struct NoopCommandBuffer {
    pub(crate) ops: Vec<RecordedOp>,
    pub(crate) work_done: Vec<super::NoopThunk>,
}

impl fmt::Debug for NoopCommandBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoopCommandBuffer")
            .field("ops", &self.ops.len())
            .finish()
    }
}

/// Headless command encoder recording buffer transfers, clears, and deferred submit callbacks.
pub struct NoopCommandEncoder {
    id: u64,
    device: Arc<NoopDeviceInner>,
    active_pass: Arc<AtomicBool>,
    ops: Vec<RecordedOp>,
    work_done: std::sync::Mutex<Vec<super::NoopThunk>>,
}

impl fmt::Debug for NoopCommandEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoopCommandEncoder")
            .field("id", &self.id)
            .finish()
    }
}

impl PartialEq for NoopCommandEncoder {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for NoopCommandEncoder {}

impl Hash for NoopCommandEncoder {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl NoopCommandEncoder {
    pub(crate) fn new(device: &Arc<NoopDeviceInner>, id: u64) -> Self {
        Self {
            id,
            device: Arc::clone(device),
            active_pass: Arc::new(AtomicBool::new(false)),
            ops: Vec::new(),
            work_done: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn ensure_unlocked(&self, op: &str) -> bool {
        if self.active_pass.load(Ordering::Acquire) {
            self.device.hub.report_validation(format!(
                "CommandEncoder::{op}: cannot encode while a render or compute pass is still active"
            ));
            false
        } else {
            true
        }
    }

    pub fn copy_buffer_to_buffer(
        &mut self,
        source: &NoopBuffer,
        source_offset: BufferAddress,
        destination: &NoopBuffer,
        destination_offset: BufferAddress,
        copy_size: impl Into<Option<BufferAddress>>,
    ) {
        if !self.ensure_unlocked("copy_buffer_to_buffer") { return; }
        let size = copy_size
            .into()
            .unwrap_or_else(|| source.size().saturating_sub(source_offset));
        self.ops.push(RecordedOp::CopyBuffer {
            src: source.clone(),
            src_offset: source_offset,
            dst: destination.clone(),
            dst_offset: destination_offset,
            size,
        });
    }

    pub fn copy_buffer_to_texture(
        &mut self,
        source: TexelCopyBufferInfo<&NoopBuffer>,
        destination: TexelCopyTextureInfo<&NoopTexture>,
        copy_size: Extent3d,
    ) {
        if !self.ensure_unlocked("copy_buffer_to_texture") { return; }
        self.ops.push(RecordedOp::CopyBufferToTexture {
            src: source.buffer.clone(),
            layout: source.layout,
            dst: destination.texture.clone(),
            mip_level: destination.mip_level,
            origin: destination.origin,
            size: copy_size,
        });
    }

    pub fn copy_texture_to_buffer(
        &mut self,
        source: TexelCopyTextureInfo<&NoopTexture>,
        destination: TexelCopyBufferInfo<&NoopBuffer>,
        copy_size: Extent3d,
    ) {
        if !self.ensure_unlocked("copy_texture_to_buffer") { return; }
        self.ops.push(RecordedOp::CopyTextureToBuffer {
            src: source.texture.clone(),
            mip_level: source.mip_level,
            origin: source.origin,
            dst: destination.buffer.clone(),
            layout: destination.layout,
            size: copy_size,
        });
    }

    pub fn copy_texture_to_texture(
        &mut self,
        source: TexelCopyTextureInfo<&NoopTexture>,
        destination: TexelCopyTextureInfo<&NoopTexture>,
        copy_size: Extent3d,
    ) {
        if !self.ensure_unlocked("copy_texture_to_texture") { return; }
        self.ops.push(RecordedOp::CopyTextureToTexture {
            src: source.texture.clone(),
            src_mip: source.mip_level,
            src_origin: source.origin,
            dst: destination.texture.clone(),
            dst_mip: destination.mip_level,
            dst_origin: destination.origin,
            size: copy_size,
        });
    }

    pub fn clear_buffer(
        &mut self,
        buffer: &NoopBuffer,
        offset: BufferAddress,
        size: Option<BufferAddress>,
    ) {
        if !self.ensure_unlocked("clear_buffer") { return; }
        let len = size.unwrap_or_else(|| buffer.size().saturating_sub(offset));
        self.ops.push(RecordedOp::ClearBuffer {
            buffer: buffer.clone(),
            offset,
            size: len,
        });
    }

    pub fn clear_texture(
        &mut self,
        texture: &NoopTexture,
        subresource_range: &ImageSubresourceRange,
    ) {
        if !self.ensure_unlocked("clear_texture") { return; }
        self.ops.push(RecordedOp::ClearTexture {
            texture: texture.clone(),
            range: *subresource_range,
        });
    }

    pub fn write_timestamp(&mut self, _query_set: &NoopQuerySet, _query_index: u32) {}

    pub fn resolve_query_set(
        &mut self,
        _query_set: &NoopQuerySet,
        _query_range: Range<u32>,
        _destination: &NoopBuffer,
        _destination_offset: BufferAddress,
    ) {
    }

    pub fn map_buffer_on_submit<S: RangeBounds<BufferAddress>>(
        &mut self,
        buffer: &NoopBuffer,
        mode: MapMode,
        bounds: S,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + crate::types::WasmNotSend + 'static,
    ) {
        let range = resolve_bounds(bounds, buffer.size());
        self.ops.push(RecordedOp::MapOnSubmit {
            buffer: buffer.clone(),
            mode,
            range,
            callback: Box::new(callback),
        });
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + crate::types::WasmNotSend + 'static) {
        self.work_done
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Box::new(callback));
    }

    pub fn transition_resources<'a>(
        &mut self,
        _buffer_transitions: impl Iterator<Item = BufferTransition<&'a NoopBuffer>>,
        _texture_transitions: impl Iterator<Item = TextureTransition<&'a NoopTexture>>,
    ) {
    }

    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}

    pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDescriptor<'_>) -> NoopRenderPass<'a> {
        let acquired = self
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if !acquired {
            self.device.hub.report_validation(
                "CommandEncoder::begin_render_pass: another pass is already active on this encoder",
            );
        }
        let bundle_target = acquired.then(|| {
            (
                self.device.key,
                crate::bundle::PassContext::from_attachments(
                    desc.color_attachments.len(),
                    desc.color_attachments.iter().map(|a| {
                        a.as_ref().map(|c| (c.view.format(), c.view.texture().sample_count()))
                    }),
                    desc.depth_stencil_attachment.as_ref().map(|d| {
                        (
                            d.view.format(),
                            d.view.texture().sample_count(),
                            d.depth_ops.is_some(),
                            d.stencil_ops.is_some(),
                        )
                    }),
                    desc.multiview_mask,
                ),
            )
        });
        NoopRenderPass {
            active_pass: acquired.then(|| Arc::clone(&self.active_pass)),
            hub: Arc::clone(&self.device.hub),
            bundle_target,
            _marker: core::marker::PhantomData,
        }
    }

    #[must_use]
    pub fn begin_compute_pass<'a>(&'a mut self, _desc: &ComputePassDescriptor<'_>) -> NoopComputePass<'a> {
        let acquired = self
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if !acquired {
            self.device.hub.report_validation(
                "CommandEncoder::begin_compute_pass: another pass is already active on this encoder",
            );
        }
        NoopComputePass {
            active_pass: acquired.then(|| Arc::clone(&self.active_pass)),
            _marker: core::marker::PhantomData,
        }
    }

    #[must_use]
    pub fn finish(self) -> NoopCommandBuffer {
        if !self.ensure_unlocked("finish") {
            return NoopCommandBuffer { ops: Vec::new(), work_done: Vec::new() };
        }
        let work_done = self.work_done.into_inner().unwrap_or_else(|e| e.into_inner());
        NoopCommandBuffer { ops: self.ops, work_done }
    }
}

pub struct NoopRenderPass<'a> {
    active_pass: Option<Arc<AtomicBool>>,
    #[allow(dead_code)]
    hub: Arc<crate::error_hub::ErrorHub>,
    #[allow(dead_code)]
    bundle_target: Option<(crate::types::DeviceKey, crate::bundle::PassContext)>,
    _marker: core::marker::PhantomData<&'a mut NoopCommandEncoder>,
}

impl Drop for NoopRenderPass<'_> {
    fn drop(&mut self) {
        if let Some(flag) = self.active_pass.take() {
            flag.store(false, Ordering::Release);
        }
    }
}

impl NoopRenderPass<'_> {
    #[must_use]
    pub fn forget_lifetime(mut self) -> NoopRenderPass<'static> {
        NoopRenderPass {
            active_pass: self.active_pass.take(),
            hub: Arc::clone(&self.hub),
            bundle_target: self.bundle_target.take(),
            _marker: core::marker::PhantomData,
        }
    }
    #[allow(dead_code)]
    pub(crate) fn bundle_target(&self) -> Option<(crate::types::DeviceKey, crate::bundle::PassContext)> {
        self.bundle_target
    }
    #[allow(dead_code)]
    pub(crate) fn report_bundle_error(&self, msg: String) {
        self.hub.report_validation(msg);
    }
    pub fn set_pipeline(&mut self, _pipeline: &NoopRenderPipeline) {}
    pub fn set_bind_group<'b>(&mut self, _index: u32, _bind_group: impl Into<Option<&'b NoopBindGroup>>, _offsets: &[DynamicOffset]) {}
    pub fn set_vertex_buffer(&mut self, _slot: u32, _buffer_slice: NoopBufferSlice<'_>) {}
    pub fn set_index_buffer(&mut self, _buffer_slice: NoopBufferSlice<'_>, _index_format: IndexFormat) {}
    pub fn set_immediates(&mut self, _offset: u32, _data: &[u8]) {}
    pub fn set_blend_constant(&mut self, _color: Color) {}
    pub fn set_scissor_rect(&mut self, _x: u32, _y: u32, _width: u32, _height: u32) {}
    pub fn set_viewport(&mut self, _x: f32, _y: f32, _width: f32, _height: f32, _min_depth: f32, _max_depth: f32) {}
    pub fn set_stencil_reference(&mut self, _reference: u32) {}
    pub fn draw(&mut self, _vertices: Range<u32>, _instances: Range<u32>) {}
    pub fn draw_indexed(&mut self, _indices: Range<u32>, _base_vertex: i32, _instances: Range<u32>) {}
    pub fn draw_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress) {}
    pub fn draw_indexed_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress) {}
    pub fn multi_draw_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress, _count: u32) {}
    pub fn multi_draw_indexed_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress, _count: u32) {}
    pub fn multi_draw_indirect_count(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress, _count_buffer: &NoopBuffer, _count_buffer_offset: BufferAddress, _max_count: u32) {}
    pub fn multi_draw_indexed_indirect_count(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress, _count_buffer: &NoopBuffer, _count_buffer_offset: BufferAddress, _max_count: u32) {}
    pub fn write_timestamp(&mut self, _query_set: &NoopQuerySet, _query_index: u32) {}
    pub fn begin_occlusion_query(&mut self, _query_index: u32) {}
    pub fn end_occlusion_query(&mut self) {}
    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
}

/// Owned render pass handle returned by [`NoopRenderPass::forget_lifetime`].
#[derive(Debug, Default)]
pub struct NoopRenderPassOwned;

impl NoopRenderPassOwned {
    pub fn set_pipeline(&mut self, _pipeline: &NoopRenderPipeline) {}
    pub fn set_bind_group(&mut self, _index: u32, _bind_group: Option<&NoopBindGroup>, _offsets: &[DynamicOffset]) {}
    pub fn set_vertex_buffer(&mut self, _slot: u32, _buffer_slice: NoopBufferSlice<'_>) {}
    pub fn set_index_buffer(&mut self, _buffer_slice: NoopBufferSlice<'_>, _index_format: IndexFormat) {}
    pub fn set_immediates(&mut self, _offset: u32, _data: &[u8]) {}
    pub fn set_blend_constant(&mut self, _color: Color) {}
    pub fn set_scissor_rect(&mut self, _x: u32, _y: u32, _width: u32, _height: u32) {}
    pub fn set_viewport(&mut self, _x: f32, _y: f32, _width: f32, _height: f32, _min_depth: f32, _max_depth: f32) {}
    pub fn set_stencil_reference(&mut self, _reference: u32) {}
    pub fn draw(&mut self, _vertices: Range<u32>, _instances: Range<u32>) {}
    pub fn draw_indexed(&mut self, _indices: Range<u32>, _base_vertex: i32, _instances: Range<u32>) {}
    pub fn draw_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress) {}
    pub fn draw_indexed_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress) {}
    pub fn multi_draw_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress, _count: u32) {}
    pub fn multi_draw_indexed_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress, _count: u32) {}
    pub fn multi_draw_indirect_count(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress, _count_buffer: &NoopBuffer, _count_buffer_offset: BufferAddress, _max_count: u32) {}
    pub fn multi_draw_indexed_indirect_count(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress, _count_buffer: &NoopBuffer, _count_buffer_offset: BufferAddress, _max_count: u32) {}
    pub fn write_timestamp(&mut self, _query_set: &NoopQuerySet, _query_index: u32) {}
    pub fn begin_occlusion_query(&mut self, _query_index: u32) {}
    pub fn end_occlusion_query(&mut self) {}
}

pub struct NoopComputePass<'a> {
    active_pass: Option<Arc<AtomicBool>>,
    _marker: core::marker::PhantomData<&'a mut NoopCommandEncoder>,
}

impl Drop for NoopComputePass<'_> {
    fn drop(&mut self) {
        if let Some(flag) = self.active_pass.take() {
            flag.store(false, Ordering::Release);
        }
    }
}

impl NoopComputePass<'_> {
    #[must_use]
    pub fn forget_lifetime(mut self) -> NoopComputePass<'static> {
        NoopComputePass {
            active_pass: self.active_pass.take(),
            _marker: core::marker::PhantomData,
        }
    }
    pub fn set_pipeline(&mut self, _pipeline: &NoopComputePipeline) {}
    pub fn set_bind_group<'b>(&mut self, _index: u32, _bind_group: impl Into<Option<&'b NoopBindGroup>>, _offsets: &[DynamicOffset]) {}
    pub fn set_immediates(&mut self, _offset: u32, _data: &[u8]) {}
    pub fn dispatch_workgroups(&mut self, _x: u32, _y: u32, _z: u32) {}
    pub fn dispatch_workgroups_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress) {}
    pub fn write_timestamp(&mut self, _query_set: &NoopQuerySet, _query_index: u32) {}
    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
}

/// Owned compute pass handle returned by [`NoopComputePass::forget_lifetime`].
#[derive(Debug, Default)]
pub struct NoopComputePassOwned;

impl NoopComputePassOwned {
    pub fn set_pipeline(&mut self, _pipeline: &NoopComputePipeline) {}
    pub fn set_bind_group(&mut self, _index: u32, _bind_group: Option<&NoopBindGroup>, _offsets: &[DynamicOffset]) {}
    pub fn set_immediates(&mut self, _offset: u32, _data: &[u8]) {}
    pub fn dispatch_workgroups(&mut self, _x: u32, _y: u32, _z: u32) {}
    pub fn dispatch_workgroups_indirect(&mut self, _indirect_buffer: &NoopBuffer, _indirect_offset: BufferAddress) {}
    pub fn write_timestamp(&mut self, _query_set: &NoopQuerySet, _query_index: u32) {}
}