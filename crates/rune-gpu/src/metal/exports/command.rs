//! Zero-vtable concrete Metal command encoder, render/compute passes, and descriptor types for
//! `metal::exports`.

#![allow(unsafe_code)]

use core::fmt;
use core::hash::{Hash, Hasher};
use core::num::NonZeroU32;
use core::ops::{Range, RangeBounds};
use core::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use rune_alloc::SmallBuf;
use rune_objc::NSRange;
use rune_objc::metal::{MTLEvent, MTLScissorRect, MTLViewport};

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
use super::super::pass::begin::{
    DirectColorAttachment, DirectDepthStencilAttachment, DirectRenderPassDesc,
};
use super::resources::{
    BindGroup, BindGroupLayout, Buffer, BufferSlice, ComputePipeline, ExternalTexture, MetalMapState,
    PipelineCache, PipelineLayout, QuerySet, RenderPipeline, Sampler, ShaderModule, Texture,
    TextureView, resolve_bounds,
};
use super::{ExportsEncoderScratch, ExportsScratchPool};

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
    pub(crate) raw: Option<MetalCommandBuffer>,
    pub(crate) used_buffers: Vec<Arc<MetalMapState>>,
    pub(crate) deferred_maps: Vec<(Buffer, MapMode, Range<u64>, DeferredMapFn)>,
    pub(crate) work_done: Vec<DeferredWorkFn>,
    scratch: Option<Arc<ExportsEncoderScratch>>,
    pool: Option<Arc<ExportsScratchPool>>,
}

impl Drop for CommandBuffer {
    fn drop(&mut self) {
        if let (Some(pool), Some(scratch)) = (self.pool.take(), self.scratch.take()) {
            pool.release(scratch, core::mem::take(&mut self.used_buffers));
        }
    }
}

impl fmt::Debug for CommandBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MetalExportCommandBuffer")
    }
}

pub struct CommandEncoder {
    pub(crate) shared: Arc<super::super::device::Shared>,
    pub(crate) raw: MetalEncoder,
    scratch: Option<Arc<ExportsEncoderScratch>>,
    pool: Option<Arc<ExportsScratchPool>>,
    pub(crate) deferred_maps: Vec<(Buffer, MapMode, Range<u64>, DeferredMapFn)>,
    pub(crate) work_done: Mutex<Vec<DeferredWorkFn>>,
}

impl Drop for CommandEncoder {
    fn drop(&mut self) {
        if let (Some(pool), Some(scratch)) = (self.pool.take(), self.scratch.take()) {
            pool.release(scratch, Vec::new());
        }
    }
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

const USED_BUFFER_DEDUP_TAIL: usize = 8;

fn push_used_buffer(used_buffers: &Mutex<Vec<Arc<MetalMapState>>>, tracker: &Arc<MetalMapState>) {
    let mut used = used_buffers.lock().unwrap_or_else(|e| e.into_inner());
    let start = used.len().saturating_sub(USED_BUFFER_DEDUP_TAIL);
    if !used[start..].iter().any(|m| Arc::ptr_eq(m, tracker)) {
        used.push(Arc::clone(tracker));
    }
}

fn push_used_buffers<const N: usize>(used_buffers: &Mutex<Vec<Arc<MetalMapState>>>, trackers: &SmallBuf<Arc<MetalMapState>, N>) {
    if trackers.is_empty() {
        return;
    }
    let mut used = used_buffers.lock().unwrap_or_else(|e| e.into_inner());
    for tracker in trackers {
        let start = used.len().saturating_sub(USED_BUFFER_DEDUP_TAIL);
        if !used[start..].iter().any(|m| Arc::ptr_eq(m, tracker)) {
            used.push(Arc::clone(tracker));
        }
    }
}

const INLINE_COLOR_ATTACHMENTS: usize = 8;

fn map_color_attachment<'a>(
    slot: &Option<RenderPassColorAttachment<'a>>,
) -> Option<DirectColorAttachment<'a>> {
    let att = slot.as_ref()?;
    Some(DirectColorAttachment {
        view: &att.view.raw,
        depth_slice: att.depth_slice,
        resolve_target: att.resolve_target.map(|r| &*r.raw),
        ops: crate::types::Operations { load: att.ops.load, store: att.ops.store },
    })
}

