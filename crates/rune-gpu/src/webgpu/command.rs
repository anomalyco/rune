//! WebGPU command encoder (`Hash` by monotonic ID, `&self` deferred callbacks), zero-leak
//! `forget_lifetime()` render/compute passes, render bundle encoder with buffer retention
//! propagation, and built-in deferred buffer `.destroy()`.

use core::cell::RefCell;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::num::NonZeroU64;
use core::ops::{Range, RangeBounds};
use std::rc::Rc;

use js_sys::{Array, Object, Uint32Array};
use wasm_bindgen::prelude::*;

use crate::types::{
    BufferAddress, BufferAsyncError, BufferTransition, Color, CommandEncoderDescriptor,
    DynamicOffset, Extent3d, IndexFormat, Label, LoadOp, MapMode, Operations,
    RenderBundleDepthStencil, RenderBundleDescriptor, StoreOp, TexelCopyBufferInfo,
    TexelCopyTextureInfo, TextureFormat, TextureTransition,
};

use super::bindings::{
    GpuCommandBuffer, GpuCommandEncoder, GpuComputePassEncoder, GpuRenderBundle,
    GpuRenderBundleEncoder, GpuRenderPassEncoder, hot, js_obj, set_atom, set_bool, set_cached_str,
    set_f64, set_label, set_prop, set_u32,
};
use super::cache::{
    Atom, index_format_atom, store_op_atom, texture_aspect_atom, with_atom, with_cached_str,
};
use super::device::WebGpuDevice;
use super::pipeline::{WebGpuBindGroup, WebGpuComputePipeline, WebGpuRenderPipeline};
use super::resources::{
    WebGpuBuffer, WebGpuBufferSlice, WebGpuQuerySet, WebGpuTexture, WebGpuTextureView,
    clamp_buffer_range,
};
use super::{next_encoder_identity, texture_format_to_webgpu};

pub(crate) struct PendingBufferMap {
    pub(crate) buffer: WebGpuBuffer,
    pub(crate) mode: MapMode,
    pub(crate) offset: BufferAddress,
    pub(crate) size: BufferAddress,
    pub(crate) callback: Box<dyn FnOnce(Result<(), BufferAsyncError>) + 'static>,
}

pub(crate) type WorkDoneCallback = Box<dyn FnOnce() + 'static>;
type RetainedList = Rc<RefCell<Vec<WebGpuBuffer>>>;

fn retain_into(list: &RetainedList, buffer: &WebGpuBuffer) {
    let mut guard = list.borrow_mut();
    if !guard.iter().any(|b| b == buffer) {
        buffer.acquire_use();
        guard.push(buffer.clone());
    }
}

fn retain_slice_into(list: &RetainedList, buffers: &[WebGpuBuffer]) {
    if buffers.is_empty() { return; }
    let mut guard = list.borrow_mut();
    for buffer in buffers {
        if !guard.iter().any(|b| b == buffer) {
            buffer.acquire_use();
            guard.push(buffer.clone());
        }
    }
}

fn push_unique_buffer(list: &mut Vec<WebGpuBuffer>, buffer: &WebGpuBuffer) {
    if !list.iter().any(|b| b == buffer) {
        list.push(buffer.clone());
    }
}

#[derive(Clone, Debug)]
pub struct RenderPassColorAttachment<'tex> {
    pub view: &'tex WebGpuTextureView,
    pub depth_slice: Option<u32>,
    pub resolve_target: Option<&'tex WebGpuTextureView>,
    pub ops: Operations<Color>,
}

#[derive(Clone, Debug)]
pub struct RenderPassDepthStencilAttachment<'tex> {
    pub view: &'tex WebGpuTextureView,
    pub depth_ops: Option<Operations<f32>>,
    pub stencil_ops: Option<Operations<u32>>,
}

#[derive(Clone, Debug)]
pub struct RenderPassTimestampWrites<'a> {
    pub query_set: &'a WebGpuQuerySet,
    pub beginning_of_pass_write_index: Option<u32>,
    pub end_of_pass_write_index: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct RenderPassDescriptor<'a> {
    pub label: Label<'a>,
    pub color_attachments: &'a [Option<RenderPassColorAttachment<'a>>],
    pub depth_stencil_attachment: Option<RenderPassDepthStencilAttachment<'a>>,
    pub timestamp_writes: Option<RenderPassTimestampWrites<'a>>,
    pub occlusion_query_set: Option<&'a WebGpuQuerySet>,
    pub multiview_mask: Option<core::num::NonZeroU32>,
}

