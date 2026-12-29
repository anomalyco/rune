//! Concrete Vulkan texture handle, subresource layout tracking, and image view creation.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::vk_ffi as vk;

use crate::types::{
    Extent3d, Features, Label, Origin3d, TexelCopyTextureInfo, TextureAspect, TextureDescriptor,
    TextureDimension, TextureFormat, TextureFormatFeatureFlags, TextureUsages,
    TextureViewDescriptor, TextureViewDimension,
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

/// Returns the layout every newly created owned texture transitions to after lazy zero-init
/// (or `UNDEFINED` for `TRANSIENT_ATTACHMENT`, which skips lazy zero-init).
#[must_use]
pub(crate) fn initial_texture_layout(usage: TextureUsages) -> vk::ImageLayout {
    if usage.contains(TextureUsages::TRANSIENT_ATTACHMENT) {
        vk::ImageLayout::UNDEFINED
    } else if usage.contains(TextureUsages::TEXTURE_BINDING) {
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
    } else if usage.contains(TextureUsages::STORAGE_BINDING) {
        vk::ImageLayout::GENERAL
    } else {
        vk::ImageLayout::TRANSFER_DST_OPTIMAL
    }
}

/// Computes `VkImageCreateInfo::usage` for an owned texture, omitting implicit `TRANSFER_DST` for
/// `TRANSIENT_ATTACHMENT` images (`VUID-VkImageCreateInfo-usage-00963`).
#[must_use]
pub(crate) fn owned_image_usage_to_vk(
    usage: TextureUsages,
    format: TextureFormat,
) -> vk::ImageUsageFlags {
    let vk_usage = super::texture_usage_to_vk(usage, format);
    if usage.contains(TextureUsages::TRANSIENT_ATTACHMENT) {
        vk_usage
    } else {
        vk_usage | vk::ImageUsageFlags::TRANSFER_DST
    }
}

/// Texture usages that map to Vulkan image-view-compatible usage bits
/// (`SAMPLED`, `STORAGE`, `COLOR_ATTACHMENT`, or `DEPTH_STENCIL_ATTACHMENT`).
pub(crate) const VIEW_COMPATIBLE_TEXTURE_USAGES: TextureUsages = TextureUsages::TEXTURE_BINDING
    .union(TextureUsages::STORAGE_BINDING)
    .union(TextureUsages::RENDER_ATTACHMENT);

/// Resolved Vulkan `VkImageView` creation plan for [`VulkanTexture::create_view`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VulkanViewUsagePlan {
    /// Neither the texture nor the non-copy view usage contains an image-view-compatible bit
    /// (`TEXTURE_BINDING | STORAGE_BINDING | RENDER_ATTACHMENT`). Skip `vkCreateImageView`
    /// and store `vk::ImageView::null()` (following Dawn's Vulkan `TextureView::Initialize`).
    SkipVkImageView,
    /// Create a `VkImageView`, optionally chaining `VkImageViewUsageCreateInfo` with
    /// `TRANSFER_SRC | TRANSFER_DST` stripped.
    CreateVkImageView { override_usage: Option<vk::ImageUsageFlags> },
}

/// Resolves and validates a texture view's effective [`TextureUsages`] and Vulkan
/// `VkImageView` / `VkImageViewUsageCreateInfo` plan.
///
/// Follows Dawn's Vulkan `TextureView::Initialize` to preserve WebGPU parity with Metal and DX12:
/// copy-only textures and copy-only `desc.usage` subsets succeed with
/// [`VulkanViewUsagePlan::SkipVkImageView`] instead of calling `vkCreateImageView` on a
/// transfer-only image (`VUID-VkImageViewCreateInfo-image-04441`) or chaining transfer-only flags
/// into `VkImageViewUsageCreateInfo`. When a `VkImageView` is created with narrowed usage,
/// `TRANSFER_SRC | TRANSFER_DST` are stripped from `VkImageViewUsageCreateInfo::usage`.
pub(crate) fn resolve_texture_view_usage(
    texture_usage: TextureUsages,
    requested_usage: Option<TextureUsages>,
    format: TextureFormat,
    has_extended_usage: bool,
) -> Result<(TextureUsages, VulkanViewUsagePlan), VulkanError> {
    let view_usage = requested_usage.unwrap_or(texture_usage);
    if view_usage.is_empty()
        || !TextureUsages::all().contains(view_usage)
        || !texture_usage.contains(view_usage)
    {
        return Err(VulkanError::InvalidArgument(
            "texture view usage must be a non-empty subset of texture usage",
        ));
    }
    validate_transient_texture_usage(view_usage)?;
    let non_copy_view = view_usage - (TextureUsages::COPY_SRC | TextureUsages::COPY_DST);
    if !texture_usage.intersects(VIEW_COMPATIBLE_TEXTURE_USAGES)
        || !non_copy_view.intersects(VIEW_COMPATIBLE_TEXTURE_USAGES)
    {
        return Ok((view_usage, VulkanViewUsagePlan::SkipVkImageView));
    }
    let vk_view_usage = super::texture_usage_to_vk(non_copy_view, format);
    let override_usage = (has_extended_usage
        && view_usage != texture_usage
        && !vk_view_usage.is_empty())
    .then_some(vk_view_usage);
    Ok((view_usage, VulkanViewUsagePlan::CreateVkImageView { override_usage }))
}

