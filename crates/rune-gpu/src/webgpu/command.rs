//! WebGPU command encoder (`Hash` by monotonic ID, `&self` deferred callbacks), zero-leak
//! `forget_lifetime()` render/compute passes, render bundle encoder with buffer retention
//! propagation, and built-in deferred buffer `.destroy()`.

use core::cell::RefCell;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::num::NonZeroU64;
use core::ops::{Range, RangeBounds};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use js_sys::{Array, Object, Uint32Array};
use wasm_bindgen::prelude::*;

use crate::bundle::PassContext;
use crate::error_hub::ErrorHub;
use crate::types::{
    BufferAddress, BufferAsyncError, BufferTransition, Color, CommandEncoderDescriptor, DeviceKey,
    DynamicOffset, Extent3d, IndexFormat, Label, LoadOp, MapMode, Operations, StoreOp,
    TexelCopyBufferInfo, TexelCopyTextureInfo, TextureTransition,
};

use super::bindings::{
    GpuBindGroup, GpuCommandBuffer, GpuCommandEncoder, GpuComputePassEncoder, GpuComputePipeline,
    GpuRenderPassEncoder, GpuRenderPipeline, hot, js_obj, set_atom, set_bool, set_f64, set_label,
    set_prop, set_u32,
};
use super::cache::{
    Atom, index_format_atom, store_op_atom, texture_aspect_atom, with_atom, with_cached_str,
};
use super::device::WebGpuDevice;
use super::pipeline::{WebGpuBindGroup, WebGpuComputePipeline, WebGpuRenderPipeline};
use super::resources::{
    BufferInner, QueueInner, WebGpuBuffer, WebGpuBufferSlice, WebGpuQuerySet, WebGpuTexture,
    WebGpuTextureView, clamp_buffer_range,
};
use super::{
    next_encoder_identity, release_unsubmitted_retained, retain_slice_stamped, retain_stamped,
};

pub(crate) struct PendingBufferMap {
    pub(crate) buffer: WebGpuBuffer,
    pub(crate) mode: MapMode,
    pub(crate) offset: BufferAddress,
    pub(crate) size: BufferAddress,
    pub(crate) callback: Box<dyn FnOnce(Result<(), BufferAsyncError>) + 'static>,
}

pub(crate) type WorkDoneCallback = Box<dyn FnOnce() + 'static>;
type RetainedList = Rc<RefCell<Option<Vec<WebGpuBuffer>>>>;

#[inline]
fn recycle_to_queue(queue: &Weak<QueueInner>, buffers: Vec<WebGpuBuffer>) {
    if buffers.capacity() > 0 && let Some(q) = queue.upgrade() {
        q.recycle_retained_scratch(buffers);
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


/// Concrete browser `GPUCommandBuffer` carrying deferred submit callbacks and retained buffers.
pub struct WebGpuCommandBuffer {
    id: NonZeroU64,
    raw: Option<GpuCommandBuffer>,
    pending_maps: Vec<PendingBufferMap>,
    work_done: Vec<WorkDoneCallback>,
    retained_buffers: Vec<WebGpuBuffer>,
    queue: Weak<QueueInner>,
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
        let mut buffers = core::mem::take(&mut self.retained_buffers);
        release_unsubmitted_retained(self.id, &mut buffers);
        recycle_to_queue(&self.queue, buffers);
        for map in core::mem::take(&mut self.pending_maps) { (map.callback)(Err(BufferAsyncError)); }
        self.work_done.clear();
    }
}

/// Concrete browser `GPUCommandEncoder` with monotonic ID (`Hash`/`Eq`) and built-in deferred
/// buffer `.destroy()` tracking.
pub struct WebGpuCommandEncoder {
    id: NonZeroU64,
    device_key: DeviceKey,
    raw: GpuCommandEncoder,
    error_hub: Arc<ErrorHub>,
    pending_maps: RefCell<Vec<PendingBufferMap>>,
    work_done: RefCell<Vec<WorkDoneCallback>>,
    retained_buffers: RetainedList,
    queue: Weak<QueueInner>,
}

impl fmt::Debug for WebGpuCommandEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebGpuCommandEncoder")
            .field("id", &self.id)
            .field("retained_buffers", &self.retained_buffers.borrow().as_ref().map_or(0, Vec::len))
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
        let buffers = self.retained_buffers.borrow_mut().take();
        let maps = core::mem::take(&mut *self.pending_maps.borrow_mut());
        let _dropped_work_done = core::mem::take(&mut *self.work_done.borrow_mut());
        if let Some(mut buffers) = buffers {
            release_unsubmitted_retained(self.id, &mut buffers);
            recycle_to_queue(&self.queue, buffers);
        }
        for map in maps { (map.callback)(Err(BufferAsyncError)); }
    }
}