#[derive(Clone, Debug)]
pub struct ComputePassTimestampWrites<'a> {
    pub query_set: &'a WebGpuQuerySet,
    pub beginning_of_pass_write_index: Option<u32>,
    pub end_of_pass_write_index: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct ComputePassDescriptor<'a> {
    pub label: Label<'a>,
    pub timestamp_writes: Option<ComputePassTimestampWrites<'a>>,
}

#[derive(Clone, Debug)]
pub struct RenderBundleEncoderDescriptor<'a> {
    pub label: Label<'a>,
    pub color_formats: &'a [Option<TextureFormat>],
    pub depth_stencil: Option<RenderBundleDepthStencil>,
    pub sample_count: u32,
    pub multiview: Option<core::num::NonZeroU32>,
}

/// Concrete browser `GPUCommandBuffer` carrying deferred submit callbacks and retained buffers.
pub struct WebGpuCommandBuffer {
    raw: Option<GpuCommandBuffer>,
    pending_maps: Vec<PendingBufferMap>,
    work_done: Vec<WorkDoneCallback>,
    retained_buffers: Vec<WebGpuBuffer>,
}

impl fmt::Debug for WebGpuCommandBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuCommandBuffer")
            .field("submitted", &self.raw.is_none())
            .field("retained_buffers", &self.retained_buffers.len())
            .finish()
    }
}

impl WebGpuCommandBuffer {
    pub(crate) fn take_for_submit(
        &mut self,
    ) -> (GpuCommandBuffer, Vec<PendingBufferMap>, Vec<WorkDoneCallback>, Vec<WebGpuBuffer>) {
        (
            self.raw.take().expect("WebGpuCommandBuffer already submitted"),
            core::mem::take(&mut self.pending_maps),
            core::mem::take(&mut self.work_done),
            core::mem::take(&mut self.retained_buffers),
        )
    }
}

impl Drop for WebGpuCommandBuffer {
    fn drop(&mut self) {
        // Unsubmitted command buffer: release retained buffer uses immediately, fail pending maps,
        // and drop `work_done` callbacks WITHOUT invoking them as successful GPU completions.
        for buf in core::mem::take(&mut self.retained_buffers) { buf.release_use(); }
        for map in core::mem::take(&mut self.pending_maps) { (map.callback)(Err(BufferAsyncError)); }
        self.work_done.clear();
    }
}

/// Concrete browser `GPUCommandEncoder` with monotonic ID (`Hash`/`Eq`) and built-in deferred
/// buffer `.destroy()` tracking.
pub struct WebGpuCommandEncoder {
    id: NonZeroU64,
    raw: GpuCommandEncoder,
    pending_maps: RefCell<Vec<PendingBufferMap>>,
    work_done: RefCell<Vec<WorkDoneCallback>>,
    retained_buffers: RetainedList,
}

impl fmt::Debug for WebGpuCommandEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuCommandEncoder")
            .field("id", &self.id)
            .field("retained_buffers", &self.retained_buffers.borrow().len())
            .finish()
    }
}

impl PartialEq for WebGpuCommandEncoder { fn eq(&self, other: &Self) -> bool { self.id == other.id } }
impl Eq for WebGpuCommandEncoder {}
impl Hash for WebGpuCommandEncoder { fn hash<H: Hasher>(&self, state: &mut H) { self.id.hash(state); } }

impl Drop for WebGpuCommandEncoder {
    fn drop(&mut self) {
        // Move buffers and callbacks OUT of RefCells before invoking JS `.destroy()` or user code;
        // drop `work_done` callbacks WITHOUT calling them as successful GPU completions.
        let buffers = core::mem::take(&mut *self.retained_buffers.borrow_mut());
        let maps = core::mem::take(&mut *self.pending_maps.borrow_mut());
        let _dropped_work_done = core::mem::take(&mut *self.work_done.borrow_mut());
        for buf in buffers { buf.release_use(); }
        for map in maps { (map.callback)(Err(BufferAsyncError)); }
    }
}

impl WebGpuCommandEncoder {
    /// Defers `buffer.destroy()` until this encoder's submitted GPU work completes (or immediately
    /// if the encoder is dropped unsubmitted).
    pub fn defer_destroy_buffer(&self, buffer: WebGpuBuffer) {
        retain_into(&self.retained_buffers, &buffer);
        buffer.destroy();
    }