/// Validates that `TRANSIENT_ATTACHMENT` is paired solely with `RENDER_ATTACHMENT`
/// (`VUID-VkImageCreateInfo-usage-00963` and `VUID-VkImageCreateInfo-usage-00966`).
pub(crate) fn validate_transient_texture_usage(usage: TextureUsages) -> Result<(), VulkanError> {
    if !usage.contains(TextureUsages::TRANSIENT_ATTACHMENT) {
        return Ok(());
    }
    if !usage.contains(TextureUsages::RENDER_ATTACHMENT) {
        return Err(VulkanError::InvalidArgument(
            "TRANSIENT_ATTACHMENT texture usage requires RENDER_ATTACHMENT",
        ));
    }
    let allowed = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TRANSIENT_ATTACHMENT;
    if !(usage - allowed).is_empty() {
        return Err(VulkanError::InvalidArgument(
            "TRANSIENT_ATTACHMENT texture usage may only be combined with RENDER_ATTACHMENT",
        ));
    }
    Ok(())
}

/// Returns `true` when `view` or its backing texture was created with `TRANSIENT_ATTACHMENT`.
#[must_use]
pub(crate) fn is_transient_view(view: &VulkanTextureView) -> bool {
    view.inner.usage.contains(TextureUsages::TRANSIENT_ATTACHMENT)
        || view
            .inner
            .texture
            .as_ref()
            .is_some_and(|t| t.usage.contains(TextureUsages::TRANSIENT_ATTACHMENT))
}

/// Returns `UNDEFINED` for transient attachments that do not load prior contents so tile-based
/// GPUs can avoid loading or committing backing memory before the render pass.
#[must_use]
pub(crate) const fn attachment_initial_layout(
    transient: bool,
    loads_prior: bool,
    active_layout: vk::ImageLayout,
) -> vk::ImageLayout {
    if transient && !loads_prior {
        vk::ImageLayout::UNDEFINED
    } else {
        active_layout
    }
}

/// Returns the depth/stencil aspect flags enabled by `format` and `include_depth` / `include_stencil`.
#[must_use]
pub(crate) fn depth_stencil_aspect_mask(
    format: TextureFormat,
    include_depth: bool,
    include_stencil: bool,
) -> vk::ImageAspectFlags {
    let mut mask = vk::ImageAspectFlags::empty();
    if include_depth && format.has_depth_aspect() {
        mask |= vk::ImageAspectFlags::DEPTH;
    }
    if include_stencil && format.has_stencil_aspect() {
        mask |= vk::ImageAspectFlags::STENCIL;
    }
    mask
}

/// Validates that every transient attachment aspect requested with `LoadOp::Load` is currently
/// initialized (not in `UNDEFINED` layout and present in `valid_aspects`).
pub(crate) fn validate_transient_attachment_load(
    required_aspects: vk::ImageAspectFlags,
    current_layout: vk::ImageLayout,
    valid_aspects: vk::ImageAspectFlags,
) -> Result<(), VulkanError> {
    if required_aspects.is_empty() {
        return Ok(());
    }
    if current_layout == vk::ImageLayout::UNDEFINED || !valid_aspects.contains(required_aspects) {
        let msg = if required_aspects.contains(vk::ImageAspectFlags::COLOR) {
            "cannot load uninitialized or discarded transient color attachment"
        } else {
            "cannot load uninitialized or discarded transient depth/stencil attachment"
        };
        return Err(VulkanError::InvalidArgument(msg));
    }
    Ok(())
}

