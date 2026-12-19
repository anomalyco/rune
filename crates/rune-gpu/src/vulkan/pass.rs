//! Scoped Vulkan render and compute pass encoders backed by [`VulkanCommandEncoder`].

use std::sync::Arc;

use crate::types::{Color, IndexFormat};

use super::VulkanCommandEncoder;
use crate::vulkan::buffer::VulkanBuffer;
use crate::vulkan::descriptors::VulkanBindGroup;
use crate::vulkan::pass_state;
use crate::vulkan::pipeline::{VulkanComputePipeline, VulkanRenderPipeline};
use crate::vulkan::query::{VulkanQuerySet, validate};
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanError, check_same_device, index_format_to_vk};

pub struct VulkanRenderPass<'a> {
    pub(crate) encoder: &'a mut VulkanCommandEncoder,
    pub(crate) occlusion_query_set: Option<VulkanQuerySet>,
    pub(crate) active_occlusion_query: Option<u32>,
    pub(crate) end_timestamp: Option<(VulkanQuerySet, u32)>,
}

impl VulkanRenderPass<'_> {
    pub fn set_pipeline(&mut self, pipeline: &VulkanRenderPipeline) -> Result<(), VulkanError> {
        check_same_device(&self.encoder.shared, &pipeline.inner.shared)?;
        self.encoder.pass_binds.set_graphics_pipeline(Arc::clone(pipeline.layout()), pipeline.required_vertex_slots());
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
        self.encoder.pass_binds.clear_vertex_buffer(slot);
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        validate::validate_vertex_buffer(slot, self.encoder.shared.limits.max_vertex_buffers, buffer.usage(), buffer.size(), offset)?;
        // SAFETY: `buffer` is on the same device and retained, `slot` is in range, and `offset < buffer.size()`.
        unsafe { self.encoder.shared.raw.cmd_bind_vertex_buffers(self.encoder.active, slot, &[buffer.raw()], &[offset]) };
        self.encoder.pass_binds.set_vertex_buffer(slot);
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
                self.encoder.active, buffer.raw(), offset, index_format_to_vk(format),
            );
        }
        self.encoder.pass_binds.set_index_buffer();
        self.encoder.uses.buffers.push(buffer.clone());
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
