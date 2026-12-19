//! Direct Vulkan command pool recycling (`PoolTrimState`), local per-subresource image layout
//! tracking reconciled at submit time (P1-1), complete execution/memory barriers (P1-2), owned
//! copy/barrier retention (P0-3), frame-bound swapchain transitions (P1-3), compressed texel
//! pitch & copy bounds validation (P1-8), and attachment extent validation (P2-2).

use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex};

use rune_alloc::{SmallBuf, SmallVec};

use super::vk_ffi as vk;
use super::{VulkanError, check_same_device, copy_check::{BufferSpan, CopyTextureMeta, PendingTransferBatch, build_buf_img_copy_checked}, lock_unpoison, query::validate, state_for_layout, validate_buffer_span};
use super::buffer::{UploadRef, VulkanBuffer};
use super::descriptors::{VulkanBindGroup, VulkanTextureView};
use super::device::{ImageAccessState, VulkanDeviceShared, VulkanTexture};
use super::pipeline::{ColorAttachmentKey, DepthStencilAttachmentKey, PoolTrimEffect, PoolTrimEvent, PoolTrimState,
    RenderPassKey, VulkanComputePipeline, VulkanRenderPipeline, get_or_create_render_pass, load_op_code, store_op_code};
use super::swapchain::VulkanSurfaceTexture;
use crate::types::{BufferUsages, Color, Extent3d, IndexFormat, LoadOp, Operations, Origin3d, TextureAspect, TextureUsages};

#[path = "scratch.rs"]
pub(crate) mod scratch;
pub(crate) use self::scratch::SubresourceTransition;
use self::scratch::{EncoderUses, LocalImagesMap, LocalQueriesMap, LocalTransientMap, PostPassTransition, VulkanEncoderScratch};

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
    pub(crate) fn new(raw_device: &vk::Device, family_index: u32) -> Result<Self, VulkanError> {
        let info = vk::CommandPoolCreateInfo { queue_family_index: family_index, flags: vk::CommandPoolCreateFlags::TRANSIENT, ..Default::default() };
        // SAFETY: `family_index` is the validated graphics queue family on `raw_device`.
        let raw = unsafe { raw_device.create_command_pool(&info) }.map_err(|e| VulkanError::from_vk("vkCreateCommandPool", e))?;
        Ok(Self { raw, family_index, free: Vec::new(), discarded: Vec::new(), submitted: Vec::new(), framebuffers: Vec::new(), pool_trim: PoolTrimState::Calm, current_submission_commands: 0 })
    }

    pub(crate) fn allocate_one(&mut self, raw_device: &vk::Device) -> Result<vk::CommandBuffer, VulkanError> {
        if let Some(buf) = self.free.pop() { return Ok(buf); }
        let info = vk::CommandBufferAllocateInfo { command_pool: self.raw, level: vk::CommandBufferLevel::PRIMARY, command_buffer_count: 1, ..Default::default() };
        let mut cbs = [vk::CommandBuffer::null(); 1];
        // SAFETY: `self.raw` is a live `VkCommandPool` on `raw_device` and `cbs.len() == info.command_buffer_count`.
        unsafe { raw_device.allocate_command_buffers_into(&info, &mut cbs) }
            .map_err(|e| VulkanError::from_vk("vkAllocateCommandBuffers", e))?;
        Ok(cbs[0])
    }

    pub(crate) fn reset_after_completion(&mut self, raw_device: &vk::Device) {
        self.reset_after_completion_with(
            // SAFETY: submission referencing `fb` has finished on the GPU.
            |fb| unsafe { raw_device.destroy_framebuffer(fb) },
            // SAFETY: creates a replacement `TRANSIENT` pool on `raw_device`.
            |info| unsafe { raw_device.create_command_pool(info) },
            // SAFETY: all buffers from `pool` are idle.
            |pool| unsafe { raw_device.destroy_command_pool(pool) },
            // SAFETY: `bufs` contains idle buffers owned by `pool`.
            |pool, bufs| unsafe { raw_device.free_command_buffers(pool, bufs) },
            // SAFETY: all buffers in `pool` are idle.
            |pool| unsafe { raw_device.reset_command_pool(pool, vk::CommandPoolResetFlags::empty()) },
            // SAFETY: `trim_command_pool` is a no-op if neither Vulkan 1.1 nor `VK_KHR_maintenance1` is present.
            |pool| unsafe { raw_device.trim_command_pool(pool, vk::CommandPoolTrimFlags::empty()) },
        );
    }

    pub(crate) fn reset_after_completion_with(
        &mut self,
        mut destroy_fb: impl FnMut(vk::Framebuffer),
        create_pool: impl FnOnce(&vk::CommandPoolCreateInfo) -> vk::VkResult<vk::CommandPool>,
        destroy_pool: impl FnOnce(vk::CommandPool),
        free_bufs: impl FnOnce(vk::CommandPool, &[vk::CommandBuffer]),
        reset_pool: impl FnOnce(vk::CommandPool) -> vk::VkResult<()>,
        trim_pool: impl FnOnce(vk::CommandPool),
    ) {
        for fb in self.framebuffers.drain(..) { destroy_fb(fb); }
        let commands = core::mem::take(&mut self.current_submission_commands);
        let trim_effect = self.pool_trim.step(PoolTrimEvent::Reset { commands });
        self.free.append(&mut self.discarded);
        let has_unused = !self.free.is_empty();
        let should_reclaim = has_unused || trim_effect == PoolTrimEffect::RecreatePool;

        if should_reclaim {
            let info = vk::CommandPoolCreateInfo { queue_family_index: self.family_index, flags: vk::CommandPoolCreateFlags::TRANSIENT, ..Default::default() };
            if let Ok(new_pool) = create_pool(&info) {
                self.submitted.clear();
                self.free.clear();
                destroy_pool(self.raw);
                self.raw = new_pool;
                self.pool_trim.step(PoolTrimEvent::Recreated);
                return;
            }
            self.pool_trim.step(PoolTrimEvent::RecreateFailed);
            if has_unused {
                free_bufs(self.raw, &self.free);
                self.free.clear();
            }
        }

        self.free.append(&mut self.submitted);
        reset_pool(self.raw).ok();
        if should_reclaim { trim_pool(self.raw); }
    }

    pub(crate) fn destroy(mut self, raw_device: &vk::Device) {
        for fb in self.framebuffers.drain(..) {
            // SAFETY: pool is idle or device is shutting down.
            unsafe { raw_device.destroy_framebuffer(fb) };
        }
        // SAFETY: destroys pool and frees all its buffers.
        unsafe { raw_device.destroy_command_pool(self.raw) };
    }
}