impl CommandEncoder {
    pub(super) fn new(
        shared: Arc<super::super::device::Shared>,
        raw: MetalEncoder,
        pool: Arc<ExportsScratchPool>,
    ) -> Self {
        Self {
            shared,
            raw,
            scratch: Some(pool.acquire()),
            pool: Some(pool),
            deferred_maps: Vec::new(),
            work_done: Mutex::new(Vec::new()),
        }
    }

    #[inline]
    fn scratch(&self) -> &Arc<ExportsEncoderScratch> { self.scratch.as_ref().expect("CommandEncoder not dropped") }

    fn ensure_unlocked(&self, op: &str) -> bool {
        if self.scratch().active_pass.load(Ordering::Acquire) {
            self.shared.report(
                crate::types::ErrorFilter::Validation,
                format!("CommandEncoder::{op}: cannot encode while a render or compute pass is still active"),
            );
            false
        } else {
            true
        }
    }

    fn track_buffer(&self, buffer: &Buffer) {
        if let Some(t) = &buffer.map_tracker {
            push_used_buffer(&self.scratch().used_buffers, t);
        }
    }

    /// Encodes an `MTLSharedEvent` acquire wait before subsequent passes on this encoder.
    pub fn wait_for_metal_event(&mut self, event: &MTLEvent, value: u64) {
        if !self.ensure_unlocked("wait_for_metal_event") { return; }
        self.raw.wait_for_event(event, value);
    }

