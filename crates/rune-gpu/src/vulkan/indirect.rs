//! Vulkan probing for `TEXTURE_BINDING_ARRAY`,
//! `SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING`, and
//! `MULTI_DRAW_INDIRECT_COUNT`, plus `VulkanRenderPass` multi-draw indirect encoding.

use std::ffi::CString;

use super::command::VulkanRenderPass;
use super::instance::VulkanInstanceShared;
use super::query::validate;
use super::readback::VulkanBuffer;
use super::vk_ffi as vk;
use super::{VulkanError, check_same_device};
use crate::types::Features;

/// Cached indirect-draw hardware capabilities from `VkPhysicalDeviceFeatures` and
/// `VkPhysicalDeviceLimits`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VulkanIndirectCaps {
    pub(crate) multi_draw_indirect: bool,
    pub(crate) max_draw_indirect_count: u32,
}

/// Computes adapter [`Features`] for descriptor-indexed texture binding arrays and
/// `VK_KHR_draw_indirect_count` from already-queried Vulkan capability flags.
#[must_use]
pub(crate) fn features_from_caps(
    sampled_image_non_uniform: bool,
    storage_buffer_non_uniform: bool,
    multi_draw_indirect: bool,
    has_draw_indirect_count_ext: bool,
) -> Features {
    let mut out = Features::empty();
    if sampled_image_non_uniform {
        out |= Features::TEXTURE_BINDING_ARRAY;
        if storage_buffer_non_uniform {
            out |= Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING;
        }
    }
    if multi_draw_indirect && has_draw_indirect_count_ext {
        out |= Features::MULTI_DRAW_INDIRECT_COUNT;
    }
    out
}

/// Probes descriptor-indexing and `VK_KHR_draw_indirect_count` support on `physical_device`.
#[must_use]
pub(crate) fn probe_adapter(
    instance: &VulkanInstanceShared,
    physical_device: vk::PhysicalDevice,
    device_api_version: u32,
    vk_features: &vk::PhysicalDeviceFeatures,
    supported_extensions: &[CString],
    max_draw_indirect_count: u32,
) -> (Features, VulkanIndirectCaps) {
    let has_ext = |name: &core::ffi::CStr| supported_extensions.iter().any(|e| e.as_c_str() == name);
    let can_indexing = (device_api_version >= vk::API_VERSION_1_2
        || has_ext(vk::EXT_DESCRIPTOR_INDEXING_NAME))
        && instance.raw.has_props2();
    let mut q_indexing = vk::PhysicalDeviceDescriptorIndexingFeatures::default();
    if can_indexing {
        let mut f2 = vk::PhysicalDeviceFeatures2::default();
        // SAFETY: `q_indexing` starts with `(s_type, p_next)` and stays live across the query.
        unsafe {
            vk::push_next(&mut f2, &mut q_indexing);
            instance.raw.get_physical_device_features2(physical_device, &mut f2);
        }
    }
    let multi_draw = vk_features.multi_draw_indirect == vk::TRUE;
    let features = features_from_caps(
        can_indexing && q_indexing.shader_sampled_image_array_non_uniform_indexing == vk::TRUE,
        can_indexing && q_indexing.shader_storage_buffer_array_non_uniform_indexing == vk::TRUE,
        multi_draw,
        has_ext(vk::KHR_DRAW_INDIRECT_COUNT_NAME),
    );
    (features, VulkanIndirectCaps { multi_draw_indirect: multi_draw, max_draw_indirect_count })
}

