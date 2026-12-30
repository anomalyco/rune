//! Concrete zero-vtable command encoder, render/compute pass, and descriptor types for
//! `vulkan::exports`.

use core::fmt;
use core::hash::{Hash, Hasher};
use core::marker::PhantomData;
use core::ops::{Range, RangeBounds};
use core::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use rune_alloc::SmallBuf;
use super::super::{lock_unpoison, vk_ffi as vk};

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
use super::super::query::{VulkanQuerySet, validate};
pub use super::descriptors::*;
use super::resources::{
    BindGroup, Buffer, BufferSlice, ComputePipeline, QuerySet, RenderPipeline, Texture,
    report_vk_error, resolve_bounds,
};
use super::scratch::{ExportsEncoderSlot, ExportsScratchPool};

const MAX_INLINE_COLOR_ATTACHMENTS: usize = 8;

pub struct CommandBuffer {
    pub(crate) raw: Option<VulkanCommandBuffer>,
}

impl fmt::Debug for CommandBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportCommandBuffer").field("valid", &self.raw.is_some()).finish()
    }
}

pub(crate) type SharedEncoder = Arc<ExportsEncoderSlot>;

pub struct CommandEncoder {
    id: u64,
    slot: Option<SharedEncoder>,
    pool: Option<Arc<ExportsScratchPool>>,
    pub(super) hub: Arc<ErrorHub>,
}

impl Drop for CommandEncoder {
    fn drop(&mut self) {
        if let (Some(slot), Some(pool)) = (self.slot.take(), self.pool.take()) { pool.release(slot); }
    }
}