    #[must_use] pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDescriptor<'_>) -> WebGpuRenderPass<'a> {
        let raw = if let [Some(att)] = desc.color_attachments
            && desc.depth_stencil_attachment.is_none()
            && desc.occlusion_query_set.is_none()
            && desc.timestamp_writes.is_none()
        {
            let (load_clear, r, g, b, a) = match att.ops.load {
                LoadOp::Clear(c) => (true, c.r, c.g, c.b, c.a),
                LoadOp::Load | LoadOp::DontCare(_) => (false, 0.0, 0.0, 0.0, 0.0),
            };
            let store_discard = matches!(att.ops.store, StoreOp::Discard);
            let resolve = att.resolve_target.map(WebGpuTextureView::raw);
            let (has_slice, slice) = match att.depth_slice {
                Some(s) => (true, s),
                None => (false, 0),
            };
            match desc.label {
                Some(label) => with_cached_str(label, |l| {
                    hot::begin_render_pass_1(
                        &self.raw, l, att.view.raw(), has_slice, slice, resolve,
                        load_clear, r, g, b, a, store_discard,
                    )
                }),
                None => hot::begin_render_pass_1(
                    &self.raw, &JsValue::UNDEFINED, att.view.raw(), has_slice, slice, resolve,
                    load_clear, r, g, b, a, store_discard,
                ),
            }
        } else {
            let obj = js_obj();
            set_label(&obj, desc.label);
            let colors = Array::new_with_length(desc.color_attachments.len() as u32);
            for (i, att) in desc.color_attachments.iter().enumerate() {
                match att {
                    Some(a) => colors.set(i as u32, build_color_attachment(a).into()),
                    None => colors.set(i as u32, JsValue::NULL),
                }
            }
            set_prop(&obj, Atom::ColorAttachments, colors.as_ref());
            if let Some(ds) = &desc.depth_stencil_attachment {
                set_prop(&obj, Atom::DepthStencilAttachment, build_depth_attachment(ds).as_ref());
            }
            if let Some(qs) = desc.occlusion_query_set {
                set_prop(&obj, Atom::OcclusionQuerySet, qs.raw().as_ref());
            }
            if let Some(ts) = &desc.timestamp_writes {
                set_prop(
                    &obj,
                    Atom::TimestampWrites,
                    build_timestamp_writes(ts.query_set, ts.beginning_of_pass_write_index, ts.end_of_pass_write_index).as_ref(),
                );
            }
            self.raw.begin_render_pass(&obj)
        };
        WebGpuRenderPass {
            raw: Some(raw),
            retained: Some(Rc::clone(&self.retained_buffers)),
            _marker: PhantomData,
        }
    }

    #[must_use] pub fn begin_compute_pass<'a>(&'a mut self, desc: &ComputePassDescriptor<'_>) -> WebGpuComputePass<'a> {
        let obj = js_obj();
        set_label(&obj, desc.label);
        if let Some(ts) = &desc.timestamp_writes {
            set_prop(
                &obj,
                Atom::TimestampWrites,
                build_timestamp_writes(ts.query_set, ts.beginning_of_pass_write_index, ts.end_of_pass_write_index).as_ref(),
            );
        }
        WebGpuComputePass {
            raw: Some(self.raw.begin_compute_pass(&obj)),
            retained: Some(Rc::clone(&self.retained_buffers)),
            _marker: PhantomData,
        }
    }

    pub fn copy_buffer_to_buffer(
        &mut self,
        source: &WebGpuBuffer,
        source_offset: BufferAddress,
        destination: &WebGpuBuffer,
        destination_offset: BufferAddress,
        copy_size: impl Into<Option<BufferAddress>>,
    ) {
        retain_into(&self.retained_buffers, source);
        retain_into(&self.retained_buffers, destination);
        let size = copy_size
            .into()
            .unwrap_or_else(|| source.size().saturating_sub(source_offset));
        self.raw.copy_buffer_to_buffer(
            source.raw(), source_offset as f64, destination.raw(), destination_offset as f64, size as f64,
        );
    }

    pub fn copy_buffer_to_texture(&mut self, source: TexelCopyBufferInfo<&WebGpuBuffer>, destination: TexelCopyTextureInfo<&WebGpuTexture>, copy_size: Extent3d) {
        retain_into(&self.retained_buffers, source.buffer);
        let l = &source.layout;
        with_atom(texture_aspect_atom(destination.aspect), |aspect| {
            hot::copy_buffer_to_texture(
                &self.raw, source.buffer.raw(), l.offset as f64,
                l.bytes_per_row.is_some(), l.bytes_per_row.unwrap_or(0),
                l.rows_per_image.is_some(), l.rows_per_image.unwrap_or(0),
                destination.texture.raw(), destination.mip_level,
                destination.origin.x, destination.origin.y, destination.origin.z, aspect,
                copy_size.width, copy_size.height, copy_size.depth_or_array_layers,
            );
        });
    }

    pub fn copy_texture_to_buffer(&mut self, source: TexelCopyTextureInfo<&WebGpuTexture>, destination: TexelCopyBufferInfo<&WebGpuBuffer>, copy_size: Extent3d) {
        retain_into(&self.retained_buffers, destination.buffer);
        let l = &destination.layout;
        with_atom(texture_aspect_atom(source.aspect), |aspect| {
            hot::copy_texture_to_buffer(
                &self.raw, source.texture.raw(), source.mip_level,
                source.origin.x, source.origin.y, source.origin.z, aspect,
                destination.buffer.raw(), l.offset as f64,
                l.bytes_per_row.is_some(), l.bytes_per_row.unwrap_or(0),
                l.rows_per_image.is_some(), l.rows_per_image.unwrap_or(0),
                copy_size.width, copy_size.height, copy_size.depth_or_array_layers,
            );
        });
    }

    pub fn copy_texture_to_texture(&mut self, source: TexelCopyTextureInfo<&WebGpuTexture>, destination: TexelCopyTextureInfo<&WebGpuTexture>, copy_size: Extent3d) {
        with_atom(texture_aspect_atom(source.aspect), |src_aspect| {
            with_atom(texture_aspect_atom(destination.aspect), |dst_aspect| {
                hot::copy_texture_to_texture(
                    &self.raw, source.texture.raw(), source.mip_level,
                    source.origin.x, source.origin.y, source.origin.z, src_aspect,
                    destination.texture.raw(), destination.mip_level,
                    destination.origin.x, destination.origin.y, destination.origin.z, dst_aspect,
                    copy_size.width, copy_size.height, copy_size.depth_or_array_layers,
                );
            });
        });
    }

    pub fn clear_buffer(&mut self, buffer: &WebGpuBuffer, offset: BufferAddress, size: Option<BufferAddress>) {
        retain_into(&self.retained_buffers, buffer);
        let len = size.unwrap_or_else(|| buffer.size().saturating_sub(offset));
        self.raw.clear_buffer_with_offset_and_size(buffer.raw(), offset as f64, len as f64);
    }

    /// Browser WebGPU tracks resource barriers automatically; kept as a no-op for API parity.
    pub fn transition_resources<'a>(
        &mut self,
        _buffer_transitions: impl Iterator<Item = BufferTransition<&'a WebGpuBuffer>>,
        _texture_transitions: impl Iterator<Item = TextureTransition<&'a WebGpuTexture>>,
    ) {
    }

    pub fn resolve_query_set(
        &mut self,
        query_set: &WebGpuQuerySet,
        query_range: Range<u32>,
        destination: &WebGpuBuffer,
        destination_offset: BufferAddress,
    ) {
        retain_into(&self.retained_buffers, destination);
        self.raw.resolve_query_set(
            query_set.raw(),
            query_range.start,
            query_range.end.saturating_sub(query_range.start),
            destination.raw(),
            destination_offset as f64,
        );
    }

    pub fn push_debug_group(&mut self, label: &str) { self.raw.push_debug_group(label); }
    pub fn pop_debug_group(&mut self) { self.raw.pop_debug_group(); }
    pub fn insert_debug_marker(&mut self, label: &str) { self.raw.insert_debug_marker(label); }

    /// Defers `buffer.map_async` until this encoder is submitted (`&self` matching `wgpu`).
    pub fn map_buffer_on_submit(
        &self,
        buffer: &WebGpuBuffer,
        mode: MapMode,
        bounds: impl RangeBounds<BufferAddress>,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + 'static,
    ) {
        let (offset, size) = clamp_buffer_range(bounds, buffer.size());
        self.pending_maps.borrow_mut().push(PendingBufferMap {
            buffer: buffer.clone(),
            mode,
            offset,
            size,
            callback: Box::new(callback),
        });
    }

    /// Registers a completion callback invoked when this encoder's submitted GPU work finishes
    /// (`&self` matching `wgpu`; dropped without invocation if encoder is dropped unsubmitted).
    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + 'static) {
        self.work_done.borrow_mut().push(Box::new(callback));
    }

    #[must_use] pub fn finish(self) -> WebGpuCommandBuffer {
        let raw = self.raw.finish();
        let pending_maps = core::mem::take(&mut *self.pending_maps.borrow_mut());
        let work_done = core::mem::take(&mut *self.work_done.borrow_mut());
        let retained_buffers = core::mem::take(&mut *self.retained_buffers.borrow_mut());
        WebGpuCommandBuffer { raw: Some(raw), pending_maps, work_done, retained_buffers }
    }
}

