//! Direct Vulkan command pool recycling (`PoolTrimState`), local per-subresource image layout
//! tracking reconciled at submit time (P1-1), complete execution/memory barriers (P1-2), owned
//! copy/barrier retention (P0-3), frame-bound swapchain transitions (P1-3), compressed texel
//! pitch & copy bounds validation (P1-8), and attachment extent validation (P2-2).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ash::vk;

use super::{VulkanError, build_buf_img_copy, check_same_device, lock_unpoison, state_for_layout, validate_buffer_span};
use super::descriptors::{VulkanBindGroup, VulkanTextureView};
use super::device::{ImageAccessState, Maintenance1Source, VulkanDeviceShared, VulkanTexture};
use super::pipeline::{
    ColorAttachmentKey, DepthStencilAttachmentKey, PoolTrimEffect, PoolTrimEvent, PoolTrimState,
    RenderPassKey, VulkanComputePipeline, VulkanRenderPipeline, get_or_create_render_pass,
    load_op_code, store_op_code,
};
use super::readback::{UploadRef, UploadSlab, VulkanBuffer};
use super::swapchain::VulkanSurfaceTexture;
use crate::types::{Color, Extent3d, IndexFormat, LoadOp, Operations, Origin3d, TextureAspect};

const MAX_IDLE_COMMAND_POOLS: usize = 4;

pub struct VulkanCommandPool {
    pub(crate) raw: vk::CommandPool,
    pub(crate) family_index: u32,
    pub(crate) free: Vec<vk::CommandBuffer>,
    pub(crate) discarded: Vec<vk::CommandBuffer>,
    pub(crate) submitted: Vec<vk::CommandBuffer>,
    pub(crate) framebuffers: Vec<vk::Framebuffer>,
    pub(crate) pool_trim: PoolTrimState,
    pub(crate) current_submission_commands: u32,
}

impl VulkanCommandPool {
    pub(crate) fn new(raw_device: &ash::Device, family_index: u32) -> Result<Self, VulkanError> {
        let info = vk::CommandPoolCreateInfo::default().queue_family_index(family_index).flags(vk::CommandPoolCreateFlags::TRANSIENT);
        // SAFETY: `family_index` is the validated graphics queue family on `raw_device`.
        let raw = unsafe { raw_device.create_command_pool(&info, None) }.map_err(|e| VulkanError::from_vk("vkCreateCommandPool", e))?;
        Ok(Self { raw, family_index, free: Vec::new(), discarded: Vec::new(), submitted: Vec::new(), framebuffers: Vec::new(), pool_trim: PoolTrimState::Calm, current_submission_commands: 0 })
    }

    pub(crate) fn allocate_one(&mut self, raw_device: &ash::Device) -> Result<vk::CommandBuffer, VulkanError> {
        if let Some(buf) = self.free.pop() { return Ok(buf); }
        let info = vk::CommandBufferAllocateInfo::default().command_pool(self.raw).level(vk::CommandBufferLevel::PRIMARY).command_buffer_count(1);
        // SAFETY: `self.raw` is a live `VkCommandPool` on `raw_device`.
        let mut bufs = unsafe { raw_device.allocate_command_buffers(&info) }
            .map_err(|e| VulkanError::from_vk("vkAllocateCommandBuffers", e))?;
        Ok(bufs.pop().unwrap())
    }

    pub(crate) fn reset_after_completion(&mut self, raw_device: &ash::Device, maintenance1: &Maintenance1Source) {
        for fb in self.framebuffers.drain(..) {
            // SAFETY: submission referencing `fb` has finished on the GPU.
            unsafe { raw_device.destroy_framebuffer(fb, None) };
        }
        let commands = core::mem::take(&mut self.current_submission_commands);
        let trim_effect = self.pool_trim.step(PoolTrimEvent::Reset { commands });
        self.free.append(&mut self.discarded);
        let has_unused = !self.free.is_empty();

        if has_unused || trim_effect == PoolTrimEffect::RecreatePool {
            let info = vk::CommandPoolCreateInfo::default().queue_family_index(self.family_index).flags(vk::CommandPoolCreateFlags::TRANSIENT);
            // SAFETY: creates a replacement `TRANSIENT` pool on `raw_device`.
            if let Ok(new_pool) = unsafe { raw_device.create_command_pool(&info, None) } {
                self.submitted.clear();
                self.free.clear();
                // SAFETY: all buffers from `self.raw` are idle.
                unsafe { raw_device.destroy_command_pool(self.raw, None) };
                self.raw = new_pool;
                self.pool_trim.step(PoolTrimEvent::Recreated);
                return;
            }
            self.pool_trim.step(PoolTrimEvent::RecreateFailed);
            if has_unused {
                // SAFETY: `self.free` contains idle buffers owned by `self.raw`.
                unsafe { raw_device.free_command_buffers(self.raw, &self.free) };
                self.free.clear();
            }
        }

        self.free.append(&mut self.submitted);
        // SAFETY: all buffers in `self.raw` are idle.
        unsafe { raw_device.reset_command_pool(self.raw, vk::CommandPoolResetFlags::empty()) }.ok();
        match maintenance1 {
            // SAFETY: `VK_KHR_maintenance1` extension loader is live.
            Maintenance1Source::Extension(ext) => unsafe { ext.trim_command_pool(self.raw, vk::CommandPoolTrimFlagsKHR::empty()) },
            // SAFETY: Vulkan 1.1+ promoted `vkTrimCommandPool`.
            Maintenance1Source::Promoted => unsafe { raw_device.trim_command_pool(self.raw, vk::CommandPoolTrimFlags::empty()) },
            Maintenance1Source::None => {}
        }
    }

