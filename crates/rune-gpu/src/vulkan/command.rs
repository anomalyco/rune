//! Direct Vulkan command pool recycling (`PoolTrimState`), local per-subresource image layout
//! tracking reconciled at submit time (P1-1), complete execution/memory barriers (P1-2), owned
//! copy/barrier retention (P0-3), frame-bound swapchain transitions (P1-3), compressed texel
//! pitch & copy bounds validation (P1-8), and attachment extent validation (P2-2).

use core::sync::atomic::{AtomicUsize, Ordering};
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex};

use rune_alloc::{SmallBuf, SmallVec};

use super::vk_ffi as vk;
use super::{VulkanError, buffer_hazard::{ACCESS_TRANSFER, ACCESS_TRANSFER_WRITE, PreTransferTracker}, check_same_device, copy_check::{BufferSpan, CopyTextureMeta, PendingTransferBatch, build_buf_img_copy_checked}, lock_unpoison, query::validate, state_for_layout, validate_buffer_span};
use super::buffer::{UploadRef, VulkanBuffer};
use super::descriptors::VulkanTextureView;
use super::device::{ImageAccessState, VulkanDeviceShared, VulkanTexture, framebuffer_cache::FramebufferKey};
use super::pipeline::{ColorAttachmentKey, DepthStencilAttachmentKey, PoolTrimEffect, PoolTrimEvent, PoolTrimState,
    RenderPassKey, get_or_create_render_pass, load_op_code, store_op_code};
use super::swapchain::VulkanSurfaceTexture;
use super::sync::pending_init::{depth_stencil_clears_all_aspects, discard_transition_src_stage, is_full_texture_overwrite};
use crate::types::{BufferUsages, Color, Extent3d, LoadOp, Operations, Origin3d, TextureAspect, TextureUsages};

#[path = "barrier_batch.rs"]
mod barrier_batch;
use self::barrier_batch::ImageBarrierBatch;
#[path = "pass.rs"]
pub(crate) mod pass;
pub use self::pass::{VulkanComputePass, VulkanRenderPass};
#[path = "scratch.rs"]
pub(crate) mod scratch;
pub(crate) use self::scratch::SubresourceTransition;
use self::scratch::{EncoderUses, LocalImagesMap, LocalQueriesMap, LocalTransientMap, PostPassTransition, VulkanEncoderScratch};

/// Maximum idle `VkCommandPool` instances retained per device (mirrors DX12 `ALLOCATOR_POOL_CAP`,
/// covering user encoders plus pending-write, lazy-init, and layout-fixup preambles across
/// multiple surfaces / frames in flight; soft/rest trim still drops excess pools via `trim_to`).
pub(crate) const MAX_IDLE_COMMAND_POOLS: usize = 16;

pub struct VulkanCommandPool {
    pub(crate) raw: vk::CommandPool,
    pub(crate) family_index: u32,
    pub(crate) free: Vec<vk::CommandBuffer>,
    pub(crate) discarded: Vec<vk::CommandBuffer>,
    pub(crate) submitted: Vec<vk::CommandBuffer>,
    pub(crate) pool_trim: PoolTrimState,
    pub(crate) current_submission_commands: u32,
}

impl VulkanCommandPool {
    pub(crate) fn new(raw_device: &vk::Device, family_index: u32) -> Result<Self, VulkanError> {
        let info = vk::CommandPoolCreateInfo { queue_family_index: family_index, flags: vk::CommandPoolCreateFlags::TRANSIENT, ..Default::default() };
        // SAFETY: `family_index` is the validated graphics queue family on `raw_device`.
        let raw = unsafe { raw_device.create_command_pool(&info) }.map_err(|e| VulkanError::from_vk("vkCreateCommandPool", e))?;
        Ok(Self { raw, family_index, free: Vec::new(), discarded: Vec::new(), submitted: Vec::new(), pool_trim: PoolTrimState::Calm, current_submission_commands: 0 })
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
        create_pool: impl FnOnce(&vk::CommandPoolCreateInfo) -> vk::VkResult<vk::CommandPool>,
        destroy_pool: impl FnOnce(vk::CommandPool),
        free_bufs: impl FnOnce(vk::CommandPool, &[vk::CommandBuffer]),
        reset_pool: impl FnOnce(vk::CommandPool) -> vk::VkResult<()>,
        trim_pool: impl FnOnce(vk::CommandPool),
    ) {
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

    pub(crate) fn destroy(self, raw_device: &vk::Device) {
        // SAFETY: destroys pool and frees all its buffers.
        unsafe { raw_device.destroy_command_pool(self.raw) };
    }
}

#[derive(Default)]
pub(crate) struct CommandPoolRecycler {
    pools: Mutex<Vec<VulkanCommandPool>>,
    idle_len: AtomicUsize,
}

impl CommandPoolRecycler {
    pub(crate) fn acquire(&self, raw: &vk::Device, family: u32) -> Result<VulkanCommandPool, VulkanError> {
        if let Some(pool) = self.pop_idle() { return Ok(pool); }
        VulkanCommandPool::new(raw, family)
    }