/// Concrete browser `GPURenderPassEncoder` (calls `.end()` on [`Drop`]; zero-leak `forget_lifetime`).
pub struct WebGpuRenderPass<'a> {
    raw: Option<GpuRenderPassEncoder>,
    retained: Option<RetainedList>,
    _marker: PhantomData<&'a mut WebGpuCommandEncoder>,
}

impl fmt::Debug for WebGpuRenderPass<'_> { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("WebGpuRenderPass").finish() } }
impl Drop for WebGpuRenderPass<'_> { fn drop(&mut self) { if let Some(raw) = self.raw.take() { raw.end(); } } }

impl WebGpuRenderPass<'_> {
    #[inline] fn raw(&self) -> &GpuRenderPassEncoder {
        self.raw.as_ref().expect("WebGpuRenderPass already transferred")
    }

    /// Transfers ownership into `'static` without cloning or leaking JS handles or `Rc` counts.
    #[must_use] pub fn forget_lifetime(mut self) -> WebGpuRenderPass<'static> {
        WebGpuRenderPass {
            raw: self.raw.take(),
            retained: self.retained.take(),
            _marker: PhantomData,
        }
    }

    pub fn set_pipeline(&mut self, pipeline: &WebGpuRenderPipeline) { self.raw().set_pipeline(pipeline.raw()); }

    pub fn set_bind_group<'b>(&mut self, index: u32, bind_group: impl Into<Option<&'b WebGpuBindGroup>>, offsets: &[DynamicOffset]) {
        let bg_opt = bind_group.into();
        if let (Some(bg), Some(retained)) = (bg_opt, self.retained.as_ref()) {
            retain_slice_into(retained, bg.buffers());
        }
        let bg = bg_opt.map(WebGpuBindGroup::raw);
        if offsets.is_empty() {
            self.raw().set_bind_group(index, bg);
        } else {
            let arr = Uint32Array::from(offsets);
            self.raw().set_bind_group_with_offsets(index, bg, &arr, 0, offsets.len() as u32);
        }
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: WebGpuBufferSlice<'_>) {
        if let Some(retained) = self.retained.as_ref() { retain_into(retained, buffer_slice.buffer()); }
        self.raw().set_vertex_buffer(
            slot, Some(buffer_slice.buffer().raw()), buffer_slice.offset() as f64, buffer_slice.byte_len() as f64,
        );
    }

    pub fn set_index_buffer(&mut self, buffer_slice: WebGpuBufferSlice<'_>, index_format: IndexFormat) {
        if let Some(retained) = self.retained.as_ref() { retain_into(retained, buffer_slice.buffer()); }
        with_atom(index_format_atom(index_format), |fmt| {
            self.raw().set_index_buffer(
                buffer_slice.buffer().raw(),
                fmt,
                buffer_slice.offset() as f64,
                buffer_slice.byte_len() as f64,
            );
        });
    }

    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) { self.raw().draw(vertices.end.saturating_sub(vertices.start), instances.end.saturating_sub(instances.start), vertices.start, instances.start); }

    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) { self.raw().draw_indexed(indices.end.saturating_sub(indices.start), instances.end.saturating_sub(instances.start), indices.start, base_vertex, instances.start); }

    pub fn draw_indirect(&mut self, indirect_buffer: &WebGpuBuffer, indirect_offset: BufferAddress) {
        if let Some(retained) = self.retained.as_ref() { retain_into(retained, indirect_buffer); }
        self.raw().draw_indirect(indirect_buffer.raw(), indirect_offset as f64);
    }

    pub fn draw_indexed_indirect(&mut self, indirect_buffer: &WebGpuBuffer, indirect_offset: BufferAddress) {
        if let Some(retained) = self.retained.as_ref() { retain_into(retained, indirect_buffer); }
        self.raw().draw_indexed_indirect(indirect_buffer.raw(), indirect_offset as f64);
    }

    /// Browser WebGPU does not support `Features::IMMEDIATES` (push constants); rejected silently
    /// when called so callers can share pass code across native and browser targets.
    pub fn set_immediates(&mut self, _offset: u32, _data: &[u8]) {}

    pub fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, min_depth: f32, max_depth: f32) {
        self.raw().set_viewport(x, y, w, h, min_depth, max_depth);
    }
    pub fn set_scissor_rect(&mut self, x: u32, y: u32, w: u32, h: u32) { self.raw().set_scissor_rect(x, y, w, h); }
    pub fn set_blend_constant(&mut self, color: Color) { self.raw().set_blend_constant(&build_color(color)); }
    pub fn set_stencil_reference(&mut self, reference: u32) { self.raw().set_stencil_reference(reference); }
    pub fn begin_occlusion_query(&mut self, query_index: u32) { self.raw().begin_occlusion_query(query_index); }
    pub fn end_occlusion_query(&mut self) { self.raw().end_occlusion_query(); }

    pub fn execute_bundles<'b, I: IntoIterator<Item = &'b WebGpuRenderBundle>>(&mut self, bundles: I) {
        let arr = Array::new();
        for bundle in bundles {
            if let Some(retained) = self.retained.as_ref() {
                retain_slice_into(retained, bundle.buffers());
            }
            arr.push(bundle.raw.as_ref());
        }
        self.raw().execute_bundles(&arr);
    }

    pub fn push_debug_group(&mut self, label: &str) { self.raw().push_debug_group(label); }
    pub fn pop_debug_group(&mut self) { self.raw().pop_debug_group(); }
    pub fn insert_debug_marker(&mut self, label: &str) { self.raw().insert_debug_marker(label); }
}

