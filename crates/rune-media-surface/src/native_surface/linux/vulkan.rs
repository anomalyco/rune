//! Raw Vulkan DRM format-modifier queries, acquire/release barrier encoding, and external dmabuf
//! `VkImage` import (direct-sampled zero-copy and `COPY_SRC` fallback) for `linux`.

use super::DmabufBuffer;
use crate::native_surface::dmabuf_barrier::{
    BarrierSpec, ExternalQueueFamily, ReadTarget, TransferPhase,
};
use crate::native_surface::dmabuf_format::{
    self, BarrierAspects, BindingPlan, ImportMode, ImportPlan, MAX_DMABUF_PLANES, ModifierProps,
    RawModifierCandidate, VkFormatTag,
};
use crate::native_surface::vk_sync_fd;
use rune_gpu::vk;
use std::os::fd::{IntoRawFd, OwnedFd};

const MEMORY_PLANE_ASPECTS: [vk::ImageAspectFlags; MAX_DMABUF_PLANES] = [
    vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
    vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
    vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
    vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
];

fn vk_format(tag: VkFormatTag) -> vk::Format {
    match tag {
        VkFormatTag::B8G8R8A8Unorm => vk::Format::B8G8R8A8_UNORM,
        VkFormatTag::R8G8B8A8Unorm => vk::Format::R8G8B8A8_UNORM,
        VkFormatTag::A2B10G10R10UnormPack32 => vk::Format::A2B10G10R10_UNORM_PACK32,
        VkFormatTag::A2R10G10B10UnormPack32 => vk::Format::A2R10G10B10_UNORM_PACK32,
        VkFormatTag::R16G16B16A16Sfloat => vk::Format::R16G16B16A16_SFLOAT,
        VkFormatTag::G8B8R82Plane420Unorm => vk::Format::G8_B8R8_2PLANE_420_UNORM,
        VkFormatTag::G10X6B10X6R10X62Plane420Unorm3Pack16 => {
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
        }
    }
}

/// Encodes one `vkCmdPipelineBarrier` command buffer acquiring or releasing `images` between the
/// external producer (`FOREIGN`/`EXTERNAL`) and `queue_family_index`.
pub(super) fn encode_barrier_cb(
    device: &rune_gpu::Device,
    phase: TransferPhase,
    target: ReadTarget,
    external: ExternalQueueFamily,
    queue_family_index: u32,
    images: &[(vk::Image, BarrierAspects)],
) -> Option<rune_gpu::CommandBuffer> {
    if images.is_empty() {
        return None;
    }
    let spec = BarrierSpec::plan_for(phase, target, external, queue_family_index);
    let mut entries = Vec::with_capacity(images.len());
    for &(image, aspects) in images {
        match aspects {
            BarrierAspects::Color => entries.push((image, vk::ImageAspectFlags::COLOR)),
            BarrierAspects::Biplanar => {
                entries.push((image, vk::ImageAspectFlags::PLANE_0));
                entries.push((image, vk::ImageAspectFlags::PLANE_1));
            }
        }
    }
    let label = match (phase, target) {
        (TransferPhase::Acquire, ReadTarget::TransferSrc) => "dmabuf copy acquire barrier",
        (TransferPhase::Release, ReadTarget::TransferSrc) => "dmabuf copy release barrier",
        (TransferPhase::Acquire, ReadTarget::DirectSample | ReadTarget::ShaderRead) => {
            "dmabuf sample acquire barrier"
        }
        (TransferPhase::Release, ReadTarget::DirectSample | ReadTarget::ShaderRead) => {
            "dmabuf sample release barrier"
        }
    };
    vk_sync_fd::encode_barrier_cb(device, label, spec, &entries)
}

/// Cached explicit DRM format modifiers supported by one Vulkan physical device.
pub(super) struct DeviceModifiers {
    by_format: [Vec<ModifierProps>; VkFormatTag::ALL.len()],
}

impl DeviceModifiers {
    fn empty() -> Self {
        Self { by_format: std::array::from_fn(|_| Vec::new()) }
    }