#[derive(Default)]
pub(crate) struct CommandPoolRecycler {
    pools: Mutex<Vec<VulkanCommandPool>>,
}

impl CommandPoolRecycler {
    pub(crate) fn acquire(&self, raw: &vk::Device, family: u32) -> Result<VulkanCommandPool, VulkanError> {
        if let Some(pool) = lock_unpoison(&self.pools).pop() { return Ok(pool); }
        VulkanCommandPool::new(raw, family)
    }

    pub(crate) fn recycle(&self, raw: &vk::Device, mut pool: VulkanCommandPool) {
        pool.reset_after_completion(raw);
        let overflow = {
            let mut guard = lock_unpoison(&self.pools);
            if guard.len() < MAX_IDLE_COMMAND_POOLS { guard.push(pool); None } else { Some(pool) }
        };
        if let Some(excess) = overflow { excess.destroy(raw); }
    }

    pub(crate) fn destroy_all(&self, raw: &vk::Device) {
        let pools = core::mem::take(&mut *lock_unpoison(&self.pools));
        for pool in pools { pool.destroy(raw); }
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
    pub color_attachments: &'a [Option<ColorAttachment<'a>>],
    pub depth_stencil_attachment: Option<DepthStencilAttachment<'a>>,
}

pub struct VulkanCommandBuffer {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::CommandBuffer,
    pub(crate) pool: Option<VulkanCommandPool>,
    pub(crate) uses: EncoderUses,
    pub(crate) scratch: Option<Box<VulkanEncoderScratch>>,
}

impl VulkanCommandBuffer {
    #[must_use] pub const fn raw(&self) -> vk::CommandBuffer { self.raw }

    fn recycle_scratch(&mut self) {
        if let Some(mut scratch) = self.scratch.take() {
            scratch.uses = core::mem::take(&mut self.uses);
            self.shared.encoder_scratch.release(scratch);
        }
    }
}

impl Drop for VulkanCommandBuffer {
    fn drop(&mut self) {
        if let Some(mut pool) = self.pool.take() {
            pool.discarded.push(self.raw);
            self.shared.recycle_command_pool(pool);
        }
        self.recycle_scratch();
    }
}

