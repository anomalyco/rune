//! Android `AHardwareBuffer` ABI constants, descriptor validation, memory-type selection, and
//! Vulkan barrier/filter planning shared by `native_surface::android` and cross-platform tests.

use crate::native_surface::{Format, Transfer};

/// Maximum width or height (in pixels) accepted for an imported `AHardwareBuffer`.
pub(crate) const MAX_AHB_DIM: u32 = 16384;

/// `AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM` (`1`): 8-bit RGBA.
pub const AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM: u32 = 1;
/// `AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM` (`2`): 8-bit RGB with undefined alpha (forced to `1.0`).
pub const AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM: u32 = 2;
/// `AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM` (`3`): 24-bit packed RGB.
pub const AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM: u32 = 3;
/// `AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM` (`4`): 16-bit RGB565.
pub const AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM: u32 = 4;
/// `AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT` (`0x16`): 16-bit half-float RGBA.
pub const AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT: u32 = 0x16;
/// `AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM` (`0x2b`): 10-bit RGB + 2-bit alpha.
pub const AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM: u32 = 0x2b;
/// `AHARDWAREBUFFER_FORMAT_BLOB` (`0x21`): opaque linear byte buffer (not an image).
pub const AHARDWAREBUFFER_FORMAT_BLOB: u32 = 0x21;
/// `AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED` (`0x22`): vendor-defined gralloc format
/// (typically MediaCodec / Camera2 opaque tiled YUV imported via `VkExternalFormatANDROID`).
pub const AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED: u32 = 0x22;
/// `AHARDWAREBUFFER_FORMAT_Y8Cb8Cr8_420` (`0x23`): flexible 8-bit 4:2:0 YCbCr
/// (`HAL_PIXEL_FORMAT_YCbCr_420_888`).
pub const AHARDWAREBUFFER_FORMAT_Y8CB8CR8_420: u32 = 0x23;
/// `AHARDWAREBUFFER_FORMAT_YCbCr_P010` (`0x36`): 10-bit 4:2:0 YCbCr (`HAL_PIXEL_FORMAT_YCBCR_P010`).
pub const AHARDWAREBUFFER_FORMAT_YCBCR_P010: u32 = 0x36;

/// `AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE` (`1 << 8`): buffer may be sampled by the GPU.
pub const AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE: u64 = 1 << 8;
/// `AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER` (`1 << 9`): buffer may be rendered to by the GPU.
pub const AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER: u64 = 1 << 9;
/// `AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT` (`1 << 14`): DRM-protected buffer (unsupported on
/// non-protected Vulkan queues).
pub const AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT: u64 = 1 << 14;

/// Matches `VK_QUEUE_FAMILY_EXTERNAL` (`~1u32` = `0xFFFF_FFFE`).
pub(crate) const VK_QUEUE_FAMILY_EXTERNAL: u32 = !1;
/// Matches `VK_QUEUE_FAMILY_FOREIGN_EXT` (`~2u32` = `0xFFFF_FFFD`).
pub(crate) const VK_QUEUE_FAMILY_FOREIGN_EXT: u32 = !2;

/// Inline WGSL fullscreen triangle forcing alpha to `1.0` for `R8G8B8X8_UNORM` direct copies
/// (paired with `wgpu::ColorWrites::ALPHA` so copied RGB texels stay untouched).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) const ALPHA_FILL_WGSL: &str = "\
@vertex fn vs_fill(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {\n\
    let x = f32((vi & 1u) << 2u) - 1.0;\n\
    let y = f32((vi & 2u) << 1u) - 1.0;\n\
    return vec4<f32>(x, y, 0.0, 1.0);\n\
}\n\
@fragment fn fs_alpha_one() -> @location(0) vec4<f32> {\n\
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);\n\
}\n";

/// Android NDK `AHardwareBuffer_Desc` (`<android/hardware_buffer.h>`, API 26+).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AHardwareBufferDesc {
    pub width: u32,
    pub height: u32,
    pub layers: u32,
    pub format: u32,
    pub usage: u64,
    pub stride: u32,
    pub rfu0: u32,
    pub rfu1: u64,
}

const _: () = {
    assert!(std::mem::size_of::<AHardwareBufferDesc>() == 40);
    assert!(std::mem::align_of::<AHardwareBufferDesc>() == 8);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, width) == 0);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, height) == 4);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, layers) == 8);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, format) == 12);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, usage) == 16);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, stride) == 24);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, rfu0) == 28);
    assert!(std::mem::offset_of!(AHardwareBufferDesc, rfu1) == 32);
};

