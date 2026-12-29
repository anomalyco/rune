//! Opt-in `VK_EXT_fragment_density_map` (and `VK_EXT_fragment_density_map2`) probing,
//! logical-device enablement, external density-map view wrapping, subsampled texture creation,
//! and explicit foveated render-pipeline / render-pass hooks.

use core::ffi::CStr;
use core::fmt;
use core::sync::atomic::AtomicU64;
use std::ffi::CString;
use std::sync::Arc;

use rune_alloc::SmallVec;

use crate::types::{
    Extent3d, Features, Label, TextureDimension, TextureFormat, TextureUsages,
};
use crate::vulkan::descriptors::{VulkanTextureView, VulkanTextureViewInner};
use crate::vulkan::device::VulkanDeviceShared;
use crate::vulkan::instance::VulkanInstanceShared;
use crate::vulkan::query::validate::INLINE_PASS_ATTACHMENTS;
use crate::vulkan::texture::{TextureMemoryKind, VulkanTexture};
use crate::vulkan::{VulkanError, check_same_device, vk_ffi as vk};

use super::command::{
    CommandEncoder, RenderPass, RenderPassDescriptor, RenderPipelineDescriptor,
};
use super::resources::{self, RenderPipeline, Texture};
use super::{Device, TextureDescriptor};

/// Queried `VK_EXT_fragment_density_map` / `VK_EXT_fragment_density_map2` feature support.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VulkanFragmentDensityMapSupport {
    pub(crate) supported: bool,
    pub(crate) dynamic: bool,
    pub(crate) non_subsampled_images: bool,
    pub(crate) deferred: bool,
}

impl VulkanFragmentDensityMapSupport {
    #[inline]
    #[must_use]
    pub(crate) const fn adapter_features(self) -> Features {
        if self.supported {
            Features::VULKAN_FRAGMENT_DENSITY_MAP
        } else {
            Features::empty()
        }
    }
}

/// Queries fragment density map features via `query_features2` when `VK_EXT_fragment_density_map`
/// and `vkGetPhysicalDeviceFeatures2` (Vulkan 1.1+ or `VK_KHR_get_physical_device_properties2`)
/// are available.
#[must_use]
pub(crate) fn query_support_with(
    has_fdm_ext: bool,
    has_fdm2_ext: bool,
    can_features2: bool,
    query_features2: impl FnOnce(&mut vk::PhysicalDeviceFeatures2),
) -> VulkanFragmentDensityMapSupport {
    if !can_features2 || !has_fdm_ext {
        return VulkanFragmentDensityMapSupport::default();
    }
    let mut f2 = vk::PhysicalDeviceFeatures2::default();
    let mut q_fdm = vk::PhysicalDeviceFragmentDensityMapFeaturesEXT::default();
    let mut q_fdm2 = vk::PhysicalDeviceFragmentDensityMap2FeaturesEXT::default();
    // SAFETY: `f2`, `q_fdm`, and `q_fdm2` start with `(s_type, p_next)` and remain live and pinned
    // on this stack frame until `query_features2` returns.
    unsafe {
        vk::push_next(&mut f2, &mut q_fdm);
        if has_fdm2_ext {
            vk::push_next(&mut f2, &mut q_fdm2);
        }
    }
    query_features2(&mut f2);
    let supported = q_fdm.fragment_density_map == vk::TRUE;
    VulkanFragmentDensityMapSupport {
        supported,
        dynamic: supported && q_fdm.fragment_density_map_dynamic == vk::TRUE,
        non_subsampled_images: supported
            && q_fdm.fragment_density_map_non_subsampled_images == vk::TRUE,
        deferred: supported && has_fdm2_ext && q_fdm2.fragment_density_map_deferred == vk::TRUE,
    }
}