impl WebGpuCommandEncoder {
    /// Defers `buffer.destroy()` until this encoder's submitted GPU work completes (or immediately
    /// if the encoder is dropped unsubmitted).
    pub fn defer_destroy_buffer(&self, buffer: WebGpuBuffer) {
        retain_stamped(self.id, &self.retained_buffers, &buffer);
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
        let context = PassContext::from_attachments(
            desc.color_attachments.len(),
            desc.color_attachments.iter().map(|a| a.as_ref().map(|c| (c.view.format(), c.view.texture().sample_count()))),
            desc.depth_stencil_attachment.as_ref().map(|d| (d.view.format(), d.view.texture().sample_count(), d.depth_ops.is_some(), d.stencil_ops.is_some())),
            desc.multiview_mask,
        );
        WebGpuRenderPass {
            raw: Some(raw),
            encoder_id: self.id,
            retained: Some(Rc::clone(&self.retained_buffers)),
            error_hub: Some(Arc::clone(&self.error_hub)),
            bundle_target: (self.device_key, context),
            has_pipeline: false,
            has_index_buffer: false,
            bound_bind_groups: 0,
            bound_vertex_buffers: 0,
            cache: RenderPassCache::default(),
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
            encoder_id: self.id,
            retained: Some(Rc::clone(&self.retained_buffers)),
            cache: ComputePassCache::default(),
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
        retain_stamped(self.id, &self.retained_buffers, source);
        retain_stamped(self.id, &self.retained_buffers, destination);
        let size = copy_size
            .into()
            .unwrap_or_else(|| source.size().saturating_sub(source_offset));
        self.raw.copy_buffer_to_buffer(
            source.raw(), source_offset as f64, destination.raw(), destination_offset as f64, size as f64,
        );
    }

    pub fn copy_buffer_to_texture(&mut self, source: TexelCopyBufferInfo<&WebGpuBuffer>, destination: TexelCopyTextureInfo<&WebGpuTexture>, copy_size: Extent3d) {
        retain_stamped(self.id, &self.retained_buffers, source.buffer);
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
        retain_stamped(self.id, &self.retained_buffers, destination.buffer);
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
        retain_stamped(self.id, &self.retained_buffers, buffer);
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
        retain_stamped(self.id, &self.retained_buffers, destination);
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

    #[must_use] pub fn finish(mut self) -> WebGpuCommandBuffer {
        let raw = self.raw.finish();
        let pending_maps = core::mem::take(&mut *self.pending_maps.borrow_mut());
        let work_done = core::mem::take(&mut *self.work_done.borrow_mut());
        let retained_buffers = self.retained_buffers.borrow_mut().take().unwrap_or_default();
        let queue = core::mem::take(&mut self.queue);
        WebGpuCommandBuffer { id: self.id, raw: Some(raw), pending_maps, work_done, retained_buffers, queue }
    }
}

const CACHED_SLOTS: usize = 4;

// Retains `Rc` handles so allocator reuse cannot ABA-alias an active pass slot; `reset()` drops all.
struct ComputePassCache<P, G> { pipeline: Option<Rc<P>>, bg: [Option<Rc<G>>; CACHED_SLOTS] }
impl<P, G> Default for ComputePassCache<P, G> {
    fn default() -> Self { Self { pipeline: None, bg: [const { None }; CACHED_SLOTS] } }
}
impl<P, G> ComputePassCache<P, G> {
    #[inline] fn reset(&mut self) { *self = Self::default(); }
    #[inline] fn same_pipeline(&self, p: &Rc<P>) -> bool { self.pipeline.as_ref().is_some_and(|c| Rc::ptr_eq(c, p)) }
    #[inline] fn set_pipeline(&mut self, p: &Rc<P>) { self.pipeline = Some(Rc::clone(p)); }
    #[inline] fn hit_bg(&self, slot: u32, g: Option<&Rc<G>>, dynamic: bool) -> bool { !dynamic && g.zip(self.bg.get(slot as usize).and_then(Option::as_ref)).is_some_and(|(a, b)| Rc::ptr_eq(a, b)) }
    #[inline] fn set_bg(&mut self, slot: u32, g: Option<&Rc<G>>, dynamic: bool) { if let Some(e) = self.bg.get_mut(slot as usize) { *e = if dynamic { None } else { g.map(Rc::clone) }; } }
}
struct RenderPassCache<P, G, B> {
    common: ComputePassCache<P, G>,
    vb: [Option<(Rc<B>, u64, u64)>; CACHED_SLOTS],
    ib: Option<(Rc<B>, IndexFormat, u64, u64)>,
    scissor: Option<(u32, u32, u32, u32)>,
}
impl<P, G, B> Default for RenderPassCache<P, G, B> {
    fn default() -> Self { Self { common: ComputePassCache::default(), vb: [const { None }; CACHED_SLOTS], ib: None, scissor: None } }
}
impl<P, G, B> RenderPassCache<P, G, B> {
    #[inline] fn reset(&mut self) { *self = Self::default(); }
    #[inline] fn same_vb(&self, s: u32, b: &Rc<B>, off: u64, len: u64) -> bool { self.vb.get(s as usize).and_then(Option::as_ref).is_some_and(|(c, o, l)| *o == off && *l == len && Rc::ptr_eq(c, b)) }
    #[inline] fn set_vb(&mut self, s: u32, b: &Rc<B>, off: u64, len: u64) { if let Some(e) = self.vb.get_mut(s as usize) { *e = Some((Rc::clone(b), off, len)); } }
    #[inline] fn same_ib(&self, b: &Rc<B>, fmt: IndexFormat, off: u64, len: u64) -> bool { self.ib.as_ref().is_some_and(|(c, f, o, l)| *f == fmt && *o == off && *l == len && Rc::ptr_eq(c, b)) }
    #[inline] fn set_ib(&mut self, b: &Rc<B>, fmt: IndexFormat, off: u64, len: u64) { self.ib = Some((Rc::clone(b), fmt, off, len)); }
}
#[inline] fn retain_bind_group(id: NonZeroU64, retained: Option<&RetainedList>, bg: Option<&WebGpuBindGroup>) {
    if let (Some(bg), Some(retained)) = (bg, retained) {
        let buffers = bg.buffers();
        if !buffers.is_empty() { retain_slice_stamped(id, retained, buffers); }
    }
}

