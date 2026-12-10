//! Raw Vulkan `VK_ANDROID_external_memory_android_hardware_buffer` queries, `VkImage` +
//! `VkDeviceMemory` import, queue-family barrier encoding, and `R8G8B8X8_UNORM` alpha fill.

#![allow(unsafe_code)]

use super::abi::{
    ALPHA_FILL_WGSL, AccessMask, AhbBarrierSpec, ExternalQueueFamily, ImageLayout,
    ImportCapabilities, ImportMode, PipelineStage, ReadTarget, TransferPhase, ValidatedAhbDesc,
    VulkanAhbFormatInfo, plan_import_mode, select_memory_type, select_ycbcr_linear_filter,
};
use super::ycbcr_blit::BlitKey;
use crate::native_surface::{ColorInfo, Matrix, pipeline};
use ash::vk;
use wgpu::hal::api::Vulkan;

pub(super) fn vk_target_format(format: wgpu::TextureFormat) -> Result<vk::Format, String> {
    match format {
        wgpu::TextureFormat::Rgba8Unorm => Ok(vk::Format::R8G8B8A8_UNORM),
        wgpu::TextureFormat::Bgra8Unorm => Ok(vk::Format::B8G8R8A8_UNORM),
        wgpu::TextureFormat::Rgb10a2Unorm => Ok(vk::Format::A2B10G10R10_UNORM_PACK32),
        wgpu::TextureFormat::Rgba16Float => Ok(vk::Format::R16G16B16A16_SFLOAT),
        other => Err(format!("unsupported Android AHB target format {other:?}")),
    }
}

fn direct_wgpu_format(format: vk::Format) -> Option<wgpu::TextureFormat> {
    match format {
        vk::Format::R8G8B8A8_UNORM => Some(wgpu::TextureFormat::Rgba8Unorm),
        vk::Format::B8G8R8A8_UNORM => Some(wgpu::TextureFormat::Bgra8Unorm),
        vk::Format::A2B10G10R10_UNORM_PACK32 => Some(wgpu::TextureFormat::Rgb10a2Unorm),
        vk::Format::R16G16B16A16_SFLOAT => Some(wgpu::TextureFormat::Rgba16Float),
        _ => None,
    }
}

fn is_ycbcr_vk_format(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::G8B8G8R8_422_UNORM
            | vk::Format::B8G8R8G8_422_UNORM
            | vk::Format::G8_B8_R8_3PLANE_420_UNORM
            | vk::Format::G8_B8R8_2PLANE_420_UNORM
            | vk::Format::G8_B8_R8_3PLANE_422_UNORM
            | vk::Format::G8_B8R8_2PLANE_422_UNORM
            | vk::Format::G8_B8_R8_3PLANE_444_UNORM
            | vk::Format::G10X6_B10X6_R10X6_3PLANE_420_UNORM_3PACK16
            | vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16
            | vk::Format::G12X4_B12X4_R12X4_3PLANE_420_UNORM_3PACK16
            | vk::Format::G12X4_B12X4R12X4_2PLANE_420_UNORM_3PACK16
            | vk::Format::G16_B16_R16_3PLANE_420_UNORM
            | vk::Format::G16_B16R16_2PLANE_420_UNORM
    )
}

fn vk_layout(layout: ImageLayout) -> vk::ImageLayout {
    match layout {
        ImageLayout::General => vk::ImageLayout::GENERAL,
        ImageLayout::TransferSrcOptimal => vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        ImageLayout::ShaderReadOnlyOptimal => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    }
}

fn vk_stage(stage: PipelineStage) -> vk::PipelineStageFlags {
    match stage {
        PipelineStage::TopOfPipe => vk::PipelineStageFlags::TOP_OF_PIPE,
        PipelineStage::Transfer => vk::PipelineStageFlags::TRANSFER,
        PipelineStage::FragmentShader => vk::PipelineStageFlags::FRAGMENT_SHADER,
        PipelineStage::BottomOfPipe => vk::PipelineStageFlags::BOTTOM_OF_PIPE,
        PipelineStage::AllCommands => vk::PipelineStageFlags::ALL_COMMANDS,
    }
}

