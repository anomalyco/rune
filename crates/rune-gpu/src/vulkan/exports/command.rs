//! Concrete zero-vtable command encoder, render/compute pass, and descriptor types for
//! `vulkan::exports`.

use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::ops::{Range, RangeBounds};
use core::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::super::vk_ffi as vk;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferAddress, BufferAsyncError, BufferTransition, Color, DynamicOffset, Extent3d,
    ImageSubresourceRange, IndexFormat, MapMode, TexelCopyBufferInfo, TexelCopyTextureInfo,
    TextureTransition,
};

use super::super::command::{
    ColorAttachment, DepthStencilAttachment, RenderPassDesc, VulkanCommandBuffer,
    VulkanCommandEncoder,
};
use super::super::query::VulkanQuerySet;
pub use super::descriptors::*;
use super::resources::{
    BindGroup, Buffer, BufferSlice, ComputePipeline, QuerySet, RenderPipeline, Texture,
    report_vk_error, resolve_bounds,
};

pub struct CommandBuffer {
    pub(crate) raw: Option<VulkanCommandBuffer>,
}

impl fmt::Debug for CommandBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportCommandBuffer").field("valid", &self.raw.is_some()).finish()
    }
}

type SharedEncoder = Arc<Mutex<Option<VulkanCommandEncoder>>>;

pub struct CommandEncoder {
    id: u64,
    enc: SharedEncoder,
    active_pass: Arc<AtomicBool>,
    hub: Arc<ErrorHub>,
}

impl fmt::Debug for CommandEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let valid = self.enc.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        f.debug_struct("VulkanExportCommandEncoder")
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

impl CommandEncoder {
    pub(super) fn new(id: u64, raw: Option<VulkanCommandEncoder>, hub: Arc<ErrorHub>) -> Self {
        Self {
            id,
            enc: Arc::new(Mutex::new(raw)),
            active_pass: Arc::new(AtomicBool::new(false)),
            hub,
        }
    }

    fn with_enc(&self, f: impl FnOnce(&mut VulkanCommandEncoder)) {
        if self.active_pass.load(Ordering::Acquire) {
            self.hub.report_validation(
                "CommandEncoder: cannot record commands while a render or compute pass is active",
            );
            return;
        }
        let mut guard = self.enc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(enc) = guard.as_mut() { f(enc); }
    }

    /// Typed raw Vulkan command-buffer escape hatch for dmabuf / `AHardwareBuffer` interop.
    ///
    /// # Safety
    /// Any handles used inside `f` must belong to this device and stay alive until GPU completion.
    pub unsafe fn with_raw_vk_cmd<R>(
        &mut self,
        f: impl FnOnce(&vk::Device, vk::CommandBuffer) -> R,
    ) -> Option<R> {
        if self.active_pass.load(Ordering::Acquire) {
            self.hub.report_validation(
                "CommandEncoder::with_raw_vk_cmd: cannot record commands while a pass is active",
            );
            return None;
        }
        let mut guard = self.enc.lock().unwrap_or_else(|e| e.into_inner());
        let enc = guard.as_mut()?;
        // SAFETY: caller upholds handle validity and lifetime through GPU completion.
        Some(unsafe { enc.with_raw_vk_cmd(f) })
    }