enum RawPass<'a> {
    Render(&'a GpuRenderPassEncoder),
    Compute(&'a GpuComputePassEncoder),
}

#[inline]
#[allow(unsafe_code)]
fn set_bind_group_raw(
    pass: RawPass<'_>,
    index: u32,
    bg: Option<&GpuBindGroup>,
    offsets: &[DynamicOffset],
) {
    if offsets.is_empty() {
        match pass {
            RawPass::Render(p) => p.set_bind_group(index, bg),
            RawPass::Compute(p) => p.set_bind_group(index, bg),
        }
    } else {
        let len = offsets.len() as u32;
        // SAFETY: `Uint32Array::view(offsets)` borrows `offsets` in WASM linear memory strictly
        // bounded to `offsets.len()` `u32` elements (4-byte aligned); `pass`, `bg`, and `len` are
        // already evaluated and no Rust allocations happen before `setBindGroup` reads and copies
        // the dynamic offsets synchronously inside the browser WebGPU implementation, so linear
        // memory cannot grow and detach the backing `ArrayBuffer` before `view` is dropped right
        // after the call.
        let view = unsafe { Uint32Array::view(offsets) };
        match pass {
            RawPass::Render(p) => p.set_bind_group_with_offsets(index, bg, &view, 0, len),
            RawPass::Compute(p) => p.set_bind_group_with_offsets(index, bg, &view, 0, len),
        }
    }
}

/// Concrete browser `GPURenderPassEncoder` (calls `.end()` on [`Drop`]; zero-leak `forget_lifetime`).
pub struct WebGpuRenderPass<'a> {
    raw: Option<GpuRenderPassEncoder>,
    encoder_id: NonZeroU64,
    retained: Option<RetainedList>,
    error_hub: Option<Arc<ErrorHub>>,
    bundle_target: (DeviceKey, PassContext),
    has_pipeline: bool,
    has_index_buffer: bool,
    bound_bind_groups: u32,
    bound_vertex_buffers: u32,
    cache: RenderPassCache<GpuRenderPipeline, GpuBindGroup, BufferInner>,
    _marker: PhantomData<&'a mut WebGpuCommandEncoder>,
}

