//! Cross-platform unit tests for Android `AHardwareBuffer` ABI layout, descriptor validation,
//! Vulkan memory-type selection, YCbCr filter rules, queue-family ownership barriers, capability
//! queries, and Android-target null-pointer / `sync_file` fence checks.

#[cfg(target_os = "android")]
use super::android::abi;
#[cfg(not(target_os = "android"))]
use super::android_abi as abi;

use super::{Format, GpuFrameContract, Transfer};
use abi::{
    AHARDWAREBUFFER_FORMAT_BLOB, AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED,
    AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM, AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM,
    AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM, AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM,
    AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM, AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT,
    AHARDWAREBUFFER_FORMAT_Y8CB8CR8_420, AHARDWAREBUFFER_FORMAT_YCBCR_P010,
    AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER, AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE,
    AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT, AHB_FORCE_COPY_ENV, AHardwareBufferDesc, AccessMask,
    AhbBarrierSpec, AhbCacheKey, AhbFormatClass, AhbSlotRing, CacheLookup, ExternalQueueFamily,
    ImageLayout, ImportCapabilities, ImportMode, ImportOptions, MAX_CACHED_AHBS, PipelineStage,
    ReadTarget,
    TransferPhase, VK_FORMAT_A2B10G10R10_UNORM_PACK32, VK_FORMAT_B8G8R8A8_SRGB,
    VK_FORMAT_B8G8R8A8_UNORM, VK_FORMAT_R8G8B8A8_SRGB, VK_FORMAT_R8G8B8A8_UNORM,
    VK_FORMAT_R16G16B16A16_SFLOAT, VK_QUEUE_FAMILY_EXTERNAL, VK_QUEUE_FAMILY_FOREIGN_EXT,
    VulkanAhbFormatInfo, direct_wgpu_format_for_vk_raw, is_powervr_adapter, normalize_ycbcr_crop,
    plan_import_mode, plan_import_mode_with, ycbcr_sampling_dims,
    resolve_prefer_copy, select_memory_type, select_ycbcr_linear_filter, unorm_twin_vk_format_raw,
    validate_desc,
};

fn base_desc(format: u32) -> AHardwareBufferDesc {
    AHardwareBufferDesc {
        width: 1920,
        height: 1080,
        layers: 1,
        format,
        usage: AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE,
        stride: 1920,
        rfu0: 0,
        rfu1: 0,
    }
}

#[test]
fn android_contract_and_desc_abi_layout() {
    assert!(GpuFrameContract::ANDROID.supported);
    assert!(!GpuFrameContract::ANDROID.zero_copy);
    assert!(GpuFrameContract::ANDROID.release_callback_on_skip);
    assert!(!GpuFrameContract::ANDROID.gpu_release_fence);
    assert!(GpuFrameContract::ANDROID.oriented);
    assert!(GpuFrameContract::ANDROID.producer_acquire_fence);

    let expected_align = if cfg!(all(target_arch = "x86", not(target_os = "windows"))) {
        4
    } else {
        8
    };
    assert_eq!(std::mem::size_of::<AHardwareBufferDesc>(), 40);
    assert_eq!(
        std::mem::align_of::<AHardwareBufferDesc>(),
        std::mem::align_of::<u64>()
    );
    assert_eq!(std::mem::align_of::<AHardwareBufferDesc>(), expected_align);
    assert_eq!(std::mem::offset_of!(AHardwareBufferDesc, width), 0);
    assert_eq!(std::mem::offset_of!(AHardwareBufferDesc, height), 4);
    assert_eq!(std::mem::offset_of!(AHardwareBufferDesc, layers), 8);
    assert_eq!(std::mem::offset_of!(AHardwareBufferDesc, format), 12);
    assert_eq!(std::mem::offset_of!(AHardwareBufferDesc, usage), 16);
    assert_eq!(std::mem::offset_of!(AHardwareBufferDesc, stride), 24);
    assert_eq!(std::mem::offset_of!(AHardwareBufferDesc, rfu0), 28);
    assert_eq!(std::mem::offset_of!(AHardwareBufferDesc, rfu1), 32);
}

#[test]
fn validate_desc_rejects_invalid_dimensions_layers_format_and_usage() {
    for [w, h] in [[0, 1080], [1920, 0], [16385, 16], [16, 16385], [u32::MAX, 1]] {
        let mut d = base_desc(AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM);
        d.width = w;
        d.height = h;
        assert_eq!(validate_desc(&d).unwrap_err(), "video size must be 1..16384");
    }

    for layers in [0, 2, 6] {
        let mut d = base_desc(AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM);
        d.layers = layers;
        let err = validate_desc(&d).unwrap_err();
        assert!(err.contains("layers == 1"), "unexpected error: {err}");
    }

    let zero_fmt = base_desc(0);
    assert!(validate_desc(&zero_fmt).unwrap_err().contains("format 0"));

    let blob = base_desc(AHARDWAREBUFFER_FORMAT_BLOB);
    assert!(validate_desc(&blob).unwrap_err().contains("blob"));

    let mut missing_sampled = base_desc(AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM);
    missing_sampled.usage = AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER;
    assert!(validate_desc(&missing_sampled).unwrap_err().contains("GPU_SAMPLED_IMAGE"));

    let mut protected = base_desc(AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM);
    protected.usage |= AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT;
    assert!(validate_desc(&protected).unwrap_err().contains("protected"));
}