    pub(crate) fn destroy(mut self, raw_device: &ash::Device) {
        for fb in self.framebuffers.drain(..) {
            // SAFETY: pool is idle or device is shutting down.
            unsafe { raw_device.destroy_framebuffer(fb, None) };
        }
        // SAFETY: destroys pool and frees all its buffers.
        unsafe { raw_device.destroy_command_pool(self.raw, None) };
    }
}

#[derive(Default)]
pub(crate) struct CommandPoolRecycler {
    pools: Mutex<Vec<VulkanCommandPool>>,
}

impl CommandPoolRecycler {
    pub(crate) fn acquire(&self, raw: &ash::Device, family: u32) -> Result<VulkanCommandPool, VulkanError> {
        if let Some(pool) = lock_unpoison(&self.pools).pop() { return Ok(pool); }
        VulkanCommandPool::new(raw, family)
    }

    pub(crate) fn recycle(&self, raw: &ash::Device, m1: &Maintenance1Source, mut pool: VulkanCommandPool) {
        pool.reset_after_completion(raw, m1);
        let overflow = {
            let mut guard = lock_unpoison(&self.pools);
            if guard.len() < MAX_IDLE_COMMAND_POOLS { guard.push(pool); None } else { Some(pool) }
        };
        if let Some(excess) = overflow { excess.destroy(raw); }
    }

    pub(crate) fn destroy_all(&self, raw: &ash::Device) {
        let pools = core::mem::take(&mut *lock_unpoison(&self.pools));
        for pool in pools { pool.destroy(raw); }
    }
}

/// Per-subresource layout transition recorded locally inside an encoder and reconciled at submit
/// time (P1-1).
pub(crate) struct SubresourceTransition {
    pub(crate) texture: VulkanTexture,
    pub(crate) mip: u32,
    pub(crate) layer: u32,
    pub(crate) assumed_initial: ImageAccessState,
    pub(crate) final_state: ImageAccessState,
}

/// Resources touched by a recorded command buffer; kept alive until `submit()` finishes stamping
/// `last_used_serial` (and then dropped outside `submit_lock`, zero `Arc` cycle!).
pub(crate) type DeferredMapEntry = (
    VulkanBuffer,
    crate::types::MapMode,
    core::ops::Range<u64>,
    Box<dyn FnOnce(Result<(), crate::types::BufferAsyncError>) + Send + Sync + 'static>,
);

#[derive(Default)]
pub(crate) struct EncoderUses {
    pub(crate) buffers: Vec<VulkanBuffer>,
    pub(crate) textures: Vec<VulkanTexture>,
    pub(crate) views: Vec<VulkanTextureView>,
    pub(crate) bind_groups: Vec<VulkanBindGroup>,
    pub(crate) render_pipelines: Vec<VulkanRenderPipeline>,
    pub(crate) compute_pipelines: Vec<VulkanComputePipeline>,
    pub(crate) query_sets: Vec<super::query::VulkanQuerySet>,
    pub(crate) query_ops: Vec<super::query::QueryStateOp>,
    pub(crate) upload_slabs: Vec<Arc<UploadSlab>>,
    pub(crate) image_transitions: Vec<SubresourceTransition>,
    pub(crate) touched_images: Vec<vk::Image>,
    pub(crate) deferred_maps: Vec<DeferredMapEntry>,
    pub(crate) work_done: Vec<Box<dyn FnOnce() + Send + Sync + 'static>>,
}

impl EncoderUses {
    pub(crate) fn mark_all_used(&self, serial: u64) {
        for b in &self.buffers { b.inner.mark_used(serial); }
        for t in &self.textures { t.inner.mark_used(serial); }
        for v in &self.views { v.inner.mark_used(serial); }
        for g in &self.bind_groups { g.inner.mark_used(serial); }
        for p in &self.render_pipelines { p.inner.mark_used(serial); }
        for p in &self.compute_pipelines { p.inner.mark_used(serial); }
        for q in &self.query_sets { q.inner.mark_used(serial); }
    }
}

pub struct ColorAttachment<'a> {
    pub view: &'a VulkanTextureView,
    pub resolve_target: Option<&'a VulkanTextureView>,
    pub ops: Operations<Color>,
}

pub struct DepthStencilAttachment<'a> {
    pub view: &'a VulkanTextureView,
    pub depth_ops: Option<Operations<f32>>,
    pub stencil_ops: Option<Operations<u32>>,
}

pub struct RenderPassDesc<'a> {
    pub color_attachments: &'a [ColorAttachment<'a>],
    pub depth_stencil_attachment: Option<DepthStencilAttachment<'a>>,
}

pub struct VulkanCommandBuffer {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::CommandBuffer,
    pub(crate) pool: Option<VulkanCommandPool>,
    pub(crate) uses: EncoderUses,
}

impl VulkanCommandBuffer {
    #[must_use] pub const fn raw(&self) -> vk::CommandBuffer { self.raw }
}

impl Drop for VulkanCommandBuffer {
    fn drop(&mut self) {
        if let Some(mut pool) = self.pool.take() {
            pool.discarded.push(self.raw);
            self.shared.recycle_command_pool(pool);
        }
    }
}