    pub fn copy_buffer_to_buffer(
        &mut self,
        source: &Buffer,
        source_offset: BufferAddress,
        destination: &Buffer,
        destination_offset: BufferAddress,
        copy_size: impl Into<Option<BufferAddress>>,
    ) {
        let (Some(src), Some(dst)) = (&source.raw, &destination.raw) else { return };
        let size = copy_size
            .into()
            .unwrap_or_else(|| src.size().saturating_sub(source_offset));
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.copy_buffer_to_buffer(src, source_offset, dst, destination_offset, size) {
                report_vk_error(hub, &err);
            }
        });
    }

    pub fn copy_buffer_to_texture(
        &mut self,
        source: TexelCopyBufferInfo<&Buffer>,
        destination: TexelCopyTextureInfo<&Texture>,
        copy_size: Extent3d,
    ) {
        let (Some(src), Some(dst)) = (&source.buffer.raw, &destination.texture.raw) else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.copy_buffer_to_texture_aspect(
                src,
                source.layout.offset,
                source.layout.bytes_per_row.unwrap_or(0),
                source.layout.rows_per_image.unwrap_or(0),
                dst,
                destination.mip_level,
                destination.origin,
                copy_size,
                destination.aspect,
            ) {
                report_vk_error(hub, &err);
            }
        });
    }

    pub fn copy_texture_to_buffer(
        &mut self,
        source: TexelCopyTextureInfo<&Texture>,
        destination: TexelCopyBufferInfo<&Buffer>,
        copy_size: Extent3d,
    ) {
        let (Some(src), Some(dst)) = (&source.texture.raw, &destination.buffer.raw) else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.copy_texture_to_buffer_aspect(
                src,
                source.mip_level,
                source.origin,
                dst,
                destination.layout.offset,
                destination.layout.bytes_per_row.unwrap_or(0),
                destination.layout.rows_per_image.unwrap_or(0),
                copy_size,
                source.aspect,
            ) {
                report_vk_error(hub, &err);
            }
        });
    }

    pub fn copy_texture_to_texture(
        &mut self,
        source: TexelCopyTextureInfo<&Texture>,
        destination: TexelCopyTextureInfo<&Texture>,
        copy_size: Extent3d,
    ) {
        let (Some(src), Some(dst)) = (&source.texture.raw, &destination.texture.raw) else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.copy_texture_to_texture(
                src,
                source.mip_level,
                source.origin,
                source.aspect,
                dst,
                destination.mip_level,
                destination.origin,
                destination.aspect,
                copy_size,
            ) {
                report_vk_error(hub, &err);
            }
        });
    }

    pub fn clear_buffer(&mut self, buffer: &Buffer, offset: BufferAddress, size: Option<BufferAddress>) {
        let Some(buf) = &buffer.raw else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.clear_buffer(buf, offset, size) {
                report_vk_error(hub, &err);
            }
        });
    }

    pub fn clear_texture(&mut self, texture: &Texture, range: &ImageSubresourceRange) {
        let Some(tex) = &texture.raw else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.clear_texture(tex, range) {
                report_vk_error(hub, &err);
            }
        });
    }

    pub fn write_timestamp(&mut self, query_set: &QuerySet, query_index: u32) {
        let Some(qs) = &query_set.raw else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.write_timestamp(qs, query_index) {
                report_vk_error(hub, &err);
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
        let (Some(qs), Some(dst)) = (&query_set.raw, &destination.raw) else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.resolve_query_set(qs, query_range, dst, destination_offset) {
                report_vk_error(hub, &err);
            }
        });
    }

    pub fn map_buffer_on_submit<S: RangeBounds<BufferAddress>>(
        &mut self,
        buffer: &Buffer,
        mode: MapMode,
        bounds: S,
        callback: impl FnOnce(Result<(), BufferAsyncError>) + Send + 'static,
    ) {
        let Some(buf) = &buffer.raw else {
            callback(Err(BufferAsyncError));
            return;
        };
        let range = resolve_bounds(bounds, buf.size());
        let cell = Mutex::new(Some(callback));
        self.with_enc(|enc| {
            enc.map_buffer_on_submit(
                buf,
                mode,
                range,
                Box::new(move |res| {
                    if let Some(cb) = cell.lock().unwrap_or_else(|e| e.into_inner()).take() { cb(res); }
                }),
            )
        });
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        let cell = Mutex::new(Some(callback));
        let mut guard = self.enc.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(enc) = guard.as_mut() {
            enc.on_submitted_work_done(move || {
                if let Some(cb) = cell.lock().unwrap_or_else(|e| e.into_inner()).take() { cb(); }
            });
        }
    }

    pub fn transition_resources<'a>(
        &mut self,
        _buffer_transitions: impl Iterator<Item = BufferTransition<&'a Buffer>>,
        texture_transitions: impl Iterator<Item = TextureTransition<&'a Texture>>,
    ) {
        let texs: Vec<_> = texture_transitions.collect();
        let hub = &self.hub;
        self.with_enc(|enc| {
            for tt in texs {
                let Some(raw) = &tt.texture.raw else { continue };
                if let Err(err) = super::super::pass_state::transition_texture_selector(enc, raw, tt.selector, tt.state) {
                    report_vk_error(hub, &err);
                }
            }
        });
    }

    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}

    pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDescriptor<'_>) -> RenderPass<'a> {
        let hub = Arc::clone(&self.hub);
        if self
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            hub.report_validation(
                "CommandEncoder::begin_render_pass: another pass is already active on this encoder",
            );
            return RenderPass::invalid(Arc::clone(&self.enc), hub);
        }
        let mut guard = self.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else {
            self.active_pass.store(false, Ordering::Release);
            return RenderPass::invalid(Arc::clone(&self.enc), hub);
        };
        if let Some(ts) = &desc.timestamp_writes {
            if let (Some(qs), Some(idx)) = (&ts.query_set.raw, ts.beginning_of_pass_write_index) {
                if let Err(err) = enc.write_timestamp(qs, idx) {
                    report_vk_error(&hub, &err);
                }
            }
        }
        // Reset occlusion query pool outside the render pass before `vkCmdBeginRenderPass` (P1-7).
        let occlusion_qs = desc.occlusion_query_set.and_then(|q| q.raw.clone());
        if let Some(ref oqs) = occlusion_qs {
            if let Err(err) = enc.reset_query_set(oqs, 0..oqs.count()) {
                report_vk_error(&hub, &err);
            }
        }
        let mut color_atts = Vec::with_capacity(desc.color_attachments.len());
        for slot in desc.color_attachments {
            let Some(att) = slot else { continue };
            let Some(view) = &att.view.raw else {
                self.active_pass.store(false, Ordering::Release);
                return RenderPass::invalid(Arc::clone(&self.enc), hub);
            };
            let resolve_target = match att.resolve_target {
                Some(r) => match &r.raw {
                    Some(v) => Some(v),
                    None => {
                        self.active_pass.store(false, Ordering::Release);
                        return RenderPass::invalid(Arc::clone(&self.enc), hub);
                    }
                },
                None => None,
            };
            color_atts.push(ColorAttachment { view, resolve_target, ops: att.ops });
        }
        let ds_att = match &desc.depth_stencil_attachment {
            Some(ds) => match &ds.view.raw {
                Some(view) => Some(DepthStencilAttachment {
                    view,
                    depth_ops: ds.depth_ops,
                    stencil_ops: ds.stencil_ops,
                }),
                None => {
                    self.active_pass.store(false, Ordering::Release);
                    return RenderPass::invalid(Arc::clone(&self.enc), hub);
                }
            },
            None => None,
        };
        let raw_desc = RenderPassDesc {
            color_attachments: &color_atts,
            depth_stencil_attachment: ds_att,
        };
        let began = match enc.begin_render_pass(&raw_desc) {
            Ok(pass) => {
                // Keep the render pass open on `enc` and end it in `exports::RenderPass::drop`.
                core::mem::forget(pass);
                Ok(())
            }
            Err(err) => Err(err),
        };
        match began {
            Ok(()) => {
                if let Some(ref oqs) = occlusion_qs { enc.uses.query_sets.push(oqs.clone()); }
                let end_timestamp = desc
                    .timestamp_writes
                    .as_ref()
                    .and_then(|ts| ts.query_set.raw.clone().zip(ts.end_of_pass_write_index));
                RenderPass {
                    enc: Arc::clone(&self.enc),
                    active_pass: Some(Arc::clone(&self.active_pass)),
                    hub,
                    active: true,
                    occlusion_query_set: occlusion_qs,
                    active_occlusion_query: None,
                    end_timestamp,
                    _marker: PhantomData,
                }
            }
            Err(err) => {
                self.active_pass.store(false, Ordering::Release);
                report_vk_error(&hub, &err);
                RenderPass::invalid(Arc::clone(&self.enc), hub)
            }
        }
    }

    #[must_use]
    pub fn begin_compute_pass<'a>(&'a mut self, desc: &ComputePassDescriptor<'_>) -> ComputePass<'a> {
        let hub = Arc::clone(&self.hub);
        if self
            .active_pass
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            hub.report_validation(
                "CommandEncoder::begin_compute_pass: another pass is already active on this encoder",
            );
            return ComputePass {
                enc: Arc::clone(&self.enc),
                active_pass: None,
                hub,
                active: false,
                end_timestamp: None,
                _marker: PhantomData,
            };
        }
        let mut guard = self.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else {
            self.active_pass.store(false, Ordering::Release);
            return ComputePass {
                enc: Arc::clone(&self.enc),
                active_pass: None,
                hub,
                active: false,
                end_timestamp: None,
                _marker: PhantomData,
            };
        };
        if let Some(ts) = &desc.timestamp_writes {
            if let (Some(qs), Some(idx)) = (&ts.query_set.raw, ts.beginning_of_pass_write_index) {
                if let Err(err) = enc.write_timestamp(qs, idx) {
                    report_vk_error(&hub, &err);
                }
            }
        }
        enc.pass_binds.reset();
        let end_timestamp = desc
            .timestamp_writes
            .as_ref()
            .and_then(|ts| ts.query_set.raw.clone().zip(ts.end_of_pass_write_index));
        ComputePass {
            enc: Arc::clone(&self.enc),
            active_pass: Some(Arc::clone(&self.active_pass)),
            hub,
            active: true,
            end_timestamp,
            _marker: PhantomData,
        }
    }

    #[must_use]
    pub fn finish(self) -> CommandBuffer {
        if self.active_pass.load(Ordering::Acquire) {
            self.hub.report_validation(
                "CommandEncoder::finish: cannot finish encoder while a render or compute pass is still active",
            );
            return CommandBuffer { raw: None };
        }
        let enc = self.enc.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(enc) = enc else {
            return CommandBuffer { raw: None };
        };
        match enc.finish() {
            Ok(cb) => CommandBuffer { raw: Some(cb) },
            Err(err) => {
                report_vk_error(&self.hub, &err);
                CommandBuffer { raw: None }
            }
        }
    }
}