impl fmt::Debug for CommandEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let valid = lock_unpoison(&self.slot().enc).is_some();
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
    pub(super) fn new(id: u64, raw: Option<VulkanCommandEncoder>, pool: Arc<ExportsScratchPool>, hub: Arc<ErrorHub>) -> Self {
        let slot = pool.acquire(raw);
        Self { id, slot: Some(slot), pool: Some(pool), hub }
    }

    #[inline]
    pub(crate) fn slot(&self) -> &SharedEncoder { self.slot.as_ref().expect("CommandEncoder not dropped") }

    fn with_enc(&self, f: impl FnOnce(&mut VulkanCommandEncoder)) {
        let slot = self.slot();
        if slot.active_pass.load(Ordering::Acquire) {
            self.hub.report_validation(
                "CommandEncoder: cannot record commands while a render or compute pass is active",
            );
            return;
        }
        let mut guard = lock_unpoison(&slot.enc);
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
        let slot = self.slot();
        if slot.active_pass.load(Ordering::Acquire) {
            self.hub.report_validation(
                "CommandEncoder::with_raw_vk_cmd: cannot record commands while a pass is active",
            );
            return None;
        }
        let mut guard = lock_unpoison(&slot.enc);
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
        let (Some(src), Some(dst)) = (source.raw_vulkan(), destination.raw_vulkan()) else { return };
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
        let (Some(src), Some(dst)) = (source.buffer.raw_vulkan(), destination.texture.raw_vulkan()) else { return };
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
        let (Some(src), Some(dst)) = (source.texture.raw_vulkan(), destination.buffer.raw_vulkan()) else { return };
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
        let (Some(src), Some(dst)) = (source.texture.raw_vulkan(), destination.texture.raw_vulkan()) else { return };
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
        let Some(buf) = buffer.raw_vulkan() else { return };
        let hub = &self.hub;
        self.with_enc(|enc| {
            if let Err(err) = enc.clear_buffer(buf, offset, size) {
                report_vk_error(hub, &err);
            }
        });
    }

    pub fn clear_texture(&mut self, texture: &Texture, range: &ImageSubresourceRange) {
        let Some(tex) = texture.raw_vulkan() else { return };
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
        let (Some(qs), Some(dst)) = (&query_set.raw, destination.raw_vulkan()) else { return };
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
        let Some(buf) = buffer.raw_vulkan() else {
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
        let mut guard = lock_unpoison(&self.slot().enc);
        if let Some(enc) = guard.as_mut() {
            enc.on_submitted_work_done(move || {
                if let Some(cb) = cell.lock().unwrap_or_else(|e| e.into_inner()).take() { cb(); }
            });
        }
    }

    pub fn transition_resources<'a>(
        &mut self,
        buffer_transitions: impl Iterator<Item = BufferTransition<&'a Buffer>>,
        texture_transitions: impl Iterator<Item = TextureTransition<&'a Texture>>,
    ) {
        let (mut has_buf, mut destroyed_buf) = (false, false);
        for bt in buffer_transitions {
            let Some(raw) = bt.buffer.raw_vulkan() else { continue };
            if raw.inner.is_destroyed() { destroyed_buf = true; } else { has_buf = true; }
        }
        let texs: SmallBuf<_, 8> = texture_transitions.collect();
        let hub = &self.hub;
        self.with_enc(|enc| {
            if destroyed_buf { hub.report_validation("transition_resources: buffer has been destroyed"); }
            if has_buf { enc.flush_pending_transfer_barrier(); }
            for tt in texs {
                let Some(raw) = tt.texture.raw_vulkan() else { continue };
                if let Err(err) = super::super::pass_state::transition_texture_selector(enc, raw, tt.selector, tt.state) {
                    report_vk_error(hub, &err);
                }
            }
        });
    }

    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}

    pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDescriptor<'_>) -> RenderPass<'a> { self.begin_render_pass_inner(desc, None) }

    pub(super) fn begin_render_pass_inner<'a>(&'a mut self, desc: &RenderPassDescriptor<'_>, density_map: Option<&super::density_map::VkFragmentDensityMap>) -> RenderPass<'a> {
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
        let mut guard = lock_unpoison(&slot.enc);
        let Some(enc) = guard.as_mut() else {
            slot.active_pass.store(false, Ordering::Release);
            return RenderPass::invalid(hub);
        };
        let color_len = desc.color_attachments.len();
        if color_len > MAX_INLINE_COLOR_ATTACHMENTS {
            drop(guard);
            slot.active_pass.store(false, Ordering::Release);
            hub.report_validation("color attachments exceed max_color_attachments");
            return RenderPass::invalid(hub);
        }
        let mut color_atts: [Option<ColorAttachment<'_>>; MAX_INLINE_COLOR_ATTACHMENTS] = [const { None }; MAX_INLINE_COLOR_ATTACHMENTS];
        for (dst, att_slot) in color_atts[..color_len].iter_mut().zip(desc.color_attachments) {
            let Some(att) = att_slot else { continue; };
            let Some(view) = &att.view.raw else {
                slot.active_pass.store(false, Ordering::Release); return RenderPass::invalid(hub);
            };
            let resolve_target = match att.resolve_target {
                Some(r) => match &r.raw {
                    Some(v) => Some(v),
                    None => { slot.active_pass.store(false, Ordering::Release); return RenderPass::invalid(hub); }
                },
                None => None,
            };
            *dst = Some(ColorAttachment { view, resolve_target, ops: att.ops });
        }
        let ds_att = match &desc.depth_stencil_attachment {
            Some(ds) => match &ds.view.raw {
                Some(view) => Some(DepthStencilAttachment {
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
        let raw_desc = RenderPassDesc { color_attachments: &color_atts[..color_len], depth_stencil_attachment: ds_att };
        let ts_in = desc.timestamp_writes.as_ref().map(|t| {
            (t.query_set.raw.as_ref(), t.beginning_of_pass_write_index, t.end_of_pass_write_index)
        });
        let occ_in = desc.occlusion_query_set.map(|q| q.raw.as_ref());
        let queries = validate::resolve_pass_timestamps(&enc.shared, ts_in)
            .and_then(|(b, e)| validate::resolve_pass_occlusion(&enc.shared, occ_in).map(|o| (b, e, o)));
        let began = queries.and_then(|(begin_ts, end_ts, oqs)| {
            super::super::multiview::validate_pass_occlusion(desc.multiview_mask, oqs.is_some())?;
            enc.begin_render_pass_with_pre(&raw_desc, desc.multiview_mask, density_map.map(|d| (&d.view, d.format)), |e| {
                // Reset occlusion pool outside the pass and write begin timestamp only after pass setup succeeds (P1-7).
                if let Some(ref o) = oqs { e.reset_query_set(o, 0..o.count())?; }
                if let Some((qs, idx)) = begin_ts { e.write_timestamp(qs, idx)?; }
                Ok(())
            })
            .map(core::mem::forget)?;
            if let Some(ref o) = oqs { enc.uses.query_sets.push(o.clone()); }
            Ok((oqs, end_ts))
        });
        match began {
            Ok((occlusion_query_set, end_timestamp)) => {
                let ctx = crate::bundle::PassContext::from_attachments(
                    raw_desc.color_attachments.len(),
                    raw_desc.color_attachments.iter().map(|a| a.as_ref().map(|c| (c.view.format(), c.view.sample_count()))),
                    raw_desc.depth_stencil_attachment.as_ref().map(|d| (d.view.format(), d.view.sample_count(), d.depth_ops.is_some(), d.stencil_ops.is_some())),
                    desc.multiview_mask,
                );
                RenderPass { slot: Some(Arc::clone(slot)), hub, active: true, occlusion_query_set, active_occlusion_query: None, end_timestamp, bundle_target: Some((enc.shared.key, ctx)), _marker: PhantomData }
            }
            Err(err) => {
                slot.active_pass.store(false, Ordering::Release);
                report_vk_error(&hub, &err);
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
        let mut guard = lock_unpoison(&slot.enc);
        let Some(enc) = guard.as_mut() else {
            slot.active_pass.store(false, Ordering::Release);
            return ComputePass::invalid(hub);
        };
        let ts_in = desc.timestamp_writes.as_ref().map(|t| {
            (t.query_set.raw.as_ref(), t.beginning_of_pass_write_index, t.end_of_pass_write_index)
        });
        let queries = validate::resolve_pass_timestamps(&enc.shared, ts_in);
        let end_timestamp = match queries.and_then(|(begin_ts, end_ts)| {
            if let Some((qs, idx)) = begin_ts { enc.write_timestamp(qs, idx)?; }
            Ok(end_ts)
        }) {
            Ok(end_ts) => end_ts,
            Err(err) => {
                slot.active_pass.store(false, Ordering::Release);
                report_vk_error(&hub, &err);
                return ComputePass::invalid(hub);
            }
        };
        enc.flush_pending_transfer_barrier();
        enc.pass_binds.reset();
        ComputePass { slot: Some(Arc::clone(slot)), hub, active: true, end_timestamp, _marker: PhantomData }
    }

    #[must_use]
    pub fn finish(mut self) -> CommandBuffer {
        if self.slot().active_pass.load(Ordering::Acquire) {
            self.hub.report_validation(
                "CommandEncoder::finish: cannot finish encoder while a render or compute pass is still active",
            );
            return CommandBuffer { raw: None };
        }
        let slot = self.slot.take().expect("CommandEncoder not dropped");
        let enc = match self.pool.take() {
            Some(pool) => pool.take_and_release(slot),
            None => lock_unpoison(&slot.enc).take(),
        };
        let Some(enc) = enc else { return CommandBuffer { raw: None }; };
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
    slot: Option<SharedEncoder>,
    hub: Arc<ErrorHub>,
    pub(crate) active: bool,
    pub(crate) occlusion_query_set: Option<VulkanQuerySet>,
    active_occlusion_query: Option<u32>,
    pub(crate) end_timestamp: Option<(VulkanQuerySet, u32)>,
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    bundle_target: Option<(crate::types::DeviceKey, crate::bundle::PassContext)>,
    _marker: PhantomData<&'a mut CommandEncoder>,
}

impl RenderPass<'_> {
    fn invalid(hub: Arc<ErrorHub>) -> Self {
        Self { slot: None, hub, active: false, occlusion_query_set: None, active_occlusion_query: None, end_timestamp: None, bundle_target: None, _marker: PhantomData }
    }

    /// Erases the borrow on [`CommandEncoder`], matching `wgpu::RenderPass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> RenderPass<'static> {
        let active = core::mem::replace(&mut self.active, false);
        RenderPass {
            slot: self.slot.take(),
            hub: Arc::clone(&self.hub),
            active,
            occlusion_query_set: self.occlusion_query_set.take(),
            active_occlusion_query: self.active_occlusion_query.take(),
            end_timestamp: self.end_timestamp.take(),
            bundle_target: self.bundle_target,
            _marker: PhantomData,
        }
    }

    fn with_raw_pass(&mut self, f: impl FnOnce(&mut super::super::command::VulkanRenderPass<'_>, &ErrorHub)) {
        // Restores occlusion-query state on return or unwind without running `VulkanRenderPass::drop`.
        struct Restore<'a, 'e> {
            temp: core::mem::ManuallyDrop<super::super::command::VulkanRenderPass<'e>>,
            qs: &'a mut Option<VulkanQuerySet>,
            active: &'a mut Option<u32>,
        }
        impl Drop for Restore<'_, '_> {
            fn drop(&mut self) {
                *self.qs = self.temp.occlusion_query_set.take();
                *self.active = self.temp.active_occlusion_query.take();
            }
        }
        if !self.active { return; }
        let Some(slot) = self.slot.as_ref() else { return };
        let mut guard = lock_unpoison(&slot.enc);
        let Some(enc) = guard.as_mut() else { return };
        let mut restore = Restore {
            temp: core::mem::ManuallyDrop::new(super::super::command::VulkanRenderPass {
                encoder: enc,
                occlusion_query_set: self.occlusion_query_set.take(),
                active_occlusion_query: self.active_occlusion_query.take(),
                end_timestamp: None,
            }),
            qs: &mut self.occlusion_query_set,
            active: &mut self.active_occlusion_query,
        };
        f(&mut restore.temp, &self.hub);
    }

    pub fn set_pipeline(&mut self, pipeline: &RenderPipeline) {
        match pipeline.raw() {
            Some(pl) => self.with_raw_pass(|p, hub| {
                if let Err(err) = p.set_pipeline(pl) { report_vk_error(hub, &err); }
            }),
            None => self.with_raw_pass(|p, _| p.encoder.pass_binds.clear_pipeline_layout()),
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
                if let Err(err) = p.set_bind_group(index, None, offsets) { report_vk_error(hub, &err); }
            }),
            Some(bg) => match &bg.raw {
                Some(raw) => self.with_raw_pass(|p, hub| {
                    if let Err(err) = p.set_bind_group(index, Some(raw), offsets) { report_vk_error(hub, &err); }
                }),
                None => self.with_raw_pass(|p, hub| {
                    if let Err(err) = p.encoder.pass_binds.poison_bind_group(index) {
                        report_vk_error(hub, &err);
                    }
                }),
            },
        }
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer_slice: BufferSlice<'_>) {
        let Some(buf) = buffer_slice.buffer.raw_vulkan() else { self.with_raw_pass(|p, _| p.encoder.pass_binds.clear_vertex_buffer(slot)); return; };
        let offset = buffer_slice.offset;
        self.with_raw_pass(|p, hub| { if let Err(err) = p.set_vertex_buffer(slot, buf, offset) { report_vk_error(hub, &err); } });
    }

    pub fn set_index_buffer(&mut self, buffer_slice: BufferSlice<'_>, index_format: IndexFormat) {
        let Some(buf) = buffer_slice.buffer.raw_vulkan() else { self.with_raw_pass(|p, _| p.encoder.pass_binds.clear_index_buffer()); return; };
        let offset = buffer_slice.offset;
        self.with_raw_pass(|p, hub| { if let Err(err) = p.set_index_buffer(buf, offset, index_format) { report_vk_error(hub, &err); } });
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        self.with_raw_pass(|p, hub| { if let Err(err) = p.set_immediates(offset, data) { report_vk_error(hub, &err); } });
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
        self.with_raw_pass(|p, _| {
            p.draw(
                vertices.end.saturating_sub(vertices.start),
                instances.end.saturating_sub(instances.start),
                vertices.start,
                instances.start,
            );
        });
    }

    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        self.with_raw_pass(|p, _| {
            p.draw_indexed(
                indices.end.saturating_sub(indices.start),
                instances.end.saturating_sub(instances.start),
                indices.start,
                base_vertex,
                instances.start,
            );
        });
    }

    pub fn draw_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) { if let Some(buf) = indirect_buffer.raw_vulkan() { self.with_raw_pass(|p, hub| { if let Err(err) = p.draw_indirect(buf, indirect_offset) { report_vk_error(hub, &err); } }); } }
    pub fn draw_indexed_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) { if let Some(buf) = indirect_buffer.raw_vulkan() { self.with_raw_pass(|p, hub| { if let Err(err) = p.draw_indexed_indirect(buf, indirect_offset) { report_vk_error(hub, &err); } }); } }
    pub fn multi_draw_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress, count: u32) { if let Some(buf) = indirect_buffer.raw_vulkan() { self.with_raw_pass(|p, hub| { if let Err(err) = p.multi_draw_indirect(buf, indirect_offset, count) { report_vk_error(hub, &err); } }); } }
    pub fn multi_draw_indexed_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress, count: u32) { if let Some(buf) = indirect_buffer.raw_vulkan() { self.with_raw_pass(|p, hub| { if let Err(err) = p.multi_draw_indexed_indirect(buf, indirect_offset, count) { report_vk_error(hub, &err); } }); } }
    pub fn multi_draw_indirect_count(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress, count_buffer: &Buffer, count_buffer_offset: BufferAddress, max_count: u32) { if let (Some(buf), Some(cb)) = (indirect_buffer.raw_vulkan(), count_buffer.raw_vulkan()) { self.with_raw_pass(|p, hub| { if let Err(err) = p.multi_draw_indirect_count(buf, indirect_offset, cb, count_buffer_offset, max_count) { report_vk_error(hub, &err); } }); } }
    pub fn multi_draw_indexed_indirect_count(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress, count_buffer: &Buffer, count_buffer_offset: BufferAddress, max_count: u32) { if let (Some(buf), Some(cb)) = (indirect_buffer.raw_vulkan(), count_buffer.raw_vulkan()) { self.with_raw_pass(|p, hub| { if let Err(err) = p.multi_draw_indexed_indirect_count(buf, indirect_offset, cb, count_buffer_offset, max_count) { report_vk_error(hub, &err); } }); } }

    pub fn begin_occlusion_query(&mut self, query_index: u32) {
        self.with_raw_pass(|p, hub| { if let Err(err) = p.begin_occlusion_query(query_index) { report_vk_error(hub, &err); } });
    }

    pub fn end_occlusion_query(&mut self) {
        self.with_raw_pass(|p, hub| { if let Err(err) = p.end_occlusion_query() { report_vk_error(hub, &err); } });
    }

    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn bundle_target(&self) -> Option<(crate::types::DeviceKey, crate::bundle::PassContext)> { self.bundle_target }
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn reset_bundle_state(&mut self) { self.with_raw_pass(|p, _| p.encoder.pass_binds.reset()); }
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn report_bundle_error(&self, msg: String) { self.hub.report_validation(msg); }
}

