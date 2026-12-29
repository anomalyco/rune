//! Raw Vulkan `VK_ANDROID_external_memory_android_hardware_buffer` queries, `VkImage` +
//! `VkDeviceMemory` import, queue-family barrier encoding, and `R8G8B8X8_UNORM` alpha fill.

#![allow(unsafe_code)]

use super::abi::{
    AHB_FORCE_COPY_ENV, ALPHA_FILL_WGSL, AhbBarrierSpec, ExternalQueueFamily, ImportCapabilities,
    ImportMode, ImportOptions, ReadTarget, TransferPhase, VK_FORMAT_A2B10G10R10_UNORM_PACK32,
    VK_FORMAT_B8G8R8A8_SRGB, VK_FORMAT_B8G8R8A8_UNORM, VK_FORMAT_R8G8B8A8_SRGB,
    VK_FORMAT_R8G8B8A8_UNORM, VK_FORMAT_R16G16B16A16_SFLOAT, ValidatedAhbDesc,
    VulkanAhbFormatInfo, direct_wgpu_format_for_vk_raw, is_powervr_adapter, plan_import_mode_with,
    resolve_prefer_copy, select_memory_type, select_ycbcr_linear_filter, unorm_twin_vk_format_raw,
};
use super::ycbcr_blit::BlitKey;
use crate::native_surface::vk_sync_fd;
use crate::native_surface::{ColorInfo, Matrix, pipeline};
use rune_gpu::vk;

pub(super) fn vk_target_format(format: rune_gpu::TextureFormat) -> Result<vk::Format, String> {
    match format {
        rune_gpu::TextureFormat::Rgba8Unorm => Ok(vk::Format::R8G8B8A8_UNORM),
        rune_gpu::TextureFormat::Bgra8Unorm => Ok(vk::Format::B8G8R8A8_UNORM),
        rune_gpu::TextureFormat::Rgb10a2Unorm => Ok(vk::Format::A2B10G10R10_UNORM_PACK32),
        rune_gpu::TextureFormat::Rgba16Float => Ok(vk::Format::R16G16B16A16_SFLOAT),
        other => Err(format!("unsupported Android AHB target format {other:?}")),
    }
}

const _: () = {
    assert!(VK_FORMAT_R8G8B8A8_UNORM == vk::Format::R8G8B8A8_UNORM.as_raw());
    assert!(VK_FORMAT_R8G8B8A8_SRGB == vk::Format::R8G8B8A8_SRGB.as_raw());
    assert!(VK_FORMAT_B8G8R8A8_UNORM == vk::Format::B8G8R8A8_UNORM.as_raw());
    assert!(VK_FORMAT_B8G8R8A8_SRGB == vk::Format::B8G8R8A8_SRGB.as_raw());
    assert!(VK_FORMAT_A2B10G10R10_UNORM_PACK32 == vk::Format::A2B10G10R10_UNORM_PACK32.as_raw());
    assert!(VK_FORMAT_R16G16B16A16_SFLOAT == vk::Format::R16G16B16A16_SFLOAT.as_raw());
};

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

/// Records `spec` for `images` into `cmd`.
pub(super) fn encode_barrier_into(
    raw: &vk::Device,
    cmd: vk::CommandBuffer,
    spec: AhbBarrierSpec,
    images: &[vk::Image],
) {
    let entries: Vec<_> = images.iter().map(|&img| (img, vk::ImageAspectFlags::COLOR)).collect();
    vk_sync_fd::encode_barrier_into(raw, cmd, spec, &entries);
}

/// Records an acquire or release queue-family ownership barrier for `images` into a fresh
/// `rune_gpu::CommandBuffer`.
pub(super) fn encode_barrier_cb(
    device: &rune_gpu::Device,
    phase: TransferPhase,
    target: ReadTarget,
    external: ExternalQueueFamily,
    queue_family_index: u32,
    images: &[vk::Image],
) -> Option<rune_gpu::CommandBuffer> {
    if images.is_empty() {
        return None;
    }
    let spec = AhbBarrierSpec::plan_for(phase, target, external, queue_family_index);
    let label = match (phase, target) {
        (TransferPhase::Acquire, ReadTarget::TransferSrc) => "ahb copy acquire barrier",
        (TransferPhase::Release, ReadTarget::TransferSrc) => "ahb copy release barrier",
        (TransferPhase::Acquire, _) => "ahb sample acquire barrier",
        (TransferPhase::Release, _) => "ahb sample release barrier",
    };
    let entries: Vec<_> = images.iter().map(|&img| (img, vk::ImageAspectFlags::COLOR)).collect();
    vk_sync_fd::encode_barrier_cb(device, label, spec, &entries)
}