/// Computes the tracked post-pass subresource state for a transient attachment: preserves
/// `active_state` when at least one aspect was stored, and marks the layout back to `UNDEFINED`
/// (retaining stage and access masks so later transitions order after prior attachment writes)
/// when all aspects were discarded.
#[must_use]
pub(crate) const fn transient_post_pass_state(
    active_state: ImageAccessState,
    stored_aspects: vk::ImageAspectFlags,
) -> ImageAccessState {
    if stored_aspects.is_empty() {
        ImageAccessState {
            layout: vk::ImageLayout::UNDEFINED,
            ..active_state
        }
    } else {
        active_state
    }
}

/// Initializes per-subresource valid-aspect tracking for `TRANSIENT_ATTACHMENT` textures (`None`
/// for non-transient textures to avoid extra allocation and locking).
#[must_use]
pub(crate) fn initial_transient_valid_aspects(
    usage: TextureUsages,
    format: TextureFormat,
    init_layout: vk::ImageLayout,
    subresources: usize,
) -> Option<Mutex<Vec<vk::ImageAspectFlags>>> {
    if !usage.contains(TextureUsages::TRANSIENT_ATTACHMENT) {
        return None;
    }
    let valid = if init_layout == vk::ImageLayout::UNDEFINED {
        vk::ImageAspectFlags::empty()
    } else {
        super::texture_aspect_flags(format, TextureAspect::All)
    };
    Some(Mutex::new(vec![valid; subresources]))
}

/// Validates a `TextureDescriptor` against WebGPU rules and device capabilities.
pub(crate) fn validate_texture_desc(
    shared: &VulkanDeviceShared,
    desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
) -> Result<(), VulkanError> {
    if desc.size.width == 0 || desc.size.height == 0 || desc.size.depth_or_array_layers == 0 {
        return Err(VulkanError::InvalidArgument("texture extent dimensions must be non-zero"));
    }
    match desc.dimension {
        TextureDimension::D1 => {
            if desc.size.width > shared.limits.max_texture_dimension_1d
                || desc.size.height != 1
                || desc.size.depth_or_array_layers != 1
            {
                return Err(VulkanError::InvalidArgument("invalid 1D texture extent"));
            }
        }
        TextureDimension::D2 => {
            if desc.size.width > shared.limits.max_texture_dimension_2d
                || desc.size.height > shared.limits.max_texture_dimension_2d
                || desc.size.depth_or_array_layers > shared.limits.max_texture_array_layers
            {
                return Err(VulkanError::InvalidArgument("2D texture extent exceeds device limits"));
            }
        }
        TextureDimension::D3 => {
            let max_3d = shared.limits.max_texture_dimension_3d;
            if desc.size.width > max_3d
                || desc.size.height > max_3d
                || desc.size.depth_or_array_layers > max_3d
            {
                return Err(VulkanError::InvalidArgument("3D texture extent exceeds device limits"));
            }
        }
    }
    let max_mips = desc.size.max_mips(desc.dimension);
    if desc.mip_level_count == 0 || desc.mip_level_count > max_mips {
        return Err(VulkanError::InvalidArgument("texture mip_level_count out of range"));
    }
    if desc.usage.is_empty() {
        return Err(VulkanError::InvalidArgument("texture usage must not be empty"));
    }
    if !TextureUsages::all().contains(desc.usage) {
        return Err(VulkanError::InvalidArgument("texture usage contains unknown bits"));
    }
    validate_transient_texture_usage(desc.usage)?;
    if desc.format.is_multi_planar_format() {
        return Err(VulkanError::Unsupported(
            "multi-planar texture formats are not supported for owned creation",
        ));
    }
    if desc.format.is_compressed() {
        validate_compressed_texture_desc(shared.features, desc)?;
    }
    validate_sample_count(shared, desc)?;
    for &vf in desc.view_formats {
        if vf.remove_srgb_suffix() != desc.format.remove_srgb_suffix() {
            return Err(VulkanError::InvalidArgument(
                "texture view_format is incompatible with texture format",
            ));
        }
    }
    Ok(())
}