pub struct VulkanCommandEncoder {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pool: Option<VulkanCommandPool>,
    pub(crate) active: vk::CommandBuffer,
    pub(crate) uses: EncoderUses,
    /// Local per-`(tex_ptr, mip, layer)` tracker so abandoned encoders never touch global state (P1-1).
    local_images: HashMap<(usize, u32, u32), (VulkanTexture, ImageAccessState, ImageAccessState)>,
    /// Local per-`query_set` written tracker committed ONLY on successful `Queue::submit` (P1-2).
    local_queries: HashMap<usize, Vec<bool>>,
    /// Subresources written by the active pass that must transition to shader-read layout on pass end.
    pending_post_pass_transitions: Vec<(VulkanTexture, u32, u32, u32, u32)>,
}

impl VulkanCommandEncoder {
    pub(crate) fn new(shared: &Arc<VulkanDeviceShared>) -> Result<Self, VulkanError> {
        let mut pool = shared.command_pools.acquire(&shared.raw, shared.graphics_queue_family)?;
        let active = match pool.allocate_one(&shared.raw) {
            Ok(cb) => cb,
            Err(err) => {
                // P1-10: recycle pool on allocation failure instead of leaking.
                shared.recycle_command_pool(pool);
                return Err(err);
            }
        };
        let begin = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: `active` was freshly allocated/reset from `pool` on `shared.raw`.
        if let Err(err) = unsafe { shared.raw.begin_command_buffer(active, &begin) } {
            pool.discarded.push(active);
            shared.recycle_command_pool(pool);
            return Err(VulkanError::from_vk("vkBeginCommandBuffer", err));
        }
        pool.current_submission_commands = 1;
        Ok(Self {
            shared: Arc::clone(shared),
            pool: Some(pool),
            active,
            uses: EncoderUses::default(),
            local_images: HashMap::new(),
            local_queries: HashMap::new(),
            pending_post_pass_transitions: Vec::new(),
        })
    }

    pub(crate) fn flush_post_pass_transitions(&mut self) {
        let pending = core::mem::take(&mut self.pending_post_pass_transitions);
        for (tex, bm, mc, bl, lc) in pending {
            if let Some(layout) = tex.post_write_shader_layout() {
                self.transition_subresources(&tex, bm, mc, bl, lc, state_for_layout(layout));
            }
        }
    }

    #[must_use] pub const fn raw_handle(&self) -> vk::CommandBuffer { self.active }

    pub(crate) fn record_query_reset(
        &mut self,
        qs: &super::query::VulkanQuerySet,
        range: core::ops::Range<u32>,
    ) {
        let slots = self.local_queries.entry(Arc::as_ptr(&qs.inner).addr()).or_insert_with(|| qs.snapshot_written());
        for i in range.start..range.end {
            if let Some(s) = slots.get_mut(i as usize) { *s = false; }
        }
        self.uses.query_ops.push(super::query::QueryStateOp::Reset { query_set: qs.clone(), range });
    }

    pub(crate) fn record_query_write(&mut self, qs: &super::query::VulkanQuerySet, index: u32) {
        let slots = self.local_queries.entry(Arc::as_ptr(&qs.inner).addr()).or_insert_with(|| qs.snapshot_written());
        if let Some(s) = slots.get_mut(index as usize) { *s = true; }
        self.uses.query_ops.push(super::query::QueryStateOp::Write { query_set: qs.clone(), index });
    }

    pub(crate) fn is_query_range_written(
        &mut self,
        qs: &super::query::VulkanQuerySet,
        range: &core::ops::Range<u32>,
    ) -> bool {
        let slots = self.local_queries.entry(Arc::as_ptr(&qs.inner).addr()).or_insert_with(|| qs.snapshot_written());
        (range.start..range.end).all(|i| slots.get(i as usize).copied().unwrap_or(false))
    }

    #[inline]
    pub(crate) fn record_cmd(&mut self, count: u32) {
        if let Some(pool) = self.pool.as_mut() { pool.current_submission_commands = pool.current_submission_commands.saturating_add(count); }
    }