/// Runtime Vulkan capabilities probed from a Rune `wgpu::Device` for Android `AHardwareBuffer`
/// import.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ImportCapabilities {
    /// `VK_ANDROID_external_memory_android_hardware_buffer` is enabled on the device.
    pub external_memory_ahb: bool,
    /// `VK_KHR_external_semaphore_fd` is enabled (GPU-side `sync_file` acquire waits; when false,
    /// Rune falls back to off-UI-thread `poll(2)` deferral).
    pub external_semaphore_fd: bool,
    /// `PhysicalDeviceSamplerYcbcrConversionFeatures::sampler_ycbcr_conversion` is enabled
    /// (required for `VK_FORMAT_UNDEFINED` external formats and YCbCr MediaCodec buffers).
    pub sampler_ycbcr_conversion: bool,
    /// `VK_EXT_queue_family_foreign` is enabled for foreign queue-family ownership transfers.
    pub queue_family_foreign: bool,
}

impl ImportCapabilities {
    /// True when the device can import `AHardwareBuffer` frames via Vulkan.
    pub const fn can_import(self) -> bool {
        self.external_memory_ahb
    }

    /// True when the device can import opaque/vendor-tiled MediaCodec YUV buffers via
    /// `VkExternalFormatANDROID` + `VkSamplerYcbcrConversion`.
    pub const fn can_import_external_ycbcr(self) -> bool {
        self.external_memory_ahb && self.sampler_ycbcr_conversion
    }
}

/// Classification of an `AHardwareBuffer`'s pixel format before Vulkan property inspection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AhbFormatClass {
    Rgba8,
    Rgbx8,
    Rgba16Float,
    Rgb10a2,
    Yuv8,
    YuvP010,
    ExternalOpaque,
}

/// Validated metadata derived from an `AHardwareBuffer_Desc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedAhbDesc {
    pub(crate) size: [u32; 2],
    pub(crate) class: AhbFormatClass,
    pub(crate) surface_format: Format,
    pub(crate) target_wgpu_format: wgpu::TextureFormat,
    pub(crate) default_transfer: Transfer,
    pub(crate) opaque_alpha: bool,
}

impl AhbFormatClass {
    pub(crate) const fn surface_format(self) -> Format {
        match self {
            Self::Rgba16Float => Format::Rgba16Float,
            Self::Rgba8 | Self::Rgbx8 | Self::Rgb10a2 | Self::Yuv8 | Self::YuvP010 | Self::ExternalOpaque => {
                Format::Bgra
            }
        }
    }

    /// Pooled `wgpu::TextureFormat` used as the blit/copy target when importing this format class.
    pub(crate) const fn target_wgpu_format(self) -> wgpu::TextureFormat {
        match self {
            Self::Rgba16Float => wgpu::TextureFormat::Rgba16Float,
            Self::Rgb10a2 | Self::YuvP010 => wgpu::TextureFormat::Rgb10a2Unorm,
            Self::Rgba8 | Self::Rgbx8 | Self::Yuv8 | Self::ExternalOpaque => {
                wgpu::TextureFormat::Rgba8Unorm
            }
        }
    }

    pub(crate) const fn default_transfer(self) -> Transfer {
        match self {
            Self::Rgba16Float => Transfer::Linear,
            Self::Yuv8 | Self::YuvP010 | Self::ExternalOpaque => Transfer::Bt709,
            Self::Rgba8 | Self::Rgbx8 | Self::Rgb10a2 => Transfer::Srgb,
        }
    }

    pub(crate) const fn opaque_alpha(self) -> bool {
        matches!(self, Self::Rgbx8 | Self::Yuv8 | Self::YuvP010 | Self::ExternalOpaque)
    }
}