#[test]
fn validate_desc_classifies_known_rgb_yuv_and_vendor_mediacodec_formats() {
    let cases = [
        (
            AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM,
            AhbFormatClass::Rgba8,
            Format::Bgra,
            rune_gpu::TextureFormat::Rgba8Unorm,
            Transfer::Srgb,
            false,
        ),
        (
            AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM,
            AhbFormatClass::Rgbx8,
            Format::Bgra,
            rune_gpu::TextureFormat::Rgba8Unorm,
            Transfer::Srgb,
            true,
        ),
        (
            AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT,
            AhbFormatClass::Rgba16Float,
            Format::Rgba16Float,
            rune_gpu::TextureFormat::Rgba16Float,
            Transfer::Linear,
            false,
        ),
        (
            AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM,
            AhbFormatClass::Rgb10a2,
            Format::Bgra,
            rune_gpu::TextureFormat::Rgb10a2Unorm,
            Transfer::Srgb,
            false,
        ),
        (
            AHARDWAREBUFFER_FORMAT_Y8CB8CR8_420,
            AhbFormatClass::Yuv8,
            Format::Bgra,
            rune_gpu::TextureFormat::Rgba8Unorm,
            Transfer::Bt709,
            true,
        ),
        (
            AHARDWAREBUFFER_FORMAT_YCBCR_P010,
            AhbFormatClass::YuvP010,
            Format::Bgra,
            rune_gpu::TextureFormat::Rgb10a2Unorm,
            Transfer::Bt709,
            true,
        ),
        (
            AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED,
            AhbFormatClass::ExternalOpaque,
            Format::Bgra,
            rune_gpu::TextureFormat::Rgba8Unorm,
            Transfer::Bt709,
            true,
        ),
        (
            AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM,
            AhbFormatClass::ExternalOpaque,
            Format::Bgra,
            rune_gpu::TextureFormat::Rgba8Unorm,
            Transfer::Bt709,
            true,
        ),
        (
            AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM,
            AhbFormatClass::ExternalOpaque,
            Format::Bgra,
            rune_gpu::TextureFormat::Rgba8Unorm,
            Transfer::Bt709,
            true,
        ),
        // Vendor MediaCodec HAL format (e.g. Qualcomm UBWC 4:2:0) routes via external format.
        (
            0x7FA3_0C06,
            AhbFormatClass::ExternalOpaque,
            Format::Bgra,
            rune_gpu::TextureFormat::Rgba8Unorm,
            Transfer::Bt709,
            true,
        ),
    ];

    for (raw_fmt, want_class, want_surface, want_wgpu, want_transfer, want_opaque) in cases {
        let mut d = base_desc(raw_fmt);
        d.width = 3840;
        d.height = 2160;
        let v = validate_desc(&d).unwrap_or_else(|e| panic!("format {raw_fmt:#x}: {e}"));
        assert_eq!(v.size, [3840, 2160]);
        assert_eq!(v.class, want_class, "format {raw_fmt:#x}");
        assert_eq!(v.surface_format, want_surface, "format {raw_fmt:#x}");
        assert_eq!(v.target_wgpu_format, want_wgpu, "format {raw_fmt:#x}");
        assert_eq!(v.default_transfer, want_transfer, "format {raw_fmt:#x}");
        assert_eq!(v.opaque_alpha, want_opaque, "format {raw_fmt:#x}");
    }
}

#[test]
fn select_memory_type_prefers_device_local_and_falls_back() {
    const DEVICE_LOCAL: u32 = 1 << 0;
    const HOST_VISIBLE: u32 = 1 << 1;

    let types = [HOST_VISIBLE, DEVICE_LOCAL | HOST_VISIBLE, DEVICE_LOCAL];
    // Both bit 0 (host-only) and bit 1 (device-local) set -> prefers bit 1.
    assert_eq!(select_memory_type(0b011, &types, DEVICE_LOCAL), Some(1));
    // Only bit 0 (non-device-local) set -> falls back to bit 0.
    assert_eq!(select_memory_type(0b001, &types, DEVICE_LOCAL), Some(0));
    // Bit 2 set -> selects bit 2.
    assert_eq!(select_memory_type(0b100, &types, DEVICE_LOCAL), Some(2));
    // Empty mask or only out-of-range bits -> None.
    assert_eq!(select_memory_type(0, &types, DEVICE_LOCAL), None);
    assert_eq!(select_memory_type(1 << 5, &types, DEVICE_LOCAL), None);
    assert_eq!(select_memory_type(u32::MAX, &[], DEVICE_LOCAL), None);
}

#[test]
fn ycbcr_filter_selection_requires_both_linear_feature_bits() {
    assert!(!select_ycbcr_linear_filter(false, false));
    assert!(!select_ycbcr_linear_filter(true, false));
    assert!(!select_ycbcr_linear_filter(false, true));
    assert!(select_ycbcr_linear_filter(true, true));
}

#[test]
fn import_capabilities_helpers() {
    let empty = ImportCapabilities::default();
    assert!(!empty.can_import());
    assert!(!empty.can_direct_sample());
    assert!(!empty.can_import_external_ycbcr());

    let ahb_only = ImportCapabilities {
        external_memory_ahb: true,
        external_semaphore_fd: false,
        sampler_ycbcr_conversion: false,
        queue_family_foreign: true,
        prefer_copy: false,
    };
    assert!(ahb_only.can_import());
    assert!(ahb_only.can_direct_sample());
    assert!(!ahb_only.can_import_external_ycbcr());

    let full = ImportCapabilities {
        external_memory_ahb: true,
        external_semaphore_fd: true,
        sampler_ycbcr_conversion: true,
        queue_family_foreign: true,
        prefer_copy: false,
    };
    assert!(full.can_import());
    assert!(full.can_direct_sample());
    assert!(full.can_import_external_ycbcr());
}