impl fmt::Debug for WebGpuRenderPass<'_> { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("WebGpuRenderPass").finish() } }
impl Drop for WebGpuRenderPass<'_> { fn drop(&mut self) { if let Some(raw) = self.raw.take() { raw.end(); } self.cache.reset(); } }

impl WebGpuRenderPass<'_> {
    #[inline] fn raw(&self) -> &GpuRenderPassEncoder {
        self.raw.as_ref().expect("WebGpuRenderPass already transferred")
    }

    fn check_draw(&self, call_name: &str, indexed: bool) -> bool {
        if !self.has_pipeline {
            self.report_bundle_error(format!("{call_name}: no render pipeline bound"));
            return false;
        }
        if indexed && !self.has_index_buffer {
            self.report_bundle_error(format!("{call_name}: no index buffer bound"));
            return false;
        }
        true
    }

    pub(crate) fn bundle_target(&self) -> Option<(DeviceKey, PassContext)> {
        self.raw.is_some().then_some(self.bundle_target)
    }

    pub(crate) fn reset_bundle_state(&mut self) {
        self.has_pipeline = false;
        self.has_index_buffer = false;
        self.cache.reset();
        let mut bgs = core::mem::take(&mut self.bound_bind_groups);
        let mut vbs = core::mem::take(&mut self.bound_vertex_buffers);
        let Some(raw) = self.raw.as_ref() else { return };
        while bgs != 0 {
            let slot = bgs.trailing_zeros();
            bgs &= bgs - 1;
            raw.set_bind_group(slot, None);
        }
        while vbs != 0 {
            let slot = vbs.trailing_zeros();
            vbs &= vbs - 1;
            raw.set_vertex_buffer(slot, None, 0.0, 0.0);
        }
    }

    pub(crate) fn report_bundle_error(&self, msg: String) {
        if let Some(hub) = &self.error_hub {
            hub.report_validation(msg);
        }
    }

    /// Transfers ownership into `'static` without cloning or leaking JS handles or `Rc` counts.
    #[must_use] pub fn forget_lifetime(mut self) -> WebGpuRenderPass<'static> {
        WebGpuRenderPass {
            raw: self.raw.take(),
            encoder_id: self.encoder_id,
            retained: self.retained.take(),
            error_hub: self.error_hub.take(),
            bundle_target: self.bundle_target,
            has_pipeline: self.has_pipeline,
            has_index_buffer: self.has_index_buffer,
            bound_bind_groups: self.bound_bind_groups,
            bound_vertex_buffers: self.bound_vertex_buffers,
            cache: core::mem::take(&mut self.cache),
            _marker: PhantomData,
        }
    }

    pub fn set_pipeline(&mut self, pipeline: &WebGpuRenderPipeline) {
        if self.cache.common.same_pipeline(&pipeline.raw) { return; }
        self.has_pipeline = true;
        self.raw().set_pipeline(pipeline.raw());
        self.cache.common.set_pipeline(&pipeline.raw);
    }

    pub fn set_bind_group<'b>(&mut self, index: u32, bind_group: impl Into<Option<&'b WebGpuBindGroup>>, offsets: &[DynamicOffset]) {
        let (bg_opt, dynamic) = (bind_group.into(), !offsets.is_empty());
        let raw_bg = bg_opt.map(|bg| &bg.raw);
        if self.cache.common.hit_bg(index, raw_bg, dynamic) { return; }
        retain_bind_group(self.encoder_id, self.retained.as_ref(), bg_opt);
        if index < 32 {
            let bit = 1u32 << index;
            if bg_opt.is_some() { self.bound_bind_groups |= bit; } else { self.bound_bind_groups &= !bit; }
        }
        set_bind_group_raw(RawPass::Render(self.raw()), index, bg_opt.map(WebGpuBindGroup::raw), offsets);
        self.cache.common.set_bg(index, raw_bg, dynamic);
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: WebGpuBufferSlice<'_>) {
        let (buf, off, len) = (buffer_slice.buffer(), buffer_slice.offset(), buffer_slice.byte_len());
        if self.cache.same_vb(slot, &buf.inner, off, len) { return; }
        if let Some(retained) = self.retained.as_ref() { retain_stamped(self.encoder_id, retained, buf); }
        if slot < 32 { self.bound_vertex_buffers |= 1u32 << slot; }
        self.raw().set_vertex_buffer(slot, Some(buf.raw()), off as f64, len as f64);
        self.cache.set_vb(slot, &buf.inner, off, len);
    }

    pub fn set_index_buffer(&mut self, buffer_slice: WebGpuBufferSlice<'_>, index_format: IndexFormat) {
        let (buf, off, len) = (buffer_slice.buffer(), buffer_slice.offset(), buffer_slice.byte_len());
        if self.cache.same_ib(&buf.inner, index_format, off, len) { return; }
        if let Some(retained) = self.retained.as_ref() { retain_stamped(self.encoder_id, retained, buf); }
        self.has_index_buffer = true;
        with_atom(index_format_atom(index_format), |fmt| self.raw().set_index_buffer(buf.raw(), fmt, off as f64, len as f64));
        self.cache.set_ib(&buf.inner, index_format, off, len);
    }

    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        if !self.check_draw("RenderPass::draw", false) { return; }
        self.raw().draw(vertices.end.saturating_sub(vertices.start), instances.end.saturating_sub(instances.start), vertices.start, instances.start);
    }

    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        if !self.check_draw("RenderPass::draw_indexed", true) { return; }
        self.raw().draw_indexed(indices.end.saturating_sub(indices.start), instances.end.saturating_sub(instances.start), indices.start, base_vertex, instances.start);
    }

    pub fn draw_indirect(&mut self, indirect_buffer: &WebGpuBuffer, indirect_offset: BufferAddress) {
        if !self.check_draw("RenderPass::draw_indirect", false) { return; }
        if let Some(retained) = self.retained.as_ref() { retain_stamped(self.encoder_id, retained, indirect_buffer); }
        self.raw().draw_indirect(indirect_buffer.raw(), indirect_offset as f64);
    }

    pub fn draw_indexed_indirect(&mut self, indirect_buffer: &WebGpuBuffer, indirect_offset: BufferAddress) {
        if !self.check_draw("RenderPass::draw_indexed_indirect", true) { return; }
        if let Some(retained) = self.retained.as_ref() { retain_stamped(self.encoder_id, retained, indirect_buffer); }
        self.raw().draw_indexed_indirect(indirect_buffer.raw(), indirect_offset as f64);
    }

    /// Browser WebGPU does not support `Features::IMMEDIATES` (push constants); rejected silently
    /// when called so callers can share pass code across native and browser targets.
    pub fn set_immediates(&mut self, _offset: u32, _data: &[u8]) {}

    pub fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, min_depth: f32, max_depth: f32) {
        self.raw().set_viewport(x, y, w, h, min_depth, max_depth);
    }
    pub fn set_scissor_rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        if self.cache.scissor == Some((x, y, w, h)) { return; }
        self.raw().set_scissor_rect(x, y, w, h);
        self.cache.scissor = Some((x, y, w, h));
    }
    pub fn set_blend_constant(&mut self, color: Color) { self.raw().set_blend_constant(&build_color(color)); }
    pub fn set_stencil_reference(&mut self, reference: u32) { self.raw().set_stencil_reference(reference); }
    pub fn begin_occlusion_query(&mut self, query_index: u32) { self.raw().begin_occlusion_query(query_index); }
    pub fn end_occlusion_query(&mut self) { self.raw().end_occlusion_query(); }

    pub fn push_debug_group(&mut self, label: &str) { self.raw().push_debug_group(label); }
    pub fn pop_debug_group(&mut self) { self.raw().pop_debug_group(); }
    pub fn insert_debug_marker(&mut self, label: &str) { self.raw().insert_debug_marker(label); }
}