    /// Encodes an `MTLSharedEvent` release signal when this encoder's command buffer finishes.
    pub fn signal_metal_event_on_finish(&mut self, event: &MTLEvent, value: u64) {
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
        if !self.ensure_unlocked("copy_buffer_to_buffer") { return; }
        self.track_buffer(source);
        self.track_buffer(destination);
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
                blit.copy_from_buffer_to_buffer(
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
        if !self.ensure_unlocked("copy_buffer_to_texture") { return; }
        self.track_buffer(source.buffer);
        self.raw.copy_buffer_to_texture_direct(
            &source.buffer.raw,
            source.layout,
            &destination.texture.raw,
            destination.mip_level,
            destination.origin,
            destination.aspect,
            copy_size,
        );
    }

    pub fn copy_texture_to_buffer(
        &mut self,
        source: TexelCopyTextureInfo<&Texture>,
        destination: TexelCopyBufferInfo<&Buffer>,
        copy_size: Extent3d,
    ) {
        if !self.ensure_unlocked("copy_texture_to_buffer") { return; }
        self.track_buffer(destination.buffer);
        self.raw.copy_texture_to_buffer_direct(
            &source.texture.raw,
            source.mip_level,
            source.origin,
            source.aspect,
            &destination.buffer.raw,
            destination.layout,
            copy_size,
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
            source.origin,
            source.aspect,
            &destination.texture.raw,
            destination.mip_level,
            destination.origin,
            destination.aspect,
            copy_size,
        );
    }

    pub fn clear_buffer(&mut self, buffer: &Buffer, offset: BufferAddress, size: Option<BufferAddress>) {
        if !self.ensure_unlocked("clear_buffer") { return; }
        self.track_buffer(buffer);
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
            blit.fill_buffer(&raw.raw, NSRange::new(offset as usize, len as usize), 0);
            rec.keep([raw as _]);
        });
    }

    pub fn clear_texture(&mut self, texture: &Texture, range: &ImageSubresourceRange) {
        if !self.ensure_unlocked("clear_texture") { return; }
        super::super::clear::encode_clear_texture_direct(
            &self.raw,
            &texture.raw,
            range,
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
        if !self.ensure_unlocked("resolve_query_set") { return; }
        self.track_buffer(destination);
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
            .scratch()
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.shared.report(
                crate::types::ErrorFilter::Validation,
                "CommandEncoder::begin_render_pass: another pass is already active on this encoder".into(),
            );
            return RenderPass { raw: None, scratch: None, _marker: core::marker::PhantomData };
        }
        // Covers all valid Metal color counts (<= 8); spill above 8 for validation parity.
        let mut color_inline: [Option<DirectColorAttachment<'_>>; INLINE_COLOR_ATTACHMENTS] =
            [const { None }; INLINE_COLOR_ATTACHMENTS];
        let color_overflow: Vec<Option<DirectColorAttachment<'_>>>;
        let color_attachments: &[Option<DirectColorAttachment<'_>>] =
            if desc.color_attachments.len() <= INLINE_COLOR_ATTACHMENTS {
                for (dst, slot) in color_inline.iter_mut().zip(desc.color_attachments) {
                    *dst = map_color_attachment(slot);
                }
                &color_inline[..desc.color_attachments.len()]
            } else {
                color_overflow = desc.color_attachments.iter().map(map_color_attachment).collect();
                &color_overflow
            };
        let ds_att = desc
            .depth_stencil_attachment
            .as_ref()
            .map(|ds| DirectDepthStencilAttachment {
                view: &ds.view.raw,
                depth_ops: ds.depth_ops.map(|o| crate::types::Operations {
                    load: o.load,
                    store: (o.store),
                }),
                stencil_ops: ds.stencil_ops.map(|o| crate::types::Operations {
                    load: o.load,
                    store: (o.store),
                }),
            });
        let ts_writes = desc.timestamp_writes.as_ref().map(|t| {
            (&*t.query_set.raw, t.beginning_of_pass_write_index, t.end_of_pass_write_index)
        });
        let raw_desc = DirectRenderPassDesc {
            label: desc.label,
            color_attachments,
            depth_stencil_attachment: ds_att,
            timestamp_writes: ts_writes,
            occlusion_query_set: desc.occlusion_query_set.map(|q| &*q.raw),
            multiview_mask: desc.multiview_mask,
        };
        RenderPass {
            raw: Some(MetalPass::begin_direct(self.raw.rec().clone(), &raw_desc)),
            scratch: Some(Arc::clone(self.scratch())),
            _marker: core::marker::PhantomData,
        }
    }

    #[must_use]
    pub fn begin_compute_pass<'a>(&'a mut self, desc: &ComputePassDescriptor<'_>) -> ComputePass<'a> {
        if self
            .scratch()
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.shared.report(
                crate::types::ErrorFilter::Validation,
                "CommandEncoder::begin_compute_pass: another pass is already active on this encoder".into(),
            );
            return ComputePass { raw: None, scratch: None, _marker: core::marker::PhantomData };
        }
        let ts_writes = desc.timestamp_writes.as_ref().map(|t| {
            (&*t.query_set.raw, t.beginning_of_pass_write_index, t.end_of_pass_write_index)
        });
        ComputePass {
            raw: Some(MetalComputePass::begin_direct(self.raw.rec().clone(), desc.label, ts_writes)),
            scratch: Some(Arc::clone(self.scratch())),
            _marker: core::marker::PhantomData,
        }
    }

    #[must_use]
    pub fn finish(mut self) -> CommandBuffer {
        if !self.ensure_unlocked("finish") {
            return CommandBuffer {
                raw: Some(MetalEncoder::new(Arc::clone(&self.shared), None).finish_direct()),
                used_buffers: Vec::new(),
                deferred_maps: Vec::new(),
                work_done: Vec::new(),
                scratch: None,
                pool: None,
            };
        }
        let raw = self.raw.finish_direct();
        let mut scratch = self.scratch.take();
        let used_buffers = scratch.as_mut().map_or_else(Vec::new, |s| {
            if let Some(inner) = Arc::get_mut(s) {
                core::mem::take(inner.used_buffers.get_mut().unwrap_or_else(|e| e.into_inner()))
            } else {
                core::mem::take(&mut *s.used_buffers.lock().unwrap_or_else(|e| e.into_inner()))
            }
        });
        CommandBuffer {
            raw: Some(raw),
            used_buffers,
            deferred_maps: core::mem::take(&mut self.deferred_maps),
            work_done: core::mem::take(self.work_done.get_mut().unwrap_or_else(|e| e.into_inner())),
            scratch,
            pool: self.pool.take(),
        }
    }
}