fn validate_compressed_texture_desc(
    features: Features,
    desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
) -> Result<(), VulkanError> {
    let required = desc.format.required_features();
    if required.is_empty() || !features.contains(required) {
        return Err(VulkanError::Unsupported("compressed texture format feature is not enabled"));
    }
    match desc.dimension {
        TextureDimension::D2 => {}
        TextureDimension::D3 => {
            let sliced = if desc.format.is_bcn() {
                Some(Features::TEXTURE_COMPRESSION_BC_SLICED_3D)
            } else if desc.format.is_astc() {
                Some(Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D)
            } else {
                None
            };
            if sliced.is_none_or(|f| !features.contains(f)) {
                return Err(VulkanError::InvalidArgument(
                    "compressed texture format does not support D3",
                ));
            }
        }
        TextureDimension::D1 => {
            return Err(VulkanError::InvalidArgument(
                "compressed texture format does not support D1",
            ));
        }
    }
    let allowed = TextureUsages::COPY_SRC | TextureUsages::COPY_DST | TextureUsages::TEXTURE_BINDING;
    if !(desc.usage - allowed).is_empty() {
        return Err(VulkanError::InvalidArgument(
            "compressed texture usage must be a subset of COPY_SRC | COPY_DST | TEXTURE_BINDING",
        ));
    }
    let (bw, bh) = desc.format.block_dimensions();
    if !desc.size.width.is_multiple_of(bw) || !desc.size.height.is_multiple_of(bh) {
        return Err(VulkanError::InvalidArgument(
            "compressed texture extent must be a multiple of block dimensions",
        ));
    }
    Ok(())
}

fn validate_sample_count(
    shared: &VulkanDeviceShared,
    desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
) -> Result<(), VulkanError> {
    if desc.sample_count != 1 && desc.sample_count != 4 {
        return Err(VulkanError::InvalidArgument("texture sample_count must be 1 or 4"));
    }
    if desc.sample_count == 1 {
        return Ok(());
    }
    if desc.dimension != TextureDimension::D2
        || desc.mip_level_count != 1
        || desc.size.depth_or_array_layers != 1
        || !desc.usage.contains(TextureUsages::RENDER_ATTACHMENT)
        || desc.usage.intersects(TextureUsages::STORAGE_BINDING | TextureUsages::STORAGE_ATOMIC)
        || desc.format.is_compressed()
    {
        return Err(VulkanError::InvalidArgument(
            "multisampled texture must be 2D, 1 mip, 1 layer, uncompressed, with RENDER_ATTACHMENT and no STORAGE_BINDING",
        ));
    }
    let fmt_flags = desc
        .format
        .guaranteed_format_features(
            shared.features | Features::DEPTH32FLOAT_STENCIL8 | Features::TEXTURE_FORMAT_16BIT_NORM,
        )
        .flags;
    if !fmt_flags.contains(TextureFormatFeatureFlags::MULTISAMPLE_X4) {
        return Err(VulkanError::InvalidArgument("texture format does not support multisampling"));
    }
    let sample = super::try_sample_count_to_vk(desc.sample_count)
        .ok_or(VulkanError::InvalidArgument("texture sample_count must be 1 or 4"))?;
    if !device_supports_sample_count(shared, desc, sample) {
        return Err(VulkanError::Unsupported(
            "device does not support requested sample_count for texture",
        ));
    }
    Ok(())
}