/// Validates `desc` from `AHardwareBuffer_describe` before importing into Vulkan.
pub(crate) fn validate_desc(desc: &AHardwareBufferDesc) -> Result<ValidatedAhbDesc, String> {
    if desc.width == 0 || desc.height == 0 || desc.width > MAX_AHB_DIM || desc.height > MAX_AHB_DIM {
        return Err("video size must be 1..16384".into());
    }
    if desc.layers != 1 {
        return Err(format!("AHardwareBuffer must have layers == 1 (got {})", desc.layers));
    }
    if desc.format == 0 {
        return Err("AHardwareBuffer has invalid format 0".into());
    }
    if desc.format == AHARDWAREBUFFER_FORMAT_BLOB {
        return Err("AHardwareBuffer blob format cannot be imported as a texture".into());
    }
    if (desc.usage & AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE) == 0 {
        return Err(
            "AHardwareBuffer missing AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE usage flag".into(),
        );
    }
    if (desc.usage & AHARDWAREBUFFER_USAGE_PROTECTED_CONTENT) != 0 {
        return Err("protected AHardwareBuffer content is not supported".into());
    }
    let class = match desc.format {
        AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM => AhbFormatClass::Rgba8,
        AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM => AhbFormatClass::Rgbx8,
        AHARDWAREBUFFER_FORMAT_R16G16B16A16_FLOAT => AhbFormatClass::Rgba16Float,
        AHARDWAREBUFFER_FORMAT_R10G10B10A2_UNORM => AhbFormatClass::Rgb10a2,
        AHARDWAREBUFFER_FORMAT_Y8CB8CR8_420 => AhbFormatClass::Yuv8,
        AHARDWAREBUFFER_FORMAT_YCBCR_P010 => AhbFormatClass::YuvP010,
        AHARDWAREBUFFER_FORMAT_R8G8B8_UNORM
        | AHARDWAREBUFFER_FORMAT_R5G6B5_UNORM
        | AHARDWAREBUFFER_FORMAT_IMPLEMENTATION_DEFINED => AhbFormatClass::ExternalOpaque,
        // Vendor gralloc / MediaCodec HAL formats (e.g. Qualcomm UBWC / Venus YUV) are imported
        // through `VkAndroidHardwareBufferFormatPropertiesANDROID::external_format` +
        // `VkSamplerYcbcrConversion` when Vulkan reports `SAMPLED_IMAGE`.
        _ => AhbFormatClass::ExternalOpaque,
    };
    Ok(ValidatedAhbDesc {
        size: [desc.width, desc.height],
        class,
        surface_format: class.surface_format(),
        target_wgpu_format: class.target_wgpu_format(),
        default_transfer: class.default_transfer(),
        opaque_alpha: class.opaque_alpha(),
    })
}

/// Picks a compatible Vulkan memory type index from `memory_type_bits` returned by
/// `vkGetAndroidHardwareBufferPropertiesANDROID`.
///
/// Prefers a memory type carrying `device_local_bit`, falling back to the lowest-index set bit
/// within `memory_types.len()` (at most 32).
pub(crate) fn select_memory_type(
    memory_type_bits: u32,
    memory_type_flags: &[u32],
    device_local_bit: u32,
) -> Option<u32> {
    let count = memory_type_flags.len().min(32);
    let mut fallback = None;
    for (i, &flags) in memory_type_flags.iter().take(count).enumerate() {
        if (memory_type_bits & (1u32 << i)) == 0 {
            continue;
        }
        if (flags & device_local_bit) != 0 {
            return Some(i as u32);
        }
        if fallback.is_none() {
            fallback = Some(i as u32);
        }
    }
    fallback
}

/// Returns `true` when `LINEAR` filtering may be used uniformly for `minFilter`, `magFilter`, and
/// `VkSamplerYcbcrConversionCreateInfo::chromaFilter` (satisfying
/// `VUID-VkSamplerCreateInfo-minFilter-01645` and `VUID-VkSamplerYcbcrConversionCreateInfo-chromaFilter-01657`).
pub(crate) const fn select_ycbcr_linear_filter(
    has_sampled_image_filter_linear: bool,
    has_ycbcr_linear_filter: bool,
) -> bool {
    has_sampled_image_filter_linear && has_ycbcr_linear_filter
}

/// Which external queue family owns an imported `AHardwareBuffer` outside Rune's copy/blit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExternalQueueFamily {
    Foreign,
    ExternalFallback,
}

impl ExternalQueueFamily {
    pub(crate) const fn from_extension_support(has_queue_family_foreign: bool) -> Self {
        if has_queue_family_foreign {
            Self::Foreign
        } else {
            Self::ExternalFallback
        }
    }