/// Probes `VK_EXT_fragment_density_map` (and optional `2`) on `physical_device`.
#[must_use]
pub(crate) fn probe(
    instance: &VulkanInstanceShared,
    physical_device: vk::PhysicalDevice,
    device_api_version: u32,
    supported_extensions: &[CString],
) -> VulkanFragmentDensityMapSupport {
    // Require Vulkan 1.1+ (or enabled `VK_KHR_get_physical_device_properties2`) matching the
    // extension dependency and `Instance::get_physical_device_features2` resolution.
    let can_f2 = instance.raw.has_props2()
        && (device_api_version >= vk::API_VERSION_1_1
            || instance.api_version < vk::API_VERSION_1_1);
    let has_fdm = supported_extensions
        .iter()
        .any(|e| e.as_c_str() == vk::EXT_FRAGMENT_DENSITY_MAP_NAME);
    let has_fdm2 = supported_extensions
        .iter()
        .any(|e| e.as_c_str() == vk::EXT_FRAGMENT_DENSITY_MAP_2_NAME);
    query_support_with(has_fdm, has_fdm2, can_f2, |f2| {
        // SAFETY: `can_f2` ensures `vkGetPhysicalDeviceFeatures2` is valid for `physical_device`.
        unsafe { instance.raw.get_physical_device_features2(physical_device, f2) };
    })
}

/// Appends the required device extensions when `Features::VULKAN_FRAGMENT_DENSITY_MAP` is enabled.
pub(crate) fn push_device_extensions(
    enabled: &mut Vec<&'static CStr>,
    support: VulkanFragmentDensityMapSupport,
) {
    if !support.supported {
        return;
    }
    if !enabled.contains(&vk::EXT_FRAGMENT_DENSITY_MAP_NAME) {
        enabled.push(vk::EXT_FRAGMENT_DENSITY_MAP_NAME);
    }
    if support.deferred && !enabled.contains(&vk::EXT_FRAGMENT_DENSITY_MAP_2_NAME) {
        enabled.push(vk::EXT_FRAGMENT_DENSITY_MAP_2_NAME);
    }
}

/// Builds the `VkDeviceCreateInfo` feature structs for an enabled `support` record.
#[must_use]
pub(crate) fn enable_feature_structs(
    support: VulkanFragmentDensityMapSupport,
) -> (
    vk::PhysicalDeviceFragmentDensityMapFeaturesEXT,
    vk::PhysicalDeviceFragmentDensityMap2FeaturesEXT,
) {
    (
        vk::PhysicalDeviceFragmentDensityMapFeaturesEXT {
            fragment_density_map: vk::Bool32::from(support.supported),
            fragment_density_map_dynamic: vk::Bool32::from(support.dynamic),
            fragment_density_map_non_subsampled_images: vk::Bool32::from(
                support.non_subsampled_images,
            ),
            ..Default::default()
        },
        vk::PhysicalDeviceFragmentDensityMap2FeaturesEXT {
            fragment_density_map_deferred: vk::Bool32::from(support.deferred),
            ..Default::default()
        },
    )
}

/// Validates that `format` may be used as a fragment density map attachment on `shared`.
pub(crate) fn validate_format(
    shared: &VulkanDeviceShared,
    format: vk::Format,
) -> Result<(), VulkanError> {
    if !shared.fdm_support.supported {
        return Err(VulkanError::Unsupported(
            "fragment density maps require Features::VULKAN_FRAGMENT_DENSITY_MAP",
        ));
    }
    if format == vk::Format::UNDEFINED {
        return Err(VulkanError::InvalidArgument(
            "fragment density map format must not be VK_FORMAT_UNDEFINED",
        ));
    }
    Ok(())
}