/// Concrete browser `GPUComputePassEncoder` (calls `.end()` on [`Drop`]; zero-leak `forget_lifetime`).
pub struct WebGpuComputePass<'a> {
    raw: Option<GpuComputePassEncoder>,
    retained: Option<RetainedList>,
    _marker: PhantomData<&'a mut WebGpuCommandEncoder>,
}

impl fmt::Debug for WebGpuComputePass<'_> { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("WebGpuComputePass").finish() } }
impl Drop for WebGpuComputePass<'_> { fn drop(&mut self) { if let Some(raw) = self.raw.take() { raw.end(); } } }

impl WebGpuComputePass<'_> {
    #[inline] fn raw(&self) -> &GpuComputePassEncoder {
        self.raw.as_ref().expect("WebGpuComputePass already transferred")
    }

    #[must_use] pub fn forget_lifetime(mut self) -> WebGpuComputePass<'static> {
        WebGpuComputePass {
            raw: self.raw.take(),
            retained: self.retained.take(),
            _marker: PhantomData,
        }
    }

    pub fn set_pipeline(&mut self, pipeline: &WebGpuComputePipeline) { self.raw().set_pipeline(pipeline.raw()); }

    pub fn set_bind_group<'b>(&mut self, index: u32, bind_group: impl Into<Option<&'b WebGpuBindGroup>>, offsets: &[DynamicOffset]) {
        let bg_opt = bind_group.into();
        if let (Some(bg), Some(retained)) = (bg_opt, self.retained.as_ref()) {
            retain_slice_into(retained, bg.buffers());
        }
        let bg = bg_opt.map(WebGpuBindGroup::raw);
        if offsets.is_empty() {
            self.raw().set_bind_group(index, bg);
        } else {
            let arr = Uint32Array::from(offsets);
            self.raw().set_bind_group_with_offsets(index, bg, &arr, 0, offsets.len() as u32);
        }
    }

    /// Browser WebGPU does not support `Features::IMMEDIATES` (push constants).
    pub fn set_immediates(&mut self, _offset: u32, _data: &[u8]) {}

    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) { self.raw().dispatch_workgroups(x, y, z); }

    pub fn dispatch_workgroups_indirect(&mut self, indirect_buffer: &WebGpuBuffer, indirect_offset: BufferAddress) {
        if let Some(retained) = self.retained.as_ref() { retain_into(retained, indirect_buffer); }
        self.raw().dispatch_workgroups_indirect(indirect_buffer.raw(), indirect_offset as f64);
    }

    pub fn push_debug_group(&mut self, label: &str) { self.raw().push_debug_group(label); }
    pub fn pop_debug_group(&mut self) { self.raw().pop_debug_group(); }
    pub fn insert_debug_marker(&mut self, label: &str) { self.raw().insert_debug_marker(label); }
}