#[test]
fn barrier_plan_covers_foreign_external_and_transfer_vs_shader_read() {
    let qfi = 3;
    assert_eq!(ExternalQueueFamily::from_extension_support(true), ExternalQueueFamily::Foreign);
    assert_eq!(
        ExternalQueueFamily::from_extension_support(false),
        ExternalQueueFamily::ExternalFallback
    );
    assert_eq!(ExternalQueueFamily::Foreign.raw(), VK_QUEUE_FAMILY_FOREIGN_EXT);
    assert_eq!(ExternalQueueFamily::ExternalFallback.raw(), VK_QUEUE_FAMILY_EXTERNAL);

    let acq_copy = AhbBarrierSpec::plan_for(
        TransferPhase::Acquire,
        ReadTarget::TransferSrc,
        ExternalQueueFamily::Foreign,
        qfi,
    );
    assert_eq!(acq_copy.old_layout, ImageLayout::General);
    assert_eq!(acq_copy.new_layout, ImageLayout::TransferSrcOptimal);
    assert_eq!(acq_copy.src_stage, PipelineStage::TopOfPipe);
    assert_eq!(acq_copy.dst_stage, PipelineStage::Transfer);
    assert_eq!(acq_copy.src_access, AccessMask::None);
    assert_eq!(acq_copy.dst_access, AccessMask::TransferRead);
    assert_eq!(acq_copy.src_queue_family, VK_QUEUE_FAMILY_FOREIGN_EXT);
    assert_eq!(acq_copy.dst_queue_family, qfi);
    assert!(acq_copy.memory_barrier.is_none());

    let rel_copy = AhbBarrierSpec::plan_for(
        TransferPhase::Release,
        ReadTarget::TransferSrc,
        ExternalQueueFamily::Foreign,
        qfi,
    );
    assert_eq!(rel_copy.old_layout, ImageLayout::TransferSrcOptimal);
    assert_eq!(rel_copy.new_layout, ImageLayout::General);
    assert_eq!(rel_copy.src_queue_family, qfi);
    assert_eq!(rel_copy.dst_queue_family, VK_QUEUE_FAMILY_FOREIGN_EXT);
    assert!(rel_copy.memory_barrier.is_none());

    let acq_ycbcr = AhbBarrierSpec::plan_for(
        TransferPhase::Acquire,
        ReadTarget::ShaderRead,
        ExternalQueueFamily::ExternalFallback,
        qfi,
    );
    assert_eq!(acq_ycbcr.old_layout, ImageLayout::General);
    assert_eq!(acq_ycbcr.new_layout, ImageLayout::ShaderReadOnlyOptimal);
    assert_eq!(acq_ycbcr.src_stage, PipelineStage::AllCommands);
    assert_eq!(acq_ycbcr.dst_stage, PipelineStage::FragmentShader);
    assert_eq!(acq_ycbcr.dst_access, AccessMask::ShaderRead);
    assert_eq!(acq_ycbcr.src_queue_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(acq_ycbcr.dst_queue_family, qfi);
    let mb = acq_ycbcr.memory_barrier.expect("external fallback needs memory barrier");
    assert_eq!(mb.src_access, AccessMask::MemoryWrite);
    assert_eq!(mb.dst_access, AccessMask::ShaderRead);

    let rel_ycbcr = AhbBarrierSpec::plan_for(
        TransferPhase::Release,
        ReadTarget::ShaderRead,
        ExternalQueueFamily::ExternalFallback,
        qfi,
    );
    assert_eq!(rel_ycbcr.old_layout, ImageLayout::ShaderReadOnlyOptimal);
    assert_eq!(rel_ycbcr.new_layout, ImageLayout::General);
    assert_eq!(rel_ycbcr.src_stage, PipelineStage::FragmentShader);
    assert_eq!(rel_ycbcr.dst_stage, PipelineStage::AllCommands);
    assert_eq!(rel_ycbcr.src_access, AccessMask::ShaderRead);
    let mb_rel = rel_ycbcr.memory_barrier.expect("external fallback needs memory barrier");
    assert_eq!(mb_rel.src_access, AccessMask::ShaderRead);
    assert_eq!(mb_rel.dst_access, AccessMask::MemoryReadWrite);
}

#[test]
fn plan_import_mode_prefers_direct_sample_and_falls_back_cleanly() {
    let full_caps = ImportCapabilities {
        external_memory_ahb: true,
        external_semaphore_fd: true,
        sampler_ycbcr_conversion: true,
        queue_family_foreign: true,
        prefer_copy: false,
    };
    let no_ycbcr_caps = ImportCapabilities {
        external_memory_ahb: true,
        external_semaphore_fd: false,
        sampler_ycbcr_conversion: false,
        queue_family_foreign: true,
        prefer_copy: false,
    };

    // 1. Standard RGB formats (including RGBX8 format 2 with opaque_alpha = true) pick DirectSample
    //    whenever linear-filterable SAMPLED_IMAGE is available, even if TRANSFER_SRC is also set.
    let direct_cases = [
        (AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM, rune_gpu::TextureFormat::Rgba8Unorm, false),
        (AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM, rune_gpu::TextureFormat::Rgba8Unorm, true),
        (AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM, rune_gpu::TextureFormat::Rgb10a2Unorm, false),
        (AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT, rune_gpu::TextureFormat::Rgba16Float, false),
    ];
    for (ahb_fmt, wgpu_fmt, want_opaque) in direct_cases {
        let validated = validate_desc(&base_desc(ahb_fmt)).unwrap();
        let vk = VulkanAhbFormatInfo {
            is_external: false,
            external_format: 0,
            direct_wgpu_format: Some(wgpu_fmt),
            is_ycbcr_format: false,
            has_sampled_image: true,
            has_sampled_filter_linear: true,
            has_transfer_src: true,
        };
        assert_eq!(
            plan_import_mode(validated, vk, no_ycbcr_caps),
            Ok(ImportMode::DirectSample { wgpu_format: wgpu_fmt, opaque_alpha: want_opaque }),
            "format {ahb_fmt:#x} should choose DirectSample"
        );
    }

    // 2. Standard RGB with TRANSFER_SRC only (lacking SAMPLED_IMAGE or linear filter) falls back
    //    to DirectCopy.
    let rgbx = validate_desc(&base_desc(AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM)).unwrap();
    for (sampled, linear) in [(false, false), (true, false)] {
        let vk = VulkanAhbFormatInfo {
            is_external: false,
            external_format: 0,
            direct_wgpu_format: Some(rune_gpu::TextureFormat::Rgba8Unorm),
            is_ycbcr_format: false,
            has_sampled_image: sampled,
            has_sampled_filter_linear: linear,
            has_transfer_src: true,
        };
        assert_eq!(
            plan_import_mode(rgbx, vk, full_caps),
            Ok(ImportMode::DirectCopy {
                wgpu_format: rune_gpu::TextureFormat::Rgba8Unorm,
                opaque_alpha: true,
            })
        );
    }

    // 3. Nearest-only SAMPLED_IMAGE RGB without TRANSFER_SRC falls back to non-YCbCr blit.
    let nearest_only = VulkanAhbFormatInfo {
        is_external: false,
        external_format: 0,
        direct_wgpu_format: Some(rune_gpu::TextureFormat::Rgba8Unorm),
        is_ycbcr_format: false,
        has_sampled_image: true,
        has_sampled_filter_linear: false,
        has_transfer_src: false,
    };
    assert_eq!(
        plan_import_mode(rgbx, nearest_only, no_ycbcr_caps),
        Ok(ImportMode::YcbcrBlit { needs_ycbcr: false, opaque_alpha: true })
    );

    // 4. External/vendor MediaCodec YUV (e.g. 0x7FA3_0C06) routes through YcbcrBlit with YCbCr
    //    conversion and rejects missing externalFormat or missing samplerYcbcrConversion.
    let vendor_yuv = validate_desc(&base_desc(0x7FA3_0C06)).unwrap();
    let external_vk = VulkanAhbFormatInfo {
        is_external: true,
        external_format: 0x7FA3_0C06,
        direct_wgpu_format: None,
        is_ycbcr_format: false,
        has_sampled_image: true,
        has_sampled_filter_linear: true,
        has_transfer_src: false,
    };
    assert_eq!(
        plan_import_mode(vendor_yuv, external_vk, full_caps),
        Ok(ImportMode::YcbcrBlit { needs_ycbcr: true, opaque_alpha: true })
    );
    assert!(plan_import_mode(vendor_yuv, external_vk, no_ycbcr_caps).unwrap_err().contains("samplerYcbcrConversion"));

    let zero_ext = VulkanAhbFormatInfo { external_format: 0, ..external_vk };
    assert!(plan_import_mode(vendor_yuv, zero_ext, full_caps).unwrap_err().contains("externalFormat == 0"));

    let no_sampled = VulkanAhbFormatInfo { has_sampled_image: false, ..external_vk };
    assert!(plan_import_mode(vendor_yuv, no_sampled, full_caps).unwrap_err().contains("SAMPLED_IMAGE"));

    // 5. Known Vulkan YCbCr format (non-external) still requires YCbCr blit.
    let yuv8 = validate_desc(&base_desc(AHARDWAREBUFFER_FORMAT_Y8CB8CR8_420)).unwrap();
    let yuv_vk = VulkanAhbFormatInfo {
        is_external: false,
        external_format: 0,
        direct_wgpu_format: None,
        is_ycbcr_format: true,
        has_sampled_image: true,
        has_sampled_filter_linear: true,
        has_transfer_src: false,
    };
    assert_eq!(
        plan_import_mode(yuv8, yuv_vk, full_caps),
        Ok(ImportMode::YcbcrBlit { needs_ycbcr: true, opaque_alpha: true })
    );
    assert!(plan_import_mode(yuv8, yuv_vk, no_ycbcr_caps).is_err());
}

#[test]
fn powervr_detection_and_force_copy_override() {
    use rune_gpu::present_policy::{ARM_VENDOR_ID, IMAGINATION_VENDOR_ID, QUALCOMM_VENDOR_ID};

    assert_eq!(AHB_FORCE_COPY_ENV, "RUNE_AHB_FORCE_COPY");
    assert_eq!(IMAGINATION_VENDOR_ID, 0x1010);

    assert!(is_powervr_adapter("IMG Rogue", IMAGINATION_VENDOR_ID));
    assert!(is_powervr_adapter("PowerVR Rogue GE9215", 0));
    assert!(is_powervr_adapter("powervr bxm-8-256", 0));
    assert!(!is_powervr_adapter("IMG Rogue", 0x10101));
    assert!(!is_powervr_adapter("Mali-G710", ARM_VENDOR_ID));
    assert!(!is_powervr_adapter("Adreno (TM) 750", QUALCOMM_VENDOR_ID));

    for truthy in ["1", "true", "TRUE", "on", "yes", " Yes "] {
        assert!(resolve_prefer_copy(Some(truthy), false), "{truthy:?} should force copy");
    }
    for falsy in ["0", "false", "FALSE", "off", "no", " Off "] {
        assert!(!resolve_prefer_copy(Some(falsy), true), "{falsy:?} should disable copy");
    }
    assert!(resolve_prefer_copy(None, true));
    assert!(!resolve_prefer_copy(None, false));
    assert!(resolve_prefer_copy(Some("auto"), true));
    assert!(!resolve_prefer_copy(Some("auto"), false));
}

#[test]
fn plan_import_mode_prefers_copy_when_requested_and_transfer_src_available() {
    let copy_caps = ImportCapabilities {
        external_memory_ahb: true,
        external_semaphore_fd: true,
        sampler_ycbcr_conversion: true,
        queue_family_foreign: true,
        prefer_copy: true,
    };
    let rgba = validate_desc(&base_desc(AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM)).unwrap();
    let rgbx = validate_desc(&base_desc(AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM)).unwrap();
    let sampled_and_transfer = VulkanAhbFormatInfo {
        is_external: false,
        external_format: 0,
        direct_wgpu_format: Some(rune_gpu::TextureFormat::Rgba8Unorm),
        is_ycbcr_format: false,
        has_sampled_image: true,
        has_sampled_filter_linear: true,
        has_transfer_src: true,
    };
    assert_eq!(
        plan_import_mode(rgba, sampled_and_transfer, copy_caps),
        Ok(ImportMode::DirectCopy {
            wgpu_format: rune_gpu::TextureFormat::Rgba8Unorm,
            opaque_alpha: false,
        })
    );
    assert_eq!(
        plan_import_mode(rgbx, sampled_and_transfer, copy_caps),
        Ok(ImportMode::DirectCopy {
            wgpu_format: rune_gpu::TextureFormat::Rgba8Unorm,
            opaque_alpha: true,
        })
    );

    // Without TRANSFER_SRC, keep falling back to DirectSample when linear sampling is legal.
    let sampled_only = VulkanAhbFormatInfo { has_transfer_src: false, ..sampled_and_transfer };
    assert_eq!(
        plan_import_mode(rgba, sampled_only, copy_caps),
        Ok(ImportMode::DirectSample {
            wgpu_format: rune_gpu::TextureFormat::Rgba8Unorm,
            opaque_alpha: false,
        })
    );

    // External/vendor YUV buffers still route through YcbcrBlit even when prefer_copy is set.
    let vendor_yuv = validate_desc(&base_desc(0x7FA3_0C06)).unwrap();
    let external_vk = VulkanAhbFormatInfo {
        is_external: true,
        external_format: 0x7FA3_0C06,
        direct_wgpu_format: None,
        is_ycbcr_format: false,
        has_sampled_image: true,
        has_sampled_filter_linear: true,
        has_transfer_src: true,
    };
    assert_eq!(
        plan_import_mode(vendor_yuv, external_vk, copy_caps),
        Ok(ImportMode::YcbcrBlit { needs_ycbcr: true, opaque_alpha: true })
    );
}

#[test]
fn direct_vk_format_maps_srgb_twins_to_unorm() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rune_gpu::vk::Format as VkFormat;
        assert_eq!(VK_FORMAT_R8G8B8A8_UNORM, VkFormat::R8G8B8A8_UNORM.as_raw());
        assert_eq!(VK_FORMAT_R8G8B8A8_SRGB, VkFormat::R8G8B8A8_SRGB.as_raw());
        assert_eq!(VK_FORMAT_B8G8R8A8_UNORM, VkFormat::B8G8R8A8_UNORM.as_raw());
        assert_eq!(VK_FORMAT_B8G8R8A8_SRGB, VkFormat::B8G8R8A8_SRGB.as_raw());
        assert_eq!(
            VK_FORMAT_A2B10G10R10_UNORM_PACK32,
            VkFormat::A2B10G10R10_UNORM_PACK32.as_raw()
        );
        assert_eq!(VK_FORMAT_R16G16B16A16_SFLOAT, VkFormat::R16G16B16A16_SFLOAT.as_raw());
    }

    assert_eq!(
        direct_wgpu_format_for_vk_raw(VK_FORMAT_R8G8B8A8_UNORM),
        Some(rune_gpu::TextureFormat::Rgba8Unorm)
    );
    assert_eq!(
        direct_wgpu_format_for_vk_raw(VK_FORMAT_R8G8B8A8_SRGB),
        Some(rune_gpu::TextureFormat::Rgba8Unorm)
    );
    assert_eq!(
        direct_wgpu_format_for_vk_raw(VK_FORMAT_B8G8R8A8_UNORM),
        Some(rune_gpu::TextureFormat::Bgra8Unorm)
    );
    assert_eq!(
        direct_wgpu_format_for_vk_raw(VK_FORMAT_B8G8R8A8_SRGB),
        Some(rune_gpu::TextureFormat::Bgra8Unorm)
    );
    assert_eq!(
        direct_wgpu_format_for_vk_raw(VK_FORMAT_A2B10G10R10_UNORM_PACK32),
        Some(rune_gpu::TextureFormat::Rgb10a2Unorm)
    );
    assert_eq!(
        direct_wgpu_format_for_vk_raw(VK_FORMAT_R16G16B16A16_SFLOAT),
        Some(rune_gpu::TextureFormat::Rgba16Float)
    );
    assert_eq!(direct_wgpu_format_for_vk_raw(0), None);

    assert_eq!(unorm_twin_vk_format_raw(VK_FORMAT_R8G8B8A8_SRGB), VK_FORMAT_R8G8B8A8_UNORM);
    assert_eq!(unorm_twin_vk_format_raw(VK_FORMAT_B8G8R8A8_SRGB), VK_FORMAT_B8G8R8A8_UNORM);
    assert_eq!(unorm_twin_vk_format_raw(VK_FORMAT_R8G8B8A8_UNORM), VK_FORMAT_R8G8B8A8_UNORM);
    assert_eq!(unorm_twin_vk_format_raw(VK_FORMAT_B8G8R8A8_UNORM), VK_FORMAT_B8G8R8A8_UNORM);
    assert_eq!(
        unorm_twin_vk_format_raw(VK_FORMAT_R16G16B16A16_SFLOAT),
        VK_FORMAT_R16G16B16A16_SFLOAT
    );
}