/// Validates `desc` for a `VK_IMAGE_CREATE_SUBSAMPLED_BIT_EXT` owned attachment texture
/// (`VUID-VkImageCreateInfo-flags-02565`).
pub(crate) fn validate_subsampled_texture_desc(
    support: VulkanFragmentDensityMapSupport,
    desc: &crate::types::TextureDescriptor<Label<'_>, &[TextureFormat]>,
) -> Result<(), VulkanError> {
    if !support.supported {
        return Err(VulkanError::Unsupported(
            "subsampled Vulkan textures require Features::VULKAN_FRAGMENT_DENSITY_MAP",
        ));
    }
    if desc.dimension != TextureDimension::D2 {
        return Err(VulkanError::InvalidArgument(
            "subsampled Vulkan textures must have TextureDimension::D2",
        ));
    }
    if desc.mip_level_count != 1 {
        return Err(VulkanError::InvalidArgument(
            "subsampled Vulkan textures must have mip_level_count == 1",
        ));
    }
    if !desc.usage.contains(TextureUsages::RENDER_ATTACHMENT) {
        return Err(VulkanError::InvalidArgument(
            "subsampled Vulkan textures require TextureUsages::RENDER_ATTACHMENT",
        ));
    }
    if desc.usage.intersects(TextureUsages::COPY_SRC | TextureUsages::COPY_DST | TextureUsages::STORAGE_BINDING) {
        return Err(VulkanError::InvalidArgument(
            "subsampled Vulkan textures cannot use COPY_SRC, COPY_DST, or STORAGE_BINDING",
        ));
    }
    Ok(())
}

/// Appends the fragment density map `VkAttachmentDescription` (if requested) and extends `dep`
/// for `FRAGMENT_DENSITY_PROCESS_EXT` reads, returning the `p_next` create-info struct to chain
/// onto `VkRenderPassCreateInfo`.
pub(crate) fn prepare_render_pass(
    shared: &VulkanDeviceShared,
    format: Option<vk::Format>,
    descriptions: &mut Vec<vk::AttachmentDescription>,
    dep: &mut vk::SubpassDependency,
) -> Result<Option<vk::RenderPassFragmentDensityMapCreateInfoEXT>, VulkanError> {
    let Some(format) = format else { return Ok(None); };
    validate_format(shared, format)?;
    Ok(Some(append_render_pass_attachment(format, descriptions, dep)))
}

/// Pure helper appending the fragment density map attachment and dependency bits.
pub(crate) fn append_render_pass_attachment(
    format: vk::Format,
    descriptions: &mut Vec<vk::AttachmentDescription>,
    dep: &mut vk::SubpassDependency,
) -> vk::RenderPassFragmentDensityMapCreateInfoEXT {
    let idx = descriptions.len() as u32;
    descriptions.push(vk::AttachmentDescription {
        format,
        samples: vk::SampleCountFlags::TYPE_1,
        load_op: vk::AttachmentLoadOp::LOAD,
        store_op: vk::AttachmentStoreOp::DONT_CARE,
        stencil_load_op: vk::AttachmentLoadOp::DONT_CARE,
        stencil_store_op: vk::AttachmentStoreOp::DONT_CARE,
        initial_layout: vk::ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT,
        final_layout: vk::ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT,
        ..Default::default()
    });
    dep.src_stage_mask |= vk::PipelineStageFlags::FRAGMENT_DENSITY_PROCESS_EXT;
    dep.dst_stage_mask |= vk::PipelineStageFlags::FRAGMENT_DENSITY_PROCESS_EXT;
    dep.dst_access_mask |= vk::AccessFlags::FRAGMENT_DENSITY_MAP_READ_EXT;
    vk::RenderPassFragmentDensityMapCreateInfoEXT {
        fragment_density_map_attachment: vk::AttachmentReference {
            attachment: idx,
            layout: vk::ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT,
        },
        ..Default::default()
    }
}

/// Checks render-pass compatibility between the active pass's and pipeline's fragment density map
/// formats.
#[inline]
pub(crate) fn check_pipeline_compatibility(
    pass_format: Option<vk::Format>,
    pipeline_format: Option<vk::Format>,
) -> Result<(), VulkanError> {
    if pass_format == pipeline_format {
        Ok(())
    } else {
        Err(VulkanError::InvalidArgument(
            "render pipeline fragment density map format does not match the active render pass",
        ))
    }
}