/// Concrete browser `GPURenderBundle` handle carrying referenced buffers for deferred `.destroy()`.
#[derive(Clone, Debug)]
pub struct WebGpuRenderBundle {
    pub(crate) raw: Rc<GpuRenderBundle>,
    pub(crate) buffers: Rc<[WebGpuBuffer]>,
}

impl WebGpuRenderBundle {
    #[inline]
    pub(crate) fn buffers(&self) -> &[WebGpuBuffer] { &self.buffers }
}

/// Concrete browser `GPURenderBundleEncoder`.
pub struct WebGpuRenderBundleEncoder<'a> {
    raw: GpuRenderBundleEncoder,
    buffers: Vec<WebGpuBuffer>,
    _marker: PhantomData<&'a WebGpuDevice>,
}

impl fmt::Debug for WebGpuRenderBundleEncoder<'_> { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("WebGpuRenderBundleEncoder").finish() } }

impl WebGpuRenderBundleEncoder<'_> {
    pub fn set_pipeline(&mut self, pipeline: &WebGpuRenderPipeline) { self.raw.set_pipeline(pipeline.raw()); }

    pub fn set_bind_group<'b>(&mut self, index: u32, bind_group: impl Into<Option<&'b WebGpuBindGroup>>, offsets: &[DynamicOffset]) {
        let bg_opt = bind_group.into();
        if let Some(bg) = bg_opt {
            for b in bg.buffers() { push_unique_buffer(&mut self.buffers, b); }
        }
        let bg = bg_opt.map(WebGpuBindGroup::raw);
        if offsets.is_empty() {
            self.raw.set_bind_group(index, bg);
        } else {
            let arr = Uint32Array::from(offsets);
            self.raw.set_bind_group_with_offsets(index, bg, &arr, 0, offsets.len() as u32);
        }
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: WebGpuBufferSlice<'_>) {
        push_unique_buffer(&mut self.buffers, buffer_slice.buffer());
        self.raw.set_vertex_buffer(
            slot, Some(buffer_slice.buffer().raw()), buffer_slice.offset() as f64, buffer_slice.byte_len() as f64,
        );
    }

    pub fn set_index_buffer(&mut self, buffer_slice: WebGpuBufferSlice<'_>, index_format: IndexFormat) {
        push_unique_buffer(&mut self.buffers, buffer_slice.buffer());
        with_atom(index_format_atom(index_format), |fmt| {
            self.raw.set_index_buffer(
                buffer_slice.buffer().raw(),
                fmt,
                buffer_slice.offset() as f64,
                buffer_slice.byte_len() as f64,
            );
        });
    }

    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) { self.raw.draw(vertices.end.saturating_sub(vertices.start), instances.end.saturating_sub(instances.start), vertices.start, instances.start); }

    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) { self.raw.draw_indexed(indices.end.saturating_sub(indices.start), instances.end.saturating_sub(instances.start), indices.start, base_vertex, instances.start); }

    pub fn draw_indirect(&mut self, indirect_buffer: &WebGpuBuffer, indirect_offset: BufferAddress) {
        push_unique_buffer(&mut self.buffers, indirect_buffer);
        self.raw.draw_indirect(indirect_buffer.raw(), indirect_offset as f64);
    }

    pub fn draw_indexed_indirect(&mut self, indirect_buffer: &WebGpuBuffer, indirect_offset: BufferAddress) {
        push_unique_buffer(&mut self.buffers, indirect_buffer);
        self.raw.draw_indexed_indirect(indirect_buffer.raw(), indirect_offset as f64);
    }

    pub fn push_debug_group(&mut self, label: &str) { self.raw.push_debug_group(label); }
    pub fn pop_debug_group(&mut self) { self.raw.pop_debug_group(); }
    pub fn insert_debug_marker(&mut self, label: &str) { self.raw.insert_debug_marker(label); }

    #[must_use] pub fn finish(self, desc: &RenderBundleDescriptor<Label<'_>>) -> WebGpuRenderBundle {
        let obj = js_obj();
        set_label(&obj, desc.label);
        WebGpuRenderBundle {
            raw: Rc::new(self.raw.finish_with_descriptor(&obj)),
            buffers: Rc::from(self.buffers),
        }
    }
}