pub struct VulkanCommandEncoder {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) pool: Option<VulkanCommandPool>,
    pub(crate) active: vk::CommandBuffer,
    pub(crate) recording: bool,
    pub(crate) uses: EncoderUses,
    /// Local per-`(tex_ptr, mip, layer)` tracker so abandoned encoders never touch global state (P1-1).
    pub(crate) local_images: LocalImagesMap,
    /// Local per-`(tex_ptr, mip, layer)` `(required_on_entry, current_valid)` aspects for transient attachments.
    pub(crate) local_transient: LocalTransientMap,
    /// Local per-`query_set` written tracker committed ONLY on successful `Queue::submit` (P1-2).
    local_queries: LocalQueriesMap,
    /// Subresources written by the active pass that must transition to shader-read layout on pass end.
    pub(crate) pending_post_pass_transitions: Vec<PostPassTransition>,
    /// Pooled scratch box shell (also holding `flush_scratch`) handed off on `finish()` or recycled on `Drop`.
    scratch: Option<Box<VulkanEncoderScratch>>,
    /// Per-pass staged and hardware-bound descriptor set state (reset on pass begin & end).
    pub(crate) pass_binds: super::pass_state::VkPassBindState,
    /// Active render pass attachment extent `(width, height)` (cleared on pass end / `finish()`).
    pub(crate) active_render_extent: Option<(u32, u32)>,
    /// Deferred barrier tracker for consecutive independent buffer-to-buffer copies.
    pub(crate) pending_transfer: PendingTransferBatch,
    #[cfg(test)]
    pub(crate) transfer_write_barriers: u32,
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
        let begin = vk::CommandBufferBeginInfo { flags: vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT, ..Default::default() };
        // SAFETY: `active` was freshly allocated/reset from `pool` on `shared.raw`.
        if let Err(err) = unsafe { shared.raw.begin_command_buffer(active, &begin) } {
            pool.discarded.push(active);
            shared.recycle_command_pool(pool);
            return Err(VulkanError::from_vk("vkBeginCommandBuffer", err));
        }
        pool.current_submission_commands = 1;
        let mut scratch = shared.encoder_scratch.acquire();
        let (uses, local_images, local_transient, local_queries, pending_post_pass_transitions) = scratch.take_fields();
        Ok(Self {
            shared: Arc::clone(shared),
            pool: Some(pool),
            active,
            recording: true,
            uses,
            local_images,
            local_transient,
            local_queries,
            pending_post_pass_transitions,
            scratch: Some(scratch),
            pass_binds: super::pass_state::PassBindState::new(),
            active_render_extent: None,
            pending_transfer: PendingTransferBatch::new(),
            #[cfg(test)]
            transfer_write_barriers: 0,
        })
    }

    pub(crate) fn flush_post_pass_transitions(&mut self) {
        self.active_render_extent = None;
        if self.pending_post_pass_transitions.is_empty() { return; }
        let mut pending = self.scratch.as_mut().map_or_else(Vec::new, |s| core::mem::take(&mut s.flush_scratch));
        core::mem::swap(&mut self.pending_post_pass_transitions, &mut pending);
        for (tex, bm, mc, bl, lc) in pending.drain(..) {
            if let Some(layout) = tex.post_write_shader_layout() {
                self.transition_subresources(&tex, bm, mc, bl, lc, state_for_layout(layout));
            }
        }
        scratch::clear_and_cap_vec(&mut pending);
        if let Some(s) = self.scratch.as_mut() {
            s.flush_scratch = pending;
            if self.pending_post_pass_transitions.is_empty() {
                core::mem::swap(&mut self.pending_post_pass_transitions, &mut s.flush_scratch);
            }
        }
    }

    /// Returns the active command buffer without flushing deferred transfer barriers; prefer `with_raw_vk_cmd`.
    #[must_use] pub const fn raw_handle(&self) -> vk::CommandBuffer { self.active }

    pub(crate) fn record_query_reset(&mut self, qs: &super::query::VulkanQuerySet, range: core::ops::Range<u32>) {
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

    pub(crate) fn is_query_range_written(&mut self, qs: &super::query::VulkanQuerySet, range: &core::ops::Range<u32>) -> bool {
        let slots = self.local_queries.entry(Arc::as_ptr(&qs.inner).addr()).or_insert_with(|| qs.snapshot_written());
        (range.start..range.end).all(|i| slots.get(i as usize).copied().unwrap_or(false))
    }

    #[inline]
    pub(crate) fn record_cmd(&mut self, count: u32) {
        if let Some(pool) = self.pool.as_mut() { pool.current_submission_commands = pool.current_submission_commands.saturating_add(count); }
    }

    #[inline]
    pub(crate) fn flush_pending_transfer_barrier(&mut self) {
        if self.pending_transfer.clear() { self.emit_transfer_write_barrier(); self.record_cmd(1); }
    }

    fn end_buffer_copy(&mut self, src: BufferSpan, dst: BufferSpan, dst_usage: BufferUsages) {
        if dst_usage.contains(BufferUsages::MAP_READ) { self.emit_transfer_write_barrier(); self.record_cmd(1); }
        else { self.pending_transfer.record(src, dst); }
    }

    pub fn copy_buffer_to_buffer(
        &mut self, src: &VulkanBuffer, src_offset: u64, dst: &VulkanBuffer, dst_offset: u64, size: u64,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &src.inner.shared)?;
        check_same_device(&self.shared, &dst.inner.shared)?;
        let same = Arc::ptr_eq(&src.inner, &dst.inner);
        validate::validate_copy_buffer_to_buffer(src.usage(), src.size(), src_offset, dst.usage(), dst.size(), dst_offset, size, same)?;
        if size == 0 { return Ok(()); }
        let (src_span, dst_span) = (BufferSpan::new(src.raw(), src_offset, src_offset + size), BufferSpan::new(dst.raw(), dst_offset, dst_offset + size));
        if self.pending_transfer.needs_flush_before(src_span, dst_span) { self.flush_pending_transfer_barrier(); }
        let region = vk::BufferCopy { src_offset, dst_offset, size };
        // SAFETY: `self.active` is recording; `src` and `dst` are bounds-checked and retained.
        unsafe { self.shared.raw.cmd_copy_buffer(self.active, src.raw(), dst.raw(), &[region]) };
        self.uses.buffers.push(src.clone());
        self.uses.buffers.push(dst.clone());
        self.record_cmd(1);
        self.end_buffer_copy(src_span, dst_span, dst.usage());
        Ok(())
    }

    /// Copies bytes from an owned `UploadRef` (retaining its `Arc<UploadSlab>`, P0-1, P0-3).
    pub fn copy_upload_to_buffer(
        &mut self, src: &UploadRef, dst: &VulkanBuffer, dst_offset: u64, size: u64,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &dst.inner.shared)?;
        if size > src.size { return Err(VulkanError::InvalidArgument("upload copy exceeds UploadRef size")); }
        let src_end = src.offset.checked_add(size).ok_or(VulkanError::InvalidArgument("upload copy range overflowed"))?;
        validate_buffer_span(dst.size(), dst_offset, size)?;
        if size == 0 { return Ok(()); }
        let (src_span, dst_span) = (BufferSpan::new(src.buffer, src.offset, src_end), BufferSpan::new(dst.raw(), dst_offset, dst_offset + size));
        if self.pending_transfer.needs_flush_before(src_span, dst_span) { self.flush_pending_transfer_barrier(); }
        let region = vk::BufferCopy { src_offset: src.offset, dst_offset, size };
        // SAFETY: `src.slab` is retained in `self.uses.upload_slabs` and pinned on submit.
        unsafe { self.shared.raw.cmd_copy_buffer(self.active, src.buffer, dst.raw(), &[region]) };
        self.uses.upload_slabs.push(Arc::clone(&src.slab));
        self.uses.buffers.push(dst.clone());
        self.record_cmd(1);
        self.end_buffer_copy(src_span, dst_span, dst.usage());
        Ok(())
    }

    pub fn copy_buffer_to_texture(&mut self, src: &VulkanBuffer, src_offset: u64, bytes_per_row: u32, rows_per_image: u32, dst: &VulkanTexture, mip_level: u32, origin: Origin3d, extent: Extent3d) -> Result<(), VulkanError> {
        self.copy_buffer_to_texture_aspect(src, src_offset, bytes_per_row, rows_per_image, dst, mip_level, origin, extent, TextureAspect::All)
    }

    pub fn copy_buffer_to_texture_aspect(&mut self, src: &VulkanBuffer, src_offset: u64, bytes_per_row: u32, rows_per_image: u32, dst: &VulkanTexture, mip_level: u32, origin: Origin3d, extent: Extent3d, aspect: TextureAspect) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &src.inner.shared)?;
        check_same_device(&self.shared, &dst.inner.shared)?;
        if !src.usage().contains(BufferUsages::COPY_SRC) { return Err(VulkanError::InvalidArgument("copy_buffer_to_texture source lacks COPY_SRC")); }
        if !dst.usage().contains(TextureUsages::COPY_DST) { return Err(VulkanError::InvalidArgument("copy_buffer_to_texture destination lacks COPY_DST")); }
        let Some(region) = build_buf_img_copy_checked(src.size(), src_offset, bytes_per_row, rows_per_image, CopyTextureMeta::from_texture(dst), mip_level, origin, extent, aspect)? else { return Ok(()); };
        self.record_buf_to_tex(src.raw(), dst, mip_level, region);
        self.uses.buffers.push(src.clone());
        Ok(())
    }

    pub fn copy_upload_to_texture(&mut self, src: &UploadRef, bytes_per_row: u32, rows_per_image: u32, dst: &VulkanTexture, mip_level: u32, origin: Origin3d, extent: Extent3d) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &dst.inner.shared)?;
        if !dst.usage().contains(TextureUsages::COPY_DST) { return Err(VulkanError::InvalidArgument("copy_upload_to_texture destination lacks COPY_DST")); }
        let end = src.offset.checked_add(src.size).ok_or(VulkanError::InvalidArgument("upload copy range overflowed"))?;
        let Some(region) = build_buf_img_copy_checked(end, src.offset, bytes_per_row, rows_per_image, CopyTextureMeta::from_texture(dst), mip_level, origin, extent, TextureAspect::All)? else { return Ok(()); };
        self.record_buf_to_tex(src.buffer, dst, mip_level, region);
        self.uses.upload_slabs.push(Arc::clone(&src.slab));
        Ok(())
    }

    fn record_buf_to_tex(&mut self, src: vk::Buffer, dst: &VulkanTexture, mip_level: u32, region: vk::BufferImageCopy) {
        self.flush_pending_transfer_barrier();
        let (bl, lc) = (region.image_subresource.base_array_layer, region.image_subresource.layer_count);
        self.transition_subresources(dst, mip_level, 1, bl, lc, state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL));
        // SAFETY: `dst` subresources transitioned to `TRANSFER_DST_OPTIMAL`; caller retains `src` until submit completion.
        unsafe { self.shared.raw.cmd_copy_buffer_to_image(self.active, src, dst.raw(), vk::ImageLayout::TRANSFER_DST_OPTIMAL, &[region]) };
        if let Some(layout) = dst.post_write_shader_layout() { self.transition_subresources(dst, mip_level, 1, bl, lc, state_for_layout(layout)); }
        self.uses.textures.push(dst.clone());
        self.record_cmd(1);
    }

    pub fn copy_texture_to_buffer(&mut self, src: &VulkanTexture, mip_level: u32, origin: Origin3d, dst: &VulkanBuffer, dst_offset: u64, bytes_per_row: u32, rows_per_image: u32, extent: Extent3d) -> Result<(), VulkanError> {
        self.copy_texture_to_buffer_aspect(src, mip_level, origin, dst, dst_offset, bytes_per_row, rows_per_image, extent, TextureAspect::All)
    }

    pub fn copy_texture_to_buffer_aspect(&mut self, src: &VulkanTexture, mip_level: u32, origin: Origin3d, dst: &VulkanBuffer, dst_offset: u64, bytes_per_row: u32, rows_per_image: u32, extent: Extent3d, aspect: TextureAspect) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &src.inner.shared)?;
        check_same_device(&self.shared, &dst.inner.shared)?;
        if !src.usage().contains(TextureUsages::COPY_SRC) { return Err(VulkanError::InvalidArgument("copy_texture_to_buffer source lacks COPY_SRC")); }
        if !dst.usage().contains(BufferUsages::COPY_DST) { return Err(VulkanError::InvalidArgument("copy_texture_to_buffer destination lacks COPY_DST")); }
        let Some(region) = build_buf_img_copy_checked(dst.size(), dst_offset, bytes_per_row, rows_per_image, CopyTextureMeta::from_texture(src), mip_level, origin, extent, aspect)? else { return Ok(()); };
        self.flush_pending_transfer_barrier();
        self.transition_subresources(src, mip_level, 1, region.image_subresource.base_array_layer, region.image_subresource.layer_count, state_for_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL));
        // SAFETY: `src` transitioned to `TRANSFER_SRC_OPTIMAL`; both retained.
        unsafe { self.shared.raw.cmd_copy_image_to_buffer(self.active, src.raw(), vk::ImageLayout::TRANSFER_SRC_OPTIMAL, dst.raw(), &[region]) };
        if let Some(layout) = src.post_write_shader_layout() { self.transition_subresources(src, mip_level, 1, region.image_subresource.base_array_layer, region.image_subresource.layer_count, state_for_layout(layout)); }
        self.emit_transfer_write_barrier();
        self.uses.textures.push(src.clone());
        self.uses.buffers.push(dst.clone());
        self.record_cmd(2);
        Ok(())
    }

    /// Transitions all subresources of `texture` to `new_layout` locally (reconciled at submit).
    pub fn transition_texture(&mut self, texture: &VulkanTexture, new_layout: vk::ImageLayout) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &texture.inner.shared)?;
        if texture.usage().contains(TextureUsages::TRANSIENT_ATTACHMENT) {
            // Render passes own transient attachment transitions; an explicit `UNDEFINED -> optimal`
            // barrier neither initializes contents nor is safe ahead of an earlier unsubmitted `Store`.
            return Ok(());
        }
        self.transition_subresources(
            texture, 0, texture.mip_level_count(), 0, texture.array_layer_count(), state_for_layout(new_layout),
        );
        Ok(())
    }

    /// Transitions an acquired swapchain image to `COLOR_ATTACHMENT_OPTIMAL` for rendering (P1-3).
    pub fn transition_surface_for_render(&mut self, target: &VulkanSurfaceTexture) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &target.generation.device)?;
        self.flush_pending_transfer_barrier();
        self.uses.touched_images.push(target.raw_image());
        if target.record_layout_barrier(&self.shared.raw, self.active, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL) { self.record_cmd(1); }
        Ok(())
    }

    pub fn transition_surface_for_present(&mut self, target: &VulkanSurfaceTexture) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &target.generation.device)?;
        self.flush_pending_transfer_barrier();
        if target.record_layout_barrier(&self.shared.raw, self.active, vk::ImageLayout::PRESENT_SRC_KHR) {
            self.record_cmd(1);
        }
        Ok(())
    }

    pub(crate) fn transition_subresources(
        &mut self, tex: &VulkanTexture, base_mip: u32, mip_count: u32, base_layer: u32, layer_count: u32, target: ImageAccessState,
    ) {
        self.transition_subresources_mode(tex, base_mip, mip_count, base_layer, layer_count, target, false);
    }

    fn transition_subresources_mode(
        &mut self, tex: &VulkanTexture, base_mip: u32, mip_count: u32, base_layer: u32, layer_count: u32, target: ImageAccessState, preserve_contents: bool,
    ) {
        self.flush_pending_transfer_barrier();
        let tex_key = Arc::as_ptr(&tex.inner).addr();
        let aspect = super::texture_aspect_flags(tex.format(), TextureAspect::All);
        for mip in base_mip..base_mip.saturating_add(mip_count) {
            for layer in base_layer..base_layer.saturating_add(layer_count) {
                let (is_first, entry) = match self.local_images.entry((tex_key, mip, layer)) {
                    Entry::Occupied(e) => (false, e.into_mut()),
                    Entry::Vacant(e) => {
                        let snap = tex.inner.snapshot_subresource(mip, layer);
                        // Defer `UNDEFINED -> target` transitions for content-preserving loads
                        // (`LoadOp::Load`) to submit-time fixup so a separately recorded command
                        // buffer cannot bake in `oldLayout = UNDEFINED` and discard a prior `Store`.
                        if preserve_contents && snap.layout == vk::ImageLayout::UNDEFINED {
                            e.insert((tex.clone(), target, target, false));
                            continue;
                        }
                        (true, e.insert((tex.clone(), snap, snap, false)))
                    }
                };
                let prev = entry.2;
                // P1-2: emit barrier whenever layout changes OR prior access included a write!
                if prev.layout == target.layout && !prev.has_write_access() {
                    entry.2 = target;
                    continue;
                }
                let barrier = vk::ImageMemoryBarrier { src_access_mask: prev.access, dst_access_mask: target.access, old_layout: prev.layout, new_layout: target.layout, src_queue_family_index: vk::QUEUE_FAMILY_IGNORED, dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED, image: tex.raw(), subresource_range: vk::ImageSubresourceRange { aspect_mask: aspect, base_mip_level: mip, level_count: 1, base_array_layer: layer, layer_count: 1 }, ..Default::default() };
                // SAFETY: `self.active` is recording and `tex` is retained in `self.uses`.
                unsafe { self.shared.raw.cmd_pipeline_barrier(self.active, prev.stage, target.stage, vk::DependencyFlags::empty(), &[], &[], &[barrier]) };
                if is_first { entry.3 = true; }
                entry.2 = target;
                self.record_cmd(1);
            }
        }
        self.uses.touched_images.push(tex.raw());
        self.uses.textures.push(tex.clone());
    }

    pub(crate) fn emit_transfer_write_barrier(&mut self) {
        self.pending_transfer.clear();
        #[cfg(test)]
        { self.transfer_write_barriers = self.transfer_write_barriers.saturating_add(1); }
        let mb = vk::MemoryBarrier { src_access_mask: vk::AccessFlags::TRANSFER_WRITE, dst_access_mask: vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE | vk::AccessFlags::HOST_READ, ..Default::default() };
        // SAFETY: global execution + memory barrier on recording `self.active`.
        unsafe { self.shared.raw.cmd_pipeline_barrier(self.active, vk::PipelineStageFlags::TRANSFER, vk::PipelineStageFlags::ALL_COMMANDS | vk::PipelineStageFlags::HOST, vk::DependencyFlags::empty(), &[mb], &[], &[]) };
    }

    pub(crate) fn emit_compute_write_barrier(&mut self) {
        let mb = vk::MemoryBarrier { src_access_mask: vk::AccessFlags::SHADER_WRITE, dst_access_mask: vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::INDIRECT_COMMAND_READ | vk::AccessFlags::TRANSFER_READ | vk::AccessFlags::TRANSFER_WRITE | vk::AccessFlags::HOST_READ, ..Default::default() };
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
        memory_barriers: &[vk::MemoryBarrier],
        buffer_barriers: &[vk::BufferMemoryBarrier],
        image_barriers: &[vk::ImageMemoryBarrier],
    ) {
        self.flush_pending_transfer_barrier();
        // SAFETY: caller guarantees handle validity and lifetime through submission completion.
        unsafe {
            self.shared.raw.cmd_pipeline_barrier(
                self.active, src_stage, dst_stage, vk::DependencyFlags::empty(),
                memory_barriers, buffer_barriers, image_barriers,
            );
        }
        self.record_cmd(1);
    }

    fn validate_transient_view_load(&self, view: &VulkanTextureView, required: vk::ImageAspectFlags) -> Result<(), VulkanError> {
        if required.is_empty() || view.inner.mip_level_count == 0 || view.inner.array_layer_count == 0 { return Ok(()); }
        let Some(tex) = view.inner.texture.as_ref() else { return Ok(()); };
        // Framebuffers are created with `layers: 1`, so only `(base_mip_level, base_array_layer)` is rendered.
        let key = (Arc::as_ptr(tex).addr(), view.inner.base_mip_level, view.inner.base_array_layer);
        if let Some(&(_, valid)) = self.local_transient.get(&key) {
            let layout = self.local_images.get(&key).map_or(vk::ImageLayout::UNDEFINED, |e| e.2.layout);
            super::texture::validate_transient_attachment_load(required, layout, valid)?;
        }
        Ok(())
    }

    fn record_transient_attachment(&mut self, st: &validate::StagedTransient) {
        if st.mip_count == 0 || st.layer_count == 0 { return; }
        let post = super::texture::transient_post_pass_state(state_for_layout(st.layout), st.stored);
        // Framebuffers are created with `layers: 1`, so only `(base_mip, base_layer)` is stored or discarded.
        let key = (st.tex_key, st.base_mip, st.base_layer);
        if let Some(entry) = self.local_images.get_mut(&key) { entry.2 = post; }
        match self.local_transient.entry(key) {
            Entry::Vacant(e) => { e.insert((st.required, st.stored)); }
            Entry::Occupied(mut e) => { e.get_mut().1 = st.stored; }
        }
    }

    pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDesc<'_>) -> Result<VulkanRenderPass<'a>, VulkanError> {
        self.begin_render_pass_with_pre(desc, |_| Ok(()))
    }

    pub(crate) fn begin_render_pass_with_pre<'a>(&'a mut self, desc: &RenderPassDesc<'_>, before_begin: impl FnOnce(&mut Self) -> Result<(), VulkanError>) -> Result<VulkanRenderPass<'a>, VulkanError> {
        if desc.color_attachments.len() > self.shared.limits.max_color_attachments as usize { return Err(VulkanError::InvalidArgument("color attachments exceed max_color_attachments")); }
        const INLINE_PASS: usize = validate::INLINE_PASS_ATTACHMENTS;
        let mut color_keys = self.scratch.as_mut().map_or_else(Vec::new, |s| core::mem::take(&mut s.pass_color_keys));
        color_keys.clear();
        color_keys.reserve(desc.color_attachments.len());
        let view_cap = desc.color_attachments.len() + 1;
        let mut fb_views: SmallVec<vk::ImageView, INLINE_PASS> = SmallVec::with_capacity(view_cap);
        let mut clears: SmallVec<vk::ClearValue, INLINE_PASS> = SmallVec::with_capacity(view_cap);
        let mut staged_transitions: SmallBuf<validate::StagedViewTransition, INLINE_PASS> = SmallBuf::new();
        let mut staged_transient: SmallBuf<validate::StagedTransient, INLINE_PASS> = SmallBuf::new();
        let mut staged_views: SmallBuf<&VulkanTextureView, INLINE_PASS> = SmallBuf::with_capacity(view_cap);
        let (mut expected_extent, mut expected_samples) = (None, None);

        for att_opt in desc.color_attachments {
            let Some(att) = att_opt else { color_keys.push(None); continue; };
            validate::check_render_attachment(&self.shared, att.view, &mut expected_extent, &mut expected_samples)?;
            let (load_op, store_op) = (load_op_code(&att.ops.load), store_op_code(att.ops.store));
            let (loads_prior, transient) = (load_op == 0, super::texture::is_transient_view(att.view));
            if transient {
                let required = if loads_prior { vk::ImageAspectFlags::COLOR } else { vk::ImageAspectFlags::empty() };
                let stored = if store_op == 0 { vk::ImageAspectFlags::COLOR } else { vk::ImageAspectFlags::empty() };
                self.validate_transient_view_load(att.view, required)?;
                validate::stage_transient_view(att.view, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, required, stored, &mut staged_transient);
            }
            validate::stage_view_transition(att.view, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, loads_prior, &mut staged_transitions);
            color_keys.push(Some(ColorAttachmentKey {
                format: att.view.format(), samples: att.view.sample_count(),
                load_op, store_op,
                has_resolve: att.resolve_target.is_some(),
                initial_layout: super::texture::attachment_initial_layout(transient, loads_prior, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
                final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            }));
            fb_views.push(att.view.raw());
            staged_views.push(att.view);
            let c = match att.ops.load { LoadOp::Clear(color) => color, _ => Color::TRANSPARENT };
            clears.push(vk::ClearValue { color: vk::ClearColorValue { float32: [c.r as f32, c.g as f32, c.b as f32, c.a as f32] } });
            if let Some(res) = att.resolve_target {
                validate::check_resolve_attachment(&self.shared, att.view, res, &mut expected_extent)?;
                validate::stage_view_transition(res, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, false, &mut staged_transitions);
                if super::texture::is_transient_view(res) {
                    validate::stage_transient_view(res, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, vk::ImageAspectFlags::empty(), vk::ImageAspectFlags::COLOR, &mut staged_transient);
                }
                fb_views.push(res.raw());
                staged_views.push(res);
                clears.push(vk::ClearValue::default());
            }
        }

        let ds_key = if let Some(ref ds) = desc.depth_stencil_attachment {
            validate::check_render_attachment(&self.shared, ds.view, &mut expected_extent, &mut expected_samples)?;
            let depth_load = ds.depth_ops.as_ref().map_or(2, |o| load_op_code(&o.load));
            let depth_store = ds.depth_ops.as_ref().map_or(1, |o| store_op_code(o.store));
            let stencil_load = ds.stencil_ops.as_ref().map_or(2, |o| load_op_code(&o.load));
            let stencil_store = ds.stencil_ops.as_ref().map_or(1, |o| store_op_code(o.store));
            let format = ds.view.format();
            let required = super::texture::depth_stencil_aspect_mask(format, depth_load == 0, stencil_load == 0);
            let stored = super::texture::depth_stencil_aspect_mask(format, depth_store == 0, stencil_store == 0);
            let (loads_prior, transient) = (!required.is_empty(), super::texture::is_transient_view(ds.view));
            if transient {
                self.validate_transient_view_load(ds.view, required)?;
                validate::stage_transient_view(ds.view, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL, required, stored, &mut staged_transient);
            }
            validate::stage_view_transition(ds.view, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL, loads_prior, &mut staged_transitions);
            fb_views.push(ds.view.raw());
            staged_views.push(ds.view);
            let depth = match ds.depth_ops.as_ref().map(|o| o.load) { Some(LoadOp::Clear(v)) => v, _ => 1.0 };
            let stencil = match ds.stencil_ops.as_ref().map(|o| o.load) { Some(LoadOp::Clear(v)) => v, _ => 0 };
            clears.push(vk::ClearValue { depth_stencil: vk::ClearDepthStencilValue { depth, stencil } });
            Some(DepthStencilAttachmentKey {
                format, samples: ds.view.sample_count(),
                depth_load, depth_store, stencil_load, stencil_store,
                initial_layout: super::texture::attachment_initial_layout(transient, loads_prior, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL),
            })
        } else {
            None
        };

        let (width, height) = expected_extent
            .ok_or(VulkanError::InvalidArgument("render pass requires at least one attachment"))?;
        let vp = super::pass_state::flipped_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0)?;
        let sc = validate::validate_scissor_rect(0, 0, width, height, (width, height))?;
        let key = RenderPassKey { color_attachments: color_keys, depth_stencil: ds_key };
        let rp_res = get_or_create_render_pass(&self.shared, &key);
        if let Some(s) = self.scratch.as_mut() {
            s.pass_color_keys = key.color_attachments;
            scratch::clear_and_cap_vec(&mut s.pass_color_keys);
        }
        let render_pass = rp_res?;
        let fb_info = vk::FramebufferCreateInfo { render_pass, attachment_count: fb_views.len() as u32, p_attachments: fb_views.as_ptr(), width, height, layers: 1, ..Default::default() };
        // SAFETY: `render_pass` and `fb_views` are verified on `self.shared.raw`.
        let framebuffer = unsafe { self.shared.raw.create_framebuffer(&fb_info) }
            .map_err(|e| VulkanError::from_vk("vkCreateFramebuffer", e))?;
        if let Some(pool) = self.pool.as_mut() { pool.framebuffers.push(framebuffer); }

        self.flush_pending_transfer_barrier();
        before_begin(self)?;
        for (tex, bm, mc, bl, lc, layout, preserve) in staged_transitions {
            self.transition_subresources_mode(&tex, bm, mc, bl, lc, state_for_layout(layout), preserve);
            if tex.post_write_shader_layout().is_some() { self.pending_post_pass_transitions.push((tex, bm, mc, bl, lc)); }
        }
        for st in &staged_transient { self.record_transient_attachment(st); }
        self.uses.views.extend(staged_views.into_iter().cloned());
        self.pass_binds.reset();
        let begin = vk::RenderPassBeginInfo { render_pass, framebuffer, render_area: sc, clear_value_count: clears.len() as u32, p_clear_values: clears.as_ptr(), ..Default::default() };
        // SAFETY: `self.active` is recording outside a render pass; `framebuffer` outlives submit.
        unsafe {
            self.shared.raw.cmd_begin_render_pass(self.active, &begin, vk::SubpassContents::INLINE);
            self.shared.raw.cmd_set_viewport(self.active, 0, &[vp]);
            self.shared.raw.cmd_set_scissor(self.active, 0, &[sc]);
        }
        self.active_render_extent = Some((width, height));
        self.record_cmd(3);
        Ok(VulkanRenderPass {
            encoder: self, occlusion_query_set: None, active_occlusion_query: None, end_timestamp: None,
        })
    }

    #[must_use]
    pub fn begin_compute_pass(&mut self) -> VulkanComputePass<'_> {
        self.flush_pending_transfer_barrier();
        self.active_render_extent = None;
        self.pass_binds.reset();
        VulkanComputePass { encoder: self, end_timestamp: None }
    }

    pub fn finish(mut self) -> Result<VulkanCommandBuffer, VulkanError> {
        self.finish_in_place()
    }

    /// Finishes recording without taking ownership so callers holding `submit_lock` can retain a
    /// failed encoder in an outer scope and drop it strictly after `submit_lock` unlocks.
    pub(crate) fn finish_in_place(&mut self) -> Result<VulkanCommandBuffer, VulkanError> {
        self.try_finish_with(|raw, cb| {
            // SAFETY: `cb` is in recording state; `end_recording_with` clears `recording` first.
            unsafe { raw.end_command_buffer(cb) }
        })
    }

    pub(crate) fn end_recording_with(&mut self, end: impl FnOnce(&vk::Device, vk::CommandBuffer) -> vk::VkResult<()>) -> Result<(), VulkanError> {
        if !core::mem::replace(&mut self.recording, false) { return Err(VulkanError::InvalidArgument("command encoder is no longer recording")); }
        end(&self.shared.raw, self.active).map_err(|e| VulkanError::from_vk("vkEndCommandBuffer", e))
    }

    pub(crate) fn finish_with(mut self, end: impl FnOnce(&vk::Device, vk::CommandBuffer) -> vk::VkResult<()>) -> Result<VulkanCommandBuffer, VulkanError> {
        self.try_finish_with(end)
    }

    fn try_finish_with(&mut self, end: impl FnOnce(&vk::Device, vk::CommandBuffer) -> vk::VkResult<()>) -> Result<VulkanCommandBuffer, VulkanError> {
        self.active_render_extent = None;
        self.pass_binds.reset();
        if self.recording { self.flush_pending_transfer_barrier(); }
        self.end_recording_with(end)?;
        let mut pool = self.pool.take();
        if let Some(p) = pool.as_mut() { p.submitted.push(self.active); }
        let mut uses = core::mem::take(&mut self.uses);
        for ((tex_key, mip, layer), (texture, assumed_initial, final_state, first_use_barrier)) in self.local_images.drain() {
            let (required_aspects, final_valid_aspects) = match self.local_transient.remove(&(tex_key, mip, layer)) {
                Some((req, valid)) => (req, Some(valid)),
                None => (vk::ImageAspectFlags::empty(), None),
            };
            uses.image_transitions.push(SubresourceTransition {
                texture, mip, layer, assumed_initial, final_state, first_use_barrier, required_aspects, final_valid_aspects,
            });
        }
        self.local_transient.clear();
        let mut scratch = self.scratch.take();
        if let Some(s) = scratch.as_mut() {
            s.return_locals(core::mem::take(&mut self.local_images), core::mem::take(&mut self.local_transient), core::mem::take(&mut self.local_queries), core::mem::take(&mut self.pending_post_pass_transitions));
        }
        Ok(VulkanCommandBuffer { shared: Arc::clone(&self.shared), raw: self.active, pool, uses, scratch })
    }

    fn recycle_scratch(&mut self) {
        if let Some(mut scratch) = self.scratch.take() {
            scratch.uses = core::mem::take(&mut self.uses);
            scratch.return_locals(core::mem::take(&mut self.local_images), core::mem::take(&mut self.local_transient), core::mem::take(&mut self.local_queries), core::mem::take(&mut self.pending_post_pass_transitions));
            self.shared.encoder_scratch.release(scratch);
        }
    }

    pub(crate) fn discard_with(&mut self, end: impl FnOnce(&vk::Device, vk::CommandBuffer) -> vk::VkResult<()>) {
        self.active_render_extent = None;
        self.pass_binds.reset();
        self.pending_transfer.clear();
        self.local_transient.clear();
        if let Some(mut pool) = self.pool.take() {
            if core::mem::replace(&mut self.recording, false) { end(&self.shared.raw, self.active).ok(); }
            pool.discarded.push(self.active);
            self.shared.recycle_command_pool(pool);
        }
    }
}