impl Drop for RenderPass<'_> {
    fn drop(&mut self) {
        if !self.active { return; }
        self.active = false;
        let Some(slot) = self.slot.take() else { return };
        let (mut unclosed_query, mut ts_err) = (false, None);
        let had_enc = {
            let mut guard = lock_unpoison(&slot.enc);
            if let Some(enc) = guard.as_mut() {
                if let (Some(qs), Some(index)) = (self.occlusion_query_set.as_ref(), self.active_occlusion_query.take()) {
                    // SAFETY: closes an unclosed occlusion query before ending the render pass (VUID-07004).
                    unsafe { enc.shared.raw.cmd_end_query(enc.active, qs.raw(), index) };
                    enc.record_cmd(1);
                    unclosed_query = true;
                }
                // SAFETY: closes the render pass opened by `CommandEncoder::begin_render_pass`.
                unsafe { enc.shared.raw.cmd_end_render_pass(enc.active) };
                enc.record_cmd(1);
                enc.pass_binds.reset();
                enc.flush_post_pass_transitions();
                if let Some((qs, idx)) = self.end_timestamp.take() {
                    ts_err = enc.write_timestamp(&qs, idx).err();
                }
                true
            } else { false }
        };
        if had_enc { slot.active_pass.store(false, Ordering::Release); }
        if unclosed_query {
            self.hub.report_validation("RenderPass ended with an active occlusion query (missing end_occlusion_query)");
        }
        if let Some(err) = ts_err { report_vk_error(&self.hub, &err); }
    }
}

