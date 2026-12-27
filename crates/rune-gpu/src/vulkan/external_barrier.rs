//! Tracked external/foreign Vulkan queue-family ownership transfer and layout barriers.

use std::sync::Arc;

use super::command::VulkanCommandEncoder;
use super::device::{ImageAccessState, TextureMemoryKind, VulkanTexture};
use super::sync::fixup::resolve_src_stage;
use super::vk_ffi as vk;
use super::{VulkanError, check_same_device};

/// Queue-family endpoint for [`ExternalBarrierOp`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalQueueFamily {
    /// `VK_QUEUE_FAMILY_FOREIGN_EXT` (requires `has_queue_family_foreign()` and an external
    /// texture).
    Foreign,
    /// `VK_QUEUE_FAMILY_EXTERNAL` (requires Vulkan 1.1+ or `VK_KHR_external_memory`, and an
    /// external texture).
    External,
    /// `VK_QUEUE_FAMILY_IGNORED` (same-queue layout transition only; sets both `src` and `dst`
    /// queue-family indices to `VK_QUEUE_FAMILY_IGNORED` per
    /// `VUID-VkImageMemoryBarrier-image-09117` / `09118`). Valid on external and owned textures.
    Ignored,
}

/// Tracked external image barrier operation recorded by
/// `CommandEncoder::record_external_image_barrier`.
///
/// Uses raw `u32` Vulkan layout, pipeline-stage, and access values so callers do not depend on
/// internal Vulkan FFI types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalBarrierOp {
    /// Acquire ownership from `src_queue` into Rune's graphics queue (or perform a same-queue
    /// transition when `Ignored`) and transition `old_layout` -> `new_layout`.
    Acquire {
        src_queue: ExternalQueueFamily,
        /// Raw `VkImageLayout` (typically `GENERAL` or `UNDEFINED`).
        old_layout: u32,
        /// Raw `VkImageLayout` (must not be `UNDEFINED` or `PREINITIALIZED`).
        new_layout: u32,
        /// Non-zero raw `VkPipelineStageFlags`.
        dst_stage: u32,
        /// Raw `VkAccessFlags`.
        dst_access: u32,
    },
    /// Release ownership from Rune's graphics queue to `dst_queue` (or perform a same-queue
    /// transition when `Ignored`) into `new_layout`, resolving `old_layout`, `src_stage`, and
    /// `src_access` from the encoder's tracked state (falling back to committed global state).
    Release {
        dst_queue: ExternalQueueFamily,
        /// Raw `VkImageLayout` (typically `GENERAL`; must not be `UNDEFINED` or `PREINITIALIZED`).
        new_layout: u32,
    },
}

fn validate_queue_family(
    qf: ExternalQueueFamily,
    is_external_tex: bool,
    is_swapchain_tex: bool,
    has_foreign: bool,
    has_external: bool,
) -> Result<(), VulkanError> {
    if is_swapchain_tex {
        return Err(VulkanError::InvalidArgument(
            "record_external_image_barrier cannot target a swapchain texture",
        ));
    }
    match qf {
        ExternalQueueFamily::Foreign => {
            if !has_foreign {
                return Err(VulkanError::Unsupported(
                    "VK_EXT_queue_family_foreign is not enabled on this device",
                ));
            }
            if !is_external_tex {
                return Err(VulkanError::InvalidArgument(
                    "ExternalQueueFamily::Foreign requires an external texture",
                ));
            }
        }
        ExternalQueueFamily::External => {
            if !has_external {
                return Err(VulkanError::Unsupported(
                    "VK_QUEUE_FAMILY_EXTERNAL requires Vulkan 1.1+ or VK_KHR_external_memory",
                ));
            }
            if !is_external_tex {
                return Err(VulkanError::InvalidArgument(
                    "ExternalQueueFamily::External requires an external texture",
                ));
            }
        }
        ExternalQueueFamily::Ignored => {}
    }
    Ok(())
}