pub struct RenderPass<'a> {
    enc: SharedEncoder,
    active_pass: Option<Arc<AtomicBool>>,
    hub: Arc<ErrorHub>,
    active: bool,
    occlusion_query_set: Option<VulkanQuerySet>,
    active_occlusion_query: Option<u32>,
    end_timestamp: Option<(VulkanQuerySet, u32)>,
    _marker: PhantomData<&'a mut CommandEncoder>,
}

impl RenderPass<'_> {
    fn invalid(enc: SharedEncoder, hub: Arc<ErrorHub>) -> Self {
        Self {
            enc,
            active_pass: None,
            hub,
            active: false,
            occlusion_query_set: None,
            active_occlusion_query: None,
            end_timestamp: None,
            _marker: PhantomData,
        }
    }

    /// Erases the borrow on [`CommandEncoder`], matching `wgpu::RenderPass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> RenderPass<'static> {
        let active = core::mem::replace(&mut self.active, false);
        RenderPass {
            enc: Arc::clone(&self.enc),
            active_pass: self.active_pass.take(),
            hub: Arc::clone(&self.hub),
            active,
            occlusion_query_set: self.occlusion_query_set.take(),
            active_occlusion_query: self.active_occlusion_query.take(),
            end_timestamp: self.end_timestamp.take(),
            _marker: PhantomData,
        }
    }

    fn with_raw_pass(&mut self, f: impl FnOnce(&mut super::super::command::VulkanRenderPass<'_>)) {
        if !self.active { return; }
        let mut guard = self.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else { return };
        let mut temp = super::super::command::VulkanRenderPass {
            encoder: enc,
            occlusion_query_set: self.occlusion_query_set.take(),
            active_occlusion_query: self.active_occlusion_query.take(),
            end_timestamp: None,
        };
        f(&mut temp);
        self.occlusion_query_set = temp.occlusion_query_set.take();
        self.active_occlusion_query = temp.active_occlusion_query.take();
        // Do not run `VulkanRenderPass::drop` (which ends the render pass); `exports::RenderPass::drop` ends it.
        core::mem::forget(temp);
    }

    pub fn set_pipeline(&mut self, pipeline: &RenderPipeline) {
        let hub = Arc::clone(&self.hub);
        match pipeline.raw() {
            Some(pl) => self.with_raw_pass(|p| {
                if let Err(err) = p.set_pipeline(pl) { report_vk_error(&hub, &err); }
            }),
            None => self.with_raw_pass(|p| p.encoder.pass_binds.clear_pipeline_layout()),
        }
    }

    pub fn set_bind_group<'b>(
        &mut self,
        index: u32,
        bind_group: impl Into<Option<&'b BindGroup>>,
        offsets: &[DynamicOffset],
    ) {
        let hub = Arc::clone(&self.hub);
        match bind_group.into() {
            None => self.with_raw_pass(|p| {
                if let Err(err) = p.set_bind_group(index, None, offsets) { report_vk_error(&hub, &err); }
            }),
            Some(bg) => match &bg.raw {
                Some(raw) => self.with_raw_pass(|p| {
                    if let Err(err) = p.set_bind_group(index, Some(raw), offsets) { report_vk_error(&hub, &err); }
                }),
                None => self.with_raw_pass(|p| {
                    if let Err(err) = p.encoder.pass_binds.poison_bind_group(index) {
                        report_vk_error(&hub, &err);
                    }
                }),
            },
        }
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: BufferSlice<'_>) {
        let Some(buf) = &buffer_slice.buffer.raw else { return };
        let offset = buffer_slice.offset;
        let hub = Arc::clone(&self.hub);
        self.with_raw_pass(|p| { if let Err(err) = p.set_vertex_buffer(slot, buf, offset) { report_vk_error(&hub, &err); } });
    }

    pub fn set_index_buffer(&mut self, buffer_slice: BufferSlice<'_>, index_format: IndexFormat) {
        let Some(buf) = &buffer_slice.buffer.raw else { return };
        let offset = buffer_slice.offset;
        let hub = Arc::clone(&self.hub);
        self.with_raw_pass(|p| { if let Err(err) = p.set_index_buffer(buf, offset, index_format) { report_vk_error(&hub, &err); } });
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        let hub = Arc::clone(&self.hub);
        self.with_raw_pass(|p| { if let Err(err) = p.set_immediates(offset, data) { report_vk_error(&hub, &err); } });
    }

    pub fn set_viewport(&mut self, x: f32, y: f32, w: f32, h: f32, min_depth: f32, max_depth: f32) {
        self.with_raw_pass(|p| p.set_viewport(x, y, w, h, min_depth, max_depth));
    }
    pub fn set_scissor_rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        self.with_raw_pass(|p| p.set_scissor_rect(x, y, w, h));
    }
    pub fn set_blend_constant(&mut self, color: Color) {
        self.with_raw_pass(|p| p.set_blend_constant(color));
    }
    pub fn set_stencil_reference(&mut self, reference: u32) {
        self.with_raw_pass(|p| p.set_stencil_reference(reference));
    }

    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        self.with_raw_pass(|p| {
            p.draw(
                vertices.end.saturating_sub(vertices.start),
                instances.end.saturating_sub(instances.start),
                vertices.start,
                instances.start,
            );
        });
    }

    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        self.with_raw_pass(|p| {
            p.draw_indexed(
                indices.end.saturating_sub(indices.start),
                instances.end.saturating_sub(instances.start),
                indices.start,
                base_vertex,
                instances.start,
            );
        });
    }

    pub fn draw_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        let Some(buf) = &indirect_buffer.raw else { return };
        let hub = Arc::clone(&self.hub);
        self.with_raw_pass(|p| { if let Err(err) = p.draw_indirect(buf, indirect_offset) { report_vk_error(&hub, &err); } });
    }

    pub fn draw_indexed_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        let Some(buf) = &indirect_buffer.raw else { return };
        let hub = Arc::clone(&self.hub);
        self.with_raw_pass(|p| { if let Err(err) = p.draw_indexed_indirect(buf, indirect_offset) { report_vk_error(&hub, &err); } });
    }

    pub fn begin_occlusion_query(&mut self, query_index: u32) {
        let hub = Arc::clone(&self.hub);
        self.with_raw_pass(|p| { if let Err(err) = p.begin_occlusion_query(query_index) { report_vk_error(&hub, &err); } });
    }

    pub fn end_occlusion_query(&mut self) {
        let hub = Arc::clone(&self.hub);
        self.with_raw_pass(|p| { if let Err(err) = p.end_occlusion_query() { report_vk_error(&hub, &err); } });
    }

    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
}