impl Drop for VulkanCommandEncoder {
    fn drop(&mut self) {
        self.discard_with(|raw, cb| {
            // SAFETY: close abandoned recording buffer once before discarding; global layouts stay untouched (P1-1).
            unsafe { raw.end_command_buffer(cb) }
        });
        self.recycle_scratch();
    }
}

pub struct VulkanRenderPass<'a> {
    pub(crate) encoder: &'a mut VulkanCommandEncoder,
    pub(crate) occlusion_query_set: Option<super::query::VulkanQuerySet>,
    pub(crate) active_occlusion_query: Option<u32>,
    pub(crate) end_timestamp: Option<(super::query::VulkanQuerySet, u32)>,
}

impl VulkanRenderPass<'_> {
    pub fn set_pipeline(&mut self, pipeline: &VulkanRenderPipeline) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &pipeline.inner.shared)?;
        self.encoder.pass_binds.set_pipeline_layout(Arc::clone(pipeline.layout()));
        // SAFETY: `self.encoder.active` is inside an active render pass.
        unsafe { self.encoder.shared.raw.cmd_bind_pipeline(self.encoder.active, vk::PipelineBindPoint::GRAPHICS, pipeline.raw()) };
        self.encoder.uses.render_pipelines.push(pipeline.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_bind_group<'g>(
        &mut self,
        index: u32,
        group: impl Into<Option<&'g VulkanBindGroup>>,
        dynamic_offsets: &[u32],
    ) -> Result<(), VulkanError> {
        self.encoder.pass_binds.set_vk_bind_group(&self.encoder.shared, index, group.into(), dynamic_offsets)
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer: &VulkanBuffer, offset: u64) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        validate::validate_vertex_buffer(slot, self.encoder.shared.limits.max_vertex_buffers, buffer.usage(), buffer.size(), offset)?;
        // SAFETY: `buffer` is on the same device and retained, `slot` is in range, and `offset < buffer.size()`.
        unsafe { self.encoder.shared.raw.cmd_bind_vertex_buffers(self.encoder.active, slot, &[buffer.raw()], &[offset]) };
        self.encoder.uses.buffers.push(buffer.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_index_buffer(&mut self, buffer: &VulkanBuffer, offset: u64, format: IndexFormat) -> Result<(), VulkanError> {
        self.encoder.pass_binds.clear_index_buffer();
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        validate::validate_index_buffer(buffer.usage(), buffer.size(), offset, format)?;
        // SAFETY: `buffer` is on the same device and retained, `offset` is aligned, and `offset < buffer.size()`.
        unsafe {
            self.encoder.shared.raw.cmd_bind_index_buffer(
                self.encoder.active, buffer.raw(), offset, super::index_format_to_vk(format),
            );
        }
        self.encoder.pass_binds.set_index_buffer();
        self.encoder.uses.buffers.push(buffer.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_viewport(&mut self, x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32) {
        match super::pass_state::flipped_viewport(x, y, width, height, min_depth, max_depth) {
            Ok(vp) => {
                // SAFETY: `VIEWPORT` is enabled in dynamic states and `vp` was validated.
                unsafe { self.encoder.shared.raw.cmd_set_viewport(self.encoder.active, 0, &[vp]) };
                self.encoder.record_cmd(1);
            }
            Err(err) => self.encoder.shared.error_hub.report_validation(err.to_string()),
        }
    }

    pub fn set_scissor_rect(&mut self, x: u32, y: u32, width: u32, height: u32) {
        let res = self.encoder.active_render_extent
            .ok_or(VulkanError::InvalidArgument("set_scissor_rect called without an active render pass"))
            .and_then(|ext| validate::validate_scissor_rect(x, y, width, height, ext));
        match res {
            Ok(sc) => {
                // SAFETY: `SCISSOR` is enabled in dynamic states and `sc` was validated.
                unsafe { self.encoder.shared.raw.cmd_set_scissor(self.encoder.active, 0, &[sc]) };
                self.encoder.record_cmd(1);
            }
            Err(err) => self.encoder.shared.error_hub.report_validation(err.to_string()),
        }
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
        if let Err(err) = super::pass_state::flush_graphics(self.encoder) {
            self.encoder.shared.error_hub.report_validation(err.to_string());
            return;
        }
        // SAFETY: `flush_graphics` verified an active pipeline and compatible descriptor sets.
        unsafe { self.encoder.shared.raw.cmd_draw(self.encoder.active, vertices, instances, first_vertex, first_instance) };
        self.encoder.record_cmd(1);
    }

    pub fn draw_indexed(&mut self, indices: u32, instances: u32, first_index: u32, vertex_offset: i32, first_instance: u32) {
        if let Err(err) = self.encoder.pass_binds.validate_index_buffer() {
            self.encoder.shared.error_hub.report_validation(err.to_string());
            return;
        }
        if let Err(err) = super::pass_state::flush_graphics(self.encoder) {
            self.encoder.shared.error_hub.report_validation(err.to_string());
            return;
        }
        // SAFETY: `flush_graphics` verified an active pipeline and compatible descriptor sets.
        unsafe { self.encoder.shared.raw.cmd_draw_indexed(self.encoder.active, indices, instances, first_index, vertex_offset, first_instance) };
        self.encoder.record_cmd(1);
    }
}

impl Drop for VulkanRenderPass<'_> {
    fn drop(&mut self) {
        self.encoder.active_render_extent = None;
        if let (Some(qs), Some(index)) = (self.occlusion_query_set.as_ref(), self.active_occlusion_query.take()) {
            // SAFETY: closes an unclosed occlusion query before ending the render pass (VUID-07004).
            unsafe { self.encoder.shared.raw.cmd_end_query(self.encoder.active, qs.raw(), index) };
            self.encoder.record_cmd(1);
        }
        // SAFETY: closes the render pass begun by `begin_render_pass`.
        unsafe { self.encoder.shared.raw.cmd_end_render_pass(self.encoder.active) };
        self.encoder.record_cmd(1);
        self.encoder.pass_binds.reset();
        self.encoder.flush_post_pass_transitions();
        if let Some((qs, idx)) = self.end_timestamp.take() { if let Err(err) = self.encoder.write_timestamp(&qs, idx) { self.encoder.shared.error_hub.report_validation(err.to_string()); } }
    }
}

pub struct VulkanComputePass<'a> {
    pub(crate) encoder: &'a mut VulkanCommandEncoder,
    pub(crate) end_timestamp: Option<(super::query::VulkanQuerySet, u32)>,
}