pub struct ComputePass<'a> {
    slot: Option<SharedEncoder>,
    hub: Arc<ErrorHub>,
    pub(crate) active: bool,
    pub(crate) end_timestamp: Option<(VulkanQuerySet, u32)>,
    _marker: PhantomData<&'a mut CommandEncoder>,
}

impl ComputePass<'_> {
    fn invalid(hub: Arc<ErrorHub>) -> Self {
        Self { slot: None, hub, active: false, end_timestamp: None, _marker: PhantomData }
    }

    /// Erases the borrow on [`CommandEncoder`], matching `wgpu::ComputePass::forget_lifetime`.
    #[must_use]
    pub fn forget_lifetime(mut self) -> ComputePass<'static> {
        let active = core::mem::replace(&mut self.active, false);
        ComputePass {
            slot: self.slot.take(),
            hub: Arc::clone(&self.hub),
            active,
            end_timestamp: self.end_timestamp.take(),
            _marker: PhantomData,
        }
    }

    fn with_raw_pass(&mut self, f: impl FnOnce(&mut super::super::command::VulkanComputePass<'_>, &ErrorHub)) {
        if !self.active { return; }
        let Some(slot) = self.slot.as_ref() else { return };
        let mut guard = lock_unpoison(&slot.enc);
        let Some(enc) = guard.as_mut() else { return };
        let mut temp = core::mem::ManuallyDrop::new(super::super::command::VulkanComputePass {
            encoder: enc,
            end_timestamp: None,
        });
        f(&mut temp, &self.hub);
    }

    pub fn set_pipeline(&mut self, pipeline: &ComputePipeline) {
        match &pipeline.raw {
            Some(pl) => self.with_raw_pass(|p, hub| {
                if let Err(err) = p.set_pipeline(pl) { report_vk_error(hub, &err); }
            }),
            None => self.with_raw_pass(|p, _| p.encoder.pass_binds.clear_pipeline_layout()),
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
                if let Err(err) = p.set_bind_group(index, None, offsets) { report_vk_error(hub, &err); }
            }),
            Some(bg) => match &bg.raw {
                Some(raw) => self.with_raw_pass(|p, hub| {
                    if let Err(err) = p.set_bind_group(index, Some(raw), offsets) { report_vk_error(hub, &err); }
                }),
                None => self.with_raw_pass(|p, hub| {
                    if let Err(err) = p.encoder.pass_binds.poison_bind_group(index) {
                        report_vk_error(hub, &err);
                    }
                }),
            },
        }
    }

    pub fn set_immediates(&mut self, offset: u32, data: &[u8]) {
        self.with_raw_pass(|p, hub| { if let Err(err) = p.set_immediates(offset, data) { report_vk_error(hub, &err); } });
    }

    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        self.with_raw_pass(|p, _| p.dispatch_workgroups(x, y, z));
    }

    pub fn dispatch_workgroups_indirect(&mut self, indirect_buffer: &Buffer, indirect_offset: BufferAddress) {
        let Some(buf) = indirect_buffer.raw_vulkan() else { return };
        self.with_raw_pass(|p, hub| { if let Err(err) = p.dispatch_workgroups_indirect(buf, indirect_offset) { report_vk_error(hub, &err); } });
    }

    pub fn push_debug_group(&mut self, _label: &str) {}
    pub fn pop_debug_group(&mut self) {}
    pub fn insert_debug_marker(&mut self, _label: &str) {}
}

impl Drop for ComputePass<'_> {
    fn drop(&mut self) {
        if !self.active { return; }
        self.active = false;
        let Some(slot) = self.slot.take() else { return };
        let mut ts_err = None;
        let had_enc = {
            let mut guard = lock_unpoison(&slot.enc);
            if let Some(enc) = guard.as_mut() {
                enc.pass_binds.reset();
                enc.flush_post_pass_transitions();
                if let Some((qs, idx)) = self.end_timestamp.take() {
                    ts_err = enc.write_timestamp(&qs, idx).err();
                }
                true
            } else { false }
        };
        if had_enc { slot.active_pass.store(false, Ordering::Release); }
        if let Some(err) = ts_err { report_vk_error(&self.hub, &err); }
    }
}

#[cfg(test)]
#[path = "command_hub_tests.rs"]
mod command_hub_tests;