    pub(super) fn for_tag(&self, tag: VkFormatTag) -> &[ModifierProps] {
        &self.by_format[tag.index()]
    }

    pub(super) fn pairs(&self, features: rune_gpu::Features) -> Vec<(u32, u64)> {
        dmabuf_format::build_import_formats(features, |tag| self.for_tag(tag))
    }
}

/// Queries all explicit, `DMA_BUF_EXT`-importable DRM format modifiers (for direct-sampled
/// linear `SAMPLED` and/or `TRANSFER_SRC` copy fallback) reported by `device`'s Vulkan physical
/// device. Never includes `DRM_FORMAT_MOD_INVALID`.
#[allow(unsafe_code)]
pub(super) fn query_device_modifiers(device: &rune_gpu::Device) -> DeviceModifiers {
    if !device.features().contains(rune_gpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
        return DeviceModifiers::empty();
    }
    let (Some(instance), Some(physical)) =
        (device.try_raw_vk_instance(), device.try_raw_physical_device())
    else {
        return DeviceModifiers::empty();
    };
    if device.instance_api_version() < vk::API_VERSION_1_1 {
        return DeviceModifiers::empty();
    }
    // SAFETY: plain Vulkan 1.0 read-only query on live instance and physical device handles.
    let dev_api = unsafe { instance.get_physical_device_properties(physical).api_version };
    if dev_api < vk::API_VERSION_1_1 {
        return DeviceModifiers::empty();
    }
    let mut out = DeviceModifiers::empty();
    for tag in VkFormatTag::ALL {
        out.by_format[tag.index()] =
            query_format_modifiers(instance, physical, vk_format(tag), tag.can_direct_sample());
    }
    out
}

#[allow(unsafe_code)]
fn query_format_modifiers(
    instance: &vk::Instance,
    physical: vk::PhysicalDevice,
    format: vk::Format,
    can_direct_sample: bool,
) -> Vec<ModifierProps> {
    let mut list_count = vk::DrmFormatModifierPropertiesListEXT::default();
    let mut props2 = vk::FormatProperties2::default();
    // SAFETY: Vulkan 1.1+ read-only count query (`p_drm_format_modifier_properties == null`) on
    // live handles with `VK_EXT_image_drm_format_modifier` enabled.
    unsafe {
        vk::push_next(&mut props2, &mut list_count);
        instance.get_physical_device_format_properties2(physical, format, &mut props2);
    }
    let count = list_count.drm_format_modifier_count as usize;
    if count == 0 {
        return Vec::new();
    }
    let mut raw = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
    let mut list = vk::DrmFormatModifierPropertiesListEXT {
        drm_format_modifier_count: raw.len() as u32,
        p_drm_format_modifier_properties: raw.as_mut_ptr(),
        ..Default::default()
    };
    let mut props2 = vk::FormatProperties2::default();
    // SAFETY: `props2` and `list` have Vulkan headers and stay live across the query.
    unsafe { vk::push_next(&mut props2, &mut list) };
    // SAFETY: `raw` holds `count` writable elements and stays alive for the call duration.
    unsafe { instance.get_physical_device_format_properties2(physical, format, &mut props2) };
    let written = list.drm_format_modifier_count as usize;
    raw.truncate(written);

    let candidates: Vec<RawModifierCandidate> = raw
        .iter()
        .map(|entry| {
            let modifier = entry.drm_format_modifier;
            let plane_count = entry.drm_format_modifier_plane_count;
            let tiling = entry.drm_format_modifier_tiling_features;
            let has_transfer_src = tiling.contains(vk::FormatFeatureFlags::TRANSFER_SRC);
            let has_sampled_linear = tiling.contains(
                vk::FormatFeatureFlags::SAMPLED_IMAGE
                    | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
            );
            let has_disjoint =
                plane_count > 1 && tiling.contains(vk::FormatFeatureFlags::DISJOINT);
            let valid_header = dmabuf_format::is_explicit_modifier(modifier)
                && plane_count > 0
                && (plane_count as usize) <= MAX_DMABUF_PLANES;
            let importable_non_disjoint = valid_header
                && has_transfer_src
                && query_importable(
                    instance,
                    physical,
                    format,
                    modifier,
                    vk::ImageUsageFlags::TRANSFER_SRC,
                    vk::ImageCreateFlags::empty(),
                );
            let importable_disjoint = valid_header
                && has_transfer_src
                && has_disjoint
                && query_importable(
                    instance,
                    physical,
                    format,
                    modifier,
                    vk::ImageUsageFlags::TRANSFER_SRC,
                    vk::ImageCreateFlags::DISJOINT,
                );
            let sampled_non_disjoint = valid_header
                && can_direct_sample
                && has_sampled_linear
                && query_importable(
                    instance,
                    physical,
                    format,
                    modifier,
                    vk::ImageUsageFlags::SAMPLED,
                    vk::ImageCreateFlags::empty(),
                );
            let sampled_disjoint = valid_header
                && can_direct_sample
                && has_sampled_linear
                && has_disjoint
                && query_importable(
                    instance,
                    physical,
                    format,
                    modifier,
                    vk::ImageUsageFlags::SAMPLED,
                    vk::ImageCreateFlags::DISJOINT,
                );
            RawModifierCandidate {
                modifier,
                plane_count,
                has_transfer_src,
                importable_non_disjoint,
                importable_disjoint,
                has_sampled_linear,
                sampled_non_disjoint,
                sampled_disjoint,
            }
        })
        .collect();
    dmabuf_format::filter_supported_modifiers(&candidates)
}