impl Drop for RenderPass<'_> {
    fn drop(&mut self) {
        if !self.active { return; }
        self.active = false;
        let mut guard = self.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else { return };
        if let (Some(qs), Some(index)) = (self.occlusion_query_set.as_ref(), self.active_occlusion_query.take()) {
            // SAFETY: closes an unclosed occlusion query before ending the render pass (VUID-07004).
            unsafe { enc.shared.raw.cmd_end_query(enc.active, qs.raw(), index) };
            enc.record_cmd(1);
            self.hub.report_validation("RenderPass ended with an active occlusion query (missing end_occlusion_query)");
        }
        // SAFETY: closes the render pass opened by `CommandEncoder::begin_render_pass`.
        unsafe { enc.shared.raw.cmd_end_render_pass(enc.active) };
        enc.record_cmd(1);
        enc.pass_binds.reset();
        enc.flush_post_pass_transitions();
        if let Some((qs, idx)) = self.end_timestamp.take() {
            enc.write_timestamp(&qs, idx).ok();
        }
        if let Some(flag) = self.active_pass.take() { flag.store(false, Ordering::Release); }
    }
}

pub struct ComputePass<'a> {
    enc: SharedEncoder,
    active_pass: Option<Arc<AtomicBool>>,
    hub: Arc<ErrorHub>,
    active: bool,
    end_timestamp: Option<(VulkanQuerySet, u32)>,
    _marker: PhantomData<&'a mut CommandEncoder>,
}