/// Concrete browser `GPUComputePassEncoder` (calls `.end()` on [`Drop`]; zero-leak `forget_lifetime`).
pub struct WebGpuComputePass<'a> {
    raw: Option<GpuComputePassEncoder>,
    encoder_id: NonZeroU64,
    retained: Option<RetainedList>,
    cache: ComputePassCache<GpuComputePipeline, GpuBindGroup>,
    _marker: PhantomData<&'a mut WebGpuCommandEncoder>,
}

impl fmt::Debug for WebGpuComputePass<'_> { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.debug_struct("WebGpuComputePass").finish() } }
impl Drop for WebGpuComputePass<'_> { fn drop(&mut self) { if let Some(raw) = self.raw.take() { raw.end(); } self.cache.reset(); } }

impl WebGpuComputePass<'_> {
    #[inline] fn raw(&self) -> &GpuComputePassEncoder {
        self.raw.as_ref().expect("WebGpuComputePass already transferred")
    }

    #[must_use] pub fn forget_lifetime(mut self) -> WebGpuComputePass<'static> {
        WebGpuComputePass {
            raw: self.raw.take(),
            encoder_id: self.encoder_id,
            retained: self.retained.take(),
            cache: core::mem::take(&mut self.cache),
            _marker: PhantomData,
        }
    }

    pub fn set_pipeline(&mut self, pipeline: &WebGpuComputePipeline) {
        if self.cache.same_pipeline(&pipeline.raw) { return; }
        self.raw().set_pipeline(pipeline.raw());
        self.cache.set_pipeline(&pipeline.raw);
    }

    pub fn set_bind_group<'b>(&mut self, index: u32, bind_group: impl Into<Option<&'b WebGpuBindGroup>>, offsets: &[DynamicOffset]) {
        let (bg_opt, dynamic) = (bind_group.into(), !offsets.is_empty());
        let raw_bg = bg_opt.map(|bg| &bg.raw);
        if self.cache.hit_bg(index, raw_bg, dynamic) { return; }
        retain_bind_group(self.encoder_id, self.retained.as_ref(), bg_opt);
        set_bind_group_raw(RawPass::Compute(self.raw()), index, bg_opt.map(WebGpuBindGroup::raw), offsets);
        self.cache.set_bg(index, raw_bg, dynamic);
    }

    /// Browser WebGPU does not support `Features::IMMEDIATES` (push constants).
    pub fn set_immediates(&mut self, _offset: u32, _data: &[u8]) {}

    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) { self.raw().dispatch_workgroups(x, y, z); }

    pub fn dispatch_workgroups_indirect(&mut self, indirect_buffer: &WebGpuBuffer, indirect_offset: BufferAddress) {
        if let Some(retained) = self.retained.as_ref() { retain_stamped(self.encoder_id, retained, indirect_buffer); }
        self.raw().dispatch_workgroups_indirect(indirect_buffer.raw(), indirect_offset as f64);
    }

    pub fn push_debug_group(&mut self, label: &str) { self.raw().push_debug_group(label); }
    pub fn pop_debug_group(&mut self) { self.raw().pop_debug_group(); }
    pub fn insert_debug_marker(&mut self, label: &str) { self.raw().insert_debug_marker(label); }
}