    pub fn copy_buffer_to_buffer(
        &mut self, src: &VulkanBuffer, src_offset: u64, dst: &VulkanBuffer, dst_offset: u64, size: u64,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &src.inner.shared)?;
        check_same_device(&self.shared, &dst.inner.shared)?;
        validate_buffer_span(src.size(), src_offset, size)?;
        validate_buffer_span(dst.size(), dst_offset, size)?;
        if size == 0 { return Ok(()); }
        let region = vk::BufferCopy { src_offset, dst_offset, size };
        // SAFETY: `self.active` is recording; `src` and `dst` are bounds-checked and retained.
        unsafe { self.shared.raw.cmd_copy_buffer(self.active, src.raw(), dst.raw(), &[region]) };
        self.emit_transfer_write_barrier();
        self.uses.buffers.push(src.clone());
        self.uses.buffers.push(dst.clone());
        self.record_cmd(2);
        Ok(())
    }

    /// Copies bytes from an owned `UploadRef` (retaining its `Arc<UploadSlab>`, P0-1, P0-3).
    pub fn copy_upload_to_buffer(
        &mut self, src: &UploadRef, dst: &VulkanBuffer, dst_offset: u64, size: u64,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &dst.inner.shared)?;
        if size > src.size { return Err(VulkanError::InvalidArgument("upload copy exceeds UploadRef size")); }
        validate_buffer_span(dst.size(), dst_offset, size)?;
        if size == 0 { return Ok(()); }
        let region = vk::BufferCopy { src_offset: src.offset, dst_offset, size };
        // SAFETY: `src.slab` is retained in `self.uses.upload_slabs` and pinned on submit.
        unsafe { self.shared.raw.cmd_copy_buffer(self.active, src.buffer, dst.raw(), &[region]) };
        self.emit_transfer_write_barrier();
        self.uses.upload_slabs.push(Arc::clone(&src.slab));
        self.uses.buffers.push(dst.clone());
        self.record_cmd(2);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_buffer_to_texture(
        &mut self, src: &VulkanBuffer, src_offset: u64, bytes_per_row: u32, rows_per_image: u32,
        dst: &VulkanTexture, mip_level: u32, origin: Origin3d, extent: Extent3d,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &src.inner.shared)?;
        check_same_device(&self.shared, &dst.inner.shared)?;
        let region = build_buf_img_copy(src.size(), src_offset, bytes_per_row, rows_per_image, dst, mip_level, origin, extent)?;
        self.transition_subresources(dst, mip_level, 1, region.image_subresource.base_array_layer, region.image_subresource.layer_count, state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL));
        // SAFETY: `dst` subresources transitioned to `TRANSFER_DST_OPTIMAL`; both retained.
        unsafe { self.shared.raw.cmd_copy_buffer_to_image(self.active, src.raw(), dst.raw(), vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region]) };
        if let Some(layout) = dst.post_write_shader_layout() { self.transition_subresources(dst, mip_level, 1, region.image_subresource.base_array_layer, region.image_subresource.layer_count, state_for_layout(layout)); }
        self.uses.buffers.push(src.clone());
        self.uses.textures.push(dst.clone());
        self.record_cmd(1);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_upload_to_texture(
        &mut self, src: &UploadRef, bytes_per_row: u32, rows_per_image: u32,
        dst: &VulkanTexture, mip_level: u32, origin: Origin3d, extent: Extent3d,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &dst.inner.shared)?;
        let region = build_buf_img_copy(src.offset + src.size, src.offset, bytes_per_row, rows_per_image, dst, mip_level, origin, extent)?;
        self.transition_subresources(dst, mip_level, 1, region.image_subresource.base_array_layer, region.image_subresource.layer_count, state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL));
        // SAFETY: `src.slab` is retained and pinned until submit completion; `dst` transitioned.
        unsafe { self.shared.raw.cmd_copy_buffer_to_image(self.active, src.buffer, dst.raw(), vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region]) };
        if let Some(layout) = dst.post_write_shader_layout() { self.transition_subresources(dst, mip_level, 1, region.image_subresource.base_array_layer, region.image_subresource.layer_count, state_for_layout(layout)); }
        self.uses.upload_slabs.push(Arc::clone(&src.slab));
        self.uses.textures.push(dst.clone());
        self.record_cmd(1);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_texture_to_buffer(
        &mut self, src: &VulkanTexture, mip_level: u32, origin: Origin3d, dst: &VulkanBuffer,
        dst_offset: u64, bytes_per_row: u32, rows_per_image: u32, extent: Extent3d,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &src.inner.shared)?;
        check_same_device(&self.shared, &dst.inner.shared)?;
        let region = build_buf_img_copy(dst.size(), dst_offset, bytes_per_row, rows_per_image, src, mip_level, origin, extent)?;
        self.transition_subresources(src, mip_level, 1, region.image_subresource.base_array_layer, region.image_subresource.layer_count, state_for_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL));
        // SAFETY: `src` transitioned to `TRANSFER_SRC_OPTIMAL`; both retained.
        unsafe { self.shared.raw.cmd_copy_image_to_buffer(self.active, src.raw(), vk::ImageLayout::TRANSFER_SRC_OPTIMAL, dst.raw(), &[region]) };
        self.emit_transfer_write_barrier();
        self.uses.textures.push(src.clone());
        self.uses.buffers.push(dst.clone());
        self.record_cmd(2);
        Ok(())
    }

    /// Transitions all subresources of `texture` to `new_layout` locally (reconciled at submit).
    pub fn transition_texture(&mut self, texture: &VulkanTexture, new_layout: vk::ImageLayout) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &texture.inner.shared)?;
        self.transition_subresources(
            texture, 0, texture.mip_level_count(), 0, texture.array_layer_count(), state_for_layout(new_layout),
        );
        Ok(())
    }

    /// Transitions an acquired swapchain image to `COLOR_ATTACHMENT_OPTIMAL` for rendering (P1-3).
    pub fn transition_surface_for_render(&mut self, target: &VulkanSurfaceTexture) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &target.generation.device)?;
        self.uses.touched_images.push(target.raw_image());
        if target.record_layout_barrier(&self.shared.raw, self.active, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL) { self.record_cmd(1); }
        Ok(())
    }

    pub fn transition_surface_for_present(&mut self, target: &VulkanSurfaceTexture) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &target.generation.device)?;
        if target.record_layout_barrier(&self.shared.raw, self.active, vk::ImageLayout::PRESENT_SRC_KHR) {
            self.record_cmd(1);
        }
        Ok(())
    }

    pub(crate) fn transition_subresources(
        &mut self, tex: &VulkanTexture, base_mip: u32, mip_count: u32, base_layer: u32, layer_count: u32, target: ImageAccessState,
    ) {
        let tex_key = Arc::as_ptr(&tex.inner).addr();
        let aspect = super::texture_aspect_flags(tex.format(), TextureAspect::All);
        for mip in base_mip..base_mip.saturating_add(mip_count) {
            for layer in base_layer..base_layer.saturating_add(layer_count) {
                let entry = self.local_images.entry((tex_key, mip, layer)).or_insert_with(|| {
                    let snap = tex.inner.snapshot_subresource(mip, layer);
                    (tex.clone(), snap, snap)
                });
                let prev = entry.2;
                // P1-2: emit barrier whenever layout changes OR prior access included a write!
                if prev.layout == target.layout && !prev.has_write_access() {
                    entry.2 = target;
                    continue;
                }
                let barrier = vk::ImageMemoryBarrier::default().src_access_mask(prev.access).dst_access_mask(target.access).old_layout(prev.layout).new_layout(target.layout).src_queue_family_index(vk::QUEUE_FAMILY_IGNORED).dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED).image(tex.raw()).subresource_range(vk::ImageSubresourceRange { aspect_mask: aspect, base_mip_level: mip, level_count: 1, base_array_layer: layer, layer_count: 1 });
                // SAFETY: `self.active` is recording and `tex` is retained in `self.uses`.
                unsafe { self.shared.raw.cmd_pipeline_barrier(self.active, prev.stage, target.stage, vk::DependencyFlags::empty(), &[], &[], &[barrier]) };
                entry.2 = target;
                self.record_cmd(1);
            }
        }
        self.uses.touched_images.push(tex.raw());
        self.uses.textures.push(tex.clone());
    }

    pub(crate) fn emit_transfer_write_barrier(&mut self) {
        let mb = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::TRANSFER_WRITE).dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE | vk::AccessFlags::HOST_READ);
        // SAFETY: global execution + memory barrier on recording `self.active`.
        unsafe { self.shared.raw.cmd_pipeline_barrier(self.active, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::ALL_COMMANDS | vk::PipelineStageFlags::HOST, vk::DependencyFlags::empty(), &[mb], &[], &[]) };
    }

    pub(crate) fn emit_compute_write_barrier(&mut self) {
        let mb = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::SHADER_WRITE).dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::INDIRECT_COMMAND_READ | vk::AccessFlags::TRANSFER_READ | vk::AccessFlags::TRANSFER_WRITE | vk::AccessFlags::HOST_READ);
        let dst_stages = vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::VERTEX_SHADER | vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::DRAW_INDIRECT | vk::PipelineStageFlags::TRANSFER | vk::PipelineStageFlags::HOST;
        // SAFETY: global compute write->read/write/indirect barrier on recording `self.active`.
        unsafe { self.shared.raw.cmd_pipeline_barrier(self.active, vk::PipelineStageFlags::COMPUTE_SHADER, dst_stages, vk::DependencyFlags::empty(), &[mb], &[], &[]) };
    }

    /// Raw `vkCmdPipelineBarrier` escape hatch for external dmabuf / `AHardwareBuffer` transfers.
    ///
    /// # Safety
    ///
    /// All handles referenced in `buffer_barriers` and `image_barriers` must belong to this
    /// device and remain alive until the enclosing command buffer completes on the GPU (P0-3).
    pub unsafe fn pipeline_barrier_raw(
        &mut self,
        src_stage: vk::PipelineStageFlags,
        dst_stage: vk::PipelineStageFlags,
        memory_barriers: &[vk::MemoryBarrier<'_>],
        buffer_barriers: &[vk::BufferMemoryBarrier<'_>],
        image_barriers: &[vk::ImageMemoryBarrier<'_>],
    ) {
        // SAFETY: caller guarantees handle validity and lifetime through submission completion.
        unsafe {
            self.shared.raw.cmd_pipeline_barrier(
                self.active, src_stage, dst_stage, vk::DependencyFlags::empty(),
                memory_barriers, buffer_barriers, image_barriers,
            );
        }
        self.record_cmd(1);
    }

    pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDesc<'_>) -> Result<VulkanRenderPass<'a>, VulkanError> {
        let mut color_keys = Vec::with_capacity(desc.color_attachments.len());
        let mut fb_views = Vec::with_capacity(desc.color_attachments.len() + 1);
        let mut clears = Vec::with_capacity(desc.color_attachments.len() + 1);
        let mut expected_extent: Option<(u32, u32)> = None;
        let mut check_extent = |ext: Extent3d| -> Result<(), VulkanError> {
            let pair = (ext.width, ext.height);
            if pair.0 == 0 || pair.1 == 0 { return Err(VulkanError::InvalidArgument("render pass attachment has zero extent")); }
            if let Some(prev) = expected_extent {
                // P2-2: require all render-pass attachments to have matching extents.
                if prev != pair { return Err(VulkanError::InvalidArgument("mismatched render pass attachment extents")); }
            } else {
                expected_extent = Some(pair);
            }
            Ok(())
        };

        for att in desc.color_attachments {
            check_same_device(&self.shared, &att.view.inner.shared)?;
            check_extent(att.view.extent())?;
            if let Some(tex) = att.view.texture() {
                let (bm, mc, bl, lc) = (att.view.inner.base_mip_level, att.view.inner.mip_level_count, att.view.inner.base_array_layer, att.view.inner.array_layer_count);
                self.transition_subresources(&tex, bm, mc, bl, lc, state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL));
                if tex.post_write_shader_layout().is_some() { self.pending_post_pass_transitions.push((tex, bm, mc, bl, lc)); }
            }
            color_keys.push(ColorAttachmentKey {
                format: att.view.format(), samples: att.view.sample_count(),
                load_op: load_op_code(&att.ops.load), store_op: store_op_code(att.ops.store),
                has_resolve: att.resolve_target.is_some(),
                initial_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            });
            fb_views.push(att.view.raw());
            self.uses.views.push(att.view.clone());
            let c = match att.ops.load { LoadOp::Clear(color) => color, _ => Color::TRANSPARENT };
            clears.push(vk::ClearValue { color: vk::ClearColorValue { float32: [c.r as f32, c.g as f32, c.b as f32, c.a as f32] } });
            if let Some(res) = att.resolve_target {
                check_same_device(&self.shared, &res.inner.shared)?;
                check_extent(res.extent())?;
                if let Some(tex) = res.texture() {
                    let (bm, mc, bl, lc) = (res.inner.base_mip_level, res.inner.mip_level_count, res.inner.base_array_layer, res.inner.array_layer_count);
                    self.transition_subresources(&tex, bm, mc, bl, lc, state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL));
                    if tex.post_write_shader_layout().is_some() { self.pending_post_pass_transitions.push((tex, bm, mc, bl, lc)); }
                }
                fb_views.push(res.raw());
                self.uses.views.push(res.clone());
                clears.push(vk::ClearValue::default());
            }
        }

        let ds_key = if let Some(ref ds) = desc.depth_stencil_attachment {
            check_same_device(&self.shared, &ds.view.inner.shared)?;
            check_extent(ds.view.extent())?;
            if let Some(tex) = ds.view.texture() {
                let (bm, mc, bl, lc) = (ds.view.inner.base_mip_level, ds.view.inner.mip_level_count, ds.view.inner.base_array_layer, ds.view.inner.array_layer_count);
                self.transition_subresources(&tex, bm, mc, bl, lc, state_for_layout(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL));
                if tex.post_write_shader_layout().is_some() { self.pending_post_pass_transitions.push((tex, bm, mc, bl, lc)); }
            }
            fb_views.push(ds.view.raw());
            self.uses.views.push(ds.view.clone());
            let depth = match ds.depth_ops.as_ref().map(|o| o.load) { Some(LoadOp::Clear(v)) => v, _ => 1.0 };
            let stencil = match ds.stencil_ops.as_ref().map(|o| o.load) { Some(LoadOp::Clear(v)) => v, _ => 0 };
            clears.push(vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth, stencil } });
            Some(DepthStencilAttachmentKey {
                format: ds.view.format(), samples: ds.view.sample_count(),
                depth_load: ds.depth_ops.as_ref().map_or(2, |o| load_op_code(&o.load)),
                depth_store: ds.depth_ops.as_ref().map_or(1, |o| store_op_code(o.store)),
                stencil_load: ds.stencil_ops.as_ref().map_or(2, |o| load_op_code(&o.load)),
                stencil_store: ds.stencil_ops.as_ref().map_or(1, |o| store_op_code(o.store)),
            })
        } else {
            None
        };

        let (width, height) = expected_extent
            .ok_or(VulkanError::InvalidArgument("render pass requires at least one attachment"))?;
        let render_pass = get_or_create_render_pass(&self.shared, &RenderPassKey { color_attachments: color_keys, depth_stencil: ds_key })?;
        let fb_info = vk::FramebufferCreateInfo::default().render_pass(render_pass).attachments(&fb_views).width(width).height(height).layers(1);
        // SAFETY: `render_pass` and `fb_views` are verified on `self.shared.raw`.
        let framebuffer = unsafe { self.shared.raw.create_framebuffer(&fb_info, None) }
            .map_err(|e| VulkanError::from_vk("vkCreateFramebuffer", e))?;
        if let Some(pool) = self.pool.as_mut() { pool.framebuffers.push(framebuffer); }

        let begin = vk::RenderPassBeginInfo::default().render_pass(render_pass).framebuffer(framebuffer).render_area(vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width, height } }).clear_values(&clears);
        // SAFETY: `self.active` is recording outside a render pass; `framebuffer` outlives submit.
        unsafe {
            self.shared.raw.cmd_begin_render_pass(self.active, &begin, vk::SubpassContents::INLINE);
            let vp = vk::Viewport { x: 0.0, y: 0.0, width: width as f32, height: height as f32, min_depth: 0.0, max_depth: 1.0 };
            let sc = vk::Rect2D { offset: vk::Offset2D::default(), extent: vk::Extent2D { width, height } };
            self.shared.raw.cmd_set_viewport(self.active, 0, &[vp]);
            self.shared.raw.cmd_set_scissor(self.active, 0, &[sc]);
        }
        self.record_cmd(3);
        Ok(VulkanRenderPass {
            encoder: self, current_layout: vk::PipelineLayout::null(),
            push_constant_stages: vk::ShaderStageFlags::empty(), push_constant_size: 0,
            occlusion_query_set: None, active_occlusion_query: None, end_timestamp: None,
        })
    }

    #[must_use]
    pub fn begin_compute_pass(&mut self) -> VulkanComputePass<'_> {
        VulkanComputePass {
            encoder: self, current_layout: vk::PipelineLayout::null(),
            push_constant_stages: vk::ShaderStageFlags::empty(), push_constant_size: 0,
            end_timestamp: None,
        }
    }

    pub fn finish(mut self) -> Result<VulkanCommandBuffer, VulkanError> {
        // SAFETY: `self.active` is in recording state.
        unsafe { self.shared.raw.end_command_buffer(self.active) }.map_err(|e| VulkanError::from_vk("vkEndCommandBuffer", e))?;
        let mut pool = self.pool.take();
        if let Some(p) = pool.as_mut() { p.submitted.push(self.active); }
        let mut uses = core::mem::take(&mut self.uses);
        for ((_, mip, layer), (texture, assumed_initial, final_state)) in self.local_images.drain() {
            uses.image_transitions.push(SubresourceTransition { texture, mip, layer, assumed_initial, final_state });
        }
        Ok(VulkanCommandBuffer { shared: Arc::clone(&self.shared), raw: self.active, pool, uses })
    }
}