    pub(crate) fn pop_idle(&self) -> Option<VulkanCommandPool> {
        let mut guard = lock_unpoison(&self.pools);
        let pool = guard.pop();
        if pool.is_some() { self.idle_len.store(guard.len(), Ordering::Release); }
        pool
    }

    pub(crate) fn recycle(&self, raw: &vk::Device, pool: VulkanCommandPool) {
        self.recycle_with(pool, |p| p.reset_after_completion(raw), |p| p.destroy(raw));
    }

    pub(crate) fn recycle_with(
        &self,
        mut pool: VulkanCommandPool,
        reset: impl FnOnce(&mut VulkanCommandPool),
        destroy: impl FnOnce(VulkanCommandPool),
    ) {
        if self.idle_len.load(Ordering::Acquire) >= MAX_IDLE_COMMAND_POOLS {
            destroy(pool);
            return;
        }
        reset(&mut pool);
        let overflow = {
            let mut guard = lock_unpoison(&self.pools);
            let out = if guard.len() < MAX_IDLE_COMMAND_POOLS { guard.push(pool); None } else { Some(pool) };
            self.idle_len.store(guard.len(), Ordering::Release);
            out
        };
        if let Some(excess) = overflow { destroy(excess); }
    }

    pub(crate) fn take_excess(&self, keep: usize) -> Vec<VulkanCommandPool> {
        let mut guard = lock_unpoison(&self.pools);
        let excess = if guard.len() <= keep { Vec::new() } else if keep == 0 { core::mem::take(&mut *guard) } else { guard.split_off(keep) };
        self.idle_len.store(guard.len(), Ordering::Release);
        excess
    }
    pub(crate) fn trim_to(&self, raw: &vk::Device, keep: usize) { for pool in self.take_excess(keep) { pool.destroy(raw); } }
    pub(crate) fn destroy_all(&self, raw: &vk::Device) { self.trim_to(raw, 0); }
    #[cfg(test)] pub(crate) fn push_for_test(&self, pool: VulkanCommandPool) {
        let mut guard = lock_unpoison(&self.pools);
        guard.push(pool);
        self.idle_len.store(guard.len(), Ordering::Release);
    }
    #[cfg(test)] pub(crate) fn len(&self) -> usize { lock_unpoison(&self.pools).len() }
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
    /// Deferred barrier tracker for consecutive independent buffer copies and clears.
    pub(crate) pending_transfer: PendingTransferBatch,
    pub(crate) pre_transfer: PreTransferTracker,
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
            pre_transfer: PreTransferTracker::new(),
            #[cfg(test)]
            transfer_write_barriers: 0,
        })
    }

    pub(crate) fn flush_post_pass_transitions(&mut self) {
        self.active_render_extent = None; self.pre_transfer.reset();
        if self.pending_post_pass_transitions.is_empty() { return; }
        let mut pending = self.scratch.as_mut().map_or_else(Vec::new, |s| core::mem::take(&mut s.flush_scratch));
        core::mem::swap(&mut self.pending_post_pass_transitions, &mut pending);
        self.flush_pending_transfer_barrier();
        let mut batch = ImageBarrierBatch::new();
        for (tex, bm, mc, bl, lc) in pending.drain(..) {
            if let Some(layout) = tex.post_write_shader_layout() {
                self.collect_subresource_transitions(&tex, bm, mc, bl, lc, state_for_layout(layout), false, false, &mut batch);
            }
        }
        batch.flush(|s, d, f, bs| self.emit_image_barriers(s, d, f, bs));
        scratch::clear_and_cap_vec(&mut pending);
        if let Some(s) = self.scratch.as_mut() {
            s.flush_scratch = pending;
            if self.pending_post_pass_transitions.is_empty() {
                core::mem::swap(&mut self.pending_post_pass_transitions, &mut s.flush_scratch);
            }
        }
    }

    /// Returns the active command buffer without flushing deferred transfer barriers; prefer `with_raw_vk_cmd`.
    #[must_use] pub fn raw_handle(&self) -> vk::CommandBuffer { self.uses.mark_raw_vk_cmd(); self.active }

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

    pub fn copy_buffer_to_buffer(
        &mut self, src: &VulkanBuffer, src_offset: u64, dst: &VulkanBuffer, dst_offset: u64, size: u64,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &src.inner.shared)?;
        check_same_device(&self.shared, &dst.inner.shared)?;
        let same = Arc::ptr_eq(&src.inner, &dst.inner);
        validate::validate_copy_buffer_to_buffer(src.usage(), src.size(), src_offset, dst.usage(), dst.size(), dst_offset, size, same)?;
        if size == 0 { return Ok(()); }
        let (src_span, dst_span) = (BufferSpan::new(src.raw(), src_offset, src_offset + size), BufferSpan::new(dst.raw(), dst_offset, dst_offset + size));
        self.prepare_buffer_transfer(src_span, dst_span, dst);
        let region = vk::BufferCopy { src_offset, dst_offset, size };
        // SAFETY: `self.active` is recording; `src` and `dst` are bounds-checked and retained.
        unsafe { self.shared.raw.cmd_copy_buffer(self.active, src.raw(), dst.raw(), &[region]) };
        self.uses.buffers.push(src.clone());
        self.uses.buffers.push(dst.clone());
        self.record_cmd(1);
        self.finish_buffer_copy(Some(src), src_span, dst, dst_span);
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
        self.prepare_buffer_transfer(src_span, dst_span, dst);
        let region = vk::BufferCopy { src_offset: src.offset, dst_offset, size };
        // SAFETY: `src.slab` is retained in `self.uses.upload_slabs` and pinned on submit.
        unsafe { self.shared.raw.cmd_copy_buffer(self.active, src.buffer, dst.raw(), &[region]) };
        self.uses.upload_slabs.push(Arc::clone(&src.slab));
        self.uses.buffers.push(dst.clone());
        self.record_cmd(1);
        self.finish_buffer_copy(None, src_span, dst, dst_span);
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
        let meta = CopyTextureMeta::from_texture(dst);
        let Some(region) = build_buf_img_copy_checked(src.size(), src_offset, bytes_per_row, rows_per_image, meta, mip_level, origin, extent, aspect)? else { return Ok(()); };
        let full = is_full_texture_overwrite(meta, mip_level, origin, extent, aspect);
        self.record_buf_to_tex(src.raw(), dst, mip_level, region, full); self.note_transfer_read(src);
        self.uses.buffers.push(src.clone());
        Ok(())
    }

    pub fn copy_upload_to_texture(&mut self, src: &UploadRef, bytes_per_row: u32, rows_per_image: u32, dst: &VulkanTexture, mip_level: u32, origin: Origin3d, extent: Extent3d, aspect: TextureAspect) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &dst.inner.shared)?;
        if !dst.usage().contains(TextureUsages::COPY_DST) { return Err(VulkanError::InvalidArgument("copy_upload_to_texture destination lacks COPY_DST")); }
        let end = src.offset.checked_add(src.size).ok_or(VulkanError::InvalidArgument("upload copy range overflowed"))?;
        let meta = CopyTextureMeta::from_texture(dst);
        let Some(region) = build_buf_img_copy_checked(end, src.offset, bytes_per_row, rows_per_image, meta, mip_level, origin, extent, aspect)? else { return Ok(()); };
        let full = is_full_texture_overwrite(meta, mip_level, origin, extent, aspect);
        self.record_buf_to_tex(src.buffer, dst, mip_level, region, full);
        self.uses.upload_slabs.push(Arc::clone(&src.slab));
        Ok(())
    }

    fn record_buf_to_tex(&mut self, src: vk::Buffer, dst: &VulkanTexture, mip_level: u32, region: vk::BufferImageCopy, full_overwrite: bool) {
        self.flush_pending_transfer_barrier();
        let (bl, lc) = (region.image_subresource.base_array_layer, region.image_subresource.layer_count);
        self.transition_subresources_overwrite(dst, mip_level, 1, bl, lc, state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL), full_overwrite);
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
        self.flush_pending_transfer_barrier(); self.ensure_pre_transfer_buffer_barrier(dst);
        self.transition_subresources(src, mip_level, 1, region.image_subresource.base_array_layer, region.image_subresource.layer_count, state_for_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL));
        // SAFETY: `src` transitioned to `TRANSFER_SRC_OPTIMAL`; both retained.
        unsafe { self.shared.raw.cmd_copy_image_to_buffer(self.active, src.raw(), vk::ImageLayout::TRANSFER_SRC_OPTIMAL, dst.raw(), &[region]) };
        if let Some(layout) = src.post_write_shader_layout() { self.transition_subresources(src, mip_level, 1, region.image_subresource.base_array_layer, region.image_subresource.layer_count, state_for_layout(layout)); }
        self.note_buffer_access(dst, ACCESS_TRANSFER | ACCESS_TRANSFER_WRITE, false); self.emit_transfer_write_barrier();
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

    pub(crate) fn transition_subresources(&mut self, tex: &VulkanTexture, base_mip: u32, mip_count: u32, base_layer: u32, layer_count: u32, target: ImageAccessState) {
        self.transition_subresources_overwrite(tex, base_mip, mip_count, base_layer, layer_count, target, false);
    }

    pub(crate) fn transition_subresources_overwrite(&mut self, tex: &VulkanTexture, base_mip: u32, mip_count: u32, base_layer: u32, layer_count: u32, target: ImageAccessState, full_overwrite: bool) {
        self.flush_pending_transfer_barrier();
        let mut batch = ImageBarrierBatch::new();
        self.collect_subresource_transitions(tex, base_mip, mip_count, base_layer, layer_count, target, false, full_overwrite, &mut batch);
        batch.flush(|s, d, f, bs| self.emit_image_barriers(s, d, f, bs));
    }

    fn emit_image_barriers(&mut self, src: vk::PipelineStageFlags, dst: vk::PipelineStageFlags, dep: vk::DependencyFlags, bs: &[vk::ImageMemoryBarrier]) {
        // SAFETY: `self.active` is recording and every referenced texture is retained in `self.uses`.
        unsafe { self.shared.raw.cmd_pipeline_barrier(self.active, src, dst, dep, &[], &[], bs) };
        self.record_cmd(1);
    }

    fn collect_subresource_transitions(
        &mut self, tex: &VulkanTexture, base_mip: u32, mip_count: u32, base_layer: u32, layer_count: u32, target: ImageAccessState, preserve_contents: bool, full_overwrite: bool, batch: &mut ImageBarrierBatch,
    ) {
        let tex_key = Arc::as_ptr(&tex.inner).addr();
        let aspect = super::texture_aspect_flags(tex.format(), TextureAspect::All);
        for mip in base_mip..base_mip.saturating_add(mip_count) {
            for layer in base_layer..base_layer.saturating_add(layer_count) {
                let (is_first, entry) = match self.local_images.entry((tex_key, mip, layer)) {
                    Entry::Occupied(e) => (false, e.into_mut()),
                    Entry::Vacant(e) => {
                        if full_overwrite && !preserve_contents && !self.uses.has_raw_vk_cmd() && target.layout != vk::ImageLayout::UNDEFINED && tex.inner.is_pending_init_hint() {
                            (true, e.insert((tex.clone(), ImageAccessState::UNDEFINED, ImageAccessState::UNDEFINED, false, true, false)))
                        } else {
                            let snap = tex.inner.snapshot_subresource(mip, layer);
                            // Defer `UNDEFINED -> target` transitions for content-preserving loads
                            // (`LoadOp::Load`) to submit-time fixup so a separately recorded command
                            // buffer cannot bake in `oldLayout = UNDEFINED` and discard a prior `Store`.
                            if preserve_contents && snap.layout == vk::ImageLayout::UNDEFINED {
                                e.insert((tex.clone(), target, target, false, false, false));
                                continue;
                            }
                            (true, e.insert((tex.clone(), snap, snap, false, false, false)))
                        }
                    }
                };
                let prev = entry.2;
                // P1-2: emit barrier whenever layout changes OR prior access included a write!
                if prev.layout == target.layout && !prev.has_write_access() {
                    entry.2 = target;
                    continue;
                }
                if is_first { entry.3 = true; }
                entry.2 = target;
                let barrier = barrier_batch::image_barrier(tex.raw(), aspect, mip, layer, prev, target);
                let src_stage = discard_transition_src_stage(is_first, prev);
                batch.push(src_stage, target.stage, vk::DependencyFlags::empty(), barrier, |s, d, f, bs| self.emit_image_barriers(s, d, f, bs));
            }
        }
        self.uses.touched_images.push(tex.raw());
        self.uses.textures.push(tex.clone());
    }

    pub(crate) fn emit_pre_transfer_barrier(&mut self, src: vk::PipelineStageFlags, src_access: vk::AccessFlags) {
        let mb = [vk::MemoryBarrier { src_access_mask: src_access, dst_access_mask: vk::AccessFlags::TRANSFER_WRITE, ..Default::default() }];
        // SAFETY: global pre-transfer WAR/WAW barrier on recording `self.active`.
        unsafe { self.shared.raw.cmd_pipeline_barrier(self.active, src, vk::PipelineStageFlags::TRANSFER, vk::DependencyFlags::empty(), if src_access.is_empty() { &[] } else { &mb }, &[], &[]) };
        self.record_cmd(1);
    }

    pub(crate) fn emit_transfer_write_barrier(&mut self) {
        self.pending_transfer.clear(); self.pre_transfer.on_transfer_write_barrier();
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
        self.uses.mark_raw_vk_cmd();
        // SAFETY: caller guarantees handle validity and lifetime through submission completion.
        unsafe {
            self.shared.raw.cmd_pipeline_barrier(
                self.active, src_stage, dst_stage, vk::DependencyFlags::empty(),
                memory_barriers, buffer_barriers, image_barriers,
            );
        }
        self.record_cmd(1);
    }

    fn validate_transient_view_load(&self, view: &VulkanTextureView, required: vk::ImageAspectFlags, layer_count: u32) -> Result<(), VulkanError> {
        let layers = view.inner.array_layer_count.min(layer_count);
        if required.is_empty() || view.inner.mip_level_count == 0 || layers == 0 { return Ok(()); }
        let Some(tex) = view.inner.texture.as_ref() else { return Ok(()); };
        let tex_key = Arc::as_ptr(tex).addr();
        for layer in view.inner.base_array_layer..view.inner.base_array_layer.saturating_add(layers) {
            let key = (tex_key, view.inner.base_mip_level, layer);
            if let Some(&(_, valid)) = self.local_transient.get(&key) {
                let layout = self.local_images.get(&key).map_or(vk::ImageLayout::UNDEFINED, |e| e.2.layout);
                super::texture::validate_transient_attachment_load(required, layout, valid)?;
            }
        }
        Ok(())
    }

    fn record_transient_attachment(&mut self, st: &validate::StagedTransient) {
        if st.mip_count == 0 || st.layer_count == 0 { return; }
        let post = super::texture::transient_post_pass_state(state_for_layout(st.layout), st.stored);
        for layer in st.base_layer..st.base_layer.saturating_add(st.layer_count) {
            let key = (st.tex_key, st.base_mip, layer);
            if let Some(entry) = self.local_images.get_mut(&key) { entry.2 = post; }
            match self.local_transient.entry(key) {
                Entry::Vacant(e) => { e.insert((st.required, st.stored)); }
                Entry::Occupied(mut e) => { e.get_mut().1 = st.stored; }
            }
        }
    }

    pub fn begin_render_pass<'a>(&'a mut self, desc: &RenderPassDesc<'_>) -> Result<VulkanRenderPass<'a>, VulkanError> { self.begin_render_pass_with_pre(desc, None, None, |_| Ok(())) }

    pub(crate) fn begin_render_pass_with_pre<'a>(&'a mut self, desc: &RenderPassDesc<'_>, multiview_mask: Option<core::num::NonZeroU32>, density_map: Option<(&VulkanTextureView, vk::Format)>, before_begin: impl FnOnce(&mut Self) -> Result<(), VulkanError>) -> Result<VulkanRenderPass<'a>, VulkanError> {
        let (view_mask, pass_layers) = super::multiview::validate_mask(multiview_mask, self.shared.features, self.shared.limits.max_multiview_view_count)?;
        if desc.color_attachments.len() > self.shared.limits.max_color_attachments as usize { return Err(VulkanError::InvalidArgument("color attachments exceed max_color_attachments")); }
        const INLINE_PASS: usize = validate::INLINE_PASS_ATTACHMENTS;
        let mut color_keys = self.scratch.as_mut().map_or_else(Vec::new, |s| core::mem::take(&mut s.pass_color_keys));
        color_keys.clear();
        color_keys.reserve(desc.color_attachments.len());
        let view_cap = desc.color_attachments.len() + 1;
        let mut fb_views: SmallVec<vk::ImageView, INLINE_PASS> = SmallVec::with_capacity(view_cap);
        let mut fb_view_ids: SmallVec<u64, INLINE_PASS> = SmallVec::with_capacity(view_cap);
        let mut clears: SmallVec<vk::ClearValue, INLINE_PASS> = SmallVec::with_capacity(view_cap);
        let mut staged_transitions: SmallBuf<validate::StagedViewTransition, INLINE_PASS> = SmallBuf::new();
        let mut staged_transient: SmallBuf<validate::StagedTransient, INLINE_PASS> = SmallBuf::new();
        let mut staged_views: SmallBuf<&VulkanTextureView, INLINE_PASS> = SmallBuf::with_capacity(view_cap);
        let (mut expected_extent, mut expected_samples) = (None, None);

        for att_opt in desc.color_attachments {
            let Some(att) = att_opt else { color_keys.push(None); continue; };
            validate::check_render_attachment(&self.shared, att.view, &mut expected_extent, &mut expected_samples, view_mask, pass_layers)?;
            let (load_op, store_op) = (load_op_code(&att.ops.load), store_op_code(att.ops.store));
            let (loads_prior, transient) = (load_op == 0, super::texture::is_transient_view(att.view));
            if transient {
                let required = if loads_prior { vk::ImageAspectFlags::COLOR } else { vk::ImageAspectFlags::empty() };
                let stored = if store_op == 0 { vk::ImageAspectFlags::COLOR } else { vk::ImageAspectFlags::empty() };
                self.validate_transient_view_load(att.view, required, pass_layers)?;
                validate::stage_transient_view(att.view, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, pass_layers, required, stored, &mut staged_transient);
            }
            let full_clear = load_op == 1 && !att.view.format().is_depth_stencil_format();
            validate::stage_view_transition(att.view, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, pass_layers, loads_prior, full_clear, &mut staged_transitions);
            color_keys.push(Some(ColorAttachmentKey {
                format: att.view.format(), samples: att.view.sample_count(),
                load_op, store_op,
                has_resolve: att.resolve_target.is_some(),
                initial_layout: super::texture::attachment_initial_layout(transient, loads_prior, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL),
                final_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            }));
            fb_views.push(att.view.raw());
            fb_view_ids.push(att.view.id());
            staged_views.push(att.view);
            let c = match att.ops.load { LoadOp::Clear(color) => color, _ => Color::TRANSPARENT };
            clears.push(vk::ClearValue { color: vk::ClearColorValue { float32: [c.r as f32, c.g as f32, c.b as f32, c.a as f32] } });
            if let Some(res) = att.resolve_target {
                validate::check_resolve_attachment(&self.shared, att.view, res, &mut expected_extent)?;
                validate::stage_view_transition(res, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, pass_layers, false, false, &mut staged_transitions);
                if super::texture::is_transient_view(res) {
                    validate::stage_transient_view(res, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL, pass_layers, vk::ImageAspectFlags::empty(), vk::ImageAspectFlags::COLOR, &mut staged_transient);
                }
                fb_views.push(res.raw());
                fb_view_ids.push(res.id());
                staged_views.push(res);
                clears.push(vk::ClearValue::default());
            }
        }

        let ds_key = if let Some(ref ds) = desc.depth_stencil_attachment {
            validate::check_render_attachment(&self.shared, ds.view, &mut expected_extent, &mut expected_samples, view_mask, pass_layers)?;
            let depth_load = ds.depth_ops.as_ref().map_or(2, |o| load_op_code(&o.load));
            let depth_store = ds.depth_ops.as_ref().map_or(1, |o| store_op_code(o.store));
            let stencil_load = ds.stencil_ops.as_ref().map_or(2, |o| load_op_code(&o.load));
            let stencil_store = ds.stencil_ops.as_ref().map_or(1, |o| store_op_code(o.store));
            let format = ds.view.format();
            let required = super::texture::depth_stencil_aspect_mask(format, depth_load == 0, stencil_load == 0);
            let stored = super::texture::depth_stencil_aspect_mask(format, depth_store == 0, stencil_store == 0);
            let (loads_prior, transient) = (!required.is_empty(), super::texture::is_transient_view(ds.view));
            if transient {
                self.validate_transient_view_load(ds.view, required, pass_layers)?;
                validate::stage_transient_view(ds.view, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL, pass_layers, required, stored, &mut staged_transient);
            }
            let ds_full_clear = depth_stencil_clears_all_aspects(format, depth_load, stencil_load);
            validate::stage_view_transition(ds.view, vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL, pass_layers, loads_prior, ds_full_clear, &mut staged_transitions);
            fb_views.push(ds.view.raw());
            fb_view_ids.push(ds.view.id());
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
        let fdm_format = super::exports::density_map::stage_pass_attachment(&self.shared, density_map, staged_views.iter().copied(), &mut fb_views, &mut fb_view_ids, &mut clears)?;
        if let Some((dm_view, _)) = density_map { staged_views.push(dm_view); }
        let cache_key = (RenderPassKey { color_attachments: color_keys, depth_stencil: ds_key, fragment_density_map: fdm_format }, view_mask);
        let rp_res = get_or_create_render_pass(&self.shared, &cache_key);
        if let Some(s) = self.scratch.as_mut() {
            s.pass_color_keys = cache_key.0.color_attachments;
            scratch::clear_and_cap_vec(&mut s.pass_color_keys);
        }
        let render_pass = rp_res?;
        let fb_key = FramebufferKey { render_pass, width, height, layers: 1, views: fb_view_ids };
        let framebuffer = self.shared.framebuffers.get_or_create(&self.shared, fb_key, &fb_views)?;
        let fb_raw = framebuffer.raw();

        self.flush_pending_transfer_barrier();
        if pass::should_split_before_render_pass(self.uses.needs_mrt_cb_split, desc.color_attachments.len()) { self.split_command_buffer()?; }
        before_begin(self)?;
        self.flush_pending_transfer_barrier();
        let mut batch = ImageBarrierBatch::new();
        for (tex, bm, mc, bl, lc, layout, preserve, full_overwrite) in staged_transitions {
            self.collect_subresource_transitions(&tex, bm, mc, bl, lc, state_for_layout(layout), preserve, full_overwrite, &mut batch);
            if tex.post_write_shader_layout().is_some() { self.pending_post_pass_transitions.push((tex, bm, mc, bl, lc)); }
        }
        batch.flush(|s, d, f, bs| self.emit_image_barriers(s, d, f, bs));
        for st in &staged_transient { self.record_transient_attachment(st); }
        self.uses.framebuffers.push(framebuffer);
        self.uses.views.extend(staged_views.into_iter().cloned());
        self.pass_binds.reset(); self.pass_binds.active_view_mask = view_mask; self.pass_binds.fragment_density_map = fdm_format;
        let begin = vk::RenderPassBeginInfo { render_pass, framebuffer: fb_raw, render_area: sc, clear_value_count: clears.len() as u32, p_clear_values: clears.as_ptr(), ..Default::default() };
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
        if let Some(p) = pool.as_mut() { p.submitted.extend_from_slice(&self.uses.prefix_cbs); p.submitted.push(self.active); }
        let mut uses = core::mem::take(&mut self.uses);
        let has_raw = uses.has_raw_vk_cmd();
        for ((tex_key, mip, layer), (texture, assumed_initial, final_state, first_use_barrier, local_full, skip_preamble_fixup)) in self.local_images.drain() {
            let (required_aspects, final_valid_aspects) = match self.local_transient.remove(&(tex_key, mip, layer)) {
                Some((req, valid)) => (req, Some(valid)),
                None => (vk::ImageAspectFlags::empty(), None),
            };
            let first_use_full_overwrite = !has_raw && local_full;
            uses.image_transitions.push(SubresourceTransition {
                texture, mip, layer, assumed_initial, final_state, first_use_barrier, first_use_full_overwrite, skip_preamble_fixup, required_aspects, final_valid_aspects,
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
        self.pending_transfer.clear(); self.pre_transfer.reset();
        self.local_transient.clear();
        if let Some(mut pool) = self.pool.take() {
            if core::mem::replace(&mut self.recording, false) { end(&self.shared.raw, self.active).ok(); }
            pool.discarded.extend(self.uses.prefix_cbs.drain(..));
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

#[cfg(test)]
#[path = "pass_scratch_tests.rs"]
mod pass_scratch_tests;