pub struct RenderPass<'a> {
    raw: Option<MetalPass>,
    scratch: Option<Arc<ExportsEncoderScratch>>,
    _marker: core::marker::PhantomData<&'a mut CommandEncoder>,
}

impl Drop for RenderPass<'_> {
    fn drop(&mut self) {
        // End the native Metal render encoder BEFORE releasing `active_pass`.
        drop(self.raw.take());
        if let Some(scratch) = self.scratch.take() {
            scratch.active_pass.store(false, Ordering::Release);
        }
    }
}

impl RenderPass<'_> {
    /// Erases the borrow on [`CommandEncoder`], matching `crate::types::RenderPass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> RenderPass<'static> {
        RenderPass {
            raw: self.raw.take(),
            scratch: self.scratch.take(),
            _marker: core::marker::PhantomData,
        }
    }

    fn track_buffer(&self, buffer: &Buffer) {
        if let (Some(t), Some(_), Some(scratch)) = (&buffer.map_tracker, &self.raw, &self.scratch) {
            push_used_buffer(&scratch.used_buffers, t);
        }
    }

    fn track_buffers<const N: usize>(&self, buffers: &SmallBuf<Arc<MetalMapState>, N>) {
        if let (Some(_), Some(scratch)) = (&self.raw, &self.scratch) {
            push_used_buffers(&scratch.used_buffers, buffers);
        }
    }

    pub fn set_pipeline(&mut self, pipeline: &RenderPipeline) {
        if let Some(p) = &mut self.raw { match pipeline.raw() { Some(pl) => p.set_pipeline_raw(&pl.raw), None => p.clear_pipeline_raw() } }
    }
    pub fn set_bind_group<'b>(&mut self, index: u32, bind_group: impl Into<Option<&'b BindGroup>>, offsets: &[DynamicOffset]) {
        let group = bind_group.into().and_then(|b| b.raw.as_ref());
        if let Some(g) = group { self.track_buffers(&g.bound_buffers); }
        if let Some(p) = &mut self.raw {
            p.set_bind_group_raw(index, group, offsets);
        }
    }
    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: BufferSlice<'_>) {
        self.track_buffer(buffer_slice.buffer);
        if let Some(p) = &mut self.raw {
            p.set_vertex_buffer_raw(slot, Some(&buffer_slice.buffer.raw.store), buffer_slice.offset);
        }
    }
    pub fn set_index_buffer(&mut self, buffer_slice: BufferSlice<'_>, index_format: IndexFormat) {
        self.track_buffer(buffer_slice.buffer);
        if let Some(p) = &mut self.raw {
            p.set_index_buffer_raw(&buffer_slice.buffer.raw, index_format, buffer_slice.offset, buffer_slice.size);
        }
    }
    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        if let Some(p) = &mut self.raw { p.set_immediates_raw(offset, data); }
    }
    pub fn set_blend_constant(&mut self, c: Color) {
        if let Some(p) = &mut self.raw {
            if let Some(enc) = &p.raw {
                enc.set_blend_color(c.r as f32, c.g as f32, c.b as f32, c.a as f32);
            }
        }
    }
    pub fn set_scissor_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        if let Some(p) = &mut self.raw {
            if let Some(enc) = &p.raw {
                enc.set_scissor_rect(MTLScissorRect { x: x as usize, y: y as usize, width: width as usize, height: height as usize });
            }
        }
    }
    pub fn set_viewport(&mut self, x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32) {
        if let Some(p) = &mut self.raw {
            if let Some(enc) = &p.raw {
                enc.set_viewport(MTLViewport {
                    originX: x.into(), originY: y.into(), width: width.into(), height: height.into(),
                    znear: min_depth.into(), zfar: max_depth.into(),
                });
            }
        }
    }
    pub fn set_stencil_reference(&mut self, reference: u32) {
        if let Some(p) = &mut self.raw {
            if let Some(enc) = &p.raw { enc.set_stencil_reference_value(reference); }
        }
    }
    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if let Some(p) = &mut self.raw { p.draw_raw(vertices, instances); }
    }
    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        if let Some(p) = &mut self.raw { p.draw_indexed_raw(indices, base_vertex, instances); }
    }
    pub fn draw_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) { self.track_buffer(indirect_buffer); if let Some(p) = &mut self.raw { let b = &indirect_buffer.raw; p.draw_indirect_raw("RenderPass::draw_indirect", crate::indirect::IndirectDrawKind::Draw, &b.store, b.usage, b.shared.device_id(), indirect_offset, 1); } }
    pub fn draw_indexed_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) { self.track_buffer(indirect_buffer); if let Some(p) = &mut self.raw { let b = &indirect_buffer.raw; p.draw_indirect_raw("RenderPass::draw_indexed_indirect", crate::indirect::IndirectDrawKind::DrawIndexed, &b.store, b.usage, b.shared.device_id(), indirect_offset, 1); } }
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn bundle_target(&self) -> Option<(crate::types::DeviceKey, crate::bundle::PassContext)> { self.raw.as_ref()?.bundle_target() }
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn reset_bundle_state(&mut self) { if let Some(p) = &mut self.raw { p.reset_bundle_state(); } }
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn report_bundle_error(&self, msg: String) { if let Some(p) = &self.raw { p.shared_arc().error_hub.report_validation(msg); } }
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
    scratch: Option<Arc<ExportsEncoderScratch>>,
    _marker: core::marker::PhantomData<&'a mut CommandEncoder>,
}