impl Drop for VulkanComputePass<'_> {
    fn drop(&mut self) {
        self.encoder.pass_binds.reset();
        self.encoder.flush_post_pass_transitions();
        if let Some((qs, idx)) = self.end_timestamp.take() { if let Err(err) = self.encoder.write_timestamp(&qs, idx) { self.encoder.shared.error_hub.report_validation(err.to_string()); } }
    }
}

impl VulkanComputePass<'_> {
    pub fn set_pipeline(&mut self, pipeline: &VulkanComputePipeline) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &pipeline.inner.shared)?;
        self.encoder.pass_binds.set_pipeline_layout(Arc::clone(pipeline.layout()));
        // SAFETY: `self.encoder.active` is recording outside any render pass.
        unsafe { self.encoder.shared.raw.cmd_bind_pipeline(self.encoder.active, vk::PipelineBindPoint::COMPUTE, pipeline.raw()) };
        self.encoder.uses.compute_pipelines.push(pipeline.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_bind_group<'g>(
        &mut self,
        index: u32,
        group: impl Into<Option<&'g VulkanBindGroup>>,
        dynamic_offsets: &[u32],
    ) -> Result<(), VulkanError> {
        self.encoder.pass_binds.set_vk_bind_group(&self.encoder.shared, index, group.into(), dynamic_offsets)
    }

    pub fn dispatch_workgroups(&mut self, x: u32, y: u32, z: u32) {
        if let Err(err) = super::pass_state::flush_compute(self.encoder) {
            self.encoder.shared.error_hub.report_validation(err.to_string());
            return;
        }
        // SAFETY: `flush_compute` verified an active pipeline and compatible descriptor sets.
        unsafe { self.encoder.shared.raw.cmd_dispatch(self.encoder.active, x, y, z) };
        // P1-2: automatic compute write -> compute/graphics/transfer/host barrier.
        self.encoder.emit_compute_write_barrier();
        self.encoder.record_cmd(2);
    }
}

#[cfg(test)]
#[path = "pass_scratch_tests.rs"]
mod pass_scratch_tests;