fn vk_access(access: AccessMask) -> vk::AccessFlags {
    match access {
        AccessMask::None => vk::AccessFlags::empty(),
        AccessMask::TransferRead => vk::AccessFlags::TRANSFER_READ,
        AccessMask::ShaderRead => vk::AccessFlags::SHADER_READ,
        AccessMask::MemoryWrite => vk::AccessFlags::MEMORY_WRITE,
        AccessMask::MemoryReadWrite => {
            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE
        }
    }
}

/// Records `spec` for `images` into `cmd`.
pub(super) fn encode_barrier_into(
    raw: &ash::Device,
    cmd: vk::CommandBuffer,
    spec: AhbBarrierSpec,
    images: &[vk::Image],
) {
    if images.is_empty() {
        return;
    }
    let barriers: Vec<vk::ImageMemoryBarrier<'_>> = images
        .iter()
        .map(|&image| {
            vk::ImageMemoryBarrier::default()
                .src_access_mask(vk_access(spec.src_access))
                .dst_access_mask(vk_access(spec.dst_access))
                .old_layout(vk_layout(spec.old_layout))
                .new_layout(vk_layout(spec.new_layout))
                .src_queue_family_index(spec.src_queue_family)
                .dst_queue_family_index(spec.dst_queue_family)
                .image(image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })
        })
        .collect();
    let mem_barrier = spec.memory_barrier.map(|m| {
        vk::MemoryBarrier::default()
            .src_access_mask(vk_access(m.src_access))
            .dst_access_mask(vk_access(m.dst_access))
    });
    let mem_barriers: &[vk::MemoryBarrier<'_>] =
        mem_barrier.as_ref().map_or(&[], std::slice::from_ref);
    // SAFETY: `cmd` is recording on `raw`, and every image in `barriers` is a live single-mip,
    // single-layer 2D `VkImage` on `raw`.
    unsafe {
        raw.cmd_pipeline_barrier(
            cmd,
            vk_stage(spec.src_stage),
            vk_stage(spec.dst_stage),
            vk::DependencyFlags::empty(),
            mem_barriers,
            &[],
            &barriers,
        );
    }
}

/// Records an acquire or release queue-family ownership barrier for `images` into a fresh
/// `wgpu::CommandBuffer`.
pub(super) fn encode_barrier_cb(
    device: &wgpu::Device,
    phase: TransferPhase,
    target: ReadTarget,
    external: ExternalQueueFamily,
    queue_family_index: u32,
    images: &[vk::Image],
) -> Option<wgpu::CommandBuffer> {
    if images.is_empty() {
        return None;
    }
    let spec = AhbBarrierSpec::plan(phase, target, external, queue_family_index);
    let label = match (phase, target) {
        (TransferPhase::Acquire, ReadTarget::TransferSrc) => "ahb copy acquire barrier",
        (TransferPhase::Release, ReadTarget::TransferSrc) => "ahb copy release barrier",
        (TransferPhase::Acquire, _) => "ahb sample acquire barrier",
        (TransferPhase::Release, _) => "ahb sample release barrier",
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some(label),
    });
    // SAFETY: borrows raw Vulkan device only to record `vkCmdPipelineBarrier`.
    let hal_device = unsafe { device.as_hal::<Vulkan>() }?;
    let mut recorded = false;
    // SAFETY: `encoder` is fresh; `images` are live AHB images on `hal_device`.
    unsafe {
        encoder.as_hal_mut::<Vulkan, _, _>(|hal_enc| {
            if let Some(hal_enc) = hal_enc {
                encode_barrier_into(hal_device.raw_device(), hal_enc.raw_handle(), spec, images);
                recorded = true;
            }
        });
    }
    drop(hal_device);
    recorded.then(|| encoder.finish())
}

