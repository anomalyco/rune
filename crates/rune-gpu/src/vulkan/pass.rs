//! Scoped Vulkan render and compute pass encoders backed by [`VulkanCommandEncoder`].

use std::sync::Arc;

use rune_alloc::SmallVec;

use crate::types::{Color, DeviceType, IndexFormat};

use super::VulkanCommandEncoder;
use crate::vulkan::buffer::VulkanBuffer;
use crate::vulkan::buffer_hazard::ACCESS_VERTEX_INPUT;
use crate::vulkan::descriptors::{VulkanBindGroup, VulkanTextureView};
use crate::vulkan::device::VulkanTexture;
use crate::vulkan::pass_state;
use crate::vulkan::pipeline::{VulkanComputePipeline, VulkanRenderPipeline};
use crate::vulkan::query::{VulkanQuerySet, validate};
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanError, check_same_device, index_format_to_vk, state_for_layout};

pub(crate) type SeenViewLayout = (usize, u32, u32, u32, u32, vk::ImageLayout);

/// Inline capacity for per-draw/dispatch bound texture-view layout-conflict checks.
pub(crate) const INLINE_SEEN_VIEW_LAYOUTS: usize = 8;

/// Fixed-size inline FIFO ring of recently seen identity keys for zero-allocation dedup.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PtrRing<const N: usize> {
    entries: [usize; N],
    pub(super) len: u8,
    pub(super) cursor: u8,
}

impl<const N: usize> Default for PtrRing<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> PtrRing<N> {
    #[inline]
    pub(crate) const fn new() -> Self {
        const { assert!(N > 0 && N <= u8::MAX as usize) };
        Self { entries: [0; N], len: 0, cursor: 0 }
    }

    #[inline]
    pub(crate) fn contains(&self, key: usize) -> bool {
        self.entries[..usize::from(self.len)].contains(&key)
    }

    /// Inserts `key` if absent and returns `true`; returns `false` without moving `cursor` on hit.
    #[inline]
    pub(crate) fn insert(&mut self, key: usize) -> bool {
        if self.contains(key) {
            return false;
        }
        let idx = usize::from(self.cursor);
        self.entries[idx] = key;
        self.cursor = if idx + 1 == N { 0 } else { (idx + 1) as u8 };
        if usize::from(self.len) < N {
            self.len += 1;
        }
        true
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.cursor = 0;
    }

    #[inline]
    pub(crate) fn push_dedup<T: Clone>(&mut self, vec: &mut Vec<T>, key: usize, value: &T) -> bool {
        if self.insert(key) {
            vec.push(value.clone());
            return true;
        }
        false
    }
}

/// Per-pass inline FIFO rings deduplicating `Arc` clones pushed into `EncoderUses`.
///
/// Stored on `PassBindState` (persisting across transient `exports::RenderPass` borrows) and
/// cleared at every pass boundary. ABA-safe because every inserted `Arc::as_ptr` stays strongly
/// retained in `EncoderUses` until `try_finish_with` or `discard_with` calls
/// `PassBindState::reset()` before taking `EncoderUses`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PassDedup {
    pub(super) pipelines: PtrRing<4>,
    pub(super) buffers: PtrRing<8>,
    pub(super) bind_groups: PtrRing<8>,
}

impl PassDedup {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self { pipelines: PtrRing::new(), buffers: PtrRing::new(), bind_groups: PtrRing::new() }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.pipelines.clear();
        self.buffers.clear();
        self.bind_groups.clear();
    }

    #[inline]
    pub(crate) fn retain_render_pipeline(
        &mut self,
        vec: &mut Vec<VulkanRenderPipeline>,
        pipeline: &VulkanRenderPipeline,
    ) {
        self.pipelines.push_dedup(vec, Arc::as_ptr(&pipeline.inner).addr(), pipeline);
    }

    #[inline]
    pub(crate) fn retain_compute_pipeline(
        &mut self,
        vec: &mut Vec<VulkanComputePipeline>,
        pipeline: &VulkanComputePipeline,
    ) {
        self.pipelines.push_dedup(vec, Arc::as_ptr(&pipeline.inner).addr(), pipeline);
    }

    #[inline]
    pub(crate) fn retain_buffer(&mut self, vec: &mut Vec<VulkanBuffer>, buffer: &VulkanBuffer) -> bool {
        self.buffers.push_dedup(vec, Arc::as_ptr(&buffer.inner).addr(), buffer)
    }

    #[inline]
    pub(crate) fn retain_bind_group(
        &mut self,
        vec: &mut Vec<VulkanBindGroup>,
        group: &VulkanBindGroup,
    ) -> bool {
        self.bind_groups.push_dedup(vec, Arc::as_ptr(&group.inner).addr(), group)
    }
}