impl WebGpuDevice {
    #[must_use] pub fn create_command_encoder(&self, desc: &CommandEncoderDescriptor<Label<'_>>) -> WebGpuCommandEncoder {
        let raw = match desc.label {
            Some(label) => with_cached_str(label, |l| hot::create_command_encoder_labeled(self.raw(), l)),
            None => self.raw().create_command_encoder_empty(),
        };
        WebGpuCommandEncoder {
            id: next_encoder_identity(),
            raw,
            pending_maps: RefCell::new(Vec::new()),
            work_done: RefCell::new(Vec::new()),
            retained_buffers: Rc::new(RefCell::new(Vec::new())),
        }
    }

    #[must_use] pub fn create_render_bundle_encoder<'a>(
        &'a self,
        desc: &RenderBundleEncoderDescriptor<'_>,
    ) -> WebGpuRenderBundleEncoder<'a> {
        let obj = js_obj();
        set_label(&obj, desc.label);
        let formats = Array::new();
        for fmt in desc.color_formats {
            match fmt.and_then(texture_format_to_webgpu) {
                Some(name) => with_cached_str(name, |v| { formats.push(v); }),
                None => { formats.push(&JsValue::NULL); }
            }
        }
        set_prop(&obj, Atom::ColorFormats, formats.as_ref());
        if let Some(ds) = &desc.depth_stencil {
            if let Some(name) = texture_format_to_webgpu(ds.format) {
                set_cached_str(&obj, Atom::DepthStencilFormat, name);
            }
            set_bool(&obj, Atom::DepthReadOnly, ds.depth_read_only);
            set_bool(&obj, Atom::StencilReadOnly, ds.stencil_read_only);
        }
        set_u32(&obj, Atom::SampleCount, desc.sample_count.max(1));
        WebGpuRenderBundleEncoder {
            raw: self.raw().create_render_bundle_encoder(&obj),
            buffers: Vec::new(),
            _marker: PhantomData,
        }
    }
}