/// Probes Android AHB external-memory Vulkan capabilities on `device`.
pub(super) fn query_device_capabilities(device: &wgpu::Device) -> ImportCapabilities {
    // SAFETY: read-only inspection of enabled Vulkan device extensions and physical-device features.
    let Some(hal) = (unsafe { device.as_hal::<Vulkan>() }) else {
        return ImportCapabilities::default();
    };
    let exts = hal.enabled_device_extensions();
    let external_memory_ahb =
        exts.contains(&ash::android::external_memory_android_hardware_buffer::NAME);
    let external_semaphore_fd = exts.contains(&ash::khr::external_semaphore_fd::NAME);
    let queue_family_foreign = exts.contains(&ash::ext::queue_family_foreign::NAME);

    let shared = hal.shared_instance();
    let sampler_ycbcr_conversion = if shared.instance_api_version() >= vk::API_VERSION_1_1 {
        let instance = shared.raw_instance();
        let physical = hal.raw_physical_device();
        // SAFETY: read-only physical-device properties query on live handles.
        let dev_api = unsafe { instance.get_physical_device_properties(physical).api_version };
        if dev_api >= vk::API_VERSION_1_1
            || exts.contains(&ash::khr::sampler_ycbcr_conversion::NAME)
        {
            let mut ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
            let mut feats = vk::PhysicalDeviceFeatures2::default().push_next(&mut ycbcr);
            // SAFETY: Vulkan 1.1+ read-only features query with stack-pinned `ycbcr`.
            unsafe { instance.get_physical_device_features2(physical, &mut feats) };
            ycbcr.sampler_ycbcr_conversion == vk::TRUE
        } else {
            false
        }
    } else {
        false
    };

    ImportCapabilities {
        external_memory_ahb,
        external_semaphore_fd,
        sampler_ycbcr_conversion,
        queue_family_foreign,
    }
}

/// Result of importing an `AHardwareBuffer` into Vulkan memory + `VkImage`.
pub(super) enum ImportedAhbImage {
    /// Known RGB format supporting linear-filterable `SAMPLED_IMAGE`: wrapped directly as a
    /// `TEXTURE_BINDING` (`TextureUses::RESOURCE`) `wgpu::Texture` with zero intermediate copy
    /// or blit. `R8G8B8X8_UNORM` (`opaque_alpha`) uses `VK_COMPONENT_SWIZZLE_ONE` on alpha.
    DirectSample {
        texture: wgpu::Texture,
        raw_image: vk::Image,
    },
    /// Fallback for `TRANSFER_SRC`-only standard RGB formats lacking linear-filterable
    /// `SAMPLED_IMAGE`: wrapped as `COPY_SRC` for `copy_texture_to_texture`.
    DirectCopy {
        texture: wgpu::Texture,
        raw_image: vk::Image,
        wgpu_format: wgpu::TextureFormat,
        opaque_alpha: bool,
    },
    /// External format (`vkFormat == VK_FORMAT_UNDEFINED`, `externalFormat != 0`), YCbCr format,
    /// or non-wgpu RGB format routed through `YcbcrBlitCache`.
    YcbcrBlit {
        image: vk::Image,
        memory: vk::DeviceMemory,
        key: BlitKey,
    },
}