#[inline]
pub(crate) fn view_subresource_range(view: &VulkanTextureView) -> (u32, u32, u32, u32) {
    (
        view.inner.base_mip_level,
        view.inner.mip_level_count,
        view.inner.base_array_layer,
        view.inner.array_layer_count,
    )
}

pub(crate) fn check_view_layout_conflicts(
    group: &VulkanBindGroup,
    seen: &mut SmallVec<SeenViewLayout, INLINE_SEEN_VIEW_LAYOUTS>,
) -> Result<(), VulkanError> {
    for (view, req_layout) in &group.inner.bound_view_layouts {
        let Some(tex) = view.texture() else { continue };
        let key = Arc::as_ptr(&tex.inner).addr();
        let (bm, mc, bl, lc) = view_subresource_range(view);
        let (me, le) = (bm.saturating_add(mc), bl.saturating_add(lc));
        if bm == me || bl == le {
            continue;
        }
        if seen.iter().any(|&(k, sbm, sme, sbl, sle, layout)| {
            k == key && bm < sme && sbm < me && bl < sle && sbl < le && layout != *req_layout
        }) {
            return Err(VulkanError::InvalidArgument(
                "conflicting image layouts required for overlapping bound texture subresources",
            ));
        }
        seen.push((key, bm, me, bl, le, *req_layout));
    }
    Ok(())
}