impl Drop for VulkanCommandEncoder {
    fn drop(&mut self) {
        if let Some(mut pool) = self.pool.take() {
            // SAFETY: close abandoned buffer cleanly before discarding; global layouts stay untouched (P1-1).
            unsafe { self.shared.raw.end_command_buffer(self.active) }.ok();
            pool.discarded.push(self.active);
            self.shared.recycle_command_pool(pool);
        }
    }
}

pub struct VulkanRenderPass<'a> {
    pub(crate) encoder: &'a mut VulkanCommandEncoder,
    pub(crate) current_layout: vk::PipelineLayout,
    pub(crate) push_constant_stages: vk::ShaderStageFlags,
    pub(crate) push_constant_size: u32,
    pub(crate) occlusion_query_set: Option<super::query::VulkanQuerySet>,
    pub(crate) active_occlusion_query: Option<u32>,
    pub(crate) end_timestamp: Option<(super::query::VulkanQuerySet, u32)>,
}

impl VulkanRenderPass<'_> {
    pub fn set_pipeline(&mut self, pipeline: &VulkanRenderPipeline) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &pipeline.inner.shared)?;
        self.current_layout = pipeline.layout().raw();
        self.push_constant_stages = pipeline.layout().push_constant_stages();
        self.push_constant_size = pipeline.layout().push_constant_size();
        // SAFETY: `self.encoder.active` is inside an active render pass.
        unsafe { self.encoder.shared.raw.cmd_bind_pipeline(self.encoder.active, vk::PipelineBindPoint::GRAPHICS, pipeline.raw()) };
        self.encoder.uses.render_pipelines.push(pipeline.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_bind_group(&mut self, index: u32, group: &VulkanBindGroup, dynamic_offsets: &[u32]) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &group.inner.shared)?;
        if self.current_layout == vk::PipelineLayout::null() { return Err(VulkanError::InvalidArgument("pipeline must be bound before set_bind_group")); }
        // SAFETY: `self.current_layout` and `group.raw()` belong to the same device.
        unsafe {
            self.encoder.shared.raw.cmd_bind_descriptor_sets(
                self.encoder.active, vk::PipelineBindPoint::GRAPHICS, self.current_layout,
                index, &[group.raw()], dynamic_offsets,
            );
        }
        for (view, req_layout) in &group.inner.bound_view_layouts {
            if let Some(tex) = view.texture() {
                let (key, req) = (Arc::as_ptr(&tex.inner).addr(), state_for_layout(*req_layout));
                for mip in view.inner.base_mip_level..view.inner.base_mip_level.saturating_add(view.inner.mip_level_count) {
                    for layer in view.inner.base_array_layer..view.inner.base_array_layer.saturating_add(view.inner.array_layer_count) {
                        self.encoder.local_images.entry((key, mip, layer)).or_insert_with(|| (tex.clone(), req, req));
                    }
                }
            }
        }
        self.encoder.uses.bind_groups.push(group.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer: &VulkanBuffer, offset: u64) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        if offset > buffer.size() { return Err(VulkanError::InvalidArgument("vertex buffer offset out of bounds")); }
        // SAFETY: `buffer` is verified on the same device and retained.
        unsafe { self.encoder.shared.raw.cmd_bind_vertex_buffers(self.encoder.active, slot, &[buffer.raw()], &[offset]) };
        self.encoder.uses.buffers.push(buffer.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_index_buffer(&mut self, buffer: &VulkanBuffer, offset: u64, format: IndexFormat) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        if offset > buffer.size() { return Err(VulkanError::InvalidArgument("index buffer offset out of bounds")); }
        // SAFETY: `buffer` is verified on the same device and retained.
        unsafe {
            self.encoder.shared.raw.cmd_bind_index_buffer(
                self.encoder.active, buffer.raw(), offset, super::index_format_to_vk(format),
            );
        }
        self.encoder.uses.buffers.push(buffer.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_viewport(&mut self, x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32) {
        let vp = vk::Viewport { x, y, width, height, min_depth, max_depth };
        // SAFETY: `VIEWPORT` is enabled in dynamic states.
        unsafe { self.encoder.shared.raw.cmd_set_viewport(self.encoder.active, 0, &[vp]) };
        self.encoder.record_cmd(1);
    }

    pub fn set_scissor_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        let sc = vk::Rect2D { offset: vk::Offset2D { x: x as i32, y: y as i32 }, extent: vk::Extent2D { width, height } };
        // SAFETY: `SCISSOR` is enabled in dynamic states.
        unsafe { self.encoder.shared.raw.cmd_set_scissor(self.encoder.active, 0, &[sc]) };
        self.encoder.record_cmd(1);
    }

    pub fn set_blend_constant(&mut self, c: Color) {
        let vals = [c.r as f32, c.g as f32, c.b as f32, c.a as f32];
        // SAFETY: `BLEND_CONSTANTS` is enabled in dynamic states.
        unsafe { self.encoder.shared.raw.cmd_set_blend_constants(self.encoder.active, &vals) };
        self.encoder.record_cmd(1);
    }

    pub fn set_stencil_reference(&mut self, reference: u32) {
        // SAFETY: `STENCIL_REFERENCE` is enabled in dynamic states.
        unsafe { self.encoder.shared.raw.cmd_set_stencil_reference(self.encoder.active, vk::StencilFaceFlags::FRONT_AND_BACK, reference) };
        self.encoder.record_cmd(1);
    }

    pub fn draw(&mut self, vertices: u32, instances: u32, first_vertex: u32, first_instance: u32) {
        // SAFETY: caller bound a compatible graphics pipeline inside this render pass.
        unsafe { self.encoder.shared.raw.cmd_draw(self.encoder.active, vertices, instances, first_vertex, first_instance) };
        self.encoder.record_cmd(1);
    }

    pub fn draw_indexed(&mut self, indices: u32, instances: u32, first_index: u32, vertex_offset: i32, first_instance: u32) {
        // SAFETY: caller bound a compatible graphics pipeline and index buffer.
        unsafe { self.encoder.shared.raw.cmd_draw_indexed(self.encoder.active, indices, instances, first_index, vertex_offset, first_instance) };
        self.encoder.record_cmd(1);
    }
}