impl Drop for ComputePass<'_> {
    fn drop(&mut self) {
        drop(self.raw.take());
        if let Some(scratch) = self.scratch.take() {
            scratch.active_pass.store(false, Ordering::Release);
        }
    }
}

impl ComputePass<'_> {
    /// Erases the borrow on [`CommandEncoder`], matching `crate::types::ComputePass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> ComputePass<'static> {
        ComputePass {
            raw: self.raw.take(),
            scratch: self.scratch.take(),
            _marker: core::marker::PhantomData,
        }
    }

    fn track_buffer(&self, buffer: &Buffer) {
        if let (Some(t), Some(_), Some(scratch)) = (&buffer.map_tracker, &self.raw, &self.scratch) {
            push_used_buffer(&scratch.used_buffers, t);
        }
    }

    fn track_buffers<const N: usize>(&self, buffers: &SmallBuf<Arc<MetalMapState>, N>) {
        if let (Some(_), Some(scratch)) = (&self.raw, &self.scratch) {
            push_used_buffers(&scratch.used_buffers, buffers);
        }
    }

    pub fn set_pipeline(&mut self, pipeline: &ComputePipeline) {
        if let (Some(p), Some(pl)) = (&mut self.raw, &pipeline.raw) {
            p.set_pipeline_direct(pl);
        }
    }
    pub fn set_bind_group<'b>(&mut self, index: u32, bind_group: impl Into<Option<&'b BindGroup>>, offsets: &[DynamicOffset]) {
        let group = bind_group.into().and_then(|b| b.raw.as_ref());
        if let Some(g) = group { self.track_buffers(&g.bound_buffers); }
        if let Some(p) = &mut self.raw {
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
        self.track_buffer(indirect_buffer);
        if let Some(p) = &mut self.raw {
            p.dispatch_workgroups_indirect_direct(&indirect_buffer.raw, indirect_offset);
        }
    }
    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
}