pub(crate) fn validate_graphics_group_views(
    encoder: &VulkanCommandEncoder,
    group: &VulkanBindGroup,
    seen: &mut SmallVec<SeenViewLayout, INLINE_SEEN_VIEW_LAYOUTS>,
) -> Result<(), VulkanError> {
    check_view_layout_conflicts(group, seen)?;
    for (view, req_layout) in &group.inner.bound_view_layouts {
        let Some(tex) = view.texture() else { continue };
        let key = Arc::as_ptr(&tex.inner).addr();
        let (bm, mc, bl, lc) = view_subresource_range(view);
        for mip in bm..bm.saturating_add(mc) {
            for layer in bl..bl.saturating_add(lc) {
                if let Some((_, _, current, _, _, _)) = encoder.local_images.get(&(key, mip, layer)) {
                    if current.layout != *req_layout {
                        return Err(VulkanError::InvalidArgument(
                            "bound texture subresource is in an incompatible layout for render pass",
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn queue_general_post_pass_transition(
    encoder: &mut VulkanCommandEncoder,
    tex: VulkanTexture,
    range: (u32, u32, u32, u32),
    req_layout: vk::ImageLayout,
) {
    if req_layout != vk::ImageLayout::GENERAL {
        return;
    }
    let (bm, mc, bl, lc) = range;
    let key = (Arc::as_ptr(&tex.inner).addr(), bm, mc, bl, lc);
    if encoder.pending_post_pass_transitions.iter().all(|(t, tbm, tmc, tbl, tlc)| {
        (Arc::as_ptr(&t.inner).addr(), *tbm, *tmc, *tbl, *tlc) != key
    }) {
        encoder.pending_post_pass_transitions.push((tex, bm, mc, bl, lc));
    }
}

pub(crate) fn record_graphics_view(
    encoder: &mut VulkanCommandEncoder,
    view: &VulkanTextureView,
    req_layout: vk::ImageLayout,
) {
    let Some(tex) = view.texture() else { return };
    let (key, req) = (Arc::as_ptr(&tex.inner).addr(), state_for_layout(req_layout));
    let range = view_subresource_range(view);
    for mip in range.0..range.0.saturating_add(range.1) {
        for layer in range.2..range.2.saturating_add(range.3) {
            let entry = encoder.local_images.entry((key, mip, layer))
                .or_insert_with(|| (tex.clone(), req, req, false, false, false));
            entry.2.stage |= req.stage;
            entry.2.access |= req.access;
        }
    }
    queue_general_post_pass_transition(encoder, tex, range, req_layout);
}

/// `VK_VENDOR_ID_MESA` (Khronos-assigned vendor ID reported by Mesa Lavapipe).
pub(crate) const MESA_VENDOR_ID: u32 = 0x10005;

/// Returns `true` on Mesa Lavapipe, where binding a graphics pipeline with zero color attachments
/// zeroes `pipe_blend_state` without restoring `independent_blend_enable` for the remainder of the
/// `VkCommandBuffer` (fixed upstream in Mesa MR !47201 / `ab63088beb`).
#[inline]
#[must_use]
pub(crate) const fn needs_lavapipe_mrt_split(vendor_id: u32, device_type: DeviceType) -> bool {
    vendor_id == MESA_VENDOR_ID && matches!(device_type, DeviceType::Cpu)
}

/// Returns `true` when an encoder must rotate to a fresh primary `VkCommandBuffer` before starting
/// a render pass with `color_attachment_count` color slots (including sparse `[None, Some(..)]`).
#[inline]
#[must_use]
pub(crate) const fn should_split_before_render_pass(
    needs_split: bool,
    color_attachment_count: usize,
) -> bool {
    needs_split && color_attachment_count > 1
}

/// Begins `next`, ends `*active`, and appends the ended buffer to `uses.prefix_cbs`.
///
/// On `begin` failure `*active` stays recording and `next` is pushed to `discarded`. On `end`
/// failure `next` is ended and pushed to `discarded`, and `*recording` is cleared so callers do not
/// end `*active` a second time.
pub(crate) fn rotate_command_buffer_with(
    active: &mut vk::CommandBuffer,
    recording: &mut bool,
    uses: &mut super::scratch::EncoderUses,
    discarded: &mut Vec<vk::CommandBuffer>,
    next: vk::CommandBuffer,
    begin: impl FnOnce(vk::CommandBuffer) -> vk::VkResult<()>,
    mut end: impl FnMut(vk::CommandBuffer) -> vk::VkResult<()>,
) -> Result<(), VulkanError> {
    if !*recording {
        discarded.push(next);
        return Err(VulkanError::InvalidArgument("command encoder is no longer recording"));
    }
    if let Err(err) = begin(next) {
        discarded.push(next);
        return Err(VulkanError::from_vk("vkBeginCommandBuffer", err));
    }
    let prev = *active;
    if let Err(err) = end(prev) {
        end(next).ok();
        discarded.push(next);
        *recording = false;
        return Err(VulkanError::from_vk("vkEndCommandBuffer", err));
    }
    uses.prefix_cbs.push(prev);
    uses.needs_mrt_cb_split = false;
    *active = next;
    Ok(())
}

impl VulkanCommandEncoder {
    /// Ends the active primary `VkCommandBuffer` and begins a fresh one from the same pool so
    /// Mesa Lavapipe reinitializes its per-command-buffer `rendering_state` (including
    /// `blend_state.independent_blend_enable`) before a subsequent MRT render pass.
    #[cold]
    #[inline(never)]
    pub(crate) fn split_command_buffer(&mut self) -> Result<(), VulkanError> {
        if !self.recording {
            return Err(VulkanError::InvalidArgument("command encoder is no longer recording"));
        }
        let Some(pool) = self.pool.as_mut() else {
            return Err(VulkanError::InvalidArgument("command encoder has no active command pool"));
        };
        let raw = &self.shared.raw;
        let next = pool.allocate_one(raw)?;
        let begin_info = vk::CommandBufferBeginInfo {
            flags: vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT,
            ..Default::default()
        };
        rotate_command_buffer_with(
            &mut self.active,
            &mut self.recording,
            &mut self.uses,
            &mut pool.discarded,
            next,
            // SAFETY: `next` was freshly allocated or reset from `pool` on `raw`.
            |cb| unsafe { raw.begin_command_buffer(cb, &begin_info) },
            // SAFETY: `cb` is currently recording on `raw` outside any render pass.
            |cb| unsafe { raw.end_command_buffer(cb) },
        )?;
        self.record_cmd(1);
        Ok(())
    }
}

pub struct VulkanRenderPass<'a> {
    pub(crate) encoder: &'a mut VulkanCommandEncoder,
    pub(crate) occlusion_query_set: Option<VulkanQuerySet>,
    pub(crate) active_occlusion_query: Option<u32>,
    pub(crate) end_timestamp: Option<(VulkanQuerySet, u32)>,
}

impl VulkanRenderPass<'_> {
    pub fn set_pipeline(&mut self, pipeline: &VulkanRenderPipeline) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &pipeline.inner.shared)?;
        if let Err(err) = crate::vulkan::multiview::validate_pipeline_view_mask(
            self.encoder.pass_binds.active_view_mask,
            pipeline.inner.view_mask,
        ) {
            self.encoder.pass_binds.clear_pipeline_layout();
            return Err(err);
        }
        if let Err(err) = crate::vulkan::exports::density_map::check_pipeline_compatibility(
            self.encoder.pass_binds.fragment_density_map,
            pipeline.inner.fragment_density_map,
        ) {
            self.encoder.pass_binds.clear_pipeline_layout();
            return Err(err);
        }
        self.encoder.pass_binds.set_graphics_pipeline(Arc::clone(pipeline.layout()), pipeline.required_vertex_slots());
        // SAFETY: `self.encoder.active` is inside an active render pass.
        unsafe { self.encoder.shared.raw.cmd_bind_pipeline(self.encoder.active, vk::PipelineBindPoint::GRAPHICS, pipeline.raw()) };
        if !pipeline.inner.has_color_targets
            && needs_lavapipe_mrt_split(
                self.encoder.shared.physical_properties.vendor_id,
                self.encoder.shared.adapter_info.device_type,
            )
        {
            self.encoder.uses.needs_mrt_cb_split = true;
        }
        self.encoder.pass_binds.dedup.retain_render_pipeline(&mut self.encoder.uses.render_pipelines, pipeline);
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
        self.encoder.pass_binds.clear_vertex_buffer(slot);
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        validate::validate_vertex_buffer(slot, self.encoder.shared.limits.max_vertex_buffers, buffer.usage(), buffer.size(), offset)?;
        // SAFETY: `buffer` is on the same device and retained, `slot` is in range, and `offset < buffer.size()`.
        unsafe { self.encoder.shared.raw.cmd_bind_vertex_buffers(self.encoder.active, slot, &[buffer.raw()], &[offset]) };
        self.encoder.pass_binds.set_vertex_buffer(slot);
        if self.encoder.pass_binds.dedup.retain_buffer(&mut self.encoder.uses.buffers, buffer) {
            self.encoder.note_buffer_access(buffer, ACCESS_VERTEX_INPUT, false);
        }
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
                self.encoder.active, buffer.raw(), offset, index_format_to_vk(format),
            );
        }
        self.encoder.pass_binds.set_index_buffer();
        if self.encoder.pass_binds.dedup.retain_buffer(&mut self.encoder.uses.buffers, buffer) {
            self.encoder.note_buffer_access(buffer, ACCESS_VERTEX_INPUT, false);
        }
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn set_viewport(&mut self, x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32) {
        match pass_state::flipped_viewport(x, y, width, height, min_depth, max_depth) {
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
        if !pass_state::flush_graphics_draw(self.encoder, false) { return; }
        // SAFETY: `flush_graphics_draw` verified an active pipeline, vertex slots, and compatible descriptor sets.
        unsafe { self.encoder.shared.raw.cmd_draw(self.encoder.active, vertices, instances, first_vertex, first_instance) };
        self.encoder.record_cmd(1);
    }

    pub fn draw_indexed(&mut self, indices: u32, instances: u32, first_index: u32, vertex_offset: i32, first_instance: u32) {
        if !pass_state::flush_graphics_draw(self.encoder, true) { return; }
        // SAFETY: `flush_graphics_draw` verified an active pipeline, index buffer, vertex slots, and compatible descriptor sets.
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
    pub(crate) end_timestamp: Option<(VulkanQuerySet, u32)>,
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
        self.encoder.pass_binds.dedup.retain_compute_pipeline(&mut self.encoder.uses.compute_pipelines, pipeline);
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
        if let Err(err) = pass_state::flush_compute(self.encoder) {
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