impl VulkanRenderPass<'_> {
    fn encode_multi_draw_indirect(
        &mut self,
        indexed: bool,
        buffer: &VulkanBuffer,
        offset: u64,
        count: u32,
    ) -> Result<(), VulkanError> {
        let stride: u32 = if indexed { 20 } else { 16 };
        let total = u64::from(stride) * u64::from(count);
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        validate::validate_indirect_buffer(buffer.usage(), buffer.size(), offset, total)?;
        if indexed {
            self.encoder.pass_binds.validate_index_buffer()?;
        }
        super::pass_state::flush_graphics(self.encoder)?;
        if count == 0 {
            return Ok(());
        }
        let caps = self.encoder.shared.indirect_caps;
        let step = if caps.multi_draw_indirect { caps.max_draw_indirect_count.max(1) } else { 1 };
        let mut done = 0u32;
        let mut cmds = 0u32;
        while done < count {
            let batch = (count - done).min(step);
            let cur_off = offset + u64::from(done) * u64::from(stride);
            // SAFETY: `buffer` range `offset..offset + total` is validated and retained below.
            unsafe {
                if indexed {
                    self.encoder.shared.raw.cmd_draw_indexed_indirect(self.encoder.active, buffer.raw(), cur_off, batch, stride);
                } else {
                    self.encoder.shared.raw.cmd_draw_indirect(self.encoder.active, buffer.raw(), cur_off, batch, stride);
                }
            }
            done += batch;
            cmds += 1;
        }
        self.encoder.note_buffer_access(buffer, super::buffer_hazard::ACCESS_DRAW_INDIRECT, false);
        self.encoder.uses.buffers.push(buffer.clone());
        self.encoder.record_cmd(cmds);
        Ok(())
    }

    fn encode_multi_draw_indirect_count(
        &mut self,
        indexed: bool,
        buffer: &VulkanBuffer,
        offset: u64,
        count_buffer: &VulkanBuffer,
        count_offset: u64,
        max_count: u32,
    ) -> Result<(), VulkanError> {
        if !self.encoder.shared.features.contains(Features::MULTI_DRAW_INDIRECT_COUNT)
            || !self.encoder.shared.raw.has_draw_indirect_count()
        {
            return Err(VulkanError::Unsupported(
                "multi_draw_indirect_count requires Features::MULTI_DRAW_INDIRECT_COUNT",
            ));
        }
        if max_count > self.encoder.shared.indirect_caps.max_draw_indirect_count {
            return Err(VulkanError::InvalidArgument(
                "multi_draw_indirect_count max_count exceeds device maxDrawIndirectCount",
            ));
        }
        let stride: u32 = if indexed { 20 } else { 16 };
        let total = u64::from(stride) * u64::from(max_count);
        check_same_device(&self.encoder.shared, &buffer.inner.shared)?;
        check_same_device(&self.encoder.shared, &count_buffer.inner.shared)?;
        validate::validate_indirect_buffer(buffer.usage(), buffer.size(), offset, total)?;
        validate::validate_indirect_buffer(count_buffer.usage(), count_buffer.size(), count_offset, 4)?;
        if indexed {
            self.encoder.pass_binds.validate_index_buffer()?;
        }
        super::pass_state::flush_graphics(self.encoder)?;
        if max_count == 0 {
            return Ok(());
        }
        // SAFETY: `VK_KHR_draw_indirect_count` is enabled, `max_count <= maxDrawIndirectCount`,
        // and both buffers are validated and retained in `self.encoder.uses.buffers`.
        unsafe {
            if indexed {
                self.encoder.shared.raw.cmd_draw_indexed_indirect_count(
                    self.encoder.active, buffer.raw(), offset, count_buffer.raw(), count_offset, max_count, stride,
                );
            } else {
                self.encoder.shared.raw.cmd_draw_indirect_count(
                    self.encoder.active, buffer.raw(), offset, count_buffer.raw(), count_offset, max_count, stride,
                );
            }
        }
        self.encoder.note_buffer_access(buffer, super::buffer_hazard::ACCESS_DRAW_INDIRECT, false);
        self.encoder.note_buffer_access(count_buffer, super::buffer_hazard::ACCESS_DRAW_INDIRECT, false);
        self.encoder.uses.buffers.push(buffer.clone());
        self.encoder.uses.buffers.push(count_buffer.clone());
        self.encoder.record_cmd(1);
        Ok(())
    }

    pub fn multi_draw_indirect(&mut self, buffer: &VulkanBuffer, offset: u64, count: u32) -> Result<(), VulkanError> {
        self.encode_multi_draw_indirect(false, buffer, offset, count)
    }

    pub fn multi_draw_indexed_indirect(&mut self, buffer: &VulkanBuffer, offset: u64, count: u32) -> Result<(), VulkanError> {
        self.encode_multi_draw_indirect(true, buffer, offset, count)
    }

    pub fn multi_draw_indirect_count(&mut self, buffer: &VulkanBuffer, offset: u64, count_buffer: &VulkanBuffer, count_offset: u64, max_count: u32) -> Result<(), VulkanError> {
        self.encode_multi_draw_indirect_count(false, buffer, offset, count_buffer, count_offset, max_count)
    }

    pub fn multi_draw_indexed_indirect_count(&mut self, buffer: &VulkanBuffer, offset: u64, count_buffer: &VulkanBuffer, count_offset: u64, max_count: u32) -> Result<(), VulkanError> {
        self.encode_multi_draw_indirect_count(true, buffer, offset, count_buffer, count_offset, max_count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_from_caps_gates_each_flag_independently() {
        assert_eq!(features_from_caps(false, false, false, false), Features::empty());
        assert_eq!(features_from_caps(true, false, false, false), Features::TEXTURE_BINDING_ARRAY);
        assert_eq!(
            features_from_caps(true, true, false, false),
            Features::TEXTURE_BINDING_ARRAY
                | Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING,
        );
        assert_eq!(features_from_caps(false, false, false, true), Features::empty());
        assert_eq!(features_from_caps(false, false, true, false), Features::empty());
        assert_eq!(features_from_caps(false, false, true, true), Features::MULTI_DRAW_INDIRECT_COUNT);
    }
}