impl VulkanCommandEncoder {
    /// Records an external/foreign queue-family ownership transfer and layout barrier for `tex`
    /// (mip 0, layer 0, color aspect), keeping `local_images`, `uses.textures`,
    /// `uses.touched_images`, and post-submit `subresource_states` synchronized.
    ///
    /// # Safety
    /// `tex` must be a live texture on this device and `op` must match its actual queue-family
    /// ownership and valid Vulkan layout/stage/access masks.
    pub(crate) unsafe fn record_external_image_barrier(
        &mut self,
        tex: &VulkanTexture,
        op: ExternalBarrierOp,
    ) -> Result<(), VulkanError> {
        check_same_device(&self.shared, &tex.inner.shared)?;
        if !self.recording {
            return Err(VulkanError::InvalidArgument(
                "record_external_image_barrier: command encoder is not recording",
            ));
        }
        if tex.inner.mip_level_count != 1 || tex.inner.array_layer_count != 1 {
            return Err(VulkanError::InvalidArgument(
                "record_external_image_barrier requires a single-mip, single-layer texture",
            ));
        }
        if tex.format().is_depth_stencil_format() {
            return Err(VulkanError::InvalidArgument(
                "record_external_image_barrier requires a color texture",
            ));
        }

        let is_external_tex = matches!(tex.inner.memory, TextureMemoryKind::External { .. });
        let is_swapchain_tex = matches!(tex.inner.memory, TextureMemoryKind::Swapchain);
        let api_version = self
            .shared
            .physical_properties
            .api_version
            .min(self.shared.instance.api_version);
        let has_external = api_version >= vk::API_VERSION_1_1
            || self
                .shared
                .enabled_extensions
                .iter()
                .any(|&e| e == c"VK_KHR_external_memory");
        let qf = match op {
            ExternalBarrierOp::Acquire { src_queue, .. } => src_queue,
            ExternalBarrierOp::Release { dst_queue, .. } => dst_queue,
        };
        validate_queue_family(
            qf,
            is_external_tex,
            is_swapchain_tex,
            self.shared.has_queue_family_foreign,
            has_external,
        )?;

        self.flush_pending_transfer_barrier();

        let key = (Arc::as_ptr(&tex.inner).addr(), 0u32, 0u32);
        let local_qf = self.shared.graphics_queue_family;

        let (src_stage, dst_stage, src_access, dst_access, old_layout, new_layout, src_qf, dst_qf) =
            match op {
                ExternalBarrierOp::Acquire {
                    src_queue,
                    old_layout,
                    new_layout,
                    dst_stage,
                    dst_access,
                } => {
                    let old_l = vk::ImageLayout::from_raw(old_layout as i32);
                    let new_l = vk::ImageLayout::from_raw(new_layout as i32);
                    let dst_s = vk::PipelineStageFlags::from_raw(dst_stage);
                    let dst_a = vk::AccessFlags::from_raw(dst_access);
                    if dst_s.is_empty() {
                        return Err(VulkanError::InvalidArgument(
                            "record_external_image_barrier: Acquire dst_stage must be non-zero",
                        ));
                    }
                    if matches!(
                        new_l,
                        vk::ImageLayout::UNDEFINED | vk::ImageLayout::PREINITIALIZED
                    ) {
                        return Err(VulkanError::InvalidArgument(
                            "record_external_image_barrier: new_layout must not be UNDEFINED or PREINITIALIZED",
                        ));
                    }
                    let final_state = ImageAccessState {
                        layout: new_l,
                        stage: dst_s,
                        access: dst_a,
                    };
                    match src_queue {
                        ExternalQueueFamily::Foreign | ExternalQueueFamily::External => {
                            let src_qf = if src_queue == ExternalQueueFamily::Foreign {
                                vk::QUEUE_FAMILY_FOREIGN_EXT
                            } else {
                                vk::QUEUE_FAMILY_EXTERNAL
                            };
                            if let Some(entry) = self.local_images.get_mut(&key) {
                                entry.2 = final_state;
                            } else {
                                let assumed = ImageAccessState {
                                    layout: old_l,
                                    stage: vk::PipelineStageFlags::TOP_OF_PIPE,
                                    access: vk::AccessFlags::empty(),
                                };
                                self.local_images.insert(
                                    key,
                                    (tex.clone(), assumed, final_state, true, false, true),
                                );
                            }
                            (
                                vk::PipelineStageFlags::TOP_OF_PIPE,
                                dst_s,
                                vk::AccessFlags::empty(),
                                dst_a,
                                old_l,
                                new_l,
                                src_qf,
                                local_qf,
                            )
                        }
                        ExternalQueueFamily::Ignored => {
                            let (src_s, src_a) =
                                if let Some(entry) = self.local_images.get_mut(&key) {
                                    let cur = entry.2;
                                    entry.2 = final_state;
                                    (resolve_src_stage(cur.stage, cur.access), cur.access)
                                } else {
                                    let snap = tex.inner.snapshot_subresource(0, 0);
                                    let src_s = resolve_src_stage(snap.stage, snap.access);
                                    let assumed = ImageAccessState {
                                        layout: old_l,
                                        stage: src_s,
                                        access: snap.access,
                                    };
                                    self.local_images.insert(
                                        key,
                                        (tex.clone(), assumed, final_state, true, false, false),
                                    );
                                    (src_s, snap.access)
                                };
                            (
                                src_s,
                                dst_s,
                                src_a,
                                dst_a,
                                old_l,
                                new_l,
                                vk::QUEUE_FAMILY_IGNORED,
                                vk::QUEUE_FAMILY_IGNORED,
                            )
                        }
                    }
                }
                ExternalBarrierOp::Release { dst_queue, new_layout } => {
                    let new_l = vk::ImageLayout::from_raw(new_layout as i32);
                    if matches!(
                        new_l,
                        vk::ImageLayout::UNDEFINED | vk::ImageLayout::PREINITIALIZED
                    ) {
                        return Err(VulkanError::InvalidArgument(
                            "record_external_image_barrier: new_layout must not be UNDEFINED or PREINITIALIZED",
                        ));
                    }
                    let final_state = ImageAccessState {
                        layout: new_l,
                        stage: vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        access: vk::AccessFlags::empty(),
                    };
                    let (old_l, src_s, src_a) =
                        if let Some(entry) = self.local_images.get_mut(&key) {
                            let cur = entry.2;
                            entry.2 = final_state;
                            (cur.layout, resolve_src_stage(cur.stage, cur.access), cur.access)
                        } else {
                            let mut snap = tex.inner.snapshot_subresource(0, 0);
                            let src_s = resolve_src_stage(snap.stage, snap.access);
                            snap.stage = src_s;
                            self.local_images
                                .insert(key, (tex.clone(), snap, final_state, true, false, false));
                            (snap.layout, src_s, snap.access)
                        };
                    let (src_qf, dst_qf) = match dst_queue {
                        ExternalQueueFamily::Foreign => (local_qf, vk::QUEUE_FAMILY_FOREIGN_EXT),
                        ExternalQueueFamily::External => (local_qf, vk::QUEUE_FAMILY_EXTERNAL),
                        ExternalQueueFamily::Ignored => {
                            (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
                        }
                    };
                    (
                        src_s,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        src_a,
                        vk::AccessFlags::empty(),
                        old_l,
                        new_l,
                        src_qf,
                        dst_qf,
                    )
                }
            };

        let barrier = vk::ImageMemoryBarrier {
            src_access_mask: src_access,
            dst_access_mask: dst_access,
            old_layout,
            new_layout,
            src_queue_family_index: src_qf,
            dst_queue_family_index: dst_qf,
            image: tex.raw(),
            subresource_range: vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            },
            ..Default::default()
        };
        // SAFETY: `self.active` is recording, `tex` belongs to this device and is retained in
        // `self.uses.textures` below, and caller upholds ownership and layout/stage/access rules.
        unsafe {
            self.shared.raw.cmd_pipeline_barrier(
                self.active,
                src_stage,
                dst_stage,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
        self.record_cmd(1);
        self.uses.touched_images.push(tex.raw());
        self.uses.textures.push(tex.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vulkan::sync::fixup::{FixupTransition, plan_batch_layout_fixups};

    #[test]
    fn validates_queue_family_requirements() {
        assert!(validate_queue_family(ExternalQueueFamily::Foreign, true, false, true, true).is_ok());
        assert!(validate_queue_family(ExternalQueueFamily::Foreign, true, false, false, true).is_err());
        assert!(validate_queue_family(ExternalQueueFamily::Foreign, false, false, true, true).is_err());
        assert!(validate_queue_family(ExternalQueueFamily::External, true, false, false, true).is_ok());
        assert!(validate_queue_family(ExternalQueueFamily::External, true, false, false, false).is_err());
        assert!(validate_queue_family(ExternalQueueFamily::External, false, false, false, true).is_err());
        assert!(validate_queue_family(ExternalQueueFamily::Ignored, false, false, false, false).is_ok());
        assert!(validate_queue_family(ExternalQueueFamily::Ignored, false, true, true, true).is_err());
    }

    #[test]
    fn resolve_src_stage_promotes_bottom_of_pipe_with_access() {
        assert_eq!(
            resolve_src_stage(vk::PipelineStageFlags::BOTTOM_OF_PIPE, vk::AccessFlags::empty()),
            vk::PipelineStageFlags::BOTTOM_OF_PIPE
        );
        assert_eq!(
            resolve_src_stage(
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::AccessFlags::MEMORY_WRITE,
            ),
            vk::PipelineStageFlags::ALL_COMMANDS
        );
    }

    #[test]
    fn skip_preamble_fixup_suppresses_memory_barrier_and_advances_state() {
        let color = ImageAccessState {
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            stage: vk::PipelineStageFlags::ALL_COMMANDS,
            access: vk::AccessFlags::MEMORY_WRITE,
        };
        let acquire = FixupTransition {
            tex_key: 42,
            image: vk::Image::from_raw(0x42),
            aspect_mask: vk::ImageAspectFlags::COLOR,
            mip: 0,
            layer: 0,
            assumed_initial: ImageAccessState::UNDEFINED,
            final_state: color,
            first_use_barrier: true,
            skip_preamble_fixup: true,
            required_aspects: vk::ImageAspectFlags::empty(),
            final_valid_aspects: None,
        };
        let plans = plan_batch_layout_fixups(&[vec![acquire]], |_, _, _| ImageAccessState::GENERAL);
        assert!(plans[0].is_empty());
    }
}