#[allow(unsafe_code)]
fn query_importable(
    instance: &vk::Instance,
    physical: vk::PhysicalDevice,
    format: vk::Format,
    modifier: u64,
    usage: vk::ImageUsageFlags,
    flags: vk::ImageCreateFlags,
) -> bool {
    let mut ext_info = vk::PhysicalDeviceExternalImageFormatInfo {
        handle_type: vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
        ..Default::default()
    };
    let mut mod_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT {
        drm_format_modifier: modifier,
        sharing_mode: vk::SharingMode::EXCLUSIVE,
        ..Default::default()
    };
    let mut fmt_info = vk::PhysicalDeviceImageFormatInfo2 {
        format,
        ty: vk::ImageType::TYPE_2D,
        tiling: vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT,
        usage,
        flags,
        ..Default::default()
    };
    let mut ext_props = vk::ExternalImageFormatProperties::default();
    let mut img_props = vk::ImageFormatProperties2::default();
    // SAFETY: Vulkan 1.1+ read-only image format query; all chained structs live on the stack.
    let ok = unsafe {
        vk::push_next(&mut fmt_info, &mut ext_info);
        vk::push_next(&mut fmt_info, &mut mod_info);
        vk::push_next(&mut img_props, &mut ext_props);
        instance.get_physical_device_image_format_properties2(physical, &fmt_info, &mut img_props)
    };
    ok.is_ok()
        && ext_props
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
}

/// Returns the Vulkan physical device's PCI vendor ID and optional `/dev/dri/renderD<minor>`
/// render node when `VK_EXT_physical_device_drm` is available on `device`.
#[allow(unsafe_code)]
pub(super) fn render_gpu_info(device: &rune_gpu::Device) -> Option<super::RenderGpuInfo> {
    let instance = device.try_raw_vk_instance()?;
    let physical = device.try_raw_physical_device()?;
    // SAFETY: plain Vulkan 1.0 read-only query on live instance and physical device handles.
    let vendor_id = unsafe { instance.get_physical_device_properties(physical).vendor_id };
    let render_node = query_render_node(instance, physical);
    Some(super::RenderGpuInfo { vendor_id, render_node })
}