    pub(crate) const fn raw(self) -> u32 {
        match self {
            Self::Foreign => VK_QUEUE_FAMILY_FOREIGN_EXT,
            Self::ExternalFallback => VK_QUEUE_FAMILY_EXTERNAL,
        }
    }
}

/// Direction of an AHB queue-family ownership transfer around Rune's GPU copy or YCbCr blit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferPhase {
    Acquire,
    Release,
}

/// Layout/stage target for an imported AHB image during Rune's read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadTarget {
    /// Direct `vkCmdCopyImage` source (`VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL`).
    TransferSrc,
    /// `VkSamplerYcbcrConversion` fragment blit source (`VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL`).
    ShaderRead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageLayout {
    General,
    TransferSrcOptimal,
    ShaderReadOnlyOptimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelineStage {
    TopOfPipe,
    Transfer,
    FragmentShader,
    BottomOfPipe,
    AllCommands,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccessMask {
    None,
    TransferRead,
    ShaderRead,
    MemoryWrite,
    MemoryReadWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemoryBarrierSpec {
    pub(crate) src_access: AccessMask,
    pub(crate) dst_access: AccessMask,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AhbBarrierSpec {
    pub(crate) src_stage: PipelineStage,
    pub(crate) dst_stage: PipelineStage,
    pub(crate) src_access: AccessMask,
    pub(crate) dst_access: AccessMask,
    pub(crate) old_layout: ImageLayout,
    pub(crate) new_layout: ImageLayout,
    pub(crate) src_queue_family: u32,
    pub(crate) dst_queue_family: u32,
    pub(crate) memory_barrier: Option<MemoryBarrierSpec>,
}

impl AhbBarrierSpec {
    /// Plans the acquire or release `vkCmdPipelineBarrier` for an imported `AHardwareBuffer`.
    pub(crate) const fn plan(
        phase: TransferPhase,
        target: ReadTarget,
        external: ExternalQueueFamily,
        queue_family_index: u32,
    ) -> Self {
        let external_raw = external.raw();
        let (read_layout, read_stage, read_access) = match target {
            ReadTarget::TransferSrc => {
                (ImageLayout::TransferSrcOptimal, PipelineStage::Transfer, AccessMask::TransferRead)
            }
            ReadTarget::ShaderRead => (
                ImageLayout::ShaderReadOnlyOptimal,
                PipelineStage::FragmentShader,
                AccessMask::ShaderRead,
            ),
        };
        match (phase, external) {
            (TransferPhase::Acquire, ExternalQueueFamily::Foreign) => Self {
                src_stage: PipelineStage::TopOfPipe,
                dst_stage: read_stage,
                src_access: AccessMask::None,
                dst_access: read_access,
                old_layout: ImageLayout::General,
                new_layout: read_layout,
                src_queue_family: external_raw,
                dst_queue_family: queue_family_index,
                memory_barrier: None,
            },
            (TransferPhase::Release, ExternalQueueFamily::Foreign) => Self {
                src_stage: read_stage,
                dst_stage: PipelineStage::BottomOfPipe,
                src_access: read_access,
                dst_access: AccessMask::None,
                old_layout: read_layout,
                new_layout: ImageLayout::General,
                src_queue_family: queue_family_index,
                dst_queue_family: external_raw,
                memory_barrier: None,
            },
            (TransferPhase::Acquire, ExternalQueueFamily::ExternalFallback) => Self {
                src_stage: PipelineStage::AllCommands,
                dst_stage: read_stage,
                src_access: AccessMask::None,
                dst_access: read_access,
                old_layout: ImageLayout::General,
                new_layout: read_layout,
                src_queue_family: external_raw,
                dst_queue_family: queue_family_index,
                memory_barrier: Some(MemoryBarrierSpec {
                    src_access: AccessMask::MemoryWrite,
                    dst_access: read_access,
                }),
            },
            (TransferPhase::Release, ExternalQueueFamily::ExternalFallback) => Self {
                src_stage: read_stage,
                dst_stage: PipelineStage::AllCommands,
                src_access: read_access,
                dst_access: AccessMask::None,
                old_layout: read_layout,
                new_layout: ImageLayout::General,
                src_queue_family: queue_family_index,
                dst_queue_family: external_raw,
                memory_barrier: Some(MemoryBarrierSpec {
                    src_access: read_access,
                    dst_access: AccessMask::MemoryReadWrite,
                }),
            },
        }
    }
}