/// Probes Android AHB external-memory Vulkan capabilities on `device`.
pub(super) fn query_device_capabilities(device: &rune_gpu::Device) -> ImportCapabilities {
    if device.try_raw_vk_device().is_none() {
        return ImportCapabilities::default();
    }
    let info = device.adapter_info();
    let prefer_copy = resolve_prefer_copy(
        rune_core::env::var(AHB_FORCE_COPY_ENV).as_deref(),
        is_powervr_adapter(&info.name, info.vendor),
    );
    ImportCapabilities {
        external_memory_ahb: device.has_android_hardware_buffer(),
        external_semaphore_fd: device.has_external_semaphore_fd(),
        sampler_ycbcr_conversion: device.has_sampler_ycbcr_conversion(),
        queue_family_foreign: device.has_queue_family_foreign(),
        prefer_copy,
    }
}

/// Result of importing an `AHardwareBuffer` into Vulkan memory + `VkImage`.
pub(super) enum ImportedAhbImage {
    /// Known RGB format supporting linear-filterable `SAMPLED_IMAGE`: wrapped directly as a
    /// `TEXTURE_BINDING` (`TextureUses::RESOURCE`) `rune_gpu::Texture` with zero intermediate copy
    /// or blit. `R8G8B8X8_UNORM` (`opaque_alpha`) uses `VK_COMPONENT_SWIZZLE_ONE` on alpha.
    DirectSample {
        texture: rune_gpu::Texture,
        raw_image: vk::Image,
    },
    /// Fallback for `TRANSFER_SRC`-only standard RGB formats lacking linear-filterable
    /// `SAMPLED_IMAGE`: wrapped as `COPY_SRC` for `copy_texture_to_texture`.
    DirectCopy {
        texture: rune_gpu::Texture,
        raw_image: vk::Image,
        wgpu_format: rune_gpu::TextureFormat,
        opaque_alpha: bool,
    },
    /// External format (`vkFormat == VK_FORMAT_UNDEFINED`, `externalFormat != 0`), YCbCr format,
    /// or non-wgpu RGB format. When `direct` is `true`, `Importer` attempts zero-copy immutable
    /// `VkSamplerYcbcrConversion` direct sampling and fails closed to `YcbcrBlitCache` on error.
    Ycbcr {
        image: vk::Image,
        memory: vk::DeviceMemory,
        key: BlitKey,
        direct: bool,
    },
}