impl WebGpuDevice {
    #[must_use] pub fn create_command_encoder(&self, desc: &CommandEncoderDescriptor<Label<'_>>) -> WebGpuCommandEncoder {
        let raw = match desc.label {
            Some(label) => with_cached_str(label, |l| hot::create_command_encoder_labeled(self.raw(), l)),
            None => self.raw().create_command_encoder_empty(),
        };
        let queue = &self.inner.queue.inner;
        WebGpuCommandEncoder {
            id: next_encoder_identity(),
            device_key: self.key(),
            raw,
            error_hub: Arc::clone(&self.inner.error_hub),
            pending_maps: RefCell::new(Vec::new()),
            work_done: RefCell::new(Vec::new()),
            retained_buffers: Rc::new(RefCell::new(Some(queue.pop_retained_scratch()))),
            queue: Rc::downgrade(queue),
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

#[cfg(test)]
mod tests {
    use super::{CACHED_SLOTS, ComputePassCache, IndexFormat, Rc, RenderPassCache};

    fn bind_bg(cache: &mut ComputePassCache<u32, u32>, slot: u32, bg: Option<&Rc<u32>>, offsets: &[u32]) -> bool {
        let dynamic = !offsets.is_empty();
        if cache.hit_bg(slot, bg, dynamic) { return false; }
        cache.set_bg(slot, bg, dynamic);
        true
    }

    #[test]
    fn compute_cache_dedups_pipeline_and_bind_groups_and_drops_refs() {
        let (p1, p2) = (Rc::new(1u32), Rc::new(2u32));
        let (g1, g2) = (Rc::new(10u32), Rc::new(20u32));
        let mut c: ComputePassCache<u32, u32> = ComputePassCache::default();

        assert!(!c.same_pipeline(&p1));
        c.set_pipeline(&p1);
        assert!(c.same_pipeline(&p1));
        assert!(!c.same_pipeline(&p2));
        assert_eq!(Rc::strong_count(&p1), 2);
        c.set_pipeline(&p2);
        assert_eq!(Rc::strong_count(&p1), 1);
        assert_eq!(Rc::strong_count(&p2), 2);

        // Bind group dedup, independent slots, dynamic-offset invalidation, and None clear.
        assert!(bind_bg(&mut c, 0, Some(&g1), &[]));
        assert!(!bind_bg(&mut c, 0, Some(&g1), &[]));
        assert!(bind_bg(&mut c, 1, Some(&g1), &[]));
        assert_eq!(Rc::strong_count(&g1), 3);

        // Non-empty dynamic offsets (including [0]) always forward and invalidate that slot only.
        assert!(bind_bg(&mut c, 0, Some(&g1), &[0]));
        assert_eq!(Rc::strong_count(&g1), 2);
        assert!(bind_bg(&mut c, 0, Some(&g1), &[]));
        assert!(!bind_bg(&mut c, 1, Some(&g1), &[]));

        // Switching bind group and clearing with None release prior Rc; None always forwards.
        assert!(bind_bg(&mut c, 0, Some(&g2), &[]));
        assert_eq!(Rc::strong_count(&g2), 2);
        assert!(bind_bg(&mut c, 0, None, &[]));
        assert_eq!(Rc::strong_count(&g2), 1);
        assert!(bind_bg(&mut c, 0, None, &[]));

        // Slots >= CACHED_SLOTS bypass cache without retaining or clobbering 0..CACHED_SLOTS.
        for slot in [CACHED_SLOTS as u32, u32::MAX] {
            assert!(bind_bg(&mut c, slot, Some(&g2), &[]));
            assert!(!c.hit_bg(slot, Some(&g2), false));
            assert_eq!(Rc::strong_count(&g2), 1);
        }
        assert!(!bind_bg(&mut c, 1, Some(&g1), &[]));

        c.reset();
        assert!(!c.same_pipeline(&p2));
        assert!(!c.hit_bg(1, Some(&g1), false));
        assert_eq!((Rc::strong_count(&p2), Rc::strong_count(&g1)), (1, 1));
    }

    #[test]
    fn render_cache_dedups_vb_ib_scissor_transfers_and_resets() {
        let (p, g) = (Rc::new(1u32), Rc::new(2u32));
        let (b1, b2) = (Rc::new(100u32), Rc::new(200u32));
        let mut c: RenderPassCache<u32, u32, u32> = RenderPassCache::default();

        c.common.set_pipeline(&p);
        c.common.set_bg(3, Some(&g), false);
        assert!(c.common.hit_bg(3, Some(&g), false));

        // Vertex buffer: exact (buffer, offset, len) match; slot >= 4 bypasses.
        assert!(!c.same_vb(0, &b1, 0, 64));
        c.set_vb(0, &b1, 0, 64);
        assert!(c.same_vb(0, &b1, 0, 64));
        assert!(!c.same_vb(0, &b1, 4, 64));
        assert!(!c.same_vb(0, &b1, 0, 0));
        assert!(!c.same_vb(0, &b2, 0, 64));
        assert!(!c.same_vb(1, &b1, 0, 64));
        c.set_vb(0, &b1, 0, 0);
        assert!(c.same_vb(0, &b1, 0, 0));
        c.set_vb(CACHED_SLOTS as u32, &b2, 0, 16);
        c.set_vb(u32::MAX, &b2, 0, 16);
        assert!(!c.same_vb(CACHED_SLOTS as u32, &b2, 0, 16));
        assert_eq!(Rc::strong_count(&b2), 1);

        // Index buffer: exact (buffer, format, offset, len) match.
        assert!(!c.same_ib(&b1, IndexFormat::Uint16, 8, 32));
        c.set_ib(&b1, IndexFormat::Uint16, 8, 32);
        assert!(c.same_ib(&b1, IndexFormat::Uint16, 8, 32));
        assert!(!c.same_ib(&b1, IndexFormat::Uint32, 8, 32));
        assert!(!c.same_ib(&b1, IndexFormat::Uint16, 16, 32));
        assert!(!c.same_ib(&b1, IndexFormat::Uint16, 8, 64));
        assert!(!c.same_ib(&b2, IndexFormat::Uint16, 8, 32));
        assert_eq!(Rc::strong_count(&b1), 3);

        // Scissor starts None so the first set always forwards.
        assert_eq!(c.scissor, None);
        c.scissor = Some((1, 2, 3, 4));
        assert_eq!(c.scissor, Some((1, 2, 3, 4)));
        assert_ne!(c.scissor, Some((1, 2, 3, 5)));

        // forget_lifetime moves via mem::take without bumping Rc counts.
        let mut moved = core::mem::take(&mut c);
        assert!(!c.common.same_pipeline(&p));
        assert_eq!(c.scissor, None);
        assert!(moved.common.same_pipeline(&p));
        assert!(moved.same_vb(0, &b1, 0, 0));
        assert!(moved.same_ib(&b1, IndexFormat::Uint16, 8, 32));
        assert_eq!(moved.scissor, Some((1, 2, 3, 4)));
        assert_eq!(Rc::strong_count(&b1), 3);

        moved.reset();
        assert_eq!(moved.scissor, None);
        assert!(!moved.common.same_pipeline(&p));
        assert!(!moved.common.hit_bg(3, Some(&g), false));
        assert!(!moved.same_vb(0, &b1, 0, 0));
        assert!(!moved.same_ib(&b1, IndexFormat::Uint16, 8, 32));
        assert_eq!((Rc::strong_count(&p), Rc::strong_count(&g), Rc::strong_count(&b1)), (1, 1, 1));
    }
}