fn build_timestamp_writes(query_set: &WebGpuQuerySet, begin: Option<u32>, end: Option<u32>) -> Object {
    let t = js_obj();
    set_prop(&t, Atom::QuerySet, query_set.raw().as_ref());
    if let Some(idx) = begin { set_u32(&t, Atom::BeginningOfPassWriteIndex, idx); }
    if let Some(idx) = end { set_u32(&t, Atom::EndOfPassWriteIndex, idx); }
    t
}

fn build_color(c: Color) -> Array {
    Array::of4(
        &JsValue::from_f64(c.r),
        &JsValue::from_f64(c.g),
        &JsValue::from_f64(c.b),
        &JsValue::from_f64(c.a),
    )
}

fn build_color_attachment(att: &RenderPassColorAttachment<'_>) -> Object {
    let obj = js_obj();
    set_prop(&obj, Atom::View, att.view.raw().as_ref());
    if let Some(slice) = att.depth_slice { set_u32(&obj, Atom::DepthSlice, slice); }
    if let Some(res) = att.resolve_target { set_prop(&obj, Atom::ResolveTarget, res.raw().as_ref()); }
    match att.ops.load {
        LoadOp::Clear(c) => {
            set_atom(&obj, Atom::LoadOp, Atom::Clear);
            set_prop(&obj, Atom::ClearValue, build_color(c).as_ref());
        }
        LoadOp::Load | LoadOp::DontCare(_) => set_atom(&obj, Atom::LoadOp, Atom::Load),
    }
    set_atom(&obj, Atom::StoreOp, store_op_atom(att.ops.store));
    obj
}

fn build_depth_attachment(ds: &RenderPassDepthStencilAttachment<'_>) -> Object {
    let obj = js_obj();
    set_prop(&obj, Atom::View, ds.view.raw().as_ref());
    if let Some(d) = ds.depth_ops {
        match d.load {
            LoadOp::Clear(v) => {
                set_atom(&obj, Atom::DepthLoadOp, Atom::Clear);
                set_f64(&obj, Atom::DepthClearValue, f64::from(v));
            }
            LoadOp::Load | LoadOp::DontCare(_) => set_atom(&obj, Atom::DepthLoadOp, Atom::Load),
        }
        set_atom(&obj, Atom::DepthStoreOp, store_op_atom(d.store));
    } else {
        set_bool(&obj, Atom::DepthReadOnly, true);
    }
    if let Some(s) = ds.stencil_ops {
        match s.load {
            LoadOp::Clear(v) => {
                set_atom(&obj, Atom::StencilLoadOp, Atom::Clear);
                set_u32(&obj, Atom::StencilClearValue, v);
            }
            LoadOp::Load | LoadOp::DontCare(_) => set_atom(&obj, Atom::StencilLoadOp, Atom::Load),
        }
        set_atom(&obj, Atom::StencilStoreOp, store_op_atom(s.store));
    } else {
        set_bool(&obj, Atom::StencilReadOnly, true);
    }
    obj
}