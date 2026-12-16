//! Concrete Vulkan texture handle, subresource layout tracking, and image view creation.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::vk_ffi as vk;

use crate::types::{
    Extent3d, Label, Origin3d, TexelCopyTextureInfo, TextureAspect, TextureDimension,
    TextureFormat, TextureUsages, TextureViewDescriptor, TextureViewDimension,
};

use super::allocator::VulkanAllocation;
use super::descriptors::{VulkanTextureView, VulkanTextureViewInner};
use super::device::{ImageAccessState, VulkanDeviceShared};
use super::sync::RetainedObject;
use super::{VulkanError, lock_unpoison};

pub enum TextureMemoryKind {
    Owned(Option<VulkanAllocation>),
    External { drop_callback: Option<Box<dyn FnOnce() + Send + Sync>> },
    Swapchain,
}

pub(crate) struct VulkanTextureInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::Image,
    pub(crate) memory: TextureMemoryKind,
    pub(crate) format: TextureFormat,
    pub(crate) extent: Extent3d,
    pub(crate) mip_level_count: u32,
    pub(crate) array_layer_count: u32,
    pub(crate) sample_count: u32,
    pub(crate) dimension: TextureDimension,
    pub(crate) usage: TextureUsages,
    pub(crate) view_components: vk::ComponentMapping,
    pub(crate) subresource_states: Mutex<Vec<ImageAccessState>>,
    pub(crate) last_used_serial: AtomicU64,
    pub(crate) _live: Option<super::query::VkLive>,
}

impl VulkanTextureInner {
    #[inline]
    pub(crate) fn subresource_index(&self, mip: u32, layer: u32) -> usize {
        (mip as usize)
            .saturating_mul(self.array_layer_count as usize)
            .saturating_add(layer as usize)
    }

    pub(crate) fn snapshot_subresource(&self, mip: u32, layer: u32) -> ImageAccessState {
        let idx = self.subresource_index(mip, layer);
        lock_unpoison(&self.subresource_states)
            .get(idx)
            .copied()
            .unwrap_or(ImageAccessState::UNDEFINED)
    }

    pub(crate) fn mark_used(&self, serial: u64) {
        self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
    }
}

impl Drop for VulkanTextureInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        match &mut self.memory {
            TextureMemoryKind::Owned(alloc) => {
                let obj = RetainedObject::Image { raw: self.raw, allocation: alloc.take() };
                self.shared.sync.retire_at(&self.shared, used, obj);
            }
            TextureMemoryKind::External { drop_callback } => {
                if let Some(cb) = drop_callback.take() {
                    self.shared.sync.retire_at(&self.shared, used, RetainedObject::Callback(cb));
                }
            }
            TextureMemoryKind::Swapchain => {}
        }
    }
}

#[derive(Clone)]
pub struct VulkanTexture {
    pub(crate) inner: Arc<VulkanTextureInner>,
}

impl VulkanTexture {
    #[must_use] pub fn raw(&self) -> vk::Image { self.inner.raw }
    #[must_use] pub fn format(&self) -> TextureFormat { self.inner.format }
    #[must_use] pub fn extent(&self) -> Extent3d { self.inner.extent }
    #[must_use] pub fn size(&self) -> Extent3d { self.inner.extent }
    #[must_use] pub fn width(&self) -> u32 { self.inner.extent.width }
    #[must_use] pub fn height(&self) -> u32 { self.inner.extent.height }
    #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.inner.extent.depth_or_array_layers }
    #[must_use] pub fn dimension(&self) -> TextureDimension { self.inner.dimension }
    #[must_use] pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> {
        TexelCopyTextureInfo { texture: self, mip_level: 0, origin: Origin3d::ZERO, aspect: TextureAspect::All }
    }
    pub fn destroy(&self) {}
    #[must_use] pub fn mip_level_count(&self) -> u32 { self.inner.mip_level_count }
    #[must_use] pub fn array_layer_count(&self) -> u32 { self.inner.array_layer_count }
    #[must_use] pub fn sample_count(&self) -> u32 { self.inner.sample_count }
    #[must_use] pub fn usage(&self) -> TextureUsages { self.inner.usage }
    pub fn view_components(&self) -> vk::ComponentMapping { self.inner.view_components }
    #[must_use] pub fn is_dedicated_allocation(&self) -> bool {
        matches!(&self.inner.memory, TextureMemoryKind::Owned(Some(a)) if a.is_dedicated())
    }

    /// Returns the globally committed layout for `(mip_level, array_layer)`.
    #[must_use]
    pub fn committed_layout(&self, mip_level: u32, array_layer: u32) -> vk::ImageLayout {
        self.inner.snapshot_subresource(mip_level, array_layer).layout
    }

    /// Preferred post-write shader layout for non-swapchain textures so uploads, copies, and
    /// offscreen render passes leave textures immediately ready for shader sampling/storage access.
    #[must_use]
    pub(crate) fn post_write_shader_layout(&self) -> Option<vk::ImageLayout> {
        if matches!(self.inner.memory, TextureMemoryKind::Swapchain) {
            return None;
        }
        if self.inner.usage.contains(TextureUsages::TEXTURE_BINDING) {
            Some(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        } else if self.inner.usage.contains(TextureUsages::STORAGE_BINDING) {
            Some(vk::ImageLayout::GENERAL)
        } else {
            None
        }
    }

    pub fn create_view(&self, desc: &TextureViewDescriptor<Label<'_>>) -> Result<VulkanTextureView, VulkanError> {
        let format = desc.format.unwrap_or(self.inner.format);
        let dim = desc.dimension.unwrap_or(match self.inner.dimension {
            TextureDimension::D1 => TextureViewDimension::D1,
            TextureDimension::D2 if self.inner.array_layer_count > 1 => TextureViewDimension::D2Array,
            TextureDimension::D2 => TextureViewDimension::D2,
            TextureDimension::D3 => TextureViewDimension::D3,
        });
        let level_count = desc.mip_level_count.unwrap_or(self.inner.mip_level_count.saturating_sub(desc.base_mip_level)).max(1);
        let layer_count = desc.array_layer_count.unwrap_or(self.inner.array_layer_count.saturating_sub(desc.base_array_layer)).max(1);
        let info = vk::ImageViewCreateInfo {
            image: self.inner.raw,
            view_type: super::texture_view_dim_to_vk(dim),
            format: super::texture_format_to_vk(format),
            components: self.inner.view_components,
            subresource_range: vk::ImageSubresourceRange {
                aspect_mask: super::texture_aspect_flags(format, desc.aspect),
                base_mip_level: desc.base_mip_level,
                level_count,
                base_array_layer: desc.base_array_layer,
                layer_count,
            },
            ..Default::default()
        };
        // SAFETY: `self.inner.raw` is kept alive by the view's `Arc`.
        let raw = unsafe { self.inner.shared.raw.create_image_view(&info) }
            .map_err(|e| VulkanError::from_vk("vkCreateImageView", e))?;
        Ok(VulkanTextureView {
            inner: Arc::new(VulkanTextureViewInner {
                shared: Arc::clone(&self.inner.shared),
                raw,
                texture: Some(Arc::clone(&self.inner)),
                format,
                extent: self.inner.extent.mip_level_size(desc.base_mip_level, self.inner.dimension),
                sample_count: self.inner.sample_count,
                base_mip_level: desc.base_mip_level,
                mip_level_count: level_count,
                base_array_layer: desc.base_array_layer,
                array_layer_count: layer_count,
                last_used_serial: AtomicU64::new(0),
                _live: super::query::VkLive::new(&self.inner.shared.counters.texture_views),
            }),
        })
    }
}