/// Imports `ahb_ptr` into a Vulkan `VkImage` + dedicated `VkDeviceMemory` via
/// `VK_ANDROID_external_memory_android_hardware_buffer`.
#[allow(clippy::too_many_arguments)]
pub(super) fn import_ahb_image(
    device: &wgpu::Device,
    caps: ImportCapabilities,
    ahb_ptr: *mut std::ffi::c_void,
    validated: ValidatedAhbDesc,
    explicit_color: Option<ColorInfo>,
    explicit_full_range: Option<bool>,
) -> Result<ImportedAhbImage, String> {
    // SAFETY: borrows raw Vulkan handles only to query AHB properties and create/bind the VkImage.
    let hal = unsafe { device.as_hal::<Vulkan>() }
        .ok_or_else(|| "AHardwareBuffer import needs wgpu's Vulkan backend".to_string())?;
    let instance = hal.shared_instance().raw_instance();
    let physical = hal.raw_physical_device();
    let raw_device = hal.raw_device();
    let ext_ahb = ash::android::external_memory_android_hardware_buffer::Device::new(
        instance, raw_device,
    );

    let mut fmt_props = vk::AndroidHardwareBufferFormatPropertiesANDROID::default();
    let (allocation_size, memory_type_bits) = {
        let mut ahb_props =
            vk::AndroidHardwareBufferPropertiesANDROID::default().push_next(&mut fmt_props);
        // SAFETY: `ahb_ptr` is kept alive by the caller's `OwnedAhb`; `fmt_props` stays pinned on
        // stack for `vkGetAndroidHardwareBufferPropertiesANDROID`.
        unsafe {
            ext_ahb.get_android_hardware_buffer_properties(
                ahb_ptr.cast::<vk::AHardwareBuffer>(),
                &mut ahb_props,
            )
        }
        .map_err(|e| format!("query AHardwareBuffer Vulkan properties: {e}"))?;
        (ahb_props.allocation_size, ahb_props.memory_type_bits)
    };

    if allocation_size == 0 {
        return Err("AHardwareBuffer reported zero Vulkan allocation size".into());
    }

    // SAFETY: read-only query on live physical device.
    let mem_props = unsafe { instance.get_physical_device_memory_properties(physical) };
    let mem_flags: Vec<u32> = mem_props
        .memory_types_as_slice()
        .iter()
        .map(|t| t.property_flags.as_raw())
        .collect();
    let memory_type_index = select_memory_type(
        memory_type_bits,
        &mem_flags,
        vk::MemoryPropertyFlags::DEVICE_LOCAL.as_raw(),
    )
    .ok_or_else(|| "no compatible Vulkan memory type for AHardwareBuffer".to_string())?;

    let vk_info = VulkanAhbFormatInfo {
        is_external: fmt_props.format == vk::Format::UNDEFINED,
        external_format: fmt_props.external_format,
        direct_wgpu_format: direct_wgpu_format(fmt_props.format),
        is_ycbcr_format: is_ycbcr_vk_format(fmt_props.format),
        has_sampled_image: fmt_props
            .format_features
            .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE),
        has_sampled_filter_linear: fmt_props
            .format_features
            .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR),
        has_transfer_src: fmt_props
            .format_features
            .contains(vk::FormatFeatureFlags::TRANSFER_SRC),
    };
    let mode = plan_import_mode(validated, vk_info, caps)?;
    let [width, height] = validated.size;

    match mode {
        ImportMode::DirectSample { wgpu_format, opaque_alpha } => {
            let (image, memory) = create_and_bind_ahb_image(
                raw_device,
                ahb_ptr,
                [width, height],
                fmt_props.format,
                0,
                vk::ImageUsageFlags::SAMPLED,
                allocation_size,
                memory_type_index,
            )?;
            let desc = pipeline::descriptor(width, height, wgpu_format);
            let hal_desc = wgpu::hal::TextureDescriptor {
                label: Some("ahb direct sample"),
                size: desc.size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: desc.dimension,
                format: desc.format,
                usage: wgpu::TextureUses::RESOURCE,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            };
            let view_components = if opaque_alpha {
                vk::ComponentMapping {
                    r: vk::ComponentSwizzle::IDENTITY,
                    g: vk::ComponentSwizzle::IDENTITY,
                    b: vk::ComponentSwizzle::IDENTITY,
                    a: vk::ComponentSwizzle::ONE,
                }
            } else {
                vk::ComponentMapping::default()
            };
            let drop_device = raw_device.clone();
            let drop_cb: wgpu::hal::DropCallback = Box::new(move || {
                // SAFETY: wgpu runs `drop_cb` inside `destroy_texture` only after all GPU commands
                // referencing `image` complete and while `drop_device` (`VkDevice`) is still alive.
                // Freeing `memory` releases Vulkan's internal `AHardwareBuffer` reference.
                unsafe {
                    drop_device.destroy_image(image, None);
                    drop_device.free_memory(memory, None);
                }
            });
            // SAFETY: `image` and `memory` were created on `hal`, match `hal_desc` (`SAMPLED` /
            // `TEXTURE_BINDING`-only so non-identity alpha swizzle `ONE` satisfies Vulkan VUIDs),
            // and stay alive until `drop_cb` runs with `TextureMemory::External`.
            let raw_tex = unsafe {
                hal.texture_from_raw_with_components(
                    image,
                    &hal_desc,
                    Some(drop_cb),
                    wgpu::hal::vulkan::TextureMemory::External,
                    view_components,
                )
            };
            drop(hal);
            // Register as `RESOURCE` (`SHADER_READ_ONLY_OPTIMAL`) so wgpu emits no `UNDEFINED`
            // discard barrier: `prepare_direct_submit` brackets sampling submissions with explicit
            // `GENERAL <-> SHADER_READ_ONLY_OPTIMAL` foreign/external queue-family barriers.
            // SAFETY: `raw_tex` belongs to `device` and matches `desc`.
            let texture = unsafe {
                device.create_texture_from_hal::<Vulkan>(raw_tex, &desc, wgpu::TextureUses::RESOURCE)
            };
            Ok(ImportedAhbImage::DirectSample { texture, raw_image: image })
        }
        ImportMode::DirectCopy { wgpu_format, opaque_alpha } => {
            let (image, memory) = create_and_bind_ahb_image(
                raw_device,
                ahb_ptr,
                [width, height],
                fmt_props.format,
                0,
                vk::ImageUsageFlags::TRANSFER_SRC,
                allocation_size,
                memory_type_index,
            )?;
            let mut desc = pipeline::descriptor(width, height, wgpu_format);
            desc.usage = wgpu::TextureUsages::COPY_SRC;
            let hal_desc = wgpu::hal::TextureDescriptor {
                label: Some("ahb source"),
                size: desc.size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: desc.dimension,
                format: desc.format,
                usage: wgpu::TextureUses::COPY_SRC,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            };
            let drop_device = raw_device.clone();
            let drop_cb: wgpu::hal::DropCallback = Box::new(move || {
                // SAFETY: wgpu runs `drop_cb` inside `destroy_texture` only after all GPU commands
                // referencing `image` complete and while `drop_device` (`VkDevice`) is still alive.
                // Freeing `memory` releases Vulkan's internal `AHardwareBuffer` reference.
                unsafe {
                    drop_device.destroy_image(image, None);
                    drop_device.free_memory(memory, None);
                }
            });
            // SAFETY: `image` and `memory` were created on `hal`, match `hal_desc`, and stay alive
            // until `drop_cb` runs (with `TextureMemory::External` so wgpu never double-frees).
            let raw_tex = unsafe {
                hal.texture_from_raw(
                    image,
                    &hal_desc,
                    Some(drop_cb),
                    wgpu::hal::vulkan::TextureMemory::External,
                )
            };
            drop(hal);
            // Register as `COPY_SRC` (`TRANSFER_SRC_OPTIMAL`) so wgpu emits no `UNDEFINED` discard
            // barrier: `flush_batch` brackets the copy with explicit `GENERAL <-> TRANSFER_SRC_OPTIMAL`
            // foreign/external queue-family barriers.
            // SAFETY: `raw_tex` belongs to `device` and matches `desc`.
            let texture = unsafe {
                device.create_texture_from_hal::<Vulkan>(raw_tex, &desc, wgpu::TextureUses::COPY_SRC)
            };
            Ok(ImportedAhbImage::DirectCopy {
                texture,
                raw_image: image,
                wgpu_format,
                opaque_alpha,
            })
        }
        ImportMode::YcbcrBlit { needs_ycbcr, opaque_alpha } => {
            let external_format = if vk_info.is_external { fmt_props.external_format } else { 0 };
            let (image, memory) = create_and_bind_ahb_image(
                raw_device,
                ahb_ptr,
                [width, height],
                fmt_props.format,
                external_format,
                vk::ImageUsageFlags::SAMPLED,
                allocation_size,
                memory_type_index,
            )?;

            let ycbcr_model = if fmt_props.suggested_ycbcr_model
                == vk::SamplerYcbcrModelConversion::RGB_IDENTITY
            {
                vk::SamplerYcbcrModelConversion::RGB_IDENTITY
            } else if let Some(color) = explicit_color {
                match color.matrix {
                    Matrix::Bt601 => vk::SamplerYcbcrModelConversion::YCBCR_601,
                    Matrix::Bt709 => vk::SamplerYcbcrModelConversion::YCBCR_709,
                    Matrix::Bt2020 => vk::SamplerYcbcrModelConversion::YCBCR_2020,
                }
            } else {
                fmt_props.suggested_ycbcr_model
            };
            let ycbcr_range = match explicit_full_range {
                Some(true) => vk::SamplerYcbcrRange::ITU_FULL,
                Some(false) => vk::SamplerYcbcrRange::ITU_NARROW,
                None => fmt_props.suggested_ycbcr_range,
            };
            let linear_filter = select_ycbcr_linear_filter(
                fmt_props
                    .format_features
                    .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR),
                fmt_props
                    .format_features
                    .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_YCBCR_CONVERSION_LINEAR_FILTER),
            );
            let comp = fmt_props.sampler_ycbcr_conversion_components;
            let key = BlitKey {
                target_format: validated.target_wgpu_format,
                opaque_alpha,
                needs_ycbcr,
                vk_format: fmt_props.format,
                external_format,
                ycbcr_model,
                ycbcr_range,
                components: [comp.r.as_raw(), comp.g.as_raw(), comp.b.as_raw(), comp.a.as_raw()],
                x_chroma_offset: fmt_props.suggested_x_chroma_offset,
                y_chroma_offset: fmt_props.suggested_y_chroma_offset,
                linear_filter,
            };
            Ok(ImportedAhbImage::YcbcrBlit { image, memory, key })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_and_bind_ahb_image(
    raw_device: &ash::Device,
    ahb_ptr: *mut std::ffi::c_void,
    size: [u32; 2],
    vk_format: vk::Format,
    external_format: u64,
    usage: vk::ImageUsageFlags,
    allocation_size: vk::DeviceSize,
    memory_type_index: u32,
) -> Result<(vk::Image, vk::DeviceMemory), String> {
    let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID);
    let mut ext_fmt = vk::ExternalFormatANDROID::default().external_format(external_format);
    let mut img_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk_format)
        .extent(vk::Extent3D { width: size[0], height: size[1], depth: 1 })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem);
    if external_format != 0 {
        img_info = img_info.push_next(&mut ext_fmt);
    }
    // SAFETY: `ext_mem` and `ext_fmt` remain pinned on the stack across `create_image`.
    let image = unsafe { raw_device.create_image(&img_info, None) }
        .map_err(|e| format!("create AHardwareBuffer VkImage: {e}"))?;

    // Per `VUID-vkGetImageMemoryRequirements-image-04004`, never call `get_image_memory_requirements`
    // on an unbound AHB image; use `allocation_size` and `memory_type_index` from
    // `vkGetAndroidHardwareBufferPropertiesANDROID` directly, with `VkMemoryDedicatedAllocateInfo`
    // referencing `image` (`VUID-VkMemoryAllocateInfo-pNext-02390`).
    let mut import_info = vk::ImportAndroidHardwareBufferInfoANDROID::default()
        .buffer(ahb_ptr.cast::<vk::AHardwareBuffer>());
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(allocation_size)
        .memory_type_index(memory_type_index)
        .push_next(&mut import_info)
        .push_next(&mut dedicated_info);
    // SAFETY: `import_info` and `dedicated_info` stay pinned on the stack while `allocate_memory`
    // runs; Vulkan acquires its own internal reference to `ahb_ptr` on success.
    let memory = match unsafe { raw_device.allocate_memory(&alloc_info, None) } {
        Ok(mem) => mem,
        Err(e) => {
            // SAFETY: destroys the unbound `image` on allocation failure.
            unsafe { raw_device.destroy_image(image, None) };
            return Err(format!("import AHardwareBuffer Vulkan memory: {e}"));
        }
    };
    // SAFETY: `memory` was dedicated to `image` and imported from `ahb_ptr`.
    if let Err(e) = unsafe { raw_device.bind_image_memory(image, memory, 0) } {
        // SAFETY: frees imported memory and destroys `image` on bind failure.
        unsafe {
            raw_device.free_memory(memory, None);
            raw_device.destroy_image(image, None);
        }
        return Err(format!("bind AHardwareBuffer memory: {e}"));
    }
    Ok((image, memory))
}

/// Lazy inline-WGSL pass forcing alpha to `1.0` for `R8G8B8X8_UNORM` direct copies.
#[derive(Default)]
pub(super) struct AlphaFill {
    pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
}

impl AlphaFill {
    pub(super) fn fill_alpha_one(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
        format: wgpu::TextureFormat,
    ) {
        let idx = self.ensure_pipeline(device, format);
        let view = target.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ahb alpha fill"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipelines[idx].1);
        pass.draw(0..3, 0..1);
    }

    fn ensure_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> usize {
        if let Some(i) = self.pipelines.iter().position(|(f, _)| *f == format) {
            return i;
        }
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ahb alpha fill"),
            source: wgpu::ShaderSource::Wgsl(ALPHA_FILL_WGSL.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ahb alpha fill"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ahb alpha fill"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_fill"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_alpha_one"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALPHA,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.push((format, pipeline));
        self.pipelines.len() - 1
    }
}