/// Validates and appends an optional fragment density map view to a render pass's framebuffer
/// attachment arrays.
pub(crate) fn stage_pass_attachment<'a>(
    shared: &Arc<VulkanDeviceShared>,
    density_map: Option<(&VulkanTextureView, vk::Format)>,
    attachments: impl IntoIterator<Item = &'a VulkanTextureView>,
    fb_views: &mut SmallVec<vk::ImageView, INLINE_PASS_ATTACHMENTS>,
    fb_view_ids: &mut SmallVec<u64, INLINE_PASS_ATTACHMENTS>,
    clears: &mut SmallVec<vk::ClearValue, INLINE_PASS_ATTACHMENTS>,
) -> Result<Option<vk::Format>, VulkanError> {
    let Some((dm_view, dm_format)) = density_map else { return Ok(None); };
    validate_format(shared, dm_format)?;
    check_same_device(shared, &dm_view.inner.shared)?;
    if !shared.fdm_support.non_subsampled_images {
        for view in attachments {
            if let Some(tex) = view.inner.texture.as_ref()
                && matches!(tex.memory, TextureMemoryKind::Owned(_))
                && !tex.subsampled
            {
                return Err(VulkanError::InvalidArgument(
                    "foveated render pass requires subsampled owned attachments when fragmentDensityMapNonSubsampledImages is unsupported",
                ));
            }
        }
    }
    fb_views.push(dm_view.raw());
    fb_view_ids.push(dm_view.id());
    clears.push(vk::ClearValue::default());
    Ok(Some(dm_format))
}

/// Parameters for wrapping an external Vulkan fragment density map `VkImage` (for example from
/// OpenXR's `XrSwapchainImageFoveationVulkanFB`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VkFragmentDensityMapDesc {
    /// Vulkan format of the density image (typically `vk::Format::R8G8_UNORM`).
    pub format: vk::Format,
    /// Width of the density image in texels (must be non-zero).
    pub width: u32,
    /// Height of the density image in texels (must be non-zero).
    pub height: u32,
    /// Number of array layers (must be non-zero; `> 1` creates a `2D_ARRAY` view).
    pub array_layers: u32,
    /// Optional `VkImageViewCreateFlags` (`FRAGMENT_DENSITY_MAP_DYNAMIC_EXT` or
    /// `FRAGMENT_DENSITY_MAP_DEFERRED_EXT`, gated on device support).
    pub view_flags: vk::ImageViewCreateFlags,
}

/// Owned, GPU-retirement-tracked `VkImageView` over an external fragment density map `VkImage`.
///
/// The backing `VkImage` remains owned by the caller/runtime; Rune destroys only the
/// `VkImageView` (after evicting dependent cached framebuffers and waiting for GPU retirement)
/// and invokes any optional `drop_callback` once the GPU finishes reading it.
#[derive(Clone)]
pub struct VkFragmentDensityMap {
    pub(crate) view: VulkanTextureView,
    pub(crate) format: vk::Format,
    width: u32,
    height: u32,
    array_layers: u32,
}

impl fmt::Debug for VkFragmentDensityMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VkFragmentDensityMap")
            .field("format", &self.format)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("array_layers", &self.array_layers)
            .finish()
    }
}

impl VkFragmentDensityMap {
    #[inline] #[must_use] pub const fn format(&self) -> vk::Format { self.format }
    #[inline] #[must_use] pub const fn width(&self) -> u32 { self.width }
    #[inline] #[must_use] pub const fn height(&self) -> u32 { self.height }
    #[inline] #[must_use] pub const fn array_layers(&self) -> u32 { self.array_layers }
}