/// Returns `VkPhysicalDeviceIDProperties.deviceUUID` when `device` runs on a Vulkan 1.1+ instance
/// and physical device and the driver reports a non-zero UUID.
#[allow(unsafe_code)]
pub(super) fn device_uuid(device: &rune_gpu::Device) -> Option<[u8; 16]> {
    let instance = device.try_raw_vk_instance()?;
    let physical = device.try_raw_physical_device()?;
    if device.instance_api_version() < vk::API_VERSION_1_1 {
        return None;
    }
    // SAFETY: plain Vulkan 1.0 read-only query on live instance and physical device handles.
    let dev_api = unsafe { instance.get_physical_device_properties(physical).api_version };
    if dev_api < vk::API_VERSION_1_1 {
        return None;
    }
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let mut props = vk::PhysicalDeviceProperties2::default();
    // SAFETY: both instance and physical device are Vulkan 1.1+, where
    // `vkGetPhysicalDeviceProperties2` and `VkPhysicalDeviceIDProperties` are core (and
    // `Instance::get_physical_device_properties2` is a no-op if the entry point is absent); both
    // structs stay pinned on the stack for the duration of the call.
    unsafe {
        vk::push_next(&mut props, &mut id);
        instance.get_physical_device_properties2(physical, &mut props);
    }
    (id.device_uuid != [0; vk::UUID_SIZE]).then_some(id.device_uuid)
}

#[allow(unsafe_code)]
fn query_render_node(instance: &vk::Instance, physical: vk::PhysicalDevice) -> Option<String> {
    // SAFETY: plain queries on live handles; DRM properties are chained only when supported.
    unsafe {
        let extensions = instance.enumerate_device_extension_properties(physical).ok()?;
        if !extensions
            .iter()
            .any(|e| e.extension_name_as_c_str() == Ok(vk::EXT_PHYSICAL_DEVICE_DRM_NAME))
        {
            return None;
        }
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut props = vk::PhysicalDeviceProperties2::default();
        vk::push_next(&mut props, &mut drm);
        instance.get_physical_device_properties2(physical, &mut props);
        (drm.has_render == vk::TRUE).then(|| format!("/dev/dri/renderD{}", drm.render_minor))
    }
}

/// Imports `buffer`'s explicit-modifier dmabuf plane(s) into a `wgpu_hal` Vulkan texture according
/// to `plan` (`SAMPLED` direct-sample with optional alpha-to-one swizzle, or `TRANSFER_SRC` copy
/// fallback), returning the wrapped HAL texture and its raw `VkImage` handle.
#[allow(unsafe_code)]
pub(super) fn import_vk_image(
    device: &rune_gpu::Device,
    buffer: &DmabufBuffer,
    plan: ImportPlan,
    desc: &rune_gpu::TextureDescriptor<'_>,
    initial_layout: vk::ImageLayout,
) -> Result<(rune_gpu::Texture, vk::Image), String> {
    let (Some(instance), Some(physical), Some(raw_device)) = (
        device.try_raw_vk_instance(),
        device.try_raw_physical_device(),
        device.try_raw_vk_device(),
    ) else {
        return Err("dmabufs need Rune's Vulkan backend".to_string());
    };
    // Per Vulkan spec `VUID-VkImageDrmFormatModifierExplicitCreateInfoEXT-size-02267`, `size`,
    // `array_pitch`, and `depth_pitch` must be 0 for single-layer 2D images.
    let layouts: Vec<vk::SubresourceLayout> = buffer
        .planes
        .iter()
        .map(|p| vk::SubresourceLayout {
            offset: u64::from(p.offset),
            row_pitch: u64::from(p.stride),
            size: 0,
            array_pitch: 0,
            depth_pitch: 0,
        })
        .collect();
    let mut ext_info = vk::ExternalMemoryImageCreateInfo {
        handle_types: vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
        ..Default::default()
    };
    let mut drm_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT {
        drm_format_modifier: buffer.modifier,
        drm_format_modifier_plane_count: layouts.len() as u32,
        p_plane_layouts: layouts.as_ptr(),
        ..Default::default()
    };
    let flags = if matches!(plan.binding, BindingPlan::DisjointMultiPlane) {
        vk::ImageCreateFlags::DISJOINT
    } else {
        vk::ImageCreateFlags::empty()
    };
    let usage = match plan.mode {
        ImportMode::DirectSample { .. } => vk::ImageUsageFlags::SAMPLED,
        ImportMode::Copy => vk::ImageUsageFlags::TRANSFER_SRC,
    };
    let view_components = match plan.mode {
        ImportMode::DirectSample { opaque_alpha: true } => vk::ComponentMapping {
            r: vk::ComponentSwizzle::IDENTITY,
            g: vk::ComponentSwizzle::IDENTITY,
            b: vk::ComponentSwizzle::IDENTITY,
            a: vk::ComponentSwizzle::ONE,
        },
        _ => vk::ComponentMapping::default(),
    };
    let mut create_info = vk::ImageCreateInfo {
        flags,
        image_type: vk::ImageType::TYPE_2D,
        format: vk_format(buffer.spec.vk_format),
        extent: vk::Extent3D { width: buffer.size[0], height: buffer.size[1], depth: 1 },
        mip_levels: 1,
        array_layers: 1,
        samples: vk::SampleCountFlags::TYPE_1,
        tiling: vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT,
        usage,
        sharing_mode: vk::SharingMode::EXCLUSIVE,
        initial_layout: vk::ImageLayout::UNDEFINED,
        ..Default::default()
    };
    // SAFETY: `buffer.modifier` is an explicit modifier verified against this device with matching
    // `drmFormatModifierPlaneCount`; `ext_info`, `drm_info`, and `layouts` outlive the call.
    let image = unsafe {
        vk::push_next(&mut create_info, &mut ext_info);
        vk::push_next(&mut create_info, &mut drm_info);
        raw_device.create_image(&create_info)
    }
    .map_err(|e| format!("create dmabuf VkImage: {e}"))?;

    match plan.binding {
        BindingPlan::SinglePlane | BindingPlan::NonDisjointMultiPlane => bind_single_allocation(
            device,
            instance,
            physical,
            raw_device,
            image,
            buffer,
            desc,
            view_components,
            initial_layout,
        ),
        BindingPlan::DisjointMultiPlane => bind_disjoint_allocations(
            device,
            instance,
            physical,
            raw_device,
            image,
            buffer,
            desc,
            view_components,
            initial_layout,
        ),
    }
}