impl Drop for VulkanRenderPass<'_> {
    fn drop(&mut self) {
        // SAFETY: closes the render pass begun by `begin_render_pass`.
        unsafe { self.encoder.shared.raw.cmd_end_render_pass(self.encoder.active) };
        self.encoder.record_cmd(1);
        self.encoder.flush_post_pass_transitions();
        if let Some((qs, idx)) = self.end_timestamp.take() { self.encoder.write_timestamp(&qs, idx).ok(); }
    }
}

pub struct VulkanComputePass<'a> {
    pub(crate) encoder: &'a mut VulkanCommandEncoder,
    pub(crate) current_layout: vk::PipelineLayout,
    pub(crate) push_constant_stages: vk::ShaderStageFlags,
    pub(crate) push_constant_size: u32,
    pub(crate) end_timestamp: Option<(super::query::VulkanQuerySet, u32)>,
}

impl Drop for VulkanComputePass<'_> {
    fn drop(&mut self) {
        self.encoder.flush_post_pass_transitions();
        if let Some((qs, idx)) = self.end_timestamp.take() { self.encoder.write_timestamp(&qs, idx).ok(); }
    }
}

impl VulkanComputePass<'_> {
    pub fn set_pipeline(&mut self, pipeline: &VulkanComputePipeline) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &pipeline.inner.shared)?;
        self.current_layout = pipeline.layout().raw();
        self.push_constant_stages = pipeline.layout().push_constant_stages();
        self.push_constant_size = pipeline.layout().push_constant_size();
        // SAFETY: `self.encoder.active` is recording outside any render pass.
        unsafe { self.encoder.shared.raw.cmd_bind_pipeline(self.encoder.active, vk::PipelineBindPoint::COMPUTE, pipeline.raw()) };
        self.encoder.uses.compute_pipelines.push(pipeline.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_bind_group(&mut self, index: u32, group: &VulkanBindGroup, dynamic_offsets: &[u32]) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &group.inner.shared)?;
        if self.current_layout == vk::PipelineLayout::null() { return Err(VulkanError::InvalidArgument("compute pipeline must be bound before set_bind_group")); }
        for (view, req_layout) in &group.inner.bound_view_layouts {
            if let Some(tex) = view.texture() {
                let (bm, mc, bl, lc) = (view.inner.base_mip_level, view.inner.mip_level_count, view.inner.base_array_layer, view.inner.array_layer_count);
                self.encoder.transition_subresources(&tex, bm, mc, bl, lc, state_for_layout(*req_layout));
                if *req_layout == vk::ImageLayout::GENERAL && tex.usage().contains(crate::types::TextureUsages::TEXTURE_BINDING) {
                    self.encoder.pending_post_pass_transitions.push((tex, bm, mc, bl, lc));
                }
            }
        }
        // SAFETY: `self.current_layout` and `group.raw()` belong to the same device.
        unsafe {
            self.encoder.shared.raw.cmd_bind_descriptor_sets(
                self.encoder.active, vk::PipelineBindPoint::COMPUTE, self.current_layout,
                index, &[group.raw()], dynamic_offsets,
            );
        }
        self.encoder.uses.bind_groups.push(group.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        // SAFETY: caller bound a compute pipeline on `self.encoder.active`.
        unsafe { self.encoder.shared.raw.cmd_dispatch(self.encoder.active, x, y, z) };
        // P1-2: automatic compute write -> compute/graphics/transfer/host barrier.
        self.encoder.emit_compute_write_barrier();
        self.encoder.record_cmd(2);
    }
}