impl ComputePass<'_> {
    /// Erases the borrow on [`CommandEncoder`], matching `wgpu::ComputePass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> ComputePass<'static> {
        let active = core::mem::replace(&mut self.active, false);
        ComputePass {
            enc: Arc::clone(&self.enc),
            active_pass: self.active_pass.take(),
            hub: Arc::clone(&self.hub),
            active,
            end_timestamp: self.end_timestamp.take(),
            _marker: PhantomData,
        }
    }

    fn with_raw_pass(&mut self, f: impl FnOnce(&mut super::super::command::VulkanComputePass<'_>)) {
        if !self.active { return; }
        let mut guard = self.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else { return };
        let mut temp = super::super::command::VulkanComputePass {
            encoder: enc,
            end_timestamp: None,
        };
        f(&mut temp);
        core::mem::forget(temp);
    }

    pub fn set_pipeline(&mut self, pipeline: &ComputePipeline) {
        let hub = Arc::clone(&self.hub);
        match &pipeline.raw {
            Some(pl) => self.with_raw_pass(|p| {
                if let Err(err) = p.set_pipeline(pl) { report_vk_error(&hub, &err); }
            }),
            None => self.with_raw_pass(|p| p.encoder.pass_binds.clear_pipeline_layout()),
        }
    }

    pub fn set_bind_group<'b>(
        &mut self,
        index: u32,
        bind_group: impl Into<Option<&'b BindGroup>>,
        offsets: &[DynamicOffset],
    ) {
        let hub = Arc::clone(&self.hub);
        match bind_group.into() {
            None => self.with_raw_pass(|p| {
                if let Err(err) = p.set_bind_group(index, None, offsets) { report_vk_error(&hub, &err); }
            }),
            Some(bg) => match &bg.raw {
                Some(raw) => self.with_raw_pass(|p| {
                    if let Err(err) = p.set_bind_group(index, Some(raw), offsets) { report_vk_error(&hub, &err); }
                }),
                None => self.with_raw_pass(|p| {
                    if let Err(err) = p.encoder.pass_binds.poison_bind_group(index) {
                        report_vk_error(&hub, &err);
                    }
                }),
            },
        }
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        let hub = Arc::clone(&self.hub);
        self.with_raw_pass(|p| { if let Err(err) = p.set_immediates(offset, data) { report_vk_error(&hub, &err); } });
    }

    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        self.with_raw_pass(|p| p.dispatch_workgroups(x, y, z));
    }

    pub fn dispatch_workgroups_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        let Some(buf) = &indirect_buffer.raw else { return };
        let hub = Arc::clone(&self.hub);
        self.with_raw_pass(|p| { if let Err(err) = p.dispatch_workgroups_indirect(buf, indirect_offset) { report_vk_error(&hub, &err); } });
    }

    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
}

impl Drop for ComputePass<'_> {
    fn drop(&mut self) {
        if !self.active { return; }
        self.active = false;
        let mut guard = self.enc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(enc) = guard.as_mut() else { return };
        enc.pass_binds.reset();
        enc.flush_post_pass_transitions();
        if let Some((qs, idx)) = self.end_timestamp.take() {
            enc.write_timestamp(&qs, idx).ok();
        }
        if let Some(flag) = self.active_pass.take() { flag.store(false, Ordering::Release); }
    }
}