#[allow(unsafe_code, clippy::too_many_arguments)]
fn bind_single_allocation(
    device: &rune_gpu::Device,
    instance: &vk::Instance,
    physical: vk::PhysicalDevice,
    raw_device: &vk::Device,
    image: vk::Image,
    buffer: &DmabufBuffer,
    desc: &rune_gpu::TextureDescriptor<'_>,
    view_components: vk::ComponentMapping,
    initial_layout: vk::ImageLayout,
) -> Result<(rune_gpu::Texture, vk::Image), String> {
    // SAFETY: `image` is a live non-disjoint `VkImage` created on `raw_device`.
    let req = unsafe { raw_device.get_image_memory_requirements(image) };
    let fd = match buffer.planes[0].fd.try_clone() {
        Ok(fd) => fd,
        Err(e) => {
            // SAFETY: destroys the unbound `VkImage` on error.
            unsafe { raw_device.destroy_image(image) };
            return Err(format!("dup dmabuf: {e}"));
        }
    };
    let memory = match allocate_dmabuf_memory(
        instance,
        physical,
        raw_device,
        fd,
        buffer.fd_lens[0],
        req,
        Some(image),
    ) {
        Ok(mem) => mem,
        Err(e) => {
            // SAFETY: destroys the unbound `VkImage` on error.
            unsafe { raw_device.destroy_image(image) };
            return Err(e);
        }
    };
    // SAFETY: `memory` satisfies `req` for `image`; per-plane offsets are in `drm_info`.
    if let Err(e) = unsafe { raw_device.bind_image_memory(image, memory, 0) } {
        // SAFETY: frees imported memory and destroys `image` on bind failure.
        unsafe {
            raw_device.free_memory(memory);
            raw_device.destroy_image(image);
        }
        return Err(format!("bind dmabuf memory: {e}"));
    }
    let drop_device = raw_device.clone();
    let drop_cb: Box<dyn FnOnce() + Send + Sync> = Box::new(move || {
        // SAFETY: invoked after all GPU work referencing `image` completes while
        // `drop_device` (`VkDevice`) is still alive.
        unsafe {
            drop_device.destroy_image(image);
            drop_device.free_memory(memory);
        }
    });
    // SAFETY: `image` and dedicated `memory` belong to `device`, match `desc`, and stay alive
    // until `drop_cb` runs.
    let tex = unsafe {
        device.texture_from_vk_image_with_components(
            image,
            desc,
            Some(drop_cb),
            view_components,
            initial_layout,
        )
    };
    Ok((tex, image))
}