pub(crate) fn validate_density_map_desc(
    support: VulkanFragmentDensityMapSupport,
    raw_image: vk::Image,
    desc: &VkFragmentDensityMapDesc,
) -> Result<(), &'static str> {
    if !support.supported {
        return Err("Features::VULKAN_FRAGMENT_DENSITY_MAP is not enabled on this device");
    }
    if raw_image.is_null() {
        return Err("fragment density map VkImage must not be null");
    }
    if desc.format == vk::Format::UNDEFINED {
        return Err("fragment density map format must not be VK_FORMAT_UNDEFINED");
    }
    if desc.width == 0 || desc.height == 0 || desc.array_layers == 0 {
        return Err("fragment density map width, height, and array_layers must be non-zero");
    }
    let allowed = vk::ImageViewCreateFlags::FRAGMENT_DENSITY_MAP_DYNAMIC_EXT
        | vk::ImageViewCreateFlags::FRAGMENT_DENSITY_MAP_DEFERRED_EXT;
    if !(desc.view_flags & !allowed).is_empty() {
        return Err("unsupported VkImageViewCreateFlags for fragment density map");
    }
    if desc.view_flags.contains(vk::ImageViewCreateFlags::FRAGMENT_DENSITY_MAP_DYNAMIC_EXT)
        && !support.dynamic
    {
        return Err("fragmentDensityMapDynamic is not enabled on this device");
    }
    if desc.view_flags.contains(vk::ImageViewCreateFlags::FRAGMENT_DENSITY_MAP_DEFERRED_EXT)
        && !support.deferred
    {
        return Err("fragmentDensityMapDeferred is not enabled on this device");
    }
    Ok(())
}


impl Device {
    /// Whether `fragmentDensityMapNonSubsampledImages` is enabled on this device.
    ///
    /// When `false`, attachments rendered in a foveated pass must be created with
    /// `VK_IMAGE_CREATE_SUBSAMPLED_BIT_EXT` (see [`Self::create_vk_subsampled_texture`]).
    #[must_use]
    pub fn has_vk_fragment_density_map_non_subsampled_images(&self) -> bool {
        self.0.shared.fdm_support.non_subsampled_images
    }

    /// Whether `fragmentDensityMapDynamic` is enabled on this device.
    #[must_use]
    pub fn has_vk_fragment_density_map_dynamic(&self) -> bool {
        self.0.shared.fdm_support.dynamic
    }

    /// Whether `fragmentDensityMapDeferred` (`VK_EXT_fragment_density_map2`) is enabled on this
    /// device.
    #[must_use]
    pub fn has_vk_fragment_density_map_deferred(&self) -> bool {
        self.0.shared.fdm_support.deferred
    }