fn device_supports_sample_count(
    shared: &VulkanDeviceShared,
    desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
    sample: vk::SampleCountFlags,
) -> bool {
    if !shared.instance.raw.has_props2() {
        return true;
    }
    let info = vk::PhysicalDeviceImageFormatInfo2 {
        format: super::texture_format_to_vk(desc.format),
        ty: super::texture_dim_to_vk(desc.dimension),
        tiling: vk::ImageTiling::OPTIMAL,
        usage: owned_image_usage_to_vk(desc.usage, desc.format),
        flags: vk::ImageCreateFlags::empty(),
        ..Default::default()
    };
    let mut props = vk::ImageFormatProperties2::default();
    // SAFETY: `info` and `props` are stack-allocated with valid Vulkan headers.
    match unsafe {
        shared.instance.raw.get_physical_device_image_format_properties2(
            shared.physical_device,
            &info,
            &mut props,
        )
    } {
        Ok(()) => props.image_format_properties.sample_counts.contains(sample),
        Err(vk::Result::ERROR_EXTENSION_NOT_PRESENT) => true,
        Err(_) => false,
    }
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
    pub(crate) view_formats: Arc<[TextureFormat]>,
    pub(crate) view_components: vk::ComponentMapping,
    /// Optional single-plane aspect override (`PLANE_0` / `PLANE_1` / `PLANE_2`) for external
    /// `MUTABLE_FORMAT` multi-planar `VkImage` wrappers.
    pub(crate) view_aspect: Option<vk::ImageAspectFlags>,
    /// Optional `VkSamplerYcbcrConversion` chained onto default 2D views of external YCbCr images.
    pub(crate) ycbcr: Option<Arc<super::descriptors::VulkanYcbcrConversionInner>>,
    pub(crate) subresource_states: Mutex<Vec<ImageAccessState>>,
    pub(crate) transient_valid_aspects: Option<Mutex<Vec<vk::ImageAspectFlags>>>,
    pub(crate) last_used_serial: AtomicU64,
    pub(crate) swapchain_frame: Option<(Arc<super::swapchain::SwapchainGeneration>, Arc<AtomicBool>)>,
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

    pub(crate) fn snapshot_transient_valid_aspects(
        &self,
        mip: u32,
        layer: u32,
    ) -> vk::ImageAspectFlags {
        let Some(states) = &self.transient_valid_aspects else {
            return vk::ImageAspectFlags::empty();
        };
        let idx = self.subresource_index(mip, layer);
        lock_unpoison(states).get(idx).copied().unwrap_or_default()
    }

    pub(crate) fn set_transient_valid_aspects(
        &self,
        mip: u32,
        layer: u32,
        aspects: vk::ImageAspectFlags,
    ) {
        let Some(states) = &self.transient_valid_aspects else {
            return;
        };
        let idx = self.subresource_index(mip, layer);
        if let Some(slot) = lock_unpoison(states).get_mut(idx) {
            *slot = aspects;
        }
    }

    /// Lock-free recording-time hint indicating this owned non-transient texture has not yet been
    /// stamped by any successful submission and is likely still awaiting lazy zero-init.
    ///
    /// Submission-time `pending_init_textures` remains the sole source of truth; if a concurrent
    /// submission initializes this texture first, layout fixup synchronizes any recorded
    /// `UNDEFINED` transition with a global `VkMemoryBarrier`.
    #[inline]
    #[must_use]
    pub(crate) fn is_pending_init_hint(&self) -> bool {
        matches!(self.memory, TextureMemoryKind::Owned(_))
            && !self.usage.contains(TextureUsages::TRANSIENT_ATTACHMENT)
            && self.last_used_serial.load(Ordering::Acquire) == 0
    }

    pub(crate) fn mark_used(&self, serial: u64) {
        if self.last_used_serial.load(Ordering::Relaxed) < serial {
            self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
        }
        if let Some((generation, _)) = &self.swapchain_frame {
            generation.mark_used(serial);
        }
        if let Some(ycbcr) = &self.ycbcr {
            ycbcr.mark_used(serial);
        }
    }
}

impl Drop for VulkanTextureInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        if let Some((generation, _)) = &self.swapchain_frame {
            generation.mark_used(used);
        }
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