/// Imports `ahb_ptr` into a Vulkan `VkImage` + dedicated `VkDeviceMemory` via
/// `VK_ANDROID_external_memory_android_hardware_buffer`.
#[allow(clippy::too_many_arguments)]
pub(super) fn import_ahb_image(
    device: &rune_gpu::Device,
    caps: ImportCapabilities,
    ahb_ptr: *mut std::ffi::c_void,
    validated: ValidatedAhbDesc,
    explicit_color: Option<ColorInfo>,
    explicit_full_range: Option<bool>,
    opts: ImportOptions,
) -> Result<ImportedAhbImage, String> {
    let (Some(instance), Some(physical), Some(raw_device)) = (
        device.try_raw_vk_instance(),
        device.try_raw_physical_device(),
        device.try_raw_vk_device(),
    ) else {
        return Err("AHardwareBuffer import needs Rune's Vulkan backend".to_string());
    };
    let mut fmt_props = vk::AndroidHardwareBufferFormatPropertiesANDROID::default();
    let (allocation_size, memory_type_bits) = {
        let mut ahb_props = vk::AndroidHardwareBufferPropertiesANDROID::default();
        // SAFETY: `ahb_ptr` is kept alive by the caller's `OwnedAhb`; `fmt_props` stays pinned on
        // stack for `vkGetAndroidHardwareBufferPropertiesANDROID`.
        unsafe {
            vk::push_next(&mut ahb_props, &mut fmt_props);
            raw_device.get_android_hardware_buffer_properties(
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
        direct_wgpu_format: direct_wgpu_format_for_vk_raw(fmt_props.format.as_raw()),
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
    let mode = plan_import_mode_with(validated, vk_info, caps, opts)?;
    let [width, height] = validated.size;

    match mode {
        ImportMode::DirectSample { wgpu_format, opaque_alpha } => {
            let (image, memory) = create_direct_ahb_image(
                raw_device,
                ahb_ptr,
                [width, height],
                fmt_props.format,
                vk::ImageUsageFlags::SAMPLED,
                true,
                allocation_size,
                memory_type_index,
            )?;
            let desc = pipeline::descriptor(width, height, wgpu_format);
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
            let drop_cb: Box<dyn FnOnce() + Send + Sync> = Box::new(move || {
                // SAFETY: invoked after all GPU commands referencing `image` complete while
                // `drop_device` (`VkDevice`) is still alive.
                unsafe {
                    drop_device.destroy_image(image);
                    drop_device.free_memory(memory);
                }
            });
            // SAFETY: `image` and `memory` belong to `device`, match `desc`, and enter in
            // `SHADER_READ_ONLY_OPTIMAL`.
            let texture = unsafe {
                device.texture_from_vk_image_with_components(
                    image,
                    &desc,
                    Some(drop_cb),
                    view_components,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                )
            };
            Ok(ImportedAhbImage::DirectSample { texture, raw_image: image })
        }
        ImportMode::DirectCopy { wgpu_format, opaque_alpha } => {
            let (image, memory) = create_direct_ahb_image(
                raw_device,
                ahb_ptr,
                [width, height],
                fmt_props.format,
                vk::ImageUsageFlags::TRANSFER_SRC,
                false,
                allocation_size,
                memory_type_index,
            )?;
            let mut desc = pipeline::descriptor(width, height, wgpu_format);
            desc.usage = rune_gpu::TextureUsages::COPY_SRC;
            let drop_device = raw_device.clone();
            let drop_cb: Box<dyn FnOnce() + Send + Sync> = Box::new(move || {
                // SAFETY: invoked after all GPU commands referencing `image` complete while
                // `drop_device` (`VkDevice`) is still alive.
                unsafe {
                    drop_device.destroy_image(image);
                    drop_device.free_memory(memory);
                }
            });
            // SAFETY: `image` and `memory` belong to `device`, match `desc`, and enter in
            // `TRANSFER_SRC_OPTIMAL`.
            let texture = unsafe {
                device.texture_from_vk_image_with_components(
                    image,
                    &desc,
                    Some(drop_cb),
                    vk::ComponentMapping::default(),
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                )
            };
            Ok(ImportedAhbImage::DirectCopy {
                texture,
                raw_image: image,
                wgpu_format,
                opaque_alpha,
            })
        }
        ImportMode::DirectYcbcrSample { opaque_alpha } | ImportMode::YcbcrBlit { opaque_alpha, .. } => {
            let (needs_ycbcr, direct) = if let ImportMode::YcbcrBlit { needs_ycbcr, .. } = mode {
                (needs_ycbcr, false)
            } else {
                (true, true)
            };
            let external_format = if vk_info.is_external { fmt_props.external_format } else { 0 };
            let (image, memory) = create_and_bind_ahb_image(
                raw_device,
                ahb_ptr,
                [width, height],
                fmt_props.format,
                external_format,
                vk::ImageCreateFlags::default(),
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
            Ok(ImportedAhbImage::Ycbcr { image, memory, key, direct })
        }
    }
}

/// Creates and binds a direct-sample or direct-copy AHB `VkImage`, preferring the UNORM twin when
/// the driver reports an 8-bit `*_SRGB` format so the video shader does not decode sRGB twice.
///
/// If the driver rejects the UNORM twin, retries with `reported_format`: direct sampling requests
/// `MUTABLE_FORMAT` so the subsequent UNORM `VkImageView` stays valid, while direct copy relies on
/// `vkCmdCopyImage`'s bitwise copy between size-compatible formats.
#[allow(clippy::too_many_arguments)]
fn create_direct_ahb_image(
    raw_device: &vk::Device,
    ahb_ptr: *mut std::ffi::c_void,
    size: [u32; 2],
    reported_format: vk::Format,
    usage: vk::ImageUsageFlags,
    needs_unorm_view: bool,
    allocation_size: vk::DeviceSize,
    memory_type_index: u32,
) -> Result<(vk::Image, vk::DeviceMemory), String> {
    let twin = vk::Format::from_raw(unorm_twin_vk_format_raw(reported_format.as_raw()));
    match create_and_bind_ahb_image(
        raw_device,
        ahb_ptr,
        size,
        twin,
        0,
        vk::ImageCreateFlags::default(),
        usage,
        allocation_size,
        memory_type_index,
    ) {
        Ok(pair) => Ok(pair),
        Err(_) if twin != reported_format => {
            let flags = if needs_unorm_view {
                vk::ImageCreateFlags::MUTABLE_FORMAT
            } else {
                vk::ImageCreateFlags::default()
            };
            create_and_bind_ahb_image(
                raw_device,
                ahb_ptr,
                size,
                reported_format,
                0,
                flags,
                usage,
                allocation_size,
                memory_type_index,
            )
        }
        Err(err) => Err(err),
    }
}

#[allow(clippy::too_many_arguments)]
fn create_and_bind_ahb_image(
    raw_device: &vk::Device,
    ahb_ptr: *mut std::ffi::c_void,
    size: [u32; 2],
    vk_format: vk::Format,
    external_format: u64,
    flags: vk::ImageCreateFlags,
    usage: vk::ImageUsageFlags,
    allocation_size: vk::DeviceSize,
    memory_type_index: u32,
) -> Result<(vk::Image, vk::DeviceMemory), String> {
    let mut ext_mem = vk::ExternalMemoryImageCreateInfo {
        handle_types: vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID,
        ..Default::default()
    };
    let mut ext_fmt = vk::ExternalFormatANDROID { external_format, ..Default::default() };
    let mut img_info = vk::ImageCreateInfo {
        flags,
        image_type: vk::ImageType::TYPE_2D,
        format: vk_format,
        extent: vk::Extent3D { width: size[0], height: size[1], depth: 1 },
        mip_levels: 1,
        array_layers: 1,
        samples: vk::SampleCountFlags::TYPE_1,
        tiling: vk::ImageTiling::OPTIMAL,
        usage,
        sharing_mode: vk::SharingMode::EXCLUSIVE,
        initial_layout: vk::ImageLayout::UNDEFINED,
        ..Default::default()
    };
    // SAFETY: `ext_mem` and `ext_fmt` remain pinned on the stack across `create_image`.
    let image = unsafe {
        vk::push_next(&mut img_info, &mut ext_mem);
        if external_format != 0 {
            vk::push_next(&mut img_info, &mut ext_fmt);
        }
        raw_device.create_image(&img_info)
    }
    .map_err(|e| format!("create AHardwareBuffer VkImage: {e}"))?;

    // Per `VUID-vkGetImageMemoryRequirements-image-04004`, never call `get_image_memory_requirements`
    // on an unbound AHB image; use `allocation_size` and `memory_type_index` from
    // `vkGetAndroidHardwareBufferPropertiesANDROID` directly, with `VkMemoryDedicatedAllocateInfo`
    // referencing `image` (`VUID-VkMemoryAllocateInfo-pNext-02390`).
    let mut import_info = vk::ImportAndroidHardwareBufferInfoANDROID {
        buffer: ahb_ptr.cast::<vk::AHardwareBuffer>(),
        ..Default::default()
    };
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo { image, ..Default::default() };
    let mut alloc_info = vk::MemoryAllocateInfo {
        allocation_size,
        memory_type_index,
        ..Default::default()
    };
    // SAFETY: `import_info` and `dedicated_info` stay pinned on the stack while `allocate_memory`
    // runs; Vulkan acquires its own internal reference to `ahb_ptr` on success.
    let memory = match unsafe {
        vk::push_next(&mut alloc_info, &mut import_info);
        vk::push_next(&mut alloc_info, &mut dedicated_info);
        raw_device.allocate_memory(&alloc_info)
    } {
        Ok(mem) => mem,
        Err(e) => {
            // SAFETY: destroys the unbound `image` on allocation failure.
            unsafe { raw_device.destroy_image(image) };
            return Err(format!("import AHardwareBuffer Vulkan memory: {e}"));
        }
    };
    // SAFETY: `memory` was dedicated to `image` and imported from `ahb_ptr`.
    if let Err(e) = unsafe { raw_device.bind_image_memory(image, memory, 0) } {
        // SAFETY: frees imported memory and destroys `image` on bind failure.
        unsafe {
            raw_device.free_memory(memory);
            raw_device.destroy_image(image);
        }
        return Err(format!("bind AHardwareBuffer memory: {e}"));
    }
    Ok((image, memory))
}

/// Lazy inline-WGSL pass forcing alpha to `1.0` for `R8G8B8X8_UNORM` direct copies.
#[derive(Default)]
pub(super) struct AlphaFill {
    pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
}

impl AlphaFill {
    pub(super) fn fill_alpha_one(
        &mut self,
        device: &rune_gpu::Device,
        encoder: &mut rune_gpu::CommandEncoder,
        target: &rune_gpu::Texture,
        format: rune_gpu::TextureFormat,
    ) {
        let idx = self.ensure_pipeline(device, format);
        let view = target.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("ahb alpha fill"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Load, store: rune_gpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        pass.set_pipeline(&self.pipelines[idx].1);
        pass.draw(0..3, 0..1);
    }

    fn ensure_pipeline(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> usize {
        if let Some(i) = self.pipelines.iter().position(|(f, _)| *f == format) {
            return i;
        }
        crate::native_surface::spv::register_builtin_library();
        let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("ahb alpha fill"),
            source: rune_gpu::ShaderSource::Wgsl(ALPHA_FILL_WGSL.into()),
        });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("ahb alpha fill"),
            bind_group_layouts: &[],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
            label: Some("ahb alpha fill"),
            layout: Some(&layout),
            vertex: rune_gpu::VertexState {
                module: &shader,
                entry_point: Some("vs_fill"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: rune_gpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_alpha_one"),
                compilation_options: Default::default(),
                targets: &[Some(rune_gpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: rune_gpu::ColorWrites::ALPHA,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.pipelines.push((format, pipeline));
        self.pipelines.len() - 1
    }
}