#[allow(unsafe_code, clippy::too_many_arguments)]
fn bind_disjoint_allocations(
    device: &rune_gpu::Device,
    instance: &vk::Instance,
    physical: vk::PhysicalDevice,
    raw_device: &vk::Device,
    image: vk::Image,
    buffer: &DmabufBuffer,
    desc: &rune_gpu::TextureDescriptor<'_>,
    view_components: vk::ComponentMapping,
    initial_layout: vk::ImageLayout,
) -> Result<(rune_gpu::Texture, vk::Image), String> {
    let mut memories = Vec::with_capacity(buffer.planes.len());
    let cleanup = |mems: &[vk::DeviceMemory]| {
        // SAFETY: frees only memories and the unbound `image` allocated in this call.
        unsafe {
            for &m in mems {
                raw_device.free_memory(m);
            }
            raw_device.destroy_image(image);
        }
    };
    for (i, plane) in buffer.planes.iter().enumerate() {
        let mut plane_req = vk::ImagePlaneMemoryRequirementsInfo {
            plane_aspect: MEMORY_PLANE_ASPECTS[i],
            ..Default::default()
        };
        let mut req_info = vk::ImageMemoryRequirementsInfo2 { image, ..Default::default() };
        let mut req2 = vk::MemoryRequirements2::default();
        // SAFETY: `image` was created with `DISJOINT` + `DRM_FORMAT_MOD_EXT`, and
        // `i < buffer.planes.len() == drmFormatModifierPlaneCount <= 4`.
        unsafe {
            vk::push_next(&mut req_info, &mut plane_req);
            raw_device.get_image_memory_requirements2(&req_info, &mut req2);
        }
        let fd = match plane.fd.try_clone() {
            Ok(fd) => fd,
            Err(e) => {
                cleanup(&memories);
                return Err(format!("dup dmabuf plane {i}: {e}"));
            }
        };
        // Never chain `VkMemoryDedicatedAllocateInfo` for `DISJOINT` images
        // (`VUID-VkMemoryDedicatedAllocateInfo-image-01797`).
        let mem = match allocate_dmabuf_memory(
            instance,
            physical,
            raw_device,
            fd,
            buffer.fd_lens[i],
            req2.memory_requirements,
            None,
        ) {
            Ok(m) => m,
            Err(e) => {
                cleanup(&memories);
                return Err(format!("dmabuf plane {i}: {e}"));
            }
        };
        memories.push(mem);
    }
    let mut plane_infos = [
        vk::BindImagePlaneMemoryInfo { plane_aspect: MEMORY_PLANE_ASPECTS[0], ..Default::default() },
        vk::BindImagePlaneMemoryInfo { plane_aspect: MEMORY_PLANE_ASPECTS[1], ..Default::default() },
        vk::BindImagePlaneMemoryInfo { plane_aspect: MEMORY_PLANE_ASPECTS[2], ..Default::default() },
        vk::BindImagePlaneMemoryInfo { plane_aspect: MEMORY_PLANE_ASPECTS[3], ..Default::default() },
    ];
    let bind_infos: Vec<vk::BindImageMemoryInfo> = memories
        .iter()
        .zip(plane_infos.iter_mut())
        .map(|(&memory, plane_info)| {
            let mut info = vk::BindImageMemoryInfo {
                image,
                memory,
                memory_offset: 0,
                ..Default::default()
            };
            // SAFETY: `plane_infos` stays pinned on the stack across `bind_image_memory2`.
            unsafe { vk::push_next(&mut info, plane_info) };
            info
        })
        .collect();
    // SAFETY: binds all `drmFormatModifierPlaneCount` memory planes of `image` once;
    // `plane_infos` stays pinned on the stack across `bind_image_memory2`.
    if let Err(e) = unsafe { raw_device.bind_image_memory2(&bind_infos) } {
        cleanup(&memories);
        return Err(format!("bind disjoint dmabuf memory: {e}"));
    }
    let drop_device = raw_device.clone();
    let drop_cb: Box<dyn FnOnce() + Send + Sync> = Box::new(move || {
        // SAFETY: invoked after all GPU work referencing `image` completes while
        // `drop_device` (`VkDevice`) is still alive.
        unsafe {
            drop_device.destroy_image(image);
            for mem in memories {
                drop_device.free_memory(mem);
            }
        }
    });
    // SAFETY: `image` and all plane memories belong to `device`, match `desc`, and stay alive
    // until `drop_cb` runs.
    let tex = unsafe {
        device.texture_from_vk_image_with_components(
            image,
            desc,
            Some(drop_cb),
            view_components,
            initial_layout,
        )
    };
    Ok((tex, image))
}