/// Resolves the `VkImageAspectFlags` for a `VkImageView`, applying `plane_aspect` when a
/// single-plane wrapper around a multi-planar external `VkImage` is viewed with `TextureAspect::All`.
#[inline]
#[must_use]
pub(crate) fn resolve_view_aspect(
    format: TextureFormat,
    requested: TextureAspect,
    plane_aspect: Option<vk::ImageAspectFlags>,
) -> vk::ImageAspectFlags {
    match (plane_aspect, requested) {
        (Some(aspect), TextureAspect::All) => aspect,
        _ => super::texture_aspect_flags(format, requested),
    }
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
        if self.inner.swapchain_frame.as_ref().is_some_and(|(_, live)| !live.load(Ordering::Acquire)) {
            return Err(VulkanError::InvalidArgument("swapchain surface texture is no longer active"));
        }
        let (view_usage, view_plan) = resolve_texture_view_usage(
            self.inner.usage,
            desc.usage,
            self.inner.format,
            self.inner.shared.has_extended_usage,
        )?;
        let default_format = self
            .inner
            .format
            .aspect_specific_format(desc.aspect)
            .ok_or(VulkanError::InvalidArgument("texture view aspect is invalid for texture format"))?;
        let format = desc.format.unwrap_or(default_format);
        if format != default_format {
            let color_alias = desc.aspect == TextureAspect::All
                && !self.inner.format.is_depth_stencil_format()
                && !self.inner.format.is_multi_planar_format()
                && self.inner.view_formats.contains(&format)
                && format.remove_srgb_suffix() == self.inner.format.remove_srgb_suffix();
            if !color_alias {
                return Err(VulkanError::InvalidArgument(
                    "texture view format must match texture format or declared view_formats",
                ));
            }
        }
        if format.is_srgb()
            && view_usage.intersects(TextureUsages::STORAGE_BINDING | TextureUsages::STORAGE_ATOMIC)
        {
            return Err(VulkanError::InvalidArgument(
                "sRGB texture view does not support storage usage",
            ));
        }
        if desc.mip_level_count == Some(0) {
            return Err(VulkanError::InvalidArgument("texture view mip_level_count must be > 0"));
        }
        if desc.array_layer_count == Some(0) {
            return Err(VulkanError::InvalidArgument("texture view array_layer_count must be > 0"));
        }
        let view_dim = desc.dimension.unwrap_or(match self.inner.dimension {
            TextureDimension::D1 => TextureViewDimension::D1,
            TextureDimension::D2 if self.inner.array_layer_count > 1 => TextureViewDimension::D2Array,
            TextureDimension::D2 => TextureViewDimension::D2,
            TextureDimension::D3 => TextureViewDimension::D3,
        });
        if view_dim.compatible_texture_dimension() != self.inner.dimension {
            return Err(VulkanError::InvalidArgument(
                "texture view dimension is incompatible with texture dimension",
            ));
        }
        if desc.base_mip_level >= self.inner.mip_level_count {
            return Err(VulkanError::InvalidArgument("texture view base_mip_level out of bounds"));
        }
        let level_count = desc.mip_level_count.unwrap_or(self.inner.mip_level_count - desc.base_mip_level);
        if desc.base_mip_level.checked_add(level_count).is_none_or(|end| end > self.inner.mip_level_count) {
            return Err(VulkanError::InvalidArgument("texture view mip range out of bounds"));
        }
        if desc.base_array_layer >= self.inner.array_layer_count {
            return Err(VulkanError::InvalidArgument("texture view base_array_layer out of bounds"));
        }
        let remaining_layers = self.inner.array_layer_count - desc.base_array_layer;
        let layer_count = desc.array_layer_count.unwrap_or(match view_dim {
            TextureViewDimension::D1 | TextureViewDimension::D2 | TextureViewDimension::D3 => 1,
            TextureViewDimension::Cube => 6,
            TextureViewDimension::D2Array | TextureViewDimension::CubeArray => remaining_layers,
        });
        if desc.base_array_layer.checked_add(layer_count).is_none_or(|end| end > self.inner.array_layer_count) {
            return Err(VulkanError::InvalidArgument("texture view array layer range out of bounds"));
        }
        let is_square = self.inner.extent.width == self.inner.extent.height;
        match view_dim {
            TextureViewDimension::D1 | TextureViewDimension::D2 | TextureViewDimension::D3 => {
                if layer_count != 1 {
                    return Err(VulkanError::InvalidArgument(
                        "non-array texture view must have array_layer_count == 1",
                    ));
                }
            }
            TextureViewDimension::D2Array => {}
            TextureViewDimension::Cube => {
                if layer_count != 6 || !is_square {
                    return Err(VulkanError::InvalidArgument(
                        "cube texture view requires square texture and array_layer_count == 6",
                    ));
                }
            }
            TextureViewDimension::CubeArray => {
                if !layer_count.is_multiple_of(6) || !is_square {
                    return Err(VulkanError::InvalidArgument(
                        "cube array texture view requires square texture and array_layer_count multiple of 6",
                    ));
                }
            }
        }
        if self.inner.sample_count > 1 && view_dim != TextureViewDimension::D2 {
            return Err(VulkanError::InvalidArgument(
                "multisampled texture view must have dimension D2",
            ));
        }

        let raw = match view_plan {
            VulkanViewUsagePlan::SkipVkImageView => vk::ImageView::null(),
            VulkanViewUsagePlan::CreateVkImageView { override_usage } => {
                if self.inner.ycbcr.is_some()
                    && (desc.aspect != TextureAspect::All
                        || desc.format.is_some()
                        || view_dim != TextureViewDimension::D2
                        || desc.base_mip_level != 0
                        || level_count != 1
                        || desc.base_array_layer != 0
                        || layer_count != 1)
                {
                    return Err(VulkanError::InvalidArgument(
                        "YCbCr texture view must be a default full 2D view",
                    ));
                }
                let vk_format = if let Some(ycbcr) = &self.inner.ycbcr {
                    ycbcr.vk_format
                } else if self.inner.format.is_combined_depth_stencil_format()
                    && matches!(desc.aspect, TextureAspect::DepthOnly | TextureAspect::StencilOnly)
                {
                    super::texture_format_to_vk(self.inner.format)
                } else {
                    super::texture_format_to_vk(format)
                };
                let components = if self.inner.ycbcr.is_some() {
                    vk::ComponentMapping::default()
                } else {
                    self.inner.view_components
                };
                let mut info = vk::ImageViewCreateInfo {
                    image: self.inner.raw,
                    view_type: super::texture_view_dim_to_vk(view_dim),
                    format: vk_format,
                    components,
                    subresource_range: vk::ImageSubresourceRange {
                        aspect_mask: resolve_view_aspect(
                            self.inner.format,
                            desc.aspect,
                            self.inner.view_aspect,
                        ),
                        base_mip_level: desc.base_mip_level,
                        level_count,
                        base_array_layer: desc.base_array_layer,
                        layer_count,
                    },
                    ..Default::default()
                };
                let effective_override = override_usage.or_else(|| {
                    (self.inner.view_aspect.is_some() && self.inner.shared.has_extended_usage)
                        .then(|| {
                            let non_copy =
                                view_usage - (TextureUsages::COPY_SRC | TextureUsages::COPY_DST);
                            super::texture_usage_to_vk(non_copy, format)
                        })
                        .filter(|u| !u.is_empty())
                });
                let mut usage_info = vk::ImageViewUsageCreateInfo::default();
                let mut ycbcr_info = vk::SamplerYcbcrConversionInfo::default();
                if let Some(ycbcr) = &self.inner.ycbcr {
                    ycbcr_info.conversion = ycbcr.raw;
                    // SAFETY: `info` and `ycbcr_info` stay live across `vkCreateImageView`.
                    unsafe { vk::push_next(&mut info, &mut ycbcr_info) };
                } else if let Some(usage) = effective_override {
                    usage_info.usage = usage;
                    // SAFETY: `info` and `usage_info` have Vulkan headers and stay live across `vkCreateImageView`.
                    unsafe { vk::push_next(&mut info, &mut usage_info) };
                }
                // SAFETY: `self.inner.raw` is kept alive by the view's `Arc`.
                unsafe { self.inner.shared.raw.create_image_view(&info) }
                    .map_err(|e| VulkanError::from_vk("vkCreateImageView", e))?
            }
        };
        Ok(VulkanTextureView {
            inner: Arc::new(VulkanTextureViewInner {
                shared: Arc::clone(&self.inner.shared),
                raw,
                view_id: VulkanTextureViewInner::next_view_id(),
                texture: Some(Arc::clone(&self.inner)),
                format,
                usage: view_usage,
                extent: self.inner.extent.mip_level_size(desc.base_mip_level, self.inner.dimension),
                sample_count: self.inner.sample_count,
                base_mip_level: desc.base_mip_level,
                mip_level_count: level_count,
                base_array_layer: desc.base_array_layer,
                array_layer_count: layer_count,
                last_used_serial: AtomicU64::new(0),
                owner: None,
                _live: Some(super::query::VkLive::new(&self.inner.shared.counters.texture_views)),
            }),
        })
    }
}

#[cfg(test)]
#[path = "texture_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "texture_view_tests.rs"]
mod view_tests;