#[test]
fn ahb_cache_key_distinguishes_row_stride_without_buffer_id() {
    let unpadded = AhbCacheKey {
        buffer_id: None,
        raw_ptr: 0x1000,
        width: 1920,
        height: 800,
        stride: 1920,
        ahb_format: AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM,
        usage: AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE,
    };
    let padded = AhbCacheKey { stride: 2048, ..unpadded };
    assert_ne!(unpadded, padded);

    let mut ring: AhbSlotRing<u32> = AhbSlotRing::new();
    let lease = ring.insert(unpadded, 1).expect("insert unpadded slot");
    drop(lease);
    assert_eq!(ring.lookup(padded, |_| true), CacheLookup::Miss);
    assert!(matches!(ring.lookup(unpadded, |_| true), CacheLookup::Hit { value: 1, .. }));
}

#[test]
fn direct_sample_barrier_plan_covers_foreign_and_external_fallback() {
    let qfi = 2;
    let acq_foreign = AhbBarrierSpec::plan_for(
        TransferPhase::Acquire,
        ReadTarget::DirectSample,
        ExternalQueueFamily::Foreign,
        qfi,
    );
    assert_eq!(acq_foreign.old_layout, ImageLayout::General);
    assert_eq!(acq_foreign.new_layout, ImageLayout::ShaderReadOnlyOptimal);
    assert_eq!(acq_foreign.src_stage, PipelineStage::TopOfPipe);
    assert_eq!(acq_foreign.dst_stage, PipelineStage::AllCommands);
    assert_eq!(acq_foreign.src_access, AccessMask::None);
    assert_eq!(acq_foreign.dst_access, AccessMask::ShaderRead);
    assert_eq!(acq_foreign.src_queue_family, VK_QUEUE_FAMILY_FOREIGN_EXT);
    assert_eq!(acq_foreign.dst_queue_family, qfi);
    assert!(acq_foreign.memory_barrier.is_none());

    let rel_foreign = AhbBarrierSpec::plan_for(
        TransferPhase::Release,
        ReadTarget::DirectSample,
        ExternalQueueFamily::Foreign,
        qfi,
    );
    assert_eq!(rel_foreign.old_layout, ImageLayout::ShaderReadOnlyOptimal);
    assert_eq!(rel_foreign.new_layout, ImageLayout::General);
    assert_eq!(rel_foreign.src_stage, PipelineStage::AllCommands);
    assert_eq!(rel_foreign.dst_stage, PipelineStage::BottomOfPipe);
    assert_eq!(rel_foreign.src_access, AccessMask::ShaderRead);
    assert_eq!(rel_foreign.dst_access, AccessMask::None);
    assert_eq!(rel_foreign.src_queue_family, qfi);
    assert_eq!(rel_foreign.dst_queue_family, VK_QUEUE_FAMILY_FOREIGN_EXT);
    assert!(rel_foreign.memory_barrier.is_none());

    let acq_ext = AhbBarrierSpec::plan_for(
        TransferPhase::Acquire,
        ReadTarget::DirectSample,
        ExternalQueueFamily::ExternalFallback,
        qfi,
    );
    assert_eq!(acq_ext.src_queue_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(acq_ext.dst_stage, PipelineStage::AllCommands);
    assert_eq!(
        acq_ext.memory_barrier.expect("external fallback needs memory barrier").src_access,
        AccessMask::MemoryWrite
    );

    let rel_ext = AhbBarrierSpec::plan_for(
        TransferPhase::Release,
        ReadTarget::DirectSample,
        ExternalQueueFamily::ExternalFallback,
        qfi,
    );
    assert_eq!(rel_ext.dst_queue_family, VK_QUEUE_FAMILY_EXTERNAL);
    assert_eq!(rel_ext.src_stage, PipelineStage::AllCommands);
    assert_eq!(
        rel_ext.memory_barrier.expect("external fallback needs memory barrier").dst_access,
        AccessMask::MemoryReadWrite
    );
}

#[test]
fn ahb_slot_ring_reuses_idle_buffers_guards_in_flight_and_bounds_lru() {
    fn key(id: u64, ptr: usize) -> AhbCacheKey {
        AhbCacheKey {
            buffer_id: Some(id),
            raw_ptr: ptr,
            width: 1220,
            height: 686,
            stride: 1220,
            ahb_format: AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM,
            usage: AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE,
        }
    }

    let mut ring: AhbSlotRing<(u32, bool)> = AhbSlotRing::new();

    // Simulate a 4-buffer ImageReader ring cycling 12 frames with 1-frame GPU overlap:
    // frames 0..4 populate the cache, frames 4..12 hit 100% with zero new imports.
    let mut prev_lease = None;
    for frame_idx in 0u32..12 {
        let slot_id = u64::from(frame_idx % 4) + 1;
        let k = key(slot_id, (slot_id as usize) * 0x1000);
        if frame_idx < 4 {
            assert_eq!(ring.lookup(k, |&(_, full)| !full), CacheLookup::Miss);
            let lease = ring.insert(k, (slot_id as u32, false)).expect("ring has space");
            // While `lease` is still live (in-flight on GPU), probing the same AHB returns InUse.
            assert_eq!(ring.lookup(k, |&(_, full)| !full), CacheLookup::InUse);
            prev_lease = Some(lease);
        } else {
            // Prior submission for this slot completed before ImageReader recycled it.
            let CacheLookup::Hit { value, lease } = ring.lookup(k, |&(_, full)| !full) else {
                panic!("frame {frame_idx} slot {slot_id} should hit cache");
            };
            assert_eq!(value, (slot_id as u32, false));
            prev_lease = Some(lease);
        }
    }
    drop(prev_lease);
    assert_eq!(ring.len(), 4);

    // Predicate mismatch on an idle entry evicts the stale slot and returns Miss.
    let k1 = key(1, 0x1000);
    assert_eq!(ring.lookup(k1, |&(_, full)| full), CacheLookup::Miss);
    assert_eq!(ring.len(), 3);

    // Distinct buffer_id with identical raw_ptr never aliases (API 31+ ABA protection).
    let k2_new_id = key(999, 0x2000);
    assert_eq!(ring.lookup(k2_new_id, |_| true), CacheLookup::Miss);

    // Fill ring to MAX_CACHED_AHBS (8) with all slots simultaneously leased: 9th insert returns
    // None (one-shot fallback) without exceeding MAX_CACHED_AHBS or evicting any in-flight slot.
    ring.clear();
    assert_eq!(ring.len(), 0);
    let mut leases = Vec::new();
    for i in 0..MAX_CACHED_AHBS {
        let k = key(100 + i as u64, (i + 1) * 0x100);
        leases.push(ring.insert(k, (i as u32, false)).expect("slot available"));
    }
    assert_eq!(ring.len(), MAX_CACHED_AHBS);
    let overflow = key(999, 0x9990);
    assert!(ring.insert(overflow, (99, false)).is_none(), "must not evict leased slots");
    assert_eq!(ring.len(), MAX_CACHED_AHBS);

    // Releasing slot 0 lets the next unique AHB evict the oldest idle LRU slot cleanly.
    leases.remove(0);
    let evicted_lease = ring.insert(overflow, (99, false)).expect("evicts idle LRU slot");
    assert_eq!(ring.len(), MAX_CACHED_AHBS);
    assert_eq!(ring.lookup(key(100, 0x100), |_| true), CacheLookup::Miss);
    drop(evicted_lease);
    drop(leases);
}

#[test]
fn direct_sample_release_ordering_drops_lease_then_ahb_then_on_release() {
    use std::sync::{Arc, Mutex};

    let events: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    struct LogDrop {
        tag: &'static str,
        events: Arc<Mutex<Vec<&'static str>>>,
    }
    impl Drop for LogDrop {
        fn drop(&mut self) {
            self.events.lock().unwrap().push(self.tag);
        }
    }
    // Mirrors `HardwareBufferState` field order: `direct` (holding cache lease) -> `ahb` -> `release`.
    struct DirectOwner {
        _direct_lease: (LogDrop, Arc<()>),
        _ahb: LogDrop,
        _release: super::release::ReleaseGuard,
    }

    let mut ring: AhbSlotRing<u32> = AhbSlotRing::new();
    let k = AhbCacheKey {
        buffer_id: Some(42),
        raw_ptr: 0x4200,
        width: 1920,
        height: 1080,
        stride: 1920,
        ahb_format: AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM,
        usage: AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE,
    };
    let lease = ring.insert(k, 1).expect("insert slot");
    let e_rel = events.clone();
    let owner = Arc::new(DirectOwner {
        _direct_lease: (LogDrop { tag: "lease", events: events.clone() }, lease),
        _ahb: LogDrop { tag: "ahb_release", events: events.clone() },
        _release: super::release::ReleaseGuard::new(move || {
            e_rel.lock().unwrap().push("on_release");
        }),
    });

    // While an in-flight GPU submission holds a clone of `owner`, slot stays InUse and nothing fires.
    let in_flight = owner.clone();
    drop(owner);
    assert_eq!(ring.lookup(k, |_| true), CacheLookup::InUse);
    assert!(events.lock().unwrap().is_empty());

    // Once the GPU submission finishes and drops `in_flight`, resources retire in strict order and
    // the cached slot becomes immediately reusable.
    drop(in_flight);
    assert_eq!(*events.lock().unwrap(), vec!["lease", "ahb_release", "on_release"]);
    assert!(matches!(ring.lookup(k, |_| true), CacheLookup::Hit { value: 1, .. }));
}

#[test]
fn plan_import_mode_direct_samples_ycbcr_and_fails_closed_to_blit() {
    use super::{NativeSurface, SurfaceImportPath};
    let full = ImportCapabilities {
        external_memory_ahb: true,
        external_semaphore_fd: true,
        sampler_ycbcr_conversion: true,
        queue_family_foreign: true,
        prefer_copy: false,
    };
    let powervr = ImportCapabilities { prefer_copy: true, ..full };
    let no_ycbcr = ImportCapabilities { sampler_ycbcr_conversion: false, ..full };
    let no_ahb = ImportCapabilities { external_memory_ahb: false, ..full };
    assert!(full.can_direct_sample_ycbcr());
    assert!(!powervr.can_direct_sample_ycbcr());
    assert!(!no_ycbcr.can_direct_sample_ycbcr());
    assert!(!no_ahb.can_direct_sample_ycbcr());

    let direct_opts = ImportOptions { prefer_copy: false, allow_direct_ycbcr: true };
    let export_opts = ImportOptions { prefer_copy: false, allow_direct_ycbcr: false };
    let hint_copy = ImportOptions { prefer_copy: true, allow_direct_ycbcr: true };

    let yuv8 = validate_desc(&base_desc(AHARDWAREBUFFER_FORMAT_Y8CB8CR8_420)).unwrap();
    let p010 = validate_desc(&base_desc(AHARDWAREBUFFER_FORMAT_YCBCR_P010)).unwrap();
    let ext = validate_desc(&base_desc(AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED)).unwrap();
    let yuv_vk = VulkanAhbFormatInfo {
        is_external: false,
        external_format: 0,
        direct_wgpu_format: None,
        is_ycbcr_format: true,
        has_sampled_image: true,
        has_sampled_filter_linear: true,
        has_transfer_src: false,
    };
    let ext_vk = VulkanAhbFormatInfo {
        is_external: true,
        external_format: 0x7FA3_0C06,
        is_ycbcr_format: false,
        ..yuv_vk
    };
    for (desc, vk) in [(yuv8, yuv_vk), (p010, yuv_vk), (ext, ext_vk)] {
        let mode = plan_import_mode_with(desc, vk, full, direct_opts).unwrap();
        assert_eq!(mode, ImportMode::DirectYcbcrSample { opaque_alpha: true });
        assert_eq!(mode.import_path(), SurfaceImportPath::Direct);

        for (caps, opts) in [(powervr, direct_opts), (full, export_opts), (full, hint_copy), (no_ahb, direct_opts)] {
            let fb = plan_import_mode_with(desc, vk, caps, opts).unwrap();
            assert_eq!(fb, ImportMode::YcbcrBlit { needs_ycbcr: true, opaque_alpha: true });
            assert_eq!(fb.import_path(), SurfaceImportPath::Blit);
        }
        assert!(plan_import_mode_with(desc, vk, no_ycbcr, direct_opts).is_err());
    }

    // Non-YCbCr, non-wgpu RGB (e.g. R5G6B5) stays on the pooled blit even with allow_direct_ycbcr.
    let rgb565 = validate_desc(&base_desc(AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM)).unwrap();
    let rgb565_vk = VulkanAhbFormatInfo { is_ycbcr_format: false, ..yuv_vk };
    assert_eq!(
        plan_import_mode_with(rgb565, rgb565_vk, full, direct_opts),
        Ok(ImportMode::YcbcrBlit { needs_ycbcr: false, opaque_alpha: true })
    );

    // Per-frame prefer_copy is a hint for RGB: uses DirectCopy with TRANSFER_SRC, else DirectSample.
    let rgba = validate_desc(&base_desc(AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM)).unwrap();
    let rgba_vk = VulkanAhbFormatInfo {
        direct_wgpu_format: Some(rune_gpu::TextureFormat::Rgba8Unorm),
        is_ycbcr_format: false,
        has_transfer_src: true,
        ..yuv_vk
    };
    let copied = plan_import_mode_with(rgba, rgba_vk, full, hint_copy).unwrap();
    assert_eq!(copied.import_path(), SurfaceImportPath::Copy);
    let sampled_only = VulkanAhbFormatInfo { has_transfer_src: false, ..rgba_vk };
    let direct = plan_import_mode_with(rgba, sampled_only, full, hint_copy).unwrap();
    assert_eq!(direct.import_path(), SurfaceImportPath::Direct);

    // Crop normalization & nearest-filter encoding for video_ycbcr.frag.
    assert_eq!(normalize_ycbcr_crop([16.0, 8.0, 1920.0, 1080.0], [1952, 1088]), [
        16.0 / 1952.0,
        8.0 / 1088.0,
        1920.0 / 1952.0,
        1080.0 / 1088.0,
    ]);
    assert_eq!(ycbcr_sampling_dims([1920.0, 1080.0], false), [1920.0, 1080.0]);
    assert_eq!(ycbcr_sampling_dims([1920.0, 1080.0], true), [-1920.0, -1080.0]);

    // NativeSurface::last_import_path starts None and clears on clear().
    let surface = NativeSurface::new();
    assert_eq!(surface.last_import_path(), None);
    surface.set_import_path(Some(SurfaceImportPath::Direct));
    assert_eq!(surface.last_import_path(), Some(SurfaceImportPath::Direct));
    surface.clear();
    assert_eq!(surface.last_import_path(), None);
}

#[test]
fn video_ycbcr_spirv_uses_combined_sampler_without_fetch_or_query() {
    static VS: &rune_gpu::AlignedSpv<[u8]> =
        &rune_gpu::AlignedSpv(*include_bytes!("../../shaders/vulkan/video_ycbcr_vs.spv"));
    static FS: &rune_gpu::AlignedSpv<[u8]> =
        &rune_gpu::AlignedSpv(*include_bytes!("../../shaders/vulkan/video_ycbcr_fs.spv"));

    let scan = |words: &[u32], expected_exec_model: u32| {
        assert!(words.len() >= 5);
        assert_eq!(words[0], rune_gpu::builtin_spv::SPIRV_MAGIC);
        assert_eq!(words[1], 0x0001_0000, "expected SPIR-V 1.0 for Vulkan 1.0/1.1+ Android");
        assert!(words[3] > 0 && words[4] == 0);
        let (mut i, mut entries, mut ops, mut offsets) = (5, 0usize, Vec::new(), Vec::new());
        while i < words.len() {
            let (wc, op) = ((words[i] >> 16) as usize, words[i] & 0xFFFF);
            assert!(wc >= 1 && i + wc <= words.len(), "malformed SPIR-V instruction at word {i}");
            if op == 15 {
                // OpEntryPoint: exec_model, id, "main\0"
                assert_eq!(words[i + 1], expected_exec_model);
                assert_eq!(words[i + 3], u32::from_le_bytes(*b"main"));
                assert_eq!(words[i + 4] & 0xFF, 0);
                entries += 1;
            } else if op == 72 && wc >= 5 && words[i + 3] == 35 {
                // OpMemberDecorate <struct> <member> Offset <bytes>
                offsets.push((words[i + 2], words[i + 4]));
            }
            ops.push(op);
            i += wc;
        }
        assert_eq!(entries, 1, "expected exactly one entry point");
        (ops, offsets)
    };

    let (_vs_ops, vs_offsets) = scan(VS.as_words(), 0);
    let (fs_ops, fs_offsets) = scan(FS.as_words(), 4);
    assert!(fs_ops.contains(&27), "FS must declare OpTypeSampledImage (COMBINED_IMAGE_SAMPLER)");
    assert!(fs_ops.contains(&88), "FS must sample with OpImageSampleExplicitLod");
    for forbidden in [87u32, 89, 90, 95, 96, 97, 103, 104, 105] {
        assert!(!fs_ops.contains(&forbidden), "FS must not emit forbidden SPIR-V opcode {forbidden}");
    }
    let expected_offsets: Vec<(u32, u32)> = (0..11).map(|m| (m, m * 16)).collect();
    for mut offs in [vs_offsets, fs_offsets] {
        offs.sort_unstable();
        assert_eq!(offs, expected_offsets, "Uniforms std140 offsets must match 176-byte ABI");
    }
}
#[cfg(target_os = "android")]
mod android_target_tests {
    #![allow(unsafe_code)]

    use super::super::android::HardwareBuffer;
    use super::super::{FenceWaitMode, GpuFrame, ProducerFence};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    #[test]
    fn null_hardware_buffer_pointers_are_rejected() {
        // SAFETY: passing null specifically exercises the null-pointer check.
        assert!(unsafe { HardwareBuffer::from_raw(std::ptr::null_mut()) }.is_err());
        // SAFETY: passing null specifically exercises the null-pointer check.
        assert!(unsafe { HardwareBuffer::from_raw_owned(std::ptr::null_mut()) }.is_err());
        // SAFETY: passing null specifically exercises the null-pointer check.
        assert!(unsafe { GpuFrame::from_ahardware_buffer(std::ptr::null_mut()) }.is_err());
    }

    #[test]
    fn android_sync_file_fence_probes_readiness() {
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a valid 2-element out-array for `libc::pipe`.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        // SAFETY: `pipe` returned two fresh owned descriptors.
        let (read_fd, write_fd) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        let fence = ProducerFence::from_sync_file(read_fd)
            .with_wait_mode(FenceWaitMode::DeferUntilSignaled);
        assert_eq!(fence.value(), None);
        assert_eq!(fence.wait_mode(), FenceWaitMode::DeferUntilSignaled);
        assert_eq!(fence.try_is_signaled(), Some(false));

        let byte = [1u8];
        // SAFETY: `write_fd` is a live pipe write end.
        assert_eq!(unsafe { libc::write(write_fd.as_raw_fd(), byte.as_ptr().cast(), 1) }, 1);
        assert_eq!(fence.try_is_signaled(), Some(true));
        drop(write_fd);
    }
}