    /// Wraps an external fragment density map `VkImage` (such as
    /// `XrSwapchainImageFoveationVulkanFB::image`) in a GPU-retirement-tracked
    /// [`VkFragmentDensityMap`] view.
    ///
    /// # Safety
    /// `raw_image` must be a live `VkImage` belonging to this device, created with
    /// `VK_IMAGE_USAGE_FRAGMENT_DENSITY_MAP_BIT_EXT` and matching `desc`, kept in
    /// `VK_IMAGE_LAYOUT_FRAGMENT_DENSITY_MAP_OPTIMAL_EXT` whenever attached to a render pass, and
    /// kept alive until the returned handle (and any GPU submission using it) finishes and
    /// `drop_callback` runs.
    pub unsafe fn create_vk_fragment_density_map(
        &self,
        raw_image: vk::Image,
        desc: &VkFragmentDensityMapDesc,
        drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
    ) -> Result<VkFragmentDensityMap, String> {
        let shared = &self.0.shared;
        validate_density_map_desc(shared.fdm_support, raw_image, desc)
            .map_err(str::to_owned)?;
        let view_type = if desc.array_layers > 1 {
            vk::ImageViewType::TYPE_2D_ARRAY
        } else {
            vk::ImageViewType::TYPE_2D
        };
        let info = vk::ImageViewCreateInfo {
            flags: desc.view_flags.as_raw(),
            image: raw_image,
            view_type,
            format: desc.format,
            components: vk::ComponentMapping::default(),
            subresource_range: vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: desc.array_layers,
            },
            ..Default::default()
        };
        // SAFETY: caller guarantees `raw_image` is live on `shared.raw` and matches `desc`.
        let raw_view = unsafe { shared.raw.create_image_view(&info) }
            .map_err(|e| format!("create fragment density map VkImageView: {e}"))?;
        let extent = Extent3d {
            width: desc.width,
            height: desc.height,
            depth_or_array_layers: desc.array_layers,
        };
        let texture = drop_callback.map(|cb| {
            let tex_desc = TextureDescriptor {
                label: None,
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rg8Unorm,
                usage: TextureUsages::empty(),
                view_formats: &[],
            };
            // SAFETY: wraps `raw_image` solely to defer `cb` until GPU retirement; never destroys
            // `raw_image` and is never exposed as a `Texture`.
            unsafe {
                VulkanTexture::from_raw_external(
                    shared,
                    raw_image,
                    &tex_desc,
                    Some(cb),
                    vk::ComponentMapping::default(),
                    None,
                    None,
                    vk::ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT,
                )
            }
            .inner
        });
        let view = VulkanTextureView {
            inner: Arc::new(VulkanTextureViewInner {
                shared: Arc::clone(shared),
                raw: raw_view,
                view_id: VulkanTextureViewInner::next_view_id(),
                texture,
                format: TextureFormat::Rg8Unorm,
                // Marks the view so `VulkanTextureViewInner::drop` evicts dependent cached
                // `VkFramebuffer` entries before retiring `raw_view`.
                usage: TextureUsages::RENDER_ATTACHMENT,
                extent,
                sample_count: 1,
                base_mip_level: 0,
                mip_level_count: 1,
                base_array_layer: 0,
                array_layer_count: desc.array_layers,
                last_used_serial: AtomicU64::new(0),
                owner: None,
                _live: Some(crate::vulkan::query::VkLive::new(&shared.counters.texture_views)),
            }),
        };
        Ok(VkFragmentDensityMap {
            view,
            format: desc.format,
            width: desc.width,
            height: desc.height,
            array_layers: desc.array_layers,
        })
    }

    /// Creates an owned 2D single-mip attachment [`Texture`] with
    /// `VK_IMAGE_CREATE_SUBSAMPLED_BIT_EXT` for use as a depth/stencil or MSAA color attachment in
    /// a foveated render pass.
    ///
    /// Omits implicit `TRANSFER_DST` usage and skips lazy zero-initialization because Vulkan
    /// forbids clearing subsampled images outside a render pass; initialize contents with
    /// `LoadOp::Clear` inside the render pass.
    #[must_use]
    pub fn create_vk_subsampled_texture(&self, desc: &TextureDescriptor<'_>) -> Texture {
        match self.0.create_texture_inner(desc, true) {
            Ok(t) => Texture::valid(t),
            Err(err) => {
                let hub = Arc::clone(&self.0.shared.error_hub);
                resources::report_vk_error_for(&hub, desc.label, &err);
                Texture::invalid(hub, desc)
            }
        }
    }

    /// Creates a [`RenderPipeline`] compatible with render passes started via
    /// [`CommandEncoder::begin_render_pass_with_vk_fragment_density_map`] using the same
    /// `density_map_format`.
    #[must_use]
    pub fn create_render_pipeline_with_vk_fragment_density_map(
        &self,
        desc: &RenderPipelineDescriptor<'_>,
        density_map_format: vk::Format,
    ) -> RenderPipeline {
        self.create_render_pipeline_inner(desc, Some(density_map_format))
    }
}

impl CommandEncoder {
    /// Begins a render pass with an attached [`VkFragmentDensityMap`] (for example fixed foveated
    /// rendering via `XR_FB_foveation_vulkan`), leaving [`RenderPassDescriptor`] unchanged.
    ///
    /// Works with both single-sampled and MSAA (`resolve_target`) passes. Every pipeline bound
    /// inside the pass must be created via
    /// [`Device::create_render_pipeline_with_vk_fragment_density_map`] with the matching format.
    pub fn begin_render_pass_with_vk_fragment_density_map<'a>(
        &'a mut self,
        desc: &RenderPassDescriptor<'_>,
        density_map: &VkFragmentDensityMap,
    ) -> RenderPass<'a> {
        self.begin_render_pass_inner(desc, Some(density_map))
    }
}