#[allow(unsafe_code, clippy::too_many_arguments)]
fn allocate_dmabuf_memory(
    instance: &vk::Instance,
    physical: vk::PhysicalDevice,
    raw_device: &vk::Device,
    fd: OwnedFd,
    fd_len: u64,
    req: vk::MemoryRequirements,
    dedicated_image: Option<vk::Image>,
) -> Result<vk::DeviceMemory, String> {
    if fd_len < req.size {
        return Err(format!("dmabuf of {fd_len} bytes is smaller than required {} bytes", req.size));
    }
    let raw_fd = fd.into_raw_fd();
    let mut fd_props = vk::MemoryFdPropertiesKHR::default();
    // SAFETY: `raw_fd` is a live dup'd dmabuf descriptor on `raw_device`.
    if let Err(e) = unsafe {
        raw_device.get_memory_fd_properties(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT, raw_fd, &mut fd_props)
    } {
        // SAFETY: Vulkan did not consume `raw_fd`; close it to avoid leaking.
        unsafe { libc::close(raw_fd) };
        return Err(format!("query dmabuf memory properties: {e}"));
    }
    let type_bits = req.memory_type_bits & fd_props.memory_type_bits;
    // SAFETY: plain read-only query on live instance and physical device handles.
    let mem_props = unsafe { instance.get_physical_device_memory_properties(physical) };
    let Some(memory_type_index) =
        (0..mem_props.memory_type_count).find(|&i| (type_bits & (1u32 << i)) != 0)
    else {
        // SAFETY: Vulkan did not consume `raw_fd`; close it to avoid leaking.
        unsafe { libc::close(raw_fd) };
        return Err("no compatible Vulkan memory type for dmabuf".into());
    };
    let mut import_info = vk::ImportMemoryFdInfoKHR {
        handle_type: vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
        fd: raw_fd,
        ..Default::default()
    };
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default();
    let mut alloc_info = vk::MemoryAllocateInfo {
        allocation_size: req.size,
        memory_type_index,
        ..Default::default()
    };
    // SAFETY: `vkAllocateMemory` consumes `raw_fd` iff it returns `Ok`. On `Err`, we close
    // `raw_fd` ourselves. All chained structs live on the stack for the duration of the call.
    match unsafe {
        vk::push_next(&mut alloc_info, &mut import_info);
        if let Some(img) = dedicated_image {
            dedicated_info.image = img;
            vk::push_next(&mut alloc_info, &mut dedicated_info);
        }
        raw_device.allocate_memory(&alloc_info)
    } {
        Ok(memory) => Ok(memory),
        Err(e) => {
            // SAFETY: `allocate_memory` failed, so Vulkan did not consume `raw_fd`.
            unsafe { libc::close(raw_fd) };
            Err(format!("import dmabuf memory: {e}"))
        }
    }
}
